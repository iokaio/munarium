// SPDX-License-Identifier: Apache-2.0
//! munarium-access — deliberately-light capability tokens.
//!
//! munarium-server is NOT the identity provider. The enterprise API-management
//! layer in front authenticates users; it exchanges its long-lived `mgmt`
//! static token for a short-lived, least-privilege JWT minted here and
//! forwards that downstream. This crate holds the token mechanics and the
//! one authorization primitive (level + compartments — Bell-LaPadula
//! "simple security" with categories). See docs/security-posture.md.
//!
//! HS256 and rotating Ed25519 keys; verification is local (no JWKS, no
//! OIDC, no introspection). Like munarium-core, this crate must never depend
//! on sqlx/axum/tonic/reqwest — CI greps the dependency tree.

// Production code returns typed errors instead of panicking; tests are exempt.
// The policy, its two exemptions and the per-site record are in
// server/docs/panic-boundaries.md (P15/R32).
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]

use jsonwebtoken::errors::{Error as TokenError, ErrorKind};
use jsonwebtoken::{encode, Algorithm, DecodingKey, EncodingKey, Header, Validation};
use serde::{Deserialize, Serialize};

mod capability_keys;
pub use capability_keys::CapabilityKeys;
pub mod signed_token;
pub mod token_crypto;

/// Scope required for the session/turn data plane.
pub const SCOPE_QUERY: &str = "query";
/// Manage collection vocabularies without gaining ingest or provider control.
pub const SCOPE_VOCABULARY: &str = "vocabulary";
/// Scope required for the file-ingestion plane.
pub const SCOPE_INGEST: &str = "ingest";
/// Scope that lets a service principal FILE findings (`POST
/// /v1/versions/{id}/findings`) — warn/info only, never a gate. Held
/// by Munarium Matrix's token; a static rw token has it implicitly, an ro
/// token never does. Distinct from `ingest` so a reconciliation service
/// cannot upload documents and an uploader cannot write governance findings.
pub const SCOPE_FINDINGS: &str = "findings";
/// Scope that lets a service principal SEAL and RESOLVE evidence artifacts
/// (`POST /v1/evidence`, `GET /v1/evidence/{id}`) whose authorization
/// class the token's `lvl`/`cmp` dominate. Held by Munarium Matrix's token; a
/// static rw token has it implicitly, an ro token never does.
///
/// Note what this scope does NOT do: it never widens what the token may READ.
/// Domination is still checked per artifact, so an `evidence`-scoped token
/// under-cleared for an artifact is refused exactly as any other principal is.
/// The scope says "this service participates in the evidence plane"; the class
/// says "and only within this clearance".
pub const SCOPE_EVIDENCE: &str = "evidence";
/// Transport-entry scope for the opt-in MCP endpoint (ClearView A1). It admits
/// authenticated protocol discovery and a scope-filtered tool listing ONLY:
/// every tool invocation also needs its ordinary data-plane scope. On native
/// routes it grants nothing, so adding it to a token never widens what the
/// token can do there, and a deployment that never enables MCP never honours
/// it anywhere.
pub const SCOPE_MCP: &str = "mcp";
/// Read-only evidence capability (ClearView A4): resolve a sealed manifest
/// and read bounded canonical rows, never seal, upload or commit. Like
/// `evidence`, it never widens what the token may READ: domination is still
/// checked per artifact. A v1.4 `evidence` token keeps its read and sealing
/// permissions; this scope is the additive grant for readers that must not
/// seal (the MCP evidence tools require it, see docs/security-posture.md).
pub const SCOPE_EVIDENCE_READ: &str = "evidence_read";
/// Additive Code Mode execution capability (1.7.0-A2 / D9): accepted at token
/// issuance so the wire vocabulary changes once. By itself it grants nothing
/// on MCP or native routes, and neither static credentials nor any other scope
/// implies it.
pub const SCOPE_EVIDENCE_CODE: &str = "evidence_code";
/// Read this replica's capability report. Never implied by a static role.
pub const SCOPE_CAPABILITIES_READ: &str = "capabilities_read";
/// Read tenant activity and clearance-filtered answer traces.
pub const SCOPE_AUDIT_READ: &str = "audit_read";
/// Read one tenant's operational state without access to content.
pub const SCOPE_OPS_READ: &str = "ops_read";
/// Review collection feedback and vocabulary proposals with current clearance.
pub const SCOPE_REVIEW: &str = "review";

/// Management may issue these scopes only to named people. Add future
/// person-only scopes here as well as in KNOWN_SCOPES.
pub const NAMED_PERSON_SCOPES: &[&str] = &[SCOPE_AUDIT_READ, SCOPE_OPS_READ, SCOPE_REVIEW];

/// Does any requested scope require management issuance to a named person?
pub fn requires_named_person(scopes: &[String]) -> bool {
    scopes
        .iter()
        .any(|scope| NAMED_PERSON_SCOPES.contains(&scope.as_str()))
}

