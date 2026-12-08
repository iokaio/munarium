// SPDX-License-Identifier: Apache-2.0
//! The outbound TLS builder against local stubs (Munarium 1.6.0, S-22).
//!
//! Every certificate here is generated for the run by `rcgen` and lives only
//! in memory or in a per-run temporary directory; nothing is committed. Each
//! stub binds loopback and counts the HTTP requests it actually received, so
//! "refused" means no request, and therefore no credential, reached it.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use munarium_providers::openai_compatible::OpenAiCompatibleEndpoint;
use munarium_providers::outbound::{tls_reason, OutboundPolicy, TlsReason, CA_BUNDLE_ENV};
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair, KeyUsagePurpose};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const HOST: &str = "matrix.test";

struct Ca {
    pem: String,
    issuer: Issuer<'static, KeyPair>,
}

fn ca(name: &str) -> Ca {
    let key = KeyPair::generate().unwrap();
    let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
    params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    params
        .distinguished_name
        .push(DnType::CommonName, format!("s22 test CA {name}"));
    params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
    let cert = params.self_signed(&key).unwrap();
    Ca {
        pem: cert.pem(),
        issuer: Issuer::new(params, key),
    }
}

/// A leaf for `names`, signed by `ca`, optionally with its own validity dates.
fn leaf(
    ca: &Ca,
    names: &[&str],
    validity: Option<(time_ymd, time_ymd)>,
) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
    let key = KeyPair::generate().unwrap();
    let mut params =
        CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>()).unwrap();
    if let Some(((y1, m1, d1), (y2, m2, d2))) = validity {
        params.not_before = rcgen::date_time_ymd(y1, m1, d1);
        params.not_after = rcgen::date_time_ymd(y2, m2, d2);
    }
    let cert = params.signed_by(&key, &ca.issuer).unwrap();
    (
        cert.der().clone(),
        PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
    )
}

#[allow(non_camel_case_types)]
type time_ymd = (i32, u8, u8);

/// A TLS stub: completes the handshake, counts each HTTP request it reads,
/// and answers with `reply`.
async fn tls_stub(
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    reply: String,
) -> (SocketAddr, Arc<AtomicUsize>) {
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let counter = counter.clone();
            let reply = reply.clone();
            tokio::spawn(async move {
                let Ok(mut tls) = acceptor.accept(tcp).await else {
                    return;
                };
                if read_request(&mut tls).await {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let _ = tls.write_all(reply.as_bytes()).await;
                    let _ = tls.shutdown().await;
                }
            });
        }
    });
    (addr, hits)
}

/// A plain-HTTP stub: counts each plaintext HTTP request (a TLS ClientHello,
/// which starts with byte 0x16, is not one) and answers in plain HTTP.
async fn plain_stub(reply: String) -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let counter = hits.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                return;
            };
            let counter = counter.clone();
            let reply = reply.clone();
            tokio::spawn(async move {
                let mut first = [0u8; 1];
                if tcp.peek(&mut first).await.unwrap_or(0) == 1
                    && first[0] != 0x16
                    && read_request(&mut tcp).await
                {
                    counter.fetch_add(1, Ordering::SeqCst);
                }
                let _ = tcp.write_all(reply.as_bytes()).await;
                let _ = tcp.shutdown().await;
            });
        }
    });
    (addr, hits)
}

async fn read_request(io: &mut (impl AsyncReadExt + Unpin)) -> bool {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match io.read(&mut chunk).await {
            Ok(0) | Err(_) => return false,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if buf.len() > 64 * 1024 {
            return false;
        }
    }
    true
}

