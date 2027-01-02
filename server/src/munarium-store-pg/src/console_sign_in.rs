// SPDX-License-Identifier: Apache-2.0
//! The sign-in settings that two people approved, and the record of changes.
use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use serde_json::Value;
use sqlx::{PgConnection, PgExecutor};
use uuid::Uuid;

/// Serializes decisions, starts and the offline command. One lock for the
/// database, because one environment can oblige a start in another.
pub async fn lock(db: &mut PgConnection) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext('munarium-console-sign-in'))")
        .execute(db)
        .await
        .map_err(storage_err)?;
    Ok(())
}

/// The installation and the key for the fingerprints of static tokens.
pub async fn installation(db: impl PgExecutor<'_>) -> Result<(Uuid, String)> {
    sqlx::query_as(
        "SELECT installation_id, fingerprint_key FROM server_installation CROSS JOIN console_sign_in_key",
    )
    .fetch_one(db)
    .await
    .map_err(storage_err)
}

#[derive(sqlx::FromRow)]
pub struct Approved {
    pub revision: i64,
    pub required: bool,
    pub digest: String,
    /// `None` when the caller already knows this revision.
    pub settings: Option<Value>,
}

/// The record of an environment. `known` is the revision whose content the
/// caller has already read.
pub async fn approved(
    db: impl PgExecutor<'_>,
    environment: &str,
    known: i64,
) -> Result<Option<Approved>> {
    sqlx::query_as(
        "SELECT revision, required, digest, CASE WHEN required AND revision <> $2 THEN settings END AS settings
         FROM console_sign_in_settings WHERE environment_id = $1",
    )
    .bind(environment)
    .bind(known)
    .fetch_optional(db)
    .await
    .map_err(storage_err)
}

/// An environment of this database in which the requirement is in force.
pub async fn required_elsewhere(
    db: impl PgExecutor<'_>,
    environment: &str,
) -> Result<Option<String>> {
    sqlx::query_scalar(
        "SELECT environment_id FROM console_sign_in_settings
         WHERE required AND environment_id <> $1 ORDER BY environment_id LIMIT 1",
    )
    .bind(environment)
    .fetch_optional(db)
    .await
    .map_err(storage_err)
}

/// Keeps settings for a later decision. Old ones that nobody decided go.
pub async fn offer(
    db: &mut PgConnection,
    environment: &str,
    digest: &str,
    settings: &Value,
    offered_by: &str,
) -> Result<()> {
    sqlx::query(
        "WITH old AS (DELETE FROM console_sign_in_candidates
             WHERE offered_at < clock_timestamp() - interval '30 days' AND digest <> $1)
         INSERT INTO console_sign_in_candidates (digest, environment_id, settings, offered_by)
         VALUES ($1, $2, $3, $4)
         ON CONFLICT (digest) DO UPDATE
             SET offered_by = EXCLUDED.offered_by, offered_at = clock_timestamp()",
    )
    .bind(digest)
    .bind(environment)
    .bind(settings)
    .bind(offered_by)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(())
}

pub async fn candidate(db: impl PgExecutor<'_>, digest: &str) -> Result<Option<(String, Value)>> {
    sqlx::query_as(
        "SELECT environment_id, settings FROM console_sign_in_candidates WHERE digest = $1",
    )
    .bind(digest)
    .fetch_optional(db)
    .await
    .map_err(storage_err)
}

/// The newest candidates that differ from what is in force.
pub async fn waiting(
    db: impl PgExecutor<'_>,
) -> Result<Vec<(String, String, String, DateTime<Utc>)>> {
    sqlx::query_as(
        "SELECT c.digest, c.environment_id, c.offered_by, c.offered_at
         FROM console_sign_in_candidates c
         WHERE NOT EXISTS (SELECT FROM console_sign_in_settings s
             WHERE s.environment_id = c.environment_id AND s.required AND s.digest = c.digest)
         ORDER BY c.offered_at DESC LIMIT 10",
    )
    .fetch_all(db)
    .await
    .map_err(storage_err)
}

