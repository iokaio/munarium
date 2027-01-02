// SPDX-License-Identifier: Apache-2.0
//! Does the long work of the update from 1.6 while 1.6 Servers still run.
//!
//! A migration is one transaction and keeps its tables locked until it ends.
//! Here each table is locked only for a change of the catalog. Checks and
//! indexes read the rows beside the writers, and rows change in small batches.
//! The migrations then find the work done. No migration is recorded, so a 1.6
//! Server can still start on a prepared database.
//!
//! Every step finds out for itself whether it is done. After an interruption,
//! another run goes on.

use crate::{
    migrate::{self, Status},
    session, storage_err,
};
use munarium_core::{KernelError, Result};
use sqlx::{Executor, PgConnection};
use std::time::{Duration, Instant};

/// The last migration of 1.6.
const RELEASED: i64 = 103;

/// Held by a preparation or by the process that migrates, never by both.
const LOCK: &str = "hashtextextended('munarium-server migrate', 0)";

/// Migration and name of each index on a table that 1.6 fills.
const INDEXES: [(i64, &str); 18] = [
    (114, "mcp_operations_turn"),
    (116, "runbook_runs_tenant_created"),
    (116, "index_build_jobs_tenant_updated"),
    (116, "command_receipts_unresolved_time"),
    (116, "mcp_operations_unsettled_time"),
    (118, "gate_finding_identity"),
    (121, "access_tokens_consumed_assertion"),
    (121, "access_tokens_own_grants"),
    (138, "runbook_runs_lease_until"),
    (162, "idempotency_keys_age"),
    (162, "access_tokens_age"),
    (175, "index_artifacts_kept"),
    (175, "index_versions_of_collection"),
    (175, "index_build_attempts_open"),
    (175, "source_retention_holds"),
    (184, "gate_findings_severity_time"),
    (184, "gate_findings_gate_time"),
    (184, "gate_findings_matrix_time"),
];

const TOOL_SETS: &str = "
ALTER TABLE mcp_invocations
    ADD COLUMN IF NOT EXISTS tool_set text,
    ADD COLUMN IF NOT EXISTS tool_set_version bigint,
    ADD COLUMN IF NOT EXISTS tool_set_source text;
DO $$
BEGIN
    IF NOT EXISTS (SELECT FROM pg_constraint
                    WHERE conrelid = 'mcp_invocations'::regclass
                      AND conname = 'mcp_invocations_tool_set_source_check') THEN
        ALTER TABLE mcp_invocations ADD CONSTRAINT mcp_invocations_tool_set_source_check
            CHECK (tool_set_source IS NULL OR tool_set_source IN ('builtin', 'console', 'file'))
            NOT VALID;
    END IF;
END $$;";

/// New findings get a number at once, above those kept for the old ones. A row
/// takes at least 28 bytes, so the size of the table gives an upper limit for
/// one pass. A batch that is rolled back uses up its numbers, so there is room
/// for a thousand passes, and the old ones can never reach a new one.
const FINDINGS: &str = "
DO $$
DECLARE
    first_new BIGINT;
BEGIN
    IF EXISTS (SELECT FROM pg_attribute
                WHERE attrelid = 'gate_findings'::regclass AND attname = 'finding_id') THEN
        RETURN;
    END IF;
    ALTER TABLE gate_findings ADD COLUMN finding_id BIGINT,
        ADD CONSTRAINT gate_findings_prepared CHECK (finding_id IS NOT NULL) NOT VALID;
    first_new := (pg_relation_size('gate_findings') / 28 + 1) * 1000;
    EXECUTE format('CREATE SEQUENCE gate_findings_prepared_seq MAXVALUE %s', first_new - 1);
    CREATE SEQUENCE gate_findings_finding_id_seq OWNED BY gate_findings.finding_id;
    PERFORM setval('gate_findings_finding_id_seq', first_new, false);
    ALTER TABLE gate_findings ALTER COLUMN finding_id
        SET DEFAULT nextval('gate_findings_finding_id_seq');
END $$;";

/// How much of `gate_findings` one statement changes: 16 MiB with pages of
/// the usual size.
const PAGES: i64 = 2048;

/// How many memory versions one statement reads.
const VERSIONS: i64 = 500;

/// Shorter than the `deadlock_timeout` of PostgreSQL, so that this work gives
/// way before PostgreSQL could end a request of a Server.
const ROW_WAIT: Duration = Duration::from_millis(500);

/// How often a long step says how far it is.
const REPORT: Duration = Duration::from_secs(30);

