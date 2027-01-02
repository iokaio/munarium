// SPDX-License-Identifier: Apache-2.0
//! Replica heartbeats and the fleet-wide console login mode (ClearView
//! SCALE-3 and U10 / LOGIN1, maintainer decisions of 20 November 2026).
//!
//! - **Heartbeats.** Every Server process on the PostgreSQL store writes a row
//!   to `server_replica_heartbeats` (migration 0087) at startup and every
//!   [`HEARTBEAT_INTERVAL`], with an expiry [`HEARTBEAT_TTL_SECS`] ahead on the
//!   database clock. A row identifies the process by a random
//!   [`FleetIdentity::replica_id`] and records its build version, deployment
//!   plane, configured `MUNARIUM_REPLICA_COUNT` and capabilities. A Server
//!   that stops in order removes its row. One whose row expired without that
//!   stays *unconfirmed* for [`UNCONFIRMED_SECS`] or until an operator confirms
//!   with `munarium-server replicas` that it has stopped. The memory store is
//!   single-replica by validation, so it reports itself.
//! - **Changes that every Server must support** ask [`known_replicas`]: each
//!   live Server needs the capability and none may be unconfirmed. The number
//!   of Servers is not compared, because it changes with the load.
//! - **Lost contact.** A Server that cannot renew its heartbeat counts requests
//!   and uploads against the quotas in the database even if quotas are not
//!   configured on it (`contact`).
//! - **Scale report.** `GET /v1/reports/scale` and the console Health page
//!   show the live replicas against the configured count and warn when more
//!   are live than configured. A failed read is `unavailable`, never 0.
//! - **Console fleet mode.** `console_fleet_mode` holds one row per
//!   deployment environment (`MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID`): `legacy`
//!   (no row, the default) or `enabled`, and an epoch. Only the
//!   `munarium-server console-fleet` command changes it, behind the database
//!   credential, like `artifact-damage`. A replica serves console sessions
//!   only when its own `MUNARIUM_CONSOLE_SESSIONS=enabled` allows them AND the
//!   fleet mode is `enabled`; otherwise it serves the v1.4 login.
//! - **Cutover preflight.** `console-fleet enable` is refused unless every
//!   live replica reports the `console-sessions` capability, none is
//!   unconfirmed, and exactly the number that the operator states is live. A
//!   v1.4 process writes no heartbeat, so it shows as a shortfall.
//! - **Epoch.** Switching back to `legacy` increments the epoch. Sessions
//!   record the epoch they were issued under and are honoured only at that
//!   epoch, so re-enabling refuses every handle issued before a rollback.
//!
//! The design is `docs/design/console-sessions.md`.

use crate::state::AppState;
use contact::Contact;
use munarium_core::{KernelError, Result};
use munarium_store_pg::fleet as store;
pub use munarium_store_pg::fleet::UNCONFIRMED_SECS;
use serde::Serialize;
use std::sync::Arc;
use std::time::Duration;
use utoipa::ToSchema;

mod contact;
#[cfg(test)]
mod contact_tests;
pub(crate) mod mount;
pub(crate) mod operator;
pub(crate) use contact::{beat, join, sign_off, spawn_heartbeat};

/// How often a replica renews its heartbeat.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);
/// How long a heartbeat stays live without renewal: three intervals, so one
/// slow or failed write does not drop a running replica.
pub const HEARTBEAT_TTL_SECS: i64 = 45;
/// Upper bound on one heartbeat or fleet read, including the pool wait.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// The capability a replica reports when it will serve revocable console
/// sessions once the fleet mode is `enabled`: the build supports them and
/// its `MUNARIUM_CONSOLE_SESSIONS=enabled` allows them.
pub const CAP_CONSOLE_SESSIONS: &str = "console-sessions";
const CAP_VOCABULARY: &str = "indexed-vocabulary";
/// This build searches an index that consists of several artifacts.
const CAP_INDEX_PARTS: &str = "index-parts";
/// This build reads versions that hold only the passages of changed documents.
const CAP_CHANGED_ROWS: &str = "index-changed-rows";
/// This Server finds the passages of a version that has them only in the parts
/// of its index. That needs the mode datastore.
const CAP_PASSAGES_IN_PARTS: &str = "passages-in-index-parts";
/// This build understands both forms of a corpus fingerprint, see
/// `munarium_store_pg::vocabulary_corpus`.
const CAP_VOCABULARY_FINGERPRINT: &str = "vocabulary-fingerprint-2";
/// This build finds bulk upload sessions whose manifest arrived in parts.
const CAP_BULK_PARTS: &str = "bulk-manifest-parts";
/// This build limits the memory for documents above the size of one request.
const CAP_LARGE_DOCUMENTS: &str = "large-documents";
/// This build locks an index version before it names one of its artifacts, and
/// does not use an artifact that was retired.
const CAP_INDEX_REMOVAL: &str = "index-removal";
/// Reported when a tenant has a quota and this replica runs without the
/// setting that names its operator.
pub(crate) const QUOTA_SETTING_MISSING: &str = "quota-setting-missing";

/// This process's place in the fleet.
#[derive(Debug)]
pub struct FleetIdentity {
    /// Random per process; never derived from the host.
    pub replica_id: String,
    /// `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID` (default `local`): the scope of
    /// heartbeats and of the console fleet mode.
    environment: std::sync::RwLock<String>,
    contact: std::sync::Mutex<Contact>,
    pub(crate) mount: mount::Mount,
}

impl FleetIdentity {
    pub fn new(environment: String) -> Self {
        Self {
            replica_id: format!("r-{}", uuid::Uuid::new_v4().simple()),
            environment: std::sync::RwLock::new(environment),
            contact: Default::default(),
            mount: Default::default(),
        }
    }

    pub fn from_env() -> Self {
        Self::new(
            std::env::var("MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID")
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "local".into()),
        )
    }

    pub fn environment(&self) -> String {
        self.environment
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Places this state in its own environment (tests: replicas of one test
    /// share a database with every other test).
    #[cfg(test)]
    pub fn set_environment(&self, environment: &str) {
        *self.environment.write().unwrap_or_else(|e| e.into_inner()) = environment.to_string();
    }
}

/// One live replica, as its heartbeat reports it.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct LiveReplica {
    /// Random per-process identity.
    pub replica_id: String,
    /// `MUNARIUM_INSTANCE_ID`, else the host name.
    pub instance_id: String,
    /// Server build version.
    pub version: String,
    /// `MUNARIUM_DEPLOYMENT_PLANE` (`rest` by default, `builder` for a
    /// separate builder group).
    pub plane: String,
    /// The `MUNARIUM_REPLICA_COUNT` this replica runs with.
    pub replica_count: u32,
    /// `console-sessions` when the replica will serve revocable console
    /// sessions under an enabled fleet mode.
    pub capabilities: Vec<String>,
    /// SHA-256 of the trusted MCP generation policy bytes loaded at startup.
    pub mcp_generation_policy_sha256: Option<String>,
    /// SHA-256 of the loaded MCP tool sets file, when configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_tool_sets_file_sha256: Option<String>,
    /// SHA-256 of the MCP collection policy bytes loaded at startup.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_set_policy_sha256: Option<String>,
    /// Seconds since its last heartbeat, by the database clock.
    pub seconds_since_heartbeat: f64,
}

