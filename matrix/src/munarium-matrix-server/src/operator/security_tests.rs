// SPDX-License-Identifier: Apache-2.0
//! The checks that stand between a forged token and a key: the size cap, the
//! algorithm allow-list, the key-type check, the key's declared use, the
//! unknown-key refetch limit and `azp`; and the key fetch itself against a
//! local stub issuer: the body cap, redirects, the timeout, the discovery
//! issuer and the `jwks_uri` scheme.
//!
//! Each test is written to fail if its check is removed, not only to pass
//! while it is there. Where the JWT library refuses the same input on its
//! own, the test pins the observable difference our check makes (no key
//! fetch, or its own reason) so that removing it still fails a test.

use super::test_issuer::*;
use super::*;
use base64::Engine as _;
use serde_json::json;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

fn b64(bytes: impl AsRef<[u8]>) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// A key source that counts its fetches.
struct Counting {
    set: JwkSet,
    calls: AtomicUsize,
}

impl Counting {
    fn new(keys: Vec<Jwk>) -> Arc<Self> {
        Arc::new(Self {
            set: JwkSet { keys },
            calls: AtomicUsize::new(0),
        })
    }
    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl KeySource for Counting {
    async fn fetch(&self) -> Result<JwkSet, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(self.set.clone())
    }
}

fn verifier_over(source: Arc<Counting>) -> OperatorVerifier {
    OperatorVerifier::new(settings(), source)
}

/// An RSA public key: a random 2048-bit modulus. Only the public half
/// exists; nothing here can sign with it, which is the point.
fn rsa_public_jwk(kid: &str) -> (Jwk, Vec<u8>) {
    let mut n = [0u8; 256];
    ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut n).unwrap();
    n[0] |= 0x80;
    n[255] |= 1;
    let jwk = serde_json::from_value(json!({
        "kty": "RSA", "n": b64(n), "e": "AQAB", "kid": kid, "use": "sig"
    }))
    .unwrap();
    (jwk, n.to_vec())
}

/// The issuer's key with no `alg`, as Entra and many issuers publish them.
fn without_alg(issuer: &TestIssuer) -> Jwk {
    let mut jwk = issuer.jwk.clone();
    jwk.common.key_algorithm = None;
    jwk
}

/// A token with an arbitrary header and a junk signature.
fn forged(header: serde_json::Value, claims: &serde_json::Value) -> String {
    format!(
        "{}.{}.{}",
        b64(header.to_string()),
        b64(claims.to_string()),
        b64([7u8; 256])
    )
}

fn token_error(r: Result<Operator, OperatorRefusal>) -> TokenError {
    match r {
        Err(OperatorRefusal::Token(e)) => e,
        other => panic!("expected a token refusal, got {other:?}"),
    }
}

// ---------------------------------------------------------------------------
// the token
// ---------------------------------------------------------------------------

/// A token over 64 KiB is refused before it is parsed, even when it is
/// otherwise valid; one just under the cap still verifies.
#[tokio::test]
async fn an_oversized_token_is_refused_even_when_valid() {
    let issuer = TestIssuer::new("k1");
    let source = Counting::new(vec![issuer.jwk.clone()]);
    let v = verifier_over(source.clone());

    let under = issuer.token("op-admin", json!({ "pad": "x".repeat(40 * 1024) }));
    assert!(under.len() < MAX_TOKEN_BYTES);
    assert!(
        v.verify(&under).await.is_ok(),
        "a large valid token under the cap"
    );

    let over = issuer.token("op-admin", json!({ "pad": "x".repeat(MAX_TOKEN_BYTES) }));
    assert!(over.len() > MAX_TOKEN_BYTES);
    assert_eq!(token_error(v.verify(&over).await), TokenError::TooLarge);
}

