// SPDX-License-Identifier: Apache-2.0
//! Agreement between a change that every Server must support and the Servers
//! that start or return while it is made.
//!
//! The change takes the lock of its environment before it reads the
//! heartbeats and keeps it until it commits. A Server commits its heartbeat
//! first and then takes the lock shared to read what is required of it. So
//! either the change sees the Server or the Server sees the change.
use chrono::{DateTime, Utc};
use munarium_core::Result;
use sqlx::{PgConnection, PgExecutor, PgPool};

/// A Server that stopped reporting and did not sign off may still serve for
/// this long. Every change that it must support waits for it.
pub const UNCONFIRMED_SECS: i64 = 600;

pub async fn lock_for_change(db: &mut PgConnection, environment: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('replicas/' || $1,0))")
        .bind(environment)
        .execute(db)
        .await
        .map_err(crate::storage_err)?;
    Ok(())
}

pub async fn lock_for_check(db: &mut PgConnection, environment: &str) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock_shared(hashtextextended('replicas/' || $1,0))")
        .bind(environment)
        .execute(db)
        .await
        .map_err(crate::storage_err)?;
    Ok(())
}

/// What a Server reports about itself.
pub struct Heartbeat {
    pub environment: String,
    pub replica_id: String,
    pub instance_id: String,
    pub version: String,
    pub plane: String,
    pub replica_count: i32,
    pub capabilities: Vec<String>,
    pub mcp_generation_policy_sha256: Option<String>,
    pub mcp_tool_sets_file_sha256: Option<String>,
    pub mcp_set_policy_sha256: Option<String>,
    /// How long it stays live, by the clock of the database.
    pub seconds: i64,
    pub document_pool_bytes: Option<i64>,
    pub document_worker_bytes: Option<i64>,
    pub document_worker_identity: String,
    pub document_next_identity: Option<String>,
    pub running_larger_cache: bool,
    pub running_larger_workers: bool,
}

/// Returns whether the previous heartbeat was still live until now. If it was
/// not, a change may have been made without this Server. An error means that
/// nothing was written, or that the write was not confirmed.
pub async fn beat(upkeep: &PgPool, heartbeat: Heartbeat) -> Result<bool> {
    let statement = sqlx::query_scalar(
        "WITH previous AS (
             SELECT expires_at > now() AS live FROM server_replica_heartbeats
              WHERE environment_id=$1 AND replica_id=$2)
         INSERT INTO server_replica_heartbeats
             (environment_id, replica_id, instance_id, version, plane, replica_count,
              capabilities, mcp_generation_policy_sha256, mcp_tool_sets_file_sha256,
              mcp_set_policy_sha256, started_at, last_seen_at, expires_at,
              document_pool_bytes, document_worker_bytes, document_worker_identity,
              document_next_identity, running_larger_cache, running_larger_workers)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, now(), now(),
                 now() + make_interval(secs => $11::double precision),$12,$13,$14,$15,$16,$17)
         ON CONFLICT (environment_id, replica_id) DO UPDATE SET
             instance_id = EXCLUDED.instance_id,
             version = EXCLUDED.version,
             plane = EXCLUDED.plane,
             replica_count = EXCLUDED.replica_count,
             capabilities = EXCLUDED.capabilities,
             document_pool_bytes = EXCLUDED.document_pool_bytes,
             document_worker_bytes = EXCLUDED.document_worker_bytes,
             document_worker_identity = EXCLUDED.document_worker_identity,
             document_next_identity = EXCLUDED.document_next_identity,
             running_larger_cache = EXCLUDED.running_larger_cache,
             running_larger_workers = EXCLUDED.running_larger_workers,
             mcp_generation_policy_sha256 = EXCLUDED.mcp_generation_policy_sha256,
             mcp_set_policy_sha256 = EXCLUDED.mcp_set_policy_sha256,
             mcp_tool_sets_file_sha256 = EXCLUDED.mcp_tool_sets_file_sha256,
             last_seen_at = now(),
             expires_at = EXCLUDED.expires_at
         RETURNING COALESCE((SELECT live FROM previous), false)",
    )
    .bind(heartbeat.environment)
    .bind(heartbeat.replica_id)
    .bind(heartbeat.instance_id)
    .bind(heartbeat.version)
    .bind(heartbeat.plane)
    .bind(heartbeat.replica_count)
    .bind(heartbeat.capabilities)
    .bind(heartbeat.mcp_generation_policy_sha256)
    .bind(heartbeat.mcp_tool_sets_file_sha256)
    .bind(heartbeat.mcp_set_policy_sha256)
    .bind(heartbeat.seconds as f64)
    .bind(heartbeat.document_pool_bytes)
    .bind(heartbeat.document_worker_bytes)
    .bind(heartbeat.document_worker_identity)
    .bind(heartbeat.document_next_identity)
    .bind(heartbeat.running_larger_cache)
    .bind(heartbeat.running_larger_workers);
    crate::upkeep::scalar_limiting_locks(upkeep, statement)
        .await
        .map_err(crate::storage_err)
}

