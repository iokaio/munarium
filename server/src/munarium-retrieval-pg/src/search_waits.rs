// SPDX-License-Identifier: Apache-2.0
//! A version that waits for the search Servers, under the locks of an
//! activation.
use crate::{storage_err, PgRetrieval};
use munarium_core::{KernelError, Result};
use munarium_store_pg::{
    index_removals::{can_be_opened, is_bound, lock_version},
    run_leases::RunLease,
    search_servers::{Gate, Holders},
};
use sqlx::{Postgres, Transaction};

/// Whose version in use changes.
#[derive(Clone, Copy, Debug)]
pub enum Scope<'a> {
    Collection(&'a str),
    Shape(&'a str),
}

impl<'a> Scope<'a> {
    pub fn kind(self) -> &'static str {
        match self {
            Self::Collection(_) => "collection",
            Self::Shape(_) => "shape",
        }
    }

    pub fn id(self) -> &'a str {
        match self {
            Self::Collection(id) | Self::Shape(id) => id,
        }
    }
}

impl PgRetrieval {
    /// Activates `index` as soon as the search Servers have it open.
    /// `Ok(false)` if `expected_active` is no longer the version in use.
    pub async fn activate_when_held_in(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        gate: &Gate,
        scope: Scope<'_>,
        index: &str,
        expected_active: Option<&str>,
    ) -> Result<bool> {
        if self.lock_active(tx, scope).await?.as_deref() != expected_active {
            return Ok(false);
        }
        self.record_wait(tx, gate, scope, index, expected_active, true)
            .await?;
        Ok(true)
    }

    pub async fn activate_when_held(
        &self,
        gate: &Gate,
        scope: Scope<'_>,
        index: &str,
        expected_active: Option<&str>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        let waits = self
            .activate_when_held_in(&mut tx, gate, scope, index, expected_active)
            .await?;
        tx.commit().await.map_err(storage_err)?;
        Ok(waits)
    }

    /// The same for a run, which replaces whatever version is in use.
    pub async fn activate_when_held_under(
        &self,
        lease: &RunLease,
        gate: &Gate,
        scope: Scope<'_>,
        index: &str,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        lease.hold(&mut tx).await?;
        let active = self.lock_active(&mut tx, scope).await?;
        self.record_wait(&mut tx, gate, scope, index, active.as_deref(), true)
            .await?;
        tx.commit().await.map_err(storage_err)
    }

    /// Has the search Servers open `index` and changes nothing else.
    pub async fn open_on_search_servers(
        &self,
        gate: &Gate,
        scope: Scope<'_>,
        index: &str,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        let active = self.lock_active(&mut tx, scope).await?;
        self.record_wait(&mut tx, gate, scope, index, active.as_deref(), false)
            .await?;
        tx.commit().await.map_err(storage_err)
    }

    /// Has a version that is not in use opened, so that it can be promoted.
    /// Nothing else opens one that was never in use. A version in use is open
    /// already, and a wait for this version stays as it is.
    pub async fn open_before_promotion(&self, gate: &Gate, version: &str) -> Result<()> {
        let found: Option<(Option<String>, String)> = sqlx::query_as(
            "SELECT v.collection_id, v.shape_ref FROM index_versions v
              WHERE v.tenant_id=$1 AND v.id=$2 AND NOT v.active AND NOT EXISTS (
                    SELECT FROM index_version_waits w
                     WHERE w.tenant_id=v.tenant_id AND w.index_version_id=v.id
                       AND w.ended_because IS NULL)",
        )
        .bind(&self.tenant_id)
        .bind(version)
        .fetch_optional(&self.pool)
        .await
        .map_err(storage_err)?;
        let Some((collection, shape)) = found else {
            return Ok(());
        };
        let scope = match &collection {
            Some(id) => Scope::Collection(id),
            None => Scope::Shape(&shape),
        };
        self.open_on_search_servers(gate, scope, version).await
    }