/// `HS*` is refused before any key is looked up, including the classic
/// confusion where the attacker HMACs with the issuer's public key bytes.
/// The library would also refuse the key family later; what the allow-list
/// adds, and what this test pins, is that the key set is never consulted.
#[tokio::test]
async fn a_symmetric_token_never_reaches_the_key_set() {
    let (rsa, modulus) = rsa_public_jwk("rsa");
    let source = Counting::new(vec![rsa.clone()]);
    let v = verifier_over(source.clone());
    let claims = claims("op-admin", json!({}));
    let jwk_text = serde_json::to_string(&rsa).unwrap();
    for (alg, secret) in [
        (Algorithm::HS256, modulus.as_slice()),
        (Algorithm::HS256, jwk_text.as_bytes()),
        (Algorithm::HS384, modulus.as_slice()),
        (Algorithm::HS512, AUDIENCE.as_bytes()),
    ] {
        let mut header = jsonwebtoken::Header::new(alg);
        header.kid = Some("rsa".into());
        let token = jsonwebtoken::encode(
            &header,
            &claims,
            &jsonwebtoken::EncodingKey::from_secret(secret),
        )
        .unwrap();
        assert_eq!(
            token_error(v.verify(&token).await),
            TokenError::UnsupportedAlgorithm,
            "{alg:?}"
        );
    }
    assert_eq!(source.calls(), 0, "a symmetric token must not fetch keys");
}

/// `alg: none` is not an algorithm the token library can even name, so it is
/// refused as malformed at the header, before the allow-list and before any
/// key. Pinned so that a library change that started accepting it fails here.
#[tokio::test]
async fn an_unsigned_token_is_refused_at_the_header() {
    let issuer = TestIssuer::new("k1");
    let source = Counting::new(vec![issuer.jwk.clone()]);
    let v = verifier_over(source.clone());
    for alg in ["none", "None", "NONE"] {
        let token = format!(
            "{}.{}.",
            b64(json!({ "alg": alg, "kid": "k1" }).to_string()),
            b64(claims("op-admin", json!({})).to_string())
        );
        assert_eq!(
            token_error(v.verify(&token).await),
            TokenError::Malformed,
            "{alg}"
        );
    }
    assert_eq!(source.calls(), 0);
}

/// A header cannot steer a key into another family: `RS256` against an EC
/// key, `ES256` against an RSA key, `ES384` against a P-256 key. The keys
/// carry no `alg` (so the key's own `alg` cannot catch it); the refusal is
/// our key-type check's, with its own reason, before the library sees it.
#[tokio::test]
async fn a_header_cannot_steer_a_key_into_another_family() {
    let issuer = TestIssuer::new("ec");
    let (rsa, _) = rsa_public_jwk("rsa");
    let v = verifier_over(Counting::new(vec![without_alg(&issuer), rsa]));
    let claims = claims("op-admin", json!({}));

    // The adjacent valid case: the EC key without `alg` still verifies ES256.
    assert!(v.verify(&issuer.sign(&claims)).await.is_ok());

    for (name, token) in [
        (
            "RS256 header, EC key",
            forged(json!({ "alg": "RS256", "kid": "ec" }), &claims),
        ),
        (
            "PS256 header, EC key",
            forged(json!({ "alg": "PS256", "kid": "ec" }), &claims),
        ),
        (
            "ES384 header, P-256 key",
            forged(json!({ "alg": "ES384", "kid": "ec" }), &claims),
        ),
        (
            "EdDSA header, EC key",
            forged(json!({ "alg": "EdDSA", "kid": "ec" }), &claims),
        ),
        // A real ES256 signature, pointed at the RSA key's id.
        (
            "ES256 header, RSA key",
            issuer.sign_with_kid(&claims, Some("rsa")),
        ),
    ] {
        assert_eq!(
            token_error(v.verify(&token).await),
            TokenError::KeyMismatch,
            "{name}"
        );
    }
}