/// Every scope `issue` accepts, in the order error messages list them.
pub const KNOWN_SCOPES: &[&str] = &[
    SCOPE_QUERY,
    SCOPE_INGEST,
    SCOPE_FINDINGS,
    SCOPE_EVIDENCE,
    SCOPE_VOCABULARY,
    SCOPE_MCP,
    SCOPE_EVIDENCE_READ,
    SCOPE_EVIDENCE_CODE,
    SCOPE_CAPABILITIES_READ,
    SCOPE_AUDIT_READ,
    SCOPE_OPS_READ,
    SCOPE_REVIEW,
];
/// The built-in MCP tool set served at `POST /mcp` and granted when `mcp_sets`
/// is absent, null, or empty.
pub const DEFAULT_MCP_SET: &str = "research";
/// Maximum number of set names accepted when issuing a capability token.
pub const MAX_MCP_SETS: usize = 16;
/// Maximum byte length of a single MCP tool set name.
pub const MCP_SET_NAME_MAX_LEN: usize = 32;
/// Reserved prefix for future built-in MCP tool sets.
pub const RESERVED_MCP_SET_PREFIX: &str = "munarium-";
/// Reserved built-in MCP tool set names that operators cannot define.
pub const RESERVED_MCP_SET_NAMES: &[&str] = &[
    DEFAULT_MCP_SET,
    "memory",
    "analyst",
    "curation",
    "audit",
    "operator",
    "evidence",
];

/// Returns `true` when `name` matches `^[a-z][a-z0-9]*(-[a-z0-9]+)*$` with 1 to 32 ASCII bytes.
pub fn is_valid_mcp_set_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MCP_SET_NAME_MAX_LEN {
        return false;
    }
    if !bytes[0].is_ascii_lowercase() {
        return false;
    }
    let mut prev_hyphen = false;
    for &b in &bytes[1..] {
        if b == b'-' {
            if prev_hyphen {
                return false;
            }
            prev_hyphen = true;
        } else if b.is_ascii_lowercase() || b.is_ascii_digit() {
            prev_hyphen = false;
        } else {
            return false;
        }
    }
    !prev_hyphen
}

/// Returns `true` when `name` is reserved for built-in MCP tool sets.
pub fn is_reserved_mcp_set_name(name: &str) -> bool {
    RESERVED_MCP_SET_NAMES.contains(&name) || name.starts_with(RESERVED_MCP_SET_PREFIX)
}

/// Validate and normalize the `mcp_sets` claim for token issuance.
/// Absent and empty lists normalize to `None` so Server writes no claim.
/// Reserved built-in names are accepted so tokens can request built-in sets.
pub fn validate_mcp_sets_claim(
    mcp_sets: Option<Vec<String>>,
) -> Result<Option<Vec<String>>, AccessError> {
    let Some(list) = mcp_sets else {
        return Ok(None);
    };
    if list.is_empty() {
        return Ok(None);
    }
    if list.len() > MAX_MCP_SETS {
        return Err(AccessError::Invalid(format!(
            "mcp_sets may contain at most {MAX_MCP_SETS} entries, got {}",
            list.len()
        )));
    }
    for (idx, name) in list.iter().enumerate() {
        if !is_valid_mcp_set_name(name) {
            return Err(AccessError::Invalid(format!(
                "invalid mcp_sets entry '{name}': must be 1 to {MCP_SET_NAME_MAX_LEN} ASCII \
                 characters matching ^[a-z][a-z0-9]*(-[a-z0-9]+)*$"
            )));
        }
        if list[..idx].iter().any(|seen| seen == name) {
            return Err(AccessError::Invalid(format!(
                "duplicate mcp_sets entry '{name}'"
            )));
        }
    }
    Ok(Some(list))
}
/// Hard ceiling on token lifetime; issuance clamps to this.
pub const MAX_TTL_SECS: u64 = 86_400;
/// Default token lifetime when the deployment does not configure one.
pub const DEFAULT_TTL_SECS: u64 = 3_600;
/// Clock-skew allowance on `exp` at verification.
const LEEWAY_SECS: u64 = 30;

#[derive(Debug, thiserror::Error)]
pub enum AccessError {
    #[error("token expired")]
    Expired,
    #[error("invalid token: {0}")]
    Invalid(String),
}

/// The JWT claim set. Field names are the wire contract (kept terse on
/// purpose — these ride every data-plane request).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AccessClaims {
    /// The end-user id asserted by the API manager (must match X-Munarium-Uid).
    pub sub: String,
    /// Tenant the token is scoped to.
    pub ten: String,
    /// Hierarchical access level; a collection at level L needs lvl >= L.
    pub lvl: i32,
    /// Need-to-know compartment tags; a collection's tags must be a subset.
    #[serde(default)]
    pub cmp: Vec<String>,
    /// Capabilities: "query" (sessions/turns) and/or "ingest" (file upload).
    pub scopes: Vec<String>,
    /// Optional runbook NAME allowlist; absent = any runbook the level permits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rb: Option<Vec<String>>,
    /// Complete MCP set list. An absent or empty list means research only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_sets: Option<Vec<String>>,
    /// Token id ("tok-…") — the issuance-audit / revocation key.
    pub jti: String,
    pub iat: i64,
    pub exp: i64,
}

