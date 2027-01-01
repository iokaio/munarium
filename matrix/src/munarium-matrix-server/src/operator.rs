// SPDX-License-Identifier: Apache-2.0
//! Operator identity (1.6.0).
//!
//! When Server's console acts on Matrix for a person signed in through an
//! authenticating proxy, it sends two credentials:
//!
//! ```text
//! Authorization: Bearer <Matrix service token>
//! X-Munarium-Operator-Token: <the operator's OIDC ID token>
//! ```
//!
//! With `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`, Matrix:
//!
//! 1. authenticates the service token as always (401 when it fails);
//! 2. verifies the operator token itself: signature against the issuer's
//!    published keys, exact issuer, exact audience, expiry and not-before
//!    with 60 s of skew (401 `operator_token_invalid`). It **never** falls
//!    back to the service token's role;
//! 3. resolves its own mapping file to one tenant and a set of Matrix roles
//!    (403 `operator_not_mapped`, `operator_groups_overage` or
//!    `operator_mapping_ambiguous`);
//! 4. requires that tenant to equal the service token's tenant (403
//!    `operator_tenant_mismatch`);
//! 5. runs the request as the operator, and journals the operator as the
//!    actor with `via = server-console`.
//!
//! Both credentials are required so that an ID token on its own, which passes
//! through browsers and proxies, is never a Matrix credential.
//!
//! Plain identity headers (`X-Forwarded-User`, `X-Forwarded-Email`,
//! `X-Forwarded-Groups`, `X-Forwarded-Access-Token`, `X-Auth-Request-*`,
//! `Remote-User`) are never read. Identity comes only from a signed token.

use crate::state::{AppState, Caller, OperatorIdentity};
use axum::http::HeaderMap;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use jsonwebtoken::jwk::{Jwk, JwkSet, KeyAlgorithm, PublicKeyUse};
use jsonwebtoken::{Algorithm, DecodingKey, Header, Validation};
use munarium_matrix_core::{Refusal, RefusalClass};
use munarium_matrix_types::dto::Problem;
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

mod token_crypto;

/// The header that carries the operator's ID token.
pub const OPERATOR_TOKEN_HEADER: &str = "x-munarium-operator-token";
/// The header that names Server's console session in shared-credential mode.
pub const CONSOLE_SESSION_HEADER: &str = "x-munarium-console-session";

/// Clock skew allowed on `exp` and `nbf`.
const LEEWAY_SECONDS: u64 = 60;
/// An unknown key id refetches the key set at most this often.
const UNKNOWN_KEY_REFETCH: Duration = Duration::from_secs(60);
/// How often a healthy key set is refreshed in the background.
const REFRESH_INTERVAL: Duration = Duration::from_secs(3600);
/// Backoff bounds while the key set cannot be fetched.
const RETRY_MIN: Duration = Duration::from_secs(1);
const RETRY_MAX: Duration = Duration::from_secs(60);
/// Bounds on what Matrix accepts from the issuer and from callers.
const MAX_KEYS: usize = 64;
const MAX_DOCUMENT_BYTES: usize = 1024 * 1024;
const MAX_TOKEN_BYTES: usize = 64 * 1024;
const MAX_DISPLAY_CHARS: usize = 200;
const MAX_SESSION_CHARS: usize = 128;

/// Asymmetric algorithms only. `HS*` would make the audience a shared secret
/// and `none` would make the signature optional.
const ALLOWED_ALGORITHMS: [Algorithm; 9] = [
    Algorithm::RS256,
    Algorithm::RS384,
    Algorithm::RS512,
    Algorithm::PS256,
    Algorithm::PS384,
    Algorithm::PS512,
    Algorithm::ES256,
    Algorithm::ES384,
    Algorithm::EdDSA,
];

// ---------------------------------------------------------------------------
// settings and the mapping file
// ---------------------------------------------------------------------------

/// `MUNARIUM_MATRIX_OPERATOR_*`, validated at startup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorSettings {
    /// The exact `iss` an operator token must carry.
    pub issuer: String,
    /// The exact `aud` it must carry: the proxy's client id.
    pub audience: String,
    /// The key-set URL, for an issuer without discovery. Otherwise
    /// `<issuer>/.well-known/openid-configuration` names it.
    pub jwks_url: Option<String>,
    /// Where the mapping was read from, for messages.
    pub map_file: String,
    pub map: OperatorMap,
    /// `MUNARIUM_MATRIX_OUTBOUND_TLS` and the CA bundle: whether the issuer
    /// may be `http://`, and which authorities its certificate may chain to.
    pub outbound: munarium_matrix_server_client::OutboundTls,
}

impl OperatorSettings {
    /// Validate the parts, under the default outbound rule (`https://` only,
    /// the built-in public roots). Every failure is a startup error.
    pub fn new(
        issuer: &str,
        audience: &str,
        jwks_url: Option<&str>,
        map_file: &str,
        map_text: &str,
    ) -> Result<Self, String> {
        Self::new_with_outbound(
            issuer,
            audience,
            jwks_url,
            map_file,
            map_text,
            munarium_matrix_server_client::OutboundTls::required(),
        )
    }

    /// As [`Self::new`], under the configured outbound rule: the issuer and
    /// key-set addresses must be `https://` unless it is `optional`.
    pub fn new_with_outbound(
        issuer: &str,
        audience: &str,
        jwks_url: Option<&str>,
        map_file: &str,
        map_text: &str,
        outbound: munarium_matrix_server_client::OutboundTls,
    ) -> Result<Self, String> {
        let issuer = issuer.trim().to_string();
        outbound.check_url("MUNARIUM_MATRIX_OPERATOR_ISSUER", &issuer)?;
        if issuer.contains('#') || issuer.contains('?') {
            return Err(
                "MUNARIUM_MATRIX_OPERATOR_ISSUER must not contain a query or fragment".into(),
            );
        }
        let audience = audience.trim().to_string();
        if audience.is_empty() {
            return Err("MUNARIUM_MATRIX_OPERATOR_AUDIENCE is empty".into());
        }
        let jwks_url = match jwks_url.map(str::trim).filter(|u| !u.is_empty()) {
            Some(u) => {
                outbound.check_url("MUNARIUM_MATRIX_OPERATOR_JWKS_URL", u)?;
                Some(u.to_string())
            }
            None => None,
        };
        let map = OperatorMap::parse(map_text)
            .map_err(|e| format!("MUNARIUM_MATRIX_OPERATOR_MAP_FILE {map_file}: {e}"))?;
        Ok(Self {
            issuer,
            audience,
            jwks_url,
            map_file: map_file.to_string(),
            map,
            outbound,
        })
    }
}

