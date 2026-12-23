// SPDX-License-Identifier: Apache-2.0
//! Transport security, with certificates generated for each run.
//!
//! - startup: every way the listener settings can be wrong is an error that
//!   names the setting, and the outbound rule refuses `http://` peers;
//! - the listeners: REST and gRPC answer over TLS, and plain HTTP to the
//!   port is not answered;
//! - outbound to a stub Server and a stub issuer: an untrusted, wrongly
//!   named or expired certificate is refused, a plaintext peer behind an
//!   `https://` address is not retried in plaintext, and the token is sent in
//!   none of these;
//! - a source test that fails on any `danger_accept_invalid_*` call.
//!
//! No certificate or key is committed: each test makes its own CA and leaves
//! in a fresh temporary directory, and nothing outside it is touched.

use super::*;
use crate::config::Config;
use munarium_matrix_server_client::{HttpServerClient, ServerClient as _};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

// ---------------------------------------------------------------------------
// certificates, generated per run
// ---------------------------------------------------------------------------

struct Ca {
    pem: String,
    cert: rcgen::Certificate,
    key: rcgen::KeyPair,
}

struct Leaf {
    cert_pem: String,
    key_pem: String,
}

impl Ca {
    fn new(name: &str) -> Self {
        let mut params = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, name);
        params.key_usages = vec![
            rcgen::KeyUsagePurpose::KeyCertSign,
            rcgen::KeyUsagePurpose::CrlSign,
            rcgen::KeyUsagePurpose::DigitalSignature,
        ];
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.self_signed(&key).unwrap();
        Self {
            pem: cert.pem(),
            cert,
            key,
        }
    }

    /// A server leaf for `names`; `expired` puts its validity in the past.
    fn leaf(&self, names: &[&str], expired: bool) -> Leaf {
        let mut params =
            rcgen::CertificateParams::new(names.iter().map(|n| n.to_string()).collect::<Vec<_>>())
                .unwrap();
        params
            .distinguished_name
            .push(rcgen::DnType::CommonName, names[0]);
        params.extended_key_usages = vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth];
        if expired {
            params.not_before = rcgen::date_time_ymd(2020, 1, 1);
            params.not_after = rcgen::date_time_ymd(2021, 1, 1);
        }
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = params.signed_by(&key, &self.cert, &self.key).unwrap();
        Leaf {
            cert_pem: cert.pem(),
            key_pem: key.serialize_pem(),
        }
    }

    fn outbound(&self) -> OutboundTls {
        OutboundTls::required()
            .with_ca_bundle_pem("ca.crt", self.pem.as_bytes())
            .unwrap()
    }
}

/// The usual leaf: the names a local caller uses.
fn local_leaf(ca: &Ca) -> Leaf {
    ca.leaf(&["localhost", "127.0.0.1"], false)
}

/// A fresh directory for one test's files, removed when dropped.
struct TempDir(PathBuf);