impl LiveReplica {
    pub fn supports_console_sessions(&self) -> bool {
        self.capabilities.iter().any(|c| c == CAP_CONSOLE_SESSIONS)
    }
}

fn plane() -> String {
    std::env::var("MUNARIUM_DEPLOYMENT_PLANE")
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "rest".into())
}

/// What this replica reports about itself.
pub fn capabilities(state: &AppState) -> Vec<String> {
    let mut caps = vec![
        CAP_VOCABULARY.to_owned(),
        CAP_INDEX_PARTS.to_owned(),
        munarium_store_pg::session_ranges::CAPABILITY.to_owned(),
        munarium_store_pg::claim_parts::CAPABILITY.to_owned(),
        CAP_CHANGED_ROWS.to_owned(),
        CAP_VOCABULARY_FINGERPRINT.to_owned(),
        CAP_BULK_PARTS.to_owned(),
        CAP_LARGE_DOCUMENTS.to_owned(),
        CAP_INDEX_REMOVAL.to_owned(),
        crate::document_adoption::CAPABILITY.to_owned(),
        munarium_store_pg::original_writers::CAPABILITY.to_owned(),
        munarium_store_pg::original_writers::TRACKING.to_owned(),
    ];
    if state.datastore_capabilities().effective_mode == munarium_retrieval::RetrievalMode::Datastore
    {
        caps.push(CAP_PASSAGES_IN_PARTS.to_owned());
    }
    crate::original_move::switch::advertise(state, &mut caps);
    mount::advertise(state, &mut caps);
    caps.extend(state.quotas.capability());
    caps.extend(state.console.sign_in.capability());
    if state.fleet.misses_quota_setting() {
        caps.push(QUOTA_SETTING_MISSING.to_owned());
    }
    if state.console.settings.sessions() {
        caps.push(CAP_CONSOLE_SESSIONS.to_string());
    }
    caps
}

fn this_replica(state: &AppState) -> LiveReplica {
    LiveReplica {
        replica_id: state.fleet.replica_id.clone(),
        instance_id: state.config.instance_id.clone(),
        version: env!("CARGO_PKG_VERSION").to_string(),
        plane: plane(),
        replica_count: state.config.replica_count,
        capabilities: capabilities(state),
        mcp_generation_policy_sha256: state.mcp.settings.generation.digest().map(String::from),
        mcp_set_policy_sha256: state
            .mcp
            .settings
            .set_policy
            .as_ref()
            .map(|p| p.digest.clone()),
        mcp_tool_sets_file_sha256: state
            .mcp
            .settings
            .tool_sets_file
            .as_ref()
            .map(|file| file.digest().to_owned()),
        seconds_since_heartbeat: 0.0,
    }
}

async fn bounded<T>(
    what: &'static str,
    fut: impl std::future::Future<Output = std::result::Result<T, sqlx::Error>>,
) -> Result<T> {
    tokio::time::timeout(READ_TIMEOUT, fut)
        .await
        .map_err(|_| KernelError::Storage(format!("{what} timed out")))?
        .map_err(|e| KernelError::Storage(e.to_string()))
}

/// The Servers that may be serving requests, by the clock of the database.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KnownReplicas {
    /// Their heartbeat has not expired.
    pub live: Vec<LiveReplica>,
    /// Their heartbeat expired less than [`UNCONFIRMED_SECS`] ago and they
    /// did not sign off. They may have stopped or only lost the database.
    pub unconfirmed: Vec<LiveReplica>,
}

impl KnownReplicas {
    /// Why a change that needs `capability` on every Server must wait, or
    /// `None`. `own` is the Server that makes the change.
    pub(crate) fn obstacle(&self, own: &str, capability: &str) -> Option<String> {
        if let Some(r) = self.unconfirmed.first() {
            return Some(format!(
                "replica {id} on {} stopped reporting {:.0} seconds ago without signing off. Wait until it reports again or {} minutes have passed. If it has stopped, an operator can confirm this with munarium-server replicas confirm-stopped {id}",
                r.instance_id,
                r.seconds_since_heartbeat,
                UNCONFIRMED_SECS / 60,
                id = r.replica_id,
            ));
        }
        if !self.live.iter().any(|r| r.replica_id == own) {
            return Some("the replica that answered has no current heartbeat".into());
        }
        self.live
            .iter()
            .find(|r| !r.capabilities.iter().any(|c| c == capability))
            .map(|r| {
                format!(
                    "replica {} on {}, version {}, does not report it",
                    r.replica_id, r.instance_id, r.version
                )
            })
    }

    /// Whether every known Server has `capability`. One that stopped reporting
    /// keeps what it reported last, so it holds nothing back if it had it.
    fn all_have(&self, own: &str, capability: &str) -> bool {
        self.live.iter().any(|r| r.replica_id == own)
            && self
                .live
                .iter()
                .chain(&self.unconfirmed)
                .all(|r| r.capabilities.iter().any(|c| c == capability))
    }

    /// A Server without the capability. The log names its instance. A reply to
    /// a caller must not, because that name can be the one of a host.
    fn without(&self, capability: &str) -> Option<&LiveReplica> {
        let old = self
            .live
            .iter()
            .chain(&self.unconfirmed)
            .find(|r| !r.capabilities.iter().any(|c| c == capability))?;
        tracing::warn!(
            capability,
            replica_id = %old.replica_id,
            instance_id = %old.instance_id,
            version = %old.version,
            "this Server holds back a request"
        );
        Some(old)
    }
}

/// The running Server that could not find a bulk upload session in parts, or
/// `None`. One that stopped keeps what it reported last, so a crash of a
/// current Server holds nothing back.
pub(crate) async fn without_bulk_parts(state: &AppState) -> Result<Option<LiveReplica>> {
    let known = known(state).await?;
    Ok(known.without(CAP_BULK_PARTS).cloned())
}

/// As above, for a Server that would load a large document without a limit.
pub(crate) async fn without_large_documents(state: &AppState) -> Result<Option<LiveReplica>> {
    let known = known(state).await?;
    Ok(known.without(CAP_LARGE_DOCUMENTS).cloned())
}

