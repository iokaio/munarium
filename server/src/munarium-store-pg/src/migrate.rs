// SPDX-License-Identifier: Apache-2.0
//! Brings a database to the schema of this program.
//!
//! Servers start together, and a deployer can run the command `migrate`
//! beside them. One lock lets a single process change the schema; the others
//! wait for it and then find nothing left to do.
//!
//! A migration needs some tables for itself. While it waits for one, every
//! later request for that table waits behind it. So each wait is short, and
//! the migration starts again after a pause in which those requests pass.

use crate::{session, storage_err};
use munarium_core::{KernelError, Result};
use sqlx::{
    migrate::{Migrate, MigrateError, Migration, Migrator},
    Executor, PgConnection,
};
use std::time::{Duration, Instant};

static MIGRATIONS: Migrator = sqlx::migrate!("./migrations");

/// How long a migration waits for a lock unless the caller, the role, the
/// database or the connection string names another time.
pub const LOCK_WAIT: Duration = Duration::from_secs(2);

/// The time for requests between two attempts.
const PAUSE: Duration = Duration::from_secs(5);

/// How often a process that waits for another one says so.
const WAIT_REPORT: Duration = Duration::from_secs(30);

/// Migrations whose time grows with the rows of existing tables.
const GROWING: [(i64, &[&str]); 13] = [
    (104, &["mcp_invocations"]),
    (114, &["mcp_operations"]),
    (
        116,
        &[
            "runbook_runs",
            "index_build_jobs",
            "command_receipts",
            "mcp_operations",
        ],
    ),
    (118, &["gate_findings"]),
    (121, &["access_tokens"]),
    (125, &["extraction_cache"]),
    (127, &["bulk_upload_files"]),
    (138, &["runbook_runs"]),
    (142, &["interactions"]),
    (
        145,
        &["lineage_heads", "anchors", "promises", "mesh_counters"],
    ),
    (157, &["source_retention"]),
    (161, &["retrieval_node_snapshots"]),
    (162, &["access_tokens", "idempotency_keys"]),
];

/// A table that a pending migration reads as a whole.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Table {
    pub migration: i64,
    pub table: &'static str,
    pub bytes: i64,
    /// More than `effective_cache_size`, so most of it comes from the disk.
    pub larger_than_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Status {
    /// Migrations that this database has.
    pub applied: usize,
    /// Migrations that it lacks, oldest first.
    pub pending: Vec<i64>,
    pub tables: Vec<Table>,
}

impl Status {
    /// An earlier release made this database.
    pub fn needs_update(&self) -> bool {
        self.applied > 0 && !self.pending.is_empty()
    }
}

fn migrate_err(error: MigrateError) -> KernelError {
    KernelError::Storage(error.to_string())
}

/// What is left to do. Changes nothing, and refuses what [`run`] refuses.
pub async fn status(conn: &mut PgConnection) -> Result<Status> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('_sqlx_migrations') IS NOT NULL")
        .fetch_one(&mut *conn)
        .await
        .map_err(storage_err)?;
    let applied = if exists {
        if let Some(version) = conn.dirty_version().await.map_err(migrate_err)? {
            return Err(migrate_err(MigrateError::Dirty(version)));
        }
        conn.list_applied_migrations().await.map_err(migrate_err)?
    } else {
        Vec::new()
    };
    for row in &applied {
        let Some(known) = MIGRATIONS.iter().find(|m| m.version == row.version) else {
            return Err(migrate_err(MigrateError::VersionMissing(row.version)));
        };
        if known.checksum != row.checksum {
            return Err(migrate_err(MigrateError::VersionMismatch(row.version)));
        }
    }
    let pending: Vec<i64> = MIGRATIONS
        .iter()
        .map(|m| m.version)
        .filter(|version| applied.iter().all(|row| row.version != *version))
        .collect();
    let mut tables = Vec::new();
    for (migration, names) in GROWING {
        if !pending.contains(&migration) {
            continue;
        }
        for table in names {
            let (bytes, larger_than_cache) = size(conn, table).await.map_err(storage_err)?;
            tables.push(Table {
                migration,
                table,
                bytes,
                larger_than_cache,
            });
        }
    }
    Ok(Status {
        applied: applied.len(),
        pending,
        tables,
    })
}

