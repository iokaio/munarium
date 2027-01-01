// SPDX-License-Identifier: Apache-2.0
//! One owned task per request. Losing the client drops both worker streams
//! but never drops an admission commit or the subsequent completion write.
use super::*;
mod admission;
use compute::queue::{Admission as QueueAdmission, LockedRun};
use futures_util::FutureExt;
use munarium_core::evidence::{EvidenceArtifact, EvidenceState};
use munarium_store_pg::compute::queue;
use munarium_store_pg::{compute, evidence};
use std::panic::AssertUnwindSafe;
use tokio::sync::oneshot;

type Reply = Result<Value, Value>;

struct Run {
    request: Request,
    hash: String,
    source: String,
    digest: String,
    progress: worker::Progress,
    admitted: bool,
    registry: Option<Arc<Registry>>,
    cleanup: Option<admission::Cleanup>,
}

/// Part of even a one-second call, for the release transaction.
const RESERVE: Duration = Duration::from_millis(150);

impl Request {
    pub(super) fn work_deadline(&self) -> Instant {
        self.deadline.at() - RESERVE
    }

    pub(super) async fn run(self, program: contract::Program<'_>) -> Reply {
        let (tx, rx) = oneshot::channel();
        let registry = if self
            .state
            .mcp
            .settings
            .compute
            .as_ref()
            .is_some_and(|c| c.queue.selected)
        {
            Some(
                self.state
                    .mcp
                    .queue
                    .get()
                    .and_then(|w| w.borrow().clone())
                    .ok_or_else(problem::unavailable)?,
            )
        } else {
            None
        };
        let run = Run {
            registry,
            cleanup: None,
            request: self,
            hash: program.hash.into(),
            source: program.source.into(),
            digest: contract::sha(program.source.as_bytes()),
            progress: Default::default(),
            admitted: false,
        };
        tokio::spawn(run.drive(tx));
        rx.await.unwrap_or_else(|_| Err(problem::audit(None)))
    }
}

impl Run {
    async fn work(&mut self) -> Reply {
        let r = &self.request;
        let a = &r.admission;
        r.dispatch().await?;
        #[cfg(test)]
        assert!(
            !r.state
                .mcp
                .faults
                .panic_compute
                .load(std::sync::atomic::Ordering::SeqCst),
            "test panic after compute admission"
        );
        let artifact = evidence_api::resolve_readable(
            &r.state,
            &r.caller.access,
            &r.id,
            "compute",
            Some(&a.invocation_id),
        )
        .await
        .map_err(api_problem)?;
        if self.hash != artifact.manifest.artifact_hash {
            return Err(problem::mismatch(true));
        }
        let profile = contract::eligible(&artifact.manifest, r.large())
            .inspect_err(contract::record_refusal)?;
        if profile == munarium_compute_wire::LARGE {
            let end = r.started + call_time(&r.state.mcp.settings, 45) + queue_wait(&r.state, 45);
            let _ = r.deadline.moved.set(end);
        }
        let budget = r.column_budget(&artifact.manifest)?;
        contract::declarations(
            &artifact.manifest,
            artifact.manifest.schema.columns.len(),
            budget,
        )?;
        if let Some(reg) = self.registry.clone() {
            return self
                .queued(reg, &artifact, profile, contract::output_budget(budget))
                .await;
        }
        let pool = r.state.pg_pool().ok_or_else(storage)?;
        if !compute::acquire(
            pool,
            &a.tenant_id,
            &a.token_jti,
            &a.invocation_id,
            r.deadline
                .at()
                .saturating_duration_since(Instant::now())
                .as_millis() as i64,
        )
        .await
        .map_err(|_| storage())?
        {
            // The longest run with the margin of its lease.
            let wait = if r.large() { 47 } else { 17 };
            return Err(kernel_problem(&KernelError::RateLimited(format!(
                "An earlier run is active or being cleaned up. Wait up to {wait} seconds before trying again."
            ))));
        }
        r.compute(
            &artifact,
            profile,
            self.source.as_bytes(),
            contract::output_budget(budget),
            &mut self.progress,
        )
        .await
    }

    async fn drive(mut self, mut tx: oneshot::Sender<Reply>) {
        // Drop the failed future and its transaction before recovery. This
        // task owns the only sender, even when the request has been dropped.
        let attempt = AssertUnwindSafe(self.finish(&mut tx)).catch_unwind().await;
        let (reply, outcome) = match attempt {
            Ok(Ok(answer)) => answer,
            Ok(Err(problem)) => self.recover(&tx, problem).await,
            Err(_) => {
                tracing::error!(invocation=%self.request.admission.invocation_id, "Code Mode run panicked");
                self.recover(&tx, self.audit()).await
            }
        };
        let r = &self.request;
        if let Some(cleanup) = self.cleanup.take() {
            cleanup.confirm();
        }
        if self.admitted {
            r.record()
                .interaction(&r.admission.invocation_id, status(&reply), None);
        }
        r.record().metric(outcome);
        let _ = tx.send(reply);
    }