/// Reads the live and the unconfirmed replicas of `environment`. Inside a
/// transaction each call sees the present time, not the time of its start.
pub async fn known_replicas<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    environment: &str,
) -> Result<KnownReplicas> {
    let rows = bounded("replica heartbeat read", store::known(exec, environment)).await?;
    let mut known = KnownReplicas::default();
    for r in rows {
        let list = if r.live {
            &mut known.live
        } else {
            &mut known.unconfirmed
        };
        list.push(LiveReplica {
            replica_id: r.replica_id,
            instance_id: r.instance_id,
            version: r.version,
            plane: r.plane,
            replica_count: u32::try_from(r.replica_count).unwrap_or(0),
            capabilities: r.capabilities,
            seconds_since_heartbeat: r.seconds_since_heartbeat,
            mcp_generation_policy_sha256: r.mcp_generation_policy_sha256,
            mcp_tool_sets_file_sha256: r.mcp_tool_sets_file_sha256,
            mcp_set_policy_sha256: r.mcp_set_policy_sha256,
        });
    }
    Ok(known)
}

/// Why larger vocabularies must wait, or `None`. Only builds without the
/// index lack the capability, and a build that has it never starts without,
/// so this needs no lock against Servers that join.
pub(crate) async fn vocabulary_obstacle<'e>(
    fleet: &FleetIdentity,
    db: impl sqlx::PgExecutor<'e>,
) -> Result<Option<String>> {
    Ok(known_replicas(db, &fleet.environment())
        .await?
        .obstacle(&fleet.replica_id, CAP_VOCABULARY))
}

/// Why an index must stay in one artifact, or `None`.
pub(crate) async fn index_parts_obstacle(state: &AppState) -> Result<Option<String>> {
    let known = known(state).await?;
    Ok(known.obstacle(&state.fleet.replica_id, CAP_INDEX_PARTS))
}

/// Why every version must hold all its passages, or `None`.
pub(crate) async fn changed_rows_obstacle(state: &AppState) -> Result<Option<String>> {
    let known = known(state).await?;
    Ok(known.obstacle(&state.fleet.replica_id, CAP_CHANGED_ROWS))
}

/// Why PostgreSQL must hold passages of every version, or `None`.
pub(crate) async fn passages_in_parts_obstacle(state: &AppState) -> Result<Option<String>> {
    let known = known(state).await?;
    Ok(known.obstacle(&state.fleet.replica_id, CAP_PASSAGES_IN_PARTS))
}

/// Whether a corpus fingerprint may have its newer form. Each change of the
/// form costs a rebuild of the phrase index, so a Server that only stopped
/// must not bring the older form back.
pub(crate) async fn vocabulary_fingerprint_2(state: &AppState) -> Result<bool> {
    let known = known(state).await?;
    Ok(known.all_have(&state.fleet.replica_id, CAP_VOCABULARY_FINGERPRINT))
}

/// Whether the files of unused indexes may be given up. An older Server could
/// name one in the same moment.
pub(crate) async fn index_removal_possible(state: &AppState) -> Result<bool> {
    let known = known(state).await?;
    Ok(known.all_have(&state.fleet.replica_id, CAP_INDEX_REMOVAL))
}

/// The replicas sharing this replica's database and environment. The
/// memory store is a single replica by validation and reports itself.
pub async fn known(state: &AppState) -> Result<KnownReplicas> {
    match state.pg_pool() {
        Some(pool) => known_replicas(pool, &state.fleet.environment()).await,
        None => Ok(KnownReplicas {
            live: vec![this_replica(state)],
            unconfirmed: Vec::new(),
        }),
    }
}

pub async fn live_replicas(state: &AppState) -> Result<Vec<LiveReplica>> {
    Ok(known(state).await?.live)
}

/// The policy a replica will use to admit a physical MCP attempt.
pub(crate) struct McpPolicyIdentity {
    environment: String,
    replica_id: String,
    digest: Option<String>,
}

impl McpPolicyIdentity {
    pub fn new(fleet: &FleetIdentity, policy: &crate::mcp_generation::GenerationPolicy) -> Self {
        Self {
            environment: fleet.environment(),
            replica_id: fleet.replica_id.clone(),
            digest: policy.digest().map(String::from),
        }
    }

    /// A live self heartbeat and agreement across the observed fleet are
    /// required. During a policy rollout there is no authoritative majority.
    pub async fn agrees(&self, pool: &sqlx::PgPool) -> Result<bool> {
        let Some(digest) = self.digest.as_deref() else {
            return Ok(false);
        };
        bounded(
            "MCP generation policy check",
            store::agree_on_generation_policy(pool, &self.environment, &self.replica_id, digest),
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// console fleet mode
// ---------------------------------------------------------------------------

/// The console login mode of a whole environment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FleetMode {
    /// The v1.4 login on every replica. The default (no row).
    Legacy,
    /// Revocable sessions on every replica whose environment allows them.
    Enabled,
}

impl FleetMode {
    pub fn as_str(self) -> &'static str {
        match self {
            FleetMode::Legacy => "legacy",
            FleetMode::Enabled => "enabled",
        }
    }
}

/// The stored fleet mode of one environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsoleFleet {
    pub mode: FleetMode,
    /// Incremented on every switch from `enabled` back to `legacy`.
    pub epoch: i64,
    pub changed_at: Option<chrono::DateTime<chrono::Utc>>,
    pub changed_by: Option<String>,
}

impl ConsoleFleet {
    /// No row: the v1.4 login at epoch 0.
    pub fn default_legacy() -> Self {
        Self {
            mode: FleetMode::Legacy,
            epoch: 0,
            changed_at: None,
            changed_by: None,
        }
    }
}

fn fleet_from(row: Option<store::ConsoleMode>) -> ConsoleFleet {
    row.map_or_else(ConsoleFleet::default_legacy, |row| ConsoleFleet {
        // The column's CHECK admits only these two values.
        mode: if row.mode == "enabled" {
            FleetMode::Enabled
        } else {
            FleetMode::Legacy
        },
        epoch: row.epoch,
        changed_at: Some(row.changed_at),
        changed_by: Some(row.changed_by),
    })
}

/// Reads an environment's fleet mode.
pub async fn read_console_fleet<'e, E: sqlx::PgExecutor<'e>>(
    exec: E,
    environment: &str,
) -> Result<ConsoleFleet> {
    bounded(
        "console fleet mode read",
        store::console_mode(exec, environment),
    )
    .await
    .map(fleet_from)
}

/// The fleet mode of this replica's environment, or `None` on the memory
/// store, which has no shared mode: its own setting is the whole fleet's.
pub async fn console_fleet(state: &AppState) -> Option<Result<ConsoleFleet>> {
    match state.pg_pool() {
        Some(pool) => Some(read_console_fleet(pool, &state.fleet.environment()).await),
        None => None,
    }
}

