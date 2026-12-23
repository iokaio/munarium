// SPDX-License-Identifier: Apache-2.0
//! Per-role work queues, sync runs, and checkpoints.
//!
//! Claiming uses `FOR UPDATE SKIP LOCKED`, so N workers of a role claim
//! disjoint jobs with no coordinator and no leader election. The queues are
//! separate tables per role on purpose: a hung sync must not be able to hold a
//! lock a query worker needs, and separate tables make that structural rather
//! than a matter of care.

use crate::{new_id, MatrixStore, Result};
use munarium_matrix_core::checkpoint::Checkpoint;

/// `(watermark, tie_break, event_position, schema_fingerprint)` — a checkpoint
/// row. Every field is optional because a fresh checkpoint has none of them.
type CheckpointRow = (
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
);

/// The `error_code` and `error_message` columns for a job's refusal.
fn error_columns(error: Option<&munarium_matrix_core::Refusal>) -> (Option<&str>, Option<&str>) {
    match error {
        Some(r) => (Some(r.code.as_str()), Some(r.message.as_str())),
        None => (None, None),
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClaimedJob {
    pub id: String,
    pub tenant_id: String,
    /// Source name for a sync job; mapping name for a mapping job.
    pub target: String,
    pub entity: String,
    pub attempts: i32,
    pub is_document: bool,
    pub is_query_document: bool,
}

impl MatrixStore {
    // ---- sync ---------------------------------------------------------------

    pub async fn enqueue_sync(&self, tenant: &str, source: &str, entity: &str) -> Result<String> {
        self.enqueue_sync_job(tenant, source, entity, false).await
    }

    pub async fn enqueue_document_sync(&self, tenant: &str, asset_ref: &str) -> Result<String> {
        let mut tx = self.pool().begin().await?;
        let scheduled: Option<(String,)> = sqlx::query_as(
            "SELECT source_name FROM matrix.folder_poll_schedules
              WHERE tenant_id = $1 AND source_name || '@' || asset_version::text = $2
              FOR UPDATE",
        )
        .bind(tenant)
        .bind(asset_ref)
        .fetch_optional(&mut *tx)
        .await?;
        if scheduled.is_some() {
            let pending: Option<(String,)> = sqlx::query_as(
                "SELECT id FROM matrix.sync_jobs WHERE tenant_id = $1 AND source_name = $2
                   AND is_document AND state IN ('queued', 'running') ORDER BY created_at LIMIT 1",
            )
            .bind(tenant)
            .bind(asset_ref)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some((id,)) = pending {
                tx.commit().await?;
                return Ok(id);
            }
        }
        let id = new_id("sjb");
        sqlx::query("INSERT INTO matrix.sync_jobs (id, tenant_id, source_name, entity, is_document) VALUES ($1,$2,$3,'',true)")
            .bind(&id).bind(tenant).bind(asset_ref).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(id)
    }

    /// Queue one due folder poll, without duplicating active work across replicas.
    pub async fn enqueue_due_folder_poll(&self, interval_seconds: i64) -> Result<bool> {
        let mut tx = self.pool().begin().await?;
        let due: Option<(String, String, i32)> = sqlx::query_as(
            "SELECT tenant_id, source_name, asset_version FROM matrix.folder_poll_schedules
              WHERE next_poll_at <= now() ORDER BY next_poll_at
              LIMIT 1 FOR UPDATE SKIP LOCKED",
        )
        .fetch_optional(&mut *tx)
        .await?;
        let Some((tenant, name, version)) = due else {
            tx.commit().await?;
            return Ok(false);
        };
        sqlx::query("UPDATE matrix.folder_poll_schedules SET next_poll_at = now() + make_interval(secs => $3) WHERE tenant_id = $1 AND source_name = $2")
            .bind(&tenant).bind(&name).bind(interval_seconds.max(1) as f64).execute(&mut *tx).await?;
        let asset_ref = format!("{name}@{version}");
        let pending: Option<(String,)> = sqlx::query_as(
            "SELECT id FROM matrix.sync_jobs WHERE tenant_id = $1 AND source_name = $2
             AND is_document AND state IN ('queued', 'running') LIMIT 1",
        )
        .bind(&tenant)
        .bind(&asset_ref)
        .fetch_optional(&mut *tx)
        .await?;
        if pending.is_none() {
            let id = new_id("sjb");
            sqlx::query("INSERT INTO matrix.sync_jobs (id, tenant_id, source_name, entity, is_document) VALUES ($1,$2,$3,'',true)")
                .bind(id).bind(&tenant).bind(&asset_ref).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    pub async fn enqueue_query_document(
        &self,
        tenant: &str,
        asset_ref: &str,
        slice: chrono::NaiveDate,
    ) -> Result<String> {
        let mut tx = self.pool().begin().await?;
        let lock_key = format!("query-document:{tenant}:{asset_ref}:{slice}");
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(lock_key)
            .execute(&mut *tx)
            .await?;
        let existing: Option<String> = sqlx::query_scalar("SELECT id FROM matrix.sync_jobs WHERE tenant_id = $1 AND source_name = $2 AND entity = $3 AND is_query_document AND state IN ('queued', 'running') ORDER BY created_at, id LIMIT 1")
            .bind(tenant).bind(asset_ref).bind(slice.to_string()).fetch_optional(&mut *tx).await?;
        if let Some(id) = existing {
            tx.commit().await?;
            return Ok(id);
        }
        let id = new_id("sjb");
        sqlx::query("INSERT INTO matrix.sync_jobs (id, tenant_id, source_name, entity, is_query_document) VALUES ($1,$2,$3,$4,true)")
            .bind(&id).bind(tenant).bind(asset_ref).bind(slice.to_string()).execute(&mut *tx).await?;
        tx.commit().await?;
        Ok(id)
    }

    async fn enqueue_sync_job(
        &self,
        tenant: &str,
        source: &str,
        entity: &str,
        is_document: bool,
    ) -> Result<String> {
        let id = new_id("sjb");
        sqlx::query(
            "INSERT INTO matrix.sync_jobs (id, tenant_id, source_name, entity, is_document)
             VALUES ($1,$2,$3,$4,$5)",
        )
        .bind(&id)
        .bind(tenant)
        .bind(source)
        .bind(entity)
        .bind(is_document)
        .execute(self.pool())
        .await?;
        Ok(id)
    }

    /// Claim the next due sync job for this worker, or `None`.
    /// Claim the next job — or RE-claim one whose worker went quiet.
    ///
    /// A claimed job is a lease, not a title: a container restarted mid-run
    /// (an ACA revision roll, a crash) leaves its job `running` forever with
    /// nobody to finish it, which is worse than a job nobody claims. A running
    /// job older than `lease_secs` with attempts to spare is offered again;
    /// the work behind it is idempotent by design (render keys, proposal keys,
    /// content-addressed findings), so the second worker completes what the
    /// first began rather than doing it twice.
    pub async fn claim_sync_job(
        &self,
        worker: &str,
        lease_secs: i64,
    ) -> Result<Option<ClaimedJob>> {
        let row: Option<(String, String, String, String, i32, bool, bool)> = sqlx::query_as(
            "UPDATE matrix.sync_jobs SET state = 'running', claimed_by = $1, claimed_at = now(),
                                        attempts = attempts + 1, updated_at = now()
              WHERE id = (
                    SELECT id FROM matrix.sync_jobs
                     WHERE (state = 'queued' AND scheduled_at <= now())
                        OR (state = 'running'
                            AND claimed_at < now() - make_interval(secs => $2)
                            AND attempts < 3)
                     ORDER BY scheduled_at
                     FOR UPDATE SKIP LOCKED
                     LIMIT 1)
             RETURNING id, tenant_id, source_name, entity, attempts, is_document, is_query_document",
        )
        .bind(worker)
        .bind(lease_secs as f64)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(
            |(id, tenant_id, target, entity, attempts, is_document, is_query_document)| {
                ClaimedJob {
                    id,
                    tenant_id,
                    target,
                    entity,
                    attempts,
                    is_document,
                    is_query_document,
                }
            },
        ))
    }

    /// A reclaimed lease must not be finalized by the earlier worker.
    pub async fn finish_query_document_job(
        &self,
        job: &ClaimedJob,
        error: Option<&munarium_matrix_core::Refusal>,
    ) -> Result<bool> {
        let refusal = error
            .map(serde_json::to_value)
            .transpose()
            .map_err(|e| crate::StoreError::Conflict(format!("cannot encode refusal: {e}")))?;
        let state = if refusal.is_some() { "failed" } else { "done" };
        let (code, message) = error_columns(error);
        let result = sqlx::query("UPDATE matrix.sync_jobs SET state = $3, refusal_json = $4, error_code = $5, error_message = $6, updated_at = now() WHERE id = $1 AND attempts = $2 AND state = 'running' AND is_query_document")
            .bind(&job.id).bind(job.attempts).bind(state).bind(refusal).bind(code).bind(message).execute(self.pool()).await?;
        Ok(result.rows_affected() == 1)
    }

    /// Close a claimed job. `run_id` is the run it opened, when it got that
    /// far, and never anything else; `error` is the refusal that stopped it
    /// (1.6.0), stored as its code and message.
    pub async fn finish_sync_job(
        &self,
        job_id: &str,
        state: &str,
        run_id: Option<&str>,
        error: Option<&munarium_matrix_core::Refusal>,
    ) -> Result<()> {
        let (code, message) = error_columns(error);
        sqlx::query(
            "UPDATE matrix.sync_jobs
                SET state = $2, run_id = $3, error_code = $4, error_message = $5, updated_at = now()
              WHERE id = $1",
        )
        .bind(job_id)
        .bind(state)
        .bind(run_id)
        .bind(code)
        .bind(message)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn start_sync_run(
        &self,
        tenant: &str,
        source: &str,
        entity: &str,
        version: &str,
        class: &str,
        mode: &str,
    ) -> Result<String> {
        let id = new_id("srn");
        sqlx::query(
            "INSERT INTO matrix.sync_runs (id, tenant_id, source_name, entity, state, mode, source_version, class_name)
             VALUES ($1,$2,$3,$4,'running',$5,$6,$7)",
        )
        .bind(&id)
        .bind(tenant)
        .bind(source)
        .bind(entity)
        .bind(mode)
        .bind(version)
        .bind(class)
        .execute(self.pool())
        .await?;
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finish_sync_run(
        &self,
        run_id: &str,
        state: &str,
        read: u64,
        rendered: u64,
        excluded: u64,
        uploaded: u64,
        skipped: u64,
        count_evidence_id: Option<&str>,
        watermark: Option<&str>,
        refusal: Option<&munarium_matrix_core::Refusal>,
    ) -> Result<()> {
        sqlx::query(
            "UPDATE matrix.sync_runs
                SET state = $2, records_read = $3, records_rendered = $4, records_excluded = $5,
                    documents_uploaded = $6, documents_skipped = $7, count_evidence_id = $8,
                    watermark = $9, refusal_json = $10, ended_at = now()
              WHERE id = $1",
        )
        .bind(run_id)
        .bind(state)
        .bind(read as i64)
        .bind(rendered as i64)
        .bind(excluded as i64)
        .bind(uploaded as i64)
        .bind(skipped as i64)
        .bind(count_evidence_id)
        .bind(watermark)
        .bind(refusal.and_then(|r| serde_json::to_value(r).ok()))
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// The state of one sync job.
    ///
    /// Tenant-scoped, so a job id from another tenant reads as absent rather
    /// than leaking that it exists. The enqueue route hands back job ids, and
    /// an id with nothing to poll is not much of an answer.
    pub async fn sync_job_state(&self, tenant: &str, job_id: &str) -> Result<Option<String>> {
        let row: Option<(String,)> =
            sqlx::query_as("SELECT state FROM matrix.sync_jobs WHERE id = $1 AND tenant_id = $2")
                .bind(job_id)
                .bind(tenant)
                .fetch_optional(self.pool())
                .await?;
        Ok(row.map(|r| r.0))
    }

    // ---- checkpoints --------------------------------------------------------

    pub async fn load_checkpoint(
        &self,
        tenant: &str,
        source: &str,
        entity: &str,
        version: &str,
        class: &str,
    ) -> Result<Option<Checkpoint>> {
        let row: Option<CheckpointRow> = sqlx::query_as(
            "SELECT watermark, tie_break, event_position, schema_fingerprint
                   FROM matrix.class_sync_checkpoints
                  WHERE tenant_id = $1 AND source_name = $2 AND entity = $3 AND version = $4 AND class_name = $5",
        )
        .bind(tenant)
        .bind(source)
        .bind(entity)
        .bind(version)
        .bind(class)
        .fetch_optional(self.pool())
        .await?;
        Ok(row.map(
            |(watermark, tie_break, event_position, schema_fingerprint)| Checkpoint {
                source_id: source.to_string(),
                entity: entity.to_string(),
                version: version.to_string(),
                watermark,
                tie_break,
                event_position,
                schema_fingerprint,
            },
        ))
    }

    pub async fn save_checkpoint(&self, tenant: &str, class: &str, cp: &Checkpoint) -> Result<()> {
        sqlx::query(
            "INSERT INTO matrix.class_sync_checkpoints
               (tenant_id, source_name, entity, version, watermark, tie_break, event_position,
                schema_fingerprint, class_name)
             VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9)
             ON CONFLICT (tenant_id, source_name, entity, version, class_name)
             DO UPDATE SET watermark = EXCLUDED.watermark,
                           tie_break = EXCLUDED.tie_break,
                           event_position = EXCLUDED.event_position,
                           schema_fingerprint = EXCLUDED.schema_fingerprint,
                           updated_at = now()",
        )
        .bind(tenant)
        .bind(&cp.source_id)
        .bind(&cp.entity)
        .bind(&cp.version)
        .bind(&cp.watermark)
        .bind(&cp.tie_break)
        .bind(&cp.event_position)
        .bind(&cp.schema_fingerprint)
        .bind(class)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    /// Delete a checkpoint — the operator-initiated resnapshot path, and what
    /// the checkpoint-loss recovery test truncates.
    pub async fn drop_checkpoint(
        &self,
        tenant: &str,
        source: &str,
        entity: &str,
        version: &str,
        class: &str,
    ) -> Result<()> {
        sqlx::query(
            "DELETE FROM matrix.class_sync_checkpoints
              WHERE tenant_id = $1 AND source_name = $2 AND entity = $3 AND version = $4 AND class_name = $5",
        )
        .bind(tenant)
        .bind(source)
        .bind(entity)
        .bind(version)
        .bind(class)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    // ---- idempotency --------------------------------------------------------

    /// Remember that a document was uploaded. Returns false when this key was
    /// already recorded — the replay case.
    pub async fn record_uploaded(
        &self,
        tenant: &str,
        key: &str,
        source: &str,
        path: &str,
        content_hash: &str,
    ) -> Result<bool> {
        let r = sqlx::query(
            "INSERT INTO matrix.uploaded_documents
               (tenant_id, idempotency_key, source_name, path, content_hash)
             VALUES ($1,$2,$3,$4,$5) ON CONFLICT DO NOTHING",
        )
        .bind(tenant)
        .bind(key)
        .bind(source)
        .bind(path)
        .bind(content_hash)
        .execute(self.pool())
        .await?;
        Ok(r.rows_affected() == 1)
    }

    /// Same, for mode-C events.
    pub async fn record_observed(
        &self,
        tenant: &str,
        key: &str,
        mapping: &str,
        run_id: &str,
    ) -> Result<bool> {
        let r = sqlx::query(
            "INSERT INTO matrix.observed_events (tenant_id, idempotency_key, mapping_name, run_id)
             VALUES ($1,$2,$3,$4) ON CONFLICT DO NOTHING",
        )
        .bind(tenant)
        .bind(key)
        .bind(mapping)
        .bind(run_id)
        .execute(self.pool())
        .await?;
        Ok(r.rows_affected() == 1)
    }

    // ---- mapping ------------------------------------------------------------

    pub async fn enqueue_mapping(
        &self,
        tenant: &str,
        mapping: &str,
        class: &str,
    ) -> Result<String> {
        let id = new_id("mjb");
        sqlx::query(
            "INSERT INTO matrix.mapping_jobs (id, tenant_id, mapping_name, class_name) VALUES ($1,$2,$3,$4)",
        )
        .bind(&id)
        .bind(tenant)
        .bind(mapping)
        .bind(class)
        .execute(self.pool())
        .await?;
        Ok(id)
    }

    /// Claim the next job — or RE-claim one whose worker went quiet.
    ///
    /// A claimed job is a lease, not a title: a container restarted mid-run
    /// (an ACA revision roll, a crash) leaves its job `running` forever with
    /// nobody to finish it, which is worse than a job nobody claims. A running
    /// job older than `lease_secs` with attempts to spare is offered again;
    /// the work behind it is idempotent by design (render keys, proposal keys,
    /// content-addressed findings), so the second worker completes what the
    /// first began rather than doing it twice.
    pub async fn claim_mapping_job(
        &self,
        worker: &str,
        lease_secs: i64,
    ) -> Result<Option<ClaimedJob>> {
        let row: Option<(String, String, String, String, i32)> = sqlx::query_as(
            "UPDATE matrix.mapping_jobs SET state = 'running', claimed_by = $1, claimed_at = now(),
                                           attempts = attempts + 1, updated_at = now()
              WHERE id = (
                    SELECT id FROM matrix.mapping_jobs
                     WHERE (state = 'queued' AND scheduled_at <= now())
                        OR (state = 'running'
                            AND claimed_at < now() - make_interval(secs => $2)
                            AND attempts < 3)
                     ORDER BY scheduled_at
                     FOR UPDATE SKIP LOCKED
                     LIMIT 1)
             RETURNING id, tenant_id, mapping_name, COALESCE(class_name, ''), attempts",
        )
        .bind(worker)
        .bind(lease_secs as f64)
        .fetch_optional(self.pool())
        .await?;
        Ok(
            row.map(|(id, tenant_id, target, entity, attempts)| ClaimedJob {
                id,
                tenant_id,
                target,
                entity,
                attempts,
                is_document: false,
                is_query_document: false,
            }),
        )
    }

    /// Close a claimed job. `run_id` is the run it opened, when it got that
    /// far, and never anything else; `error` is the refusal that stopped it
    /// (1.6.0), stored as its code and message.
    pub async fn finish_mapping_job(
        &self,
        job_id: &str,
        state: &str,
        run_id: Option<&str>,
        error: Option<&munarium_matrix_core::Refusal>,
    ) -> Result<()> {
        let (code, message) = error_columns(error);
        sqlx::query(
            "UPDATE matrix.mapping_jobs
                SET state = $2, run_id = $3, error_code = $4, error_message = $5, updated_at = now()
              WHERE id = $1",
        )
        .bind(job_id)
        .bind(state)
        .bind(run_id)
        .bind(code)
        .bind(message)
        .execute(self.pool())
        .await?;
        Ok(())
    }

    pub async fn start_mapping_run(
        &self,
        tenant: &str,
        mapping: &str,
        class: &str,
    ) -> Result<String> {
        let id = new_id("mrn");
        sqlx::query(
            "INSERT INTO matrix.mapping_runs (id, tenant_id, mapping_name, state, class_name)
             VALUES ($1,$2,$3,'running',$4)",
        )
        .bind(&id)
        .bind(tenant)
        .bind(mapping)
        .bind(class)
        .execute(self.pool())
        .await?;
        Ok(id)
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn finish_mapping_run(
        &self,
        run_id: &str,
        state: &str,
        observations: u64,
        discrepancies: u64,
        ambiguous: u64,
        findings: u64,
        batch_evidence_id: Option<&str>,
        proposals: u64,
        nonconforming: u64,
    ) -> Result<()> {
        let mut tx = self.pool().begin().await?;
        if let Some((tenant, mapping)) = sqlx::query_as::<_, (String, String)>(
            "SELECT tenant_id, mapping_name FROM matrix.mapping_runs WHERE id = $1",
        )
        .bind(run_id)
        .fetch_optional(&mut *tx)
        .await?
        {
            Self::lock_asset(&mut tx, &tenant, "ClaimMapping", &mapping).await?;
        }
        sqlx::query(
            "UPDATE matrix.mapping_runs
                SET state = $2, observations = $3, discrepancies = $4, ambiguous = $5,
                    findings_filed = $6, batch_evidence_id = $7, ended_at = clock_timestamp(),
                    proposals = $8, nonconforming = $9
              WHERE id = $1",
        )
        .bind(run_id)
        .bind(state)
        .bind(observations as i64)
        .bind(discrepancies as i64)
        .bind(ambiguous as i64)
        .bind(findings as i64)
        .bind(batch_evidence_id)
        .bind(proposals as i64)
        .bind(nonconforming as i64)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }
}