/// The identity mapping file.
///
/// One format for Server and Matrix, so a deployment can mount one file into
/// both. Each rule matches one claim and names a tenant. `matrix` lists the
/// Matrix roles the rule grants; `server` is Server's console role and is
/// ignored here. A rule without `matrix` grants nothing in Matrix.
///
/// ```yaml
/// version: 1
/// operators:
///   - match: { group: "c6b1…" }      # or subject, oid, role
///     tenant: acme
///     server: mgmt
///     matrix: [mgmt, rw]
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OperatorMap {
    rules: Vec<Rule>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Rule {
    issuer: Option<String>,
    matcher: Matcher,
    tenant: String,
    roles: BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Matcher {
    Subject(String),
    Oid(String),
    Group(String),
    Role(String),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct MapFile {
    version: u32,
    /// Server alone interprets console permissions in a shared map.
    #[serde(default, rename = "roles")]
    _server_roles: Option<serde::de::IgnoredAny>,
    #[serde(default, rename = "approvals")]
    _server_approvals: Option<serde::de::IgnoredAny>,
    #[serde(default)]
    operators: Vec<RuleFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RuleFile {
    #[serde(rename = "match")]
    matcher: BTreeMap<String, String>,
    #[serde(default)]
    issuer: Option<String>,
    tenant: String,
    /// Server's console role. Read so a shared file parses; not used here.
    #[serde(default)]
    #[allow(dead_code)]
    server: Option<String>,
    #[serde(default)]
    matrix: Vec<String>,
    /// Free text for the people who maintain the file.
    #[serde(default)]
    #[allow(dead_code)]
    note: Option<String>,
}

impl OperatorMap {
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: MapFile =
            serde_saphyr::from_str(text).map_err(|e| format!("does not parse: {e}"))?;
        if file.version != 1 {
            return Err(format!("version must be 1, got {}", file.version));
        }
        let mut rules = Vec::new();
        for (i, r) in file.operators.into_iter().enumerate() {
            let at = format!("operators[{i}]");
            if r.matcher.len() != 1 {
                return Err(format!(
                    "{at}.match must name exactly one of subject, oid, group, role"
                ));
            }
            let (key, value) = r.matcher.into_iter().next().expect("one entry");
            let value = value.trim().to_string();
            if value.is_empty() {
                return Err(format!("{at}.match.{key} is empty"));
            }
            let matcher = match key.as_str() {
                "subject" => Matcher::Subject(value),
                "oid" => Matcher::Oid(value),
                "group" => Matcher::Group(value),
                "role" => Matcher::Role(value),
                other => {
                    return Err(format!(
                        "{at}.match.{other} is not a claim this file can match \
                         (subject, oid, group, role)"
                    ))
                }
            };
            let tenant = r.tenant.trim().to_string();
            if tenant.is_empty() {
                return Err(format!("{at}.tenant is empty"));
            }
            let mut roles = BTreeSet::new();
            for role in r.matrix {
                if !matches!(role.as_str(), "rw" | "ro" | "mgmt") {
                    return Err(format!("{at}.matrix role must be rw|ro|mgmt, got '{role}'"));
                }
                roles.insert(role);
            }
            rules.push(Rule {
                issuer: r.issuer.map(|s| s.trim().to_string()),
                matcher,
                tenant,
                roles,
            });
        }
        Ok(Self { rules })
    }

    /// How many rules grant something in Matrix.
    pub fn matrix_rules(&self) -> usize {
        self.rules.iter().filter(|r| !r.roles.is_empty()).count()
    }

    /// Resolve a verified identity to one tenant and its Matrix roles.
    ///
    /// Every matching rule that grants Matrix roles counts. Rules that agree
    /// on the tenant add their roles together; rules that name two tenants
    /// are refused rather than resolved by order, because file order is not
    /// a decision anyone made.
    fn resolve(&self, issuer: &str, claims: &Claims) -> Result<Grant, MapRefusal> {
        let mut tenants: BTreeMap<&str, BTreeSet<String>> = BTreeMap::new();
        for rule in &self.rules {
            if rule.roles.is_empty() {
                continue;
            }
            if rule.issuer.as_deref().is_some_and(|i| i != issuer) {
                continue;
            }
            let hit = match &rule.matcher {
                Matcher::Subject(s) => claims.sub == *s,
                Matcher::Oid(o) => claims.oid.as_deref() == Some(o.as_str()),
                Matcher::Group(g) => claims.groups.iter().any(|x| x == g),
                Matcher::Role(r) => claims.roles.iter().any(|x| x == r),
            };
            if hit {
                tenants
                    .entry(rule.tenant.as_str())
                    .or_default()
                    .extend(rule.roles.iter().cloned());
            }
        }
        match tenants.len() {
            0 if claims.groups_overage => Err(MapRefusal::GroupsOverage),
            0 => Err(MapRefusal::NotMapped),
            1 => {
                let (tenant, roles) = tenants.into_iter().next().expect("one tenant");
                Ok(Grant {
                    tenant: tenant.to_string(),
                    roles,
                })
            }
            _ => Err(MapRefusal::Ambiguous),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Grant {
    tenant: String,
    roles: BTreeSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MapRefusal {
    NotMapped,
    GroupsOverage,
    Ambiguous,
}

// ---------------------------------------------------------------------------
// claims
// ---------------------------------------------------------------------------

/// The claims Matrix reads. Signature, issuer, audience and times are checked
/// by the verifier before this exists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Claims {
    sub: String,
    oid: Option<String>,
    groups: Vec<String>,
    roles: Vec<String>,
    display: Option<String>,
    /// The issuer replaced `groups` with a reference (`_claim_names.groups`,
    /// or Entra's `hasgroups`). Matrix never follows the reference: that
    /// would need a directory credential in the product.
    groups_overage: bool,
}

impl Claims {
    fn from_map(map: &serde_json::Map<String, serde_json::Value>) -> Result<Self, &'static str> {
        let sub = map
            .get("sub")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("the token has no subject")?
            .to_string();
        let strings = |key: &str| -> Vec<String> {
            match map.get(key) {
                Some(serde_json::Value::Array(a)) => a
                    .iter()
                    .filter_map(|v| v.as_str().map(String::from))
                    .collect(),
                Some(serde_json::Value::String(s)) => vec![s.clone()],
                _ => Vec::new(),
            }
        };
        let display = ["name", "preferred_username", "email"]
            .iter()
            .filter_map(|k| map.get(*k).and_then(|v| v.as_str()))
            .map(clean_display)
            .find(|s| !s.is_empty());
        let groups_overage = map
            .get("_claim_names")
            .and_then(|v| v.as_object())
            .is_some_and(|o| o.contains_key("groups"))
            || map.get("hasgroups").and_then(|v| v.as_bool()) == Some(true);
        Ok(Self {
            sub,
            oid: map.get("oid").and_then(|v| v.as_str()).map(String::from),
            groups: strings("groups"),
            roles: strings("roles"),
            display,
            groups_overage,
        })
    }
}

/// A display name is for people: no control characters, no bidirectional
/// formatting characters (an embedded override can make a name render as
/// someone else's in the console or a terminal), bounded length.
fn clean_display(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && !is_bidi_control(*c))
        .take(MAX_DISPLAY_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The Unicode bidirectional formatting characters: the marks (U+061C,
/// U+200E, U+200F), the embeddings and overrides (U+202A..U+202E) and the
/// isolates (U+2066..U+2069).
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
    )
}

/// The library reads an `alg` it does not know as a placeholder. Such a key
/// is not one this verifier can reason about.
fn names_unknown_algorithm(jwk: &Jwk) -> bool {
    jwk.common.key_algorithm == Some(KeyAlgorithm::UNKNOWN_ALGORITHM)
}

/// Whether a key can be used with an algorithm at all: an RSA key for
/// `RS*`/`PS*`, a P-256 or P-384 key for `ES256`/`ES384`, an Ed25519 key for
/// `EdDSA`. Checked before the key reaches the library, so a header can never
/// steer a key into another family.
fn key_fits(jwk: &Jwk, alg: Algorithm) -> bool {
    use jsonwebtoken::jwk::{AlgorithmParameters as P, EllipticCurve as C};
    match (&jwk.algorithm, alg) {
        (
            P::RSA(_),
            Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512,
        ) => true,
        (P::EllipticCurve(k), Algorithm::ES256) => k.curve == C::P256,
        (P::EllipticCurve(k), Algorithm::ES384) => k.curve == C::P384,
        (P::OctetKeyPair(k), Algorithm::EdDSA) => k.curve == C::Ed25519,
        _ => false,
    }
}

// ---------------------------------------------------------------------------
// keys
// ---------------------------------------------------------------------------

/// Where the issuer's public keys come from.
#[async_trait::async_trait]
pub trait KeySource: Send + Sync {
    async fn fetch(&self) -> Result<JwkSet, String>;
}

/// Name resolution for the key fetch, by hickory rather than the C library.
///
/// On an IPv4-only network, musl's combined lookup can exhaust its
/// 48-address limit on AAAA responses before it visits the A response.
/// Hickory queries both families through system DNS. The connector can
/// then fall back across the addresses without changing the TLS hostname.
#[derive(Default)]
struct HickoryResolver(std::sync::OnceLock<Result<hickory_resolver::TokioResolver, String>>);

impl HickoryResolver {
    fn build(
        mut builder: hickory_resolver::ResolverBuilder<
            hickory_resolver::net::runtime::TokioRuntimeProvider,
        >,
    ) -> Result<hickory_resolver::TokioResolver, String> {
        builder.options_mut().ip_strategy = hickory_resolver::config::LookupIpStrategy::Ipv4AndIpv6;
        builder.build().map_err(|e| format!("DNS resolver: {e}"))
    }

    fn resolver(&self) -> Result<hickory_resolver::TokioResolver, String> {
        self.0
            .get_or_init(|| {
                let builder = hickory_resolver::TokioResolver::builder_tokio()
                    .map_err(|e| format!("DNS configuration: {e}"))?;
                Self::build(builder)
            })
            .clone()
    }
}

impl reqwest::dns::Resolve for HickoryResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let resolver = self.resolver();
        Box::pin(async move {
            type BoxError = Box<dyn std::error::Error + Send + Sync>;
            let resolver = resolver.map_err(BoxError::from)?;
            let lookup = resolver
                .lookup_ip(name.as_str())
                .await
                .map_err(|e| BoxError::from(e.to_string()))?;
            let addrs: Vec<std::net::SocketAddr> = lookup
                .into_iter()
                .map(|ip| std::net::SocketAddr::new(ip, 0))
                .collect();
            if addrs.is_empty() {
                return Err(BoxError::from("no address"));
            }
            Ok(Box::new(addrs.into_iter()) as reqwest::dns::Addrs)
        })
    }
}

/// The issuer's keys over HTTPS: discovery, then the key set.
///
/// Names resolve through [`HickoryResolver`]. Redirects are not followed,
/// and both documents are size-capped. Errors never name a URL: an issuer
/// URL can carry a tenant id.
pub struct HttpKeySource {
    client: Result<reqwest::Client, String>,
    issuer: String,
    jwks_url: Option<String>,
    outbound: munarium_matrix_server_client::OutboundTls,
}

impl HttpKeySource {
    pub fn new(settings: &OperatorSettings) -> Self {
        Self::with_timeouts(settings, Duration::from_secs(5), Duration::from_secs(10))
    }

    /// As [`Self::new`], with explicit connect and whole-request timeouts.
    pub fn with_timeouts(
        settings: &OperatorSettings,
        connect: Duration,
        request: Duration,
    ) -> Self {
        Self::with_resolver(settings, connect, request, HickoryResolver::default())
    }

    fn with_resolver(
        settings: &OperatorSettings,
        connect: Duration,
        request: Duration,
        resolver: HickoryResolver,
    ) -> Self {
        // The outbound builder: the CA bundle, and HTTPS-only unless
        // MUNARIUM_MATRIX_OUTBOUND_TLS=optional.
        let client = settings
            .outbound
            .client_builder()
            .dns_resolver(Arc::new(resolver))
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(connect)
            .timeout(request)
            .build()
            .map_err(|e| format!("HTTP client: {e}"));
        Self {
            client,
            issuer: settings.issuer.clone(),
            jwks_url: settings.jwks_url.clone(),
            outbound: settings.outbound.clone(),
        }
    }

    async fn get_json(&self, url: &str, what: &str) -> Result<serde_json::Value, String> {
        let client = self.client.as_ref().map_err(Clone::clone)?;
        let mut resp = client
            .get(url)
            .header("accept", "application/json")
            .send()
            .await
            .map_err(|e| format!("{what}: request failed ({})", error_kind(&e)))?;
        if !resp.status().is_success() {
            return Err(format!("{what}: HTTP {}", resp.status().as_u16()));
        }
        if resp
            .content_length()
            .is_some_and(|n| n > MAX_DOCUMENT_BYTES as u64)
        {
            return Err(format!("{what}: larger than {MAX_DOCUMENT_BYTES} bytes"));
        }
        let mut body = Vec::new();
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| format!("{what}: read failed ({})", error_kind(&e)))?
        {
            body.extend_from_slice(&chunk);
            if body.len() > MAX_DOCUMENT_BYTES {
                return Err(format!("{what}: larger than {MAX_DOCUMENT_BYTES} bytes"));
            }
        }
        serde_json::from_slice(&body).map_err(|_| format!("{what}: not JSON"))
    }
}

/// A transport error's category, without the URL reqwest puts in `Display`.
fn error_kind(e: &reqwest::Error) -> &'static str {
    if e.is_timeout() {
        "timeout"
    } else if e.is_connect() {
        "connect"
    } else if e.is_redirect() {
        "redirect"
    } else if e.is_body() || e.is_decode() {
        "body"
    } else {
        "transport"
    }
}

#[async_trait::async_trait]
impl KeySource for HttpKeySource {
    async fn fetch(&self) -> Result<JwkSet, String> {
        let jwks_url = match &self.jwks_url {
            Some(u) => u.clone(),
            None => {
                let url = format!(
                    "{}/.well-known/openid-configuration",
                    self.issuer.trim_end_matches('/')
                );
                let doc = self.get_json(&url, "issuer discovery").await?;
                // OpenID Connect Discovery 1.0 section 4.3: the document must
                // name the issuer it was fetched for.
                if doc.get("issuer").and_then(|v| v.as_str()) != Some(self.issuer.as_str()) {
                    return Err("issuer discovery: the document names a different issuer".into());
                }
                let jwks_uri = doc
                    .get("jwks_uri")
                    .and_then(|v| v.as_str())
                    .ok_or("issuer discovery: no jwks_uri")?
                    .to_string();
                jwks_uri_allowed(&self.outbound, &jwks_uri)?;
                jwks_uri
            }
        };
        let doc = self.get_json(&jwks_url, "issuer keys").await?;
        serde_json::from_value(doc).map_err(|_| "issuer keys: not a JWK set".to_string())
    }
}

/// Check a discovered `jwks_uri` against the outbound rule, with a distinct
/// reason for each way it can fail. The URL itself is never echoed.
fn jwks_uri_allowed(
    outbound: &munarium_matrix_server_client::OutboundTls,
    jwks_uri: &str,
) -> Result<(), String> {
    let parsed = reqwest::Url::parse(jwks_uri.trim())
        .map_err(|_| "issuer discovery: jwks_uri is not a URL".to_string())?;
    if !matches!(parsed.scheme(), "https" | "http") {
        return Err("issuer discovery: jwks_uri has an unsupported scheme".into());
    }
    outbound
        .check_url("jwks_uri", jwks_uri)
        .map_err(|_| "issuer discovery: jwks_uri is not https".to_string())
}

/// A fixed key set. For tests and for hosts that distribute keys themselves.
pub struct StaticKeySource(pub JwkSet);

#[async_trait::async_trait]
impl KeySource for StaticKeySource {
    async fn fetch(&self) -> Result<JwkSet, String> {
        Ok(self.0.clone())
    }
}

/// Why a token was refused. A category only: never token content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenError {
    Malformed,
    TooLarge,
    UnsupportedAlgorithm,
    KeyMismatch,
    NoKeyId,
    UnknownKey,
    KeysUnavailable,
    BadSignature,
    Expired,
    NotYetValid,
    WrongIssuer,
    WrongAudience,
    WrongAuthorizedParty,
    MissingClaim,
}