/// A key published for encryption (`use: enc`) never verifies a signature,
/// even one it would mathematically verify.
#[tokio::test]
async fn a_key_published_for_encryption_never_verifies() {
    let issuer = TestIssuer::new("k1");
    let mut enc = issuer.jwk.clone();
    enc.common.public_key_use = Some(PublicKeyUse::Encryption);
    let v = verifier_over(Counting::new(vec![enc]));
    assert_eq!(
        token_error(v.verify(&issuer.token("op-admin", json!({}))).await),
        TokenError::UnknownKey
    );
    // The same key marked for signatures verifies the same token.
    let v = verifier_over(Counting::new(vec![issuer.jwk.clone()]));
    assert!(v.verify(&issuer.token("op-admin", json!({}))).await.is_ok());
}

/// A stream of tokens with ids the issuer never published costs the issuer
/// one fetch a minute, not one per token.
#[tokio::test]
async fn unknown_key_ids_refetch_at_most_once_a_minute() {
    let issuer = TestIssuer::new("k1");
    let source = Counting::new(vec![issuer.jwk.clone()]);
    let v = verifier_over(source.clone());
    for i in 0..10 {
        let token = issuer.sign_with_kid(&claims("op-admin", json!({})), Some(&format!("k-{i}")));
        assert_eq!(token_error(v.verify(&token).await), TokenError::UnknownKey);
    }
    assert_eq!(source.calls(), 1, "one refetch for ten unknown ids");
    // The known key is served from the set that one fetch installed.
    assert!(v.verify(&issuer.token("op-admin", json!({}))).await.is_ok());
    assert_eq!(source.calls(), 1);
}

/// `azp`, when present, must be the configured audience; a token issued to
/// another client that lists this one among its audiences is refused.
#[tokio::test]
async fn an_authorized_party_other_than_the_audience_is_refused() {
    let issuer = TestIssuer::new("k1");
    let v = verifier(&issuer);
    assert!(v
        .verify(&issuer.token("op-admin", json!({ "azp": AUDIENCE })))
        .await
        .is_ok());
    for extra in [
        json!({ "azp": "another-client" }),
        json!({ "aud": [AUDIENCE, "another-client"], "azp": "another-client" }),
        json!({ "azp": 42 }),
    ] {
        assert_eq!(
            token_error(v.verify(&issuer.token("op-admin", extra.clone())).await),
            TokenError::WrongAuthorizedParty,
            "{extra}"
        );
    }
}

/// Display names lose bidirectional overrides, embeddings, isolates and
/// marks, so a name cannot render as somebody else's.
#[tokio::test]
async fn display_names_lose_bidirectional_formatting() {
    for (raw, want) in [
        ("Ada\u{202E}ecalevoL", "AdaecalevoL"),
        (
            "\u{2066}Ada\u{2069} \u{2067}Lovelace\u{2069}",
            "Ada Lovelace",
        ),
        ("a\u{202A}b\u{202B}c\u{202C}d\u{202D}e", "abcde"),
        ("x\u{200E}y\u{200F}z\u{061C}", "xyz"),
        ("\u{2068}admin\u{2069}", "admin"),
    ] {
        assert_eq!(clean_display(raw), want, "{raw:?}");
    }
    // Ordinary right-to-left text is not formatting and stays.
    assert_eq!(clean_display("مرحبا שלום"), "مرحبا שלום");
    // And through a real token.
    let issuer = TestIssuer::new("k1");
    let op = verifier(&issuer)
        .verify(&issuer.token("op-admin", json!({ "name": "Eve\u{202E}nimda" })))
        .await
        .unwrap();
    assert_eq!(op.identity.display.as_deref(), Some("Evenimda"));
}

// ---------------------------------------------------------------------------
// the key fetch, against a local stub issuer
// ---------------------------------------------------------------------------

/// What the stub does for one request path.
#[derive(Clone)]
enum Reply {
    /// Write these bytes and close.
    Raw(Vec<u8>),
    /// Read the request and never answer.
    Hang,
}

fn json_reply(body: &serde_json::Value) -> Reply {
    let body = body.to_string();
    Reply::Raw(
        format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes(),
    )
}

