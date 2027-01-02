// SPDX-License-Identifier: Apache-2.0
//! The items that need a review, each with its latest action. The actions of
//! an item are appended, never changed.

use super::failed;
use munarium_core::{KernelError, Result};
use serde::{de::DeserializeOwned, Serialize};
use serde_json::Value;
use sqlx::{types::Json, PgConnection};

/// An item by kind, number and claim ID, in the order of the list. Number or
/// claim ID is empty, depending on the kind.
pub type Key = (String, i64, String);

/// What the caller may see and wants to see.
pub struct Reviews<'a> {
    pub tenant: &'a str,
    pub lineage: bool,
    pub level: i32,
    pub compartments: &'a [String],
    pub runbooks: Option<&'a [String]>,
    pub kind: Option<&'a str>,
    pub collection: Option<&'a str>,
    pub state: Option<&'a str>,
    pub assignee: Option<&'a str>,
    /// Only this item, with its subject.
    pub id: Option<&'a str>,
    /// What a decision refers to. The row tells if that is right.
    pub superseding_claim: Option<&'a str>,
    pub vocabulary_revision: Option<i64>,
    pub idle_secs: f64,
}

/// An item. `K` says how the author was identified, `A` is an action.
#[derive(sqlx::FromRow)]
pub struct Review<K, A> {
    pub id: String,
    pub kind: String,
    pub author: Option<String>,
    pub author_kind: Option<Json<K>>,
    pub version_id: Option<String>,
    pub collections: Vec<String>,
    pub ended_by: Option<String>,
    pub subject: Option<Value>,
    pub latest: Option<Json<A>>,
    pub verified: bool,
}

/// The next items after `after` in one snapshot. [`select`] still
/// decides which of them the caller sees.
pub async fn batch(
    db: &mut PgConnection,
    q: &Reviews<'_>,
    after: &Key,
    limit: i64,
) -> Result<Vec<Key>> {
    sqlx::query_as(include_str!("review_batch.sql"))
        .bind(q.tenant)
        .bind(q.lineage)
        .bind(q.kind)
        .bind(&after.0)
        .bind(after.1)
        .bind(&after.2)
        .bind(limit)
        .bind(q.collection.is_none())
        .bind(q.state)
        .bind(q.assignee)
        .fetch_all(db)
        .await
        .map_err(failed("review_batch"))
}

/// The items of `batch` that the caller may see and asked for.
pub async fn select<K, A>(
    db: &mut PgConnection,
    q: &Reviews<'_>,
    batch: &[Key],
    limit: i64,
) -> Result<Vec<Review<K, A>>>
where
    K: DeserializeOwned + Send + Unpin + 'static,
    A: DeserializeOwned + Send + Unpin + 'static,
{
    let mut claims = Vec::new();
    let mut findings = Vec::new();
    let mut records = Vec::new();
    let mut certifications = Vec::new();
    for (kind, number, claim) in batch {
        match kind.as_str() {
            "certification" => certifications.push(*number),
            "dispute" => claims.push(claim.as_str()),
            "finding" => findings.push(*number),
            "flag" | "proposal" => records.push(*number),
            _ => return Err(KernelError::Storage("curation storage failed".into())),
        }
    }
    sqlx::query_as(include_str!("review.sql"))
        .bind(q.tenant)
        .bind(q.lineage)
        .bind(q.level)
        .bind(q.compartments)
        .bind(q.runbooks)
        .bind(&claims)
        .bind(q.id)
        .bind(limit)
        .bind(q.kind)
        .bind(q.collection)
        .bind(q.state)
        .bind(q.assignee)
        .bind(q.superseding_claim)
        .bind(q.vocabulary_revision)
        .bind(q.idle_secs)
        .bind(&findings)
        .bind(&records)
        .bind(&certifications)
        .fetch_all(db)
        .await
        .map_err(failed("select_reviews"))
}

/// Request hash and action of an earlier write with this key.
pub async fn replay<A>(
    db: &mut PgConnection,
    tenant: &str,
    key: &str,
) -> Result<Option<(String, A)>>
where
    A: DeserializeOwned + Send + Unpin + 'static,
{
    let row: Option<(String, Json<A>)> = sqlx::query_as(
        "SELECT request_hash, record FROM review_actions
         WHERE tenant_id=$1 AND operation_key=$2",
    )
    .bind(tenant)
    .bind(key)
    .fetch_optional(db)
    .await
    .map_err(failed("replay_review"))?;
    Ok(row.map(|(hash, action)| (hash, action.0)))
}

pub struct NewAction<'a, A> {
    pub item: &'a str,
    /// The number of the action among those of its item.
    pub head: i64,
    pub key: &'a str,
    pub hash: &'a str,
    pub action: &'a A,
}

pub async fn append<A: Serialize + Sync>(
    db: &mut PgConnection,
    tenant: &str,
    new: NewAction<'_, A>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO review_actions
            (tenant_id,item,head,operation_key,request_hash,record)
         VALUES ($1,$2,$3,$4,$5,$6)",
    )
    .bind(tenant)
    .bind(new.item)
    .bind(new.head)
    .bind(new.key)
    .bind(new.hash)
    .bind(Json(new.action))
    .execute(db)
    .await
    .map_err(failed("append_review"))?;
    Ok(())
}

/// The actions of an item before `before`, newest first.
pub async fn history<A>(
    db: &mut PgConnection,
    tenant: &str,
    item: &str,
    before: i64,
    limit: i64,
) -> Result<Vec<A>>
where
    A: DeserializeOwned + Send + Unpin + 'static,
{
    let rows = sqlx::query_scalar::<_, Json<A>>(
        "SELECT record FROM review_actions
         WHERE tenant_id=$1 AND item=$2 AND head<$3 ORDER BY head DESC LIMIT $4",
    )
    .bind(tenant)
    .bind(item)
    .bind(before)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(failed("review_history"))?;
    Ok(rows.into_iter().map(|v| v.0).collect())
}
