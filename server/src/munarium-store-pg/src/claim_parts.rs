// SPDX-License-Identifier: Apache-2.0
//! Divides the table of claims into parts by bucket (see `claim_buckets`).
//!
//! The table from before becomes the part of bucket 0 and no row is written
//! again. So until then every claim must be in bucket 0. The other parts are
//! ranges of buckets of about the same size.
//!
//! The column of the bucket is added here and not in a migration: a prepared
//! `SELECT *` of a running Server 1.6 would fail from then on.
//!
//! Each part has its own key on tenant and ID. A part has only its buckets, and
//! a check ties the bucket of a claim to its ID. So an ID can be in one part
//! only, and the keys hold for the whole table together.
use crate::{
    claim_values::DEFINITION,
    gate_reads::{CLAIMS_OF_KEY, CLAIMS_OF_SUBJECT},
    session_ranges::{
        additions, copy_rights, limit_lock, older_server, open_own, run, take_work, Ours,
    },
    storage_err,
};
use munarium_core::Result;
use sqlx::{postgres::PgConnectOptions, Connection, PgConnection, PgPool};

/// A Server that reports this knows the parts.
pub const CAPABILITY: &str = "claim-parts";
/// Buckets are 1 to this, and 0 for claims from before.
pub const BUCKETS: u32 = 65_535;
/// The part for bucket 0.
const OLD: &str = "claims_00000";
/// The parent until the exchange.
const NEW: &str = "claims_divided";

/// The indexes of the table, as their names without `claims_` and their columns.
const INDEXES: [(&str, &str); 4] = [
    ("idx_claims_version_seq", "(tenant_id, version_id, seq)"),
    ("idx_claims_supersedes", "(tenant_id, supersedes_id)"),
    CLAIMS_OF_KEY,
    CLAIMS_OF_SUBJECT,
];
/// The rule of a bucket, and the proof that the old table has bucket 0 only.
const CHECKS: [(&str, &str); 2] = [
    ("claims_bucket_of_id", "CHECK (bucket = claim_bucket(id))"),
    ("claims_bucket_0", "CHECK (bucket = 0)"),
];
const TRIGGERS: [&str; 2] = ["governance_claim_stamp", "certified_claim_changed"];

/// What [`prepare`] found or did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Parts {
    /// The claims are in so many parts, that of bucket 0 included.
    Ready(usize),
    /// Another Server is working on them now.
    Elsewhere,
    /// The database role may not change the table.
    NotAllowed,
    /// An open transaction was in the way, or an index or a right changed meanwhile.
    /// Nothing is lost by trying again soon.
    Postponed,
    /// A Server that does not know the parts is running or may be.
    OlderServer,
    /// The constraint of `claim_values` is not there yet.
    Unchecked,
    /// This stored ID has the form of a bucket, or its claim has one.
    ReservedId(String),
    /// The table has additions that the division would not keep.
    Additions(String),
}

/// The bounds of `parts` ranges of buckets, the second one not included.
fn bounds(parts: u16) -> Vec<(u32, u32)> {
    let parts = u32::from(parts.max(1));
    let first = |n: u32| 1 + (u64::from(n) * u64::from(BUCKETS) / u64::from(parts)) as u32;
    (0..parts).map(|n| (first(n), first(n + 1))).collect()
}

/// 0 for a table that is not divided. Otherwise the number of its parts, and
/// whether the whole table has statistics. Autovacuum does not make them for a
/// partitioned table.
async fn state(conn: &mut PgConnection) -> sqlx::Result<(i64, bool)> {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM pg_inherits WHERE inhparent = c.oid), c.reltuples >= 0
           FROM pg_class c WHERE c.oid = 'claims'::regclass",
    )
    .fetch_one(conn)
    .await
}

/// Divides the claims into `parts` and the part of bucket 0, unless they are
/// divided. Safe at any time and from several Servers. Reads and writes go on
/// meanwhile, except for a moment. `direct` is as for
/// [`crate::session_ranges::prepare`].
pub async fn prepare(
    pool: &PgPool,
    direct: Option<&PgConnectOptions>,
    parts: u16,
) -> Result<Parts> {
    let mut pooled = pool.acquire().await.map_err(storage_err)?;
    let (found, analyzed) = state(&mut pooled).await.map_err(storage_err)?;
    drop(pooled);
    if found > 0 && analyzed {
        return Ok(Parts::Ready(found as usize));
    }
    let mut conn = open_own(pool, direct).await?;
    let result = prepare_on(&mut conn, parts).await;
    // Its lock and its settings end with the session.
    conn.close().await.map_err(storage_err)?;
    match result {
        Ok(parts) => Ok(parts),
        Err(error) => match code(&error).as_deref() {
            Some("42501") => Ok(Parts::NotAllowed),
            Some("55P03" | "40P01") => Ok(Parts::Postponed),
            _ => Err(storage_err(error)),
        },
    }
}

