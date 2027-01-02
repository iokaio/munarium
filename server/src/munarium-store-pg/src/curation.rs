// SPDX-License-Identifier: Apache-2.0
//! What users say about answers and vocabularies, and the reviews of it. A
//! record never changes the answer or the vocabulary that it is about.
//!
//! The caller decides who sees a record. Therefore the functions here work on
//! its transaction, which [`begin`] opens, and the record stays its own type.

pub mod reviews;

use munarium_core::{KernelError, Result};
use serde::{de::DeserializeOwned, Serialize};
use sqlx::{types::Json, PgConnection, PgPool, Postgres, Transaction};

/// An error without the text of the driver, which can contain a whole record.
pub fn failed(operation: &'static str) -> impl FnOnce(sqlx::Error) -> KernelError {
    move |error| {
        let class = match &error {
            sqlx::Error::Database(e) => e.code().unwrap_or("database".into()),
            sqlx::Error::PoolTimedOut => "pool_timeout".into(),
            sqlx::Error::PoolClosed => "pool_closed".into(),
            sqlx::Error::Io(_) => "io".into(),
            sqlx::Error::Tls(_) => "tls".into(),
            sqlx::Error::Protocol(_) => "protocol".into(),
            sqlx::Error::Decode(_) | sqlx::Error::ColumnDecode { .. } => "decode".into(),
            sqlx::Error::RowNotFound => "row_not_found".into(),
            sqlx::Error::Encode(_) => "encode".into(),
            sqlx::Error::ColumnNotFound(_)
            | sqlx::Error::ColumnIndexOutOfBounds { .. }
            | sqlx::Error::TypeNotFound { .. } => "schema".into(),
            sqlx::Error::Configuration(_) => "configuration".into(),
            sqlx::Error::InvalidArgument(_) => "invalid_argument".into(),
            sqlx::Error::WorkerCrashed => "worker_crashed".into(),
            sqlx::Error::BeginFailed | sqlx::Error::InvalidSavePointStatement => {
                "transaction".into()
            }
            _ => "driver".into(),
        };
        KernelError::Storage(format!("curation operation={operation} class={class}"))
    }
}

/// A snapshot to read from, or the only writer of this tenant.
pub async fn begin(
    pool: &PgPool,
    tenant: &str,
    write: bool,
) -> Result<Transaction<'static, Postgres>> {
    let mut tx = pool.begin().await.map_err(failed("begin"))?;
    if write {
        // A sequence alone can let a later id commit first. Allocate under
        // this same tenant lock as the count check and idempotency claim.
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('curation/' || $1,0))")
            .bind(tenant)
            .execute(&mut *tx)
            .await
            .map_err(failed("lock_tenant"))?;
    } else {
        sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .execute(&mut *tx)
            .await
            .map_err(failed("read_snapshot"))?;
    }
    Ok(tx)
}

pub async fn commit(tx: Transaction<'static, Postgres>, operation: &'static str) -> Result<()> {
    tx.commit().await.map_err(failed(operation))
}

/// An answer that a record can be about.
#[derive(Clone)]
pub struct Turn<H, E> {
    pub uid: String,
    pub runbook_ref: String,
    pub collections_searched: Vec<String>,
    pub hits: H,
    pub envelope: E,
}

type TurnRow<H, E> = (String, String, Vec<String>, Json<H>, Json<E>);

/// The turn and its session stay until the caller commits.
pub async fn turn<H, E>(
    db: &mut PgConnection,
    tenant: &str,
    session: &str,
    ordinal: i32,
) -> Result<Option<Turn<H, E>>>
where
    H: DeserializeOwned + Send + Unpin + 'static,
    E: DeserializeOwned + Send + Unpin + 'static,
{
    let row: Option<TurnRow<H, E>> = sqlx::query_as(
        "SELECT s.uid, s.runbook_ref, t.collections_searched, t.hits, t.envelope
         FROM session_turns t JOIN sessions s
         ON (s.tenant_id,s.id,s.uid)=(t.tenant_id,t.session_id,t.uid)
         WHERE t.tenant_id=$1 AND t.session_id=$2 AND t.ordinal=$3 FOR SHARE OF s,t",
    )
    .bind(tenant)
    .bind(session)
    .bind(ordinal)
    .fetch_optional(db)
    .await
    .map_err(failed("load_turn"))?;
    Ok(row.map(
        |(uid, runbook_ref, collections_searched, hits, envelope)| Turn {
            uid,
            runbook_ref,
            collections_searched,
            hits: hits.0,
            envelope: envelope.0,
        },
    ))
}