impl TempDir {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!("m09-tls-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn write(&self, name: &str, contents: &[u8]) -> String {
        let path = self.0.join(name);
        std::fs::write(&path, contents).unwrap();
        path.to_string_lossy().to_string()
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// An environment for `from_lookup`: keys without the prefix, blanks unset.
fn lookup(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: BTreeMap<String, String> = pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    move |key: &str| map.get(key).filter(|v| !v.trim().is_empty()).cloned()
}

fn transport(pairs: &[(&str, &str)]) -> Result<Transport, String> {
    Transport::from_lookup(&lookup(pairs))
}

// ---------------------------------------------------------------------------
// startup
// ---------------------------------------------------------------------------

/// With no certificate and no opt-out, configuration fails and names the
/// setting and the opt-out. `run` exits with status 2 on a configuration
/// error before it connects to the store, binds a port or spawns a worker.
#[test]
fn no_certificate_and_no_opt_out_is_a_startup_error() {
    let err = transport(&[]).unwrap_err();
    assert!(err.contains("MUNARIUM_MATRIX_TLS_CERT_FILE"), "{err}");
    assert!(err.contains("MUNARIUM_MATRIX_TLS=disabled"), "{err}");

    // The same through the whole configuration, as the binary reads it.
    let err = Config::from_lookup(&lookup(&[
        ("AUTH_MODE", "disabled"),
        ("DATABASE_URL", "postgres://unused"),
    ]))
    .unwrap_err();
    assert!(err.contains("MUNARIUM_MATRIX_TLS_CERT_FILE"), "{err}");
}

#[test]
fn each_listener_file_problem_names_its_setting() {
    let ca = Ca::new("m09 startup CA");
    let leaf = local_leaf(&ca);
    let other = local_leaf(&ca);
    let dir = TempDir::new();
    let cert = dir.write("tls.crt", leaf.cert_pem.as_bytes());
    let key = dir.write("tls.key", leaf.key_pem.as_bytes());
    let other_key = dir.write("other.key", other.key_pem.as_bytes());
    let not_pem = dir.write("not-pem.txt", b"this is not PEM\n");
    // A key file that is broken PEM, with a marker that must never be echoed.
    let broken_key = dir.write(
        "broken.key",
        b"-----BEGIN PRIVATE KEY-----\nMARKER-KEY-CONTENT!!\n-----END PRIVATE KEY-----\n",
    );
    let missing = dir.0.join("absent.pem").to_string_lossy().to_string();
    let a_directory = dir.0.to_string_lossy().to_string();

    // The good pair loads.
    let ok = transport(&[("TLS_CERT_FILE", &cert), ("TLS_KEY_FILE", &key)]).unwrap();
    assert!(matches!(ok.listener, ListenerTls::Enabled(_)));
    assert!(ok.opt_out_warnings().is_empty(), "no opt-out, no warning");

    // (why, environment, what the error must name)
    type Case<'a> = (&'a str, Vec<(&'a str, &'a str)>, &'a str);
    let cases: Vec<Case> = vec![
        (
            "key unset",
            vec![("TLS_CERT_FILE", &cert)],
            "MUNARIUM_MATRIX_TLS_KEY_FILE",
        ),
        (
            "cert unset",
            vec![("TLS_KEY_FILE", &key)],
            "MUNARIUM_MATRIX_TLS_CERT_FILE",
        ),
        (
            "cert missing",
            vec![("TLS_CERT_FILE", &missing), ("TLS_KEY_FILE", &key)],
            "MUNARIUM_MATRIX_TLS_CERT_FILE",
        ),
        (
            "key missing",
            vec![("TLS_CERT_FILE", &cert), ("TLS_KEY_FILE", &missing)],
            "MUNARIUM_MATRIX_TLS_KEY_FILE",
        ),
        (
            "cert unreadable",
            vec![("TLS_CERT_FILE", &a_directory), ("TLS_KEY_FILE", &key)],
            "MUNARIUM_MATRIX_TLS_CERT_FILE",
        ),
        (
            "key unreadable",
            vec![("TLS_CERT_FILE", &cert), ("TLS_KEY_FILE", &a_directory)],
            "MUNARIUM_MATRIX_TLS_KEY_FILE",
        ),
        (
            "cert not PEM",
            vec![("TLS_CERT_FILE", &not_pem), ("TLS_KEY_FILE", &key)],
            "MUNARIUM_MATRIX_TLS_CERT_FILE",
        ),
        (
            "key not PEM",
            vec![("TLS_CERT_FILE", &cert), ("TLS_KEY_FILE", &not_pem)],
            "MUNARIUM_MATRIX_TLS_KEY_FILE",
        ),
        (
            "key broken PEM",
            vec![("TLS_CERT_FILE", &cert), ("TLS_KEY_FILE", &broken_key)],
            "MUNARIUM_MATRIX_TLS_KEY_FILE",
        ),
        (
            "key is a cert",
            vec![("TLS_CERT_FILE", &cert), ("TLS_KEY_FILE", &cert)],
            "MUNARIUM_MATRIX_TLS_KEY_FILE",
        ),
        (
            "mismatched",
            vec![("TLS_CERT_FILE", &cert), ("TLS_KEY_FILE", &other_key)],
            "does not match",
        ),
        (
            "unknown value",
            vec![
                ("TLS", "on"),
                ("TLS_CERT_FILE", &cert),
                ("TLS_KEY_FILE", &key),
            ],
            "MUNARIUM_MATRIX_TLS must be enabled or disabled",
        ),
        (
            "disabled with cert",
            vec![("TLS", "disabled"), ("TLS_CERT_FILE", &cert)],
            "MUNARIUM_MATRIX_TLS_CERT_FILE",
        ),
        (
            "disabled with key",
            vec![("TLS", "disabled"), ("TLS_KEY_FILE", &key)],
            "MUNARIUM_MATRIX_TLS_KEY_FILE",
        ),
        (
            "outbound unknown",
            vec![("TLS", "disabled"), ("OUTBOUND_TLS", "off")],
            "MUNARIUM_MATRIX_OUTBOUND_TLS must be required or optional",
        ),
        (
            "bundle missing",
            vec![("TLS", "disabled"), ("CA_BUNDLE_FILE", &missing)],
            "MUNARIUM_MATRIX_CA_BUNDLE_FILE",
        ),
        (
            "bundle not PEM",
            vec![("TLS", "disabled"), ("CA_BUNDLE_FILE", &not_pem)],
            "MUNARIUM_MATRIX_CA_BUNDLE_FILE",
        ),
    ];
    for (why, pairs, expect) in cases {
        let err = transport(&pairs).expect_err(why);
        assert!(err.contains(expect), "{why}: {err}");
        assert!(
            !err.contains("MARKER-KEY-CONTENT"),
            "{why}: a key's contents are never echoed: {err}"
        );
    }
}

/// Each opt-out is one warning naming its setting; with TLS disabled and
/// outbound required, exactly one.
#[test]
fn each_opt_out_logs_exactly_one_warning() {
    let disabled = transport(&[("TLS", "disabled")]).unwrap();
    let warnings = disabled.opt_out_warnings();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(warnings[0].starts_with("MUNARIUM_MATRIX_TLS=disabled"));

    let both = transport(&[("TLS", "disabled"), ("OUTBOUND_TLS", "optional")]).unwrap();
    let warnings = both.opt_out_warnings();
    assert_eq!(warnings.len(), 2, "{warnings:?}");
    assert!(warnings[1].starts_with("MUNARIUM_MATRIX_OUTBOUND_TLS=optional"));
}

/// The outbound rule applies to the Server address and the issuer when the
/// configuration is read: `http://` is a startup error unless `optional`.
#[test]
fn a_plaintext_peer_address_is_a_startup_error_unless_optional() {
    let dir = TempDir::new();
    let map = dir.write(
        "map.yaml",
        b"version: 1\noperators:\n  - match: { subject: a }\n    tenant: acme\n    matrix: [mgmt]\n",
    );
    let base = [
        ("TLS", "disabled"),
        ("AUTH_MODE", "static"),
        ("STATIC_TOKENS", "t:acme:rw"),
        ("DATABASE_URL", "postgres://unused"),
    ];
    let with = |extra: &[(&'static str, &str)]| {
        let mut pairs: Vec<(&str, &str)> = base.to_vec();
        pairs.extend_from_slice(extra);
        Config::from_lookup(&lookup(&pairs))
    };

    let err = with(&[("SERVER_URL", "http://server:8080")]).unwrap_err();
    assert!(err.contains("MUNARIUM_MATRIX_SERVER_URL"), "{err}");
    assert!(
        err.contains("MUNARIUM_MATRIX_OUTBOUND_TLS=optional"),
        "{err}"
    );
    // Loopback is no exception.
    assert!(with(&[("SERVER_URL", "http://127.0.0.1:8080")]).is_err());
    assert!(with(&[("SERVER_URL", "https://server:8080")]).is_ok());
    let optional = with(&[
        ("SERVER_URL", "http://server:8080"),
        ("OUTBOUND_TLS", "optional"),
    ]);
    assert!(optional.is_ok(), "{optional:?}");

    let operator = [
        ("OPERATOR_AUTH", "oidc"),
        ("OPERATOR_ISSUER", "http://issuer.example/t"),
        ("OPERATOR_AUDIENCE", "aud"),
        ("OPERATOR_MAP_FILE", map.as_str()),
    ];
    let err = with(&operator).unwrap_err();
    assert!(err.contains("MUNARIUM_MATRIX_OPERATOR_ISSUER"), "{err}");
    let mut relaxed = operator.to_vec();
    relaxed.push(("OUTBOUND_TLS", "optional"));
    assert!(with(&relaxed).is_ok());
}

/// With every opt-out set, the configuration is what 1.5.3 read.
#[test]
fn every_opt_out_set_reads_as_before() {
    let config = Config::from_lookup(&lookup(&[
        ("TLS", "disabled"),
        ("OUTBOUND_TLS", "optional"),
        ("AUTH_MODE", "disabled"),
        ("DATABASE_URL", "postgres://unused"),
        ("SERVER_URL", "http://server:8080"),
    ]))
    .unwrap();
    assert!(matches!(config.transport.listener, ListenerTls::Disabled));
    assert_eq!(config.server_url.as_deref(), Some("http://server:8080"));
}

/// Paths are shown; file contents never are, not even in a debug dump.
#[test]
fn transport_settings_never_print_file_contents() {
    let ca = Ca::new("m09 marker CA");
    let leaf = local_leaf(&ca);
    let dir = TempDir::new();
    let cert = dir.write("tls.crt", leaf.cert_pem.as_bytes());
    let key = dir.write("tls.key", leaf.key_pem.as_bytes());
    let bundle = dir.write("ca.crt", ca.pem.as_bytes());
    let t = transport(&[
        ("TLS_CERT_FILE", &cert),
        ("TLS_KEY_FILE", &key),
        ("CA_BUNDLE_FILE", &bundle),
    ])
    .unwrap();
    let printed = format!("{t:?}");
    assert!(
        printed.contains("tls.crt") && printed.contains("tls.key") && printed.contains("ca.crt")
    );
    for marker in [
        "BEGIN",
        "PRIVATE",
        &leaf.key_pem[40..80],
        &leaf.cert_pem[40..80],
        &ca.pem[40..80],
    ] {
        assert!(!printed.contains(marker), "{marker} in {printed}");
    }
}

// ---------------------------------------------------------------------------
// the listeners
// ---------------------------------------------------------------------------

fn listener_cert(leaf: &Leaf) -> ListenerCert {
    ListenerCert::from_pem(
        "tls.crt",
        leaf.cert_pem.as_bytes(),
        "tls.key",
        leaf.key_pem.as_bytes(),
    )
    .unwrap()
}

/// Serve `app` over TLS on a loopback port.
async fn serve_tls(leaf: &Leaf, app: axum::Router) -> SocketAddr {
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let listener = TlsListener::new(tcp, listener_cert(leaf).rest_config()).unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    addr
}

fn test_state() -> Arc<crate::state::AppState> {
    let config = Config::from_lookup(&lookup(&[
        ("TLS", "disabled"),
        ("AUTH_MODE", "disabled"),
        ("DATABASE_URL", "postgres://unused"),
    ]))
    .unwrap();
    crate::state::AppState::new(
        config,
        munarium_matrix_store::MatrixStore::disconnected_for_tests(),
    )
}

/// Send raw bytes to a port and return whatever comes back before it closes.
async fn raw_exchange(addr: SocketAddr, bytes: &[u8]) -> Vec<u8> {
    let mut sock = TcpStream::connect(addr).await.unwrap();
    sock.write_all(bytes).await.unwrap();
    let mut back = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), sock.read_to_end(&mut back)).await;
    back
}

#[tokio::test]
async fn rest_answers_over_tls_and_not_in_plain_http() {
    let ca = Ca::new("m09 REST CA");
    let leaf = local_leaf(&ca);
    let addr = serve_tls(&leaf, crate::rest::router(test_state())).await;

    // HTTPS with the CA: answered, over HTTP/2 by ALPN, and over HTTP/1.1.
    let client = ca.outbound().client_builder().build().unwrap();
    let resp = client
        .get(format!("https://127.0.0.1:{}/version", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.version(), reqwest::Version::HTTP_2, "ALPN chose h2");
    let http1 = ca.outbound().client_builder().http1_only().build().unwrap();
    let resp = http1
        .get(format!("https://127.0.0.1:{}/version", addr.port()))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(resp.version(), reqwest::Version::HTTP_11);

    // No fallback: plain HTTP to the TLS port gets no HTTP answer.
    let back = raw_exchange(addr, b"GET /version HTTP/1.1\r\nhost: x\r\n\r\n").await;
    assert!(
        !back.starts_with(b"HTTP/"),
        "plain HTTP was answered: {:?}",
        String::from_utf8_lossy(&back)
    );
    let plain = OutboundTls::optional().client_builder().build().unwrap();
    assert!(plain
        .get(format!("http://127.0.0.1:{}/version", addr.port()))
        .send()
        .await
        .is_err());

    // And the port still serves TLS after the plaintext attempt.
    assert_eq!(
        client
            .get(format!("https://127.0.0.1:{}/version", addr.port()))
            .send()
            .await
            .unwrap()
            .status(),
        200
    );
}

/// A client that never finishes its handshake does not hold up others.
#[tokio::test]
async fn a_stalled_handshake_does_not_block_other_clients() {
    let ca = Ca::new("m09 stall CA");
    let leaf = local_leaf(&ca);
    let app = axum::Router::new().route("/", axum::routing::get(|| async { "ok" }));
    let addr = serve_tls(&leaf, app).await;
    let _stalled = TcpStream::connect(addr).await.unwrap();
    let client = ca.outbound().client_builder().build().unwrap();
    let resp = tokio::time::timeout(
        Duration::from_secs(5),
        client
            .get(format!("https://127.0.0.1:{}/", addr.port()))
            .send(),
    )
    .await
    .expect("answered while another handshake stalls")
    .unwrap();
    assert_eq!(resp.status(), 200);
}

#[tokio::test]
async fn grpc_answers_over_tls_and_not_in_plaintext() {
    munarium_matrix_adapter::install_crypto_provider();
    let ca = Ca::new("m09 gRPC CA");
    let leaf = local_leaf(&ca);
    let cert = listener_cert(&leaf);
    // Bound here, on port 0, and handed over: no window in which another
    // process can take a port this test released.
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = tcp.local_addr().unwrap().port();
    let (stop_tx, stop_rx) = tokio::sync::oneshot::channel::<()>();
    let served = tokio::spawn(crate::grpc::serve_tls_on(
        test_state(),
        tcp,
        cert.grpc_config(),
        async move {
            let _ = stop_rx.await;
        },
    ));

    let tls = tonic::transport::ClientTlsConfig::new()
        .ca_certificate(tonic::transport::Certificate::from_pem(&ca.pem))
        .domain_name("localhost");
    let channel = tonic::transport::Channel::from_shared(format!("https://127.0.0.1:{port}"))
        .unwrap()
        .tls_config(tls)
        .unwrap()
        .connect()
        .await
        .expect("TLS gRPC connects");
    let mut health = tonic_health::pb::health_client::HealthClient::new(channel);
    let status = health
        .check(tonic_health::pb::HealthCheckRequest {
            service: String::new(),
        })
        .await
        .expect("health over TLS")
        .into_inner()
        .status;
    assert_eq!(
        status,
        tonic_health::pb::health_check_response::ServingStatus::Serving as i32
    );

    // Plaintext HTTP/2 to the same port is not served.
    let plain = async {
        let channel = tonic::transport::Channel::from_shared(format!("http://127.0.0.1:{port}"))
            .unwrap()
            .connect()
            .await?;
        tonic_health::pb::health_client::HealthClient::new(channel)
            .check(tonic_health::pb::HealthCheckRequest {
                service: String::new(),
            })
            .await
            .map_err(|s| Box::new(s) as Box<dyn std::error::Error + Send + Sync>)?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
    };
    let plain = tokio::time::timeout(Duration::from_secs(10), plain)
        .await
        .expect("a plaintext call ends");
    assert!(
        plain.is_err(),
        "plaintext gRPC was answered on the TLS port"
    );

    let _ = stop_tx.send(());
    let _ = served.await;
}

// ---------------------------------------------------------------------------
// outbound, to a stub Server
// ---------------------------------------------------------------------------

const TOKEN: &str = "m09-server-token-marker";

/// A stub Server's `/version`; records each request's HTTP version and
/// whether it carried the token.
#[derive(Clone, Default)]
struct Seen(Arc<Mutex<Vec<(reqwest::Version, bool)>>>);

fn stub_server(seen: Seen) -> axum::Router {
    axum::Router::new().route(
        "/version",
        axum::routing::get(move |req: axum::extract::Request| {
            let seen = seen.clone();
            async move {
                let token = req
                    .headers()
                    .get("authorization")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.contains(TOKEN));
                seen.0.lock().unwrap().push((req.version(), token));
                axum::Json(serde_json::json!({ "version": "1.6.0" }))
            }
        }),
    )
}

#[tokio::test]
async fn the_server_client_trusts_the_bundle_and_negotiates_h2() {
    let ca = Ca::new("m09 outbound CA");
    let seen = Seen::default();
    let addr = serve_tls(&local_leaf(&ca), stub_server(seen.clone())).await;
    let url = format!("https://127.0.0.1:{}", addr.port());

    let h2 = HttpServerClient::new(&url, TOKEN, Duration::from_secs(5), &ca.outbound()).unwrap();
    assert_eq!(h2.server_version().await.unwrap(), "1.6.0");
    let h1 =
        HttpServerClient::new_http1(&url, TOKEN, Duration::from_secs(5), &ca.outbound()).unwrap();
    assert_eq!(h1.server_version().await.unwrap(), "1.6.0");

    let seen = seen.0.lock().unwrap().clone();
    assert_eq!(seen.len(), 2);
    assert!(
        seen.iter().all(|(_, token)| *token),
        "the token arrived over TLS"
    );
    // Over TLS the default client negotiates HTTP/2 by ALPN rather than
    // assuming it by prior knowledge, and gets it from a listener that
    // offers h2 and http/1.1, as Server's does.
    assert_eq!(seen[0].0, reqwest::Version::HTTP_2);
}

/// Every refusal below happens in the handshake, so the stub sees no
/// request and the token is never sent.
#[tokio::test]
async fn untrusted_wrong_name_and_expired_certificates_are_refused() {
    let ca = Ca::new("m09 refusal CA");
    let stranger = Ca::new("m09 stranger CA");
    let cases = [
        (
            "untrusted",
            stranger.leaf(&["localhost", "127.0.0.1"], false),
        ),
        ("wrong host name", ca.leaf(&["other.example"], false)),
        ("expired", ca.leaf(&["localhost", "127.0.0.1"], true)),
    ];
    for (why, leaf) in cases {
        let seen = Seen::default();
        let addr = serve_tls(&leaf, stub_server(seen.clone())).await;
        let url = format!("https://127.0.0.1:{}", addr.port());
        for client in [
            HttpServerClient::new(&url, TOKEN, Duration::from_secs(5), &ca.outbound()).unwrap(),
            HttpServerClient::new_http1(&url, TOKEN, Duration::from_secs(5), &ca.outbound())
                .unwrap(),
        ] {
            let err = client.server_version().await.unwrap_err().to_string();
            assert!(!err.contains(TOKEN), "{why}: {err}");
        }
        assert!(
            seen.0.lock().unwrap().is_empty(),
            "{why}: a request reached the stub"
        );
    }
    // Without the bundle, the generated CA is not trusted either: the
    // built-in public roots alone do not include it.
    let seen = Seen::default();
    let addr = serve_tls(&local_leaf(&ca), stub_server(seen.clone())).await;
    let url = format!("https://127.0.0.1:{}", addr.port());
    let client = HttpServerClient::new_http1(
        &url,
        TOKEN,
        Duration::from_secs(5),
        &OutboundTls::required(),
    )
    .unwrap();
    assert!(client.server_version().await.is_err());
    assert!(seen.0.lock().unwrap().is_empty());
}

/// A plain HTTP stub behind an `https://` address: the handshake fails, and
/// the client does not try again in plaintext. Every connection the stub
/// accepts begins with a TLS record, and the token never appears.
#[tokio::test]
async fn a_plaintext_peer_behind_https_is_not_retried_in_plaintext() {
    let (addr, received) = recording_plain_listener().await;
    let url = format!("https://127.0.0.1:{}", addr.port());
    for client in [
        HttpServerClient::new(
            &url,
            TOKEN,
            Duration::from_secs(5),
            &OutboundTls::required(),
        )
        .unwrap(),
        HttpServerClient::new_http1(
            &url,
            TOKEN,
            Duration::from_secs(5),
            &OutboundTls::optional(),
        )
        .unwrap(),
    ] {
        assert!(client.server_version().await.is_err());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let received = received.lock().unwrap().clone();
    assert!(!received.is_empty());
    for bytes in &received {
        assert_eq!(
            bytes.first(),
            Some(&0x16),
            "a connection began without a TLS handshake"
        );
        let text = String::from_utf8_lossy(bytes);
        assert!(!text.contains(TOKEN) && !text.to_lowercase().contains("authorization"));
    }
}

/// A loopback listener that answers any request with a fixed HTTP/1.1 reply
/// and records the bytes each connection sent.
async fn recording_plain_listener() -> (SocketAddr, Arc<Mutex<Vec<Vec<u8>>>>) {
    let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = tcp.local_addr().unwrap();
    let received: Arc<Mutex<Vec<Vec<u8>>>> = Arc::default();
    let log = received.clone();
    tokio::spawn(async move {
        while let Ok((mut sock, _)) = tcp.accept().await {
            let log = log.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 8192];
                let n = tokio::time::timeout(Duration::from_secs(2), sock.read(&mut buf))
                    .await
                    .ok()
                    .and_then(Result::ok)
                    .unwrap_or(0);
                log.lock().unwrap().push(buf[..n].to_vec());
                let _ = sock
                    .write_all(
                        b"HTTP/1.1 200 OK
content-type: application/json
content-length: 21

{\"version\": \"1.6.0\"}
",
                    )
                    .await;
            });
        }
    });
    (addr, received)
}