#[derive(sqlx::FromRow, serde::Serialize)]
pub struct Change {
    pub environment_id: String,
    pub revision: i64,
    pub change: String,
    pub two_people: bool,
    pub decision_id: Option<Uuid>,
    pub digest: String,
    pub actor: String,
    pub reason: String,
    pub recorded_at: DateTime<Utc>,
}

/// The newest changes of one environment. `tenant` limits them to the tenant
/// whose operators decided; the offline command reads all.
pub async fn changes(
    db: impl PgExecutor<'_>,
    environment: &str,
    tenant: Option<&str>,
    limit: i64,
) -> Result<Vec<Change>> {
    sqlx::query_as(
        "SELECT environment_id, revision, change, two_people, decision_id, digest, actor, reason,
                recorded_at
         FROM console_sign_in_changes
         WHERE environment_id = $1 AND ($2::text IS NULL OR tenant_id = $2)
         ORDER BY revision DESC LIMIT $3",
    )
    .bind(environment)
    .bind(tenant)
    .bind(limit)
    .fetch_all(db)
    .await
    .map_err(storage_err)
}

pub struct Decision<'a> {
    pub environment: &'a str,
    pub tenant: &'a str,
    pub id: Uuid,
    pub actor: &'a str,
    pub reason: &'a str,
    pub digest: &'a str,
    pub settings: &'a Value,
    /// Whether the approved content keeps the requirement.
    pub required: bool,
}

/// Puts approved settings in force. The caller holds the lock and compared
/// the revision in the same transaction.
pub async fn approve(db: &mut PgConnection, decision: Decision<'_>) -> Result<i64> {
    sqlx::query_scalar(
        "WITH stored AS (
             INSERT INTO console_sign_in_settings (environment_id, revision, required, digest, settings)
             VALUES ($1, 1, $2, $3, $4)
             ON CONFLICT (environment_id) DO UPDATE SET
                 revision = console_sign_in_settings.revision + 1, required = EXCLUDED.required,
                 digest = EXCLUDED.digest, settings = EXCLUDED.settings
             RETURNING revision)
         INSERT INTO console_sign_in_changes
             (environment_id, revision, tenant_id, change, two_people, decision_id, digest, actor, reason)
         SELECT $1, revision, $5, 'approved', true, $6, $3, $7, $8 FROM stored
         RETURNING revision",
    )
    .bind(decision.environment)
    .bind(decision.required)
    .bind(decision.digest)
    .bind(decision.settings)
    .bind(decision.tenant)
    .bind(decision.id)
    .bind(decision.actor)
    .bind(decision.reason)
    .fetch_one(db)
    .await
    .map_err(storage_err)
}

/// Ends the requirement without a second person. `None` when it was not in
/// force, and then nothing is recorded.
pub async fn end(
    db: &mut PgConnection,
    environment: &str,
    actor: &str,
    reason: &str,
) -> Result<Option<i64>> {
    sqlx::query_scalar(
        "WITH ended AS (
             UPDATE console_sign_in_settings SET required = false, revision = revision + 1
             WHERE environment_id = $1 AND required
             RETURNING revision, digest)
         INSERT INTO console_sign_in_changes
             (environment_id, revision, tenant_id, change, two_people, digest, actor, reason)
         SELECT $1, ended.revision, last.tenant_id, 'ended', false, ended.digest, $2, $3
         FROM ended CROSS JOIN LATERAL (
             SELECT tenant_id FROM console_sign_in_changes
             WHERE environment_id = $1 ORDER BY revision DESC LIMIT 1) last
         RETURNING revision",
    )
    .bind(environment)
    .bind(actor)
    .bind(reason)
    .fetch_optional(db)
    .await
    .map_err(storage_err)
}