/// Takes the lock that keeps a preparation and the migrations apart. Waiting
/// for it would hold a snapshot, which an index build of the other process
/// waits for.
pub(crate) async fn exclude(conn: &mut PgConnection) -> Result<()> {
    let free: bool = sqlx::query_scalar(&format!("SELECT pg_try_advisory_lock({LOCK})"))
        .fetch_one(conn)
        .await
        .map_err(storage_err)?;
    if free {
        return Ok(());
    }
    Err(KernelError::InvalidInput(
        "another process prepares or updates this database; start again when it has ended".into(),
    ))
}

pub(crate) async fn release(conn: &mut PgConnection) -> Result<()> {
    sqlx::query(&format!("SELECT pg_advisory_unlock({LOCK})"))
        .execute(conn)
        .await
        .map_err(storage_err)?;
    Ok(())
}

/// Does all work that can be done before the update and returns what is left.
/// `lock_wait` limits one wait for a table, as in [`migrate::run`].
pub async fn run(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<Status> {
    let result = run_excluded(conn, lock_wait).await;
    let reset = conn
        .execute("RESET idle_session_timeout; RESET lock_timeout; RESET statement_timeout")
        .await;
    result?;
    reset.map_err(storage_err)?;
    migrate::status(conn).await
}

async fn run_excluded(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<()> {
    session::limit_idle_session(conn, session::IDLE_TRANSACTION)
        .await
        .map_err(storage_err)?;
    exclude(conn).await?;
    let result = work(conn, lock_wait).await;
    let released = release(conn).await;
    result?;
    released
}

async fn work(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<()> {
    let pending = migrate::status(conn).await?.pending;
    if pending.first().is_some_and(|version| *version <= RELEASED) {
        return Err(KernelError::InvalidInput(
            "only a database of release 1.6.0 can be prepared; update an older one to 1.6.0 first"
                .into(),
        ));
    }
    conn.execute("SET statement_timeout = 0")
        .await
        .map_err(storage_err)?;
    migrate::limit_wait(conn, lock_wait).await?;
    for (version, change) in columns()? {
        if pending.contains(&version) {
            brief(conn, version, &change).await.map_err(storage_err)?;
        }
    }

    // The rest waits only where no request waits behind it.
    conn.execute("SET lock_timeout = 0")
        .await
        .map_err(storage_err)?;
    if pending.contains(&104) {
        tracing::info!("checking mcp_invocations");
        conn.execute(
            "ALTER TABLE mcp_invocations
                 VALIDATE CONSTRAINT mcp_invocations_tool_set_source_check",
        )
        .await
        .map_err(storage_err)?;
    }
    if pending.contains(&118) && !findings_numbered(conn).await.map_err(storage_err)? {
        number_findings(conn).await.map_err(storage_err)?;
    }
    discard_invalid(conn).await?;
    for (version, name) in INDEXES {
        if pending.contains(&version) {
            tracing::info!(index = name, "building an index unless it exists");
            conn.execute(
                index(version, name)?
                    .replacen("INDEX", "INDEX CONCURRENTLY", 1)
                    .as_str(),
            )
            .await
            .map_err(storage_err)?;
        }
    }
    if pending.contains(&184) {
        report_other_severities(conn).await.map_err(storage_err)?;
    }
    if pending.contains(&145) && !done(conn, 145).await? {
        raise_lineages(conn).await.map_err(storage_err)?;
        conn.execute(
            "SET lock_timeout = 0; COMMENT ON COLUMN lineage_heads.other_seq IS 'prepared'",
        )
        .await
        .map_err(storage_err)?;
    }
    Ok(())
}

/// The console lists findings by the three severities that a Server writes. The
/// table does not refuse another one, so such rows are reported.
async fn report_other_severities(conn: &mut PgConnection) -> sqlx::Result<()> {
    let findings: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM gate_findings WHERE severity NOT IN ('info', 'warn', 'block')",
    )
    .fetch_one(conn)
    .await?;
    if findings > 0 {
        tracing::warn!(
            findings,
            "findings have a severity other than info, warn and block; the console does not list \
             them, GET /v1/versions/{{id}}/findings returns them"
        );
    }
    Ok(())
}

/// Removes the aids of the preparation that 0118 has used. The process that
/// migrates calls this also when nothing is pending, because an earlier one can
/// have ended before it came to this.
pub(crate) async fn finish(conn: &mut PgConnection, lock_wait: Option<Duration>) -> Result<()> {
    let left: bool =
        sqlx::query_scalar("SELECT to_regclass('gate_findings_prepared_seq') IS NOT NULL")
            .fetch_one(&mut *conn)
            .await
            .map_err(storage_err)?;
    if !left {
        return Ok(());
    }
    migrate::limit_wait(conn, lock_wait).await?;
    brief(
        conn,
        118,
        "ALTER TABLE gate_findings DROP CONSTRAINT IF EXISTS gate_findings_prepared;
         DROP SEQUENCE gate_findings_prepared_seq",
    )
    .await
    .map_err(storage_err)
}

/// The changes of the catalog, in the order of the migrations. Each one names
/// few tables and reads no rows.
fn columns() -> Result<Vec<(i64, String)>> {
    let tokens = |version| -> Result<String> {
        Ok(migrate::sql(version)?
            .lines()
            .filter(|line| line.starts_with("ALTER TABLE access_tokens ADD COLUMN"))
            .collect::<Vec<_>>()
            .join("\n"))
    };
    // The migration fills its column last.
    let (lineages, _) = migrate::sql(145)?
        .rsplit_once("DO $$")
        .ok_or_else(|| unknown(145))?;
    Ok(vec![
        (
            104,
            "ALTER TABLE access_tokens ADD COLUMN IF NOT EXISTS mcp_sets text[]".into(),
        ),
        (104, TOOL_SETS.into()),
        (109, tokens(109)?),
        (118, FINDINGS.into()),
        (121, tokens(121)?),
        (138, statement(138, "ALTER TABLE runbook_runs")?.into()),
        (145, lineages.into()),
    ])
}

/// A statement of a migration, which starts with `start`.
fn statement(version: i64, start: &str) -> Result<&'static str> {
    let sql = migrate::sql(version)?;
    sql.find(start)
        .and_then(|at| sql[at..].split_once(';'))
        .map(|(statement, _)| statement)
        .ok_or_else(|| unknown(version))
}

fn index(version: i64, name: &str) -> Result<&'static str> {
    statement(version, &format!("CREATE INDEX IF NOT EXISTS {name}")).or_else(|_| {
        statement(
            version,
            &format!("CREATE UNIQUE INDEX IF NOT EXISTS {name}"),
        )
    })
}