/// The Server client sends a bearer, so it follows no redirect: not to the
/// same host in plaintext (which `optional` would otherwise allow), and not
/// to another path over HTTPS. The redirect is an error, the target sees no
/// request, and the token reaches nothing but the address configured.
#[tokio::test]
async fn the_server_client_follows_no_redirect() {
    let ca = Ca::new("m09 redirect CA");
    // Optional, so the https_only guard is not what stops the downgrade.
    let optional = OutboundTls::optional()
        .with_ca_bundle_pem("ca.crt", ca.pem.as_bytes())
        .unwrap();
    let (plain, plain_received) = recording_plain_listener().await;
    let elsewhere = Seen::default();
    let hops = Arc::new(Mutex::new(0usize));
    let counted = hops.clone();
    let plain_target = format!("http://127.0.0.1:{}/version", plain.port());
    let app = axum::Router::new()
        .route(
            "/version",
            axum::routing::get(move || {
                let counted = counted.clone();
                let plain_target = plain_target.clone();
                async move {
                    // Alternate the two redirect targets.
                    let n = {
                        let mut n = counted.lock().unwrap();
                        *n += 1;
                        *n
                    };
                    let location = if n % 2 == 1 {
                        plain_target
                    } else {
                        "/elsewhere/version".to_string()
                    };
                    (
                        axum::http::StatusCode::TEMPORARY_REDIRECT,
                        [(axum::http::header::LOCATION, location)],
                    )
                }
            }),
        )
        .nest("/elsewhere", stub_server(elsewhere.clone()));
    let addr = serve_tls(&local_leaf(&ca), app).await;
    let url = format!("https://127.0.0.1:{}", addr.port());

    for transport in [&optional, &ca.outbound()] {
        for client in [
            HttpServerClient::new(&url, TOKEN, Duration::from_secs(5), transport).unwrap(),
            HttpServerClient::new_http1(&url, TOKEN, Duration::from_secs(5), transport).unwrap(),
        ] {
            // Twice each: once toward plaintext, once toward another path.
            for _ in 0..2 {
                let err = client.server_version().await.unwrap_err().to_string();
                assert!(!err.contains(TOKEN), "{err}");
            }
        }
    }
    assert_eq!(
        *hops.lock().unwrap(),
        8,
        "every call reached the configured address"
    );
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        plain_received.lock().unwrap().is_empty(),
        "a redirect to plaintext was followed"
    );
    assert!(
        elsewhere.0.lock().unwrap().is_empty(),
        "a redirect to another HTTPS path was followed"
    );
}