fn ok_reply(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A policy whose bundle holds `pem`, read through the real setting.
fn policy_with_bundle(pem: &str, optional: bool) -> OutboundPolicy {
    let dir = std::env::temp_dir().join(format!(
        "s22-outbound-{}-{}",
        std::process::id(),
        BUNDLE_SEQ.fetch_add(1, Ordering::SeqCst)
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("ca-bundle.pem");
    std::fs::write(&path, pem).unwrap();
    let path_text = path.to_str().unwrap().to_string();
    let policy = OutboundPolicy::from_lookup(|k| match k {
        "MUNARIUM_OUTBOUND_TLS" if optional => Some("optional".into()),
        CA_BUNDLE_ENV => Some(path_text.clone()),
        _ => None,
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    policy
}

static BUNDLE_SEQ: AtomicUsize = AtomicUsize::new(0);

fn client(policy: &OutboundPolicy, addr: SocketAddr) -> reqwest::Client {
    policy
        .client_builder()
        .resolve(HOST, addr)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap()
}

fn url(addr: SocketAddr) -> String {
    format!("https://{HOST}:{}/v1/data-contracts/x/verify", addr.port())
}

#[tokio::test]
async fn a_peer_signed_by_the_bundled_ca_with_the_right_name_is_reached() {
    let ca = ca("trusted");
    let (cert, key) = leaf(&ca, &[HOST], None);
    let (addr, hits) = tls_stub(cert, key, ok_reply("{}")).await;
    let policy = policy_with_bundle(&ca.pem, false);
    assert_eq!(policy.extra_root_count(), 1);
    let response = client(&policy, addr)
        .post(url(addr))
        .bearer_auth("service-token")
        .send()
        .await
        .expect("a trusted peer is reached");
    assert!(response.status().is_success());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn an_untrusted_certificate_is_refused_and_no_credential_is_sent() {
    let stub_ca = ca("stub");
    let other_ca = ca("bundle");
    let (cert, key) = leaf(&stub_ca, &[HOST], None);
    let (addr, hits) = tls_stub(cert, key, ok_reply("{}")).await;
    // The bundle holds another CA; the built-in public roots do not hold
    // either. The default policy (no bundle) refuses it the same way.
    for policy in [
        policy_with_bundle(&other_ca.pem, false),
        OutboundPolicy::required(),
    ] {
        let err = client(&policy, addr)
            .post(url(addr))
            .bearer_auth("service-token")
            .send()
            .await
            .expect_err("an untrusted certificate is refused");
        assert_eq!(tls_reason(&err), Some(TlsReason::NotTrusted), "{err:?}");
        assert_eq!(TlsReason::NotTrusted.as_str(), "certificate not trusted");
    }
    assert_eq!(
        hits.load(Ordering::SeqCst),
        0,
        "no request, so no credential"
    );
}

#[tokio::test]
async fn a_wrong_host_name_is_refused() {
    let ca = ca("trusted");
    let (cert, key) = leaf(&ca, &["other.test"], None);
    let (addr, hits) = tls_stub(cert, key, ok_reply("{}")).await;
    let policy = policy_with_bundle(&ca.pem, false);
    let err = client(&policy, addr)
        .post(url(addr))
        .send()
        .await
        .expect_err("a name mismatch is refused");
    assert_eq!(tls_reason(&err), Some(TlsReason::NameMismatch), "{err:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn an_expired_certificate_is_refused() {
    let ca = ca("trusted");
    let (cert, key) = leaf(&ca, &[HOST], Some(((2019, 1, 1), (2020, 1, 1))));
    let (addr, hits) = tls_stub(cert, key, ok_reply("{}")).await;
    let policy = policy_with_bundle(&ca.pem, false);
    let err = client(&policy, addr)
        .post(url(addr))
        .send()
        .await
        .expect_err("an expired certificate is refused");
    assert_eq!(tls_reason(&err), Some(TlsReason::Expired), "{err:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn a_certificate_not_yet_valid_is_refused() {
    let ca = ca("trusted");
    let (cert, key) = leaf(&ca, &[HOST], Some(((2090, 1, 1), (2091, 1, 1))));
    let (addr, hits) = tls_stub(cert, key, ok_reply("{}")).await;
    let policy = policy_with_bundle(&ca.pem, false);
    let err = client(&policy, addr)
        .post(url(addr))
        .send()
        .await
        .expect_err("a not-yet-valid certificate is refused");
    assert_eq!(tls_reason(&err), Some(TlsReason::NotYetValid), "{err:?}");
    assert_eq!(hits.load(Ordering::SeqCst), 0);
}

/// No fallback: a plain-HTTP peer behind an `https://` URL is a handshake
/// failure, and no plaintext request is ever written to it.
#[tokio::test]
async fn a_plaintext_peer_behind_an_https_url_is_a_handshake_failure() {
    let (addr, hits) = plain_stub(ok_reply("{}")).await;
    for policy in [
        OutboundPolicy::required(),
        OutboundPolicy::plaintext_allowed(),
    ] {
        let err = client(&policy, addr)
            .post(url(addr))
            .bearer_auth("service-token")
            .send()
            .await
            .expect_err("no plaintext fallback");
        assert_eq!(
            tls_reason(&err),
            Some(TlsReason::HandshakeFailed),
            "{err:?}"
        );
    }
    assert_eq!(hits.load(Ordering::SeqCst), 0, "no plaintext request");
}

/// One port, both protocols, as a peer that downgrades on the same host and
/// port would be: a connection that opens with a TLS ClientHello gets the TLS
/// side and `tls_reply`; any other connection is read as plain HTTP, counted,
/// and its `Authorization` header recorded.
struct DualStub {
    addr: SocketAddr,
    tls_hits: Arc<AtomicUsize>,
    plain_hits: Arc<AtomicUsize>,
    plain_auth: Arc<std::sync::Mutex<Vec<String>>>,
}

async fn dual_stub(
    cert: CertificateDer<'static>,
    key: PrivateKeyDer<'static>,
    tls_reply: impl FnOnce(SocketAddr) -> String,
) -> DualStub {
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(vec![cert], key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let stub = DualStub {
        addr: listener.local_addr().unwrap(),
        tls_hits: Arc::new(AtomicUsize::new(0)),
        plain_hits: Arc::new(AtomicUsize::new(0)),
        plain_auth: Arc::new(std::sync::Mutex::new(Vec::new())),
    };
    let tls_reply = tls_reply(stub.addr);
    let (tls_hits, plain_hits, plain_auth) = (
        stub.tls_hits.clone(),
        stub.plain_hits.clone(),
        stub.plain_auth.clone(),
    );
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                return;
            };
            let (acceptor, tls_reply) = (acceptor.clone(), tls_reply.clone());
            let (tls_hits, plain_hits, plain_auth) =
                (tls_hits.clone(), plain_hits.clone(), plain_auth.clone());
            tokio::spawn(async move {
                let mut first = [0u8; 1];
                if tcp.peek(&mut first).await.unwrap_or(0) != 1 {
                    return;
                }
                if first[0] == 0x16 {
                    let Ok(mut tls) = acceptor.accept(tcp).await else {
                        return;
                    };
                    if read_request(&mut tls).await {
                        tls_hits.fetch_add(1, Ordering::SeqCst);
                        let _ = tls.write_all(tls_reply.as_bytes()).await;
                        let _ = tls.shutdown().await;
                    }
                    return;
                }
                if let Some(head) = read_head(&mut tcp).await {
                    plain_hits.fetch_add(1, Ordering::SeqCst);
                    for line in head.lines() {
                        if line.to_ascii_lowercase().starts_with("authorization:") {
                            plain_auth.lock().unwrap().push(line.to_string());
                        }
                    }
                }
                let _ = tcp.write_all(ok_reply("{}").as_bytes()).await;
                let _ = tcp.shutdown().await;
            });
        }
    });
    stub
}

/// The request head as text, or `None` if the connection ends first.
async fn read_head(io: &mut (impl AsyncReadExt + Unpin)) -> Option<String> {
    let mut buf = Vec::new();
    let mut chunk = [0u8; 1024];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        match io.read(&mut chunk).await {
            Ok(0) | Err(_) => return None,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
    Some(String::from_utf8_lossy(&buf).into_owned())
}

fn redirect_to(location: &str) -> String {
    format!(
        "HTTP/1.1 302 Found\r\nlocation: {location}\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
    )
}

/// No downgrade: a governed client follows no redirect under either setting.
/// The peer answers an `https://` call with a redirect to `http://` on the
/// same host and port, the case where reqwest would keep the
/// `Authorization` header. The redirect comes back as the response, and the
/// plain side never sees a request or the bearer.
#[tokio::test]
async fn a_redirect_to_plain_http_on_the_same_host_and_port_is_not_followed() {
    let ca = ca("trusted");
    let (cert, key) = leaf(&ca, &[HOST], None);
    let stub = dual_stub(cert, key, |addr| {
        redirect_to(&format!("http://{HOST}:{}/v1/x", addr.port()))
    })
    .await;
    for optional in [false, true] {
        let policy = policy_with_bundle(&ca.pem, optional);
        let response = client(&policy, stub.addr)
            .get(url(stub.addr))
            .bearer_auth("service-token")
            .send()
            .await
            .expect("the redirect answer itself is the response");
        assert_eq!(
            response.status(),
            reqwest::StatusCode::FOUND,
            "optional={optional}"
        );
    }
    assert_eq!(
        stub.tls_hits.load(Ordering::SeqCst),
        2,
        "both https calls were made"
    );
    assert_eq!(
        stub.plain_hits.load(Ordering::SeqCst),
        0,
        "no http request followed"
    );
    assert!(
        stub.plain_auth.lock().unwrap().is_empty(),
        "no bearer in clear text"
    );

    // Control: the stub does detect the leak. A plain reqwest client trusting
    // the same CA, with reqwest's default redirect policy and no HTTPS-only
    // rule (what neither outbound builder may hand out), follows the
    // downgrade and sends the bearer in clear text.
    let leaky = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(ca.pem.as_bytes()).unwrap())
        .resolve(HOST, stub.addr)
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let followed = leaky
        .get(url(stub.addr))
        .bearer_auth("service-token")
        .send()
        .await
        .unwrap_or_else(|e| {
            panic!(
                "{e:?} tls={} plain={}",
                stub.tls_hits.load(Ordering::SeqCst),
                stub.plain_hits.load(Ordering::SeqCst)
            )
        });
    assert!(followed.status().is_success());
    assert_eq!(stub.plain_hits.load(Ordering::SeqCst), 1);
    assert_eq!(
        stub.plain_auth.lock().unwrap().as_slice(),
        ["authorization: Bearer service-token"]
    );
}

/// `required` refuses an `http://` URL in the client itself, before any
/// connection; `optional` accepts it and still verifies `https://` in full.
#[tokio::test]
async fn optional_accepts_plain_http_and_still_verifies_https() {
    let (plain_addr, plain_hits) = plain_stub(ok_reply("{}")).await;
    let plain_url = format!("http://127.0.0.1:{}/v1/x", plain_addr.port());

    let required = OutboundPolicy::required();
    assert!(client(&required, plain_addr)
        .get(&plain_url)
        .send()
        .await
        .is_err());
    assert_eq!(plain_hits.load(Ordering::SeqCst), 0);

    let optional = OutboundPolicy::plaintext_allowed();
    let ok = client(&optional, plain_addr)
        .get(&plain_url)
        .send()
        .await
        .expect("optional reaches a plain http target");
    assert!(ok.status().is_success());
    assert_eq!(plain_hits.load(Ordering::SeqCst), 1);

    let stub_ca = ca("stub");
    let (cert, key) = leaf(&stub_ca, &[HOST], None);
    let (addr, hits) = tls_stub(cert, key, ok_reply("{}")).await;
    let err = client(&optional, addr)
        .get(url(addr))
        .send()
        .await
        .expect_err("optional does not relax verification");
    assert_eq!(tls_reason(&err), Some(TlsReason::NotTrusted));
    assert_eq!(hits.load(Ordering::SeqCst), 0);
    // With the bundle, the same peer is trusted under optional too.
    let optional_bundled = policy_with_bundle(&stub_ca.pem, true);
    assert!(optional_bundled.allows_plaintext());
    assert!(client(&optional_bundled, addr)
        .get(url(addr))
        .send()
        .await
        .is_ok());
}

fn lens_spec(endpoint: &str) -> munarium_providers::ProviderSpec {
    munarium_providers::parse_provider_config(&format!(
        "apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {{name: lens}}
spec:
  provider: openai-compatible
  endpoint: {endpoint}
  models:
    embed: [e]
  inference: {{embedDimensions: 4}}
  budgets: {{dailyTotalTokens: 1000}}
"
    ))
    .unwrap()
    .spec
}

/// The inference client is the builder's: a bundled CA is trusted, an
/// untrusted peer is recorded with its TLS reason and receives nothing.
#[tokio::test]
async fn the_inference_client_uses_the_builder_and_reports_the_tls_reason() {
    let ca = ca("trusted");
    let (cert, key) = leaf(&ca, &["localhost"], None);
    let models = r#"{"object":"list","data":[{"id":"e"}]}"#;
    let (addr, hits) = tls_stub(cert, key, ok_reply(models)).await;
    let spec = lens_spec(&format!("https://localhost:{}", addr.port()));
    let deadline = || Instant::now() + Duration::from_secs(10);

    let trusted =
        OpenAiCompatibleEndpoint::new(&spec, &policy_with_bundle(&ca.pem, false)).unwrap();
    let found = trusted.models(deadline()).await.expect("trusted endpoint");
    assert_eq!(found.len(), 1);
    assert_eq!(hits.load(Ordering::SeqCst), 1);

    let untrusted = OpenAiCompatibleEndpoint::new(&spec, &OutboundPolicy::required()).unwrap();
    let failure = untrusted.models(deadline()).await.expect_err("untrusted");
    assert_eq!(failure.reason, TlsReason::NotTrusted.code());
    assert_eq!(hits.load(Ordering::SeqCst), 1, "nothing more reached it");
}

/// A plain `http://` endpoint: refused when the governed client is built
/// under `required` (the call-time refusal of a configuration stored before
/// the upgrade), so no connection is made; accepted under `optional`.
#[tokio::test]
async fn a_plain_http_inference_endpoint_is_refused_before_any_connection() {
    let (addr, hits) = plain_stub(ok_reply(r#"{"data":[]}"#)).await;
    let spec = lens_spec(&format!("http://127.0.0.1:{}", addr.port()));
    // The configuration itself parses: a stored row is still readable.
    let err = OpenAiCompatibleEndpoint::new(&spec, &OutboundPolicy::required())
        .err()
        .expect("refused under required")
        .to_string();
    assert!(err.contains("MUNARIUM_OUTBOUND_TLS=optional"), "{err}");
    assert!(
        munarium_providers::openai_compatible::check_endpoint_policy(
            &spec,
            &OutboundPolicy::required()
        )
        .is_err()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let optional =
        OpenAiCompatibleEndpoint::new(&spec, &OutboundPolicy::plaintext_allowed()).unwrap();
    optional
        .models(Instant::now() + Duration::from_secs(10))
        .await
        .expect("optional reaches it");
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}
