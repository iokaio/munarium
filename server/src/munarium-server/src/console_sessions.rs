// SPDX-License-Identifier: Apache-2.0
//! Revocable console sessions (ClearView U10 / LOGIN1).
//!
//! The design is `docs/design/console-sessions.md`. In short:
//!
//! - **Opt-in.** `MUNARIUM_CONSOLE_SESSIONS` defaults to `legacy`: the v1.4
//!   login, whose `__munarium_admin` cookie holds the static mgmt token. An
//!   operator switches a fleet to `enabled` only after every replica serving
//!   console traffic runs a build with this module (LOGIN1).
//! - **Opaque handle.** Under `enabled`, a successful console login creates a
//!   random handle. The browser cookie carries only the handle; the store
//!   keeps a SHA-256 digest of it, never the handle itself.
//! - **Shared store.** On the PostgreSQL store the session is a row in
//!   `console_sessions` (migration 0050), so every replica sharing the
//!   database honours sign-out, revocation and expiry from its next request.
//!   The memory store keeps sessions in process; it is single-replica by
//!   validation, so that is the whole fleet.
//! - **Bound to tenant and authority.** The row records the tenant, the role
//!   and a salted digest of the static credential that signed in. Every
//!   request re-resolves that credential against the replica's current
//!   configuration: a rotated or removed token, a changed tenant or a lost
//!   mgmt role ends the session.
//! - **Expiry.** Idle and absolute expiry are enforced on every request by
//!   the database clock (the process clock on the memory store), using the
//!   stricter of the values recorded at sign-in and the replica's settings.
//! - **CSRF and review plans.** Each session has its own random binding
//!   secret, stored server-side and never sent, from which the CSRF token and
//!   the U4 review plans are derived. They therefore validate on every
//!   replica and die with the session.
//!
//! - **Fleet mode and epoch.** On PostgreSQL a replica serves sessions only
//!   while its environment's console fleet mode is `enabled`
//!   (`replica_fleet.rs`, migration 0087), and honours a handle only at the
//!   fleet epoch it was issued under. Switching the fleet back to `legacy`
//!   increments the epoch, so a fleet enabled again refuses every older
//!   handle. `MUNARIUM_CONSOLE_SESSIONS=enabled` is a per-replica upper bound.
//!
//! Legacy mode never reads the session cookie, so a rolled-back replica
//! honours no handle; rows remain until their expiry and pruning.

use crate::dashboard::{Operator, SignInKind};
use crate::state::{AppState, TenantCtx};
use munarium_core::KernelError;
use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::Mutex;

type Result<T> = std::result::Result<T, KernelError>;

/// The v1.4 console cookie on plain HTTP (`Path=/admin`): the static mgmt
/// token itself.
pub const LEGACY_COOKIE: &str = "__munarium_admin";
/// The v1.4 console cookie whenever the console is served over HTTPS (or
/// `MUNARIUM_CONSOLE_COOKIE_SECURE=true`): `Secure`, `Path=/`, `__Host-`.
pub const SECURE_LEGACY_COOKIE: &str = "__Host-munarium_admin";
/// The session cookie on plain HTTP (`Path=/admin`).
pub const SESSION_COOKIE: &str = "__munarium_console";
/// The `Secure` session cookie: the `__Host-` prefix requires `Secure`,
/// `Path=/` and no `Domain`. Used whenever the console is served over HTTPS
/// (1.6.0: a TLS listener, or an `https://` `MUNARIUM_CONSOLE_PUBLIC_URL`),
/// and on a plaintext listener with `MUNARIUM_CONSOLE_COOKIE_SECURE=true`.
pub const SECURE_SESSION_COOKIE: &str = "__Host-munarium_console";

pub const DEFAULT_IDLE_SECS: u64 = 1_800;
pub const DEFAULT_MAX_SECS: u64 = 28_800;
const IDLE_RANGE: (u64, u64) = (60, 86_400);
const MAX_RANGE: (u64, u64) = (300, 604_800);
/// How long a row outlives its absolute expiry before pruning, so a
/// revocation or sign-out stays visible on the sessions page for a week.
pub const PRUNE_AFTER_DAYS: i64 = 7;
/// The sessions page shows at most this many rows, newest first.
pub const LIST_LIMIT: i64 = 100;

const HANDLE_PREFIX: &str = "mcs1_";

/// Which console login a replica serves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleLogin {
    /// v1.4: the cookie holds the static mgmt token. The default.
    Legacy,
    /// The cookie holds an opaque, revocable session handle.
    Sessions,
}

/// The validated console-login settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleSessionSettings {
    pub login: ConsoleLogin,
    /// `MUNARIUM_CONSOLE_SESSION_IDLE_SECS`.
    pub idle_secs: u64,
    /// `MUNARIUM_CONSOLE_SESSION_MAX_SECS`: absolute lifetime from sign-in.
    pub max_secs: u64,
    /// `Secure` plus the `__Host-` name, for every console cookie (the
    /// session handle and the v1.4 cookie alike). Always true when the
    /// console is served over HTTPS; otherwise
    /// `MUNARIUM_CONSOLE_COOKIE_SECURE`.
    pub secure_cookie: bool,
}

impl Default for ConsoleSessionSettings {
    fn default() -> Self {
        Self {
            login: ConsoleLogin::Legacy,
            idle_secs: DEFAULT_IDLE_SECS,
            max_secs: DEFAULT_MAX_SECS,
            secure_cookie: false,
        }
    }
}

impl ConsoleSessionSettings {
    /// The enabled settings with the defaults (tests).
    #[cfg(test)]
    pub fn enabled() -> Self {
        Self {
            login: ConsoleLogin::Sessions,
            ..Self::default()
        }
    }

    /// Reads the settings through `var` (the process environment in
    /// production). The cookie posture is read for every login, `legacy`
    /// (the default) included: the v1.4 cookie carries the mgmt token, so it
    /// is `Secure` whenever the console is served over HTTPS. Under `legacy`
    /// the session timing settings are not read.
    pub fn from_lookup(var: impl Fn(&str) -> Option<String>) -> std::result::Result<Self, String> {
        let get = |k: &str| {
            var(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let login = match get("MUNARIUM_CONSOLE_SESSIONS").as_deref() {
            None | Some("legacy") => ConsoleLogin::Legacy,
            Some("enabled") => ConsoleLogin::Sessions,
            Some(other) => {
                return Err(format!(
                    "MUNARIUM_CONSOLE_SESSIONS must be legacy or enabled, not {other:?}"
                ))
            }
        };
        let secure_cookie = cookie_posture(&var)?;
        if login == ConsoleLogin::Legacy {
            return Ok(Self {
                secure_cookie,
                ..Self::default()
            });
        }
        let secs = |key: &str, default: u64, (lo, hi): (u64, u64)| match get(key) {
            None => Ok(default),
            Some(v) => {
                let n: u64 = v.parse().map_err(|e| format!("{key}: {e}"))?;
                if n < lo || n > hi {
                    Err(format!(
                        "{key} must be between {lo} and {hi} seconds, not {n}"
                    ))
                } else {
                    Ok(n)
                }
            }
        };
        let idle_secs = secs(
            "MUNARIUM_CONSOLE_SESSION_IDLE_SECS",
            DEFAULT_IDLE_SECS,
            IDLE_RANGE,
        )?;
        let max_secs = secs(
            "MUNARIUM_CONSOLE_SESSION_MAX_SECS",
            DEFAULT_MAX_SECS,
            MAX_RANGE,
        )?;
        if idle_secs > max_secs {
            return Err(format!(
                "MUNARIUM_CONSOLE_SESSION_IDLE_SECS ({idle_secs}) must not exceed \
                 MUNARIUM_CONSOLE_SESSION_MAX_SECS ({max_secs})"
            ));
        }
        Ok(Self {
            login,
            idle_secs,
            max_secs,
            secure_cookie,
        })
    }

    pub fn from_env() -> std::result::Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    pub fn sessions(&self) -> bool {
        self.login == ConsoleLogin::Sessions
    }

    pub fn cookie_name(&self) -> &'static str {
        if self.secure_cookie {
            SECURE_SESSION_COOKIE
        } else {
            SESSION_COOKIE
        }
    }

    /// The attributes of every console cookie, the session handle and the
    /// v1.4 cookie alike: `HttpOnly; SameSite=Strict`, plus `Secure; Path=/`
    /// (which the `__Host-` name requires) when the console is served over
    /// HTTPS, or `Path=/admin` on a plaintext path.
    pub fn cookie_attributes(&self) -> &'static str {
        if self.secure_cookie {
            "HttpOnly; SameSite=Strict; Secure; Path=/"
        } else {
            "HttpOnly; SameSite=Strict; Path=/admin"
        }
    }

