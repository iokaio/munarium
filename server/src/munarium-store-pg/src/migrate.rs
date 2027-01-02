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

use crate::{prepare, session, storage_err};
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
const GROWING: [(i64, &[&str]); 15] = [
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
    (
        175,
        &[
            "index_versions",
            "index_artifacts",
            "index_build_attempts",
            "source_retention",
        ],
    ),
    (184, &["gate_findings"]),
];

/// Checksums of files that changed before 1.7.0. Somebody who built a Server
/// between two releases can have a database with the former files. Nine of them
/// changed to accept work of [`prepare`] and make the same schema as before.
/// 142 did not: with its former file the audit records keep their former keys
/// and the former function `finish_interaction_retirement`. No statement names
/// these keys, and the caller of the function works with both forms.
const FORMER: [(i64, &str); 10] = [
    (
        104,
        "1ce790546de9689f8013053e952d8b4ffe855e0c060a47c0\
         5a3c8c04f2350d47ecb26187a8f5cd7519f4be4fb5b975e7",
    ),
    (
        109,
        "9ade92e923ab26ab689272588766026d7e35cc81102217bc\
         7c0f99b171d27454b4aa72d5e2898e6e1209cdb54b7cb0b6",
    ),
    (
        114,
        "9bc8d66b59a8962bc83aae7d52bc86eb47f938497b5279a5\
         6a72c9e1211610ca9883be3be200ca23df87bca1b2e25d36",
    ),
    (
        116,
        "d623a0f73a246536085da8fca7a9e53b59f362123af4c917\
         ce76907e7888f5e7a24644e40fe2d1ae14b1082db5b3ce5d",
    ),
    (
        118,
        "bfecf1d27ec6a7e2bf5d302c2988c332bf3e5cced52bfda6\
         9b28a72fced93316b0e676415dc4575bce7e2f9be28e831a",
    ),
    (
        121,
        "bdf4c9f5f0cfda794225892105f608836e201777fbb35b3c\
         3350a37e11b081ca38f5950fc3edcd24f179b94d6606ce64",
    ),
    (
        138,
        "6ad9ab2ffb0cd3e5df48f6bcfb26ee0a0bebd146b721caa7\
         920da72bf515ccea39360260a5e10c91ef1e4acf78f76bc0",
    ),
    (
        142,
        "ad97eb98346083799a8c66357c23862a4fa53059536edea0\
         50bcf294eab878f7436bac21095923c083b2b4a574c73eb6",
    ),
    (
        145,
        "2f77118b49d9179b4f6ff97a30c74699b5daa2d21c06d47c\
         7e14f8e4ca350965bbee94b94102c203e82630c09f1cfccd",
    ),
    (
        162,
        "6c48c2734e8b292bb7a0e28fe4610aae437680e6311380e9\
         88ad3dfa89b532cbba97eb9034e0037c0fbaa815dd677827",
    ),
];

/// An existing table that lacks its online preparation.
pub struct Unprepared {
    pub version: i64,
    pub table: &'static str,
    pub bytes: i64,
    pub preparation: &'static str,
}

/// A table that a pending migration reads as a whole.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Table {
    pub migration: i64,
    pub table: &'static str,
    pub bytes: i64,
    /// More than `effective_cache_size`, so most of it comes from the disk.
    pub larger_than_cache: bool,
    /// The long work of this migration is done, so it does not read the table.
    pub prepared: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Status {
    /// Migrations that this database has.
    pub applied: usize,
    /// Migrations that it lacks, oldest first.
    pub pending: Vec<i64>,
    pub tables: Vec<Table>,
    /// Why a migration without explicit consent would stop before it starts.
    pub refusal: Option<String>,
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

/// Report the migration history and any refusal without changing the database.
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
        if known.checksum != row.checksum && !is_former(row.version, &row.checksum) {
            return Err(migrate_err(MigrateError::VersionMismatch(row.version)));
        }
    }
    let pending: Vec<i64> = MIGRATIONS
        .iter()
        .map(|m| m.version)
        .filter(|version| applied.iter().all(|row| row.version != *version))
        .collect();
    let mut refusal = None;
    let mut tables = Vec::new();
    for (migration, names) in GROWING {
        if !pending.contains(&migration) {
            continue;
        }
        let prepared = if migration == 142 {
            match crate::interaction_preflight::unprepared(conn)
                .await
                .map_err(storage_err)?
            {
                Some(item) => {
                    let cache: i64 = sqlx::query_scalar(
                        "SELECT pg_size_bytes(current_setting('effective_cache_size'))",
                    )
                    .fetch_one(&mut *conn)
                    .await
                    .map_err(storage_err)?;
                    if item.bytes > cache {
                        refusal = Some(format!(
                            "migration {:04} would lock {} ({} bytes, effective_cache_size {} bytes). {} \
                             To allow the blocking upgrade, run munarium-server migrate --unprepared.",
                            item.version, item.table, item.bytes, cache, item.preparation
                        ));
                    }
                    false
                }
                None => prepare::done(conn, migration).await?,
            }
        } else {
            prepare::done(conn, migration).await?
        };
        for table in names {
            let (bytes, larger_than_cache) = size(conn, table).await.map_err(storage_err)?;
            tables.push(Table {
                migration,
                table,
                bytes,
                larger_than_cache,
                prepared,
            });
        }
    }
    Ok(Status {
        applied: applied.len(),
        pending,
        tables,
        refusal,
    })
}

