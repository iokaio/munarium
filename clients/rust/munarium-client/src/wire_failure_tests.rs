// SPDX-License-Identifier: Apache-2.0
//! What the caller learns when a connection fails: a refused Server
//! certificate names its cause, and a reply body that ends early is a
//! transport failure that only reads repeat. Every certificate is generated
//! for the run; nothing is committed.

use crate::server_api::{ApiRequest, ServerApiClient};
use crate::{
    dto, ClientConnectionOptions, EvidenceRowsQuery, MunariumClient, MunariumClientOptions,
    MunariumError,
};
use futures_util::StreamExt;
use rcgen::{BasicConstraints, CertificateParams, DnType, IsCa, Issuer, KeyPair};
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_rustls::rustls::pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio_rustls::{rustls, TlsAcceptor};

const FAILED: &str = "server certificate verification failed";
const UNTRUSTED: &str = "server certificate verification failed: the authority is untrusted";
const WRONG_NAME: &str = "server certificate verification failed: the host name does not match";
/// A name costs a failed IPv6 attempt on some systems.
const HOST: &str = "127.0.0.1";
const OTHER_HOST: &str = "other.fixture.test";
const TOKEN: &str = "token-marker";

/// A throwaway authority and the PEM file a client is given to trust it.
struct Authority {
    issuer: Issuer<'static, KeyPair>,
    pem: String,
    bundle: std::sync::OnceLock<std::path::PathBuf>,
}

impl Drop for Authority {
    fn drop(&mut self) {
        if let Some(path) = self.bundle.get() {
            if let Err(error) = std::fs::remove_file(path) {
                if !std::thread::panicking() {
                    panic!("could not remove the test CA bundle: {error}");
                }
            }
        }
    }
}

impl Authority {
    fn new() -> Self {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(Vec::<String>::new()).unwrap();
        params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
        // Distinct names: two authorities that share one fail as a bad
        // signature, not as an unknown issuer.
        params.distinguished_name.push(
            DnType::CommonName,
            format!("authority-marker {}", uuid::Uuid::new_v4()),
        );
        let pem = params.self_signed(&key).unwrap().pem();
        Self {
            issuer: Issuer::new(params, key),
            pem,
            bundle: std::sync::OnceLock::new(),
        }
    }

    fn acceptor(&self, host: &str, expired: bool, alpn: &[u8]) -> TlsAcceptor {
        let key = KeyPair::generate().unwrap();
        let mut params = CertificateParams::new(vec![host.to_string()]).unwrap();
        params
            .distinguished_name
            .push(DnType::CommonName, "leaf-marker");
        if expired {
            params.not_before = rcgen::date_time_ymd(2020, 1, 1);
            params.not_after = rcgen::date_time_ymd(2020, 2, 1);
        }
        let leaf = params.signed_by(&key, &self.issuer).unwrap();
        let mut config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
        config.alpn_protocols = vec![alpn.to_vec()];
        TlsAcceptor::from(Arc::new(config))
    }

    /// Connection options for `endpoint` that trust this authority.
    fn trusted_by(&self, endpoint: &str) -> ClientConnectionOptions {
        // The authority owns the bundle until all its clients have read it.
        let path = self.bundle.get_or_init(|| {
            let path = std::env::temp_dir().join(format!("wire-{}.pem", uuid::Uuid::new_v4()));
            std::fs::write(&path, &self.pem).unwrap();
            path
        });
        options(endpoint).with_ca_bundle_file(path)
    }
}

fn options(endpoint: &str) -> MunariumClientOptions {
    MunariumClientOptions::new(endpoint)
        .token(TOKEN)
        .uid("user-1")
        .request_timeout(Duration::from_secs(10))
        .read_retries(0)
}