    /// `Set-Cookie` for a new handle: a browser-session cookie (no
    /// `Max-Age`); the server enforces expiry.
    pub fn set_cookie(&self, handle: &str) -> String {
        format!(
            "{}={handle}; {}",
            self.cookie_name(),
            self.cookie_attributes()
        )
    }

    /// `Set-Cookie` that removes the session cookie.
    pub fn clear_cookie(&self) -> String {
        format!(
            "{}=; Max-Age=0; {}",
            self.cookie_name(),
            self.cookie_attributes()
        )
    }

    /// The v1.4 cookie's name under this posture.
    pub fn legacy_cookie_name(&self) -> &'static str {
        if self.secure_cookie {
            SECURE_LEGACY_COOKIE
        } else {
            LEGACY_COOKIE
        }
    }

    /// `Set-Cookie` for the v1.4 login: the mgmt token, with the same
    /// attributes as a session cookie.
    pub fn set_legacy_cookie(&self, token: &str) -> String {
        format!(
            "{}={token}; {}",
            self.legacy_cookie_name(),
            self.cookie_attributes()
        )
    }

    /// `Set-Cookie` that removes the v1.4 cookie: at sign-out, and when a
    /// session login replaces it so the static token no longer sits in the
    /// browser.
    pub fn clear_legacy_cookie(&self) -> String {
        format!(
            "{}=; Max-Age=0; {}",
            self.legacy_cookie_name(),
            self.cookie_attributes()
        )
    }

    /// A one-line description for the health page.
    pub fn describe(&self) -> String {
        match self.login {
            ConsoleLogin::Legacy => {
                "legacy (v1.4 cookie holds the mgmt token; MUNARIUM_CONSOLE_SESSIONS=legacy)".into()
            }
            ConsoleLogin::Sessions => format!(
                "sessions (opaque handle; idle {} s, absolute {} s, cookie {}{})",
                self.idle_secs,
                self.max_secs,
                self.cookie_name(),
                if self.secure_cookie { ", Secure" } else { "" }
            ),
        }
    }
}

/// Whether `MUNARIUM_CONSOLE_COOKIE_SECURE` is set explicitly to a false
/// value, so that `main` can warn when the transport overrides it.
pub fn cookie_secure_setting_is_false(var: impl Fn(&str) -> Option<String>) -> bool {
    var("MUNARIUM_CONSOLE_COOKIE_SECURE")
        .map(|v| v.trim().to_ascii_lowercase())
        .is_some_and(|v| matches!(v.as_str(), "false" | "0" | "no"))
}

/// The cookie posture for every console login: `Secure` with the `__Host-`
/// name when the console is served over HTTPS (1.6.0: a TLS listener,
/// including the platform profile, or an `https://`
/// `MUNARIUM_CONSOLE_PUBLIC_URL`), and otherwise
/// `MUNARIUM_CONSOLE_COOKIE_SECURE`. It reads configuration only, never a
/// forwarded-scheme request header.
fn cookie_posture(var: &impl Fn(&str) -> Option<String>) -> std::result::Result<bool, String> {
    let configured = match var("MUNARIUM_CONSOLE_COOKIE_SECURE")
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty())
        .as_deref()
    {
        None | Some("false") | Some("0") | Some("no") => false,
        Some("true") | Some("1") | Some("yes") => true,
        Some(other) => {
            return Err(format!(
                "MUNARIUM_CONSOLE_COOKIE_SECURE must be true or false, not {other:?}"
            ))
        }
    };
    Ok(configured || crate::listener_tls::browser_path_secure(var)?)
}

/// One stored session, as the sessions page shows it. Never the handle.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SessionRecord {
    pub session_id: String,
    pub tenant_id: String,
    pub role: String,
    pub auth_kind: String,
    pub issuer: Option<String>,
    pub subject: Option<String>,
    pub display_name: Option<String>,
    pub created_by: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_seen_at: chrono::DateTime<chrono::Utc>,
    pub idle_secs: i64,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub revoked_at: Option<chrono::DateTime<chrono::Utc>>,
    pub revoked_reason: Option<String>,
    /// Whether the session would be honoured now, by this replica's settings
    /// and the fleet epoch.
    pub live: bool,
    /// Issued under an earlier console fleet epoch (or another environment),
    /// so it is never honoured again: the fleet was switched back to
    /// `legacy` since (PostgreSQL only).
    #[sqlx(skip)]
    pub superseded: bool,
}

/// A resolved, live session.
#[derive(Debug, Clone)]
pub struct LiveSession {
    pub session_id: String,
    pub tenant: TenantCtx,
    /// The per-session secret the CSRF token and review plans derive from.
    pub binding_secret: String,
    pub(crate) bootstrap: bool,
}

#[derive(Debug, Clone)]
struct MemSession {
    record: SessionRecord,
    credential_digest: String,
    binding_secret: String,
}

/// The session store of one replica: the settings, and — on the memory store
/// only — the sessions themselves.
#[derive(Debug, Default)]
pub struct ConsoleSessions {
    pub settings: ConsoleSessionSettings,
    pub(crate) proxy: Option<ProxySignIn>,
    pub(crate) sign_in: crate::sign_in_settings::SignIn,
    deployment: std::sync::OnceLock<(crate::listener_tls::Transport, bool)>,
    mem: Mutex<MemSessions>,
    /// Seconds added to the process clock (memory store only). Always zero
    /// outside tests; PostgreSQL uses the database clock.
    skew_secs: AtomicI64,
}

#[derive(Debug)]
pub(crate) struct ProxySignIn {
    pub(crate) direct: Option<crate::console_oidc::Direct>,
    pub(crate) verifier: crate::console_oidc::Verifier,
    pub(crate) mapping: crate::console_identity::IdentityMap,
    pub(crate) header: axum::http::HeaderName,
    pub(crate) token_sign_in: bool,
    pub(crate) sign_out_url: Option<reqwest::Url>,
}

#[derive(Debug, Default)]
struct MemSessions {
    sessions: HashMap<String, MemSession>,
    watermarks: HashMap<(String, String, String), ProxyReentry>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProxySessionEnd {
    SignedOut,
    Revoked,
}

impl ProxySessionEnd {
    fn reason(self) -> &'static str {
        match self {
            Self::SignedOut => "sign-out",
            Self::Revoked => "revoked",
        }
    }

    pub(crate) fn refusal_code(self) -> &'static str {
        match self {
            Self::SignedOut => "signed_out",
            Self::Revoked => "session_revoked",
        }
    }
}

pub(crate) enum SessionCreation {
    Created(String),
    Blocked(Option<ProxyReentry>),
    Unavailable,
}

impl SessionCreation {
    fn handle(self) -> Option<String> {
        match self {
            Self::Created(handle) => Some(handle),
            Self::Blocked(_) | Self::Unavailable => None,
        }
    }
}

type ProxyIdentity<'a> = (&'a str, &'a str, &'a str);
// The watermark read must see the commit of whoever last held the lock.
const SESSION_TRANSACTION: &str = "BEGIN ISOLATION LEVEL READ COMMITTED";

/// A verified ID token can open a replacement session only by echoing this
/// nonce from a new authorization request. Token refresh cannot add it.
#[derive(Clone, Debug)]
pub(crate) struct ProxyReentry {
    pub(crate) end: Option<ProxySessionEnd>,
    pub(crate) nonce: String,
    required: bool,
}

impl ProxyReentry {
    pub(crate) fn matches(&self, nonce: Option<&str>) -> bool {
        nonce.is_some_and(|nonce| constant_time_eq(&self.nonce, nonce))
    }

    pub(crate) fn refusal_code(&self) -> &'static str {
        self.end
            .map_or("session_required", ProxySessionEnd::refusal_code)
    }
}

fn new_reentry_nonce() -> String {
    format!("mcs-{}", uuid::Uuid::new_v4().simple())
}

pub(crate) fn is_reentry_nonce(nonce: &str) -> bool {
    nonce.strip_prefix("mcs-").is_some_and(|digits| {
        digits.len() == 32
            && digits
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    })
}