/// The verified principal a data-plane request acts as.
#[derive(Debug, Clone)]
pub struct AccessCtx {
    pub uid: String,
    pub tenant_id: String,
    pub level: i32,
    pub compartments: Vec<String>,
    /// True when the principal clears EVERY compartment, not just the ones it
    /// lists — the control-plane static rw/ro tokens and MUNARIUM_AUTH_MODE=disabled
    /// map here. A capability JWT is always `false`: it clears only the
    /// compartments it explicitly carries. Without this, an "unrestricted"
    /// ctx (empty compartment list) would be locked OUT of every
    /// compartmented collection, which is the opposite of unrestricted.
    pub all_compartments: bool,
    pub scopes: Vec<String>,
    pub runbooks: Option<Vec<String>>,
    pub mcp_sets: Option<Vec<String>>,
    pub jti: String,
}

impl From<AccessClaims> for AccessCtx {
    fn from(c: AccessClaims) -> Self {
        Self {
            uid: c.sub,
            tenant_id: c.ten,
            level: c.lvl,
            compartments: c.cmp,
            all_compartments: false,
            scopes: c.scopes,
            runbooks: c.rb,
            mcp_sets: c.mcp_sets,
            jti: c.jti,
        }
    }
}

impl AccessCtx {
    /// The simple-security property: the token sees a collection iff its
    /// level dominates AND it holds every compartment tag the collection
    /// carries. A collection with no compartments needs only the level; an
    /// `all_compartments` principal (static/disabled) clears the compartment
    /// gate unconditionally.
    pub fn permits(&self, level: i32, compartments: &[String]) -> bool {
        self.level >= level
            && (self.all_compartments
                || compartments
                    .iter()
                    .all(|c| self.compartments.iter().any(|have| have == c)))
    }

    pub fn has_scope(&self, scope: &str) -> bool {
        self.scopes.iter().any(|s| s == scope)
    }

    /// `rb` allowlists runbook NAMES (not name@version refs) so one token
    /// spans a runbook's versions.
    pub fn permits_runbook(&self, name: &str) -> bool {
        match &self.runbooks {
            None => true,
            Some(list) => list.iter().any(|r| r == name),
        }
    }

    /// Whether this principal's `mcp_sets` claim permits entering `set`.
    /// Absent or empty means `research` only; a non-empty list is complete.
    pub fn permits_mcp_set(&self, set: &str) -> bool {
        match self.mcp_sets.as_deref() {
            None | Some([]) => set == DEFAULT_MCP_SET,
            Some(list) => list.iter().any(|s| s == set),
        }
    }

    /// An AccessCtx that permits everything — the control-plane static
    /// rw token and MUNARIUM_AUTH_MODE=disabled map here. `all_compartments`
    /// clears the compartment gate, so this truly sees every collection.
    pub fn unrestricted(uid: &str, tenant_id: &str) -> Self {
        Self {
            uid: uid.to_string(),
            tenant_id: tenant_id.to_string(),
            level: i32::MAX,
            compartments: Vec::new(),
            all_compartments: true,
            scopes: vec![
                SCOPE_QUERY.to_string(),
                SCOPE_VOCABULARY.to_string(),
                SCOPE_INGEST.to_string(),
                SCOPE_FINDINGS.to_string(),
                SCOPE_EVIDENCE.to_string(),
            ],
            runbooks: None,
            mcp_sets: None,
            jti: String::new(),
        }
    }
}

/// Sign a claim set. The caller owns jti/iat/exp; `issue` is the convenience
/// that stamps them.
pub fn mint(secret: &[u8], claims: &AccessClaims) -> Result<String, AccessError> {
    if !token_crypto::ready() {
        return Err(no_provider());
    }
    encode(
        &Header::new(Algorithm::HS256),
        claims,
        &EncodingKey::from_secret(secret),
    )
    .map_err(|e| refusal(&e))
}

/// Verify signature + expiry (30 s leeway) and return the claims.
pub fn verify(secret: &[u8], token: &str) -> Result<AccessClaims, AccessError> {
    if !token_crypto::ready() {
        return Err(no_provider());
    }
    let mut validation = Validation::new(Algorithm::HS256);
    validation.leeway = LEEWAY_SECS;
    validation.set_required_spec_claims(&["exp"]);
    signed_token::SignedToken::parse(token)
        .ok_or_else(|| AccessError::Invalid("malformed".into()))?
        .claims(&DecodingKey::from_secret(secret), validation)
        .map_err(|e| refusal(&e))
}

fn no_provider() -> AccessError {
    AccessError::Invalid("token signatures are unavailable in this process".into())
}

/// The library's error text can quote the token, so only its kind is used.
fn refusal(error: &TokenError) -> AccessError {
    let reason = match error.kind() {
        ErrorKind::ExpiredSignature => return AccessError::Expired,
        ErrorKind::InvalidSignature => "bad signature",
        ErrorKind::InvalidAlgorithm => "unsupported algorithm",
        ErrorKind::MissingRequiredClaim(_) => "missing claim",
        ErrorKind::InvalidAudience => "wrong audience",
        _ => "malformed",
    };
    AccessError::Invalid(reason.into())
}

/// Mint a token now: clamps ttl to [1, MAX_TTL_SECS], stamps iat/exp, and
/// returns (token, claims-as-stamped) so the issuer can audit-record exp.
#[allow(clippy::too_many_arguments)]
pub fn issue(
    secret: &[u8],
    uid: &str,
    tenant_id: &str,
    level: i32,
    compartments: Vec<String>,
    scopes: Vec<String>,
    runbooks: Option<Vec<String>>,
    ttl_secs: u64,
    jti: String,
) -> Result<(String, AccessClaims), AccessError> {
    issue_with_mcp_sets(
        secret,
        uid,
        tenant_id,
        level,
        compartments,
        scopes,
        runbooks,
        None,
        ttl_secs,
        jti,
    )
}