pub async fn has_turn(
    db: &mut PgConnection,
    tenant: &str,
    session: &str,
    ordinal: i32,
    uid: &str,
) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM session_turns
         WHERE tenant_id=$1 AND session_id=$2 AND ordinal=$3 AND uid=$4)",
    )
    .bind(tenant)
    .bind(session)
    .bind(ordinal)
    .bind(uid)
    .fetch_one(db)
    .await
    .map_err(failed("check_turn"))
}

#[derive(Clone, sqlx::FromRow)]
pub struct Collection {
    pub id: String,
    pub name: String,
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub status: String,
    /// The revision of its vocabulary, for a proposal only. Otherwise 0.
    pub revision: i64,
    /// A source of its active index version is denied.
    pub withheld: bool,
}

#[derive(Clone, Copy)]
pub enum CollectionKey<'a> {
    Id(&'a str),
    Name(&'a str),
}

/// For a write, the collection stays as it is until the caller commits.
pub async fn collection(
    db: &mut PgConnection,
    tenant: &str,
    key: CollectionKey<'_>,
    write: bool,
) -> Result<Option<Collection>> {
    let mut sql = String::from(
        "SELECT c.id,c.name,c.access_level,c.compartments,c.status,
         0::bigint AS revision,
         collection_retention_denied(c.tenant_id,c.id,(SELECT manifest->'retention_exclusions'
           FROM index_versions WHERE tenant_id=c.tenant_id AND collection_id=c.id AND active)) AS withheld
         FROM collections c
         WHERE c.tenant_id=$1 AND ",
    );
    let (value, condition, lock) = match key {
        CollectionKey::Name(name) => (name, "c.name=$2", " FOR SHARE OF c"),
        // Lock the parent before checking a proposal, including when no
        // vocabulary exists yet. Its FK prevents an initial PUT racing the
        // revision-zero case.
        CollectionKey::Id(id) => (id, "c.id=$2", " FOR UPDATE OF c"),
    };
    sql.push_str(condition);
    if write {
        sql.push_str(lock);
    }
    let mut row = sqlx::query_as::<_, Collection>(&sql)
        .bind(tenant)
        .bind(value)
        .fetch_optional(&mut *db)
        .await
        .map_err(failed("load_collection"))?;
    if let (Some(collection), true, CollectionKey::Id(id)) = (&mut row, write, key) {
        collection.revision = sqlx::query_scalar(
            "SELECT revision FROM collection_vocabularies
             WHERE tenant_id=$1 AND collection_id=$2 FOR SHARE",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(failed("load_revision"))?
        .unwrap_or(0);
    }
    Ok(row)
}

/// Whether the retention policy denies one of these sources.
pub async fn denied(db: &mut PgConnection, tenant: &str, sources: &[String]) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM source_retention
         WHERE tenant_id=$1 AND source_id=ANY($2) AND denied)",
    )
    .bind(tenant)
    .bind(sources)
    .fetch_one(db)
    .await
    .map_err(failed("check_retention"))
}

pub async fn find<R>(db: &mut PgConnection, tenant: &str, id: i64) -> Result<Option<R>>
where
    R: DeserializeOwned + Send + Unpin + 'static,
{
    let record = sqlx::query_scalar::<_, Json<R>>(
        "SELECT record FROM curation_records WHERE tenant_id=$1 AND id=$2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(db)
    .await
    .map_err(failed("find_record"))?;
    Ok(record.map(|r| r.0))
}

/// The next records of a kind, by ID.
pub struct Batch<'a> {
    pub kind: &'a str,
    pub after: i64,
    pub limit: i64,
    /// Only the records of this author.
    pub author: Option<&'a str>,
}

