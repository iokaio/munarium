// SPDX-License-Identifier: Apache-2.0
//! Loopback stub services for tests (S-18).
//!
//! A [`Stub`] is an HTTP service on `127.0.0.1` with an ephemeral port. It
//! answers each `(method, path)` with a configured [`Reply`], answers every
//! other request with its condition's fallback, and records what reached
//! it: the TCP connections it accepted and the HTTP requests that got past
//! the transport. A test asserts on both, for example that a refused
//! handshake left a connection but no request, so no credential was sent.
//!
//! The [`Transport`] decides how the stub is reached, including each way a
//! TLS handshake can fail in the transport failure-reason table of the 1.6.0
//! plan: an untrusted issuer, a name mismatch, an expired or not yet valid
//! certificate, and a plaintext peer behind an `https://` URL. The
//! certificates come from a [`RunPki`] generated for the test.
//!
//! [`matrix`] and [`inference`] start stubs preloaded with the answers a
//! healthy Matrix 1.6.0 and an OpenAI-compatible inference endpoint give,
//! changed by a [`Condition`]. Tests add the routes their pages read with
//! [`Stub::set`].

use super::certs::{LeafFault, RunPki};
use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Router;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::{rustls, server::TlsStream, TlsAcceptor};

/// How a client reaches a stub. Every variant except [`Transport::Tls`] and
/// [`Transport::Plaintext`] makes the TLS handshake fail for a client that
/// trusts only the run's CA.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Transport {
    /// HTTPS with a trusted, correctly named, valid certificate.
    Tls,
    /// HTTPS with a certificate from a CA the client does not trust.
    UntrustedCertificate,
    /// HTTPS with a certificate that names another host.
    NameMismatch,
    /// HTTPS with an expired certificate.
    Expired,
    /// HTTPS with a certificate that is not yet valid.
    NotYetValid,
    /// Plain HTTP, advertised at an `https://` URL.
    PlaintextBehindHttps,
    /// Plain HTTP at an `http://` URL: acceptable only under an explicit
    /// outbound opt-out, otherwise refused before any connection.
    Plaintext,
}

impl Transport {
    pub(crate) const ALL: [Transport; 7] = [
        Transport::Tls,
        Transport::UntrustedCertificate,
        Transport::NameMismatch,
        Transport::Expired,
        Transport::NotYetValid,
        Transport::PlaintextBehindHttps,
        Transport::Plaintext,
    ];

    /// The reason a console page and a client show for this transport, as
    /// the plan's failure-reason table words it, or `None` when the call
    /// goes through. `outbound_required` is `MUNARIUM_OUTBOUND_TLS=required`,
    /// under which an `http://` target is refused without connecting.
    pub(crate) fn reason(self, outbound_required: bool) -> Option<&'static str> {
        match self {
            Transport::Tls => None,
            Transport::UntrustedCertificate => Some("certificate not trusted"),
            Transport::NameMismatch => Some("certificate name mismatch"),
            Transport::Expired => Some("certificate expired"),
            Transport::NotYetValid => Some("certificate not yet valid"),
            Transport::PlaintextBehindHttps => Some("TLS handshake failed"),
            Transport::Plaintext => outbound_required.then_some("plaintext refused"),
        }
    }

    fn leaf(self) -> Option<LeafFault> {
        match self {
            Transport::Tls => Some(LeafFault::None),
            Transport::UntrustedCertificate => Some(LeafFault::Untrusted),
            Transport::NameMismatch => Some(LeafFault::WrongName),
            Transport::Expired => Some(LeafFault::Expired),
            Transport::NotYetValid => Some(LeafFault::NotYetValid),
            Transport::PlaintextBehindHttps | Transport::Plaintext => None,
        }
    }

    fn scheme(self) -> &'static str {
        match self {
            Transport::Plaintext => "http",
            _ => "https",
        }
    }
}

/// What a stub answers.
#[derive(Clone, Debug)]
pub(crate) enum Reply {
    /// HTTP 200 with no body.
    Empty,
    /// A JSON body with this status.
    Json(u16, Value),
    /// Respond only when the caller sends the expected JSON body.
    MatchJson {
        request: Value,
        status: u16,
        response: Value,
    },
    /// An applied asset served verbatim as YAML.
    Yaml(String),
    /// An RFC 9457 problem document with a refusal `code`, as Matrix and
    /// Server send.
    Problem {
        status: u16,
        code: String,
        detail: String,
    },
    /// Never answers. The client's timeout decides.
    Hang,
    /// A `302` to this location. A client under the plan's rules does not
    /// follow it.
    Redirect(String),
}