impl TokenError {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::TooLarge => "too large",
            Self::UnsupportedAlgorithm => "unsupported algorithm",
            Self::KeyMismatch => "the key does not fit the algorithm",
            Self::NoKeyId => "no key id",
            Self::UnknownKey => "unknown key id",
            Self::KeysUnavailable => "issuer keys unavailable",
            Self::BadSignature => "bad signature",
            Self::Expired => "expired",
            Self::NotYetValid => "not yet valid",
            Self::WrongIssuer => "wrong issuer",
            Self::WrongAudience => "wrong audience",
            Self::WrongAuthorizedParty => "wrong authorized party",
            Self::MissingClaim => "missing claim",
        }
    }
}

/// The registered header members, each refused when it has the wrong type.
/// Other members are ignored, as RFC 7515 section 4 requires. The library's
/// own header type refuses a member it does not know unless it is a string.
#[derive(Deserialize)]
struct TokenHeader {
    alg: Algorithm,
    kid: Option<String>,
    #[serde(rename = "typ")]
    _typ: Option<String>,
    #[serde(rename = "cty")]
    _cty: Option<String>,
    #[serde(rename = "jku")]
    _jku: Option<String>,
    jwk: Option<Jwk>,
    #[serde(rename = "x5u")]
    _x5u: Option<String>,
    #[serde(rename = "x5c")]
    _x5c: Option<Vec<String>>,
    #[serde(rename = "x5t")]
    _x5t: Option<String>,
    #[serde(rename = "x5t#S256")]
    _x5t_s256: Option<String>,
}

