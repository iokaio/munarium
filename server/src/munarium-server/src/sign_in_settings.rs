// SPDX-License-Identifier: Apache-2.0
//! Two named people decide who may sign in to the console, and as what.
//!
//! The requirement begins when two people approve the settings that every
//! replica runs with. From then on a person gets only what the approved
//! content and the present operator file both give, and a start with wider
//! settings is refused. Taking access away never waits for a decision.

use crate::{
    config::{AuthMode, StaticRole},
    console_identity::{Mapping, MappingRefusal},
    console_oidc::Claims,
    console_sessions::{ConsoleSessionSettings, ProxySignIn},
    dashboard::Operator,
    state::{request_hash, AppState, TenantCtx},
};
use munarium_core::{KernelError, Result};
use munarium_store_pg::console_sign_in as store;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sqlx::{PgConnection, PgExecutor};
use std::{
    collections::BTreeSet,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};
use uuid::Uuid;

/// The name in `approvals`, the permission and the command.
pub(crate) const KEY: &str = "console.sign-in-settings";
const VERSION: u32 = 1;

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::InvalidInput(message.into())
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What this replica last read and reported.
#[derive(Debug, Default)]
pub(crate) struct SignIn {
    approved: Mutex<Option<(i64, Arc<Mapping>)>>,
    present: Mutex<Option<String>>,
    offered: Mutex<Option<String>>,
}

impl SignIn {
    /// The heartbeat entry: these exact settings, in a build that checks them.
    pub(crate) fn capability(&self) -> Option<String> {
        lock(&self.present).as_deref().map(capability)
    }
}

fn capability(digest: &str) -> String {
    format!("console-sign-in-v1/{digest}")
}

// ---------------------------------------------------------------------------
// content
// ---------------------------------------------------------------------------