/// Answer one HTTP/1.1 request with `reply`, then close.
async fn exchange<S: AsyncRead + AsyncWrite + Unpin>(mut stream: S, reply: &[u8]) -> bool {
    let mut request = Vec::new();
    let head_end = loop {
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
            _ => return false,
        }
        if let Some(at) = request.windows(4).position(|w| w == b"\r\n\r\n") {
            break at + 4;
        }
    };
    let head = String::from_utf8_lossy(&request[..head_end]).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while request.len() < head_end + length {
        let mut chunk = [0u8; 4096];
        match stream.read(&mut chunk).await {
            Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
            _ => return false,
        }
    }
    let _ = stream.write_all(reply).await;
    let _ = stream.shutdown().await;
    true
}

/// Serve the replies in order, one connection each, repeating the last one.
/// Returns the endpoint and the number of requests that were read.
async fn serve(tls: Option<TlsAcceptor>, replies: Vec<Vec<u8>>) -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let scheme = if tls.is_some() { "https" } else { "http" };
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    tokio::spawn(async move {
        while let Ok((socket, _)) = listener.accept().await {
            let reply = &replies[count.load(Ordering::SeqCst).min(replies.len() - 1)];
            let answered = match &tls {
                Some(tls) => match tls.accept(socket).await {
                    Ok(stream) => exchange(stream, reply).await,
                    Err(_) => false,
                },
                None => exchange(socket, reply).await,
            };
            if answered {
                count.fetch_add(1, Ordering::SeqCst);
            }
        }
    });
    (format!("{scheme}://{HOST}:{port}"), seen)
}