/// File mount checks span every environment on this catalog. The database
/// assigns started_at on the first heartbeat and preserves it on renewal.
pub type FilePeer = (String, String, Vec<String>);

pub async fn file_peers(pool: &sqlx::PgPool, grace: i64) -> Option<Vec<FilePeer>> {
    let query = sqlx::query_scalar::<_, sqlx::types::Json<Vec<FilePeer>>>(
        "SELECT coalesce(jsonb_agg(jsonb_build_array(replica_id,instance_id,capabilities)
         ORDER BY started_at, replica_id COLLATE \"C\"),'[]'::jsonb) FROM server_replica_heartbeats
         WHERE expires_at>statement_timestamp()-make_interval(secs=>$1::double precision)",
    )
    .bind(grace as f64);
    crate::upkeep::scalar(pool, query).await.ok().map(|v| v.0)
}

/// Removes heartbeats of Servers that count as gone.
pub async fn prune(upkeep: &PgPool, environment: &str) -> Result<()> {
    let statement = sqlx::query(
        "DELETE FROM server_replica_heartbeats
          WHERE environment_id = $1
            AND expires_at <= now() - make_interval(secs => $2::double precision)",
    )
    .bind(environment)
    .bind(UNCONFIRMED_SECS as f64);
    crate::upkeep::execute(upkeep, statement)
        .await
        .map_err(crate::storage_err)?;
    Ok(())
}

/// Removes the Server's own heartbeat after it has stopped serving.
pub async fn sign_off(upkeep: &PgPool, environment: &str, replica: &str) -> Result<()> {
    let statement = sqlx::query(
        "DELETE FROM server_replica_heartbeats WHERE environment_id=$1 AND replica_id=$2",
    )
    .bind(environment)
    .bind(replica);
    crate::upkeep::execute(upkeep, statement)
        .await
        .map_err(crate::storage_err)?;
    Ok(())
}

#[derive(Debug, PartialEq, Eq)]
pub enum Confirmation {
    Recorded,
    /// It reports and may serve requests.
    Live,
    Unknown,
}

/// Records that an operator has seen a Server stopped and removes its
/// heartbeat. A Server that still reports is never removed.
pub async fn confirm_stopped(
    pool: &PgPool,
    environment: &str,
    replica: &str,
    actor: &str,
) -> Result<Confirmation> {
    let mut tx = pool.begin().await.map_err(crate::storage_err)?;
    let live: Option<bool> = sqlx::query_scalar(
        "SELECT expires_at>clock_timestamp() FROM server_replica_heartbeats
          WHERE environment_id=$1 AND replica_id=$2 FOR UPDATE",
    )
    .bind(environment)
    .bind(replica)
    .fetch_optional(&mut *tx)
    .await
    .map_err(crate::storage_err)?;
    match live {
        None => return Ok(Confirmation::Unknown),
        Some(true) => return Ok(Confirmation::Live),
        Some(false) => {}
    }
    sqlx::query(
        "WITH stopped AS (
             DELETE FROM server_replica_heartbeats WHERE environment_id=$1 AND replica_id=$2
             RETURNING environment_id,replica_id,instance_id,version,last_seen_at)
         INSERT INTO server_replica_confirmations
             (confirmed_by,environment_id,replica_id,instance_id,version,last_seen_at)
         SELECT $3,* FROM stopped",
    )
    .bind(environment)
    .bind(replica)
    .bind(actor)
    .execute(&mut *tx)
    .await
    .map_err(crate::storage_err)?;
    tx.commit().await.map_err(crate::storage_err)?;
    Ok(Confirmation::Recorded)
}