/// A token split where RFC 7515 splits it, with its header read. Nothing in
/// it is trusted until [`SplitToken::claims`] returns.
struct SplitToken<'a> {
    header: TokenHeader,
    signed: &'a str,
    payload: &'a str,
    signature: &'a str,
}

impl<'a> SplitToken<'a> {
    fn parse(token: &'a str) -> Option<Self> {
        let (signed, signature) = token.rsplit_once('.')?;
        let (header, payload) = signed.rsplit_once('.')?;
        let header: TokenHeader =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header).ok()?).ok()?;
        if header.jwk.as_ref().is_some_and(names_unknown_algorithm) {
            return None;
        }
        Some(Self {
            header,
            signed,
            payload,
            signature,
        })
    }

    /// Verifies the signature over the token as received, then the claims.
    fn claims(
        &self,
        key: &DecodingKey,
        mut validation: Validation,
    ) -> Result<serde_json::Map<String, serde_json::Value>, TokenError> {
        let alg = self.header.alg;
        match jsonwebtoken::crypto::verify(self.signature, self.signed.as_bytes(), key, alg) {
            Ok(true) => {}
            Ok(false) => return Err(TokenError::BadSignature),
            Err(_) => return Err(TokenError::Malformed),
        }
        // The signature is verified above. The library validates the claims
        // of the same payload under a header it can read; it cannot also
        // verify a signature that covers the original header.
        #[allow(deprecated)]
        validation.insecure_disable_signature_validation();
        let header = serde_json::to_vec(&Header::new(alg)).map_err(|_| TokenError::Malformed)?;
        let readable = format!("{}.{}.", URL_SAFE_NO_PAD.encode(header), self.payload);
        jsonwebtoken::decode(readable, key, &validation)
            .map(|decoded| decoded.claims)
            .map_err(|e| {
                use jsonwebtoken::errors::ErrorKind as K;
                match e.kind() {
                    K::ExpiredSignature => TokenError::Expired,
                    K::ImmatureSignature => TokenError::NotYetValid,
                    K::InvalidIssuer => TokenError::WrongIssuer,
                    K::InvalidAudience => TokenError::WrongAudience,
                    K::MissingRequiredClaim(_) => TokenError::MissingClaim,
                    // An `exp` or `nbf` that is not a number.
                    K::InvalidClaimFormat(_) => TokenError::Malformed,
                    _ => TokenError::Malformed,
                }
            })
    }
}

#[derive(Default)]
struct KeyCache {
    keys: Option<JwkSet>,
    /// When a fetch was last attempted outside the background loop.
    last_inline_fetch: Option<Instant>,
}

/// Verifies operator tokens against one issuer and resolves them.
pub struct OperatorVerifier {
    settings: OperatorSettings,
    source: Arc<dyn KeySource>,
    cache: RwLock<KeyCache>,
    /// One inline fetch at a time.
    fetch_lock: tokio::sync::Mutex<()>,
}

/// A verified, mapped operator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Operator {
    pub identity: OperatorIdentity,
    pub tenant: String,
    pub roles: BTreeSet<String>,
}

/// Why an operator was refused, after the token verified or before.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OperatorRefusal {
    Token(TokenError),
    NotMapped,
    GroupsOverage,
    Ambiguous,
}