impl MemSessions {
    fn reentry(&mut self, (tenant, issuer, subject): ProxyIdentity<'_>) -> &mut ProxyReentry {
        // A restart forgets every explicit end. Require a new authorization
        // whenever a handle cannot be resolved, even for the first session.
        self.watermarks
            .entry((tenant.to_owned(), issuer.to_owned(), subject.to_owned()))
            .or_insert_with(|| ProxyReentry {
                end: None,
                nonce: new_reentry_nonce(),
                required: true,
            })
    }
}

async fn pg_reentry<'e>(
    executor: impl sqlx::PgExecutor<'e>,
    (tenant, issuer, subject): ProxyIdentity<'_>,
) -> Result<Option<ProxyReentry>> {
    sqlx::query_as::<_, (bool, String)>(
        "SELECT signed_out, reentry_nonce FROM console_proxy_session_watermarks
          WHERE tenant_id = $1 AND issuer = $2 AND subject = $3 AND reentry_pending",
    )
    .bind(tenant)
    .bind(issuer)
    .bind(subject)
    .fetch_optional(executor)
    .await
    .map(|found| {
        found.map(|(signed_out, nonce)| ProxyReentry {
            end: Some(if signed_out {
                ProxySessionEnd::SignedOut
            } else {
                ProxySessionEnd::Revoked
            }),
            nonce,
            required: true,
        })
    })
    .map_err(storage)
}

// Serialize proxy session creation with explicit session ends for this
// identity across replicas, including before its first watermark exists.
async fn lock_proxy_identity(
    conn: &mut sqlx::PgConnection,
    (tenant, issuer, subject): ProxyIdentity<'_>,
) -> Result<()> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(hashtextextended(
             jsonb_build_array('console_proxy_session', $1::text, $2::text, $3::text)::text, 0))",
    )
    .bind(tenant)
    .bind(issuer)
    .bind(subject)
    .execute(conn)
    .await
    .map_err(storage)?;
    Ok(())
}

pub(crate) async fn proxy_reentry(
    state: &AppState,
    tenant: &TenantCtx,
    operator: &Operator,
) -> Result<Option<ProxyReentry>> {
    let identity = (
        tenant.tenant_id.as_str(),
        operator.issuer.as_str(),
        operator.subject.as_str(),
    );
    match state.pg_pool() {
        Some(pool) => pg_reentry(pool, identity).await,
        None => {
            let mut mem = state.console.lock();
            let reentry = mem.reentry(identity);
            Ok(reentry.required.then(|| reentry.clone()))
        }
    }
}

fn sha256_hex(s: &str) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(s.as_bytes()))
}

pub(crate) fn random_hex64() -> String {
    // Two v4 UUIDs: 244 bits from the OS CSPRNG, like the boot secret.
    format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
}

/// A new, random handle.
fn new_handle() -> String {
    format!("{HANDLE_PREFIX}{}", random_hex64())
}