/// `Some(epoch)` when this replica serves console sessions now: its
/// `MUNARIUM_CONSOLE_SESSIONS=enabled` allows them and, on PostgreSQL, the
/// environment's fleet mode is `enabled` (the memory store's setting is the
/// fleet's, at epoch 0). `None` means the v1.4 login. Under the default
/// `legacy` setting nothing is read, so a v1.4 configuration behaves exactly
/// as before. An error means the mode is unknown; callers fail closed.
pub async fn session_epoch(state: &AppState) -> Result<Option<i64>> {
    if !state.console.settings.sessions() {
        return Ok(None);
    }
    match console_fleet(state).await {
        None => Ok(Some(0)),
        Some(Ok(f)) if f.mode == FleetMode::Enabled => Ok(Some(f.epoch)),
        Some(Ok(_)) => Ok(None),
        Some(Err(e)) => Err(e),
    }
}

/// The Health page's "console login" line: this replica's setting, the
/// fleet mode and what this replica serves now.
pub async fn describe_console_login(state: &AppState) -> String {
    let setting = state.console.settings.describe();
    match console_fleet(state).await {
        None => format!("{setting}; memory store: this setting is the fleet mode"),
        Some(Err(_)) => format!("{setting}; fleet mode unavailable (read failed)"),
        Some(Ok(f)) => {
            let serving = if state.console.settings.sessions() && f.mode == FleetMode::Enabled {
                "serves sessions"
            } else {
                "serves the v1.4 login"
            };
            format!(
                "{setting}; fleet mode {} at epoch {} (environment {}); this replica {serving}",
                f.mode.as_str(),
                f.epoch,
                state.fleet.environment()
            )
        }
    }
}

// ---------------------------------------------------------------------------
// cutover preflight
// ---------------------------------------------------------------------------

/// Why `console-fleet enable` was refused. The codes are stable and carry no
/// replica content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The heartbeats could not be read.
    MembershipUnavailable,
    /// A live replica does not report the `console-sessions` capability.
    ReplicaLacksConsoleSessions,
    /// A replica stopped reporting without signing off and may still serve.
    ReplicaUnconfirmed,
    /// Fewer replicas are live than expected: a v1.4 process, a replica of
    /// unknown version or one that cannot write its heartbeat may be serving.
    ReplicaShortfall,
    /// More replicas are live than expected.
    ReplicaExcess,
}

impl Refusal {
    pub fn code(self) -> &'static str {
        match self {
            Refusal::MembershipUnavailable => "membership_unavailable",
            Refusal::ReplicaLacksConsoleSessions => "replica_lacks_console_sessions",
            Refusal::ReplicaUnconfirmed => "replica_unconfirmed",
            Refusal::ReplicaShortfall => "replica_shortfall",
            Refusal::ReplicaExcess => "replica_excess",
        }
    }
}

/// The cutover rule: every live replica can serve sessions, none is
/// unconfirmed, and exactly `expected` are live. The number is what the
/// operator sees on the platform now: it also covers a process that writes
/// no heartbeat at all.
pub fn preflight(known: &KnownReplicas, expected: u32) -> std::result::Result<(), Refusal> {
    if known.live.iter().any(|r| !r.supports_console_sessions()) {
        return Err(Refusal::ReplicaLacksConsoleSessions);
    }
    if !known.unconfirmed.is_empty() {
        return Err(Refusal::ReplicaUnconfirmed);
    }
    let n = known.live.len() as u64;
    match n.cmp(&u64::from(expected)) {
        std::cmp::Ordering::Less => Err(Refusal::ReplicaShortfall),
        std::cmp::Ordering::Greater => Err(Refusal::ReplicaExcess),
        std::cmp::Ordering::Equal => Ok(()),
    }
}

/// The outcome of a `console-fleet` change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// The mode changed; the new state.
    Changed(ConsoleFleet),
    /// The mode was already the requested one.
    Unchanged(ConsoleFleet),
    /// `enable` was refused; nothing was written.
    Refused {
        refusal: Refusal,
        live: Option<usize>,
    },
}

/// Serializes changes to one environment's mode for the transaction.
async fn lock_environment(tx: &mut sqlx::PgConnection, environment: &str) -> Result<()> {
    bounded(
        "console fleet lock",
        store::lock_console_mode(tx, environment),
    )
    .await
}

/// `console-fleet enable`: runs the preflight and, if it passes, records
/// `enabled` at the current epoch. One transaction under an environment
/// lock, so two concurrent changes cannot interleave.
pub async fn enable(
    pool: &sqlx::PgPool,
    environment: &str,
    expected: u32,
    actor: &str,
) -> Result<Change> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| KernelError::Storage(e.to_string()))?;
    lock_environment(&mut tx, environment).await?;
    let current = read_console_fleet(&mut *tx, environment).await?;
    if current.mode == FleetMode::Enabled {
        return Ok(Change::Unchanged(current));
    }
    let known = match known_replicas(&mut *tx, environment).await {
        Ok(known) => known,
        Err(e) => {
            tracing::warn!(error = %e, "console fleet preflight could not read heartbeats");
            return Ok(Change::Refused {
                refusal: Refusal::MembershipUnavailable,
                live: None,
            });
        }
    };
    if let Err(refusal) = preflight(&known, expected) {
        return Ok(Change::Refused {
            refusal,
            live: Some(known.live.len()),
        });
    }
    bounded(
        "console fleet write",
        store::enable_console_sessions(&mut tx, environment, current.epoch, actor),
    )
    .await?;
    let after = read_console_fleet(&mut *tx, environment).await?;
    tx.commit()
        .await
        .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(Change::Changed(after))
}

/// `console-fleet disable`: back to the v1.4 login, incrementing the epoch so
/// that no handle issued so far is ever honoured again. Never refused.
pub async fn disable(pool: &sqlx::PgPool, environment: &str, actor: &str) -> Result<Change> {
    let mut tx = pool
        .begin()
        .await
        .map_err(|e| KernelError::Storage(e.to_string()))?;
    lock_environment(&mut tx, environment).await?;
    let current = read_console_fleet(&mut *tx, environment).await?;
    if current.mode == FleetMode::Legacy {
        return Ok(Change::Unchanged(current));
    }
    bounded(
        "console fleet write",
        store::disable_console_sessions(&mut tx, environment, actor),
    )
    .await?;
    let after = read_console_fleet(&mut *tx, environment).await?;
    tx.commit()
        .await
        .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(Change::Changed(after))
}

// ---------------------------------------------------------------------------
// `munarium-server console-fleet`
// ---------------------------------------------------------------------------

const USAGE: &str = "usage: munarium-server console-fleet status [--environment E]\n       \
munarium-server console-fleet enable --expected-replicas N --actor A [--environment E]\n       \
munarium-server console-fleet disable --actor A [--environment E]";

/// Exit status when `enable` is refused by the preflight.
pub const EXIT_REFUSED: i32 = 3;

pub(crate) fn flags(
    args: &[String],
) -> std::result::Result<std::collections::BTreeMap<String, String>, String> {
    let mut out = std::collections::BTreeMap::new();
    let mut it = args.iter();
    while let Some(name) = it.next() {
        let Some(key) = name.strip_prefix("--") else {
            return Err(format!("unexpected argument {name:?}"));
        };
        let Some(value) = it.next() else {
            return Err(format!("--{key} needs a value"));
        };
        if out.insert(key.to_string(), value.clone()).is_some() {
            return Err(format!("--{key} given twice"));
        }
    }
    Ok(out)
}