impl OperatorVerifier {
    pub fn new(settings: OperatorSettings, source: Arc<dyn KeySource>) -> Self {
        Self {
            settings,
            source,
            cache: RwLock::new(KeyCache::default()),
            fetch_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn settings(&self) -> &OperatorSettings {
        &self.settings
    }

    /// Fetch and install the key set. Keeps the last good set on failure.
    pub async fn refresh(&self) -> Result<usize, String> {
        let set = self.source.fetch().await?;
        if set.keys.is_empty() {
            return Err("issuer keys: the set is empty".into());
        }
        if set.keys.len() > MAX_KEYS {
            return Err(format!("issuer keys: more than {MAX_KEYS} keys"));
        }
        if set.keys.iter().any(names_unknown_algorithm) {
            return Err("issuer keys: a key names an unknown algorithm".into());
        }
        let n = set.keys.len();
        self.cache.write().expect("key cache").keys = Some(set);
        Ok(n)
    }

    /// Keep the key set current: retry with backoff until the first fetch
    /// succeeds, then refresh hourly. Until keys load, every operator token
    /// is refused; startup never waits for the issuer.
    pub fn spawn_refresh(self: Arc<Self>) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            let mut backoff = RETRY_MIN;
            loop {
                match self.refresh().await {
                    Ok(n) => {
                        tracing::info!(keys = n, "operator issuer keys loaded");
                        backoff = RETRY_MIN;
                        tokio::time::sleep(REFRESH_INTERVAL).await;
                    }
                    Err(e) => {
                        tracing::warn!(
                            error = %e,
                            retry_in_seconds = backoff.as_secs(),
                            "operator issuer keys unavailable; operator tokens are refused until they load"
                        );
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(RETRY_MAX);
                    }
                }
            }
        })
    }

    fn cached_key(&self, kid: &str) -> Option<Jwk> {
        self.cache
            .read()
            .expect("key cache")
            .keys
            .as_ref()
            .and_then(|s| s.find(kid).cloned())
    }

    /// The key for `kid`, refetching the set at most once a minute when the
    /// id is unknown (a rotation the hourly refresh has not seen yet).
    async fn key(&self, kid: &str) -> Result<Jwk, TokenError> {
        if let Some(k) = self.cached_key(kid) {
            return Ok(k);
        }
        let _guard = self.fetch_lock.lock().await;
        if let Some(k) = self.cached_key(kid) {
            return Ok(k);
        }
        let had_keys = {
            let mut cache = self.cache.write().expect("key cache");
            let recent = cache
                .last_inline_fetch
                .is_some_and(|t| t.elapsed() < UNKNOWN_KEY_REFETCH);
            if recent {
                return Err(if cache.keys.is_some() {
                    TokenError::UnknownKey
                } else {
                    TokenError::KeysUnavailable
                });
            }
            cache.last_inline_fetch = Some(Instant::now());
            cache.keys.is_some()
        };
        match self.refresh().await {
            Ok(_) => self.cached_key(kid).ok_or(TokenError::UnknownKey),
            Err(e) => {
                tracing::warn!(error = %e, "operator issuer keys could not be refetched");
                Err(if had_keys {
                    TokenError::UnknownKey
                } else {
                    TokenError::KeysUnavailable
                })
            }
        }
    }

    async fn verify_token(&self, token: &str) -> Result<(String, Claims), TokenError> {
        if token.len() > MAX_TOKEN_BYTES {
            return Err(TokenError::TooLarge);
        }
        if !token_crypto::ready() {
            tracing::error!("another token signature provider is installed in this process");
            return Err(TokenError::KeysUnavailable);
        }
        let token = SplitToken::parse(token).ok_or(TokenError::Malformed)?;
        let header = &token.header;
        if !ALLOWED_ALGORITHMS.contains(&header.alg) {
            return Err(TokenError::UnsupportedAlgorithm);
        }
        let kid = header.kid.as_deref().ok_or(TokenError::NoKeyId)?;
        let jwk = self.key(kid).await?;
        if jwk
            .common
            .public_key_use
            .as_ref()
            .is_some_and(|u| *u != PublicKeyUse::Signature)
        {
            return Err(TokenError::UnknownKey);
        }
        if let Some(key_alg) = jwk.common.key_algorithm {
            // The key says which algorithm it is for; a header that names
            // another one is refused, not reinterpreted.
            let key_alg = serde_json::to_value(key_alg).ok();
            let header_alg = serde_json::to_value(header.alg).ok();
            if key_alg != header_alg {
                return Err(TokenError::UnsupportedAlgorithm);
            }
        }
        if !key_fits(&jwk, header.alg) {
            return Err(TokenError::KeyMismatch);
        }
        let key = DecodingKey::from_jwk(&jwk).map_err(|_| TokenError::UnknownKey)?;
        let mut validation = Validation::new(header.alg);
        validation.leeway = LEEWAY_SECONDS;
        validation.validate_exp = true;
        // `nbf` is optional, because OpenID Connect does not define it and
        // several issuers omit it. When present it must be a number.
        validation.validate_nbf = true;
        validation.set_issuer(&[self.settings.issuer.as_str()]);
        validation.set_audience(&[self.settings.audience.as_str()]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);
        let claims = token.claims(&key, validation)?;
        // OpenID Connect Core 1.0 section 3.1.3.7: when `azp` is present it
        // names the client the token was issued to, and that must be the
        // configured audience. A token issued to another client that merely
        // lists this one among its audiences is not this proxy's sign-in.
        if let Some(azp) = claims.get("azp") {
            if azp.as_str() != Some(self.settings.audience.as_str()) {
                return Err(TokenError::WrongAuthorizedParty);
            }
        }
        let claims = Claims::from_map(&claims).map_err(|_| TokenError::MissingClaim)?;
        Ok((self.settings.issuer.clone(), claims))
    }

    /// Verify a token and resolve the mapping.
    pub async fn verify(&self, token: &str) -> Result<Operator, OperatorRefusal> {
        let (issuer, claims) = self
            .verify_token(token)
            .await
            .map_err(OperatorRefusal::Token)?;
        let grant = self
            .settings
            .map
            .resolve(&issuer, &claims)
            .map_err(|r| match r {
                MapRefusal::NotMapped => OperatorRefusal::NotMapped,
                MapRefusal::GroupsOverage => OperatorRefusal::GroupsOverage,
                MapRefusal::Ambiguous => OperatorRefusal::Ambiguous,
            })?;
        Ok(Operator {
            identity: OperatorIdentity {
                issuer,
                subject: claims.sub,
                display: claims.display,
            },
            tenant: grant.tenant,
            roles: grant.roles,
        })
    }
}

// ---------------------------------------------------------------------------
// request authentication
// ---------------------------------------------------------------------------

/// The problem+json for a refused operator request. The 403s are
/// content-free: they name no subject, group, tenant or rule.
pub fn refusal_problem(r: OperatorRefusal) -> Problem {
    let (refusal, status) = match r {
        OperatorRefusal::Token(e) => (
            Refusal::new(
                RefusalClass::Denied,
                "operator_token_invalid",
                format!("the operator token was refused: {}", e.as_str()),
            ),
            401,
        ),
        OperatorRefusal::NotMapped => (
            Refusal::new(
                RefusalClass::Denied,
                "operator_not_mapped",
                "the operator token verified, but no mapping rule grants Matrix access to it",
            ),
            403,
        ),
        OperatorRefusal::GroupsOverage => (
            Refusal::new(
                RefusalClass::Denied,
                "operator_groups_overage",
                "the operator token verified, but the identity provider replaced its group \
                 claim with a reference (group overage), so no group rule can match; map \
                 application roles or assigned groups instead",
            ),
            403,
        ),
        OperatorRefusal::Ambiguous => (
            Refusal::new(
                RefusalClass::Denied,
                "operator_mapping_ambiguous",
                "the operator token verified, but mapping rules grant it more than one tenant",
            ),
            403,
        ),
    };
    problem(refusal, status)
}

fn problem(r: Refusal, status: u16) -> Problem {
    let mut p = Problem::new(
        &r.code.replace('_', "-"),
        status,
        r.class.as_str(),
        &r.message,
    );
    p.refusal = serde_json::to_value(&r).ok();
    p
}

fn not_configured() -> Problem {
    problem(
        Refusal::invalid(
            "operator_auth_not_configured",
            "this request carries X-Munarium-Operator-Token, but this Matrix does not \
             verify operator tokens (MUNARIUM_MATRIX_OPERATOR_AUTH is not 'oidc')",
        ),
        400,
    )
}

fn tenant_mismatch() -> Problem {
    problem(
        Refusal::new(
            RefusalClass::Denied,
            "operator_tenant_mismatch",
            "the operator's mapped tenant is not the service token's tenant",
        ),
        403,
    )
}

fn session_invalid() -> Problem {
    problem(
        Refusal::invalid(
            "console_session_invalid",
            "X-Munarium-Console-Session must be one value of 1 to 128 letters, digits, \
             '.', '_', ':' or '-'",
        ),
        400,
    )
}

/// One header value, or `None` when absent. Two values are refused: which
/// one counted would be an accident of the proxy chain.
fn single_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, ()> {
    let mut values = headers.get_all(name).iter();
    let Some(first) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(());
    }
    first.to_str().map(|s| Some(s.trim())).map_err(|_| ())
}

pub(crate) const EXPECTED_TENANT_HEADER: &str = "x-munarium-expected-tenant";

pub(crate) fn check_expected_tenant(caller: &Caller, headers: &HeaderMap) -> Result<(), Problem> {
    let mut values = headers.get_all(EXPECTED_TENANT_HEADER).iter();
    let Some(expected) = values.next() else {
        return Ok(());
    };
    if caller.disabled_mode {
        return Err(problem(
            Refusal::new(
                RefusalClass::Denied,
                "tenant_unverified",
                "the expected tenant requires an authenticated credential",
            ),
            403,
        ));
    }
    if expected.as_bytes() != caller.tenant.as_bytes() || values.next().is_some() {
        return Err(problem(
            Refusal::new(
                RefusalClass::Denied,
                "tenant_mismatch",
                "the credential's tenant does not match the expected tenant",
            ),
            403,
        ));
    }
    Ok(())
}

