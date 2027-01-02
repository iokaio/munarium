// SPDX-License-Identifier: Apache-2.0
//! Work of a running Server that changes tables: the partitions of the ledger
//! and of the audit. PostgreSQL lets only the owner of a table do that. With the owner's
//! address set, such work runs on a connection of its own, which is closed after
//! it, so that requests never use the owner's role.

use crate::metrics::Metrics;
use munarium_core::{KernelError, Result};
use munarium_store_pg::partitions::{may_add_partitions, may_create_collections};
use sqlx::PgPool;

const GUIDE: &str = "server/docs/ops/connection-pooler.md#the-owners-address-without-a-pooler";

/// The connection for one piece of such work.
pub(crate) struct Tables {
    pool: PgPool,
    own: bool,
}

impl Tables {
    /// Without `direct`, the address of the owner, the pool of the requests
    /// serves.
    pub(crate) async fn open(requests: &PgPool, direct: Option<&str>) -> sqlx::Result<Self> {
        Ok(match direct {
            None => Self {
                pool: requests.clone(),
                own: false,
            },
            Some(url) => Self {
                pool: munarium_store_pg::session::pool_options()
                    .max_connections(1)
                    .connect(url)
                    .await?,
                own: true,
            },
        })
    }

    pub(crate) fn pool(&self) -> &PgPool {
        &self.pool
    }

    pub(crate) async fn close(self) {
        if self.own {
            self.pool.close().await;
        }
    }
}

/// The audit ranges that a start prepares, and the number of days for which the
/// audit is kept. A range is new when no Server has run for some days.
pub(crate) async fn start_audit(requests: &PgPool, metrics: &Metrics) -> Result<Option<u32>> {
    let direct = crate::settings::direct_database_url();
    let tables = Tables::open(requests, direct.as_deref())
        .await
        .map_err(|_| {
            KernelError::Storage("cannot connect with MUNARIUM_DATABASE_DIRECT_URL".into())
        })?;
    let retention = crate::interactions::ranges::startup(tables.pool(), metrics).await;
    if retention.is_err() {
        // Say what to set before the start fails.
        let _ = warn_of_missing_ownership(tables.pool(), requests).await;
    }
    tables.close().await;
    retention
}

/// One warning if a role lacks a right that Server needs for its tables.
pub(crate) async fn warn_of_missing_ownership(tables: &PgPool, requests: &PgPool) -> Result<()> {
    let mut lacks = Vec::new();
    if !may_add_partitions(tables, &["ledger_events", "interactions"]).await? {
        lacks.push(
            "the partitions of the ledger and of the audit cannot be added or removed; set \
             MUNARIUM_DATABASE_DIRECT_URL with the role that owns the tables",
        );
    }
    // A collection gets its partition inside the request that creates it,
    // from a function of the owner.
    if !may_create_collections(requests).await? {
        lacks.push(
            "new collections cannot be created; as the owner of the tables, run GRANT EXECUTE ON \
             FUNCTION create_collection_partition(text) TO the role of MUNARIUM_DATABASE_URL",
        );
    }
    if !lacks.is_empty() {
        tracing::warn!(
            reason = lacks.join(". "),
            guide = GUIDE,
            "the database role lacks a right"
        );
    }
    Ok(())
}