    async fn finish(
        &mut self,
        tx: &mut oneshot::Sender<Reply>,
    ) -> Result<(Reply, &'static str), Value> {
        let deadline = self.request.deadline.clone();
        let queued = self.registry.as_ref().map(|reg| {
            (
                reg.owner,
                QueueAdmission {
                    invocation: &self.request.admission.invocation_id,
                    evidence: &self.request.id,
                    artifact_hash: &self.hash,
                    program_sha256: &self.digest,
                    program_bytes: self.source.len() as i64,
                    remaining_ms: i32::try_from(
                        self.request
                            .work_deadline()
                            .saturating_duration_since(Instant::now())
                            .as_millis(),
                    )
                    .unwrap_or(i32::MAX),
                },
            )
        });
        let admission = timeout_at(self.request.work_deadline(), self.request.admit(queued)).await;
        let mut reply = match admission {
            Ok(Ok(())) => {
                self.admitted = true;
                tokio::select! {
                    biased;
                    _=tx.closed()=>Err(problem::timeout()),
                    _=deadline.near(RESERVE)=>Err(problem::timeout()),
                    answer=self.work()=>answer,
                }
            }
            // Neither path issued COMMIT. There cannot be an invocation
            // to complete. A lost acknowledgement or deadline is different.
            Ok(Err(
                mcp_store::AdmissionFailure::NoStore | mcp_store::AdmissionFailure::Store(_),
            )) => {
                return Ok((Err(problem::audit(Some(false))), "refused"));
            }
            Ok(Err(_)) => Err(problem::audit(Some(false))),
            Err(_) => Err(problem::timeout()),
        };
        let mut outcome = if tx.is_closed() {
            "cancelled"
        } else if reply.is_ok() {
            "completed"
        } else if status(&reply) == 504 {
            "timeout"
        } else if self.progress.sent {
            "failed"
        } else {
            "refused"
        };
        timeout_at(
            deadline.at() - Duration::from_millis(80),
            self.complete(tx, &mut reply, &mut outcome),
        )
        .await
        .map_err(|_| problem::timeout())??;
        self.admitted = true;
        Ok((reply, outcome))
    }

    async fn recover(
        &mut self,
        tx: &oneshot::Sender<Reply>,
        failure: Value,
    ) -> (Reply, &'static str) {
        let reply = Err(failure);
        let outcome = if tx.is_closed() {
            "cancelled"
        } else if status(&reply) == 504 {
            "timeout"
        } else {
            "withheld"
        };
        // Repeat only the idempotent audit write. Reserve half the recovery
        // window for a second attempt if the first one stalls.
        let now = Instant::now();
        let end = self.request.deadline.at().min(now + Duration::from_secs(1));
        let first = now + end.saturating_duration_since(now) / 2;
        for limit in [first, end] {
            if Instant::now() >= limit {
                break;
            }
            if matches!(
                timeout_at(limit, self.fallback(&reply, outcome)).await,
                Ok(Ok(()))
            ) {
                self.admitted = true;
                return (reply, outcome);
            }
            if limit < end {
                tokio::time::sleep_until(end.min(Instant::now() + Duration::from_millis(10))).await;
            }
        }
        tracing::error!(invocation=%self.request.admission.invocation_id,"Code Mode completion could not be confirmed");
        (Err(self.audit()), "withheld")
    }

    fn audit(&self) -> Value {
        problem::audit(if self.progress.executed {
            Some(true)
        } else if self.progress.sent {
            None
        } else {
            Some(false)
        })
    }