impl Reply {
    pub(crate) fn problem(status: u16, code: &str, detail: &str) -> Self {
        Reply::Problem {
            status,
            code: code.into(),
            detail: detail.into(),
        }
    }

    async fn respond(self, request: Request) -> Response {
        match self {
            Reply::Empty => StatusCode::OK.into_response(),
            Reply::Json(status, body) => (status_of(status), axum::Json(body)).into_response(),
            Reply::MatchJson {
                request: expected,
                status,
                response,
            } => {
                let received = axum::body::to_bytes(request.into_body(), 4096)
                    .await
                    .ok()
                    .and_then(|body| serde_json::from_slice::<Value>(&body).ok());
                if received.as_ref() == Some(&expected) {
                    (status_of(status), axum::Json(response)).into_response()
                } else {
                    StatusCode::BAD_REQUEST.into_response()
                }
            }
            Reply::Yaml(body) => {
                ([(header::CONTENT_TYPE, "text/yaml; charset=utf-8")], body).into_response()
            }
            Reply::Problem {
                status,
                code,
                detail,
            } => {
                let body = json!({
                    "type": format!("https://munarium.dev/problems/{code}"),
                    "title": code,
                    "status": status,
                    "detail": detail,
                    "code": code,
                });
                (
                    status_of(status),
                    [(header::CONTENT_TYPE, "application/problem+json")],
                    body.to_string(),
                )
                    .into_response()
            }
            Reply::Hang => std::future::pending().await,
            Reply::Redirect(location) => (
                StatusCode::FOUND,
                [(header::LOCATION, location)],
                Body::empty(),
            )
                .into_response(),
        }
    }
}

fn status_of(code: u16) -> StatusCode {
    StatusCode::from_u16(code).expect("a valid status code")
}

/// One HTTP request that reached a stub.
#[derive(Clone, Debug)]
pub(crate) struct Seen {
    pub method: String,
    pub path: String,
    pub query: Option<String>,
    /// Lower-case names; values that are not UTF-8 are dropped.
    pub headers: Vec<(String, String)>,
}

struct Inner {
    routes: Mutex<HashMap<(String, String), Reply>>,
    operator_routes: Mutex<HashMap<(String, String, String), Reply>>,
    fallback: Mutex<Reply>,
    seen: Mutex<Vec<Seen>>,
    connections: AtomicUsize,
}

/// A running stub. Dropping it stops the service.
pub(crate) struct Stub {
    addr: SocketAddr,
    transport: Transport,
    inner: Arc<Inner>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Stub {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Stub {
    /// Start a stub that answers 404 `not_found` to everything until routes
    /// are set.
    pub(crate) async fn start(pki: &RunPki, transport: Transport) -> Stub {
        let inner = Arc::new(Inner {
            routes: Mutex::new(HashMap::new()),
            operator_routes: Mutex::new(HashMap::new()),
            fallback: Mutex::new(Reply::problem(404, "not_found", "no such route")),
            seen: Mutex::new(Vec::new()),
            connections: AtomicUsize::new(0),
        });
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stub");
        let addr = listener.local_addr().expect("stub address");
        let app = Router::new().fallback(handle).with_state(inner.clone());
        let task = match transport.leaf() {
            Some(fault) => {
                let leaf = pki.leaf(fault);
                let provider = Arc::new(rustls::crypto::ring::default_provider());
                let mut tls = rustls::ServerConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .expect("protocol versions")
                    .with_no_client_auth()
                    .with_single_cert(leaf.chain.clone(), leaf.private_key())
                    .expect("stub certificate");
                tls.alpn_protocols = vec![b"http/1.1".to_vec()];
                let listener = TlsStubListener {
                    listener,
                    tls: TlsAcceptor::from(Arc::new(tls)),
                    inner: inner.clone(),
                };
                tokio::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                })
            }
            None => {
                let listener = PlainStubListener {
                    listener,
                    inner: inner.clone(),
                };
                tokio::spawn(async move {
                    let _ = axum::serve(listener, app).await;
                })
            }
        };
        Stub {
            addr,
            transport,
            inner,
            task,
        }
    }