/// A minimal HTTP/1.1 issuer on loopback. It records every path requested.
struct Stub {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    async fn start(routes: impl Fn(&str, &str) -> Reply + Send + Sync + 'static) -> Self {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let routes = Arc::new(routes);
        let (b, s) = (base.clone(), seen.clone());
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let (routes, b, s) = (routes.clone(), b.clone(), s.clone());
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        match sock.read(&mut chunk).await {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let text = String::from_utf8_lossy(&buf);
                    let path = text.split_whitespace().nth(1).unwrap_or("").to_string();
                    s.lock().unwrap().push(path.clone());
                    match routes(&b, &path) {
                        Reply::Raw(bytes) => {
                            let _ = sock.write_all(&bytes).await;
                            let _ = sock.shutdown().await;
                        }
                        Reply::Hang => {
                            tokio::time::sleep(Duration::from_secs(3600)).await;
                        }
                    }
                });
            }
        });
        Self { base, seen }
    }

    fn seen(&self) -> Vec<String> {
        self.seen.lock().unwrap().clone()
    }

    fn issuer(&self) -> String {
        format!("{}/iss", self.base)
    }

    fn source(&self, jwks_url: Option<&str>) -> HttpKeySource {
        // The stub is plain HTTP, so these tests opt out explicitly. The
        // HTTPS key fetch, trust and the `required` rule are tested in
        // `crate::tls::tests`.
        let settings = OperatorSettings::new_with_outbound(
            &self.issuer(),
            AUDIENCE,
            jwks_url,
            "m",
            MAP,
            munarium_matrix_server_client::OutboundTls::optional(),
        )
        .expect("settings");
        HttpKeySource::with_timeouts(
            &settings,
            Duration::from_secs(2),
            Duration::from_millis(500),
        )
    }
}

/// Fetch with an outer guard, so a missing timeout fails the test instead of
/// hanging it.
async fn fetch(source: &HttpKeySource) -> Result<JwkSet, String> {
    tokio::time::timeout(Duration::from_secs(10), source.fetch())
        .await
        .expect("the key fetch must end on its own timeout")
}

fn keys_json() -> serde_json::Value {
    json!({ "keys": [TestIssuer::new("k1").jwk] })
}

