// SPDX-License-Identifier: Apache-2.0
//! The identity of this installation and its recovery epoch, as a pair. Each
//! change locks and checks the one row again. A wrong installation, a missing
//! row or an overflow leaves the pair as it was.

use crate::storage_err;
use munarium_core::Result;
use sqlx::PgConnection;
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