    /// The base URL a caller is configured with: `https://` for every
    /// transport except [`Transport::Plaintext`]. No trailing slash.
    pub(crate) fn url(&self) -> String {
        format!("{}://{}", self.transport.scheme(), self.addr)
    }

    pub(crate) fn transport(&self) -> Transport {
        self.transport
    }

    /// Answer `method path` (path without the query) with `reply`.
    pub(crate) fn set(&self, method: &str, path: &str, reply: Reply) {
        self.inner
            .routes
            .lock()
            .unwrap()
            .insert((method.to_ascii_uppercase(), path.to_string()), reply);
    }

    /// Answer a request with this exact path and query.
    pub(crate) fn set_query(&self, method: &str, path: &str, query: &str, reply: Reply) {
        self.set(method, &format!("{path}?{query}"), reply);
    }

    /// Override a Matrix route for a specific forwarded test ID token.
    pub(crate) fn set_for_operator(
        &self,
        operator_token: &str,
        method: &str,
        path: &str,
        reply: Reply,
    ) {
        self.inner.operator_routes.lock().unwrap().insert(
            (
                operator_token.to_string(),
                method.to_ascii_uppercase(),
                path.to_string(),
            ),
            reply,
        );
    }

    /// Answer every route not [`set`](Stub::set) with `reply`.
    pub(crate) fn set_fallback(&self, reply: Reply) {
        *self.inner.fallback.lock().unwrap() = reply;
    }

    /// The requests that reached the service, in arrival order.
    pub(crate) fn seen(&self) -> Vec<Seen> {
        self.inner.seen.lock().unwrap().clone()
    }

    /// TCP connections accepted, whether or not a request followed.
    pub(crate) fn connections(&self) -> usize {
        self.inner.connections.load(Ordering::SeqCst)
    }

    /// Whether any header of any request that reached the service contains
    /// `needle`: the check that a token did or did not leave the caller.
    pub(crate) fn saw_value(&self, needle: &str) -> bool {
        self.seen()
            .iter()
            .any(|s| s.headers.iter().any(|(_, v)| v.contains(needle)))
    }
}

async fn handle(State(inner): State<Arc<Inner>>, req: Request) -> Response {
    let method = req.method().as_str().to_string();
    let path = req.uri().path().to_string();
    let headers = req
        .headers()
        .iter()
        .filter_map(|(k, v)| Some((k.as_str().to_string(), v.to_str().ok()?.to_string())))
        .collect();
    inner.seen.lock().unwrap().push(Seen {
        method: method.clone(),
        path: path.clone(),
        query: req.uri().query().map(str::to_owned),
        headers,
    });
    let reply = req
        .headers()
        .get("x-munarium-operator-token")
        .and_then(|value| value.to_str().ok())
        .and_then(|token| {
            inner
                .operator_routes
                .lock()
                .unwrap()
                .get(&(token.to_string(), method.clone(), path.clone()))
                .cloned()
        })
        .or_else(|| {
            let routes = inner.routes.lock().unwrap();
            req.uri()
                .query()
                .and_then(|query| routes.get(&(method.clone(), format!("{path}?{query}"))))
                .or_else(|| routes.get(&(method, path)))
                .cloned()
        })
        .unwrap_or_else(|| inner.fallback.lock().unwrap().clone());
    reply.respond(req).await
}

struct PlainStubListener {
    listener: TcpListener,
    inner: Arc<Inner>,
}

impl axum::serve::Listener for PlainStubListener {
    type Io = TcpStream;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            if let Ok(conn) = self.listener.accept().await {
                self.inner.connections.fetch_add(1, Ordering::SeqCst);
                return conn;
            }
        }
    }
    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

struct TlsStubListener {
    listener: TcpListener,
    tls: TlsAcceptor,
    inner: Arc<Inner>,
}

impl axum::serve::Listener for TlsStubListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;
    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let Ok((stream, peer)) = self.listener.accept().await else {
                continue;
            };
            self.inner.connections.fetch_add(1, Ordering::SeqCst);
            // A refused handshake is the point of most transports here: the
            // client aborts, and the stub waits for the next connection.
            if let Ok(Ok(tls)) =
                tokio::time::timeout(Duration::from_secs(5), self.tls.accept(stream)).await
            {
                return (tls, peer);
            }
        }
    }
    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.listener.local_addr()
    }
}