fn is_former(version: i64, checksum: &[u8]) -> bool {
    let checksum: String = checksum.iter().map(|byte| format!("{byte:02x}")).collect();
    FORMER.contains(&(version, checksum.as_str()))
}

/// Records the present file where a database has the former one. Any other
/// checksum stays and is refused by [`status`].
async fn adopt_former(conn: &mut PgConnection) -> Result<()> {
    for (version, former) in FORMER {
        let known = migration(version)?;
        let adopted = sqlx::query(
            "UPDATE _sqlx_migrations SET checksum = $3
              WHERE version = $1 AND checksum = decode($2, 'hex')
                AND checksum <> $3 AND success",
        )
        .bind(version)
        .bind(former)
        .bind(known.checksum.as_ref())
        .execute(&mut *conn)
        .await
        .map_err(storage_err)?;
        if adopted.rows_affected() > 0 {
            tracing::info!(
                migration = version,
                "this database has the former file of this migration, which is known to be \
                 compatible; recorded the present file"
            );
        }
    }
    Ok(())
}

pub(crate) fn sql(version: i64) -> Result<&'static str> {
    Ok(migration(version)?.sql.as_ref())
}

fn migration(version: i64) -> Result<&'static Migration> {
    MIGRATIONS
        .iter()
        .find(|m| m.version == version)
        .ok_or_else(|| migrate_err(MigrateError::VersionNotPresent(version)))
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
/// Only the operator command can set `allow_unprepared` to accept the
/// time under lock for a large interaction history without preparation.
///
/// Waiting for the other process and a long migration may take any time. Only
/// a client that vanishes between two migrations loses the lock.
pub async fn run(
    conn: &mut PgConnection,
    lock_wait: Option<Duration>,
    allow_unprepared: bool,
) -> Result<Status> {
    let result = run_locked(conn, lock_wait, allow_unprepared).await;
    let reset = conn
        .execute("RESET idle_session_timeout; RESET lock_timeout")
        .await;
    let status = result?;
    reset.map_err(storage_err)?;
    Ok(status)
}

async fn run_locked(
    conn: &mut PgConnection,
    lock_wait: Option<Duration>,
    allow_unprepared: bool,
) -> Result<Status> {
    session::check_version(conn).await.map_err(storage_err)?;
    session::limit_idle_session(conn, session::IDLE_TRANSACTION)
        .await
        .map_err(storage_err)?;
    // A limit of the role or the database is for tables, not for this lock.
    set_lock_timeout(conn, Duration::ZERO)
        .await
        .map_err(storage_err)?;
    lock(conn).await.map_err(migrate_err)?;
    let result = apply_pending(conn, lock_wait, allow_unprepared).await;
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

async fn apply_pending(
    conn: &mut PgConnection,
    lock_wait: Option<Duration>,
    allow_unprepared: bool,
) -> Result<Status> {
    conn.execute("RESET lock_timeout")
        .await
        .map_err(storage_err)?;
    conn.ensure_migrations_table().await.map_err(migrate_err)?;
    adopt_former(conn).await?;
    let status = status(conn).await?;
    if status.pending.is_empty() {
        prepare::finish(conn, lock_wait).await?;
        return Ok(status);
    }
    // The lock protects the same check reported by --check. Refuse
    // before even the first pending migration changes a 1.6 database.
    if let Some(reason) = status.refusal.as_ref().filter(|_| !allow_unprepared) {
        return Err(KernelError::InvalidInput(reason.clone()));
    }
    prepare::exclude(conn).await?;
    let result = update(conn, lock_wait, &status).await;
    let released = prepare::release(conn).await;
    result?;
    released?;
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
            if t.prepared {
                tracing::info!(
                    migration = t.migration,
                    table = t.table,
                    "this table is prepared"
                );
            } else if t.larger_than_cache {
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
    // No request waits behind the removal of an index, so it can wait.
    conn.execute("SET lock_timeout = 0")
        .await
        .map_err(storage_err)?;
    prepare::discard_invalid(conn).await?;
    conn.execute("RESET lock_timeout")
        .await
        .map_err(storage_err)?;
    limit_wait(conn, lock_wait).await?;
    for migration in MIGRATIONS.iter() {
        if status.pending.contains(&migration.version) {
            apply(conn, migration, status.needs_update()).await?;
        }
    }
    prepare::finish(conn, lock_wait).await
}

/// Sets the longest wait for a lock in this session: that of the caller, or
/// that of the role, the database or the connection string, or [`LOCK_WAIT`].
pub(crate) async fn limit_wait(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<()> {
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

pub(crate) async fn set_lock_timeout(conn: &mut PgConnection, wait: Duration) -> sqlx::Result<()> {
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
pub(crate) async fn pause(conn: &mut PgConnection) -> sqlx::Result<()> {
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
pub(crate) fn is_busy(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .is_some_and(|code| code == "55P03" || code == "40P01")
}

/// In seconds, as far as this role may see it.
pub(crate) async fn oldest_transaction(conn: &mut PgConnection) -> sqlx::Result<Option<i64>> {
    sqlx::query_scalar(
        "SELECT extract(epoch FROM max(clock_timestamp() - xact_start))::bigint
           FROM pg_stat_activity
          WHERE datname = current_database() AND pid <> pg_backend_pid()",
    )
    .fetch_one(conn)
    .await
}