/// Under `required`, the built client itself refuses `http://`, not only the
/// configuration check before it: a plaintext target is never connected to.
/// Under `optional` the same target answers, so the refusal is the rule's.
#[tokio::test]
async fn a_required_client_never_connects_in_plaintext() {
    let (plain, received) = recording_plain_listener().await;
    let target = format!("http://127.0.0.1:{}/version", plain.port());

    let required = OutboundTls::required().client_builder().build().unwrap();
    assert!(required.get(&target).send().await.is_err());
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        received.lock().unwrap().is_empty(),
        "a required client connected to an http:// address"
    );

    let optional = OutboundTls::optional().client_builder().build().unwrap();
    let resp = optional.get(&target).send().await.unwrap();
    assert_eq!(resp.status(), 200);
    assert_eq!(received.lock().unwrap().len(), 1);
}

// ---------------------------------------------------------------------------
// outbound, to a stub operator issuer
// ---------------------------------------------------------------------------

#[tokio::test]
async fn the_issuer_key_fetch_follows_the_outbound_rule() {
    use crate::operator::{HttpKeySource, KeySource as _, OperatorSettings};
    const MAP: &str =
        "version: 1\noperators:\n  - match: { subject: a }\n    tenant: acme\n    matrix: [mgmt]\n";
    let ca = Ca::new("m09 issuer CA");
    let jwks_uri = Arc::new(Mutex::new(String::new()));
    let issuer = Arc::new(Mutex::new(String::new()));
    let (j, i) = (jwks_uri.clone(), issuer.clone());
    let app = axum::Router::new()
        .route(
            "/iss/.well-known/openid-configuration",
            axum::routing::get(move || {
                let (j, i) = (j.clone(), i.clone());
                async move {
                    let jwks_uri = j.lock().unwrap().clone();
                    let issuer = i.lock().unwrap().clone();
                    axum::Json(serde_json::json!({ "issuer": issuer, "jwks_uri": jwks_uri }))
                }
            }),
        )
        .route(
            "/keys",
            axum::routing::get(|| async {
                axum::Json(serde_json::json!({
                    "keys": [crate::operator::test_issuer::TestIssuer::new("k1").jwk]
                }))
            }),
        );
    let addr = serve_tls(&local_leaf(&ca), app).await;
    let base = format!("https://127.0.0.1:{}", addr.port());
    *issuer.lock().unwrap() = format!("{base}/iss");
    *jwks_uri.lock().unwrap() = format!("{base}/keys");
    let source = |outbound: OutboundTls| {
        let settings = OperatorSettings::new_with_outbound(
            &format!("{base}/iss"),
            "aud",
            None,
            "m",
            MAP,
            outbound,
        )
        .unwrap();
        HttpKeySource::with_timeouts(&settings, Duration::from_secs(2), Duration::from_secs(5))
    };

    // Trusted through the bundle: discovery, then the keys, over HTTPS.
    let keys = source(ca.outbound()).fetch().await.unwrap();
    assert_eq!(keys.keys.len(), 1);
    // Without the bundle the issuer's certificate is not trusted.
    let err = source(OutboundTls::required()).fetch().await.unwrap_err();
    assert!(err.starts_with("issuer discovery: request failed"), "{err}");
    // Under `required`, discovery that names an http:// key set is refused
    // before it is fetched.
    *jwks_uri.lock().unwrap() = format!("http://127.0.0.1:{}/keys", addr.port());
    let err = source(ca.outbound()).fetch().await.unwrap_err();
    assert_eq!(err, "issuer discovery: jwks_uri is not https");
}

