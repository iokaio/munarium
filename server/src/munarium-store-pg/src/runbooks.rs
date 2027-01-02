// SPDX-License-Identifier: Apache-2.0
//! The applied runbooks of a tenant, as the YAML text that was applied, and
//! their removal in two steps.
//!
//! A runbook is named by its reference `name@version`, or by its name alone,
//! which means the highest version.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use sqlx::PgPool;

/// Reference and text of every version that was not removed.
pub async fn available(pool: &PgPool, tenant: &str) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT runbook_ref, yaml FROM runbooks WHERE tenant_id = $1 AND status != 'removed'",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Reference and text of every version in use, without those whose removal was
/// requested, in the order of the references.
pub async fn active(pool: &PgPool, tenant: &str) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT runbook_ref, yaml
           FROM runbooks
          WHERE tenant_id = $1 AND status = 'active'
          ORDER BY runbook_ref",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// A stored version with the dates of its life.
#[derive(Debug, Clone, sqlx::FromRow)]
pub struct Runbook {
    pub runbook_ref: String,
    pub yaml: String,
    /// `active`, `remove_requested` or `removed`.
    pub status: String,
    pub created_at: String,
    pub updated_at: String,
    pub removal_requested_by: Option<String>,
    pub removal_requested_at: Option<String>,
    pub removed_at: Option<String>,
}

/// The version that `name_or_ref` means. A removed one only if the caller
/// asks for it.
pub async fn find(
    pool: &PgPool,
    tenant: &str,
    name_or_ref: &str,
    include_removed: bool,
) -> Result<Option<Runbook>> {
    sqlx::query_as(
        "SELECT runbook_ref, yaml, status, created_at::text, updated_at::text,
                removal_requested_by, removal_requested_at::text, removed_at::text
           FROM runbooks
          WHERE tenant_id = $1 AND (runbook_ref = $2 OR split_part(runbook_ref, '@', 1) = $2)
            AND ($3 OR status != 'removed')
          -- numeric version ordering: '@10' must beat '@9'
          ORDER BY COALESCE(NULLIF(split_part(runbook_ref, '@', 2), '')::int, 0) DESC
          LIMIT 1",
    )
    .bind(tenant)
    .bind(name_or_ref)
    .bind(include_removed)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// Every version by its reference.
pub async fn list(pool: &PgPool, tenant: &str, include_removed: bool) -> Result<Vec<Runbook>> {
    sqlx::query_as(
        "SELECT runbook_ref, yaml, status, created_at::text, updated_at::text,
                removal_requested_by, removal_requested_at::text, removed_at::text
           FROM runbooks
          WHERE tenant_id = $1 AND ($2 OR status != 'removed')
          ORDER BY runbook_ref",
    )
    .bind(tenant)
    .bind(include_removed)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// The references of every version with this name, also removed ones.
pub async fn versions(pool: &PgPool, tenant: &str, name: &str) -> Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT runbook_ref FROM runbooks
          WHERE tenant_id = $1 AND runbook_ref LIKE $2 || '@%'
          ORDER BY runbook_ref",
    )
    .bind(tenant)
    .bind(name)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

pub async fn status(pool: &PgPool, tenant: &str, runbook_ref: &str) -> Result<Option<String>> {
    sqlx::query_scalar("SELECT status FROM runbooks WHERE tenant_id = $1 AND runbook_ref = $2")
        .bind(tenant)
        .bind(runbook_ref)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)
}

/// Store a version, or replace its text. This ends a requested removal, which
/// was meant for the earlier text.
pub async fn put(pool: &PgPool, tenant: &str, runbook_ref: &str, yaml: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, $2, $3)
         ON CONFLICT (tenant_id, runbook_ref)
           DO UPDATE SET yaml = EXCLUDED.yaml, updated_at = now(),
                         status = 'active', removal_id = NULL,
                         removal_requested_at = NULL, removal_requested_by = NULL",
    )
    .bind(tenant)
    .bind(runbook_ref)
    .bind(yaml)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// The removal of one version. Its status decides which step may follow, and
/// the caller checks that.
pub struct Removal<'a> {
    pub pool: &'a PgPool,
    pub tenant: &'a str,
    pub runbook_ref: &'a str,
}

/// How far a removal is: status, ID and time of the request.
pub type Requested = (String, Option<String>, Option<DateTime<Utc>>);

impl Removal<'_> {
    pub async fn state(&self) -> Result<Option<Requested>> {
        sqlx::query_as(
            "SELECT status, removal_id, removal_requested_at
               FROM runbooks WHERE tenant_id = $1 AND runbook_ref = $2",
        )
        .bind(self.tenant)
        .bind(self.runbook_ref)
        .fetch_optional(self.pool)
        .await
        .map_err(storage_err)
    }

    pub async fn request(&self, removal_id: &str, by: &str) -> Result<()> {
        sqlx::query(
            "UPDATE runbooks
                SET status = 'remove_requested', removal_id = $3,
                    removal_requested_at = now(), removal_requested_by = $4,
                    updated_at = now()
              WHERE tenant_id = $1 AND runbook_ref = $2",
        )
        .bind(self.tenant)
        .bind(self.runbook_ref)
        .bind(removal_id)
        .bind(by)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    /// Put the version back into service after a request that nobody confirmed.
    pub async fn lapse(&self) -> Result<()> {
        sqlx::query(
            "UPDATE runbooks SET status = 'active', removal_id = NULL, updated_at = now()
              WHERE tenant_id = $1 AND runbook_ref = $2",
        )
        .bind(self.tenant)
        .bind(self.runbook_ref)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    pub async fn finish(&self) -> Result<()> {
        sqlx::query(
            "UPDATE runbooks SET status = 'removed', removed_at = now(), updated_at = now()
              WHERE tenant_id = $1 AND runbook_ref = $2",
        )
        .bind(self.tenant)
        .bind(self.runbook_ref)
        .execute(self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }
}