/// Everything that decides who can sign in to the console of one
/// environment. No credential is in it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Settings {
    version: u32,
    installation: Uuid,
    environment: String,
    /// Authentication is disabled and the token login is open.
    anyone: bool,
    bootstrap: bool,
    /// Static management tokens that can sign in now.
    tokens: BTreeSet<Token>,
    /// `None` for the login without revocable sessions.
    sessions: Option<Times>,
    identity: Option<Identity>,
    operators: Value,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Token {
    tenant: String,
    fingerprint: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Times {
    idle_secs: u64,
    max_secs: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Identity {
    issuer: String,
    audience: String,
    /// The configured key-set address; `None` means discovery.
    keys: Option<String>,
    /// The header of the proxy, or the redirect address of direct sign-in.
    received: String,
    /// The environment variable or file that holds the client secret.
    secret: Option<String>,
    plain_http: bool,
    /// Extra trust anchors for the connection to the issuer.
    anchors: BTreeSet<String>,
}

/// The parts of one configuration that the content is made of.
pub(crate) struct Source<'a> {
    pub auth: &'a AuthMode,
    pub sessions: &'a ConsoleSessionSettings,
    pub proxy: Option<&'a ProxySignIn>,
    /// The first-run token is configured and not replaced by another way.
    pub bootstrap: bool,
    pub environment: String,
}

fn fingerprint(key: &str, tenant: &str, token: &str) -> String {
    request_hash(
        format!(
            "munarium-console-sign-in:{key}:{}:{tenant}:{token}",
            tenant.len()
        )
        .as_bytes(),
    )
}

impl Settings {
    async fn read(source: Source<'_>, installation: Uuid, key: &str) -> Self {
        let token_login = source.proxy.is_none_or(|p| p.token_sign_in);
        let tokens = match source.auth {
            AuthMode::Static(tokens) if token_login => tokens
                .iter()
                .filter(|(_, _, role)| *role == StaticRole::Mgmt)
                .map(|(token, tenant, _)| Token {
                    tenant: tenant.clone(),
                    fingerprint: fingerprint(key, tenant, token),
                })
                .collect(),
            _ => BTreeSet::new(),
        };
        let identity = source.proxy.map(|proxy| Identity {
            issuer: proxy.verifier.issuer.clone(),
            audience: proxy.verifier.audience.clone(),
            keys: proxy.verifier.configured_keys().map(String::from),
            received: match &proxy.direct {
                Some(direct) => direct.redirect_uri.clone(),
                None => proxy.header.to_string(),
            },
            secret: proxy.direct.as_ref().and_then(|d| d.secret_ref.clone()),
            plain_http: proxy.verifier.outbound().allows_plaintext(),
            anchors: proxy
                .verifier
                .outbound()
                .extra_tls_roots()
                .roots
                .iter()
                .map(|root| {
                    let mut bytes = root.subject.to_vec();
                    bytes.push(0);
                    bytes.extend_from_slice(&root.subject_public_key_info);
                    request_hash(&bytes)
                })
                .collect(),
        });
        Self {
            version: VERSION,
            installation,
            environment: source.environment,
            anyone: token_login && matches!(source.auth, AuthMode::Disabled),
            bootstrap: source.bootstrap,
            tokens,
            sessions: source.sessions.sessions().then_some(Times {
                idle_secs: source.sessions.idle_secs,
                max_secs: source.sessions.max_secs,
            }),
            identity,
            operators: match source.proxy {
                Some(proxy) => proxy.mapping.content().await,
                None => Value::Null,
            },
        }
    }

    fn parse(value: Value) -> Result<Self> {
        serde_json::from_value::<Self>(value)
            .ok()
            .filter(|s| {
                s.version == VERSION
                    && (s.operators.is_null() || Mapping::from_content(&s.operators).is_some())
            })
            .ok_or_else(|| {
                KernelError::Storage(
                    "the stored sign-in settings cannot be read by this version".into(),
                )
            })
    }

    fn value(&self) -> Result<(Value, String)> {
        let mut value = serde_json::to_value(self)
            .map_err(|_| KernelError::Storage("sign-in settings cannot be stored".into()))?;
        value.sort_all_objects();
        let digest = request_hash(value.to_string().as_bytes());
        Ok((value, digest))
    }

    fn names(&self) -> BTreeSet<String> {
        serde_json::from_value(self.operators["approvals"].clone()).unwrap_or_default()
    }

    /// Whether this content keeps the requirement in force.
    fn requires(&self) -> bool {
        self.names().contains(KEY)
    }

    /// Why a start with `self` would let more in than `approved` allows.
    /// The operator file is not compared here: both contents are evaluated
    /// for each person at sign-in.
    fn wider(&self, approved: &Self) -> Vec<String> {
        let mut out = Vec::new();
        let mut when = |wider: bool, reason: String| {
            if wider {
                out.push(reason);
            }
        };
        when(
            self.installation != approved.installation || self.environment != approved.environment,
            "the approval is for another installation or environment".into(),
        );
        when(
            self.anyone && !approved.anyone,
            "authentication is disabled".into(),
        );
        when(
            self.bootstrap && !approved.bootstrap,
            "the first-run token can sign in".into(),
        );
        for token in self.tokens.difference(&approved.tokens) {
            when(
                true,
                format!(
                    "another management token of tenant {} can sign in",
                    token.tenant
                ),
            );
        }
        let longer = match (self.sessions, approved.sessions) {
            (_, None) => false,
            (None, Some(_)) => true,
            (Some(now), Some(then)) => {
                now.idle_secs > then.idle_secs || now.max_secs > then.max_secs
            }
        };
        when(longer, "sessions last longer or cannot be revoked".into());
        for missing in approved.names().difference(&self.names()) {
            when(true, format!("approvals does not contain {missing}"));
        }
        match (&self.identity, &approved.identity) {
            (None, _) => {}
            (Some(_), None) => when(true, "sign-in with an identity provider is on".into()),
            (Some(now), Some(then)) => {
                for (different, name) in [
                    (now.issuer != then.issuer, "the issuer"),
                    (now.audience != then.audience, "the audience"),
                    (now.keys != then.keys, "the key-set address"),
                    (
                        now.received != then.received,
                        "the token header or the redirect address",
                    ),
                    (
                        now.secret != then.secret,
                        "the reference of the client secret",
                    ),
                ] {
                    when(different, format!("{name} is different"));
                }
                when(
                    now.plain_http && !then.plain_http,
                    "plain HTTP to the issuer is allowed".into(),
                );
                when(
                    !now.anchors.is_subset(&then.anchors),
                    "there is another trust anchor for the issuer".into(),
                );
            }
        }
        out
    }

    /// The change for the people who decide, one line for each difference.
    fn changes(&self, before: Option<&Self>) -> Vec<String> {
        let (old, new) = (before.map(Self::lines).unwrap_or_default(), self.lines());
        let removed = old.difference(&new).map(|line| format!("- {line}"));
        let added = new.difference(&old).map(|line| format!("+ {line}"));
        removed.chain(added).collect()
    }

    fn lines(&self) -> BTreeSet<String> {
        let mut out = BTreeSet::from([
            format!("environment: {}", self.environment),
            format!("installation: {}", self.installation),
            format!("first-run token can sign in: {}", self.bootstrap),
            format!("sign-in without authentication: {}", self.anyone),
            match self.sessions {
                Some(t) => format!("sessions: idle {} s, at most {} s", t.idle_secs, t.max_secs),
                None => "sessions: cannot be revoked".into(),
            },
        ]);
        for token in &self.tokens {
            let mark = token.fingerprint.get(..12).unwrap_or_default();
            out.insert(format!(
                "management token of tenant {} ({mark})",
                token.tenant
            ));
        }
        if let Some(identity) = &self.identity {
            out.insert(format!("issuer: {}", identity.issuer));
            out.insert(format!("audience: {}", identity.audience));
            out.insert(format!(
                "key set: {}",
                identity.keys.as_deref().unwrap_or("discovery")
            ));
            out.insert(format!("token received by: {}", identity.received));
            if let Some(secret) = &identity.secret {
                out.insert(format!("client secret from: {secret}"));
            }
            if identity.plain_http {
                out.insert("plain HTTP to the issuer".into());
            }
            for anchor in &identity.anchors {
                out.insert(format!("trust anchor {anchor}"));
            }
        }
        for name in self.names() {
            out.insert(format!("needs two people: {name}"));
        }
        for list in ["roles", "operators"] {
            for entry in self.operators[list].as_array().into_iter().flatten() {
                out.insert(format!("{}: {entry}", list.trim_end_matches('s')));
            }
        }
        out
    }
}

/// The present settings of a running replica.
async fn present(state: &AppState, db: impl PgExecutor<'_>) -> Result<Settings> {
    let (installation, key) = store::installation(db).await?;
    let source = Source {
        auth: &state.config.auth,
        sessions: &state.console.settings,
        proxy: state.console.proxy.as_ref(),
        bootstrap: state.console.bootstrap_enabled() && !crate::console_bootstrap::replaced(state),
        environment: state.fleet.environment(),
    };
    Ok(Settings::read(source, installation, &key).await)
}

// ---------------------------------------------------------------------------
// sign-in
// ---------------------------------------------------------------------------

fn listed(state: &AppState) -> bool {
    crate::dashboard::approvals::listed(state, KEY)
}

/// Whether the requirement is in force although this replica does not list
/// the name. It then began while this replica had lost contact.
pub(crate) async fn missing(state: &AppState, db: impl PgExecutor<'_>) -> Result<bool> {
    if listed(state) {
        return Ok(false);
    }
    let row = store::approved(db, &state.fleet.environment(), 0).await?;
    Ok(row.is_some_and(|row| row.required))
}

/// The approved operator rules while the requirement is in force. A replica
/// that does not list the name reads them only while the others may not know
/// it: the requirement does not begin while a known replica lacks the name,
/// and a start without the name is refused.
pub(crate) async fn approved(
    state: &AppState,
    db: impl PgExecutor<'_>,
) -> Result<Option<Arc<Mapping>>> {
    if !listed(state) && state.fleet.in_contact() {
        return Ok(None);
    }
    let known = lock(&state.console.sign_in.approved).clone();
    let revision = known.as_ref().map_or(0, |(revision, _)| *revision);
    let environment = state.fleet.environment();
    let read = store::approved(db, &environment, revision);
    let row = tokio::time::timeout(crate::replica_fleet::READ_TIMEOUT, read)
        .await
        .map_err(|_| KernelError::Storage("sign-in settings read timed out".into()))??;
    let Some(row) = row.filter(|row| row.required) else {
        return Ok(None);
    };
    let Some(content) = row.settings else {
        return Ok(known.map(|(_, mapping)| mapping));
    };
    let mapping = Mapping::from_content(&Settings::parse(content)?.operators)
        .map(Arc::new)
        .ok_or_else(|| KernelError::Storage("the approved operator rules are empty".into()))?;
    *lock(&state.console.sign_in.approved) = Some((row.revision, mapping.clone()));
    Ok(Some(mapping))
}

/// Resolves a verified person against the present operator file and, while
/// the requirement is in force, against the approved content.
pub(crate) async fn resolve(
    state: &AppState,
    proxy: &ProxySignIn,
    claims: &Claims,
) -> std::result::Result<(TenantCtx, Operator), MappingRefusal> {
    let approved = match state.pg_pool() {
        Some(pool) => approved(state, pool).await.map_err(|e| {
            tracing::warn!(error = %e, "approved sign-in settings are unavailable");
            MappingRefusal::Unavailable
        })?,
        None => None,
    };
    proxy.mapping.resolve(claims, approved.as_deref()).await
}

// ---------------------------------------------------------------------------
// replicas
// ---------------------------------------------------------------------------

/// Reads the present settings before a heartbeat and keeps them for a
/// decision when they are not the approved ones.
pub(crate) async fn observe(state: &AppState) -> Result<()> {
    let Some(pool) = state.pg_pool().filter(|_| listed(state)) else {
        return Ok(());
    };
    let settings = present(state, pool).await?;
    let (value, digest) = settings.value()?;
    *lock(&state.console.sign_in.present) = Some(digest.clone());
    if lock(&state.console.sign_in.offered).as_ref() == Some(&digest) {
        return Ok(());
    }
    let row = store::approved(pool, &settings.environment, 0).await?;
    if row.is_none_or(|row| !row.required || row.digest != digest) {
        let mut db = pool.acquire().await.map_err(storage)?;
        let by = &state.config.instance_id;
        store::offer(&mut db, &settings.environment, &digest, &value, by).await?;
    }
    *lock(&state.console.sign_in.offered) = Some(digest);
    Ok(())
}

fn storage(error: sqlx::Error) -> KernelError {
    KernelError::Storage(error.to_string())
}

/// Runs before any listener binds. A start with settings that let more in
/// than the approved ones is refused, and its settings wait for a decision.
pub(crate) async fn startup(state: &AppState) -> Result<()> {
    let Some(pool) = state.pg_pool() else {
        return if listed(state) {
            Err(invalid(format!("{KEY} requires PostgreSQL")))
        } else {
            Ok(())
        };
    };
    // First be visible, then read under the lock. So a decision that begins
    // the requirement either counts this replica or is seen here. That holds
    // for a replica without the name too, which must not start unseen.
    observe(state).await?;
    match crate::replica_fleet::beat(state).await {
        Err(e) if listed(state) => return Err(e),
        Err(e) => tracing::warn!(error = %e, "replica heartbeat before the start failed"),
        Ok(()) => {}
    }
    let settings = present(state, pool).await?;
    let (value, digest) = settings.value()?;
    let environment = &settings.environment;
    let mut tx = pool.begin().await.map_err(storage)?;
    store::lock(&mut tx).await?;
    let row = store::approved(&mut *tx, environment, 0).await?;
    let reasons = match &row {
        Some(row) if row.required => {
            let content = row.settings.clone().unwrap_or_default();
            settings.wider(&Settings::parse(content)?)
        }
        // Ended here on purpose, so another environment does not decide.
        Some(_) => Vec::new(),
        None => store::required_elsewhere(&mut *tx, environment)
            .await?
            .map(|other| {
                format!("no settings are approved for this environment, while {other} requires it")
            })
            .into_iter()
            .collect(),
    };
    if reasons.is_empty() {
        tx.commit().await.map_err(storage)?;
        report(state, row.as_ref(), &digest).await?;
        return Ok(());
    }
    store::offer(
        &mut tx,
        environment,
        &digest,
        &value,
        &state.config.instance_id,
    )
    .await?;
    tx.commit().await.map_err(storage)?;
    Err(invalid(format!(
        "two people have not approved these sign-in settings: {}. Approve {digest} under /admin/approvals on a running replica, or go back to the approved settings",
        reasons.join("; ")
    )))
}

async fn report(state: &AppState, row: Option<&store::Approved>, digest: &str) -> Result<()> {
    match row {
        Some(row) if row.required => {
            if row.digest != digest {
                tracing::info!(%digest, "sign-in settings differ from the approved ones and let nobody else in");
            }
        }
        _ if listed(state) => tracing::warn!(
            %digest,
            "{KEY} is not in force until two people approve these settings under /admin/approvals"
        ),
        _ => {}
    }
    if let Some(ended) = ended(state).await? {
        tracing::warn!(
            revision = ended.revision,
            "one person ended the approval of sign-in settings with the offline command. This stays until two people approve settings again"
        );
    }
    Ok(())
}

/// The last change, if one person ended the requirement.
async fn ended(state: &AppState) -> Result<Option<store::Change>> {
    let Some(pool) = state.pg_pool() else {
        return Ok(None);
    };
    let last = store::changes(pool, &state.fleet.environment(), None, 1).await?;
    Ok(last.into_iter().next().filter(|change| !change.two_people))
}

/// For Needs attention: whether the present settings lack a decision.
pub(crate) async fn undecided(state: &AppState) -> Option<Result<i64>> {
    let pool = state.pg_pool()?;
    let check = async {
        if !listed(state) {
            return Ok(ended(state).await?.map(|_| 1));
        }
        let (_, digest) = present(state, pool).await?.value()?;
        let row = store::approved(pool, &state.fleet.environment(), 0).await?;
        let settled = row.is_some_and(|row| row.required && row.digest == digest);
        Ok(Some(i64::from(!settled)))
    };
    check.await.transpose()
}

// ---------------------------------------------------------------------------
// decision
// ---------------------------------------------------------------------------

/// What a request is bound to. `Ok(None)` when no such settings wait.
pub(crate) async fn proposal(
    state: &AppState,
    db: &mut PgConnection,
    digest: &str,
) -> Result<Option<Value>> {
    store::lock(db).await?;
    let Some((environment, value)) = store::candidate(&mut *db, digest).await? else {
        return Ok(None);
    };
    let settings = Settings::parse(value)?;
    let (installation, _) = store::installation(&mut *db).await?;
    if settings.installation != installation || settings.environment != environment {
        return Ok(None);
    }
    let row = store::approved(&mut *db, &environment, 0).await?;
    let own = state.fleet.environment();
    if environment != own {
        // Each environment decides for itself. Only its first settings can
        // be approved elsewhere, where the requirement is in force.
        let here = store::approved(&mut *db, &own, 0).await?;
        if row.is_some() || !here.is_some_and(|here| here.required) {
            return Ok(None);
        }
    }
    let revision = row.as_ref().map_or(0, |row| row.revision);
    let before = match row.filter(|row| row.required) {
        Some(row) => Some(Settings::parse(row.settings.unwrap_or_default())?),
        None => None,
    };
    if before.is_none() && environment == own {
        everywhere(state, db, digest).await?;
    }
    Ok(Some(json!({
        "environment": environment,
        "revision": revision,
        "in_force": before.is_some(),
        "stays_in_force": settings.requires(),
        "change": settings.changes(before.as_ref()),
    })))
}

/// The requirement begins only when every replica that may serve runs with
/// exactly these settings. One that joins or returns reads it afterwards.
async fn everywhere(state: &AppState, db: &mut PgConnection, digest: &str) -> Result<()> {
    munarium_store_pg::fleet::lock_for_change(db, &state.fleet.environment()).await?;
    match obstacle(state, db, digest).await? {
        Some(reason) => {
            tracing::info!(%reason, "sign-in settings cannot be put in force yet");
            Err(KernelError::IdempotencyMismatch)
        }
        None => Ok(()),
    }
}

async fn obstacle(
    state: &AppState,
    db: impl PgExecutor<'_>,
    digest: &str,
) -> Result<Option<String>> {
    let environment = state.fleet.environment();
    Ok(crate::replica_fleet::known_replicas(db, &environment)
        .await?
        .obstacle(&state.fleet.replica_id, &capability(digest)))
}

/// The part of the approvals page about these settings.
pub(crate) async fn page(state: &AppState, pool: &sqlx::PgPool, tenant: &str) -> Result<String> {
    use crate::charts::esc;
    let environment = state.fleet.environment();
    let row = store::approved(pool, &environment, 0).await?;
    let digest = lock(&state.console.sign_in.present).clone();
    let status = match &row {
        Some(row) if !row.required => "ended. Two people can put them in force again",
        None => "not in force yet. Two people can approve the settings once every replica runs with them",
        Some(row) if Some(&row.digest) == digest.as_ref() => "in force, and this replica runs with them",
        Some(_) => "in force. This replica runs with other settings, and nobody gets access from the difference",
    };
    let mut html = format!("<h2>Sign-in settings</h2><p>Approved settings are {status}.</p>");
    if let Some(digest) = digest.filter(|_| !row.is_some_and(|row| row.required)) {
        if let Some(reason) = obstacle(state, pool, &digest).await? {
            html.push_str(&format!("<p>Not possible yet: {}.</p>", esc(&reason)));
        }
    }
    let waiting = store::waiting(pool).await?;
    if !waiting.is_empty() {
        html.push_str("<h3>Without a decision</h3><ul>");
        for (digest, environment, by, at) in waiting {
            let command = json!({"action": KEY, "settings": digest});
            html.push_str(&format!(
                "<li>{} from {} at {}<pre>{}</pre></li>",
                esc(&environment),
                esc(&by),
                at.format("%Y-%m-%d %H:%M:%S UTC"),
                esc(&command.to_string()),
            ));
        }
        html.push_str("</ul>");
    }
    let changes = store::changes(pool, &environment, Some(tenant), 20).await?;
    if !changes.is_empty() {
        html.push_str("<h3>Changes</h3><ul>");
        for change in changes {
            html.push_str(&format!(
                "<li>Revision {} at {}: {} by {}{}. Reason: {}</li>",
                change.revision,
                change.recorded_at.format("%Y-%m-%d %H:%M:%S UTC"),
                esc(&change.change),
                esc(&change.actor),
                if change.two_people {
                    ""
                } else {
                    " (one person, not approved by two)"
                },
                esc(&change.reason),
            ));
        }
        html.push_str("</ul>");
    }
    Ok(html)
}

/// Puts the settings of an approved request in force.
pub(crate) async fn approve(
    db: &mut PgConnection,
    tenant: &str,
    id: Uuid,
    people: &str,
    reason: &str,
    digest: &str,
) -> Result<(String, i64, bool)> {
    let missing = || invalid("these sign-in settings are no longer waiting");
    let (environment, value) = store::candidate(&mut *db, digest)
        .await?
        .ok_or_else(missing)?;
    let required = Settings::parse(value.clone())?.requires();
    let decision = store::Decision {
        environment: &environment,
        tenant,
        id,
        actor: people,
        reason,
        digest,
        settings: &value,
        required,
    };
    let revision = store::approve(db, decision).await?;
    Ok((environment, revision, required))
}

// ---------------------------------------------------------------------------
// `munarium-server sign-in-settings`
// ---------------------------------------------------------------------------

const USAGE: &str = "usage: munarium-server sign-in-settings status [--environment E]\n       \
munarium-server sign-in-settings propose\n       \
munarium-server sign-in-settings end --actor A --reason R [--environment E]";

/// The settings that a start with this process environment would have.
async fn configured(config: &crate::config::Config, db: &sqlx::PgPool) -> Result<Settings> {
    let sessions = ConsoleSessionSettings::from_env().map_err(KernelError::InvalidInput)?;
    let proxy = crate::config::console_proxy_from_lookup(
        |key| std::env::var(key).ok(),
        &sessions,
        &config.outbound,
    )
    .map_err(KernelError::InvalidInput)?;
    let bootstrap = config.console_bootstrap_enabled().map_err(invalid)?
        && proxy.is_none()
        && !crate::console_bootstrap::configured_management(
            &config.auth,
            Some(munarium_store_pg::DEFAULT_TENANT),
        );
    let (installation, key) = store::installation(db).await?;
    let source = Source {
        auth: &config.auth,
        sessions: &sessions,
        proxy: proxy.as_ref(),
        bootstrap,
        environment: crate::replica_fleet::FleetIdentity::from_env().environment(),
    };
    Ok(Settings::read(source, installation, &key).await)
}

async fn status(pool: &sqlx::PgPool, environment: &str) -> Result<Value> {
    let row = store::approved(pool, environment, 0).await?;
    Ok(json!({
        "environment": environment,
        "required": row.as_ref().is_some_and(|row| row.required),
        "approved": row.map(|row| row.digest),
        "changes": store::changes(pool, environment, None, 20).await?,
    }))
}

/// Ends the requirement without a second person. Needs only the database.
pub(crate) async fn end(
    pool: &sqlx::PgPool,
    environment: &str,
    actor: &str,
    reason: &str,
) -> Result<Value> {
    let mut tx = pool.begin().await.map_err(storage)?;
    store::lock(&mut tx).await?;
    let revision = store::end(&mut tx, environment, actor, reason).await?;
    tx.commit().await.map_err(storage)?;
    Ok(json!({
        "environment": environment,
        "result": if revision.is_some() { "ended" } else { "unchanged" },
        "revision": revision,
        "two_people": false,
    }))
}

pub(crate) async fn execute(
    config: &crate::config::Config,
    pool: &sqlx::PgPool,
    default_environment: &str,
    args: &[String],
) -> std::result::Result<Value, String> {
    let (command, rest) = args.split_first().ok_or(USAGE)?;
    let flags = crate::replica_fleet::flags(rest)?;
    let allowed: &[&str] = match command.as_str() {
        "status" => &["environment"],
        "propose" => &[],
        "end" => &["environment", "actor", "reason"],
        _ => return Err(USAGE.into()),
    };
    if let Some(unknown) = flags.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("--{unknown} is not an option of {command}"));
    }
    let environment = flags
        .get("environment")
        .map_or(default_environment, String::as_str);
    let text = |name: &str| {
        flags
            .get(name)
            .map(|value| value.trim())
            .filter(|value| !value.is_empty() && value.chars().count() <= 1000)
            .ok_or_else(|| format!("--{name} is required, with at most 1000 characters"))
    };
    let done = match command.as_str() {
        "status" => status(pool, environment).await,
        "end" => end(pool, environment, text("actor")?, text("reason")?).await,
        _ => propose(config, pool).await,
    };
    done.map_err(|e| e.to_string())
}