/// The state a stub service is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Condition {
    /// Answers as the current release does.
    Healthy,
    /// Matrix: a 1.5.x `/version` with no `capabilities`. Inference: no
    /// `/readyz` (a non-Lens endpoint).
    OldVersion,
    /// Every unset route is refused with 403 and a refusal code.
    Refusing,
    /// Every unset route fails with 500.
    Faulting,
    /// Every unset route answers 503, as a gateway in front of a stopped
    /// service does.
    Unavailable,
    /// Every unset route never answers.
    Hanging,
}

impl Condition {
    pub(crate) const ALL: [Condition; 6] = [
        Condition::Healthy,
        Condition::OldVersion,
        Condition::Refusing,
        Condition::Faulting,
        Condition::Unavailable,
        Condition::Hanging,
    ];

    fn fallback(self) -> Reply {
        match self {
            Condition::Healthy | Condition::OldVersion => {
                Reply::problem(404, "not_found", "no such route")
            }
            Condition::Refusing => Reply::problem(
                403,
                "role_insufficient",
                "the stub refuses every unset route",
            ),
            Condition::Faulting => Reply::problem(500, "internal", "the stub reports a fault"),
            Condition::Unavailable => Reply::problem(503, "unavailable", "the stub is unavailable"),
            Condition::Hanging => Reply::Hang,
        }
    }
}

/// The capabilities a Matrix 1.6.0 `/version` advertises (plan, M-04).
pub(crate) const MATRIX_CAPABILITIES: &[&str] = &[
    "reports",
    "jobs",
    "config-effective",
    "operator-identity",
    "journal-refusals",
    "author-seed",
    "journal-filters",
];

/// A stub Matrix. `/version`, `/healthz` and `/readyz` answer per the
/// condition; every other route answers with the condition's fallback until
/// a test sets it.
pub(crate) async fn matrix(pki: &RunPki, transport: Transport, condition: Condition) -> Stub {
    let stub = Stub::start(pki, transport).await;
    stub.set_fallback(condition.fallback());
    let version = match condition {
        Condition::OldVersion => json!({
            "service": "munarium-matrix",
            "version": "1.5.3",
            "contract_version": munarium_core::matrix_pin::CONTRACT_VERSION,
        }),
        _ => json!({
            "service": "munarium-matrix",
            "version": "1.6.0",
            "contract_version": munarium_core::matrix_pin::CONTRACT_VERSION,
            "capabilities": MATRIX_CAPABILITIES,
            "server_configured": true,
        }),
    };
    // A refusing or failing Matrix still answers its unauthenticated
    // discovery routes; a hanging or unavailable one answers nothing.
    if !matches!(condition, Condition::Hanging | Condition::Unavailable) {
        stub.set("GET", "/version", Reply::Json(200, version));
        stub.set("GET", "/healthz", Reply::Json(200, json!({"status": "ok"})));
        stub.set(
            "GET",
            "/readyz",
            Reply::Json(200, json!({"status": "ready"})),
        );
    }
    stub
}

/// The model id a stub inference endpoint serves.
pub(crate) const STUB_MODEL: &str = "stub-embed";

/// A complete single-stage readiness report for the console and status tests.
pub(crate) fn ready_report(version: &str) -> Value {
    json!({
        "status": "ready", "version": version,
        "stages": [{
            "stage": "embedding", "model": STUB_MODEL, "backend": "fixture-backend",
            "retrieval_model": true, "dimensions": 768, "manifest_sha256": "fixture-digest",
            "limits": {"max_body_bytes": 4096, "max_items": 8, "max_input_tokens": 128, "max_batch_tokens": 256}
        }]
    })
}

/// A stub OpenAI-compatible inference endpoint with Lens's `/readyz`.
pub(crate) async fn inference(pki: &RunPki, transport: Transport, condition: Condition) -> Stub {
    let stub = Stub::start(pki, transport).await;
    stub.set_fallback(condition.fallback());
    if matches!(condition, Condition::Hanging | Condition::Unavailable) {
        return stub;
    }
    if condition != Condition::OldVersion {
        stub.set(
            "GET",
            "/readyz",
            Reply::Json(
                200,
                json!({"status": "ready", "stages": {"embed": {"model": STUB_MODEL, "dimensions": 8}}}),
            ),
        );
    }
    if condition == Condition::Refusing {
        return stub;
    }
    stub.set(
        "GET",
        "/v1/models",
        Reply::Json(
            200,
            json!({"object": "list", "data": [{"id": STUB_MODEL, "object": "model"}]}),
        ),
    );
    if condition == Condition::Faulting {
        return stub;
    }
    stub.set(
        "POST",
        "/v1/embeddings",
        Reply::Json(
            200,
            json!({"object": "list", "model": STUB_MODEL, "data": [{"object": "embedding", "index": 0, "embedding": vec![0.0_f32; 8]}]}),
        ),
    );
    stub
}