#[tokio::test]
async fn discovery_and_keys_fall_back_when_ipv6_is_first() {
    use hickory_resolver::config::{LookupIpStrategy, NameServerConfig, ResolverConfig};
    use hickory_resolver::net::runtime::TokioRuntimeProvider;
    use hickory_resolver::proto::{
        op::Message,
        rr::{
            rdata::{A, AAAA},
            RData, Record, RecordType,
        },
    };
    use hickory_resolver::TokioResolver;
    use reqwest::dns::Resolve as _;
    use std::net::Ipv4Addr;

    const NAME: &str = "matrix-issuer.test";
    let dns = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let address = dns.local_addr().unwrap();
    tokio::spawn(async move {
        let mut packet = [0; 4096];
        loop {
            let (size, peer) = dns.recv_from(&mut packet).await.unwrap();
            let request = Message::from_vec(&packet[..size]).unwrap();
            let query = &request.queries[0];
            assert_eq!(query.name.to_ascii(), format!("{NAME}."));
            let mut reply = Message::response(request.metadata.id, request.metadata.op_code);
            reply.add_query(query.clone());
            match query.query_type {
                RecordType::A => {
                    for ip in [Ipv4Addr::new(127, 0, 0, 2), Ipv4Addr::LOCALHOST] {
                        reply.add_answer(Record::from_rdata(
                            query.name.clone(),
                            60,
                            RData::A(A(ip)),
                        ));
                    }
                }
                RecordType::AAAA => {
                    reply.add_answer(Record::from_rdata(
                        query.name.clone(),
                        60,
                        RData::AAAA(AAAA("2001:db8::1".parse().unwrap())),
                    ));
                }
                _ => panic!("unexpected DNS query"),
            }
            dns.send_to(&reply.to_vec().unwrap(), peer).await.unwrap();
        }
    });
    let mut nameserver = NameServerConfig::udp(address.ip());
    nameserver.connections[0].port = address.port();
    let mut builder = TokioResolver::builder_with_config(
        ResolverConfig::from_name_servers(vec![nameserver]),
        TokioRuntimeProvider::default(),
    );
    builder.options_mut().ip_strategy = LookupIpStrategy::Ipv6AndIpv4;
    let resolver = HickoryResolver(std::sync::OnceLock::from(Ok(builder.build().unwrap())));
    let addresses: Vec<_> = resolver
        .resolve(format!("{NAME}.").parse().unwrap())
        .await
        .unwrap()
        .collect();
    assert!(addresses[0].is_ipv6());
    assert_eq!(addresses.iter().filter(|addr| addr.is_ipv4()).count(), 2);

    let stub = Stub::start(|base, path| {
        let base = base.replace("127.0.0.1", NAME);
        match path {
            "/iss/.well-known/openid-configuration" => json_reply(&json!({
                "issuer": format!("{base}/iss"), "jwks_uri": format!("{base}/keys")
            })),
            "/keys" => json_reply(&keys_json()),
            _ => panic!("unexpected issuer path"),
        }
    })
    .await;
    let settings = OperatorSettings::new_with_outbound(
        &stub.issuer().replace("127.0.0.1", NAME),
        AUDIENCE,
        None,
        "fixture",
        MAP,
        munarium_matrix_server_client::OutboundTls::optional(),
    )
    .unwrap();
    let source = HttpKeySource::with_resolver(
        &settings,
        Duration::from_secs(2),
        Duration::from_secs(5),
        resolver,
    );
    assert_eq!(fetch(&source).await.unwrap().keys.len(), 1);
    assert_eq!(
        stub.seen(),
        ["/iss/.well-known/openid-configuration", "/keys"]
    );
}