/// Authenticate a `/v1` request: the service token first, then, when present,
/// the operator token. Never reads a plain identity header.
pub async fn authenticate(state: &AppState, headers: &HeaderMap) -> Result<Caller, Problem> {
    let service = state.authenticate(crate::rest::bearer(headers))?;
    check_expected_tenant(&service, headers)?;

    let operator_token = match single_header(headers, OPERATOR_TOKEN_HEADER) {
        Ok(v) => v,
        Err(()) => {
            return Err(match &state.operator {
                None => not_configured(),
                Some(_) => refusal_problem(OperatorRefusal::Token(TokenError::Malformed)),
            })
        }
    };
    if let Some(token) = operator_token {
        let Some(verifier) = &state.operator else {
            return Err(not_configured());
        };
        let operator = match verifier.verify(token).await {
            Ok(o) => o,
            Err(r) => {
                let reason = match r {
                    OperatorRefusal::Token(e) => e.as_str(),
                    OperatorRefusal::NotMapped => "not mapped",
                    OperatorRefusal::GroupsOverage => "group overage",
                    OperatorRefusal::Ambiguous => "ambiguous mapping",
                };
                tracing::info!(tenant = %service.tenant, reason, "operator token refused");
                state.metrics.inc(
                    "munarium_matrix_operator_refusals_total",
                    &[("reason", reason)],
                );
                return Err(refusal_problem(r));
            }
        };
        if operator.tenant != service.tenant {
            tracing::info!(tenant = %service.tenant, "operator token refused: tenant mismatch");
            state.metrics.inc(
                "munarium_matrix_operator_refusals_total",
                &[("reason", "tenant mismatch")],
            );
            return Err(tenant_mismatch());
        }
        return Ok(Caller {
            tenant: operator.tenant,
            roles: operator.roles,
            disabled_mode: false,
            operator: Some(operator.identity),
            console_session: None,
            decision_id: None,
        });
    }

    let mut caller = service;
    match single_header(headers, CONSOLE_SESSION_HEADER) {
        Ok(None) => {}
        Ok(Some(session)) if valid_session(session) => {
            caller.console_session = Some(session.to_string());
        }
        _ => return Err(session_invalid()),
    }
    Ok(caller)
}

fn valid_session(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_SESSION_CHARS
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b':' | b'-'))
}

// ---------------------------------------------------------------------------
// a test issuer
// ---------------------------------------------------------------------------

/// A locally generated issuer: a fresh P-256 key per instance, tokens signed
/// on demand. Nothing here is a fixture: every run makes its own key.
#[cfg(test)]
pub(crate) mod test_issuer {
    use super::*;
    use ring::signature::{EcdsaKeyPair, KeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};

    pub const ISSUER: &str = "https://issuer.test/tenant-guid/v2.0";
    pub const AUDIENCE: &str = "matrix-test-client";

    pub struct TestIssuer {
        pub kid: String,
        signing: EcdsaKeyPair,
        pub jwk: Jwk,
    }

    impl TestIssuer {
        pub fn new(kid: &str) -> Self {
            let rng = ring::rand::SystemRandom::new();
            let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
                .expect("generate a P-256 key");
            let pair =
                EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, pkcs8.as_ref(), &rng)
                    .expect("read it back");
            let point = pair.public_key().as_ref();
            assert_eq!(point.len(), 65, "an uncompressed P-256 point");
            let b64 = URL_SAFE_NO_PAD;
            let jwk: Jwk = serde_json::from_value(serde_json::json!({
                "kty": "EC",
                "crv": "P-256",
                "x": b64.encode(&point[1..33]),
                "y": b64.encode(&point[33..65]),
                "kid": kid,
                "alg": "ES256",
                "use": "sig",
            }))
            .expect("a JWK");
            Self {
                kid: kid.to_string(),
                signing: pair,
                jwk,
            }
        }

        pub fn key_set(&self) -> JwkSet {
            JwkSet {
                keys: vec![self.jwk.clone()],
            }
        }

        /// Sign arbitrary claims under this issuer's key and id.
        pub fn sign(&self, claims: &serde_json::Value) -> String {
            self.sign_with_kid(claims, Some(&self.kid))
        }

        pub fn sign_with_kid(&self, claims: &serde_json::Value, kid: Option<&str>) -> String {
            let mut header = serde_json::json!({ "typ": "JWT", "alg": "ES256" });
            if let Some(kid) = kid {
                header["kid"] = kid.into();
            }
            sign_with(&header, claims, |message| {
                let rng = ring::rand::SystemRandom::new();
                let signature = self.signing.sign(&rng, message).expect("sign");
                signature.as_ref().to_vec()
            })
        }

        /// A valid token for `sub`, with extra claims merged in.
        pub fn token(&self, sub: &str, extra: serde_json::Value) -> String {
            self.sign(&claims(sub, extra))
        }
    }

    /// Assembles a token from any header and claims.
    pub fn sign_with(
        header: &serde_json::Value,
        claims: &serde_json::Value,
        sign: impl Fn(&[u8]) -> Vec<u8>,
    ) -> String {
        let signed = format!(
            "{}.{}",
            URL_SAFE_NO_PAD.encode(header.to_string()),
            URL_SAFE_NO_PAD.encode(claims.to_string())
        );
        let signature = URL_SAFE_NO_PAD.encode(sign(signed.as_bytes()));
        format!("{signed}.{signature}")
    }

    /// A token signed with a shared secret, which no issuer key set allows.
    pub fn sign_hmac(alg: &str, kid: &str, claims: &serde_json::Value, secret: &[u8]) -> String {
        let digest = match alg {
            "HS256" => ring::hmac::HMAC_SHA256,
            "HS384" => ring::hmac::HMAC_SHA384,
            _ => ring::hmac::HMAC_SHA512,
        };
        let header = serde_json::json!({ "typ": "JWT", "alg": alg, "kid": kid });
        sign_with(&header, claims, |message| {
            let key = ring::hmac::Key::new(digest, secret);
            ring::hmac::sign(&key, message).as_ref().to_vec()
        })
    }

    pub fn now() -> i64 {
        chrono::Utc::now().timestamp()
    }

    pub fn claims(sub: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut c = serde_json::json!({
            "iss": ISSUER,
            "aud": AUDIENCE,
            "sub": sub,
            "iat": now(),
            "nbf": now() - 5,
            "exp": now() + 600,
            "name": "Test Operator",
        });
        if let (Some(c), serde_json::Value::Object(extra)) = (c.as_object_mut(), extra) {
            for (k, v) in extra {
                c.insert(k, v);
            }
        }
        c
    }

    /// The mapping every router test uses.
    pub const MAP: &str = r#"
version: 1
operators:
  - match: { subject: "op-admin" }
    tenant: acme
    server: mgmt
    matrix: [mgmt, rw]
  - match: { subject: "op-viewer" }
    tenant: acme
    server: view
    matrix: [mgmt]
  - match: { group: "grp-other" }
    tenant: globex
    matrix: [mgmt, rw]
  - match: { subject: "op-server-only" }
    tenant: acme
    server: mgmt
"#;

    pub fn settings() -> OperatorSettings {
        OperatorSettings::new(ISSUER, AUDIENCE, None, "test-map.yaml", MAP).expect("settings")
    }

    pub fn verifier(issuer: &TestIssuer) -> Arc<OperatorVerifier> {
        Arc::new(OperatorVerifier::new(
            settings(),
            Arc::new(StaticKeySource(issuer.key_set())),
        ))
    }
}

#[cfg(test)]
mod router_tests;

#[cfg(test)]
mod security_tests;

#[cfg(test)]
mod token_table_tests;

#[cfg(test)]
mod tests {
    use super::test_issuer::*;
    use super::*;
    use serde_json::json;