/// A Server whose heartbeat is live or expired a short time ago.
#[derive(sqlx::FromRow)]
pub struct KnownReplica {
    pub replica_id: String,
    pub instance_id: String,
    pub version: String,
    pub plane: String,
    pub replica_count: i32,
    pub capabilities: Vec<String>,
    pub seconds_since_heartbeat: f64,
    pub mcp_generation_policy_sha256: Option<String>,
    pub mcp_tool_sets_file_sha256: Option<String>,
    pub mcp_set_policy_sha256: Option<String>,
    pub live: bool,
}

/// The Servers that count as present. Inside a transaction each call sees the
/// present time, not the time of its start. The caller sets the time limit of
/// this and of the following calls.
pub async fn known(
    exec: impl PgExecutor<'_>,
    environment: &str,
) -> sqlx::Result<Vec<KnownReplica>> {
    sqlx::query_as(
        "SELECT replica_id, instance_id, version, plane, replica_count, capabilities,
                GREATEST(EXTRACT(EPOCH FROM statement_timestamp() - last_seen_at), 0)::float8
                    AS seconds_since_heartbeat,
                mcp_generation_policy_sha256, mcp_tool_sets_file_sha256, mcp_set_policy_sha256,
                expires_at > statement_timestamp() AS live
           FROM server_replica_heartbeats
          WHERE environment_id = $1
            AND expires_at > statement_timestamp() - make_interval(secs => $2::double precision)
          ORDER BY instance_id, replica_id",
    )
    .bind(environment)
    .bind(UNCONFIRMED_SECS as f64)
    .fetch_all(exec)
    .await
}

/// Whether this replica is live and every live replica has loaded the MCP
/// generation policy with this digest.
pub async fn agree_on_generation_policy(
    pool: &PgPool,
    environment: &str,
    replica_id: &str,
    digest: &str,
) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT COALESCE(bool_or(replica_id = $2) AND
                 bool_and(mcp_generation_policy_sha256 IS NOT DISTINCT FROM $3), false)
           FROM server_replica_heartbeats
          WHERE environment_id = $1 AND expires_at > now()",
    )
    .bind(environment)
    .bind(replica_id)
    .bind(digest)
    .fetch_one(pool)
    .await
}

/// The stored console login mode. No row means the v1.4 login at epoch 0.
#[derive(sqlx::FromRow)]
pub struct ConsoleMode {
    /// `legacy` or `enabled`, by a constraint of the table.
    pub mode: String,
    pub epoch: i64,
    pub changed_at: DateTime<Utc>,
    pub changed_by: String,
}

pub async fn console_mode(
    exec: impl PgExecutor<'_>,
    environment: &str,
) -> sqlx::Result<Option<ConsoleMode>> {
    sqlx::query_as(
        "SELECT mode, epoch, changed_at, changed_by
           FROM console_fleet_mode WHERE environment_id = $1",
    )
    .bind(environment)
    .fetch_optional(exec)
    .await
}

/// Serialize the changes to one environment's mode until the transaction ends.
pub async fn lock_console_mode(tx: &mut PgConnection, environment: &str) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('munarium-console-fleet:' || $1))")
        .bind(environment)
        .execute(tx)
        .await?;
    Ok(())
}

/// Record `enabled`. Only a first record takes the epoch.
pub async fn enable_console_sessions(
    tx: &mut PgConnection,
    environment: &str,
    epoch: i64,
    actor: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO console_fleet_mode (environment_id, mode, epoch, changed_at, changed_by)
         VALUES ($1, 'enabled', $2, now(), $3)
         ON CONFLICT (environment_id) DO UPDATE SET
             mode = 'enabled', changed_at = now(), changed_by = EXCLUDED.changed_by",
    )
    .bind(environment)
    .bind(epoch)
    .bind(actor)
    .execute(tx)
    .await?;
    Ok(())
}

/// Record `legacy` at the next epoch, which ends every session so far.
pub async fn disable_console_sessions(
    tx: &mut PgConnection,
    environment: &str,
    actor: &str,
) -> sqlx::Result<()> {
    sqlx::query(
        "UPDATE console_fleet_mode
            SET mode = 'legacy', epoch = epoch + 1, changed_at = now(), changed_by = $2
          WHERE environment_id = $1",
    )
    .bind(environment)
    .bind(actor)
    .execute(tx)
    .await?;
    Ok(())
}
