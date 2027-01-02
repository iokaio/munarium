// SPDX-License-Identifier: Apache-2.0
//! The quotas of tenants and applications and the history of their changes.
//! An empty application ID stands for the tenant itself.
//!
//! The functions return the error of the database, so that the caller can log
//! its code and answer with its own text.

use crate::quota::{MINUTE, STORED};
use sqlx::{PgConnection, PgExecutor};

#[derive(Debug, sqlx::FromRow)]
pub struct Usage {
    pub quota: String,
    pub value: Option<i64>,
    pub revision: i64,
    /// Units issued in this UTC minute, or committed bytes.
    pub used: i64,
}

pub async fn is_registered(db: impl PgExecutor<'_>, tenant: &str, app: &str) -> sqlx::Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM application_registrations WHERE tenant_id=$1 AND application_id=$2)",
    )
    .bind(tenant)
    .bind(app)
    .fetch_one(db)
    .await
}

pub async fn usage(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
    quota: &str,
) -> sqlx::Result<Option<Usage>> {
    sqlx::query_as(
        "SELECT p.quota,p.ceiling AS value,p.revision,
        CASE WHEN p.quota=$4 THEN
            CASE WHEN p.window_id=floor(extract(epoch FROM statement_timestamp())/60)::bigint THEN p.issued ELSE 0 END
            ELSE COALESCE(b.used,0) END AS used
        FROM quota_policies p LEFT JOIN quota_bytes b ON b.tenant_id=p.tenant_id AND b.application_id=p.application_id
            AND b.bucket=CASE WHEN p.quota=$5 THEN -1 ELSE floor(extract(epoch FROM statement_timestamp())/86400)::bigint END
        WHERE p.tenant_id=$1 AND p.application_id=$2 AND p.quota=$3",
    )
    .bind(tenant)
    .bind(app)
    .bind(quota)
    .bind(MINUTE)
    .bind(STORED)
    .fetch_optional(db)
    .await
}

pub struct Change<'a> {
    pub app: &'a str,
    pub quota: &'a str,
    /// The new revision.
    pub revision: i64,
    pub actor: &'a str,
    pub by_operator: bool,
    pub before: Option<i64>,
    /// `None` removes the limit.
    pub ceiling: Option<i64>,
}

/// Set the quota and add the change to the history. The caller holds
/// [`crate::quota::lock`] in this transaction and has checked the revision.
pub async fn set(db: &mut PgConnection, tenant: &str, change: &Change<'_>) -> sqlx::Result<()> {
    sqlx::query(
        "INSERT INTO quota_policies (tenant_id,application_id,quota,revision,ceiling)
        VALUES ($1,$2,$3,$4,$5) ON CONFLICT (tenant_id,application_id,quota)
        DO UPDATE SET revision=excluded.revision,ceiling=excluded.ceiling",
    )
    .bind(tenant)
    .bind(change.app)
    .bind(change.quota)
    .bind(change.revision)
    .bind(change.ceiling)
    .execute(&mut *db)
    .await?;
    sqlx::query(
        "INSERT INTO quota_changes(tenant_id,application_id,quota,revision,actor,operator_change,previous_ceiling,ceiling)
        VALUES($1,$2,$3,$4,$5,$6,$7,$8)",
    )
    .bind(tenant)
    .bind(change.app)
    .bind(change.quota)
    .bind(change.revision)
    .bind(change.actor)
    .bind(change.by_operator)
    .bind(change.before)
    .bind(change.ceiling)
    .execute(db)
    .await?;
    Ok(())
}

/// A limit of requests per minute.
#[derive(sqlx::FromRow)]
pub struct Policy {
    pub application_id: String,
    pub revision: i64,
    /// The time of the database at this read.
    pub seconds: i64,
}

/// The limits of the tenant and of the application, if they are set.
pub async fn per_minute(
    db: impl PgExecutor<'_>,
    tenant: &str,
    app: &str,
) -> sqlx::Result<Vec<Policy>> {
    sqlx::query_as(
        "SELECT application_id,revision,
        floor(extract(epoch FROM statement_timestamp()))::bigint AS seconds
        FROM quota_policies WHERE tenant_id=$1 AND application_id IN ('',$2)
        AND quota=$3 AND ceiling IS NOT NULL ORDER BY application_id",
    )
    .bind(tenant)
    .bind(app)
    .bind(MINUTE)
    .fetch_all(db)
    .await
}