pub async fn batch<R>(db: &mut PgConnection, tenant: &str, page: Batch<'_>) -> Result<Vec<R>>
where
    R: DeserializeOwned + Send + Unpin + 'static,
{
    let sql = if page.author.is_some() {
        "SELECT record FROM curation_records
         WHERE tenant_id=$1 AND kind=$2 AND id>$3 AND author=$5
         ORDER BY id LIMIT $4"
    } else {
        "SELECT record FROM curation_records
         WHERE tenant_id=$1 AND kind=$2 AND id>$3 ORDER BY id LIMIT $4"
    };
    let mut query = sqlx::query_scalar::<_, Json<R>>(sql)
        .bind(tenant)
        .bind(page.kind)
        .bind(page.after)
        .bind(page.limit);
    if let Some(author) = page.author {
        query = query.bind(author);
    }
    let rows = query.fetch_all(db).await.map_err(failed("list_records"))?;
    Ok(rows.into_iter().map(|r| r.0).collect())
}

/// The record that an earlier request with this key made. A key that another
/// request used is an error.
pub async fn replay(
    db: &mut PgConnection,
    tenant: &str,
    key: &str,
    hash: &str,
) -> Result<Option<String>> {
    sqlx::query(
        "SELECT pg_advisory_xact_lock(
         hashtextextended('command-recovery/' || $1 || '/' || $2,0))",
    )
    .bind(tenant)
    .bind(key)
    .execute(&mut *db)
    .await
    .map_err(failed("lock_key"))?;
    let row: Option<(String, Option<String>)> = sqlx::query_as(
        "SELECT request_hash,response_body FROM command_receipts
         WHERE tenant_id=$1 AND key=$2
         UNION ALL SELECT request_hash,response_body FROM idempotency_keys
         WHERE tenant_id=$1 AND key=$2",
    )
    .bind(tenant)
    .bind(key)
    .fetch_optional(db)
    .await
    .map_err(failed("load_receipt"))?;
    match row {
        Some((h, Some(id))) if h == hash => Ok(Some(id)),
        Some(_) => Err(KernelError::IdempotencyMismatch),
        None => Ok(None),
    }
}

/// The ID of the next record, or `None` if the author has `max` records.
pub async fn reserve(
    db: &mut PgConnection,
    tenant: &str,
    author: &str,
    max: usize,
) -> Result<Option<i64>> {
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM curation_records WHERE tenant_id=$1 AND author=$2",
    )
    .bind(tenant)
    .bind(author)
    .fetch_one(&mut *db)
    .await
    .map_err(failed("count_records"))?;
    if n as usize >= max {
        return Ok(None);
    }
    sqlx::query_scalar("SELECT nextval('curation_record_ids')")
        .fetch_one(db)
        .await
        .map(Some)
        .map_err(failed("allocate_id"))
}

pub struct NewRecord<'a, R> {
    pub id: i64,
    pub author: &'a str,
    pub kind: &'a str,
    /// The answer that it is about.
    pub turn: Option<(&'a str, i32)>,
    /// The collection whose vocabulary it is about.
    pub collection: Option<&'a str>,
    pub record: &'a R,
}

/// Save a record with the receipt of its request.
pub async fn save<R: Serialize + Sync>(
    db: &mut PgConnection,
    tenant: &str,
    key: &str,
    hash: &str,
    new: NewRecord<'_, R>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO curation_records
        (tenant_id,id,author,kind,session_id,ordinal,collection_id,record)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(tenant)
    .bind(new.id)
    .bind(new.author)
    .bind(new.kind)
    .bind(new.turn.map(|t| t.0))
    .bind(new.turn.map(|t| t.1))
    .bind(new.collection)
    .bind(Json(new.record))
    .execute(&mut *db)
    .await
    .map_err(failed("insert_record"))?;
    let inserted = sqlx::query(
        "INSERT INTO idempotency_keys
        (tenant_id,key,request_hash,response_body,status_code)
        VALUES($1,$2,$3,$4,200) ON CONFLICT DO NOTHING",
    )
    .bind(tenant)
    .bind(key)
    .bind(hash)
    .bind(new.id.to_string())
    .execute(db)
    .await
    .map_err(failed("insert_receipt"))?;
    if inserted.rows_affected() != 1 {
        return Err(KernelError::IdempotencyMismatch);
    }
    Ok(())
}
