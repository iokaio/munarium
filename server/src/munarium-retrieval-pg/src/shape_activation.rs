// SPDX-License-Identifier: Apache-2.0
//! Changes of the version a shape serves. Every path takes the same lock.
use crate::{storage_err, PgRetrieval};
use munarium_core::{KernelError, Result};
use munarium_store_pg::run_leases::RunLease;
use sqlx::{Postgres, Transaction};

impl PgRetrieval {
    /// Atomic cutover: flip the active pointer to `index_id`. Scoped to
    /// LEGACY shape-scoped indexes (`collection_id IS NULL`) so a v1 cutover
    /// on a shape that a v2 collection also uses never deactivates the
    /// collection's index — the two active pointers are independent.
    pub async fn activate_index(&self, shape_ref: &str, index_id: &str) -> Result<()> {
        let tx = self.pool.begin().await.map_err(storage_err)?;
        self.activate_index_in(tx, shape_ref, index_id).await
    }

    /// The same for a run, which has to hold its lease until the commit.
    pub async fn activate_index_under(
        &self,
        lease: &RunLease,
        shape_ref: &str,
        index_id: &str,
    ) -> Result<()> {
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        lease.hold(&mut tx).await?;
        self.activate_index_in(tx, shape_ref, index_id).await
    }

    async fn activate_index_in(
        &self,
        mut tx: Transaction<'_, Postgres>,
        shape_ref: &str,
        index_id: &str,
    ) -> Result<()> {
        self.lock_shape_activation(&mut tx, shape_ref).await?;
        self.set_active_shape_index(&mut tx, shape_ref, index_id)
            .await?;
        tx.commit().await.map_err(storage_err)
    }

    /// Activate only while `expected_active` is still the version in use
    /// (`None` for no active version). `Ok(false)` changes nothing.
    pub async fn activate_index_cas_in(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        shape_ref: &str,
        index_id: &str,
        expected_active: Option<&str>,
    ) -> Result<bool> {
        self.lock_shape_activation(tx, shape_ref).await?;
        let current: Vec<String> = sqlx::query_scalar(
            "SELECT id FROM index_versions
              WHERE tenant_id = $1 AND shape_ref = $2 AND active AND collection_id IS NULL
              FOR UPDATE",
        )
        .bind(&self.tenant_id)
        .bind(shape_ref)
        .fetch_all(&mut **tx)
        .await
        .map_err(storage_err)?;
        if !current.iter().map(String::as_str).eq(expected_active) {
            return Ok(false);
        }
        self.set_active_shape_index(tx, shape_ref, index_id).await?;
        Ok(true)
    }

    /// A row lock alone is not enough, because nothing is locked while the
    /// shape has no active version.
    pub async fn lock_shape_activation(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        shape_ref: &str,
    ) -> Result<()> {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1 || ':activate-shape:' || $2))")
            .bind(&self.tenant_id)
            .bind(shape_ref)
            .execute(&mut **tx)
            .await
            .map_err(storage_err)?;
        Ok(())
    }

    async fn set_active_shape_index(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        shape_ref: &str,
        index_id: &str,
    ) -> Result<()> {
        munarium_store_pg::source_retention::assert_scope(
            &mut **tx,
            &self.tenant_id,
            "shape",
            shape_ref,
        )
        .await?;
        munarium_store_pg::index_removals::refuse_retired(
            tx,
            &self.tenant_id,
            "shape",
            shape_ref,
            index_id,
        )
        .await?;
        munarium_store_pg::search_servers::end(&mut **tx, &self.tenant_id, "shape", shape_ref)
            .await?;
        sqlx::query(
            "UPDATE index_versions SET active = false, deactivated_at = now()
              WHERE tenant_id = $1 AND shape_ref = $2 AND active AND collection_id IS NULL",
        )
        .bind(&self.tenant_id)
        .bind(shape_ref)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        let updated = sqlx::query(
            "UPDATE index_versions
                SET active = true, activated_at = COALESCE(activated_at, now()),
                    deactivated_at = NULL
              WHERE tenant_id = $1 AND id = $2 AND shape_ref = $3 AND collection_id IS NULL",
        )
        .bind(&self.tenant_id)
        .bind(index_id)
        .bind(shape_ref)
        .execute(&mut **tx)
        .await
        .map_err(storage_err)?;
        if updated.rows_affected() == 0 {
            return Err(KernelError::NotFound {
                kind: "index",
                id: index_id.to_string(),
            });
        }
        Ok(())
    }
}