fn code(error: &sqlx::Error) -> Option<String> {
    error
        .as_database_error()
        .and_then(|e| e.code())
        .map(|code| code.into_owned())
}

async fn prepare_on(conn: &mut PgConnection, parts: u16) -> sqlx::Result<Parts> {
    if !take_work(conn, "munarium:claim-parts").await? {
        return Ok(Parts::Elsewhere);
    }
    limit_lock(conn, "250ms").await?;
    let (mut found, mut analyzed) = state(conn).await?;
    if found == 0 {
        if older_server(conn, CAPABILITY).await? {
            return Ok(Parts::OlderServer);
        }
        let readable: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_constraint WHERE conrelid = 'claims'::regclass
                AND conname = 'claims_readable_1' AND convalidated)",
        )
        .fetch_one(&mut *conn)
        .await?;
        if !readable {
            return Ok(Parts::Unchecked);
        }
        if let Some(names) = additions(conn, "claims", &ours()).await? {
            return Ok(Parts::Additions(names));
        }
        if let Some(id) = check(conn).await? {
            return Ok(Parts::ReservedId(id));
        }
        if let Some(obstacle) = divide(conn, parts).await? {
            return Ok(obstacle);
        }
        (found, analyzed) = state(conn).await?;
    }
    if !analyzed {
        // This does not wait in front of writers, so it may wait long.
        limit_lock(conn, "0").await?;
        run(conn, "ANALYZE claims".to_owned()).await?;
    }
    Ok(Parts::Ready(found as usize))
}

fn ours() -> Ours {
    Ours {
        triggers: TRIGGERS.to_vec(),
        constraints: vec!["claims_readable_", "claims_bucket_"],
        indexes: INDEXES.map(|(name, _)| name).to_vec(),
    }
}

/// Adds the bucket, and proves that every claim is in bucket 0 and that no ID has
/// the form of another bucket. Returns such an ID. It reads the whole table once,
/// and reads and writes go on.
async fn check(conn: &mut PgConnection) -> sqlx::Result<Option<String>> {
    let there: Vec<(String, bool)> = sqlx::query_as(
        "SELECT conname::text, convalidated FROM pg_constraint
          WHERE conrelid = 'claims'::regclass AND conname = ANY($1)",
    )
    .bind(CHECKS.map(|(name, _)| name))
    .fetch_all(&mut *conn)
    .await?;
    let missing: Vec<String> = CHECKS
        .iter()
        .filter(|(name, _)| !there.iter().any(|(found, _)| found == name))
        .map(|(name, rule)| format!("ADD CONSTRAINT {name} {rule} NOT VALID"))
        .collect();
    if !missing.is_empty() {
        // The checks need the column, and a constant default writes no row.
        let statement = format!(
            "ALTER TABLE claims ADD COLUMN IF NOT EXISTS bucket integer NOT NULL DEFAULT 0, {}",
            missing.join(", ")
        );
        run(conn, statement).await?;
    } else if there.iter().all(|(_, valid)| *valid) {
        return Ok(None);
    }
    let all = |word: &str| {
        CHECKS
            .map(|(name, _)| format!("{word} CONSTRAINT {name}"))
            .join(", ")
    };
    let validated = run(conn, format!("ALTER TABLE claims {}", all("VALIDATE"))).await;
    let Err(error) = validated else {
        return Ok(None);
    };
    if code(&error).as_deref() != Some("23514") {
        return Err(error);
    }
    // Such IDs can still be stored. The column stays.
    limit_lock(conn, "0").await?;
    run(conn, format!("ALTER TABLE claims {}", all("DROP"))).await?;
    sqlx::query_scalar("SELECT id FROM claims WHERE bucket <> 0 OR claim_bucket(id) <> 0 LIMIT 1")
        .fetch_optional(conn)
        .await
}

/// The indexes that are on the table now, and whether they are valid.
async fn present(conn: &mut PgConnection) -> sqlx::Result<Vec<(String, bool)>> {
    sqlx::query_as(
        "SELECT c.relname::text, i.indisvalid FROM pg_index i JOIN pg_class c ON c.oid = i.indexrelid
          WHERE i.indrelid = 'claims'::regclass AND c.relname = ANY($1) ORDER BY 1",
    )
    .bind(INDEXES.map(|(name, _)| name))
    .fetch_all(conn)
    .await
}

/// The owner and the rights of a table, to compare.
async fn rights(conn: &mut PgConnection, table: &str) -> sqlx::Result<String> {
    sqlx::query_scalar(
        "SELECT concat(relowner, ' ', relacl) FROM pg_class WHERE oid = $1::text::regclass",
    )
    .bind(table)
    .fetch_one(conn)
    .await
}