/// Whether `handle` has the shape this build issues. Anything else is
/// refused without a store lookup.
pub fn well_formed(handle: &str) -> bool {
    handle.strip_prefix(HANDLE_PREFIX).is_some_and(|h| {
        h.len() == 64
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

/// What the store keeps instead of the handle.
pub fn handle_digest(handle: &str) -> String {
    sha256_hex(&format!("munarium-console-handle:{handle}"))
}

/// The marker a disabled-auth login is bound to (there is no credential).
const DISABLED_CREDENTIAL: &str = "\u{0}auth-mode:disabled";

/// The credential a session is bound to, salted with its session id so the
/// stored value is useless for any other session.
fn credential_digest(session_id: &str, credential: &str) -> String {
    sha256_hex(&format!(
        "munarium-console-credential:{}:{session_id}:{credential}",
        session_id.len()
    ))
}

pub(crate) fn constant_time_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

/// The replica's own idle and absolute bounds that liveness applies on top
/// of each row's recorded values, in seconds.
///
/// Under `enabled` they are this replica's settings, so the stricter of the
/// recorded and configured values wins. Under `legacy` the replica serves no
/// session and has no settings of its own (they are not even read), so it
/// judges each row by its recorded values alone: the widest values any
/// replica can record ([`IDLE_RANGE`] and [`MAX_RANGE`] maxima, which every
/// recorded value is within) impose no further bound. A rolled-back replica
/// therefore lists as live every session a re-enabled fleet could still
/// honour, and so prompts its revocation, rather than labelling it by the
/// defaults.
fn liveness_bounds(s: &ConsoleSessionSettings) -> (i64, i64) {
    if s.sessions() {
        (s.idle_secs as i64, s.max_secs as i64)
    } else {
        (IDLE_RANGE.1 as i64, MAX_RANGE.1 as i64)
    }
}

/// The memory store's liveness rule — the same predicate the PostgreSQL
/// query applies: not revoked, before the recorded absolute expiry, within
/// this replica's absolute lifetime, and used within the stricter idle bound
/// ([`liveness_bounds`]).
fn live_at(
    r: &SessionRecord,
    now: chrono::DateTime<chrono::Utc>,
    s: &ConsoleSessionSettings,
) -> bool {
    let secs = chrono::Duration::seconds;
    let (idle_bound, max_bound) = liveness_bounds(s);
    let idle = r.idle_secs.min(idle_bound);
    r.revoked_at.is_none()
        && now < r.expires_at
        && now < r.created_at + secs(max_bound)
        && now < r.last_seen_at + secs(idle)
}

const PG_RECORD_COLUMNS: &str = "session_id, tenant_id, role, created_by, created_at, \
     last_seen_at, idle_secs, expires_at, revoked_at, revoked_reason, \
     CASE WHEN bootstrap THEN 'bootstrap' WHEN EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id = console_sessions.session_id) THEN 'oidc' ELSE auth_kind END AS auth_kind, issuer, subject, display_name";

/// The PostgreSQL liveness predicate (`$2` idle seconds, `$3` absolute
/// seconds of this replica). Kept identical to [`live_at`]; the fleet epoch
/// is checked separately ([`pg_current_epoch`]).
const PG_LIVE: &str = "revoked_at IS NULL \
     AND now() < expires_at \
     AND now() < created_at + make_interval(secs => $3::double precision) \
     AND now() < last_seen_at + make_interval(secs => LEAST(idle_secs, $2)::double precision)";

/// Whether a row was issued under its environment's current fleet epoch
/// (`$n` is this replica's environment). With `enabled_only`, the fleet must
/// also be `enabled` now: the rule for honouring a handle. Rows written
/// before migration 0087 have NULLs and never match.
fn pg_current_epoch(n: usize, enabled_only: bool) -> String {
    format!(
        "COALESCE(fleet_environment = ${n} AND fleet_epoch = (
             SELECT f.epoch FROM console_fleet_mode f
              WHERE f.environment_id = ${n}{}), false)",
        if enabled_only {
            " AND f.mode = 'enabled'"
        } else {
            ""
        }
    )
}

#[derive(sqlx::FromRow)]
struct PgRecord {
    #[sqlx(flatten)]
    record: SessionRecord,
    current: bool,
}

fn from_pg(mut r: PgRecord) -> SessionRecord {
    r.record.superseded = !r.current;
    r.record
}

fn storage(e: sqlx::Error) -> KernelError {
    KernelError::Storage(e.to_string())
}

impl ConsoleSessions {
    pub(crate) fn configure_deployment(
        &self,
        transport: crate::listener_tls::Transport,
        bootstrap: bool,
    ) -> std::result::Result<(), &'static str> {
        self.deployment
            .set((transport, bootstrap))
            .map_err(|_| "console deployment was already configured")
    }

    pub(crate) fn transport(&self) -> Option<&crate::listener_tls::Transport> {
        self.deployment.get().map(|(transport, _)| transport)
    }

    pub(crate) fn bootstrap_enabled(&self) -> bool {
        self.deployment.get().is_some_and(|(_, enabled)| *enabled)
    }

    pub fn new(settings: ConsoleSessionSettings) -> Self {
        Self {
            settings,
            ..Self::default()
        }
    }

    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::Utc::now() + chrono::Duration::seconds(self.skew_secs.load(Ordering::Relaxed))
    }

    /// Moves the memory store's clock (tests only).
    #[cfg(test)]
    pub fn advance_clock(&self, secs: i64) {
        self.skew_secs.fetch_add(secs, Ordering::Relaxed);
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, MemSessions> {
        self.mem.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn idle(&self) -> i64 {
        self.settings.idle_secs as i64
    }

    fn max(&self) -> i64 {
        self.settings.max_secs as i64
    }

    /// The `$2` and `$3` bounds of [`PG_LIVE`] ([`liveness_bounds`]).
    pub(crate) fn bounds(&self) -> (i64, i64) {
        liveness_bounds(&self.settings)
    }
}

/// Starts a session for a credential that has just authenticated as `ctx`
/// (mgmt, or the disabled-auth pseudo-principal). Returns the handle for the
/// cookie, or `None` when the console fleet mode is not `enabled` at the
/// moment of the insert (it was switched back meanwhile). The row records the
/// environment and fleet epoch it is issued under. Also prunes rows a week
/// past their absolute expiry.
pub async fn create(state: &AppState, ctx: &TenantCtx, credential: &str) -> Result<Option<String>> {
    create_bound(
        state,
        ctx,
        credential,
        SignInKind::Token,
        None,
        None,
        new_session_id(),
    )
    .await
    .map(SessionCreation::handle)
}

pub(crate) async fn create_bootstrap(
    state: &AppState,
    ctx: &TenantCtx,
    hash: &str,
) -> Result<Option<String>> {
    create_bound(
        state,
        ctx,
        hash,
        SignInKind::Bootstrap,
        None,
        None,
        new_session_id(),
    )
    .await
    .map(SessionCreation::handle)
}

pub(crate) fn new_session_id() -> String {
    format!("cs-{}", uuid::Uuid::new_v4().simple())
}

pub(crate) async fn create_proxy(
    state: &AppState,
    ctx: &TenantCtx,
    operator: &Operator,
    nonce: Option<&str>,
    session_id: String,
) -> Result<SessionCreation> {
    create_bound(
        state,
        ctx,
        "",
        SignInKind::Proxy,
        Some((operator, nonce)),
        None,
        session_id,
    )
    .await
}

pub(crate) async fn create_direct(
    state: &AppState,
    ctx: &TenantCtx,
    operator: &Operator,
    identity: serde_json::Value,
    session_id: String,
) -> Result<SessionCreation> {
    if state.pg_pool().is_none() {
        return Ok(SessionCreation::Unavailable);
    }
    create_bound(
        state,
        ctx,
        "",
        SignInKind::Oidc,
        Some((operator, None)),
        Some(identity),
        session_id,
    )
    .await
}

async fn create_bound(
    state: &AppState,
    ctx: &TenantCtx,
    credential: &str,
    kind: SignInKind,
    proxy: Option<(&Operator, Option<&str>)>,
    oidc: Option<serde_json::Value>,
    session_id: String,
) -> Result<SessionCreation> {
    let sessions = &state.console;
    let handle = new_handle();
    let bound = if ctx.disabled_mode {
        DISABLED_CREDENTIAL
    } else {
        credential
    };
    let credential_digest = if proxy.is_some() {
        String::new()
    } else {
        credential_digest(&session_id, bound)
    };
    let auth_kind = kind.as_str();
    let operator = proxy.map(|(operator, _)| operator);
    let issuer = operator.map(|o| o.issuer.as_str());
    let subject = operator.map(|o| o.subject.as_str());
    let display_name = operator.map(|o| o.display.as_str());
    let binding_secret = random_hex64();
    let created_by = state.config.instance_id.clone();
    // Only the forwarded-token path requires the proxy's re-entry challenge.
    // A direct callback has already redeemed a fresh browser-bound nonce.
    let proxy_check = proxy.filter(|_| oidc.is_none()).map(|(o, nonce)| {
        (
            (
                ctx.tenant_id.as_str(),
                o.issuer.as_str(),
                o.subject.as_str(),
            ),
            nonce,
        )
    });
    match state.pg_pool() {
        Some(pool) => {
            sqlx::query(
                "DELETE FROM console_sessions
                  WHERE expires_at < now() - make_interval(days => $1::int)",
            )
            .bind(PRUNE_AFTER_DAYS as i32)
            .execute(pool)
            .await
            .map_err(storage)?;
            let mut tx = pool
                .begin_with(SESSION_TRANSACTION)
                .await
                .map_err(storage)?;
            if let Some((identity, nonce)) = proxy_check {
                lock_proxy_identity(&mut tx, identity).await?;
                if let Some(reentry) = pg_reentry(&mut *tx, identity).await? {
                    if !reentry.matches(nonce) {
                        return Ok(SessionCreation::Blocked(Some(reentry)));
                    }
                    // Rotate in the same transaction as the insert, so a
                    // concurrent request cannot redeem the same nonce.
                    sqlx::query(
                        "UPDATE console_proxy_session_watermarks
                            SET reentry_nonce = $4, reentry_pending = FALSE
                          WHERE tenant_id = $1 AND issuer = $2 AND subject = $3",
                    )
                    .bind(identity.0)
                    .bind(identity.1)
                    .bind(identity.2)
                    .bind(new_reentry_nonce())
                    .execute(&mut *tx)
                    .await
                    .map_err(storage)?;
                } else if nonce.is_some_and(is_reentry_nonce) {
                    return Ok(SessionCreation::Blocked(None));
                }
            }
            let inserted = sqlx::query(
                "INSERT INTO console_sessions
                   (handle_digest, session_id, tenant_id, role, credential_digest,
                    binding_secret, created_by, idle_secs, expires_at,
                    fleet_environment, fleet_epoch, auth_kind, issuer, subject, display_name, bootstrap)
                 SELECT $1, $2, $3, $4, $5, $6, $7, $8::bigint,
                        now() + make_interval(secs => $9::double precision),
                        f.environment_id, f.epoch, $11, $12, $13, $14, $15
                   FROM console_fleet_mode f
                  WHERE f.environment_id = $10 AND f.mode = 'enabled'",
            )
            .bind(handle_digest(&handle))
            .bind(&session_id)
            .bind(&ctx.tenant_id)
            .bind(ctx.role.as_str())
            .bind(&credential_digest)
            .bind(&binding_secret)
            .bind(&created_by)
            .bind(sessions.idle())
            .bind(sessions.max())
            .bind(state.fleet.environment())
            .bind(match kind {
                SignInKind::Bootstrap => "token",
                SignInKind::Oidc => "proxy",
                _ => auth_kind,
            })
            .bind(issuer)
            .bind(subject)
            .bind(display_name)
            .bind((kind == SignInKind::Bootstrap).then_some(true))
            .execute(&mut *tx)
            .await
            .map_err(storage)?;
            if inserted.rows_affected() != 1 {
                return Ok(SessionCreation::Unavailable);
            }
            if let Some(inputs) = oidc {
                sqlx::query(
                    "INSERT INTO console_oidc_identities (session_id, mapping_inputs) VALUES ($1, $2)",
                )
                .bind(&session_id)
                .bind(inputs)
                .execute(&mut *tx)
                .await
                .map_err(storage)?;
            }
            tx.commit().await.map_err(storage)?;
        }
        None => {
            let now = sessions.now();
            let mut mem = sessions.lock();
            if let Some((identity, nonce)) = proxy_check {
                let reentry = mem.reentry(identity);
                if reentry.required {
                    if !reentry.matches(nonce) {
                        return Ok(SessionCreation::Blocked(Some(reentry.clone())));
                    }
                    *reentry = ProxyReentry {
                        end: None,
                        nonce: new_reentry_nonce(),
                        required: false,
                    };
                } else if nonce.is_some_and(is_reentry_nonce) {
                    return Ok(SessionCreation::Blocked(None));
                }
            }
            mem.sessions.retain(|_, s| {
                s.record.expires_at + chrono::Duration::days(PRUNE_AFTER_DAYS) >= now
            });
            mem.sessions.insert(
                handle_digest(&handle),
                MemSession {
                    record: SessionRecord {
                        session_id,
                        tenant_id: ctx.tenant_id.clone(),
                        role: ctx.role.as_str().to_owned(),
                        auth_kind: auth_kind.to_owned(),
                        issuer: issuer.map(str::to_owned),
                        subject: subject.map(str::to_owned),
                        display_name: display_name.map(str::to_owned),
                        created_by,
                        created_at: now,
                        last_seen_at: now,
                        idle_secs: sessions.idle(),
                        expires_at: now + chrono::Duration::seconds(sessions.max()),
                        revoked_at: None,
                        revoked_reason: None,
                        live: true,
                        superseded: false,
                    },
                    credential_digest,
                    binding_secret,
                },
            );
        }
    }
    Ok(SessionCreation::Created(handle))
}

/// The authority a session's credential has on this replica NOW: the static
/// token whose salted digest matches, resolved through the same
/// `authenticate` every request uses.
fn current_authority(state: &AppState, session_id: &str, digest: &str) -> Option<TenantCtx> {
    match &state.config.auth {
        crate::config::AuthMode::Disabled => {
            constant_time_eq(&credential_digest(session_id, DISABLED_CREDENTIAL), digest)
                .then(|| state.authenticate(None).ok())
                .flatten()
        }
        crate::config::AuthMode::Static(tokens) => tokens
            .iter()
            .find(|(t, _, _)| constant_time_eq(&credential_digest(session_id, t), digest))
            .and_then(|(t, _, _)| state.authenticate(Some(t)).ok()),
    }
}

/// Whether a request counts as the operator's use of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Use {
    /// An operator's request: it restarts the idle clock.
    Active,
    /// A page reloading itself (the build-job page's meta refresh): liveness
    /// is checked exactly as for [`Use::Active`], but the idle clock is not
    /// restarted, so an unattended page cannot keep a session alive.
    Passive,
}

