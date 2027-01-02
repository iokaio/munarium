// SPDX-License-Identifier: Apache-2.0
//! The gates of an append need the newest fact and the anchor of each proposed
//! key, and not the whole lineage. This reads them by key.
//!
//! It needs three indexes. They are not in a migration, because building them
//! on a large table would hold up the start of Server and every write.
//! [`prepare`] builds them beside the running Servers. It also needs the
//! constraint of `claim_values`: the read of all claims fails if one of them
//! cannot be read, and a read by key does not see the others. Until all of
//! this is there, the gates read all claims.
use crate::{
    claim_parts::part_index,
    claim_values::DEFINITION,
    locked_anchors, row_to_claim,
    session_ranges::{limit_lock, run},
    storage_err, visible_claims, PgStore, CLAIM_COLUMNS,
};
use munarium_core::{
    gates::GateNeed, ledger::FactQuery, storage::GateView, storage::StorageBackend, types::*,
    KernelError, Result,
};
use sqlx::{postgres::PgConnectOptions, ConnectOptions, Connection, PgConnection, PgPool};
use std::{collections::HashSet, str::FromStr};

/// How the gates of an append read the lineage.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GateReads {
    /// All claims, for each append.
    #[default]
    Full,
    /// Both ways in one snapshot. The whole view decides.
    Compare,
    /// By key.
    Keyed,
}

impl FromStr for GateReads {
    type Err = &'static str;
    fn from_str(text: &str) -> std::result::Result<Self, Self::Err> {
        match text {
            "full" => Ok(Self::Full),
            "compare" => Ok(Self::Compare),
            "keyed" => Ok(Self::Keyed),
            _ => Err("must be full, compare or keyed"),
        }
    }
}

/// The text columns are unbounded and an index entry is not, so the indexes
/// hold a hash and the statements compare the text again.
pub(crate) const CLAIMS_OF_KEY: (&str, &str) = (
    "claims_newest_of_key",
    "(tenant_id, version_id, hashtextextended(subject || '.' || key, 0), seq)",
);
pub(crate) const CLAIMS_OF_SUBJECT: (&str, &str) = (
    "claims_newest_of_subject",
    "(tenant_id, version_id, hashtextextended(subject, 0), seq)",
);
const ANCHORS_OF_KEY: (&str, &str) = (
    "anchors_of_key",
    "(tenant_id, version_id, hashtextextended(detail_key, 0), seq)",
);
const INDEXES: [(&str, &str, &str); 3] = [
    (CLAIMS_OF_KEY.0, "claims", CLAIMS_OF_KEY.1),
    (CLAIMS_OF_SUBJECT.0, "claims", CLAIMS_OF_SUBJECT.1),
    (ANCHORS_OF_KEY.0, "anchors", ANCHORS_OF_KEY.1),
];

/// Builds the indexes and returns whether all of them are there. Safe at any
/// time and from several Servers: one of them works, the others return at once.
/// On divided claims it builds an index for each part and goes on where an
/// earlier build stopped.
/// It builds an index again whose build was interrupted. Reads and writes go on
/// meanwhile. `direct` is as for [`crate::claim_values::prepare`].
pub async fn prepare(pool: &PgPool, direct: Option<&PgConnectOptions>) -> Result<bool> {
    let mut pooled = pool.acquire().await.map_err(storage_err)?;
    let valid = valid_indexes(&mut pooled).await.map_err(storage_err)?;
    if valid.len() == INDEXES.len() {
        return Ok(true);
    }
    drop(pooled);
    // An own connection: a build can take hours and must not use the pool.
    let own = pool.connect_options();
    let mut conn = direct
        .unwrap_or(&own)
        .connect()
        .await
        .map_err(storage_err)?;
    let done = prepare_on(&mut conn).await;
    // Its lock and its settings end with the session.
    conn.close().await.map_err(storage_err)?;
    match done {
        // A transaction was in the way for a moment of this. The next call goes on.
        Err(e) if e.as_database_error().and_then(|e| e.code()).as_deref() == Some("55P03") => {
            Ok(false)
        }
        done => done.map_err(storage_err),
    }
}

async fn prepare_on(conn: &mut PgConnection) -> sqlx::Result<bool> {
    // Waiting here would hold up the builds: they wait for older statements.
    let mine: bool = sqlx::query_scalar(
        "SELECT pg_try_advisory_lock(hashtextextended('munarium:gate-reads', 0))",
    )
    .fetch_one(&mut *conn)
    .await?;
    if !mine {
        return Ok(false);
    }
    limit_lock(conn, "0").await?;
    let valid = valid_indexes(conn).await?;
    for (name, table, columns) in INDEXES {
        if valid.iter().any(|v| v == name) {
            continue;
        }
        let parts = parts(conn, table, name).await?;
        if parts.is_empty() {
            build(conn, name, table, columns).await?;
        } else {
            build_parts(conn, name, table, columns, parts).await?;
        }
    }
    Ok(valid_indexes(conn).await?.len() == INDEXES.len())
}