fn reply(status: u16, body: &serde_json::Value) -> Vec<u8> {
    let body = body.to_string();
    format!(
        "HTTP/1.1 {status} Scripted\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
    .into_bytes()
}

/// The same reply without its last bytes, although the header promises them.
fn cut(status: u16, body: &serde_json::Value) -> Vec<u8> {
    let mut whole = reply(status, body);
    whole.truncate(whole.len() - 5);
    whole
}

/// A chunked reply that never sends its final chunk. The JSON is complete, so
/// only the framing shows that the reply is not.
fn cut_chunked(body: &serde_json::Value) -> Vec<u8> {
    let body = body.to_string();
    format!(
        "HTTP/1.1 200 Scripted\r\ncontent-type: application/json\r\n\
         transfer-encoding: chunked\r\nconnection: close\r\n\r\n{:x}\r\n{body}\r\n",
        body.len()
    )
    .into_bytes()
}

fn head() -> serde_json::Value {
    json!({"head_seq": 7})
}

/// The detail of a transport failure, checked for what it must not carry.
#[track_caller]
fn transport(error: MunariumError, reached: bool) -> String {
    let MunariumError::Transport {
        detail,
        may_have_reached_server,
    } = error
    else {
        panic!("expected a transport failure, got {error:?}");
    };
    assert_eq!(may_have_reached_server, reached, "{detail}");
    for absent in [
        "://",
        HOST,
        OTHER_HOST,
        "marker",
        "/v1/",
        "BEGIN CERTIFICATE",
    ] {
        assert!(!detail.contains(absent), "{absent:?} is in {detail:?}");
    }
    detail
}

async fn rest_head(options: impl Into<ClientConnectionOptions>) -> Result<u64, MunariumError> {
    MunariumClient::rest(options).unwrap().query.head("v").await
}

/// The same refusal through every way to open a connection: the typed REST and
/// gRPC transports, and the complete API over both.
async fn assert_refused(
    http: TlsAcceptor,
    h2: TlsAcceptor,
    connect: impl Fn(&str) -> ClientConnectionOptions,
    expected: &str,
) {
    let (rest, seen) = serve(Some(http), vec![reply(200, &head())]).await;
    let error = rest_head(connect(&rest)).await.unwrap_err();
    assert_eq!(transport(error, false), expected);

    let api = ServerApiClient::rest(connect(&rest)).unwrap();
    let error = api.version_info(ApiRequest::default()).await.unwrap_err();
    assert_eq!(transport(error, true), expected);
    let error = api
        .turn_stream(ApiRequest::default().with_path("id", "s"))
        .await
        .err()
        .unwrap();
    assert_eq!(transport(error, true), expected);
    assert_eq!(seen.load(Ordering::SeqCst), 0, "no request was sent");

    let (grpc, _) = serve(Some(h2), vec![Vec::new()]).await;
    let error = MunariumClient::grpc(connect(&grpc)).await.err().unwrap();
    assert_eq!(transport(error, false), expected);
    let error = ServerApiClient::grpc(connect(&grpc)).await.err().unwrap();
    assert_eq!(transport(error, true), expected);
}

#[tokio::test]
async fn an_untrusted_authority_is_named() {
    let (server, other) = (Authority::new(), Authority::new());
    assert_refused(
        server.acceptor(HOST, false, b"http/1.1"),
        server.acceptor(HOST, false, b"h2"),
        |endpoint| other.trusted_by(endpoint),
        UNTRUSTED,
    )
    .await;
}

#[tokio::test]
async fn an_untrusted_authority_is_named_without_a_ca_bundle() {
    let server = Authority::new();
    assert_refused(
        server.acceptor(HOST, false, b"http/1.1"),
        server.acceptor(HOST, false, b"h2"),
        |endpoint| options(endpoint).into(),
        UNTRUSTED,
    )
    .await;
}

#[tokio::test]
async fn a_wrong_host_name_is_named() {
    let server = Authority::new();
    assert_refused(
        server.acceptor(OTHER_HOST, false, b"http/1.1"),
        server.acceptor(OTHER_HOST, false, b"h2"),
        |endpoint| server.trusted_by(endpoint),
        WRONG_NAME,
    )
    .await;
}

#[tokio::test]
async fn another_certificate_fault_claims_no_cause() {
    let server = Authority::new();
    assert_refused(
        server.acceptor(HOST, true, b"http/1.1"),
        server.acceptor(HOST, true, b"h2"),
        |endpoint| server.trusted_by(endpoint),
        FAILED,
    )
    .await;
}

#[tokio::test]
async fn a_verified_connection_works_on_both_transports() {
    let server = Authority::new();
    let (rest, seen) = serve(
        Some(server.acceptor(HOST, false, b"http/1.1")),
        vec![reply(200, &head())],
    )
    .await;
    assert_eq!(rest_head(server.trusted_by(&rest)).await.unwrap(), 7);
    let api = ServerApiClient::rest(server.trusted_by(&rest)).unwrap();
    let answer = api.version_info(ApiRequest::default()).await.unwrap();
    assert_eq!(answer.json::<serde_json::Value>().unwrap(), head());
    assert_eq!(seen.load(Ordering::SeqCst), 2);

    let (grpc, _) = serve(Some(server.acceptor(HOST, false, b"h2")), vec![Vec::new()]).await;
    assert!(MunariumClient::grpc(server.trusted_by(&grpc)).await.is_ok());
}

/// tonic reconnects behind the channel, so a certificate that changes while
/// the client runs is refused inside a call, not by `grpc()`.
#[tokio::test]
async fn a_certificate_refused_on_a_grpc_reconnect_is_named() {
    let (server, other) = (Authority::new(), Authority::new());
    let good = server.acceptor(HOST, false, b"h2");
    let bad = other.acceptor(HOST, false, b"h2");
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("https://{HOST}:{}", listener.local_addr().unwrap().port());
    let (drop_first, dropped) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let first = good.accept(socket).await.unwrap();
        let _ = dropped.await;
        drop(first);
        while let Ok((socket, _)) = listener.accept().await {
            let _ = bad.accept(socket).await;
        }
    });
    let client = MunariumClient::grpc(server.trusted_by(&endpoint))
        .await
        .unwrap();
    drop_first.send(()).unwrap();
    // The first call can still meet the closing connection.
    let mut last = String::new();
    for _ in 0..20 {
        match client.query.head("v").await.unwrap_err() {
            MunariumError::Transport {
                detail,
                may_have_reached_server,
            } if detail == UNTRUSTED => {
                assert!(may_have_reached_server, "gRPC never proves delivery");
                return;
            }
            other => last = format!("{other:?}"),
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the refusal was not named: {last}");
}

#[tokio::test]
async fn a_cut_body_is_a_transport_failure_that_reads_repeat() {
    let server = Authority::new();
    for body in [cut(200, &head()), cut_chunked(&head())] {
        for tls in [None, Some(server.acceptor(HOST, false, b"http/1.1"))] {
            let (endpoint, seen) = serve(tls, vec![body.clone()]).await;
            let connect = server.trusted_by(&endpoint).read_retries(2);
            let error = rest_head(connect).await.unwrap_err();
            transport(error, true);
            assert_eq!(seen.load(Ordering::SeqCst), 3, "one call and two repeats");
        }
    }
}

/// An HTTP/2 answer to the first request: headers, then three bytes of a gRPC
/// message that promises ten. The connection closes after it.
fn cut_grpc() -> Vec<u8> {
    let mut reply = vec![0, 0, 0, 4, 0, 0, 0, 0, 0]; // SETTINGS
    reply.extend([0, 0, 20, 1, 4, 0, 0, 0, 1, 0x88, 0x0f, 0x10, 16]); // HEADERS
    reply.extend(b"application/grpc");
    reply.extend([0, 0, 8, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 10, 1, 2, 3]); // DATA
    reply
}

/// Answer each connection's first call with `cut_grpc` and close it.
async fn serve_cut_grpc() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(AtomicUsize::new(0));
    let count = seen.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut received = Vec::new();
            let mut chunk = [0u8; 4096];
            // The request is complete once its path and its DATA frame are in.
            while !received.windows(5).any(|w| w == [0, 1, 0, 0, 0]) {
                match socket.read(&mut chunk).await {
                    Ok(n) if n > 0 => received.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
            count.fetch_add(1, Ordering::SeqCst);
            let _ = socket.write_all(&cut_grpc()).await;
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    (endpoint, seen)
}

#[tokio::test]
async fn a_cut_grpc_reply_is_a_transport_failure() {
    let (endpoint, seen) = serve_cut_grpc().await;
    let client = MunariumClient::grpc(options(&endpoint).read_retries(1))
        .await
        .unwrap();
    transport(client.query.head("v").await.unwrap_err(), true);
    assert_eq!(seen.load(Ordering::SeqCst), 2);
}

/// The Server's own statuses keep their meaning, whatever their text says.
#[test]
fn a_status_sent_by_the_server_is_not_a_lost_connection() {
    let text = "invalid peer certificate: UnknownIssuer";
    let storage = crate::error::from_status(tonic::Status::internal(text));
    assert!(matches!(storage, MunariumError::Storage { .. }));
    let unknown = crate::error::from_status(tonic::Status::unknown(text));
    assert!(matches!(unknown, MunariumError::Unexpected { .. }));
}

#[tokio::test]
async fn a_cut_body_never_repeats_a_command() {
    let body = json!({"version_id": "v", "parent_version_id": null});
    let (endpoint, seen) = serve(None, vec![cut(200, &body)]).await;
    let client = MunariumClient::rest(options(&endpoint).read_retries(2)).unwrap();
    let error = client
        .commands
        .create_version(dto::CreateVersionRequest::default(), None)
        .await
        .unwrap_err();
    transport(error, true);
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_cut_table_page_is_read_again_and_never_returned_in_part() {
    let page = |from: usize, more: bool| {
        json!({
            "evidence_id": "ev", "from": from, "rows": [{"n": from}],
            "total": 2, "has_more": more
        })
    };
    let (first, second) = (page(0, true), page(1, false));

    let (endpoint, seen) = serve(
        None,
        vec![
            cut(200, &first),
            reply(200, &first),
            cut(200, &second),
            reply(200, &second),
        ],
    )
    .await;
    let client = MunariumClient::rest(options(&endpoint).read_retries(1)).unwrap();
    let rows = client
        .evidence
        .all_evidence_rows("ev", Some(1))
        .await
        .unwrap();
    assert_eq!(rows, vec![json!({"n": 0}), json!({"n": 1})]);
    assert_eq!(seen.load(Ordering::SeqCst), 4);

    let (endpoint, seen) = serve(None, vec![reply(200, &first), cut(200, &second)]).await;
    let client = MunariumClient::rest(options(&endpoint)).unwrap();
    let error = client
        .evidence
        .all_evidence_rows("ev", Some(1))
        .await
        .unwrap_err();
    transport(error, true);
    let error = client
        .evidence
        .evidence_rows("ev", EvidenceRowsQuery::default())
        .await
        .unwrap_err();
    transport(error, true);
    assert_eq!(seen.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_cut_error_or_text_body_is_a_transport_failure() {
    let problem = json!({
        "type": "https://munarium.ioka.io/problems/forbidden",
        "detail": "no access to this resource"
    });
    let (endpoint, seen) = serve(None, vec![cut(403, &problem)]).await;
    let error = rest_head(options(&endpoint).read_retries(1))
        .await
        .unwrap_err();
    let detail = transport(error, true);
    assert!(detail.contains("HTTP 403"), "{detail}");
    assert_eq!(seen.load(Ordering::SeqCst), 2);

    let (endpoint, seen) = serve(None, vec![cut(200, &json!("rules: []"))]).await;
    let client = MunariumClient::rest(options(&endpoint).read_retries(1)).unwrap();
    let error = client
        .runbooks
        .get_chronology_rules("a@1")
        .await
        .unwrap_err();
    transport(error, true);
    assert_eq!(seen.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn a_cut_turn_stream_is_a_transport_failure() {
    let (endpoint, seen) = serve(None, vec![cut_chunked(&json!("event"))]).await;
    let client = MunariumClient::rest(options(&endpoint).read_retries(2)).unwrap();
    let request = serde_json::from_value(json!({"query": "q"})).unwrap();
    let mut stream = client.sessions.turn_stream("s", request).await.unwrap();
    let error = stream.next().await.unwrap().unwrap_err();
    transport(error, true);
    assert!(stream.next().await.is_none());
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_complete_api_reports_a_cut_body_once() {
    for status in [200, 403] {
        let (endpoint, seen) = serve(None, vec![cut(status, &head())]).await;
        let api = ServerApiClient::rest(options(&endpoint).read_retries(2)).unwrap();
        let error = api.version_info(ApiRequest::default()).await.unwrap_err();
        transport(error, true);
        assert_eq!(seen.load(Ordering::SeqCst), 1);
    }
    let (endpoint, _) = serve(None, vec![cut(200, &head())]).await;
    let api = ServerApiClient::rest(options(&endpoint)).unwrap();
    let stream = api
        .turn_stream(ApiRequest::default().with_path("id", "s"))
        .await
        .unwrap();
    let parts: Vec<_> = stream.collect().await;
    let error = parts.into_iter().last().unwrap().unwrap_err();
    transport(error, true);
}

/// A complete body that is not the promised JSON is the Server's answer, not a
/// lost connection.
#[tokio::test]
async fn a_complete_body_with_bad_json_is_not_repeated() {
    let bad = b"HTTP/1.1 200 Scripted\r\ncontent-length: 3\r\nconnection: close\r\n\r\n{\"h";
    let (endpoint, seen) = serve(None, vec![bad.to_vec()]).await;
    let error = rest_head(options(&endpoint).read_retries(2))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            MunariumError::Unexpected {
                status: Some(200),
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(seen.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_refused_connection_keeps_its_cause_without_the_url() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    drop(listener);
    let error = rest_head(options(&format!("http://127.0.0.1:{port}")))
        .await
        .unwrap_err();
    let detail = transport(error, false);
    assert!(detail.contains("os error"), "{detail}");
    assert!(!detail.contains("certificate"), "{detail}");
}

/// A Server that requires a client certificate ends the handshake with an
/// alert. The Server's own certificate was accepted.
#[tokio::test]
async fn a_missing_client_certificate_is_not_a_server_certificate_failure() {
    let server = Authority::new();
    let key = KeyPair::generate().unwrap();
    let leaf = CertificateParams::new(vec![HOST.to_string()])
        .unwrap()
        .signed_by(&key, &server.issuer)
        .unwrap();
    let mut roots = rustls::RootCertStore::empty();
    for root in rustls_pemfile::certs(&mut server.pem.as_bytes()) {
        roots.add(root.unwrap()).unwrap();
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let verifier = rustls::server::WebPkiClientVerifier::builder_with_provider(
        Arc::new(roots),
        provider.clone(),
    )
    .build()
    .unwrap();
    // TLS 1.2 sends the refusal inside the handshake.
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS12])
        .unwrap()
        .with_client_cert_verifier(verifier)
        .with_single_cert(
            vec![leaf.der().clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.serialize_der())),
        )
        .unwrap();
    let (endpoint, _) = serve(Some(TlsAcceptor::from(Arc::new(config))), vec![Vec::new()]).await;
    let error = rest_head(server.trusted_by(&endpoint)).await.unwrap_err();
    let detail = error.to_string();
    assert!(
        matches!(error, MunariumError::Transport { .. }),
        "{error:?}"
    );
    assert!(!detail.contains("verification failed"), "{detail}");
}

#[tokio::test]
async fn rest_delayed_overload_still_matches_after_the_last_attempt() {
    let response = overload_reply();
    let (endpoint, seen) = serve(None, vec![response]).await;
    let client = MunariumClient::rest(options(&endpoint).read_retries(1)).unwrap();
    let start = tokio::time::Instant::now();
    let err = client.query.head("v").await.unwrap_err();
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    assert!(start.elapsed() >= Duration::from_secs(1));
    assert!(matches!(err, MunariumError::Overloaded { .. }), "{err:?}");
    assert_eq!(err.retry_after(), None);
}

fn overload_reply() -> Vec<u8> {
    let body = json!({"type":"overloaded"});
    String::from_utf8(reply(503, &body))
        .unwrap()
        .replace("content-type:", "Retry-After: 1\r\ncontent-type:")
        .into_bytes()
}

#[tokio::test]
async fn overload_delay_limits_retries_and_never_repeats_a_turn_or_provider_call() {
    let (endpoint, seen) = serve(None, vec![overload_reply()]).await;
    let opts = options(&endpoint)
        .request_timeout(Duration::from_millis(750))
        .read_retries(1);
    let client = MunariumClient::rest(opts.clone()).unwrap();
    let err = client
        .commands
        .create_version(dto::CreateVersionRequest::default(), None)
        .await
        .unwrap_err();
    assert!(matches!(err, MunariumError::Overloaded { .. }), "{err:?}");
    assert_eq!(err.retry_after(), None);
    assert!(err.is_command_retry_safe());
    assert_eq!(seen.load(Ordering::SeqCst), 1);
    let api = ServerApiClient::rest(opts).unwrap();
    let err = api.version_info(ApiRequest::default()).await.unwrap_err();
    assert!(matches!(err, MunariumError::Overloaded { .. }), "{err:?}");
    assert_eq!(err.retry_after(), None);
    assert_eq!(seen.load(Ordering::SeqCst), 2);
    let client = MunariumClient::rest(options(&endpoint).read_retries(1)).unwrap();
    let turn = serde_json::from_value(json!({"query":"q"})).unwrap();
    client.sessions.turn("s", turn).await.unwrap_err();
    assert_eq!(seen.load(Ordering::SeqCst), 3);
    let complete = serde_json::from_value(json!({"prompt":"q"})).unwrap();
    client.providers.complete("p", complete).await.unwrap_err();
    assert_eq!(seen.load(Ordering::SeqCst), 4);
}