/// Mint a token with an optional `mcp_sets` claim. Absent and empty lists
/// normalize to `None` so Server writes no `mcp_sets` claim.
#[allow(clippy::too_many_arguments)]
pub fn issue_with_mcp_sets(
    secret: &[u8],
    uid: &str,
    tenant_id: &str,
    level: i32,
    compartments: Vec<String>,
    scopes: Vec<String>,
    runbooks: Option<Vec<String>>,
    mcp_sets: Option<Vec<String>>,
    ttl_secs: u64,
    jti: String,
) -> Result<(String, AccessClaims), AccessError> {
    let claims = prepare_claims(
        uid,
        tenant_id,
        level,
        compartments,
        scopes,
        runbooks,
        mcp_sets,
        ttl_secs,
        jti,
    )?;
    let token = mint(secret, &claims)?;
    Ok((token, claims))
}

/// Validate and stamp claims before choosing the configured signing algorithm.
#[allow(clippy::too_many_arguments)]
pub fn prepare_claims(
    uid: &str,
    tenant_id: &str,
    level: i32,
    compartments: Vec<String>,
    scopes: Vec<String>,
    runbooks: Option<Vec<String>>,
    mcp_sets: Option<Vec<String>>,
    ttl_secs: u64,
    jti: String,
) -> Result<AccessClaims, AccessError> {
    if uid.trim().is_empty() {
        return Err(AccessError::Invalid("uid is required".into()));
    }
    if requires_named_person(&scopes)
        && (uid.trim().eq_ignore_ascii_case("anonymous")
            || tenant_id.trim().is_empty()
            || jti.trim().is_empty())
    {
        return Err(AccessError::Invalid(
            "requested scope requires a named user, tenant and token id".into(),
        ));
    }
    if scopes.is_empty() {
        return Err(AccessError::Invalid(format!(
            "at least one scope ({}) is required",
            KNOWN_SCOPES.join("|")
        )));
    }
    for s in &scopes {
        if !KNOWN_SCOPES.contains(&s.as_str()) {
            return Err(AccessError::Invalid(format!(
                "unknown scope '{s}' ({})",
                KNOWN_SCOPES.join("|")
            )));
        }
    }
    // Review assignment keys must also fit the queue's canonical UID bounds.
    if scopes.iter().any(|s| s == SCOPE_REVIEW) && (uid.trim() != uid || uid.len() > 256) {
        return Err(AccessError::Invalid(
            "review requires a named holder".into(),
        ));
    }
    let mcp_sets = validate_mcp_sets_claim(mcp_sets)?;
    let ttl = ttl_secs.clamp(1, MAX_TTL_SECS);
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| AccessError::Invalid(e.to_string()))?
        .as_secs() as i64;
    let claims = AccessClaims {
        sub: uid.to_string(),
        ten: tenant_id.to_string(),
        lvl: level,
        cmp: compartments,
        scopes,
        rb: runbooks,
        mcp_sets,
        jti,
        iat: now,
        exp: now + ttl as i64,
    };
    Ok(claims)
}