    pub async fn holders(&self, gate: &Gate, version: &str, artifact: &str) -> Result<Holders> {
        gate.holders(&self.pool, &self.tenant_id, version, artifact)
            .await
    }

    async fn lock_active(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        scope: Scope<'_>,
    ) -> Result<Option<String>> {
        let active = match scope {
            Scope::Collection(id) => {
                self.lock_collection_activation(tx, id).await?;
                "SELECT id FROM index_versions
                  WHERE tenant_id=$1 AND collection_id=$2 AND active FOR UPDATE"
            }
            Scope::Shape(id) => {
                self.lock_shape_activation(tx, id).await?;
                "SELECT id FROM index_versions
                  WHERE tenant_id=$1 AND shape_ref=$2 AND active AND collection_id IS NULL
                  FOR UPDATE"
            }
        };
        sqlx::query_scalar(active)
            .bind(&self.tenant_id)
            .bind(scope.id())
            .fetch_optional(&mut **tx)
            .await
            .map_err(storage_err)
    }

    /// Another version that waits to become active gives way to one that
    /// shall become active, but not to one that is only opened.
    async fn record_wait(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        gate: &Gate,
        scope: Scope<'_>,
        index: &str,
        expected_active: Option<&str>,
        activate: bool,
    ) -> Result<()> {
        // Between the look at its binding and this lock the version can have
        // been retired.
        lock_version(tx, &self.tenant_id, index).await?;
        // To be opened only, a staged artifact is enough: its promotion needs
        // it open.
        let bound = match activate {
            true => is_bound(tx, &self.tenant_id, index).await?,
            false => can_be_opened(tx, &self.tenant_id, index).await?,
        };
        let found: Option<bool> = sqlx::query_scalar(
            "WITH version AS (
                 SELECT FROM index_versions v WHERE v.tenant_id=$1 AND v.id=$5
                    AND CASE $2 WHEN 'collection' THEN v.collection_id=$3
                                ELSE v.collection_id IS NULL AND v.shape_ref=$3 END
             ), written AS (
                 INSERT INTO index_version_waits AS w
                     (tenant_id,scope_kind,scope_id,environment_id,index_version_id,
                      expected_active,activate,listed)
                 SELECT $1,$2,$3,$4,$5,$6,$7,$8 FROM version WHERE $9
                 ON CONFLICT (tenant_id,scope_kind,scope_id) DO UPDATE SET
                     environment_id=excluded.environment_id,
                     index_version_id=excluded.index_version_id,
                     expected_active=excluded.expected_active,
                     activate=excluded.activate,listed=excluded.listed,requested_at=now(),
                     ended_because=NULL
                 WHERE excluded.activate OR NOT w.activate OR w.ended_because IS NOT NULL
                 RETURNING true)
             SELECT EXISTS(SELECT FROM written) FROM version",
        )
        .bind(&self.tenant_id)
        .bind(scope.kind())
        .bind(scope.id())
        .bind(&gate.environment)
        .bind(index)
        .bind(expected_active)
        .bind(activate)
        .bind(i32::try_from(gate.listed).unwrap_or(i32::MAX))
        .bind(bound)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)?;
        match found {
            Some(true) => Ok(()),
            Some(false) if !bound => {
                let rebuild = "build and promote its artifact first";
                let tenant = &self.tenant_id;
                let how = munarium_store_pg::index_removals::how_to_bind(tx, tenant, index, rebuild)
                    .await?;
                Err(KernelError::InvalidInput(format!(
                    "version {index} has no serving binding to a verified artifact; {how}"
                )))
            }
            Some(false) => Err(KernelError::InvalidInput(format!(
                "another version of {} {} waits for the search Servers; try again when it is in use",
                scope.kind(),
                scope.id()
            ))),
            None => Err(KernelError::NotFound {
                kind: "index version",
                id: index.to_owned(),
            }),
        }
    }
}