    async fn verify(v: &OperatorVerifier, token: &str) -> Result<Operator, OperatorRefusal> {
        v.verify(token).await
    }

    #[tokio::test]
    async fn a_valid_token_maps_to_its_tenant_roles_and_display() {
        let issuer = TestIssuer::new("k1");
        let v = verifier(&issuer);
        let op = verify(&v, &issuer.token("op-admin", json!({})))
            .await
            .unwrap();
        assert_eq!(op.tenant, "acme");
        assert_eq!(
            op.roles,
            BTreeSet::from(["mgmt".to_string(), "rw".to_string()])
        );
        assert_eq!(op.identity.subject, "op-admin");
        assert_eq!(op.identity.issuer, ISSUER);
        assert_eq!(op.identity.display.as_deref(), Some("Test Operator"));
    }

    /// The record's verification list, one case each.
    #[tokio::test]
    async fn every_bad_token_is_refused_with_its_reason() {
        let issuer = TestIssuer::new("k1");
        let v = verifier(&issuer);
        let impostor = TestIssuer::new("k1");
        let cases: Vec<(&str, String, TokenError)> = vec![
            (
                "wrong issuer",
                issuer.sign(&claims(
                    "op-admin",
                    json!({ "iss": "https://other.test/v2.0" }),
                )),
                TokenError::WrongIssuer,
            ),
            (
                "wrong audience",
                issuer.sign(&claims("op-admin", json!({ "aud": "someone-else" }))),
                TokenError::WrongAudience,
            ),
            (
                "expired beyond the skew",
                issuer.sign(&claims(
                    "op-admin",
                    json!({ "exp": now() - 120, "iat": now() - 900, "nbf": now() - 900 }),
                )),
                TokenError::Expired,
            ),
            (
                "not yet valid beyond the skew",
                issuer.sign(&claims("op-admin", json!({ "nbf": now() + 300 }))),
                TokenError::NotYetValid,
            ),
            (
                "bad signature (same kid, another key)",
                impostor.token("op-admin", json!({})),
                TokenError::BadSignature,
            ),
            (
                "unknown key id",
                issuer.sign_with_kid(&claims("op-admin", json!({})), Some("k-unknown")),
                TokenError::UnknownKey,
            ),
            (
                "no key id",
                issuer.sign_with_kid(&claims("op-admin", json!({})), None),
                TokenError::NoKeyId,
            ),
            (
                "not a JWT",
                "not-a-token".to_string(),
                TokenError::Malformed,
            ),
            (
                "no subject",
                issuer.sign(&json!({
                    "iss": ISSUER, "aud": AUDIENCE, "exp": now() + 600
                })),
                TokenError::MissingClaim,
            ),
        ];
        for (name, token, want) in cases {
            assert_eq!(
                verify(&v, &token).await.unwrap_err(),
                OperatorRefusal::Token(want),
                "{name}"
            );
        }
    }

    #[tokio::test]
    async fn expiry_inside_the_skew_still_verifies() {
        let issuer = TestIssuer::new("k1");
        let v = verifier(&issuer);
        let token = issuer.sign(&claims("op-admin", json!({ "exp": now() - 30 })));
        assert!(verify(&v, &token).await.is_ok());
    }