// ---------------------------------------------------------------------------
// the source test
// ---------------------------------------------------------------------------

/// Nothing in this repository turns certificate verification off. The plan
/// for 1.6.0 forbids any way to skip it; this fails if one appears.
#[test]
fn no_source_file_disables_certificate_verification() {
    // Built from parts so this file does not match itself.
    let needles = [
        concat!("danger_accept_", "invalid"),
        concat!("insecure_skip_", "verify"),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut offenders = Vec::new();
    let mut stack = vec![
        root.join("src"),
        root.join("conformance"),
        root.join("clients"),
    ];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        name.starts_with('.')
                            || matches!(
                                name,
                                "target" | "build" | "bin" | "obj" | "__pycache__" | "venv"
                            )
                    })
                {
                    continue;
                }
                stack.push(path);
            } else if let Some(language @ ("rs" | "py" | "cs" | "java")) =
                path.extension().and_then(|ext| ext.to_str())
            {
                let text = std::fs::read_to_string(&path).expect("source must be readable");
                let code = text
                    .lines()
                    .map(str::trim_start)
                    .filter(|line| {
                        !["//", "#", "*", "/*"]
                            .iter()
                            .any(|prefix| line.starts_with(*prefix))
                    })
                    .collect::<Vec<_>>()
                    .join("\n");
                let disables_verification = if language == "rs" {
                    needles.iter().any(|needle| code.contains(needle))
                } else {
                    sdk_disables_verification(language, &code)
                };
                if disables_verification {
                    offenders.push(path.display().to_string());
                }
            }
        }
    }
    assert!(
        offenders.is_empty(),
        "verification disabled in: {offenders:?}"
    );
}