/// Resolves a cookie handle to a live session, recording an
/// [`Use::Active`] use (idle expiry counts from the last such request).
/// `None` for anything that is not a live session this replica's
/// configuration still authorizes: a malformed, unknown, tampered,
/// signed-out, revoked or expired handle, or a credential that no longer
/// resolves to the same tenant and role with mgmt authority.
pub async fn resolve(state: &AppState, handle: &str, using: Use) -> Result<Option<LiveSession>> {
    resolve_bound(state, handle, using, None).await
}

/// Reapply the live identity map. The bound-session predicate then checks
/// that the new grant matches the original tenant, role and operator.
pub(crate) async fn resolve_direct(
    state: &AppState,
    auth: &ProxySignIn,
    handle: &str,
    using: Use,
) -> std::result::Result<Option<(LiveSession, Operator)>, &'static str> {
    if !well_formed(handle) {
        return Ok(None);
    }
    let pool = state.pg_pool().ok_or("session_unavailable")?;
    let identity: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT mapping_inputs FROM console_sessions JOIN console_oidc_identities USING (session_id)
          WHERE handle_digest = $1 AND revoked_at IS NULL AND expires_at > now()",
    )
    .bind(handle_digest(handle))
    .fetch_optional(pool)
    .await
    .map_err(|_| "session_unavailable")?;
    let Some(identity) = identity else {
        return Ok(None);
    };
    if identity["aud"] != auth.verifier.audience || identity["iss"] != auth.verifier.issuer {
        return Err("wrong_registration");
    }
    let claims = serde_json::from_value(identity).map_err(|_| "session_unavailable")?;
    let (tenant, mut operator) = crate::sign_in_settings::resolve(state, auth, &claims)
        .await
        .map_err(|e| e.code())?;
    operator.sign_in = SignInKind::Oidc;
    let live = resolve_proxy(state, handle, using, &tenant, &operator)
        .await
        .map_err(|_| "session_unavailable")?;
    Ok(live.map(|live| (live, operator)))
}

pub(crate) async fn resolve_proxy(
    state: &AppState,
    handle: &str,
    using: Use,
    tenant: &TenantCtx,
    operator: &Operator,
) -> Result<Option<LiveSession>> {
    resolve_bound(state, handle, using, Some((tenant, operator))).await
}

async fn resolve_bound(
    state: &AppState,
    handle: &str,
    using: Use,
    proxy: Option<(&TenantCtx, &Operator)>,
) -> Result<Option<LiveSession>> {
    if !well_formed(handle) {
        return Ok(None);
    }
    let sessions = &state.console;
    let digest = handle_digest(handle);
    let touch = using == Use::Active;
    let expected = if proxy.is_some() { "proxy" } else { "token" };
    // A named session binds the identity, not a snapshot of its permissions.
    // Reject inconsistent callers and malformed stored roles. Token sessions
    // still require an exact credential and role match below.
    if proxy.is_some_and(|(ctx, op)| ctx.role != op.role.server_role()) {
        return Ok(None);
    }
    let identity = proxy.map(|(ctx, op)| {
        (
            ctx.tenant_id.as_str(),
            ctx.role,
            op.issuer.as_str(),
            op.subject.as_str(),
        )
    });
    let predicate = format!(
        "handle_digest = $1 AND {PG_LIVE} AND {} AND auth_kind = $5
         AND EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id = console_sessions.session_id) = $10
         AND ($5 = 'token' OR (tenant_id = $6 AND role IN ('view', 'mgmt')
              AND $7::text IN ('view', 'mgmt') AND issuer = $8 AND subject = $9))",
        pg_current_epoch(4, true)
    );
    let found: Option<(String, String, String, String, String, bool)> = match state.pg_pool() {
        Some(pool) => sqlx::query_as(&if touch {
            format!(
                "UPDATE console_sessions SET last_seen_at = now(), role = COALESCE($7, role)
                  WHERE {predicate}
              RETURNING session_id, tenant_id, role, credential_digest, binding_secret, COALESCE(bootstrap, false)"
            )
        } else {
            format!(
                "SELECT session_id, tenant_id, role, credential_digest, binding_secret, COALESCE(bootstrap, false)
                   FROM console_sessions WHERE {predicate}"
            )
        })
        .bind(&digest)
        .bind(sessions.idle())
        .bind(sessions.max())
        .bind(state.fleet.environment())
        .bind(expected)
        .bind(identity.map(|i| i.0))
        .bind(identity.map(|i| i.1.as_str()))
        .bind(identity.map(|i| i.2))
        .bind(identity.map(|i| i.3))
        .bind(proxy.is_some_and(|(_, o)| o.sign_in == SignInKind::Oidc))
        .fetch_optional(pool)
        .await
        .map_err(storage)?,
        None => {
            let now = sessions.now();
            let mut mem = sessions.lock();
            match mem.sessions.get_mut(&digest) {
                Some(s)
                    if live_at(&s.record, now, &sessions.settings)
                        && s.record.auth_kind == expected
                        && identity.is_none_or(|(tenant, _, issuer, subject)| {
                            s.record.tenant_id == tenant
                                && matches!(s.record.role.as_str(), "view" | "mgmt")
                                && s.record.issuer.as_deref() == Some(issuer)
                                && s.record.subject.as_deref() == Some(subject)
                        }) =>
                {
                    if touch {
                        s.record.last_seen_at = now;
                        if let Some((_, role, _, _)) = identity {
                            s.record.role = role.as_str().to_owned();
                        }
                    }
                    Some((
                        s.record.session_id.clone(),
                        s.record.tenant_id.clone(),
                        s.record.role.clone(),
                        s.credential_digest.clone(),
                        s.binding_secret.clone(),
                        false,
                    ))
                }
                _ => None,
            }
        }
    };
    let Some((session_id, tenant_id, role, credential, binding_secret, bootstrap)) = found else {
        return Ok(None);
    };
    if let Some((tenant, _)) = proxy {
        return Ok(Some(LiveSession {
            session_id,
            tenant: tenant.clone(),
            binding_secret,
            bootstrap: false,
        }));
    }
    let current = if bootstrap {
        crate::console_bootstrap::active_hash(state)
            .await?
            .filter(|hash| constant_time_eq(&credential_digest(&session_id, hash), &credential))
            .map(|_| crate::console_bootstrap::tenant())
    } else {
        current_authority(state, &session_id, &credential)
    };
    let Some(tenant) = current else {
        return Ok(None);
    };
    let authorized = tenant.tenant_id == tenant_id
        && crate::config::ServerRole::parse_persisted(&role) == Some(tenant.role)
        && (tenant.role == crate::config::ServerRole::Mgmt || tenant.disabled_mode);
    Ok(authorized.then_some(LiveSession {
        session_id,
        tenant,
        binding_secret,
        bootstrap,
    }))
}

/// Sign-out: revokes the session behind `handle` on every replica. Returns
/// the re-entry nonce when a row changed. Token sessions do not use it.
pub async fn sign_out(state: &AppState, handle: &str) -> Result<Option<String>> {
    if !well_formed(handle) {
        return Ok(None);
    }
    end_session(
        state,
        None,
        &handle_digest(handle),
        ProxySessionEnd::SignedOut,
    )
    .await
}