    async fn completion_tx(&self) -> Result<sqlx::Transaction<'static, sqlx::Postgres>, Value> {
        let r = &self.request;
        let mut db = r
            .state
            .pg_pool()
            .ok_or_else(storage)?
            .begin()
            .await
            .map_err(|_| self.audit())?;
        if !self.admitted {
            // Wait for an uncertain admission commit before looking for its
            // row. A row lock suffices for an uncertain completion commit.
            compute::lock_run_admission(&mut db, &r.admission.invocation_id)
                .await
                .map_err(|_| self.audit())?;
        }
        Ok(db)
    }

    async fn complete(
        &self,
        tx: &oneshot::Sender<Reply>,
        reply: &mut Reply,
        outcome: &mut &'static str,
    ) -> Result<(), Value> {
        let r = &self.request;
        let a = &r.admission;
        let mut db = self.completion_tx().await?;
        let pending = match self.lock_queue(&mut db).await {
            Ok(row) => row,
            Err(sqlx::Error::RowNotFound)
                if !self.progress.sent && *outcome == "refused" && reply.is_err() =>
            {
                // The reaper may have committed the refusal before our
                // timer fired. No new write and no release of worker data.
                let refused = compute::refusal_recorded(&mut db, &a.tenant_id, &a.invocation_id)
                    .await
                    .map_err(|_| self.audit())?;
                return if refused { Ok(()) } else { Err(self.audit()) };
            }
            Err(_) => return Err(self.audit()),
        };
        let mut keep = false;
        if self.progress.sent {
            let artifact = evidence::lock_for_compute(&mut db, &a.tenant_id, &r.id)
                .await
                .map_err(|_| storage())?;
            keep = artifact
                .as_ref()
                .is_some_and(|e| e.state == EvidenceState::Committed);
            // Error text returned to the caller can contain cells, so it needs
            // the same release check as a result. Storing the program depends
            // on the evidence state above, independently of this check.
            // A failed SELECT aborts the current transaction. Roll the check
            // back to a savepoint so its storage problem is not replaced by
            // an unrelated completion error.
            use sqlx::Acquire;
            let mut checks = db.begin().await.map_err(|_| storage())?;
            match self.release(&mut checks, artifact.as_ref()).await {
                Ok(()) => checks.commit().await.map_err(|_| storage())?,
                Err(p) => {
                    checks.rollback().await.map_err(|_| storage())?;
                    *reply = Err(p);
                    *outcome = "withheld";
                }
            }
        }
        if tx.is_closed() {
            *outcome = "cancelled";
            *reply = Err(problem::timeout())
        }
        self.record(reply, outcome, keep)
            .save(&mut db)
            .await
            .map_err(|_| self.audit())?;
        if tx.is_closed() && *outcome != "cancelled" {
            return Err(problem::timeout());
        }
        if let Some(run) = pending {
            run.finish(&mut db, true).await.map_err(|_| self.audit())?;
        }
        db.commit().await.map_err(|_| self.audit())?;
        #[cfg(test)]
        if r.state
            .mcp
            .faults
            .lose_compute_ack
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(self.audit());
        }
        if tx.is_closed() && *outcome != "cancelled" {
            return Err(problem::timeout());
        }
        Ok(())
    }

    async fn release(
        &self,
        db: &mut sqlx::PgConnection,
        artifact: Option<&EvidenceArtifact>,
    ) -> Result<(), Value> {
        let r = &self.request;
        let e = artifact.ok_or_else(|| custom_problem(CustomError::evidence_expired(&r.id)))?;
        evidence_api::readable(e, &r.caller.access).map_err(api_problem)?;
        if e.manifest.artifact_hash != self.hash {
            return Err(problem::mismatch(true));
        }
        contract::eligible(&e.manifest, r.large())?;
        r.release_authority(db).await
    }

    async fn lock_queue(
        &self,
        db: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    ) -> sqlx::Result<Option<LockedRun>> {
        match &self.registry {
            Some(reg) => LockedRun::lock(db, reg.owner, &self.request.admission.invocation_id)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    async fn fallback(&self, reply: &Reply, outcome: &str) -> Result<(), ()> {
        #[cfg(test)]
        {
            use std::sync::atomic::Ordering::SeqCst;
            let faults = &self.request.state.mcp.faults;
            if faults.fail_compute_fallback.swap(false, SeqCst) {
                return Err(());
            }
            if faults.stall_compute_fallback.swap(false, SeqCst) {
                tokio::time::sleep(Duration::from_millis(1300)).await;
            }
        }
        let mut db = self.completion_tx().await.map_err(|_| ())?;
        // A previous COMMIT may already have removed the queue row. Check
        // the durable outcome before attempting a replacement audit write.
        let pending = match self.lock_queue(&mut db).await {
            Ok(run) => run,
            Err(sqlx::Error::RowNotFound) => None,
            Err(_) => return Err(()),
        };
        let record = self.record(reply, outcome, false);
        if !record.withhold_unconfirmed(&mut db).await.map_err(|_| ())? {
            if self.registry.is_some() && pending.is_none() {
                return Err(());
            }
            record.save(&mut db).await.map_err(|_| ())?;
            if let Some(run) = pending {
                run.finish(&mut db, true).await.map_err(|_| ())?;
            }
        }
        db.commit().await.map_err(|_| ())
    }

    fn record<'a>(
        &'a self,
        reply: &'a Reply,
        outcome: &'a str,
        keep: bool,
    ) -> compute::Completion<'a> {
        let r = &self.request;
        let a = &r.admission;
        let done = self.progress.done.as_ref();
        let metric = |f: fn(&munarium_compute_wire::v1::Done) -> u64| {
            done.map(f).and_then(|n| i64::try_from(n).ok())
        };
        compute::Completion {
            invocation: &a.invocation_id,
            tenant: &a.tenant_id,
            token: &a.token_jti,
            evidence: &r.id,
            artifact_hash: &self.hash,
            program_sha256: &self.digest,
            result_sha256: reply
                .as_ref()
                .ok()
                .and_then(|v| v["structuredContent"]["result_sha256"].as_str()),
            worker: self.progress.worker.as_deref(),
            fuel: metric(|d| d.fuel_used),
            peak: metric(|d| d.peak_memory_bytes),
            rows: metric(|d| d.rows_read),
            worker_ms: metric(|d| d.total_micros / 1000),
            elapsed_ms: r.started.elapsed().as_millis() as i64,
            outcome,
            status: status(reply),
            program: keep.then_some(self.source.as_bytes()),
            release: self.registry.is_none() && (!self.progress.sent || !self.progress.in_flight),
        }
    }
}
fn status(value: &Reply) -> i32 {
    value
        .as_ref()
        .err()
        .and_then(|p| p["status"].as_i64())
        .unwrap_or(200) as i32
}