/// Makes the parts and puts the old table among them. Returns why not, if
/// somebody has changed the table since the first look.
async fn divide(conn: &mut PgConnection, parts: u16) -> sqlx::Result<Option<Parts>> {
    let indexes = present(conn).await?;
    let rights_before = rights(conn, "claims").await?;
    let mut tx = conn.begin().await?;
    // First the new tables. Nobody waits for these.
    run(
        &mut tx,
        format!(
            "CREATE TABLE {NEW} (LIKE claims INCLUDING DEFAULTS INCLUDING STORAGE,
             CONSTRAINT claims_readable_1 {}, CONSTRAINT {} {}) PARTITION BY RANGE (bucket)",
            *DEFINITION, CHECKS[0].0, CHECKS[0].1
        ),
    )
    .await?;
    let bounds = bounds(parts);
    for (from, to) in &bounds {
        let part = format!("claims_{from:05}");
        for statement in [
            format!("CREATE TABLE {part} PARTITION OF {NEW} FOR VALUES FROM ({from}) TO ({to})"),
            format!("ALTER TABLE {part} ADD PRIMARY KEY (tenant_id, id)"),
        ] {
            run(&mut tx, statement).await?;
        }
    }
    for (name, columns) in INDEXES {
        // An index whose build was interrupted is built again later.
        if indexes.iter().any(|(there, valid)| there == name && *valid) {
            run(
                &mut tx,
                format!("CREATE INDEX {name}_new ON {NEW} {columns}"),
            )
            .await?;
        }
    }
    for statement in [
        format!(
            "CREATE TRIGGER governance_claim_stamp BEFORE INSERT ON {NEW}
             FOR EACH ROW EXECUTE FUNCTION stamp_governance_record()"
        ),
        format!(
            "CREATE TRIGGER certified_claim_changed AFTER INSERT OR UPDATE OR DELETE ON {NEW}
             FOR EACH ROW EXECUTE FUNCTION retire_certified_claim()"
        ),
    ] {
        run(&mut tx, statement).await?;
    }
    // A Server names the parts, so its role needs the same rights there.
    for (from, _) in &bounds {
        copy_rights(&mut tx, "claims", &format!("claims_{from:05}")).await?;
    }
    copy_rights(&mut tx, "claims", NEW).await?;
    // From here on requests wait.
    run(
        &mut tx,
        "LOCK TABLE claims IN ACCESS EXCLUSIVE MODE".to_owned(),
    )
    .await?;
    if let Some(names) = additions(&mut tx, "claims", &ours()).await? {
        tx.rollback().await?;
        return Ok(Some(Parts::Additions(names)));
    }
    if present(&mut tx).await? != indexes {
        // The next pass takes the other indexes.
        tx.rollback().await?;
        return Ok(Some(Parts::Postponed));
    }
    run(&mut tx, format!("ALTER TABLE claims RENAME TO {OLD}")).await?;
    // A GRANT does not wait for the lock on the table, only for a change of its
    // row in the catalog. So the rights stay as they are from here on.
    if rights(&mut tx, OLD).await? != rights_before {
        tx.rollback().await?;
        return Ok(Some(Parts::Postponed));
    }
    let mut statements: Vec<String> = TRIGGERS
        .iter()
        .map(|trigger| format!("DROP TRIGGER {trigger} ON {OLD}"))
        .collect();
    statements.push(format!("ALTER TABLE {NEW} RENAME TO claims"));
    for (name, valid) in &indexes {
        statements.push(format!(
            "ALTER INDEX {name} RENAME TO {}",
            part_index(OLD, name)
        ));
        if *valid {
            statements.push(format!("ALTER INDEX {name}_new RENAME TO {name}"));
        }
    }
    statements.extend([
        format!(
            "CREATE TRIGGER claims_of_old_lineages BEFORE INSERT ON {OLD}
             FOR EACH ROW EXECUTE FUNCTION refuse_claim_outside_its_bucket()"
        ),
        // The checks have proved this, so no row is read.
        format!("ALTER TABLE claims ATTACH PARTITION {OLD} FOR VALUES FROM (0) TO (1)"),
        format!("ALTER TABLE {OLD} DROP CONSTRAINT {}", CHECKS[1].0),
    ]);
    for statement in statements {
        run(&mut tx, statement).await?;
    }
    tx.commit().await?;
    Ok(None)
}

/// The name of an index of the table on one of its parts.
pub(crate) fn part_index(part: &str, index: &str) -> String {
    let rest = index
        .trim_start_matches("idx_")
        .trim_start_matches("claims_");
    format!("{part}_{rest}")
}

#[cfg(test)]
#[path = "claim_parts_tests.rs"]
mod tests;
