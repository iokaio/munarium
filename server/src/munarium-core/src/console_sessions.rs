// SPDX-License-Identifier: Apache-2.0
//! Sessions of the admin console. A store keeps a digest of each handle,
//! never the handle.

use crate::Result;
use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use uuid::Uuid;

/// Days after the absolute expiry until a session is removed.
pub const PRUNE_AFTER_DAYS: i64 = 7;

/// One stored session, as the sessions page shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub session_id: String,
    pub tenant_id: String,
    pub role: String,
    pub auth_kind: String,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub display_name: Option<String>,
    pub created_by: String,
    pub created_at: DateTime<Utc>,
    pub last_seen_at: DateTime<Utc>,
    pub idle_secs: i64,
    pub expires_at: DateTime<Utc>,
    pub revoked_at: Option<DateTime<Utc>>,
    pub revoked_reason: Option<String>,
    /// Whether the session would be honoured now, by this replica's settings
    /// and the fleet epoch.
    pub live: bool,
    /// Issued under an earlier console fleet epoch (or another environment),
    /// so it is never honoured again: the fleet was switched back to
    /// `legacy` since (PostgreSQL only).
    pub superseded: bool,
}

impl SessionRecord {
    /// Whether the session lasts at this moment: not revoked, before the
    /// recorded absolute expiry, within this replica's absolute lifetime, and
    /// used within the stricter idle bound. PostgreSQL applies the same rule,
    /// and the fleet epoch too.
    pub fn live_at(&self, now: DateTime<Utc>, limits: Limits) -> bool {
        self.revoked_at.is_none()
            && now < self.expires_at
            && now < self.created_at + Duration::seconds(limits.max)
            && now < self.last_seen_at + Duration::seconds(self.idle_secs.min(limits.idle))
    }
}

pub struct NewSession {
    pub handle_digest: String,
    pub session_id: String,
    pub tenant_id: String,
    pub role: String,
    /// `token`, `bootstrap`, `proxy` or `oidc`.
    pub auth_kind: &'static str,
    pub credential_digest: String,
    pub binding_secret: String,
    pub created_by: String,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub display_name: Option<String>,
    /// The verified claims of a direct sign-in, to map them again later.
    pub mapping_inputs: Option<serde_json::Value>,
}

/// An operator as the identity provider names them.
#[derive(Clone, Copy, Debug)]
pub struct Identity<'a> {
    pub tenant: &'a str,
    pub issuer: &'a str,
    pub subject: &'a str,
}

/// The idle and absolute bounds of this replica, in seconds. The stricter of
/// these and the recorded values applies.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub idle: i64,
    pub max: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionEnd {
    SignedOut,
    Revoked,
}

impl SessionEnd {
    pub fn reason(self) -> &'static str {
        match self {
            Self::SignedOut => "sign-out",
            Self::Revoked => "revoked",
        }
    }
}

/// A verified ID token can open a replacement session only by echoing this
/// nonce from a new authorization request. Token refresh cannot add it.
#[derive(Clone, Debug)]
pub struct Reentry {
    pub end: Option<SessionEnd>,
    pub nonce: String,
}

impl Reentry {
    pub fn matches(&self, nonce: Option<&str>) -> bool {
        nonce.is_some_and(|nonce| constant_time_eq(&self.nonce, nonce))
    }
}

pub fn new_reentry_nonce() -> String {
    format!("mcs-{}", Uuid::new_v4().simple())
}

pub fn is_reentry_nonce(nonce: &str) -> bool {
    nonce.strip_prefix("mcs-").is_some_and(|digits| {
        digits.len() == 32
            && digits
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    })
}

pub fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// How the operator of a new session signed in.
#[derive(Clone, Copy, Debug)]
pub enum Entry<'a> {
    Plain,
    /// With an ID token that a proxy forwards. A proxy can send an old one
    /// again, so the re-entry challenge applies. `nonce` is what it echoes.
    Forwarded {
        nonce: Option<&'a str>,
    },
}

#[derive(Debug)]
pub enum Created {
    Yes,
    /// The operator has to sign in again first. None if the nonce they sent
    /// was already used.
    Blocked(Option<Reentry>),
    /// This store or its fleet takes no such session now.
    Unavailable,
}

/// Who uses a handle.
#[derive(Clone, Copy, Debug)]
pub enum Bearer<'a> {
    /// A management token. The caller checks the credential.
    Token,
    /// A named operator. The session belongs to the identity, and `role` is
    /// what it has now.
    Operator {
        identity: Identity<'a>,
        role: &'a str,
        /// Signed in with the identity provider, without a proxy.
        direct: bool,
    },
}

/// A live session, before the caller has checked its credential.
#[derive(Clone, Debug)]
pub struct Found {
    pub session_id: String,
    pub tenant_id: String,
    pub role: String,
    pub credential_digest: String,
    pub binding_secret: String,
    pub bootstrap: bool,
}

/// The session to end.
#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    /// The holder signs out. The handle is secret, so it needs no tenant.
    Handle {
        digest: &'a str,
    },
    Session {
        tenant: &'a str,
        id: &'a str,
    },
}

#[async_trait]
pub trait ConsoleSessionStore: Send + Sync {
    /// What the next forwarded ID token of this operator has to echo, if a
    /// new sign-in is necessary.
    async fn reentry(&self, identity: Identity<'_>) -> Result<Option<Reentry>>;

    /// Store the session. Using up the nonce of a re-entry challenge is one
    /// step with the insert, so nobody can use it twice.
    async fn create(&self, new: NewSession, limits: Limits, entry: Entry<'_>) -> Result<Created>;

    /// The verified claims of a direct sign-in, while its session lasts.
    async fn mapping_inputs(&self, handle_digest: &str) -> Result<Option<serde_json::Value>>;

    /// The live session of this handle. `touch` restarts its idle time and
    /// records the operator's present role.
    async fn resolve(
        &self,
        handle_digest: &str,
        bearer: Bearer<'_>,
        limits: Limits,
        touch: bool,
    ) -> Result<Option<Found>>;

    /// End a session once, with the re-entry challenge of its operator.
    /// Returns the new nonce, or None if nothing was left to end.
    async fn end(&self, target: Target<'_>, end: SessionEnd) -> Result<Option<String>>;

    /// The sessions of one tenant, newest first.
    async fn list(&self, tenant: &str, limits: Limits, limit: i64) -> Result<Vec<SessionRecord>>;

    async fn get(
        &self,
        tenant: &str,
        session_id: &str,
        limits: Limits,
    ) -> Result<Option<SessionRecord>>;
}