fn unknown(version: i64) -> KernelError {
    KernelError::Storage(format!(
        "migration {version} lacks a statement that the preparation runs"
    ))
}

/// Runs a change that needs a table for itself, in one transaction, until no
/// other transaction uses that table for too long.
async fn brief(conn: &mut PgConnection, version: i64, sql: &str) -> sqlx::Result<()> {
    loop {
        match conn.execute(sql).await {
            Ok(_) => return Ok(()),
            Err(error) if migrate::is_busy(&error) => {
                let oldest = migrate::oldest_transaction(conn).await?;
                tracing::warn!(
                    migration = version,
                    oldest_transaction_seconds = oldest,
                    "a table is in use, so this step starts again after a pause"
                );
                migrate::pause(conn).await?;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Removes what an interrupted build left. Only for the holder of the lock,
/// because an index that is being built looks the same. It waits for every
/// reader of the table, so the caller allows any wait for a lock.
pub(crate) async fn discard_invalid(conn: &mut PgConnection) -> Result<()> {
    for (_, name) in INDEXES {
        let invalid: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_index
                             WHERE indexrelid = to_regclass($1) AND NOT indisvalid)",
        )
        .bind(name)
        .fetch_one(&mut *conn)
        .await
        .map_err(storage_err)?;
        if invalid {
            conn.execute(format!("DROP INDEX CONCURRENTLY {name}").as_str())
                .await
                .map_err(storage_err)?;
        }
    }
    Ok(())
}

/// Whether the work of this migration that grows with the rows is done. That
/// of 142 is done by hand, as `docs/ops/clustering.md` describes.
pub(crate) async fn done(conn: &mut PgConnection, version: i64) -> Result<bool> {
    let names: Vec<&str> = INDEXES
        .iter()
        .chain(&[(142, "interactions_range_key")])
        .filter(|(migration, _)| *migration == version)
        .map(|(_, name)| *name)
        .collect();
    if names.is_empty() && version != 104 && version != 145 {
        return Ok(false);
    }
    sqlx::query_scalar(
        "SELECT (SELECT count(*) FROM pg_index
                  WHERE indisvalid AND indexrelid IN (SELECT to_regclass(n) FROM unnest($1) AS n))
                = cardinality($1)
            AND ($2 NOT IN (104, 118, 142) OR EXISTS (
                SELECT FROM pg_constraint WHERE convalidated
                   AND ($2, conrelid, conname) IN (
                       (104, to_regclass('mcp_invocations'), 'mcp_invocations_tool_set_source_check'),
                       (118, to_regclass('gate_findings'), 'gate_findings_prepared'),
                       (142, to_regclass('interactions'), 'prior_end'))))
            AND ($2 <> 145 OR EXISTS (
                SELECT FROM pg_attribute
                 WHERE attrelid = to_regclass('lineage_heads') AND attname = 'other_seq'
                   AND col_description(attrelid, attnum) = 'prepared'))",
    )
    .bind(&names)
    .bind(version)
    .fetch_one(conn)
    .await
    .map_err(storage_err)
}

async fn findings_numbered(conn: &mut PgConnection) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM pg_constraint
                         WHERE conrelid = 'gate_findings'::regclass
                           AND conname = 'gate_findings_prepared' AND convalidated)",
    )
    .fetch_one(conn)
    .await
}