fn fleet_json(environment: &str, f: &ConsoleFleet) -> serde_json::Value {
    serde_json::json!({
        "environment": environment,
        "mode": f.mode.as_str(),
        "epoch": f.epoch,
        "changed_at": f.changed_at.map(|t| t.to_rfc3339()),
        "changed_by": f.changed_by,
    })
}

fn change_json(environment: &str, change: &Change) -> (i32, serde_json::Value) {
    match change {
        Change::Changed(f) => {
            let mut v = fleet_json(environment, f);
            v["result"] = "changed".into();
            (0, v)
        }
        Change::Unchanged(f) => {
            let mut v = fleet_json(environment, f);
            v["result"] = "unchanged".into();
            (0, v)
        }
        Change::Refused { refusal, live } => (
            EXIT_REFUSED,
            serde_json::json!({
                "environment": environment,
                "result": "refused",
                "reason": refusal.code(),
                "live_replicas": live,
            }),
        ),
    }
}

/// Runs one `console-fleet` command against `pool`. `environment` is the
/// default scope (`MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID`). Returns the exit
/// status and the JSON to print.
pub async fn execute(
    pool: &sqlx::PgPool,
    default_environment: &str,
    args: &[String],
) -> std::result::Result<(i32, String), String> {
    let Some((command, rest)) = args.split_first() else {
        return Err(USAGE.into());
    };
    let flags = flags(rest)?;
    let allowed: &[&str] = match command.as_str() {
        "status" => &["environment"],
        "enable" => &["environment", "expected-replicas", "actor"],
        "disable" => &["environment", "actor"],
        _ => return Err(USAGE.into()),
    };
    if let Some(unknown) = flags.keys().find(|k| !allowed.contains(&k.as_str())) {
        return Err(format!("--{unknown} is not an option of {command}"));
    }
    let environment = flags
        .get("environment")
        .map(String::as_str)
        .unwrap_or(default_environment);
    let actor = || {
        flags
            .get("actor")
            .map(|a| a.trim())
            .filter(|a| !a.is_empty())
            .ok_or_else(|| "--actor is required".to_string())
    };
    let render = |v: serde_json::Value| serde_json::to_string_pretty(&v).unwrap_or_default();
    match command.as_str() {
        "status" => {
            let fleet = read_console_fleet(pool, environment)
                .await
                .map_err(|e| e.to_string())?;
            let mut v = fleet_json(environment, &fleet);
            match known_replicas(pool, environment).await {
                Ok(known) => {
                    v["live_replicas"] = serde_json::json!(known.live);
                    v["unconfirmed_replicas"] = serde_json::json!(known.unconfirmed);
                }
                Err(_) => v["live_replicas"] = "unavailable".into(),
            }
            Ok((0, render(v)))
        }
        "enable" => {
            let actor = actor()?;
            let expected: u32 = flags
                .get("expected-replicas")
                .ok_or("--expected-replicas is required")?
                .parse()
                .map_err(|_| "--expected-replicas must be a positive integer".to_string())?;
            if expected == 0 {
                return Err("--expected-replicas must be a positive integer".into());
            }
            let change = enable(pool, environment, expected, actor)
                .await
                .map_err(|e| e.to_string())?;
            let (code, v) = change_json(environment, &change);
            Ok((code, render(v)))
        }
        "disable" => {
            let actor = actor()?;
            let change = disable(pool, environment, actor)
                .await
                .map_err(|e| e.to_string())?;
            let (code, v) = change_json(environment, &change);
            Ok((code, render(v)))
        }
        _ => Err(USAGE.into()),
    }
}