/// A tenant scopes revocation by public session id; sign-out uses the
/// authenticated cookie's digest. The session and watermark change together.
async fn end_session(
    state: &AppState,
    tenant: Option<&str>,
    key: &str,
    end: ProxySessionEnd,
) -> Result<Option<String>> {
    let nonce = new_reentry_nonce();
    match state.pg_pool() {
        Some(pool) => {
            let mut tx = pool
                .begin_with(SESSION_TRANSACTION)
                .await
                .map_err(storage)?;
            let changed = end_in(&mut tx, tenant, key, end, &nonce).await?;
            tx.commit().await.map_err(storage)?;
            Ok(changed.then_some(nonce))
        }
        None => {
            let mut mem = state.console.lock();
            let now = state.console.now();
            let session = match tenant {
                Some(tenant) => mem
                    .sessions
                    .values_mut()
                    .find(|s| s.record.tenant_id == tenant && s.record.session_id == key),
                None => mem.sessions.get_mut(key),
            };
            let Some(record) = session
                .map(|s| &mut s.record)
                .filter(|r| r.revoked_at.is_none())
            else {
                return Ok(None);
            };
            record.revoked_at = Some(now);
            record.revoked_reason = Some(end.reason().into());
            if let (Some(issuer), Some(subject)) = (&record.issuer, &record.subject) {
                let key = (record.tenant_id.clone(), issuer.clone(), subject.clone());
                mem.watermarks.insert(
                    key,
                    ProxyReentry {
                        end: Some(end),
                        nonce: nonce.clone(),
                        required: true,
                    },
                );
            }
            Ok(Some(nonce))
        }
    }
}

pub(crate) async fn revoke_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: &str,
    key: &str,
) -> Result<bool> {
    end_in(
        tx,
        Some(tenant),
        key,
        ProxySessionEnd::Revoked,
        &new_reentry_nonce(),
    )
    .await
}

async fn end_in(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    tenant: Option<&str>,
    key: &str,
    end: ProxySessionEnd,
    nonce: &str,
) -> Result<bool> {
    let target = if tenant.is_some() {
        "session_id = $1 AND tenant_id = $2"
    } else {
        "handle_digest = $1 AND $2::text IS NULL"
    };
    let identity: Option<(String, String, String)> = sqlx::query_as(&format!(
                "SELECT tenant_id, issuer, subject FROM console_sessions
                  WHERE {target} AND revoked_at IS NULL AND auth_kind = 'proxy'
                    AND NOT EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id = console_sessions.session_id)"
            ))
            .bind(key)
            .bind(tenant)
            .fetch_optional(&mut **tx)
            .await
            .map_err(storage)?;
    if let Some((tenant, issuer, subject)) = &identity {
        lock_proxy_identity(tx, (tenant, issuer, subject)).await?;
    }
    let changed: bool = sqlx::query_scalar(&format!(
                "WITH ended AS (
                     UPDATE console_sessions
                        SET revoked_at = clock_timestamp(), revoked_reason = $3
                      WHERE {target} AND revoked_at IS NULL
                      RETURNING tenant_id, issuer, subject, revoked_at, auth_kind, session_id
                 ), watermark AS (
                     INSERT INTO console_proxy_session_watermarks
                         (tenant_id, issuer, subject, ended_at, signed_out, reentry_nonce)
                     SELECT tenant_id, issuer, subject, revoked_at, $3 = 'sign-out', $4
                       FROM ended WHERE auth_kind = 'proxy'
                         AND NOT EXISTS (SELECT FROM console_oidc_identities i WHERE i.session_id = ended.session_id)
                     ON CONFLICT (tenant_id, issuer, subject) DO UPDATE
                         SET ended_at = EXCLUDED.ended_at, signed_out = EXCLUDED.signed_out,
                             reentry_nonce = EXCLUDED.reentry_nonce, reentry_pending = TRUE
                 )
                 SELECT EXISTS (SELECT FROM ended)"
            ))
            .bind(key)
            .bind(tenant)
            .bind(end.reason())
            .bind(nonce)
            .fetch_one(&mut **tx)
            .await
            .map_err(storage)?;
    Ok(changed)
}

/// The tenant's sessions, newest first, at most [`LIST_LIMIT`].
pub async fn list(state: &AppState, tenant: &str) -> Result<Vec<SessionRecord>> {
    let sessions = &state.console;
    match state.pg_pool() {
        Some(pool) => {
            let current = pg_current_epoch(5, false);
            let rows: Vec<PgRecord> = sqlx::query_as(&format!(
                "SELECT {PG_RECORD_COLUMNS}, ({PG_LIVE} AND {current}) AS live, {current} AS current
                   FROM console_sessions WHERE tenant_id = $1
                  ORDER BY created_at DESC, session_id DESC LIMIT $4"
            ))
            .bind(tenant)
            .bind(sessions.bounds().0)
            .bind(sessions.bounds().1)
            .bind(LIST_LIMIT)
            .bind(state.fleet.environment())
            .fetch_all(pool)
            .await
            .map_err(storage)?;
            let mut rows: Vec<_> = rows.into_iter().map(from_pg).collect();
            if rows
                .iter()
                .any(|row| row.live && row.auth_kind == "bootstrap")
                && crate::console_bootstrap::active_hash(state)
                    .await?
                    .is_none()
            {
                for row in rows.iter_mut().filter(|row| row.auth_kind == "bootstrap") {
                    row.live = false;
                }
            }
            Ok(rows)
        }
        None => {
            let now = sessions.now();
            let mut out: Vec<SessionRecord> = sessions
                .lock()
                .sessions
                .values()
                .filter(|s| s.record.tenant_id == tenant)
                .map(|s| SessionRecord {
                    live: live_at(&s.record, now, &sessions.settings),
                    ..s.record.clone()
                })
                .collect();
            out.sort_by(|a, b| (b.created_at, &b.session_id).cmp(&(a.created_at, &a.session_id)));
            out.truncate(LIST_LIMIT as usize);
            Ok(out)
        }
    }
}

/// One of the tenant's sessions by its public id.
pub async fn get(state: &AppState, tenant: &str, session_id: &str) -> Result<SessionRecord> {
    let sessions = &state.console;
    let not_found = || KernelError::NotFound {
        kind: "console session",
        id: session_id.to_string(),
    };
    match state.pg_pool() {
        Some(pool) => {
            let current = pg_current_epoch(5, false);
            let row: Option<PgRecord> = sqlx::query_as(&format!(
                "SELECT {PG_RECORD_COLUMNS}, ({PG_LIVE} AND {current}) AS live, {current} AS current
                   FROM console_sessions WHERE tenant_id = $1 AND session_id = $4"
            ))
            .bind(tenant)
            .bind(sessions.bounds().0)
            .bind(sessions.bounds().1)
            .bind(session_id)
            .bind(state.fleet.environment())
            .fetch_optional(pool)
            .await
            .map_err(storage)?;
            row.map(from_pg).ok_or_else(not_found)
        }
        None => {
            let now = sessions.now();
            sessions
                .lock()
                .sessions
                .values()
                .find(|s| s.record.tenant_id == tenant && s.record.session_id == session_id)
                .map(|s| SessionRecord {
                    live: live_at(&s.record, now, &sessions.settings),
                    ..s.record.clone()
                })
                .ok_or_else(not_found)
        }
    }
}

