// SPDX-License-Identifier: Apache-2.0
//! Console identity verification for proxy and direct sign-in.

use jsonwebtoken::errors::ErrorKind;
use jsonwebtoken::jwk::{
    AlgorithmParameters, EllipticCurve, Jwk, JwkSet, KeyOperations, PublicKeyUse,
};
use jsonwebtoken::{Algorithm, DecodingKey, Validation};
use munarium_access::signed_token::{names_unknown_algorithm, SignedToken};
use serde::{de::DeserializeOwned, Deserialize};
use std::collections::BTreeMap;
use std::time::Duration;
use tokio::{sync::Mutex, time::Instant};

mod direct;
mod dns;
mod workload;
pub(crate) use direct::{new_attempt, redeem};
pub(crate) use workload::{claimed_identity, WorkloadIssuer, WorkloadToken};

pub(crate) const CALLBACK: &str = "/admin/oidc/callback";

#[derive(Debug)]
pub(crate) struct Direct {
    pub(crate) redirect_uri: String,
    pub(crate) secret: Option<crate::dashboard::Secret>,
    /// The environment variable or `file:` path the secret was read from.
    pub(crate) secret_ref: Option<String>,
}

pub(crate) fn loopback(url: &reqwest::Url) -> bool {
    url.host_str().is_some_and(|host| {
        host == "localhost"
            || host
                .trim_matches(['[', ']'])
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

const MAX_TOKEN: usize = 64 * 1024;
const MAX_DOCUMENT: usize = 1024 * 1024;
const REFRESH: Duration = Duration::from_secs(3600);
const RETRY: Duration = Duration::from_secs(60);

#[derive(Deserialize)]
pub(crate) struct Claims {
    pub(crate) iss: String,
    pub(crate) sub: String,
    #[serde(rename = "iat")]
    issued_at: i64,
    #[serde(default)]
    pub(crate) exp: serde_json::Value,
    #[serde(default)]
    aud: serde_json::Value,
    #[serde(default)]
    pub(crate) jti: serde_json::Value,
    pub(crate) nonce: Option<String>,
    azp: Option<String>,
    #[serde(rename = "nbf")]
    _not_before: Option<u64>,
    pub(crate) oid: Option<String>,
    #[serde(default)]
    pub(crate) groups: Vec<String>,
    #[serde(default)]
    pub(crate) roles: Vec<String>,
    name: Option<String>,
    preferred_username: Option<String>,
    email: Option<String>,
    #[serde(default)]
    hasgroups: bool,
    #[serde(default, rename = "_claim_names")]
    claim_names: BTreeMap<String, serde_json::Value>,
}

impl Claims {
    pub(crate) fn check_grant_clock(&self, now: i64) -> Result<(), Refusal> {
        if self.exp.as_i64().is_none_or(|exp| exp <= now) {
            return Err(Refusal::Expired);
        }
        if !(now - 600..=now + 60).contains(&self.issued_at) {
            return Err(Refusal::Age);
        }
        Ok(())
    }

    /// Only mapping inputs and the existing display label survive exchange.
    pub(crate) fn mapping_inputs(&self, audience: &str) -> serde_json::Value {
        serde_json::json!({"iss":self.iss,"aud":audience,"sub":self.sub,"name":self.display(),
            "oid":self.oid,"roles":self.roles,"groups":self.groups,"hasgroups":self.groups_overage(),"iat":self.issued_at})
    }

    pub(crate) fn groups_overage(&self) -> bool {
        self.hasgroups || self.claim_names.contains_key("groups")
    }

    pub(crate) fn display(&self) -> String {
        [&self.name, &self.preferred_username, &self.email]
            .into_iter()
            .filter_map(Option::as_deref)
            .chain(std::iter::once(self.sub.as_str()))
            .map(|s| {
                s.chars()
                    .filter(|c| !c.is_control() && !matches!(c,
                        '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
                    .take(200)
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
            .find(|s| !s.is_empty())
            .unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    Invalid,
    Issuer,
    Audience,
    Algorithm,
    Expired,
    Age,
    UnknownKey,
    KeysUnavailable,
}

impl Refusal {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Invalid => "token_invalid",
            Self::Issuer => "wrong_issuer",
            Self::Audience => "wrong_audience",
            Self::Algorithm => "wrong_algorithm",
            Self::Expired => "token_expired",
            Self::Age => "token_age",
            Self::UnknownKey => "unknown_key",
            Self::KeysUnavailable => "issuer_keys_unavailable",
        }
    }
}

#[derive(Deserialize)]
struct Discovery {
    issuer: String,
    jwks_uri: String,
    #[serde(flatten)]
    endpoints: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Default)]
struct Cache {
    keys: Option<JwkSet>,
    loaded: Option<Instant>,
    attempted: Option<Instant>,
}

#[derive(Debug)]
pub(crate) struct Verifier {
    pub(crate) issuer: String,
    pub(crate) audience: String,
    jwks_url: Option<reqwest::Url>,
    discovered_jwks_url: std::sync::RwLock<Option<reqwest::Url>>,
    client: reqwest::Client,
    outbound: munarium_providers::outbound::OutboundPolicy,
    cache: Mutex<Cache>,
    direct_discovery: Option<Mutex<Option<direct::CachedDiscovery>>>,
}

impl Verifier {
    pub(crate) fn new(
        issuer: String,
        audience: String,
        jwks_url: Option<String>,
        outbound: &munarium_providers::outbound::OutboundPolicy,
    ) -> Result<Self, String> {
        let issuer_url = check_url(outbound, "MUNARIUM_CONSOLE_OIDC_ISSUER", &issuer)?;
        if issuer_url.query().is_some() {
            return Err("MUNARIUM_CONSOLE_OIDC_ISSUER must not contain a query".into());
        }
        let jwks_url = jwks_url
            .as_deref()
            .map(|url| check_url(outbound, "MUNARIUM_CONSOLE_OIDC_JWKS_URL", url))
            .transpose()?;
        let client = issuer_client_builder(outbound, dns::IssuerDns::default())
            .build()
            .map_err(|_| "could not build console OIDC client")?;
        Ok(Self {
            issuer,
            audience,
            jwks_url,
            discovered_jwks_url: std::sync::RwLock::default(),
            client,
            outbound: outbound.clone(),
            cache: Mutex::default(),
            direct_discovery: None,
        })
    }

    /// The configured key-set address, without the one found by discovery.
    pub(crate) fn configured_keys(&self) -> Option<&str> {
        self.jwks_url.as_ref().map(reqwest::Url::as_str)
    }

    pub(crate) fn outbound(&self) -> &munarium_providers::outbound::OutboundPolicy {
        &self.outbound
    }

    /// The override or the most recent discovery URL that supplied usable keys.
    /// Reading it does not perform discovery or wait for an issuer request.
    pub(crate) fn jwks_url(&self) -> Option<(reqwest::Url, &'static str)> {
        if let Some(url) = &self.jwks_url {
            return Some((url.clone(), "environment"));
        }
        self.discovered_jwks_url
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .map(|url| (url, "OIDC discovery"))
    }

    async fn fetch<T: DeserializeOwned>(&self, url: reqwest::Url) -> Result<T, Refusal> {
        self.send(self.client.get(url)).await
    }

    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, Refusal> {
        let mut response = request.send().await.map_err(|_| Refusal::KeysUnavailable)?;
        if !response.status().is_success() {
            return Err(Refusal::KeysUnavailable);
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| Refusal::KeysUnavailable)?
        {
            if chunk.len() > MAX_DOCUMENT - bytes.len() {
                return Err(Refusal::KeysUnavailable);
            }
            bytes.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&bytes).map_err(|_| Refusal::KeysUnavailable)
    }

    pub(crate) fn enable_direct(&mut self) -> Result<(), String> {
        self.require_secure_transport()?;
        self.direct_discovery = Some(Mutex::default());
        Ok(())
    }

    pub(crate) fn require_secure_transport(&self) -> Result<(), String> {
        let url = check_url(&self.outbound, "MUNARIUM_CONSOLE_OIDC_ISSUER", &self.issuer)?;
        if url.scheme() != "https" && !loopback(&url) {
            return Err(
                "MUNARIUM_CONSOLE_OIDC_ISSUER requires HTTPS except on loopback in oidc mode"
                    .into(),
            );
        }
        if self.jwks_url.as_ref().is_some_and(|keys| {
            keys.scheme() != "https" && (url.scheme() == "https" || !loopback(keys))
        }) {
            return Err("MUNARIUM_CONSOLE_OIDC_JWKS_URL requires HTTPS for this issuer".into());
        }
        Ok(())
    }

    fn endpoint(&self, raw: &str) -> Result<reqwest::Url, Refusal> {
        let url = check_url(&self.outbound, "discovered endpoint", raw)
            .map_err(|_| Refusal::KeysUnavailable)?;
        // Providers may publish distinct hosts. Enforce transport on each
        // URL, including loopback-only plaintext for a direct test issuer.
        if url.scheme() != "https"
            && (self.issuer.to_ascii_lowercase().starts_with("https:")
                || (self.direct_discovery.is_some() && !loopback(&url)))
        {
            return Err(Refusal::KeysUnavailable);
        }
        Ok(url)
    }

    async fn discovery(&self) -> Result<(Discovery, reqwest::Url), Refusal> {
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.issuer.trim_end_matches('/')
        );
        let discovery: Discovery = self
            .fetch(url.parse().map_err(|_| Refusal::KeysUnavailable)?)
            .await?;
        if discovery.issuer != self.issuer {
            return Err(Refusal::KeysUnavailable);
        }
        let keys = self.endpoint(&discovery.jwks_uri)?;
        Ok((discovery, keys))
    }

    async fn fetch_keys(&self, grant: bool) -> Result<JwkSet, Refusal> {
        let url = match &self.jwks_url {
            Some(url) => url.clone(),
            None if self.direct_discovery.is_some() => {
                self.endpoints()
                    .await
                    .map_err(|_| Refusal::KeysUnavailable)?
                    .keys
            }
            None => self.discovery().await?.1,
        };
        if grant && url.scheme() != "https" && !loopback(&url) {
            return Err(Refusal::KeysUnavailable);
        }
        let keys: JwkSet = self.fetch(url.clone()).await?;
        if !(1..=64).contains(&keys.keys.len()) || keys.keys.iter().any(names_unknown_algorithm) {
            return Err(Refusal::KeysUnavailable);
        }
        if self.jwks_url.is_none() {
            *self
                .discovered_jwks_url
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(url);
        }
        Ok(keys)
    }

    async fn key(&self, kid: &str, alg: Algorithm) -> Result<DecodingKey, Refusal> {
        let mut cache = self.cache.lock().await;
        let stale = cache.loaded.is_none_or(|at| at.elapsed() >= REFRESH);
        let unknown = cache
            .keys
            .as_ref()
            .and_then(|keys| keys.find(kid))
            .is_none();
        if (stale || unknown) && cache.attempted.is_none_or(|at| at.elapsed() >= RETRY) {
            cache.attempted = Some(Instant::now());
            match self.fetch_keys(false).await {
                Ok(keys) => {
                    cache.keys = Some(keys);
                    cache.loaded = Some(Instant::now());
                }
                Err(reason) => {
                    tracing::warn!(reason = reason.code(), "console issuer key fetch failed")
                }
            }
        }
        if cache.loaded.is_none_or(|at| at.elapsed() >= REFRESH) {
            return Err(Refusal::KeysUnavailable);
        }
        let keys = cache.keys.as_ref().ok_or(Refusal::KeysUnavailable)?;
        Self::matching_key(keys, kid, alg, self.direct_discovery.is_some())
    }

    fn matching_key(
        keys: &JwkSet,
        kid: &str,
        alg: Algorithm,
        precise: bool,
    ) -> Result<DecodingKey, Refusal> {
        let mut matching = keys
            .keys
            .iter()
            .filter(|jwk| jwk.common.key_id.as_deref() == Some(kid));
        let key = matching.next().ok_or(Refusal::UnknownKey)?;
        if !key_fits(key, alg) {
            return Err(if precise {
                Refusal::Algorithm
            } else {
                Refusal::Invalid
            });
        }
        if matching.next().is_some() {
            return Err(Refusal::Invalid);
        }
        DecodingKey::from_jwk(key).map_err(|_| Refusal::Invalid)
    }

    pub(crate) async fn verify(&self, token: &str) -> Result<Claims, Refusal> {
        self.verify_token(token, false).await
    }

    /// Each new delegation, including a renewal, requires a working issuer.
    /// Existing grants are checked against shared state without network IO.
    pub(crate) async fn verify_grant(&self, token: &str) -> Result<Claims, Refusal> {
        self.verify_token(token, true).await
    }

    async fn verify_token(&self, token: &str, grant: bool) -> Result<Claims, Refusal> {
        let direct = grant || self.direct_discovery.is_some();
        let (token, alg, kid) = read_token(token, direct)?;
        let key = if grant {
            let keys = self.fetch_keys(true).await?;
            Self::matching_key(&keys, &kid, alg, true)?
        } else {
            self.key(&kid, alg).await?
        };
        let claims: Claims = self.signed_claims(&token, &key, direct)?;
        if claims.sub.trim().is_empty()
            || claims.azp.as_ref().is_some_and(|azp| azp != &self.audience)
        {
            return Err(Refusal::Invalid);
        }
        if grant {
            if sole_audience(&claims.aud) != Some(self.audience.as_str()) {
                return Err(Refusal::Audience);
            }
            claims.check_grant_clock(chrono::Utc::now().timestamp())?;
        }
        Ok(claims)
    }

    /// Verifies the signature first, so that every other refusal is only
    /// reported for a token that this issuer has signed.
    fn signed_claims<T: DeserializeOwned>(
        &self,
        token: &SignedToken<'_>,
        key: &DecodingKey,
        direct: bool,
    ) -> Result<T, Refusal> {
        let mut validation = Validation::new(token.algorithm());
        validation.set_issuer(&[&self.issuer]);
        validation.set_audience(&[&self.audience]);
        validation.set_required_spec_claims(&["iss", "aud", "exp", "sub"]);
        // `nbf` is optional, because OpenID Connect does not define it and
        // several issuers omit it. When present it must be a number.
        validation.validate_nbf = true;
        validation.leeway = 60;
        token
            .claims(key, validation)
            .map_err(|err| match err.kind() {
                ErrorKind::ExpiredSignature => Refusal::Expired,
                ErrorKind::InvalidIssuer if direct => Refusal::Issuer,
                ErrorKind::InvalidAudience if direct => Refusal::Audience,
                _ => Refusal::Invalid,
            })
    }
}

/// The checks that need no key: size, form, algorithm and key ID.
fn read_token(token: &str, direct: bool) -> Result<(SignedToken<'_>, Algorithm, String), Refusal> {
    if token.len() > MAX_TOKEN {
        return Err(Refusal::Invalid);
    }
    if !munarium_access::token_crypto::ready() {
        tracing::error!("another token signature provider is installed in this process");
        return Err(Refusal::KeysUnavailable);
    }
    let algorithm_error = if direct {
        Refusal::Algorithm
    } else {
        Refusal::Invalid
    };
    let token = SignedToken::parse(token).ok_or(algorithm_error)?;
    let alg = token.algorithm();
    if matches!(alg, Algorithm::HS256 | Algorithm::HS384 | Algorithm::HS512) {
        return Err(algorithm_error);
    }
    let kid = token
        .key_id()
        .filter(|kid| !kid.is_empty())
        .ok_or(Refusal::Invalid)?
        .to_owned();
    Ok((token, alg, kid))
}

fn sole_audience(aud: &serde_json::Value) -> Option<&str> {
    match aud {
        serde_json::Value::Array(list) if list.len() == 1 => list[0].as_str(),
        other => other.as_str(),
    }
}

fn issuer_client_builder(
    outbound: &munarium_providers::outbound::OutboundPolicy,
    dns: dns::IssuerDns,
) -> reqwest::ClientBuilder {
    outbound
        .client_builder()
        .dns_resolver(std::sync::Arc::new(dns))
        .timeout(Duration::from_secs(5))
}

fn check_url(
    outbound: &munarium_providers::outbound::OutboundPolicy,
    setting: &str,
    value: &str,
) -> Result<reqwest::Url, String> {
    let err = || {
        format!("{setting} must be an absolute HTTPS URL (HTTP requires the outbound TLS opt-out)")
    };
    let url: reqwest::Url = value.parse().map_err(|_| err())?;
    outbound.check_target(setting, value).map_err(|_| err())?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(err());
    }
    Ok(url)
}

fn key_fits(jwk: &Jwk, alg: Algorithm) -> bool {
    if jwk
        .common
        .public_key_use
        .as_ref()
        .is_some_and(|usage| *usage != PublicKeyUse::Signature)
        || jwk
            .common
            .key_operations
            .as_ref()
            .is_some_and(|ops| !ops.contains(&KeyOperations::Verify))
        || jwk
            .common
            .key_algorithm
            .is_some_and(|declared| declared.to_string() != format!("{alg:?}"))
    {
        return false;
    }
    match (&jwk.algorithm, alg) {
        (
            AlgorithmParameters::RSA(_),
            Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512,
        ) => true,
        (AlgorithmParameters::EllipticCurve(key), Algorithm::ES256) => {
            key.curve == EllipticCurve::P256
        }
        (AlgorithmParameters::EllipticCurve(key), Algorithm::ES384) => {
            key.curve == EllipticCurve::P384
        }
        (AlgorithmParameters::OctetKeyPair(key), Algorithm::EdDSA) => {
            key.curve == EllipticCurve::Ed25519
        }
        _ => false,
    }
}

#[cfg(test)]
mod token_table_tests;

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use axum::{routing::get, Json, Router};
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use ring::signature::Ed25519KeyPair;
    use serde_json::{json, Value};
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::task::JoinHandle;

    /// Aborts a stub's task when the test ends.
    pub(super) struct Serving(JoinHandle<()>);

    impl Drop for Serving {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    /// Serves one key set on loopback and returns its URL.
    pub(super) async fn serve_keys(keys: Value) -> (String, Serving) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/keys", listener.local_addr().unwrap());
        let router = Router::new().route("/keys", get(move || async move { Json(keys) }));
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        (url, Serving(task))
    }

    pub(crate) struct Issuer {
        pub(crate) url: String,
        signing: Ed25519KeyPair,
        pub(crate) keys: Value,
        hits: Arc<AtomicUsize>,
        task: JoinHandle<()>,
    }

    impl Drop for Issuer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    impl Issuer {
        pub(crate) async fn start() -> Self {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}", listener.local_addr().unwrap());
            let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ED25519).unwrap();
            let signing = Ed25519KeyPair::from_pkcs8_maybe_unchecked(&key.serialize_der()).unwrap();
            let keys = json!({"keys":[{
                "kty":"OKP","crv":"Ed25519","x":URL_SAFE_NO_PAD.encode(key.public_key_raw()),
                "use":"sig","kid":"issuer-key","alg":"EdDSA"
            }]});
            let discovery = json!({"issuer":url, "jwks_uri":format!("{url}/keys")});
            let hits = Arc::new(AtomicUsize::new(0));
            let counted = hits.clone();
            let served_keys = keys.clone();
            let router = Router::new()
                .route(
                    "/.well-known/openid-configuration",
                    get(move || {
                        let discovery = discovery.clone();
                        async move { Json(discovery) }
                    }),
                )
                .route(
                    "/keys",
                    get(move || {
                        let keys = served_keys.clone();
                        counted.fetch_add(1, Ordering::Relaxed);
                        async move { Json(keys) }
                    }),
                );
            let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
            Self {
                url,
                signing,
                keys,
                hits,
                task,
            }
        }

        pub(crate) fn claims(&self, subject: &str) -> Value {
            let now = chrono::Utc::now().timestamp();
            json!({
                "iss":self.url, "aud":"console-test", "sub":subject, "name":"Test operator",
                "exp":now + 600, "nbf":now - 1, "iat":now
            })
        }

        pub(crate) fn sign(&self, claims: &Value, kid: &str) -> String {
            let header = json!({"typ":"JWT", "alg":"EdDSA", "kid":kid});
            let signed = format!(
                "{}.{}",
                URL_SAFE_NO_PAD.encode(header.to_string()),
                URL_SAFE_NO_PAD.encode(claims.to_string())
            );
            let signature = self.signing.sign(signed.as_bytes());
            format!("{signed}.{}", URL_SAFE_NO_PAD.encode(signature))
        }

        fn verifier(&self, keys: Option<String>) -> Verifier {
            Verifier::new(
                self.url.clone(),
                "console-test".into(),
                keys,
                &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
            )
            .unwrap()
        }
    }

    #[tokio::test]
    async fn delegated_proof_checks_use_the_issuer_and_clock() {
        let issuer = Issuer::start().await;
        let verifier = issuer.verifier(None);
        let now = chrono::Utc::now().timestamp();
        let mut baseline = issuer.claims("alice");
        baseline["jti"] = json!("assertion-1");
        let proof = issuer.sign(&baseline, "issuer-key");
        let mut actual = Vec::new();
        let mut expected = Vec::new();
        for (name, field, value, key, result) in [
            ("valid", "iat", json!(now), "issuer-key", None),
            (
                "expired",
                "exp",
                json!(now - 1),
                "issuer-key",
                Some("token_expired"),
            ),
            (
                "old",
                "iat",
                json!(now - 601),
                "issuer-key",
                Some("token_age"),
            ),
            (
                "future",
                "iat",
                json!(now + 120),
                "issuer-key",
                Some("token_age"),
            ),
            (
                "issuer",
                "iss",
                json!("https://other.example"),
                "issuer-key",
                Some("wrong_issuer"),
            ),
            (
                "audience",
                "aud",
                json!("other"),
                "issuer-key",
                Some("wrong_audience"),
            ),
            (
                "additional audience",
                "aud",
                json!(["console-test", "other"]),
                "issuer-key",
                Some("wrong_audience"),
            ),
            (
                "authorized party",
                "azp",
                json!("other"),
                "issuer-key",
                Some("token_invalid"),
            ),
            (
                "unknown key",
                "iat",
                json!(now),
                "other",
                Some("unknown_key"),
            ),
        ] {
            let mut claims = baseline.clone();
            claims[field] = value;
            let signed = issuer.sign(&claims, key);
            let outcome = verifier.verify_grant(&signed).await.err().map(|e| e.code());
            actual.push((name, outcome));
            expected.push((name, result));
        }
        let mut wrong_key = issuer.keys.clone();
        wrong_key["keys"][0]["alg"] = json!("ES256");
        let (url, _server) = serve_keys(wrong_key).await;
        let mismatch = issuer.verifier(Some(url)).verify_grant(&proof).await;
        actual.push(("algorithm", mismatch.err().map(|e| e.code())));
        expected.push(("algorithm", Some("wrong_algorithm")));
        drop(issuer);
        actual.push((
            "outage",
            verifier.verify_grant(&proof).await.err().map(|e| e.code()),
        ));
        expected.push(("outage", Some("issuer_keys_unavailable")));
        assert_eq!(actual, expected);
    }

    #[tokio::test]
    async fn verifies_signed_claims_and_rejects_invalid_tokens_and_key_fetches() {
        let issuer = Issuer::start().await;
        let foreign = Issuer::start().await;
        let verifier = issuer.verifier(None);
        let valid = issuer.claims("alice");
        let token = issuer.sign(&valid, "issuer-key");
        assert_eq!(verifier.verify(&token).await.unwrap().sub, "alice");
        for (key, value, expected) in [
            ("iss", json!(foreign.url), Refusal::Invalid),
            ("aud", json!("wrong-audience"), Refusal::Invalid),
            ("azp", json!("wrong-authorized-party"), Refusal::Invalid),
            ("exp", json!(1), Refusal::Expired),
            (
                "nbf",
                json!(chrono::Utc::now().timestamp() + 120),
                Refusal::Invalid,
            ),
            ("nbf", json!("invalid"), Refusal::Invalid),
            ("sub", json!(""), Refusal::Invalid),
            ("iat", json!(null), Refusal::Invalid),
        ] {
            let mut invalid = valid.clone();
            invalid[key] = value;
            let token = issuer.sign(&invalid, "issuer-key");
            assert_eq!(verifier.verify(&token).await.err(), Some(expected), "{key}");
        }
        assert_eq!(
            verifier
                .verify(&foreign.sign(&valid, "issuer-key"))
                .await
                .err(),
            Some(Refusal::Invalid),
        );
        for kid in ["unknown-key", "another-unknown-key"] {
            assert_eq!(
                verifier.verify(&issuer.sign(&valid, kid)).await.err(),
                Some(Refusal::UnknownKey)
            );
        }
        assert_eq!(issuer.hits.load(Ordering::Relaxed), 1);
        let broken = issuer.verifier(Some(format!("{}/missing", issuer.url)));
        assert_eq!(
            broken.verify(&token).await.err(),
            Some(Refusal::KeysUnavailable)
        );
        assert!(Verifier::new(
            issuer.url.clone(),
            "console-test".into(),
            None,
            &munarium_providers::outbound::OutboundPolicy::required(),
        )
        .is_err());
    }

    #[tokio::test]
    async fn refuses_symmetric_and_unsigned_tokens_before_fetching_keys() {
        let issuer = Issuer::start().await;
        let verifier = issuer.verifier(None);
        let claims = issuer.claims("alice");
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(br#"{"alg":"HS256","kid":"issuer-key"}"#),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let secret = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, b"test-only");
        let symmetric = format!(
            "{signed}.{}",
            URL_SAFE_NO_PAD.encode(ring::hmac::sign(&secret, signed.as_bytes()))
        );
        let unsigned = format!(
            "{}.{}.",
            URL_SAFE_NO_PAD.encode(br#"{"alg":"none","kid":"issuer-key"}"#),
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap())
        );
        assert_eq!(
            verifier.verify(&symmetric).await.err(),
            Some(Refusal::Invalid)
        );
        assert_eq!(
            verifier.verify(&unsigned).await.err(),
            Some(Refusal::Invalid)
        );
        assert_eq!(issuer.hits.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn only_fetches_issuer_keys_over_verified_tls() {
        use crate::test_support::certs::RunPki;
        use crate::test_support::stubs::{Reply, Stub, Transport};
        use munarium_providers::outbound::OutboundPolicy;

        let issuer = Issuer::start().await;
        let pki = RunPki::generate();
        let target = Stub::start(&pki, Transport::Tls).await;
        target.set("GET", "/keys", Reply::Json(200, issuer.keys.clone()));
        let mut claims = issuer.claims("alice");
        claims["iss"] = json!(target.url());
        let token = issuer.sign(&claims, "issuer-key");
        let verifier = |policy: &OutboundPolicy| {
            Verifier::new(
                target.url().to_owned(),
                "console-test".into(),
                Some(format!("{}/keys", target.url())),
                policy,
            )
            .unwrap()
        };
        let required = OutboundPolicy::required();
        assert_eq!(
            verifier(&required).verify(&token).await.err(),
            Some(Refusal::KeysUnavailable)
        );
        assert!(target.seen().is_empty());
        let trusted = required.with_bundle_pem(pki.ca_pem().as_bytes()).unwrap();
        assert!(verifier(&trusted).verify(&token).await.is_ok());
        assert!(!target.saw_value(&token));

        let redirected = Stub::start(&pki, Transport::Tls).await;
        redirected.set(
            "GET",
            "/keys",
            Reply::Redirect(format!("{}/keys", target.url())),
        );
        let verifier = Verifier::new(
            redirected.url().to_owned(),
            "console-test".into(),
            Some(format!("{}/keys", redirected.url())),
            &trusted,
        )
        .unwrap();
        assert_eq!(
            verifier.verify(&token).await.err(),
            Some(Refusal::KeysUnavailable)
        );
        assert_eq!(target.seen().len(), 1);
    }
}

#[cfg(test)]
#[test]
fn direct_endpoint_transport() {
    use munarium_providers::outbound::OutboundPolicy;
    for policy in [
        OutboundPolicy::required(),
        OutboundPolicy::plaintext_allowed(),
    ] {
        let mut verifier = Verifier::new(
            "https://issuer.example".into(),
            "console".into(),
            None,
            &policy,
        )
        .unwrap();
        verifier.enable_direct().unwrap();
        assert!(verifier.endpoint("https://keys.example/jwks").is_ok());
        assert!(verifier.endpoint("http://127.0.0.1/keys").is_err());
        assert!(verifier.endpoint("http://identity.internal/token").is_err());
    }
}