/// `munarium-server console-fleet ...`: connects to the configured database
/// and exits.
pub async fn run(config: &crate::config::Config, args: &[String]) -> i32 {
    if config.store != crate::config::StoreKind::Postgres {
        eprintln!(
            "console-fleet requires MUNARIUM_STORE=postgres (the memory store is one replica; \
             its MUNARIUM_CONSOLE_SESSIONS setting is the fleet mode)"
        );
        return 2;
    }
    let Some(url) = crate::settings::direct_database_url().or(config.database_url.clone()) else {
        eprintln!("console-fleet requires a database URL");
        return 2;
    };
    let store = match crate::migrate::current_store(&url).await {
        Ok(s) => s,
        Err(e) => {
            eprintln!("console-fleet: {e}");
            return 1;
        }
    };
    let environment = FleetIdentity::from_env().environment();
    match execute(store.pool(), &environment, args).await {
        Ok((code, out)) => {
            println!("{out}");
            code
        }
        Err(e) => {
            eprintln!("console-fleet: {e}");
            2
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn replica(count: u32, capable: bool) -> LiveReplica {
        LiveReplica {
            replica_id: format!("r-{}", uuid::Uuid::new_v4().simple()),
            instance_id: "pod".into(),
            version: "1.5.0".into(),
            plane: "rest".into(),
            replica_count: count,
            capabilities: if capable {
                vec![CAP_CONSOLE_SESSIONS.into()]
            } else {
                Vec::new()
            },
            mcp_generation_policy_sha256: None,
            mcp_tool_sets_file_sha256: None,
            mcp_set_policy_sha256: None,
            seconds_since_heartbeat: 1.0,
        }
    }

    #[tokio::test]
    async fn document_defaults_capability_is_independent_of_console_sessions() {
        let state = crate::providers_api::usage_tests::test_state_with_auth(
            None,
            crate::config::AuthMode::Disabled,
        )
        .await;
        assert!(capabilities(&state)
            .iter()
            .any(|v| v == "document-defaults"));
    }

    fn live(replicas: &[LiveReplica]) -> KnownReplicas {
        KnownReplicas {
            live: replicas.to_vec(),
            unconfirmed: Vec::new(),
        }
    }

    #[test]
    fn the_preflight_requires_capable_replicas_in_the_expected_number() {
        let preflight = |replicas: &[LiveReplica], n| super::preflight(&live(replicas), n);
        let two = [replica(2, true), replica(2, true)];
        assert_eq!(preflight(&two, 2), Ok(()));
        // A v1.4 or silent replica: one heartbeat short.
        assert_eq!(preflight(&two[..1], 2), Err(Refusal::ReplicaShortfall));
        assert_eq!(preflight(&[], 1), Err(Refusal::ReplicaShortfall));
        // More live than expected.
        let three = [replica(2, true), replica(2, true), replica(2, true)];
        assert_eq!(preflight(&three, 2), Err(Refusal::ReplicaExcess));
        // A replica whose environment does not allow sessions.
        let mixed = [replica(2, true), replica(2, false)];
        assert_eq!(
            preflight(&mixed, 2),
            Err(Refusal::ReplicaLacksConsoleSessions)
        );
        // The configured counts are limits for the database, not a promise
        // of how many replicas run now.
        let planned = [replica(8, true), replica(3, true)];
        assert_eq!(preflight(&planned, 2), Ok(()));
        // A replica that disappeared may still serve.
        let silent = KnownReplicas {
            live: two.to_vec(),
            unconfirmed: vec![replica(2, true)],
        };
        assert_eq!(
            super::preflight(&silent, 2),
            Err(Refusal::ReplicaUnconfirmed)
        );
    }

    #[test]
    fn a_change_waits_for_silent_absent_and_older_replicas_by_name() {
        let new = || {
            let mut r = replica(1, true);
            r.capabilities = vec!["wanted".into()];
            r
        };
        let (a, b) = (new(), new());
        let mut known = live(&[a.clone(), b.clone()]);
        assert_eq!(known.obstacle(&a.replica_id, "wanted"), None);
        // More replicas than configured are as good as one.
        known.live.push(new());
        assert_eq!(known.obstacle(&a.replica_id, "wanted"), None);
        assert!(known.obstacle("r-other", "wanted").is_some());
        assert!(known.all_have(&a.replica_id, "wanted"));
        assert!(!known.all_have("r-other", "wanted"));
        let old = replica(1, true);
        known.live.push(old.clone());
        assert!(!known.all_have(&a.replica_id, "wanted"));
        let text = known.obstacle(&a.replica_id, "wanted").unwrap();
        assert!(
            text.contains(&old.replica_id) && text.contains("1.5.0"),
            "{text}"
        );
        let id = |r: Option<&LiveReplica>| r.map(|r| r.replica_id.clone());
        assert_eq!(id(known.without("wanted")), Some(old.replica_id.clone()));
        known.live.pop();
        known.unconfirmed.push(old.clone());
        assert!(!known.all_have(&a.replica_id, "wanted"));
        known.unconfirmed = vec![b.clone()];
        assert!(known.all_have(&a.replica_id, "wanted"));
        known.unconfirmed.push(b.clone());
        assert_eq!(id(known.without("wanted")), None);
        known.unconfirmed.push(old.clone());
        assert_eq!(id(known.without("wanted")), Some(old.replica_id));
        known.unconfirmed.pop();
        let text = known.obstacle(&a.replica_id, "wanted").unwrap();
        assert!(
            text.contains(&format!("confirm-stopped {}", b.replica_id)),
            "{text}"
        );
    }

    #[test]
    fn refusal_codes_are_stable() {
        for (r, code) in [
            (Refusal::MembershipUnavailable, "membership_unavailable"),
            (
                Refusal::ReplicaLacksConsoleSessions,
                "replica_lacks_console_sessions",
            ),
            (Refusal::ReplicaUnconfirmed, "replica_unconfirmed"),
            (Refusal::ReplicaShortfall, "replica_shortfall"),
            (Refusal::ReplicaExcess, "replica_excess"),
        ] {
            assert_eq!(r.code(), code);
        }
    }

    #[test]
    fn no_row_is_the_v1_4_login_at_epoch_zero() {
        assert_eq!(fleet_from(None), ConsoleFleet::default_legacy());
        assert_eq!(fleet_from(None).mode, FleetMode::Legacy);
        assert_eq!(fleet_from(None).epoch, 0);
    }
}

#[cfg(test)]
mod pg_tests {
    //! Heartbeats, the scale report's membership and the cutover against a
    //! real PostgreSQL: several `AppState`s (replicas) over one database, each
    //! test in its own deployment environment. Skipped without
    //! `MUNARIUM_TEST_DATABASE_URL`.
    use super::*;
    use crate::config::AuthMode;
    use crate::console_sessions::ConsoleSessionSettings;
    use tower::ServiceExt;

    pub(super) fn url() -> Option<String> {
        let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").ok();
        if url.is_none() {
            eprintln!("unavailable: isolated PostgreSQL required");
        }
        url
    }

    pub(super) fn environment() -> String {
        format!("fleet-test-{}", uuid::Uuid::new_v4().simple())
    }

    /// A replica in `env` configured with `count` and, when `sessions`,
    /// `MUNARIUM_CONSOLE_SESSIONS=enabled`.
    pub(super) async fn replica(url: &str, env: &str, count: u32, sessions: bool) -> Arc<AppState> {
        let base = crate::providers_api::usage_tests::test_state_with_auth(
            Some(url.to_string()),
            AuthMode::Static(vec![(
                "admin".into(),
                "fleet".into(),
                crate::config::StaticRole::Mgmt,
            )]),
        )
        .await;
        let mut config = base.config.clone();
        config.replica_count = count;
        config.source_store = crate::config::SourceStoreConfig::Pg;
        let settings = if sessions {
            ConsoleSessionSettings::enabled()
        } else {
            ConsoleSessionSettings::default()
        };
        let state = AppState::new_with_console(config, settings)
            .await
            .expect("state");
        state.fleet.set_environment(env);
        state
    }

    /// The heartbeat of `replica` expired `ago` seconds ago.
    pub(super) async fn expire(pool: &sqlx::PgPool, env: &str, replica: &AppState, ago: i64) {
        sqlx::query(
            "UPDATE server_replica_heartbeats
                SET last_seen_at = now() - make_interval(secs => $3::double precision + 45),
                    expires_at = now() - make_interval(secs => $3::double precision)
              WHERE environment_id = $1 AND replica_id = $2",
        )
        .bind(env)
        .bind(&replica.fleet.replica_id)
        .bind(ago as f64)
        .execute(pool)
        .await
        .unwrap();
    }

    async fn rows(pool: &sqlx::PgPool, env: &str) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM server_replica_heartbeats WHERE environment_id = $1",
        )
        .bind(env)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    /// A heartbeat is live until its expiry by the database clock; an
    /// expired row is unconfirmed for 10 minutes and then deleted.
    /// Rows record the replica's version, plane, count and capabilities,
    /// and another environment's rows are never counted.
    #[tokio::test]
    async fn heartbeats_expire_are_pruned_and_stay_in_their_environment() {
        let Some(url) = url() else { return };
        let env = environment();
        let a = replica(&url, &env, 2, true).await;
        let b = replica(&url, &env, 2, false).await;
        let elsewhere = replica(&url, &environment(), 2, true).await;
        let pool = a.pg_pool().unwrap().clone();
        for r in [&a, &b, &elsewhere] {
            beat(r).await.unwrap();
        }
        // A second beat renews, never duplicates.
        beat(&a).await.unwrap();
        let live = live_replicas(&a).await.unwrap();
        assert_eq!(live.len(), 2, "{live:?}");
        let mine = live
            .iter()
            .find(|r| r.replica_id == a.fleet.replica_id)
            .unwrap();
        assert_eq!(
            (
                mine.version.as_str(),
                mine.plane.as_str(),
                mine.replica_count
            ),
            (env!("CARGO_PKG_VERSION"), "rest", 2)
        );
        assert!(mine.supports_console_sessions());
        let theirs = live
            .iter()
            .find(|r| r.replica_id == b.fleet.replica_id)
            .unwrap();
        assert!(!theirs.supports_console_sessions());
        assert_eq!(
            theirs.capabilities,
            [
                CAP_VOCABULARY,
                CAP_INDEX_PARTS,
                munarium_store_pg::session_ranges::CAPABILITY,
                munarium_store_pg::claim_parts::CAPABILITY,
                CAP_CHANGED_ROWS,
                CAP_VOCABULARY_FINGERPRINT,
                CAP_BULK_PARTS,
                CAP_LARGE_DOCUMENTS,
                CAP_INDEX_REMOVAL,
                crate::document_adoption::CAPABILITY,
                munarium_store_pg::original_writers::CAPABILITY,
                munarium_store_pg::original_writers::TRACKING,
                "original-switch-v1",
                "original-store-pg"
            ]
        );
        let reported: (i64, i64, bool, bool, String, String) = sqlx::query_as(
            "SELECT document_pool_bytes, document_worker_bytes, running_larger_workers,
                    running_larger_cache, document_worker_identity, document_next_identity
               FROM server_replica_heartbeats WHERE environment_id=$1 AND replica_id=$2",
        )
        .bind(&env)
        .bind(&a.fleet.replica_id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(reported.0, a.memory.limit as i64);
        assert_eq!(reported.2, a.extraction.larger_workers);
        assert_eq!(reported.3, a.extraction.larger_cache);
        if let crate::config::PdfExtractionConfig::Inline = a.extraction.pdf_extraction {
            assert_eq!(reported.1, 0);
            assert_eq!(reported.4, "pdf-text@1");
            assert_eq!(reported.5, reported.4);
        }
        assert!(mine.seconds_since_heartbeat < HEARTBEAT_TTL_SECS as f64);

        // Expired: no longer live, and known for 10 minutes...
        expire(&pool, &env, &b, 590).await;
        beat(&a).await.unwrap();
        assert_eq!(rows(&pool, &env).await, 2);
        let now = known(&a).await.unwrap();
        assert_eq!((now.live.len(), now.unconfirmed.len()), (1, 1));
        assert_eq!(now.live[0].replica_id, a.fleet.replica_id);
        assert_eq!(now.unconfirmed[0].replica_id, b.fleet.replica_id);
        // ...and deleted by the next heartbeat after that.
        expire(&pool, &env, &b, 601).await;
        assert!(known(&a).await.unwrap().unconfirmed.is_empty());
        beat(&a).await.unwrap();
        assert_eq!(rows(&pool, &env).await, 1);
        // The expiry is HEARTBEAT_TTL_SECS ahead on the database clock.
        let ahead: f64 = sqlx::query_scalar(
            "SELECT EXTRACT(EPOCH FROM expires_at - now())::float8
               FROM server_replica_heartbeats WHERE environment_id = $1",
        )
        .bind(&env)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(
            ahead > (HEARTBEAT_TTL_SECS - 10) as f64 && ahead <= HEARTBEAT_TTL_SECS as f64,
            "{ahead}"
        );
        // A replica that beats again is live again.
        beat(&b).await.unwrap();
        assert_eq!(live_replicas(&a).await.unwrap().len(), 2);
    }

    /// SCALE-3: the report counts live replicas against the configured count
    /// and warns only when more are live; the route carries the same.
    #[tokio::test]
    async fn the_scale_report_compares_live_with_configured_replicas() {
        let Some(url) = url() else { return };
        let env = environment();
        let a = replica(&url, &env, 2, true).await;
        let b = replica(&url, &env, 2, true).await;
        let c = replica(&url, &env, 2, false).await;
        let pool = a.pg_pool().unwrap().clone();

        // Nothing has beaten yet: observed, zero live (not unavailable).
        let r = crate::scale_diagnostics::op_scale_report(&a, "fleet").await;
        assert_eq!(r.observed_replicas, Some(0));
        assert_eq!(r.replica_membership.status, "observed");

        beat(&a).await.unwrap();
        let r = crate::scale_diagnostics::op_scale_report(&a, "fleet").await;
        assert_eq!((r.observed_replicas, r.replica_count), (Some(1), 2));
        assert_eq!(r.replica_membership.exceeds_configured, Some(false));
        assert_eq!(r.replica_membership.environment_id, env);

        beat(&b).await.unwrap();
        beat(&c).await.unwrap();
        let resp = crate::rest::router(a.clone())
            .oneshot(
                axum::http::Request::get("/v1/reports/scale")
                    .header("authorization", "Bearer admin")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), axum::http::StatusCode::OK);
        let body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(resp.into_body(), 1_000_000)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(body["observed_replicas"], 3, "{body}");
        assert_eq!(body["replica_count"], 2);
        assert_eq!(body["replica_membership"]["exceeds_configured"], true);
        assert_eq!(
            body["replica_membership"]["replicas"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
        let html = crate::scale_diagnostics::health_section(
            &crate::scale_diagnostics::op_scale_report(&a, "fleet").await,
        );
        assert!(html.contains("warning: 3 replicas are live"), "{html}");

        // One stops: back within the configured count, and it is named.
        expire(&pool, &env, &c, 1).await;
        let r = crate::scale_diagnostics::op_scale_report(&b, "fleet").await;
        assert_eq!(r.observed_replicas, Some(2));
        assert_eq!(r.replica_membership.exceeds_configured, Some(false));
        assert_eq!(r.replica_membership.unconfirmed.len(), 1);
        let html = crate::scale_diagnostics::health_section(&r);
        assert!(html.contains(&c.fleet.replica_id), "{html}");
        assert!(html.contains("without signing off"), "{html}");
    }

    /// A heartbeat read that fails is unavailable with a null count, never 0.
    #[tokio::test]
    async fn an_unreachable_database_makes_membership_unavailable() {
        // Port 1 on loopback refuses at once; no database is needed.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
            .unwrap();
        let read = known_replicas(&pool, "env").await;
        assert!(read.is_err());
        let m =
            crate::scale_diagnostics::membership_report("env".into(), 2, None, None, None, read);
        assert_eq!(m.status, "unavailable");
        assert_eq!(m.exceeds_configured, None);
        assert!(m.replicas.is_empty());
        // The cutover cannot proceed either: nothing is written.
        assert!(enable(&pool, "env", 1, "op").await.is_err());
        assert!(read_console_fleet(&pool, "env").await.is_err());
    }

    fn refused(change: Change) -> Refusal {
        match change {
            Change::Refused { refusal, .. } => refusal,
            other => panic!("expected a refusal, got {other:?}"),
        }
    }

    /// LOGIN1 preflight: enabling is refused while a live replica lacks the
    /// session capability, while one is unconfirmed, while fewer replicas are
    /// live than expected (a v1.4 or unknown replica) or while more are live;
    /// it succeeds once every live replica is capable and the number matches.
    /// A refusal writes nothing.
    #[tokio::test]
    async fn the_cutover_is_refused_until_every_expected_replica_is_capable() {
        let Some(url) = url() else { return };
        let env = environment();
        let a = replica(&url, &env, 2, true).await;
        let legacy = replica(&url, &env, 2, false).await;
        let pool = a.pg_pool().unwrap().clone();

        // Default: no row is the v1.4 login at epoch 0.
        assert_eq!(
            read_console_fleet(&pool, &env).await.unwrap(),
            ConsoleFleet::default_legacy()
        );
        // No heartbeat at all: every expected replica is missing.
        assert_eq!(
            refused(enable(&pool, &env, 2, "op").await.unwrap()),
            Refusal::ReplicaShortfall
        );
        beat(&a).await.unwrap();
        // One live, two expected: the other may be a v1.4 replica.
        assert_eq!(
            refused(enable(&pool, &env, 2, "op").await.unwrap()),
            Refusal::ReplicaShortfall
        );
        // A live replica whose setting does not allow sessions.
        beat(&legacy).await.unwrap();
        assert_eq!(
            refused(enable(&pool, &env, 2, "op").await.unwrap()),
            Refusal::ReplicaLacksConsoleSessions
        );
        let b = replica(&url, &env, 2, true).await;
        beat(&b).await.unwrap();
        // It disappears: it may still serve the earlier login.
        expire(&pool, &env, &legacy, 1).await;
        assert_eq!(
            refused(enable(&pool, &env, 2, "op").await.unwrap()),
            Refusal::ReplicaUnconfirmed
        );
        sign_off(&legacy).await;
        // The operator expects one more than report.
        assert_eq!(
            refused(enable(&pool, &env, 3, "op").await.unwrap()),
            Refusal::ReplicaShortfall
        );
        // A third capable replica: more live than expected.
        let c = replica(&url, &env, 2, true).await;
        beat(&c).await.unwrap();
        assert_eq!(
            refused(enable(&pool, &env, 2, "op").await.unwrap()),
            Refusal::ReplicaExcess
        );
        // Replicas that stopped in order are missing at once.
        sign_off(&c).await;
        sign_off(&b).await;
        assert_eq!(
            refused(enable(&pool, &env, 2, "op").await.unwrap()),
            Refusal::ReplicaShortfall
        );
        let count: i64 =
            sqlx::query_scalar("SELECT count(*) FROM console_fleet_mode WHERE environment_id = $1")
                .bind(&env)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(count, 0, "refusals write nothing");

        // Every live replica capable and the count matches: enabled.
        beat(&b).await.unwrap();
        match enable(&pool, &env, 2, "op").await.unwrap() {
            Change::Changed(f) => {
                assert_eq!((f.mode, f.epoch), (FleetMode::Enabled, 0));
                assert_eq!(f.changed_by.as_deref(), Some("op"));
            }
            other => panic!("{other:?}"),
        }
        assert!(matches!(
            enable(&pool, &env, 2, "op").await.unwrap(),
            Change::Unchanged(_)
        ));
        assert_eq!(session_epoch(&a).await.unwrap(), Some(0));
        // The per-replica upper bound: a replica whose setting is legacy
        // never serves sessions, whatever the fleet mode.
        assert_eq!(session_epoch(&legacy).await.unwrap(), None);

        // Rollback bumps the epoch; a second disable changes nothing.
        match disable(&pool, &env, "op").await.unwrap() {
            Change::Changed(f) => assert_eq!((f.mode, f.epoch), (FleetMode::Legacy, 1)),
            other => panic!("{other:?}"),
        }
        assert_eq!(session_epoch(&a).await.unwrap(), None);
        match disable(&pool, &env, "op").await.unwrap() {
            Change::Unchanged(f) => assert_eq!(f.epoch, 1),
            other => panic!("{other:?}"),
        }
        // Re-enabled at the new epoch.
        match enable(&pool, &env, 2, "op").await.unwrap() {
            Change::Changed(f) => assert_eq!((f.mode, f.epoch), (FleetMode::Enabled, 1)),
            other => panic!("{other:?}"),
        }
        assert_eq!(session_epoch(&b).await.unwrap(), Some(1));
        // Another environment in the same database is untouched.
        let other = environment();
        assert_eq!(
            read_console_fleet(&pool, &other).await.unwrap(),
            ConsoleFleet::default_legacy()
        );
    }

    /// The `console-fleet` command: its JSON, the refusal exit status and
    /// code, and argument validation.
    #[tokio::test]
    async fn the_console_fleet_command_reports_changes_and_refusals() {
        let Some(url) = url() else { return };
        let env = environment();
        let a = replica(&url, &env, 1, true).await;
        let pool = a.pg_pool().unwrap().clone();
        let args = |s: &str| s.split_whitespace().map(String::from).collect::<Vec<_>>();

        let (code, out) = execute(&pool, &env, &args("status")).await.unwrap();
        assert_eq!(code, 0);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            (v["mode"].as_str(), v["epoch"].as_i64()),
            (Some("legacy"), Some(0))
        );
        assert_eq!(v["live_replicas"], serde_json::json!([]));

        let (code, out) = execute(
            &pool,
            &env,
            &args("enable --expected-replicas 1 --actor op"),
        )
        .await
        .unwrap();
        assert_eq!(code, EXIT_REFUSED);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["result"], "refused");
        assert_eq!(v["reason"], "replica_shortfall");
        assert_eq!(v["live_replicas"], 0);

        beat(&a).await.unwrap();
        let (code, out) = execute(
            &pool,
            &env,
            &args("enable --expected-replicas 1 --actor op"),
        )
        .await
        .unwrap();
        assert_eq!(code, 0, "{out}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            (v["result"].as_str(), v["mode"].as_str()),
            (Some("changed"), Some("enabled"))
        );
        let (_, out) = execute(&pool, &env, &args("status")).await.unwrap();
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            v["live_replicas"][0]["replica_id"],
            a.fleet.replica_id.as_str()
        );

        let (code, out) = execute(
            &pool,
            "unused",
            &args(&format!("disable --actor op --environment {env}")),
        )
        .await
        .unwrap();
        assert_eq!(code, 0);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            (v["mode"].as_str(), v["epoch"].as_i64()),
            (Some("legacy"), Some(1))
        );

        for bad in [
            "",
            "flip",
            "enable --actor op",
            "enable --expected-replicas 0 --actor op",
            "enable --expected-replicas two --actor op",
            "enable --expected-replicas 1",
            "disable",
            "disable --actor op --force yes",
            "status extra",
        ] {
            assert!(execute(&pool, &env, &args(bad)).await.is_err(), "{bad:?}");
        }
    }
}