/// Reads and writes go on, so this may wait long for its locks.
async fn build(
    conn: &mut PgConnection,
    name: &str,
    table: &str,
    columns: &str,
) -> sqlx::Result<()> {
    let drop = format!("DROP INDEX CONCURRENTLY IF EXISTS {name}");
    run(conn, drop).await?;
    let create = format!("CREATE INDEX CONCURRENTLY {name} ON {table} {columns}");
    run(conn, create).await
}

/// The parts of a table without a part of this index. For each one: whether its
/// own index is valid, if it has one. No row if the table has no parts.
async fn parts(
    conn: &mut PgConnection,
    table: &str,
    index: &str,
) -> sqlx::Result<Vec<(String, Option<bool>)>> {
    let parts: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
          WHERE i.inhparent = $1::text::regclass
            AND NOT EXISTS (SELECT FROM pg_inherits a JOIN pg_index x ON x.indexrelid = a.inhrelid
                             WHERE a.inhparent = to_regclass($2) AND x.indrelid = c.oid)
          ORDER BY 1",
    )
    .bind(table)
    .bind(index)
    .fetch_all(&mut *conn)
    .await?;
    let mut found = Vec::new();
    for part in parts {
        let valid = sqlx::query_scalar(
            "SELECT indisvalid FROM pg_index
              WHERE indexrelid = to_regclass($1) AND indrelid = $2::text::regclass",
        )
        .bind(part_index(&part, index))
        .bind(&part)
        .fetch_optional(&mut *conn)
        .await?;
        found.push((part, valid));
    }
    Ok(found)
}

/// The index of the whole table becomes valid with the index of its last part.
/// PostgreSQL refuses a part whose index has another definition.
async fn build_parts(
    conn: &mut PgConnection,
    name: &str,
    table: &str,
    columns: &str,
    parts: Vec<(String, Option<bool>)>,
) -> sqlx::Result<()> {
    // Writes wait behind this one, so it does not wait long.
    limit_lock(conn, "250ms").await?;
    let whole = format!("CREATE INDEX IF NOT EXISTS {name} ON ONLY {table} {columns}");
    run(conn, whole).await?;
    for (part, valid) in parts {
        let own = part_index(&part, name);
        if valid != Some(true) {
            limit_lock(conn, "0").await?;
            build(conn, &own, &part, columns).await?;
            limit_lock(conn, "250ms").await?;
        }
        run(conn, format!("ALTER INDEX {name} ATTACH PARTITION {own}")).await?;
    }
    limit_lock(conn, "0").await
}

async fn valid_indexes(conn: &mut PgConnection) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT name FROM unnest($1::text[], $2::text[]) AS n(name, tab)
           JOIN pg_index ON indexrelid = to_regclass(name) AND indrelid = to_regclass(tab)
                        AND indisvalid",
    )
    .bind(INDEXES.map(|(name, ..)| name))
    .bind(INDEXES.map(|(_, table, _)| table))
    .fetch_all(conn)
    .await
}

/// Whether the indexes are valid and every stored claim can be read, in the
/// snapshot of the transaction.
async fn ready(conn: &mut PgConnection) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT (SELECT count(*) = cardinality($1) FROM unnest($1::text[], $3::text[]) AS n(name, tab)
                   JOIN pg_index ON indexrelid = to_regclass(name) AND indrelid = to_regclass(tab)
                                AND indisvalid)
            AND EXISTS (SELECT FROM pg_constraint
                         WHERE conrelid = 'claims'::regclass
                           AND conname = 'claims_readable_1' AND convalidated
                           AND pg_get_constraintdef(oid) = $2)",
    )
    .bind(INDEXES.map(|(name, ..)| name))
    .bind(DEFINITION.as_str())
    .bind(INDEXES.map(|(_, table, _)| table))
    .fetch_one(conn)
    .await
}