/// Numbers the old findings in their order in the table, as the migration
/// does, and proves that none is without a number.
async fn number_findings(conn: &mut PgConnection) -> sqlx::Result<()> {
    let pages: i64 = sqlx::query_scalar(
        "SELECT pg_relation_size('gate_findings') / current_setting('block_size')::bigint",
    )
    .fetch_one(&mut *conn)
    .await?;
    let mut reported = Instant::now();
    let mut page = 0;
    while page < pages {
        sqlx::query(
            "UPDATE gate_findings SET finding_id = nextval('gate_findings_prepared_seq')
              WHERE ctid >= format('(%s,0)', $1)::tid AND ctid < format('(%s,0)', $2)::tid
                AND finding_id IS NULL",
        )
        .bind(page)
        .bind(page + PAGES)
        .execute(&mut *conn)
        .await?;
        page += PAGES;
        if reported.elapsed() >= REPORT {
            reported = Instant::now();
            tracing::info!(page, pages, "numbering gate_findings");
        }
    }
    conn.execute("ALTER TABLE gate_findings VALIDATE CONSTRAINT gate_findings_prepared")
        .await?;
    Ok(())
}

/// Gives each lineage the highest number that its versions gave before the
/// triggers existed.
async fn raise_lineages(conn: &mut PgConnection) -> sqlx::Result<()> {
    migrate::set_lock_timeout(conn, ROW_WAIT).await?;
    let mut last = (String::new(), String::new());
    let mut versions = 0;
    let mut reported = Instant::now();
    loop {
        let batch: sqlx::Result<Option<(String, String)>> = sqlx::query_as(
            "WITH batch AS MATERIALIZED (
                 SELECT tenant_id, id, lineage_root_id FROM memory_versions
                  WHERE (tenant_id, id) > ($1, $2) ORDER BY tenant_id, id LIMIT $3),
             used AS (
                 SELECT b.tenant_id, b.lineage_root_id, max(greatest(a.seq, p.seq, m.seq)) AS seq
                   FROM batch b
                  CROSS JOIN LATERAL (SELECT max(seq) AS seq FROM anchors
                         WHERE tenant_id = b.tenant_id AND version_id = b.id) a
                  CROSS JOIN LATERAL (SELECT max(greatest(seq, fulfilled_seq)) AS seq FROM promises
                         WHERE tenant_id = b.tenant_id AND version_id = b.id) p
                  CROSS JOIN LATERAL (SELECT max(seq) AS seq FROM mesh_counters
                         WHERE tenant_id = b.tenant_id AND version_id = b.id) m
                  GROUP BY 1, 2),
             raised AS (
                 UPDATE lineage_heads h SET other_seq = used.seq FROM used
                  WHERE h.tenant_id = used.tenant_id AND h.lineage_root_id = used.lineage_root_id
                    AND h.other_seq < used.seq)
             SELECT tenant_id, id FROM batch ORDER BY tenant_id DESC, id DESC LIMIT 1",
        )
        .bind(&last.0)
        .bind(&last.1)
        .bind(VERSIONS)
        .fetch_optional(&mut *conn)
        .await;
        match batch {
            Ok(Some(next)) => last = next,
            Ok(None) => return Ok(()),
            Err(error) if migrate::is_busy(&error) => {
                migrate::pause(conn).await?;
                continue;
            }
            Err(error) => return Err(error),
        }
        versions += VERSIONS;
        if reported.elapsed() >= REPORT {
            reported = Instant::now();
            tracing::info!(versions, "reading the numbers of memory versions");
        }
    }
}