async fn propose(config: &crate::config::Config, pool: &sqlx::PgPool) -> Result<Value> {
    let settings = configured(config, pool).await?;
    let (value, digest) = settings.value()?;
    let row = store::approved(pool, &settings.environment, 0)
        .await?
        .filter(|row| row.required);
    let before = match row {
        Some(row) => Some(Settings::parse(row.settings.unwrap_or_default())?),
        None => None,
    };
    let changes = settings.changes(before.as_ref());
    if !changes.is_empty() {
        let mut db = pool.acquire().await.map_err(storage)?;
        let by = &config.instance_id;
        store::offer(&mut db, &settings.environment, &digest, &value, by).await?;
    }
    Ok(json!({
        "environment": settings.environment,
        "settings": digest,
        "change": changes,
        "start_refused_until_approved":
            before.is_some_and(|before| !settings.wider(&before).is_empty()),
    }))
}

/// Connects to the configured database, runs one command and exits.
pub(crate) async fn run(config: &crate::config::Config, args: &[String]) -> i32 {
    let url = match (&config.store, config.database_url.as_deref()) {
        (crate::config::StoreKind::Postgres, Some(url)) => url,
        _ => {
            eprintln!("sign-in-settings requires PostgreSQL");
            return 2;
        }
    };
    let tenant = munarium_store_pg::DEFAULT_TENANT;
    let Ok(store) = munarium_store_pg::PgStore::connect(url, tenant).await else {
        eprintln!("sign-in-settings: database unavailable");
        return 1;
    };
    let environment = crate::replica_fleet::FleetIdentity::from_env().environment();
    match execute(config, store.pool(), &environment, args).await {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            );
            0
        }
        Err(message) => {
            eprintln!("sign-in-settings: {message}");
            2
        }
    }
}

#[cfg(test)]
#[path = "sign_in_settings/tests.rs"]
mod tests;