#[cfg(test)]
mod token_table_tests;
#[cfg(test)]
// This is the capability signer registered with B7, not an independent issuer.
#[test]
fn operator_ed25519_signs_through_the_token_library() {
    use ring::{
        rand::SystemRandom,
        signature::{Ed25519KeyPair, KeyPair},
    };
    assert!(token_crypto::ready());
    let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let pair = Ed25519KeyPair::from_pkcs8(der.as_ref()).unwrap();
    let mut header = Header::new(Algorithm::EdDSA);
    header.kid = Some("primary".into());
    let token = encode(
        &header,
        &serde_json::json!({"exp":4102444800_i64}),
        &EncodingKey::from_ed_der(der.as_ref()),
    )
    .expect("Ed25519 signer");
    let parsed = signed_token::SignedToken::parse(&token).unwrap();
    assert_eq!(parsed.key_id(), Some("primary"));
    let key = DecodingKey::from_ed_der(pair.public_key().as_ref());
    assert!(parsed
        .claims::<serde_json::Value>(&key, Validation::new(Algorithm::EdDSA))
        .is_ok());
    assert!(verify(&[42; 32], &token).is_err());
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &[u8] = b"unit-test-secret-at-least-32-bytes!!";

    fn claims(exp_offset: i64) -> AccessClaims {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        AccessClaims {
            sub: "user-1".into(),
            ten: "tenant-a".into(),
            lvl: 2,
            cmp: vec!["eng".into()],
            scopes: vec![SCOPE_QUERY.into()],
            rb: None,
            mcp_sets: None,
            jti: "tok-1".into(),
            iat: now,
            exp: now + exp_offset,
        }
    }

    #[test]
    fn roundtrip() {
        let c = claims(600);
        let tok = mint(SECRET, &c).unwrap();
        let got = verify(SECRET, &tok).unwrap();
        assert_eq!(got, c);
    }

    #[test]
    fn expired_is_rejected_as_expired() {
        let c = claims(-120); // beyond the 30 s leeway
        let tok = mint(SECRET, &c).unwrap();
        match verify(SECRET, &tok) {
            Err(AccessError::Expired) => {}
            other => panic!("expected Expired, got {other:?}"),
        }
    }

    #[test]
    fn wrong_secret_is_invalid() {
        let tok = mint(SECRET, &claims(600)).unwrap();
        assert!(matches!(
            verify(b"a-different-secret-of-32-bytes!!!!!!", &tok),
            Err(AccessError::Invalid(_))
        ));
    }

    /// Minimal base64url (no padding) for forging test tokens.
    fn b64url(b: &[u8]) -> String {
        const TABLE: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        let mut s = String::new();
        for chunk in b.chunks(3) {
            let x = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = ((x[0] as u32) << 16) | ((x[1] as u32) << 8) | x[2] as u32;
            s.push(TABLE[(n >> 18) as usize & 63] as char);
            s.push(TABLE[(n >> 12) as usize & 63] as char);
            if chunk.len() > 1 {
                s.push(TABLE[(n >> 6) as usize & 63] as char);
            }
            if chunk.len() > 2 {
                s.push(TABLE[n as usize & 63] as char);
            }
        }
        s
    }

    #[test]
    fn tampered_payload_is_invalid() {
        // Re-sign nothing: splice a forged lvl=99 payload into a validly
        // signed token; the signature must stop matching.
        let tok = mint(SECRET, &claims(600)).unwrap();
        let mut parts: Vec<String> = tok.split('.').map(String::from).collect();
        let mut forged = claims(600);
        forged.lvl = 99;
        parts[1] = b64url(&serde_json::to_vec(&forged).unwrap());
        assert!(matches!(
            verify(SECRET, &parts.join(".")),
            Err(AccessError::Invalid(_))
        ));
    }

    #[test]
    fn alg_none_is_rejected() {
        // Header {"alg":"none"} with an empty signature must never verify.
        let payload = serde_json::to_vec(&claims(600)).unwrap();
        let tok = format!(
            "{}.{}.",
            b64url(br#"{"alg":"none","typ":"JWT"}"#),
            b64url(&payload)
        );
        assert!(verify(SECRET, &tok).is_err());
    }

    #[test]
    fn permits_truth_table() {
        let ctx = AccessCtx {
            uid: "u".into(),
            tenant_id: "t".into(),
            level: 2,
            compartments: vec!["eng".into(), "fin".into()],
            all_compartments: false,
            scopes: vec![SCOPE_QUERY.into()],
            runbooks: None,
            mcp_sets: None,
            jti: "tok-1".into(),
        };
        // level dominance
        assert!(ctx.permits(0, &[]));
        assert!(ctx.permits(2, &[]));
        assert!(!ctx.permits(3, &[]));
        // compartment subset
        assert!(ctx.permits(1, &["eng".into()]));
        assert!(ctx.permits(1, &["eng".into(), "fin".into()]));
        assert!(!ctx.permits(1, &["legal".into()]));
        assert!(!ctx.permits(1, &["eng".into(), "legal".into()]));
        // both must hold
        assert!(!ctx.permits(3, &["eng".into()]));
    }

    #[test]
    fn unrestricted_clears_every_compartment() {
        // The control-plane static rw token / disabled-mode principal must
        // see compartmented collections (empty compartment list would
        // otherwise lock it out — the smoke-test regression).
        let ctx = AccessCtx::unrestricted("op", "t");
        assert!(ctx.all_compartments);
        assert!(ctx.permits(0, &["eng".into()]));
        assert!(ctx.permits(99, &["eng".into(), "fin".into(), "legal".into()]));
        // A JWT-derived ctx with no compartments does NOT clear them.
        let jwt: AccessCtx = AccessClaims {
            sub: "u".into(),
            ten: "t".into(),
            lvl: 99,
            cmp: vec![],
            scopes: vec![SCOPE_QUERY.into()],
            rb: None,
            mcp_sets: None,
            jti: "tok".into(),
            iat: 0,
            exp: 0,
        }
        .into();
        assert!(!jwt.all_compartments);
        assert!(!jwt.permits(0, &["eng".into()]));
    }

    #[test]
    fn runbook_allowlist() {
        let mut ctx = AccessCtx::unrestricted("u", "t");
        assert!(ctx.permits_runbook("anything"));
        ctx.runbooks = Some(vec!["field-support".into()]);
        assert!(ctx.permits_runbook("field-support"));
        assert!(!ctx.permits_runbook("other"));
    }

    #[test]
    fn issue_clamps_and_validates() {
        let (tok, c) = issue(
            SECRET,
            "u1",
            "t1",
            1,
            vec![],
            vec![SCOPE_QUERY.into(), SCOPE_INGEST.into()],
            None,
            10 * MAX_TTL_SECS, // clamped
            "tok-x".into(),
        )
        .unwrap();
        assert_eq!(c.exp - c.iat, MAX_TTL_SECS as i64);
        assert!(verify(SECRET, &tok).is_ok());
        assert!(issue(
            SECRET,
            "",
            "t",
            0,
            vec![],
            vec![SCOPE_QUERY.into()],
            None,
            60,
            "j".into()
        )
        .is_err());
        assert!(issue(SECRET, "u", "t", 0, vec![], vec![], None, 60, "j".into()).is_err());
        assert!(issue(
            SECRET,
            "u",
            "t",
            0,
            vec![],
            vec!["admin".into()],
            None,
            60,
            "j".into()
        )
        .is_err());
    }

    #[test]
    fn evidence_code_scope_can_be_issued_without_other_scopes() {
        let (token, _) = issue(
            SECRET,
            "reader",
            "north-library",
            0,
            vec![],
            vec!["evidence_code".into()],
            None,
            60,
            "fictional-issuance".into(),
        )
        .unwrap();
        let principal: AccessCtx = verify(SECRET, &token).unwrap().into();
        assert_eq!(principal.scopes, ["evidence_code"]);
        assert!(!AccessCtx::unrestricted("operator", "north-library").has_scope("evidence_code"));
    }

    #[test]
    fn audit_read_is_a_named_expiring_independent_scope() {
        let mint_for = |uid: &str, tenant: &str| {
            issue(
                b"audit-fixture-key-0123456789abcdef",
                uid,
                tenant,
                0,
                vec![],
                vec!["audit_read".into()],
                None,
                90,
                "fixture".into(),
            )
        };
        let (_, claims) = mint_for("alice", "tenant").unwrap();
        assert_eq!(claims.exp - claims.iat, 90);
        let ctx = AccessCtx::from(claims);
        assert!(ctx.has_scope("audit_read"));
        assert!(!AccessCtx::unrestricted("alice", "tenant").has_scope("audit_read"));
        for scope in KNOWN_SCOPES {
            if *scope != "audit_read" {
                assert!(!ctx.has_scope(scope));
            }
        }
        for uid in [" ", "anonymous"] {
            assert!(mint_for(uid, "tenant").is_err());
        }
        assert!(mint_for("alice", " ").is_err());
    }

    #[test]
    fn ops_read_is_independent_and_requires_a_named_holder_and_expiry() {
        let mint = |uid: &str, tenant: &str, ttl| {
            issue(
                SECRET,
                uid,
                tenant,
                0,
                vec![],
                vec!["ops_read".into()],
                None,
                ttl,
                "ops-test".into(),
            )
        };
        let (_, claims) = mint("alex", "north", 120).unwrap();
        assert_eq!(claims.exp - claims.iat, 120);
        let ctx = AccessCtx::from(claims);
        assert!(ctx.has_scope("ops_read"));
        assert!(!AccessCtx::unrestricted("alex", "north").has_scope("ops_read"));
        for scope in KNOWN_SCOPES {
            if *scope != "ops_read" {
                assert!(!ctx.has_scope(scope));
                let (_, other) = issue(
                    SECRET,
                    "alex",
                    "north",
                    0,
                    vec![],
                    vec![(*scope).into()],
                    None,
                    60,
                    "other".into(),
                )
                .unwrap();
                assert!(!AccessCtx::from(other).has_scope("ops_read"), "{scope}");
            }
        }
        for uid in ["", " ", "anonymous"] {
            assert!(mint(uid, "north", 120).is_err());
        }
        assert!(mint("alex", "", 120).is_err());
        assert!(issue(
            SECRET,
            "alex",
            "north",
            0,
            vec![],
            vec!["ops_read".into()],
            None,
            60,
            String::new()
        )
        .is_err());
        // The issuer clamps every lifetime to at least one second.
        let (_, shortest) = mint("alex", "north", 0).unwrap();
        assert_eq!(shortest.exp - shortest.iat, 1);
    }

    #[test]
    fn review_is_explicit_and_names_a_person() {
        let token = |uid| {
            issue(
                SECRET,
                uid,
                "north-library",
                0,
                vec![],
                vec!["review".into()],
                None,
                60,
                "check".into(),
            )
        };
        let (_, claims) = token("reviewer").unwrap();
        assert_eq!(claims.scopes, ["review"]);
        assert!(claims.exp > claims.iat);
        assert!(token("anonymous").is_err());
        assert!(token(" reviewer").is_err());
        let long = "a".repeat(257);
        assert!(token(&long).is_err());
        assert!(requires_named_person(&claims.scopes));
        assert!(token("Anonymous").is_err());
        assert!(!AccessCtx::unrestricted("reader", "north-library").has_scope("review"));
    }

    #[test]
    fn later_tool_set_scopes_remain_refused_at_issue() {
        for deferred in ["memory_read", "memory_write"] {
            assert!(
                issue(
                    SECRET,
                    "reader",
                    "north-library",
                    0,
                    vec![],
                    vec![deferred.into()],
                    None,
                    60,
                    "fictional-deferred".into(),
                )
                .is_err(),
                "expected {deferred} to be refused"
            );
        }
    }

    fn sign_raw_claims(value: &serde_json::Value) -> String {
        assert!(token_crypto::ready());
        encode(
            &Header::new(Algorithm::HS256),
            value,
            &EncodingKey::from_secret(SECRET),
        )
        .unwrap()
    }

    #[test]
    fn mcp_sets_claim_representation_and_verification() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let exp = now + 600;
        let base_json = |extra: Option<serde_json::Value>| {
            let mut obj = serde_json::json!({
                "sub": "reader",
                "ten": "north-library",
                "lvl": 1,
                "cmp": ["catalog"],
                "scopes": [SCOPE_MCP, SCOPE_QUERY],
                "jti": "tok-sets-1",
                "iat": now,
                "exp": exp,
            });
            if let Some(v) = extra {
                obj.as_object_mut().unwrap().insert("mcp_sets".into(), v);
            }
            obj
        };

        // Absent, null, and empty array all verify cleanly; absent and null
        // serialize without an mcp_sets member (matching Server 1.6 bytes).
        let absent_claims = verify(SECRET, &sign_raw_claims(&base_json(None))).unwrap();
        let absent_bytes = serde_json::to_vec(&absent_claims).unwrap();
        let absent_val: serde_json::Value = serde_json::from_slice(&absent_bytes).unwrap();
        assert!(absent_val.get("mcp_sets").is_none());

        let null_claims = verify(
            SECRET,
            &sign_raw_claims(&base_json(Some(serde_json::Value::Null))),
        )
        .unwrap();
        assert_eq!(serde_json::to_vec(&null_claims).unwrap(), absent_bytes);

        let empty_claims = verify(
            SECRET,
            &sign_raw_claims(&base_json(Some(serde_json::json!([])))),
        )
        .unwrap();
        let empty_val = serde_json::to_value(&empty_claims).unwrap();
        assert!(
            empty_val.get("mcp_sets").is_none() || empty_val["mcp_sets"] == serde_json::json!([])
        );

        let mut unmet = Vec::new();

        // Non-empty complete list must survive verification and serialization.
        let listed_tok = sign_raw_claims(&base_json(Some(serde_json::json!(["support-desk"]))));
        let listed_claims = verify(SECRET, &listed_tok).unwrap();
        let listed_val = serde_json::to_value(&listed_claims).unwrap();
        if listed_val.get("mcp_sets") != Some(&serde_json::json!(["support-desk"])) {
            unmet.push(format!(
                "expected mcp_sets [\"support-desk\"] after verify, got {:?}",
                listed_val.get("mcp_sets")
            ));
        }

        // Verification does not repeat issue-time count, duplicate, or form checks,
        // so a signed token with 17 entries (including a duplicate) still verifies
        // and retains its entries.
        let seventeen: Vec<String> = (1..=16)
            .map(|i| format!("set-{i:02}"))
            .chain(std::iter::once("set-01".into()))
            .collect();
        let over_cap_tok = sign_raw_claims(&base_json(Some(serde_json::json!(seventeen))));
        let over_cap_claims = verify(SECRET, &over_cap_tok).unwrap();
        let over_cap_val = serde_json::to_value(&over_cap_claims).unwrap();
        if over_cap_val.get("mcp_sets") != Some(&serde_json::json!(seventeen)) {
            unmet.push(format!(
                "expected 17-entry mcp_sets preserved after verify, got {:?}",
                over_cap_val.get("mcp_sets")
            ));
        }

        // Any JSON type other than absent, null, or string array is an invalid token.
        for (label, bad_value) in [
            ("string", serde_json::json!("evidence")),
            ("number", serde_json::json!(42)),
            ("object", serde_json::json!({"name": "evidence"})),
            ("non-string-array", serde_json::json!([123])),
        ] {
            let bad_tok = sign_raw_claims(&base_json(Some(bad_value)));
            if !matches!(verify(SECRET, &bad_tok), Err(AccessError::Invalid(_))) {
                unmet.push(format!(
                    "expected AccessError::Invalid for mcp_sets {label}, got Ok"
                ));
            }
        }

        // Point 13: a copy of the Server 1.6 claim struct decodes a token carrying
        // mcp_sets without error and drops the unknown member, while current verify
        // retains it.
        #[derive(Debug, Deserialize)]
        struct LegacyClaims16 {
            sub: String,
            ten: String,
            #[allow(dead_code)]
            lvl: i32,
            #[serde(default)]
            #[allow(dead_code)]
            cmp: Vec<String>,
            #[allow(dead_code)]
            scopes: Vec<String>,
            #[serde(default)]
            #[allow(dead_code)]
            rb: Option<Vec<String>>,
            #[allow(dead_code)]
            jti: String,
            #[allow(dead_code)]
            iat: i64,
            #[allow(dead_code)]
            exp: i64,
        }
        let mut legacy_validation = Validation::new(Algorithm::HS256);
        legacy_validation.leeway = LEEWAY_SECS;
        legacy_validation.set_required_spec_claims(&["exp"]);
        let legacy_decoded = jsonwebtoken::decode::<LegacyClaims16>(
            &listed_tok,
            &DecodingKey::from_secret(SECRET),
            &legacy_validation,
        )
        .unwrap()
        .claims;
        assert_eq!(legacy_decoded.sub, "reader");
        assert_eq!(legacy_decoded.ten, "north-library");

        assert!(
            unmet.is_empty(),
            "claim representation and verification checks failed:\n{}",
            unmet.join("\n")
        );
    }

    #[test]
    fn issue_with_mcp_sets_validates_normalizes_and_checks_permits() {
        // Absent and empty normalize to None, matching legacy issue bytes.
        let (_, legacy_c) = issue(
            SECRET,
            "reader",
            "north-library",
            0,
            vec![],
            vec![SCOPE_QUERY.into()],
            None,
            60,
            "tok-same".into(),
        )
        .unwrap();
        let (tok_empty, mut empty_c) = issue_with_mcp_sets(
            SECRET,
            "reader",
            "north-library",
            0,
            vec![],
            vec![SCOPE_QUERY.into()],
            None,
            Some(vec![]),
            60,
            "tok-same".into(),
        )
        .unwrap();
        assert_eq!(empty_c.mcp_sets, None);
        empty_c.iat = legacy_c.iat;
        empty_c.exp = legacy_c.exp;
        assert_eq!(
            serde_json::to_vec(&empty_c).unwrap(),
            serde_json::to_vec(&legacy_c).unwrap()
        );
        let ctx_empty: AccessCtx = verify(SECRET, &tok_empty).unwrap().into();
        assert!(ctx_empty.permits_mcp_set("research"));
        assert!(!ctx_empty.permits_mcp_set("support-desk"));

        // Reserved names are accepted at issue; naming sets without `mcp` scope is allowed.
        let (tok_res, c_res) = issue_with_mcp_sets(
            SECRET,
            "reader",
            "north-library",
            0,
            vec![],
            vec![SCOPE_QUERY.into()],
            None,
            Some(vec!["evidence".into(), "munarium-future".into()]),
            60,
            "tok-res".into(),
        )
        .unwrap();
        assert_eq!(
            c_res.mcp_sets.as_deref(),
            Some(&["evidence".to_string(), "munarium-future".to_string()][..])
        );
        let ctx_res: AccessCtx = verify(SECRET, &tok_res).unwrap().into();
        assert!(ctx_res.permits_mcp_set("evidence"));
        assert!(ctx_res.permits_mcp_set("munarium-future"));
        assert!(!ctx_res.permits_mcp_set("research"));

        // Reserved name classifier covers all seven fixed names and the munarium- prefix.
        for name in [
            "research",
            "memory",
            "analyst",
            "curation",
            "audit",
            "operator",
            "evidence",
            "munarium-next",
        ] {
            assert!(is_valid_mcp_set_name(name), "{name}");
            assert!(is_reserved_mcp_set_name(name), "{name}");
        }
        assert!(is_valid_mcp_set_name("support-desk"));
        assert!(!is_reserved_mcp_set_name("support-desk"));
        assert!(!is_reserved_mcp_set_name("munarium"));

        // 16 entries pass; 17 and duplicate and malformed names fail.
        let sixteen: Vec<String> = (1..=16).map(|i| format!("set-{i}")).collect();
        assert!(issue_with_mcp_sets(
            SECRET,
            "reader",
            "north-library",
            0,
            vec![],
            vec![SCOPE_MCP.into()],
            None,
            Some(sixteen.clone()),
            60,
            "tok-16".into(),
        )
        .is_ok());
        let mut seventeen = sixteen;
        seventeen.push("set-17".into());
        assert!(issue_with_mcp_sets(
            SECRET,
            "reader",
            "north-library",
            0,
            vec![],
            vec![SCOPE_MCP.into()],
            None,
            Some(seventeen),
            60,
            "tok-17".into(),
        )
        .is_err());
        assert!(issue_with_mcp_sets(
            SECRET,
            "reader",
            "north-library",
            0,
            vec![],
            vec![SCOPE_MCP.into()],
            None,
            Some(vec!["a".into(), "a".into()]),
            60,
            "tok-dup".into(),
        )
        .is_err());
        for bad in [
            "",
            "A",
            "1a",
            "-a",
            "a-",
            "a--b",
            "a_b",
            "a/b",
            "a".repeat(33).as_str(),
        ] {
            assert!(!is_valid_mcp_set_name(bad), "expected invalid: {bad}");
        }
    }

    /// ClearView A1/A4: the two additive scopes issue and verify like any
    /// other, and neither is implied by the static-token principal. `mcp` is
    /// transport entry only; `evidence_read` is a distinct value, so a
    /// `query` token never carries either.
    #[test]
    fn the_mcp_and_read_only_evidence_scopes_are_additive() {
        let (tok, c) = issue(
            SECRET,
            "u",
            "t",
            0,
            vec![],
            vec![
                SCOPE_MCP.into(),
                SCOPE_QUERY.into(),
                SCOPE_EVIDENCE_READ.into(),
            ],
            None,
            60,
            "j".into(),
        )
        .unwrap();
        let ctx: AccessCtx = verify(SECRET, &tok).unwrap().into();
        assert_eq!(c.scopes, ctx.scopes);
        assert!(ctx.has_scope(SCOPE_MCP) && ctx.has_scope(SCOPE_EVIDENCE_READ));
        assert!(!ctx.has_scope(SCOPE_EVIDENCE));
        let unrestricted = AccessCtx::unrestricted("op", "t");
        assert!(!unrestricted.has_scope(SCOPE_MCP));
        assert!(!unrestricted.has_scope(SCOPE_EVIDENCE_READ));
        assert!(issue(
            SECRET,
            "u",
            "t",
            0,
            vec![],
            vec!["evidence.read".into()],
            None,
            60,
            "j".into()
        )
        .is_err());
    }
}