/// The failure reason a client error carries, read from the rustls error
/// in its source chain. This is the stubs' own reference check, used to
/// prove each [`Transport`] fails the way it claims to; the product's
/// mapping is the outbound builder's (S-22), tested against these stubs.
pub(crate) fn tls_reason_of(err: &(dyn std::error::Error + 'static)) -> Option<&'static str> {
    use rustls::CertificateError as C;
    fn rustls_error<'a>(e: &'a (dyn std::error::Error + 'static)) -> Option<&'a rustls::Error> {
        if let Some(r) = e.downcast_ref::<rustls::Error>() {
            return Some(r);
        }
        // `io::Error::source` skips the wrapped error itself, and an
        // `io::Error` can wrap another one.
        e.downcast_ref::<io::Error>()
            .and_then(|io| io.get_ref())
            .and_then(|inner| rustls_error(inner))
    }
    let mut cur = Some(err);
    while let Some(e) = cur {
        if let Some(r) = rustls_error(e) {
            return Some(match r {
                rustls::Error::InvalidCertificate(C::UnknownIssuer) => "certificate not trusted",
                rustls::Error::InvalidCertificate(
                    C::NotValidForName | C::NotValidForNameContext { .. },
                ) => "certificate name mismatch",
                rustls::Error::InvalidCertificate(C::Expired | C::ExpiredContext { .. }) => {
                    "certificate expired"
                }
                rustls::Error::InvalidCertificate(
                    C::NotValidYet | C::NotValidYetContext { .. },
                ) => "certificate not yet valid",
                _ => "TLS handshake failed",
            });
        }
        cur = e.source();
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "s18-stub-bearer-marker";

    /// A client that trusts only the run's CA, follows no redirect, and,
    /// with `https_only`, refuses `http://` as `MUNARIUM_OUTBOUND_TLS=required`
    /// will.
    fn client(pki: &RunPki, https_only: bool) -> reqwest::Client {
        reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .add_root_certificate(
                reqwest::Certificate::from_pem(pki.ca_pem().as_bytes()).expect("ca"),
            )
            .https_only(https_only)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .timeout(Duration::from_secs(5))
            .build()
            .expect("client")
    }

    /// Each transport fails, or succeeds, exactly as its reason says, and
    /// a failed handshake delivers no request and so no credential.
    #[tokio::test]
    async fn each_transport_fails_the_way_its_reason_says() {
        let pki = RunPki::generate();
        for transport in Transport::ALL {
            for required in [true, false] {
                let stub = matrix(&pki, transport, Condition::Healthy).await;
                let result = client(&pki, required)
                    .get(format!("{}/version", stub.url()))
                    .bearer_auth(TOKEN)
                    .send()
                    .await;
                match transport.reason(required) {
                    None => {
                        let resp = result.unwrap_or_else(|e| panic!("{transport:?}: {e:?}"));
                        assert_eq!(resp.status(), 200, "{transport:?}");
                        assert!(stub.saw_value(TOKEN), "{transport:?}: no request recorded");
                    }
                    Some("plaintext refused") => {
                        assert!(result.is_err(), "{transport:?}");
                        assert_eq!(stub.connections(), 0, "refused before connecting");
                    }
                    Some(reason) => {
                        let err = result.expect_err(&format!("{transport:?} must fail"));
                        assert_eq!(tls_reason_of(&err), Some(reason), "{transport:?}: {err:?}");
                        assert!(stub.connections() >= 1, "{transport:?}: never connected");
                        assert!(
                            stub.seen().is_empty(),
                            "{transport:?}: a request got through"
                        );
                        assert!(!stub.saw_value(TOKEN), "{transport:?}: the token left");
                    }
                }
            }
        }
    }

    /// Adding the second CA makes an untrusted stub acceptable: the failure
    /// is the trust anchor, not the certificate's shape.
    #[tokio::test]
    async fn an_untrusted_stub_is_accepted_once_its_ca_is_trusted() {
        let pki = RunPki::generate();
        let stub = matrix(&pki, Transport::UntrustedCertificate, Condition::Healthy).await;
        let client = reqwest::Client::builder()
            .tls_built_in_root_certs(false)
            .add_root_certificate(
                reqwest::Certificate::from_pem(pki.untrusted_ca_pem().as_bytes()).unwrap(),
            )
            .no_proxy()
            .build()
            .unwrap();
        let resp = client
            .get(format!("{}/version", stub.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
    }

    async fn status_of_get(stub: &Stub, client: &reqwest::Client, path: &str) -> u16 {
        client
            .get(format!("{}{path}", stub.url()))
            .send()
            .await
            .map(|r| r.status().as_u16())
            .unwrap_or_else(|e| panic!("{path}: {e:?}"))
    }

    #[tokio::test]
    async fn conditions_shape_the_answers() {
        let pki = RunPki::generate();
        let c = client(&pki, true);
        for condition in Condition::ALL {
            let m = matrix(&pki, Transport::Tls, condition).await;
            let i = inference(&pki, Transport::Tls, condition).await;
            match condition {
                Condition::Hanging => {
                    let quick = reqwest::Client::builder()
                        .tls_built_in_root_certs(false)
                        .add_root_certificate(
                            reqwest::Certificate::from_pem(pki.ca_pem().as_bytes()).unwrap(),
                        )
                        .no_proxy()
                        .timeout(Duration::from_millis(300))
                        .build()
                        .unwrap();
                    let err = quick
                        .get(format!("{}/version", m.url()))
                        .send()
                        .await
                        .expect_err("hangs");
                    assert!(err.is_timeout(), "{err:?}");
                    assert_eq!(m.seen().len(), 1, "the request arrived and got no answer");
                }
                Condition::Unavailable => {
                    assert_eq!(status_of_get(&m, &c, "/version").await, 503);
                    assert_eq!(status_of_get(&i, &c, "/v1/models").await, 503);
                }
                _ => {
                    let v: Value = c
                        .get(format!("{}/version", m.url()))
                        .send()
                        .await
                        .unwrap()
                        .json()
                        .await
                        .unwrap();
                    let has_caps = v.get("capabilities").is_some();
                    assert_eq!(
                        has_caps,
                        condition != Condition::OldVersion,
                        "{condition:?}"
                    );
                    let other = status_of_get(&m, &c, "/v1/jobs").await;
                    let expected = match condition {
                        Condition::Refusing => 403,
                        Condition::Faulting => 500,
                        _ => 404,
                    };
                    assert_eq!(other, expected, "{condition:?}");
                    let readyz = status_of_get(&i, &c, "/readyz").await;
                    assert_eq!(readyz == 200, condition != Condition::OldVersion);
                    let models = status_of_get(&i, &c, "/v1/models").await;
                    assert_eq!(
                        models == 200,
                        condition != Condition::Refusing,
                        "{condition:?}"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn set_routes_problems_and_redirects() {
        let pki = RunPki::generate();
        let stub = Stub::start(&pki, Transport::Plaintext).await;
        stub.set(
            "GET",
            "/v1/whoami",
            Reply::problem(403, "operator_unmapped", "<b>who</b>"),
        );
        stub.set("GET", "/go", Reply::Redirect("http://127.0.0.1:9/".into()));
        let c = client(&pki, false);
        let resp = c
            .get(format!("{}/v1/whoami?x=1", stub.url()))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 403);
        assert_eq!(
            resp.headers()[header::CONTENT_TYPE],
            "application/problem+json"
        );
        let body: Value = resp.json().await.unwrap();
        assert_eq!(body["code"], "operator_unmapped");
        assert_eq!(body["detail"], "<b>who</b>");
        let resp = c.get(format!("{}/go", stub.url())).send().await.unwrap();
        assert_eq!(resp.status(), 302, "the redirect is not followed");
        assert_eq!(stub.seen().len(), 2);
        assert_eq!(stub.seen()[0].path, "/v1/whoami");
        assert_eq!(stub.seen()[0].method, "GET");
        assert!(stub.url().starts_with("http://127.0.0.1:"));
    }
}
