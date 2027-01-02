// SPDX-License-Identifier: Apache-2.0
//! The identity of this installation and its recovery epoch, as a pair. Each
//! change locks and checks the one row again. A wrong installation, a missing
//! row or an overflow leaves the pair as it was.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub type Witness = (Uuid, i64);

pub async fn show(db: &mut PgConnection) -> Result<Witness> {
    sqlx::query_as("SELECT installation_id, recovery_epoch FROM server_installation")
        .fetch_one(db)
        .await
        .map_err(storage_err)
}

/// Raise the epoch above the stored one and above `previous`.
pub async fn advance(db: &mut PgConnection, installation: Uuid, previous: i64) -> Result<Witness> {
    sqlx::query_as(
        "UPDATE server_installation SET recovery_epoch = GREATEST(recovery_epoch, $2) + 1
                 WHERE installation_id = $1 RETURNING installation_id, recovery_epoch",
    )
    .bind(installation)
    .bind(previous)
    .fetch_one(db)
    .await
    .map_err(storage_err)
}

/// Make the copy of an installation a new one.
pub async fn separate(db: &mut PgConnection, installation: Uuid) -> Result<Witness> {
    sqlx::query_as(
        "UPDATE server_installation SET installation_id = gen_random_uuid(), recovery_epoch = 0
                 WHERE installation_id = $1 RETURNING installation_id, recovery_epoch",
    )
    .bind(installation)
    .fetch_one(db)
    .await
    .map_err(storage_err)
}

/// When a replica of an environment last reported.
#[derive(Default, sqlx::FromRow)]
pub struct Heartbeats {
    /// With another version, and still valid.
    pub different: Option<DateTime<Utc>>,
    /// Still valid.
    pub live: Option<DateTime<Utc>>,
    /// No longer valid.
    pub expired: Option<DateTime<Utc>>,
}

#[derive(sqlx::FromRow)]
pub struct Observation {
    pub installation_id: Uuid,
    pub recovery_epoch: i64,
    #[sqlx(flatten)]
    pub heartbeats: Heartbeats,
}

/// A single snapshot of the installation and of one environment. No
/// identities, addresses or peer configuration leave PostgreSQL.
pub async fn observe(pool: &PgPool, environment: &str, version: &str) -> Result<Observation> {
    sqlx::query_as(
        "SELECT installation_id, recovery_epoch, different, live, expired
         FROM server_installation CROSS JOIN (
            SELECT max(last_seen_at) FILTER (WHERE expires_at > now() AND version <> $2) AS different,
                   max(last_seen_at) FILTER (WHERE expires_at > now()) AS live,
                   max(last_seen_at) FILTER (WHERE expires_at <= now()) AS expired
            FROM server_replica_heartbeats WHERE environment_id = $1
         ) observed",
    )
    .bind(environment)
    .bind(version)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// Whether the database answers.
pub async fn answers(pool: &PgPool) -> bool {
    sqlx::query("SELECT 1").execute(pool).await.is_ok()
}