/// The rows of a table without indexes and values stored apart, as a scan
/// reads it. Zero if there is no such table.
async fn size(conn: &mut PgConnection, table: &str) -> sqlx::Result<(i64, bool)> {
    sqlx::query_as(
        "SELECT bytes, bytes > pg_size_bytes(current_setting('effective_cache_size'))
           FROM (SELECT coalesce(
               (SELECT sum(pg_relation_size(relid))::bigint FROM pg_partition_tree(to_regclass($1))),
               pg_relation_size(to_regclass($1)), 0) AS bytes) AS t",
    )
    .bind(table)
    .fetch_one(conn)
    .await
}

/// Whether this database has every migration of this program.
pub async fn complete(conn: &mut PgConnection) -> Result<bool> {
    Ok(status(conn).await?.pending.is_empty())
}

/// Applies what is pending and returns what it found at the start.
/// `lock_wait` overrides every other limit for one wait; zero is no limit.
///
/// Waiting for the other process and a long migration may take any time. Only
/// a client that vanishes between two migrations loses the lock.
pub async fn run(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<Status> {
    let result = run_locked(conn, lock_wait).await;
    let reset = conn
        .execute("RESET idle_session_timeout; RESET lock_timeout")
        .await;
    let status = result?;
    reset.map_err(storage_err)?;
    Ok(status)
}

async fn run_locked(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<Status> {
    session::check_version(conn).await.map_err(storage_err)?;
    session::limit_idle_session(conn, session::IDLE_TRANSACTION)
        .await
        .map_err(storage_err)?;
    // A limit of the role or the database is for tables, not for this lock.
    set_lock_timeout(conn, Duration::ZERO)
        .await
        .map_err(storage_err)?;
    lock(conn).await.map_err(migrate_err)?;
    let result = apply_pending(conn, lock_wait).await;
    let unlocked = conn.unlock().await.map_err(migrate_err);
    let status = result?;
    unlocked?;
    Ok(status)
}

async fn lock(conn: &mut PgConnection) -> std::result::Result<(), MigrateError> {
    let start = Instant::now();
    let mut lock = conn.lock();
    loop {
        match tokio::time::timeout(WAIT_REPORT, &mut lock).await {
            Ok(result) => return result,
            Err(_) => tracing::info!(
                seconds = start.elapsed().as_secs(),
                "waiting for another process that migrates this database"
            ),
        }
    }
}

async fn apply_pending(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<Status> {
    conn.execute("RESET lock_timeout")
        .await
        .map_err(storage_err)?;
    conn.ensure_migrations_table().await.map_err(migrate_err)?;
    let status = status(conn).await?;
    if status.pending.is_empty() {
        return Ok(status);
    }
    update(conn, lock_wait, &status).await?;
    Ok(status)
}

async fn update(
    conn: &mut PgConnection,
    lock_wait: Option<Duration>,
    status: &Status,
) -> Result<()> {
    if status.needs_update() {
        tracing::info!(
            applied = status.applied,
            pending = status.pending.len(),
            "updating a database of an earlier release; once the first migration is applied, \
             Servers of that release can no longer start on it"
        );
        for t in &status.tables {
            if t.larger_than_cache {
                tracing::warn!(
                    migration = t.migration,
                    table = t.table,
                    bytes = t.bytes,
                    "this migration reads a table that is larger than effective_cache_size and \
                     can take long"
                );
            } else {
                tracing::info!(
                    migration = t.migration,
                    table = t.table,
                    bytes = t.bytes,
                    "a table that a migration reads as a whole"
                );
            }
        }
    }
    limit_wait(conn, lock_wait).await?;
    for migration in MIGRATIONS.iter() {
        if status.pending.contains(&migration.version) {
            apply(conn, migration, status.needs_update()).await?;
        }
    }
    Ok(())
}

/// Sets the longest wait for a lock in this session: that of the caller, or
/// that of the role, the database or the connection string, or [`LOCK_WAIT`].
async fn limit_wait(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<()> {
    if let Some(wait) = lock_wait {
        return set_lock_timeout(conn, wait).await.map_err(storage_err);
    }
    sqlx::query(
        "SELECT set_config('lock_timeout', $1, false)
           FROM pg_settings WHERE name = 'lock_timeout' AND setting = '0'",
    )
    .bind(LOCK_WAIT.as_millis().to_string())
    .execute(conn)
    .await
    .map_err(storage_err)?;
    Ok(())
}

async fn set_lock_timeout(conn: &mut PgConnection, wait: Duration) -> sqlx::Result<()> {
    sqlx::query("SELECT set_config('lock_timeout', $1, false)")
        .bind(wait.as_millis().to_string())
        .execute(conn)
        .await?;
    Ok(())
}

async fn apply(conn: &mut PgConnection, migration: &Migration, report: bool) -> Result<()> {
    let version = migration.version;
    for attempt in 1_u64.. {
        let error = match conn.apply(migration).await {
            Ok(time) => {
                if report {
                    tracing::info!(
                        migration = version,
                        name = %migration.description,
                        milliseconds = time.as_millis() as u64,
                        "migration applied"
                    );
                }
                break;
            }
            Err(error) => error,
        };
        if !busy(&error) {
            report_failure(version, &error);
            return Err(migrate_err(error));
        }
        if recorded(conn, version).await.map_err(storage_err)? {
            tracing::info!(migration = version, "migration applied");
            break;
        }
        let oldest = oldest_transaction(conn).await.map_err(storage_err)?;
        tracing::warn!(
            migration = version,
            attempt,
            oldest_transaction_seconds = oldest,
            "a table is in use, so this migration was undone and starts again after a pause; \
             end long transactions such as reports and dumps"
        );
        pause(conn).await.map_err(storage_err)?;
    }
    Ok(())
}

/// sqlx writes the time of a migration after its commit. A failure of that
/// write looks like one of the migration.
async fn recorded(conn: &mut PgConnection, version: i64) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM _sqlx_migrations WHERE version = $1 AND success)",
    )
    .bind(version)
    .fetch_one(conn)
    .await
}

/// A statement, because an idle session can have a shorter limit.
async fn pause(conn: &mut PgConnection) -> sqlx::Result<()> {
    sqlx::query("SELECT pg_sleep($1)")
        .bind(PAUSE.as_secs_f64())
        .execute(conn)
        .await?;
    Ok(())
}

/// The names that PostgreSQL gives, without its detail, which can have values
/// of a row.
fn report_failure(version: i64, error: &MigrateError) {
    let (MigrateError::ExecuteMigration(error, _) | MigrateError::Execute(error)) = error else {
        return;
    };
    let Some(error) = error.as_database_error() else {
        return;
    };
    tracing::error!(
        migration = version,
        code = error.code().as_deref(),
        table = error.table(),
        constraint = error.constraint(),
        "the migration failed and was undone; earlier ones stay applied"
    );
}

fn busy(error: &MigrateError) -> bool {
    let (MigrateError::ExecuteMigration(error, _) | MigrateError::Execute(error)) = error else {
        return false;
    };
    is_busy(error)
}

/// A wait for a lock that was too long, or a deadlock.
fn is_busy(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| code == "55P03" || code == "40P01")
}

/// In seconds, as far as this role may see it.
async fn oldest_transaction(conn: &mut PgConnection) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(
        "SELECT extract(epoch FROM max(clock_timestamp() - xact_start))::bigint
           FROM pg_stat_activity
          WHERE datname = current_database() AND pid <> pg_backend_pid()",
    )
    .fetch_one(conn)
    .await
}