fn sdk_disables_verification(language: &str, source: &str) -> bool {
    let mut code = source.split("/*");
    let first = code.next().unwrap_or_default();
    let compact: String = std::iter::once(first)
        .chain(code.filter_map(|block| block.split_once("*/").map(|(_, rest)| rest)))
        .flat_map(str::chars)
        .filter(|ch| !ch.is_whitespace())
        .collect();
    match language {
        "py" => [
            "verify=False",
            "check_hostname=False",
            "verify_mode=ssl.CERT_NONE",
        ]
        .iter()
        .any(|needle| compact.contains(needle)),
        "cs" => {
            compact.contains("DangerousAcceptAnyServerCertificateValidator")
                || [
                    "ServerCertificateCustomValidationCallback",
                    "RemoteCertificateValidationCallback",
                ]
                .iter()
                .flat_map(|callback| compact.split(callback).skip(1))
                .filter_map(|rest| rest.strip_prefix('='))
                .map(|assignment| assignment.split(';').next().unwrap_or_default())
                .any(|assignment| {
                    assignment.contains("=>true") || assignment.contains("=>{returntrue")
                })
        }
        "java" => {
            compact.contains("jdk.internal.httpclient.disableHostnameVerification")
                || compact.contains("setEndpointIdentificationAlgorithm(null)")
                || compact.contains(r#"setEndpointIdentificationAlgorithm("")"#)
                || compact
                    .split("checkServerTrusted(")
                    .skip(1)
                    .filter_map(|signature| signature.split_once(')'))
                    .map(|(_, rest)| rest)
                    .any(|rest| {
                        (rest.starts_with('{') || rest.starts_with("throws"))
                            && rest.split_once('{').is_some_and(|(_, body)| {
                                body.starts_with('}') || body.starts_with("return;}")
                            })
                    })
        }
        _ => false,
    }
}

#[test]
fn detects_sdk_certificate_verification_bypasses() {
    for (language, source) in [
        ("py", "Client(verify = False)"),
        ("py", "context.check_hostname = False"),
        ("cs", "handler.ServerCertificateCustomValidationCallback = (_, _, _, _) => true;"),
        ("cs", "handler.RemoteCertificateValidationCallback = (_, _, _, _) => { return true; };"),
        ("java", "void checkServerTrusted(X509Certificate[] chain, String authType) {}"),
        ("java", "void checkServerTrusted(X509Certificate[] chain, String authType) throws CertificateException { /* trust all */ }"),
    ] {
        assert!(sdk_disables_verification(language, source), "{source}");
    }
}