/// The happy path the refusals below are measured against: discovery names
/// this issuer and a loopback `jwks_uri`, and the keys load.
#[tokio::test]
async fn discovery_then_keys_from_a_stub_issuer() {
    let stub = Stub::start(|base, path| match path {
        "/iss/.well-known/openid-configuration" => json_reply(&json!({
            "issuer": format!("{base}/iss"), "jwks_uri": format!("{base}/keys")
        })),
        "/keys" => json_reply(&keys_json()),
        _ => Reply::Raw(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n".to_vec()),
    })
    .await;
    let set = fetch(&stub.source(None)).await.unwrap();
    assert_eq!(set.keys.len(), 1);
    assert_eq!(
        stub.seen(),
        ["/iss/.well-known/openid-configuration", "/keys"]
    );
}

/// A discovery document that names another issuer is refused, and its
/// `jwks_uri` is never fetched.
#[tokio::test]
async fn a_discovery_document_for_another_issuer_is_refused() {
    let stub = Stub::start(|base, path| match path {
        "/iss/.well-known/openid-configuration" => json_reply(&json!({
            "issuer": format!("{base}/someone-else"), "jwks_uri": format!("{base}/keys")
        })),
        _ => json_reply(&keys_json()),
    })
    .await;
    let err = fetch(&stub.source(None)).await.unwrap_err();
    assert!(err.contains("different issuer"), "{err}");
    assert!(!err.contains("127.0.0.1"), "errors never name a URL: {err}");
    assert_eq!(stub.seen(), ["/iss/.well-known/openid-configuration"]);
}

/// A `jwks_uri` that is not a URL, or has a scheme other than https or
/// http, is refused before anything is fetched, each with its own reason.
/// (An `http://` one is refused under the default outbound rule; that case
/// is in `crate::tls::tests`, against an HTTPS issuer.)
#[tokio::test]
async fn a_jwks_uri_that_is_not_https_is_refused() {
    for (jwks_uri, reason) in [
        (
            "ftp://keys.invalid/keys",
            "jwks_uri has an unsupported scheme",
        ),
        ("file:///etc/keys", "jwks_uri has an unsupported scheme"),
        ("not a url", "jwks_uri is not a URL"),
        ("/relative/keys", "jwks_uri is not a URL"),
    ] {
        let stub = Stub::start(move |base, path| match path {
            "/iss/.well-known/openid-configuration" => json_reply(&json!({
                "issuer": format!("{base}/iss"), "jwks_uri": jwks_uri
            })),
            _ => json_reply(&keys_json()),
        })
        .await;
        let err = fetch(&stub.source(None)).await.unwrap_err();
        assert_eq!(err, format!("issuer discovery: {reason}"), "{jwks_uri}");
        assert_eq!(stub.seen(), ["/iss/.well-known/openid-configuration"]);
    }
}

/// A redirect is an answer, not a pointer: the fetch is refused and the
/// target is never requested.
#[tokio::test]
async fn a_redirect_is_refused_not_followed() {
    let stub = Stub::start(|base, path| match path {
        "/moved" => Reply::Raw(
            format!(
                "HTTP/1.1 302 Found\r\nlocation: {base}/keys\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
            )
            .into_bytes(),
        ),
        _ => json_reply(&keys_json()),
    })
    .await;
    let moved = format!("{}/moved", stub.base);
    let err = fetch(&stub.source(Some(&moved))).await.unwrap_err();
    assert_eq!(err, "issuer keys: HTTP 302");
    assert_eq!(stub.seen(), ["/moved"]);
}

/// A key set larger than 1 MiB is refused, whether the server declares its
/// length or streams it; one under the cap loads.
#[tokio::test]
async fn a_key_document_over_the_cap_is_refused() {
    fn padded(pad: usize) -> Vec<u8> {
        let mut doc = keys_json();
        doc["pad"] = json!("x".repeat(pad));
        doc.to_string().into_bytes()
    }
    let stub = Stub::start(|_, path| {
        let streamed = |body: Vec<u8>| {
            // No content-length: the body runs until the connection closes.
            let mut r = b"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nconnection: close\r\n\r\n"
                .to_vec();
            r.extend(body);
            Reply::Raw(r)
        };
        match path {
            "/small" => streamed(padded(512 * 1024)),
            "/streamed" => streamed(padded(MAX_DOCUMENT_BYTES)),
            // Declares 2 MiB and sends a few bytes: refused on the header,
            // before any body is read.
            "/declared" => Reply::Raw(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{{}}",
                    2 * MAX_DOCUMENT_BYTES
                )
                .into_bytes(),
            ),
            _ => Reply::Raw(b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\n\r\n".to_vec()),
        }
    })
    .await;
    let url = |p: &str| format!("{}{p}", stub.base);
    assert_eq!(
        fetch(&stub.source(Some(&url("/small"))))
            .await
            .unwrap()
            .keys
            .len(),
        1
    );
    let want = format!("issuer keys: larger than {MAX_DOCUMENT_BYTES} bytes");
    assert_eq!(
        fetch(&stub.source(Some(&url("/streamed"))))
            .await
            .unwrap_err(),
        want
    );
    assert_eq!(
        fetch(&stub.source(Some(&url("/declared"))))
            .await
            .unwrap_err(),
        want
    );
}

/// An issuer that accepts and never answers costs one timeout, then a
/// refusal naming the category, never the URL.
#[tokio::test]
async fn an_issuer_that_never_answers_times_out() {
    let stub = Stub::start(|_, _| Reply::Hang).await;
    let keys = format!("{}/keys", stub.base);
    let started = Instant::now();
    let err = fetch(&stub.source(Some(&keys))).await.unwrap_err();
    assert_eq!(err, "issuer keys: request failed (timeout)");
    assert!(started.elapsed() < Duration::from_secs(5));
}