/// Revokes one of the tenant's sessions if it is not revoked yet. The write
/// is conditional, so a duplicate or racing revocation acts at most once.
pub async fn revoke_if_unrevoked(state: &AppState, tenant: &str, session_id: &str) -> Result<bool> {
    end_session(state, Some(tenant), session_id, ProxySessionEnd::Revoked)
        .await
        .map(|nonce| nonce.is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn proxy_reentry_is_scoped_to_tenant_issuer_and_subject() {
        let mut mem = MemSessions::default();
        let nonce = new_reentry_nonce();
        mem.watermarks.insert(
            ("a".into(), "issuer".into(), "subject".into()),
            ProxyReentry {
                end: Some(ProxySessionEnd::Revoked),
                nonce: nonce.clone(),
                required: true,
            },
        );
        let reentry = mem.reentry(("a", "issuer", "subject"));
        assert!(reentry.matches(Some(&nonce)));
        assert!(!reentry.matches(None));
        assert!(!reentry.matches(Some(&new_reentry_nonce())));
        for different in [
            ("b", "issuer", "subject"),
            ("a", "other", "subject"),
            ("a", "issuer", "other"),
        ] {
            let reentry = mem.reentry(different);
            assert!(reentry.end.is_none());
            assert!(!reentry.matches(Some(&nonce)));
        }
    }
    fn lookup<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |k| {
            pairs
                .iter()
                .find(|(key, _)| *key == k)
                .map(|(_, v)| v.to_string())
        }
    }

    #[test]
    fn the_default_is_the_v1_4_login_and_ignores_the_session_timing() {
        assert_eq!(
            ConsoleSessionSettings::from_lookup(lookup(&[("MUNARIUM_TLS", "disabled")])).unwrap(),
            ConsoleSessionSettings::default()
        );
        assert_eq!(
            ConsoleSessionSettings::default().login,
            ConsoleLogin::Legacy
        );
        // Under legacy the session timing is not read, so it cannot fail.
        let s = ConsoleSessionSettings::from_lookup(lookup(&[
            ("MUNARIUM_CONSOLE_SESSIONS", "legacy"),
            ("MUNARIUM_CONSOLE_SESSION_IDLE_SECS", "nonsense"),
        ]))
        .unwrap();
        assert!(!s.sessions());
        // The cookie posture is read for every login.
        assert!(ConsoleSessionSettings::from_lookup(lookup(&[(
            "MUNARIUM_CONSOLE_COOKIE_SECURE",
            "maybe"
        )]))
        .is_err());
    }

    #[test]
    fn enabled_settings_are_validated() {
        // A plaintext listener with no public URL: the 1.5 behaviour, where
        // MUNARIUM_CONSOLE_COOKIE_SECURE decides and defaults to false.
        let s = ConsoleSessionSettings::from_lookup(lookup(&[
            ("MUNARIUM_CONSOLE_SESSIONS", "enabled"),
            ("MUNARIUM_TLS", "disabled"),
        ]))
        .unwrap();
        assert_eq!(s, ConsoleSessionSettings::enabled());
        assert_eq!(
            (s.idle_secs, s.max_secs, s.secure_cookie),
            (1_800, 28_800, false)
        );
        let s = ConsoleSessionSettings::from_lookup(lookup(&[
            ("MUNARIUM_CONSOLE_SESSIONS", "enabled"),
            ("MUNARIUM_CONSOLE_SESSION_IDLE_SECS", "600"),
            ("MUNARIUM_CONSOLE_SESSION_MAX_SECS", "3600"),
            ("MUNARIUM_CONSOLE_COOKIE_SECURE", "true"),
        ]))
        .unwrap();
        assert_eq!(
            (s.idle_secs, s.max_secs, s.secure_cookie),
            (600, 3600, true)
        );
        for bad in [
            vec![("MUNARIUM_CONSOLE_SESSIONS", "on")],
            vec![
                ("MUNARIUM_CONSOLE_SESSIONS", "enabled"),
                ("MUNARIUM_CONSOLE_SESSION_IDLE_SECS", "59"),
            ],
            vec![
                ("MUNARIUM_CONSOLE_SESSIONS", "enabled"),
                ("MUNARIUM_CONSOLE_SESSION_MAX_SECS", "604801"),
            ],
            vec![
                ("MUNARIUM_CONSOLE_SESSIONS", "enabled"),
                ("MUNARIUM_CONSOLE_SESSION_IDLE_SECS", "7200"),
                ("MUNARIUM_CONSOLE_SESSION_MAX_SECS", "3600"),
            ],
            vec![
                ("MUNARIUM_CONSOLE_SESSIONS", "enabled"),
                ("MUNARIUM_CONSOLE_COOKIE_SECURE", "maybe"),
            ],
            vec![
                ("MUNARIUM_CONSOLE_SESSIONS", "enabled"),
                ("MUNARIUM_TLS", "off"),
            ],
            vec![
                ("MUNARIUM_CONSOLE_SESSIONS", "enabled"),
                ("MUNARIUM_TLS", "disabled"),
                (
                    "MUNARIUM_CONSOLE_PUBLIC_URL",
                    "https://console.example/admin",
                ),
            ],
        ] {
            assert!(
                ConsoleSessionSettings::from_lookup(lookup(&bad)).is_err(),
                "{bad:?}"
            );
        }
    }

    /// 1.6.0: the transport, not the request, decides the cookie. On a TLS
    /// listener, or behind an https:// public URL, the cookie is Secure with
    /// the __Host- name even with MUNARIUM_CONSOLE_COOKIE_SECURE=false; on a
    /// plaintext listener with no public URL the setting decides.
    #[test]
    fn the_transport_forces_the_secure_cookie() {
        for login in ["enabled", "legacy", ""] {
            transport_forces_the_secure_cookie(login);
        }
    }

    /// Under one login (`""` is the unset default, the v1.4 login).
    fn transport_forces_the_secure_cookie(login: &'static str) {
        let settings = |pairs: &[(&str, &str)]| {
            let mut all = vec![("MUNARIUM_CONSOLE_SESSIONS", login)];
            all.extend_from_slice(pairs);
            ConsoleSessionSettings::from_lookup(lookup(&all)).unwrap()
        };
        for pairs in [
            // A TLS listener: the default, and explicitly.
            vec![],
            vec![("MUNARIUM_TLS", "enabled")],
            vec![("MUNARIUM_CONSOLE_COOKIE_SECURE", "false")],
            vec![
                ("MUNARIUM_TLS", "enabled"),
                ("MUNARIUM_CONSOLE_COOKIE_SECURE", "false"),
            ],
            // TLS terminated upstream.
            vec![
                ("MUNARIUM_TLS", "disabled"),
                ("MUNARIUM_CONSOLE_PUBLIC_URL", "https://console.example"),
                ("MUNARIUM_CONSOLE_COOKIE_SECURE", "false"),
            ],
            // The platform profile's mutual TLS.
            vec![("MUNARIUM_AUTHORITY_PROFILE", "platform-v1")],
        ] {
            let s = settings(&pairs);
            assert!(s.secure_cookie, "{login}: {pairs:?}");
            assert_eq!(s.cookie_name(), SECURE_SESSION_COOKIE, "{pairs:?}");
            assert_eq!(s.legacy_cookie_name(), SECURE_LEGACY_COOKIE, "{pairs:?}");
            for cookie in [
                s.set_cookie("h"),
                s.clear_cookie(),
                s.set_legacy_cookie("m"),
                s.clear_legacy_cookie(),
            ] {
                assert!(cookie.starts_with("__Host-"), "{login}: {cookie}");
                assert!(
                    cookie.ends_with("; HttpOnly; SameSite=Strict; Secure; Path=/"),
                    "{login}: {cookie}"
                );
            }
        }
        for (pairs, secure) in [
            (vec![("MUNARIUM_TLS", "disabled")], false),
            (
                vec![
                    ("MUNARIUM_TLS", "disabled"),
                    ("MUNARIUM_CONSOLE_PUBLIC_URL", "http://console.internal"),
                ],
                false,
            ),
            (
                vec![
                    ("MUNARIUM_TLS", "disabled"),
                    ("MUNARIUM_CONSOLE_COOKIE_SECURE", "true"),
                ],
                true,
            ),
        ] {
            let s = settings(&pairs);
            assert_eq!(s.secure_cookie, secure, "{login}: {pairs:?}");
            if !secure {
                assert_eq!(
                    s.set_legacy_cookie("m"),
                    "__munarium_admin=m; HttpOnly; SameSite=Strict; Path=/admin"
                );
            }
        }
        assert!(cookie_secure_setting_is_false(lookup(&[(
            "MUNARIUM_CONSOLE_COOKIE_SECURE",
            " False "
        )])));
        assert!(!cookie_secure_setting_is_false(lookup(&[])));
    }

    #[test]
    fn cookies_carry_the_required_attributes() {
        let plain = ConsoleSessionSettings::enabled();
        assert_eq!(
            plain.set_cookie("h"),
            "__munarium_console=h; HttpOnly; SameSite=Strict; Path=/admin"
        );
        let secure = ConsoleSessionSettings {
            secure_cookie: true,
            ..plain
        };
        // `__Host-` requires Secure, Path=/ and no Domain.
        let c = secure.set_cookie("h");
        assert!(c.starts_with("__Host-munarium_console=h;"), "{c}");
        assert!(c.contains("; Secure;") && c.ends_with("Path=/") && !c.contains("Domain"));
        assert!(secure.clear_cookie().contains("Max-Age=0"));
        assert!(plain
            .clear_legacy_cookie()
            .starts_with("__munarium_admin=; Max-Age=0;"));
        let c = secure.clear_legacy_cookie();
        assert!(c.starts_with("__Host-munarium_admin=; Max-Age=0;"), "{c}");
        assert!(
            c.ends_with("; Secure; Path=/") && !c.contains("Domain"),
            "{c}"
        );
    }

    #[test]
    fn handles_are_random_well_formed_and_stored_only_as_digests() {
        let a = new_handle();
        let b = new_handle();
        assert_ne!(a, b);
        assert!(well_formed(&a) && well_formed(&b));
        assert_ne!(handle_digest(&a), handle_digest(&b));
        assert!(!handle_digest(&a).contains(&a[HANDLE_PREFIX.len()..]));
        for bad in [
            "",
            "mcs1_",
            &a[..a.len() - 1],
            &format!("{a}0"),
            &a.to_uppercase(),
            &a.replace(HANDLE_PREFIX, "mcs2_"),
            "the-mgmt-token",
        ] {
            assert!(!well_formed(bad), "{bad}");
        }
        // The credential digest is salted per session.
        assert_ne!(
            credential_digest("cs-1", "m"),
            credential_digest("cs-2", "m")
        );
        assert_ne!(
            credential_digest("cs-1", "m"),
            credential_digest("cs-1", "m2")
        );
    }

    fn record(now: chrono::DateTime<chrono::Utc>) -> SessionRecord {
        SessionRecord {
            session_id: "cs-x".into(),
            tenant_id: "t".into(),
            role: "mgmt".into(),
            auth_kind: "token".into(),
            issuer: None,
            subject: None,
            display_name: None,
            created_by: "i".into(),
            created_at: now,
            last_seen_at: now,
            idle_secs: 600,
            expires_at: now + chrono::Duration::seconds(3600),
            revoked_at: None,
            revoked_reason: None,
            live: true,
            superseded: false,
        }
    }

    /// Each clause of the liveness rule, alone, ends a session.
    #[test]
    fn liveness_enforces_revocation_idle_and_absolute_expiry() {
        let t0 = chrono::Utc::now();
        let s = ConsoleSessionSettings {
            idle_secs: 600,
            max_secs: 3600,
            ..ConsoleSessionSettings::enabled()
        };
        let secs = chrono::Duration::seconds;
        let r = record(t0);
        assert!(live_at(&r, t0 + secs(599), &s));
        // Idle.
        assert!(!live_at(&r, t0 + secs(600), &s));
        // A replica with a stricter idle setting applies it.
        let strict = ConsoleSessionSettings { idle_secs: 60, ..s };
        assert!(!live_at(&r, t0 + secs(60), &strict));
        // Absolute, even while in use.
        let mut busy = r.clone();
        busy.last_seen_at = t0 + secs(3590);
        assert!(live_at(&busy, t0 + secs(3599), &s));
        assert!(!live_at(&busy, t0 + secs(3600), &s));
        // A replica with a shorter absolute lifetime applies it.
        let short = ConsoleSessionSettings {
            max_secs: 1800,
            ..s
        };
        assert!(!live_at(&busy, t0 + secs(1800), &short));
        // Revoked.
        let mut revoked = r.clone();
        revoked.revoked_at = Some(t0);
        assert!(!live_at(&revoked, t0 + secs(1), &s));
    }

    /// A legacy (rolled-back) replica has no session settings of its own,
    /// so it judges each row by the values recorded at sign-in alone, never
    /// by the defaults: a session a re-enabled fleet could still honour is
    /// listed as live, which prompts its revocation.
    #[test]
    fn a_legacy_replica_judges_liveness_by_the_recorded_values() {
        let t0 = chrono::Utc::now();
        let secs = chrono::Duration::seconds;
        let legacy = ConsoleSessionSettings::default();
        assert!(!legacy.sessions());
        // Recorded under idle 7200 s and absolute 86400 s, both looser than
        // the defaults (1800 s and 28800 s).
        let mut r = record(t0);
        r.idle_secs = 7_200;
        r.expires_at = t0 + secs(86_400);
        assert!(
            live_at(&r, t0 + secs(3_600), &legacy),
            "idle by default only"
        );
        assert!(live_at(&r, t0 + secs(7_199), &legacy));
        assert!(!live_at(&r, t0 + secs(7_200), &legacy), "recorded idle");
        let mut busy = r.clone();
        busy.last_seen_at = t0 + secs(80_000);
        assert!(
            live_at(&busy, t0 + secs(80_001), &legacy),
            "past default max"
        );
        assert!(
            !live_at(&busy, t0 + secs(86_400), &legacy),
            "recorded expiry"
        );
        let mut revoked = r.clone();
        revoked.revoked_at = Some(t0);
        assert!(!live_at(&revoked, t0 + secs(1), &legacy));
        // An enabled replica still applies the stricter of the two.
        assert!(!live_at(
            &r,
            t0 + secs(3_600),
            &ConsoleSessionSettings::enabled()
        ));
        assert_eq!(liveness_bounds(&legacy), (86_400, 604_800));
    }

    #[tokio::test]
    async fn malformed_persisted_role_fails_session_resolution_and_view_stays_typed() {
        use crate::config::{AuthMode, ServerRole, StaticRole};
        use crate::dashboard::{ConsoleRole, Operator, SignInKind};

        let mut cfg = crate::providers_api::usage_tests::test_config(
            None,
            AuthMode::Static(vec![("m".into(), "t".into(), StaticRole::Mgmt)]),
            false,
        );
        cfg.auth = AuthMode::Static(vec![("m".into(), "t".into(), StaticRole::Mgmt)]);
        let state = AppState::new_with_console(cfg, ConsoleSessionSettings::enabled())
            .await
            .unwrap();
        let mgmt_ctx = TenantCtx {
            tenant_id: "t".into(),
            role: ServerRole::Mgmt,
            disabled_mode: false,
        };
        let handle = create(&state, &mgmt_ctx, "m")
            .await
            .unwrap()
            .expect("created token session");
        assert!(resolve(&state, &handle, Use::Passive)
            .await
            .unwrap()
            .is_some());

        // A corrupted stored role string fails the session match instead of
        // matching an enum variant.
        {
            let mut mem = state.console.lock();
            mem.sessions
                .get_mut(&handle_digest(&handle))
                .unwrap()
                .record
                .role = "unknown-role".into();
        }
        assert!(resolve(&state, &handle, Use::Passive)
            .await
            .unwrap()
            .is_none());

        // Proxy view role resolves for View and fails for Mgmt or corrupted role.
        let view_ctx = TenantCtx {
            tenant_id: "t".into(),
            role: ServerRole::View,
            disabled_mode: false,
        };
        let op = Operator {
            issuer: "https://issuer.example".into(),
            subject: "sub-view".into(),
            display: "Viewer".into(),
            role: ConsoleRole::View,
            sign_in: SignInKind::Proxy,
        };
        let nonce = match create_proxy(&state, &view_ctx, &op, None, "cs-view".into())
            .await
            .unwrap()
        {
            SessionCreation::Blocked(Some(reentry)) => reentry.nonce,
            _ => panic!("expected initial reentry challenge"),
        };
        let proxy_handle =
            match create_proxy(&state, &view_ctx, &op, Some(&nonce), "cs-view".into())
                .await
                .unwrap()
            {
                SessionCreation::Created(h) => h,
                _ => panic!("expected Created session"),
            };
        assert!(
            resolve_proxy(&state, &proxy_handle, Use::Passive, &view_ctx, &op)
                .await
                .unwrap()
                .is_some()
        );
        assert!(
            resolve_proxy(&state, &proxy_handle, Use::Passive, &mgmt_ctx, &op)
                .await
                .unwrap()
                .is_none()
        );
        {
            let mut mem = state.console.lock();
            mem.sessions
                .get_mut(&handle_digest(&proxy_handle))
                .unwrap()
                .record
                .role = "VIEW".into();
        }
        assert!(
            resolve_proxy(&state, &proxy_handle, Use::Passive, &view_ctx, &op)
                .await
                .unwrap()
                .is_none()
        );
    }
}