/// `None` if a parent and its child have given one number to two of these
/// facts. Nothing said which of them is the newer one, so the whole view is
/// read for them.
async fn by_key(
    conn: &mut PgConnection,
    tenant: &str,
    claims: &str,
    chain: &[String],
    pin: Seq,
    need: &GateNeed,
) -> Result<Option<MeshSnapshot>> {
    let keys: Vec<&String> = need.keys.iter().collect();
    let subjects: Vec<&String> = need.subjects.iter().collect();
    let seq = i64::try_from(pin).unwrap_or(i64::MAX);
    // For each version and each name the newest visible fact. The rule is the
    // one of `resolve_slice`.
    let rows = sqlx::query(&format!(
        "SELECT {CLAIM_COLUMNS} FROM unnest($2::text[]) AS v(id) CROSS JOIN LATERAL (
             SELECT f.* FROM unnest($4::text[]) AS w(name) CROSS JOIN LATERAL (
                 SELECT {CLAIM_COLUMNS} FROM {claims} AS c
                  WHERE c.tenant_id = $1 AND c.version_id = v.id AND c.seq <= $3
                    AND hashtextextended(c.subject || '.' || c.key, 0) = hashtextextended(w.name, 0)
                    AND c.subject || '.' || c.key = w.name
                    AND c.status = 'accepted'
                    AND NOT EXISTS (
                        SELECT FROM {claims} AS s
                         WHERE s.tenant_id = $1 AND s.supersedes_id = c.id
                           AND s.version_id = ANY($2) AND s.seq <= $3)
                  ORDER BY c.seq DESC LIMIT 1) f
             UNION ALL
             SELECT f.* FROM unnest($5::text[]) AS w(name) CROSS JOIN LATERAL (
                 SELECT {CLAIM_COLUMNS} FROM {claims} AS c
                  WHERE c.tenant_id = $1 AND c.version_id = v.id AND c.seq <= $3
                    AND hashtextextended(c.subject, 0) = hashtextextended(w.name, 0)
                    AND c.subject = w.name
                    AND c.status = 'accepted'
                    AND NOT EXISTS (
                        SELECT FROM {claims} AS s
                         WHERE s.tenant_id = $1 AND s.supersedes_id = c.id
                           AND s.version_id = ANY($2) AND s.seq <= $3)
                  ORDER BY c.seq DESC LIMIT 1) f) c
          ORDER BY c.seq, c.id"
    ))
    .bind(tenant)
    .bind(chain)
    .bind(seq)
    .bind(&keys)
    .bind(&subjects)
    .fetch_all(&mut *conn)
    .await
    .map_err(storage_err)?;
    let mut facts = rows.iter().map(row_to_claim).collect::<Result<Vec<_>>>()?;
    // A fact can be the newest of its key and of its subject.
    facts.dedup_by(|a, b| a.id == b.id);
    let mut numbers = HashSet::new();
    if !facts.iter().all(|fact| numbers.insert(fact.seq)) {
        return Ok(None);
    }
    let anchors = locked_anchors(conn, tenant, chain, Some(pin), Some(&keys), None).await?;
    Ok(Some(need.part_of(&MeshSnapshot {
        facts,
        anchors,
        as_of_seq: Some(pin),
        ..Default::default()
    })))
}

pub(crate) async fn gate_view(
    store: &PgStore,
    version_id: &str,
    pin: Seq,
    need: &GateNeed,
) -> Result<Option<GateView>> {
    // PostgreSQL refuses a text parameter with NUL.
    let nul = |names: &std::collections::BTreeSet<String>| names.iter().any(|n| n.contains('\0'));
    if store.gate_reads == GateReads::Full || nul(&need.keys) || nul(&need.subjects) {
        return Ok(None);
    }
    let chain = store.lineage(version_id).await?;
    let claims = store.place(version_id).await?.source();
    let mut tx = store
        .pool
        .begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
        .await
        .map_err(storage_err)?;
    let tenant = &store.tenant_id;
    if !ready(&mut tx).await.map_err(storage_err)? {
        return Ok(None);
    }
    if store.gate_reads == GateReads::Keyed {
        let part = by_key(&mut tx, tenant, &claims, &chain, pin, need).await?;
        tx.commit().await.map_err(storage_err)?;
        return Ok(part.map(|snapshot| GateView {
            snapshot: Ok(snapshot),
            compared: None,
        }));
    }
    let whole = async {
        let q = FactQuery {
            as_of_seq: Some(pin),
            ..Default::default()
        };
        Ok::<_, KernelError>(MeshSnapshot {
            facts: visible_claims(&mut tx, tenant, &claims, &chain, &q, None).await?,
            anchors: locked_anchors(&mut *tx, tenant, &chain, Some(pin), None, None).await?,
            as_of_seq: Some(pin),
            ..Default::default()
        })
    }
    .await;
    let part = by_key(&mut tx, tenant, &claims, &chain, pin, need).await;
    // Before the next reads take a connection.
    drop(tx);
    // The whole view has these parts too, and a row in them can make it fail.
    let whole = async {
        let whole = whole?;
        store.promises(version_id, Some(pin)).await?;
        store.counter_totals(version_id, Some(pin)).await?;
        Ok::<_, KernelError>(whole)
    }
    .await;
    let compared = match (&whole, &part) {
        (_, Ok(None)) => return Ok(None),
        (Ok(whole), Ok(Some(part))) => {
            let expected = need.part_of(whole);
            Some(expected.facts == part.facts && expected.anchors == part.anchors)
        }
        (Err(whole), Err(part)) => Some(whole.to_string() == part.to_string()),
        _ => Some(false),
    };
    Ok(Some(GateView {
        snapshot: whole,
        compared,
    }))
}