    #[tokio::test]
    async fn a_symmetric_or_unsigned_token_is_refused_before_any_key_is_used() {
        let issuer = TestIssuer::new("k1");
        let v = verifier(&issuer);
        let hs = sign_hmac(
            "HS256",
            "k1",
            &claims("op-admin", json!({})),
            AUDIENCE.as_bytes(),
        );
        assert_eq!(
            verify(&v, &hs).await.unwrap_err(),
            OperatorRefusal::Token(TokenError::UnsupportedAlgorithm)
        );
        // alg "none": a header and a payload with an empty signature.
        let b64 = URL_SAFE_NO_PAD;
        let none = format!(
            "{}.{}.",
            b64.encode(br#"{"alg":"none","kid":"k1"}"#),
            b64.encode(claims("op-admin", json!({})).to_string())
        );
        assert!(matches!(
            verify(&v, &none).await.unwrap_err(),
            OperatorRefusal::Token(TokenError::Malformed | TokenError::UnsupportedAlgorithm)
        ));
    }

    #[tokio::test]
    async fn an_unmapped_identity_and_a_server_only_rule_grant_nothing() {
        let issuer = TestIssuer::new("k1");
        let v = verifier(&issuer);
        assert_eq!(
            verify(&v, &issuer.token("stranger", json!({})))
                .await
                .unwrap_err(),
            OperatorRefusal::NotMapped
        );
        // A rule with `server:` and no `matrix:` is Server's, not Matrix's.
        assert_eq!(
            verify(&v, &issuer.token("op-server-only", json!({})))
                .await
                .unwrap_err(),
            OperatorRefusal::NotMapped
        );
    }

    #[tokio::test]
    async fn group_overage_is_its_own_reason_and_still_maps_to_nothing() {
        let issuer = TestIssuer::new("k1");
        let v = verifier(&issuer);
        let overage = json!({
            "_claim_names": { "groups": "src1" },
            "_claim_sources": { "src1": { "endpoint": "https://graph.test/x" } }
        });
        assert_eq!(
            verify(&v, &issuer.token("stranger", overage))
                .await
                .unwrap_err(),
            OperatorRefusal::GroupsOverage
        );
        assert_eq!(
            verify(&v, &issuer.token("stranger", json!({ "hasgroups": true })))
                .await
                .unwrap_err(),
            OperatorRefusal::GroupsOverage
        );
        // Overage does not hide a subject rule that does match.
        assert!(
            verify(&v, &issuer.token("op-admin", json!({ "hasgroups": true })))
                .await
                .is_ok()
        );
    }

    #[tokio::test]
    async fn rules_match_groups_roles_and_oid_and_refuse_two_tenants() {
        let issuer = TestIssuer::new("k1");
        let map = r#"
version: 1
operators:
  - match: { group: "g-ops" }
    tenant: acme
    matrix: [mgmt]
  - match: { role: "Matrix.Write" }
    tenant: acme
    matrix: [rw]
  - match: { oid: "0000-oid" }
    tenant: acme
    matrix: [ro]
  - match: { group: "g-globex" }
    tenant: globex
    matrix: [mgmt]
  - match: { subject: "elsewhere" }
    issuer: https://another-issuer.test
    tenant: acme
    matrix: [mgmt, rw]
"#;
        let v = OperatorVerifier::new(
            OperatorSettings::new(ISSUER, AUDIENCE, None, "m", map).unwrap(),
            Arc::new(StaticKeySource(issuer.key_set())),
        );
        let op = verify(
            &v,
            &issuer.token(
                "u1",
                json!({ "groups": ["g-ops"], "roles": ["Matrix.Write"], "oid": "0000-oid" }),
            ),
        )
        .await
        .unwrap();
        assert_eq!(op.tenant, "acme");
        assert_eq!(
            op.roles,
            BTreeSet::from(["mgmt".into(), "ro".into(), "rw".into()])
        );
        assert_eq!(
            verify(
                &v,
                &issuer.token("u2", json!({ "groups": ["g-ops", "g-globex"] }))
            )
            .await
            .unwrap_err(),
            OperatorRefusal::Ambiguous
        );
        // A rule for another issuer never matches this one's tokens.
        assert_eq!(
            verify(&v, &issuer.token("elsewhere", json!({})))
                .await
                .unwrap_err(),
            OperatorRefusal::NotMapped
        );
    }

    #[test]
    fn shared_console_roles_do_not_grant_matrix_roles() {
        let yaml = "version: 1\napprovals: [token.issue]\nroles: [{name: reviewer, permissions: [reviews.read, review.change]}]\noperators:\n  - {match: {subject: a}, tenant: t, server: reviewer}\n  - {match: {subject: b}, tenant: t, server: reviewer, matrix: [ro]}";
        let map = OperatorMap::parse(yaml).unwrap();
        assert_eq!(map.matrix_rules(), 1);
        let claims_for = |subject| {
            Claims::from_map(serde_json::json!({"sub":subject}).as_object().unwrap()).unwrap()
        };
        assert_eq!(
            map.resolve(ISSUER, &claims_for("a")),
            Err(MapRefusal::NotMapped)
        );
        let grant = map.resolve(ISSUER, &claims_for("b")).unwrap();
        assert_eq!(grant.tenant, "t");
        assert_eq!(grant.roles, BTreeSet::from(["ro".to_owned()]));
        assert!(OperatorMap::parse(&yaml.replace("roles:", "rolse:")).is_err());
    }

    #[test]
    fn the_mapping_file_refuses_what_it_cannot_mean() {
        for (bad, why) in [
            ("version: 2\noperators: []", "version"),
            (
                "version: 1\noperators:\n  - match: { subject: a, group: b }\n    tenant: t\n    matrix: [rw]",
                "two match keys",
            ),
            (
                "version: 1\noperators:\n  - match: { email: a@b }\n    tenant: t\n    matrix: [rw]",
                "email is not a stable key",
            ),
            (
                "version: 1\noperators:\n  - match: { subject: a }\n    tenant: t\n    matrix: [admin]",
                "unknown role",
            ),
            (
                "version: 1\noperators:\n  - match: { subject: a }\n    tenant: ''\n    matrix: [rw]",
                "empty tenant",
            ),
            (
                "version: 1\noperators:\n  - match: { subject: a }\n    tenant: t\n    matrix: [rw]\n    default: true",
                "unknown key",
            ),
            ("version: 1\noperators: {", "does not parse"),
        ] {
            assert!(OperatorMap::parse(bad).is_err(), "{why}");
        }
        assert_eq!(OperatorMap::parse(MAP).unwrap().matrix_rules(), 3);
    }

    /// The issuer follows MUNARIUM_MATRIX_OUTBOUND_TLS: `required` (the
    /// default) refuses plain HTTP everywhere, loopback included; `optional`
    /// accepts it as written. Neither accepts another scheme.
    #[test]
    fn settings_follow_the_outbound_rule_for_plain_http() {
        let ok = |i: &str| OperatorSettings::new(i, "aud", None, "m", MAP);
        assert!(ok("https://login.example/v2.0").is_ok());
        for http in [
            "http://127.0.0.1:8080/default",
            "http://localhost:8080/default",
            "http://issuer.internal/default",
        ] {
            let err = ok(http).unwrap_err();
            assert!(
                err.contains("MUNARIUM_MATRIX_OUTBOUND_TLS"),
                "{http}: {err}"
            );
            let optional = OperatorSettings::new_with_outbound(
                http,
                "aud",
                None,
                "m",
                MAP,
                munarium_matrix_server_client::OutboundTls::optional(),
            );
            assert!(optional.is_ok(), "{http}");
        }
        assert!(ok("ftp://issuer.internal/default").is_err());
        assert!(ok("https://login.example/v2.0#frag").is_err());
        assert!(OperatorSettings::new("https://i.example", " ", None, "m", MAP).is_err());
        assert!(OperatorSettings::new(
            "https://i.example",
            "aud",
            Some("http://keys.example/jwks"),
            "m",
            MAP
        )
        .is_err());
    }

    /// Keys rotate: an unknown kid refetches, but at most once a minute, and
    /// a key fetch that fails refuses rather than admits.
    #[tokio::test]
    async fn an_unknown_key_refetches_once_and_a_fetch_failure_refuses() {
        struct Rotating {
            sets: std::sync::Mutex<Vec<Result<JwkSet, String>>>,
            calls: std::sync::atomic::AtomicUsize,
        }
        #[async_trait::async_trait]
        impl KeySource for Rotating {
            async fn fetch(&self) -> Result<JwkSet, String> {
                self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let mut s = self.sets.lock().unwrap();
                if s.len() > 1 {
                    s.remove(0)
                } else {
                    s[0].clone()
                }
            }
        }
        let old = TestIssuer::new("old");
        let new = TestIssuer::new("new");
        let source = Arc::new(Rotating {
            sets: std::sync::Mutex::new(vec![
                Err("issuer keys: connect".into()),
                Ok(old.key_set()),
                Ok(JwkSet {
                    keys: vec![old.jwk.clone(), new.jwk.clone()],
                }),
            ]),
            calls: Default::default(),
        });
        let v = OperatorVerifier::new(settings(), source.clone());

        // Keys never loaded, and the fetch fails: refused, fail closed.
        assert_eq!(
            verify(&v, &old.token("op-admin", json!({})))
                .await
                .unwrap_err(),
            OperatorRefusal::Token(TokenError::KeysUnavailable)
        );
        // The background loop loads the old set.
        v.refresh().await.unwrap();
        assert!(verify(&v, &old.token("op-admin", json!({}))).await.is_ok());

        // An unknown kid inside the minute after the last inline fetch is
        // refused without another fetch.
        let calls = source.calls.load(std::sync::atomic::Ordering::SeqCst);
        assert_eq!(
            verify(&v, &new.token("op-admin", json!({})))
                .await
                .unwrap_err(),
            OperatorRefusal::Token(TokenError::UnknownKey)
        );
        assert_eq!(
            source.calls.load(std::sync::atomic::Ordering::SeqCst),
            calls,
            "no refetch within a minute of the last one"
        );

        // A minute later the rotation is picked up.
        v.cache.write().unwrap().last_inline_fetch =
            Some(Instant::now() - UNKNOWN_KEY_REFETCH - Duration::from_secs(1));
        assert!(verify(&v, &new.token("op-admin", json!({}))).await.is_ok());
        assert!(verify(&v, &old.token("op-admin", json!({}))).await.is_ok());
    }

    #[test]
    fn refusal_problems_are_content_free_and_carry_their_codes() {
        for (r, status, code) in [
            (
                OperatorRefusal::Token(TokenError::Expired),
                401,
                "operator_token_invalid",
            ),
            (OperatorRefusal::NotMapped, 403, "operator_not_mapped"),
            (
                OperatorRefusal::GroupsOverage,
                403,
                "operator_groups_overage",
            ),
            (
                OperatorRefusal::Ambiguous,
                403,
                "operator_mapping_ambiguous",
            ),
        ] {
            let p = refusal_problem(r);
            assert_eq!(p.status, status);
            assert_eq!(p.refusal.as_ref().unwrap()["code"], code);
            let text = serde_json::to_string(&p).unwrap();
            for secret in ["op-admin", "acme", "globex", "grp-other"] {
                assert!(!text.contains(secret), "{code} leaks {secret}: {text}");
            }
        }
        assert_eq!(not_configured().status, 400);
        assert_eq!(tenant_mismatch().status, 403);
    }

    #[test]
    fn console_sessions_are_bounded_plain_identifiers() {
        assert!(valid_session("mcs1_0123abcd"));
        assert!(valid_session("legacy"));
        assert!(!valid_session(""));
        assert!(!valid_session("a b"));
        assert!(!valid_session("<script>"));
        assert!(!valid_session(&"a".repeat(129)));
    }

    #[test]
    fn display_names_lose_control_characters_and_length() {
        assert_eq!(clean_display("Ada\u{0007} Lovelace\n"), "Ada Lovelace");
        assert_eq!(clean_display(&"x".repeat(500)).len(), MAX_DISPLAY_CHARS);
    }
}
