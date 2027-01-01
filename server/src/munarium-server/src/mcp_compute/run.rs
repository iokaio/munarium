// SPDX-License-Identifier: Apache-2.0
//! One owned task per request. Losing the client drops both worker streams
//! but never drops an admission commit or the subsequent completion write.
use super::*;
use munarium_core::evidence::{EvidenceArtifact, EvidenceState};
use munarium_store_pg::{compute, evidence};
use tokio::sync::oneshot;

type Reply = Result<Value, Value>;

struct Run {
    request: Request,
    hash: String,
    source: String,
    digest: String,
    progress: worker::Progress,
}

/// Part of even a one-second call, for the release transaction.
const RESERVE: Duration = Duration::from_millis(150);

impl Request {
    pub(super) fn work_deadline(&self) -> Instant {
        self.deadline.at() - RESERVE
    }

    pub(super) async fn run(self, program: contract::Program<'_>) -> Reply {
        let (tx, rx) = oneshot::channel();
        let run = Run {
            request: self,
            hash: program.hash.into(),
            source: program.source.into(),
            digest: contract::sha(program.source.as_bytes()),
            progress: Default::default(),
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
        let (artifact, _) = evidence_api::resolve_readable(
            &r.state,
            &r.caller.access,
            &r.id,
            "compute",
            None,
            None,
            Some(&a.invocation_id),
        )
        .await
        .map_err(api_problem)?;
        if self.hash != artifact.manifest.artifact_hash {
            return Err(problem::mismatch(true));
        }
        let profile = contract::eligible(&artifact.manifest, r.large())?;
        if profile == munarium_compute_wire::LARGE {
            let end = r.started + call_time(&r.state.mcp.settings, 45);
            let _ = r.deadline.moved.set(end);
        }
        let budget = r.column_budget(&artifact.manifest)?;
        contract::declarations(
            &artifact.manifest,
            artifact.manifest.schema.columns.len(),
            budget,
        )?;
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
        let deadline = self.request.deadline.clone();
        let admission = timeout_at(self.request.work_deadline(), self.request.admit()).await;
        let mut reply = match admission {
            Ok(Ok(())) => tokio::select! {
                biased;
                _=tx.closed()=>Err(problem::timeout()),
                _=deadline.near(RESERVE)=>Err(problem::timeout()),
                answer=self.work()=>answer,
            },
            Ok(Err(
                mcp_store::AdmissionFailure::NoStore | mcp_store::AdmissionFailure::Store(_),
            )) => {
                self.request.record().metric("refused");
                let _ = tx.send(Err(problem::audit(Some(false))));
                return;
            }
            Ok(Err(_)) => Err(problem::audit(Some(false))),
            Err(_) => Err(problem::timeout()),
        };
        let r = &self.request;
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
        let result = timeout_at(
            r.deadline.at() - Duration::from_millis(40),
            self.complete(&tx, &mut reply, &mut outcome),
        )
        .await;
        if let Err(failure) = result.unwrap_or_else(|_| Err(problem::timeout())) {
            // A failed authority query can abort its transaction. Record the
            // denial separately. The primary key also guards lost commit acks.
            reply = Err(failure);
            outcome = if tx.is_closed() {
                "cancelled"
            } else if status(&reply) == 504 {
                "timeout"
            } else {
                "withheld"
            };
            if self.fallback(&reply, outcome).await.is_err() {
                tracing::error!(invocation=%r.admission.invocation_id,"Code Mode completion could not be confirmed");
                reply = Err(self.audit());
            }
        }
        r.record()
            .interaction(&r.admission.invocation_id, status(&reply), None);
        r.record().metric(outcome);
        let _ = tx.send(reply);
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

    async fn complete(
        &self,
        tx: &oneshot::Sender<Reply>,
        reply: &mut Reply,
        outcome: &mut &'static str,
    ) -> Result<(), Value> {
        let r = &self.request;
        let a = &r.admission;
        let mut db = r
            .state
            .pg_pool()
            .ok_or_else(storage)?
            .begin()
            .await
            .map_err(|_| self.audit())?;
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

    async fn fallback(&self, reply: &Reply, outcome: &str) -> Result<(), ()> {
        let r = &self.request;
        let mut db = r.state.pg_pool().ok_or(())?.begin().await.map_err(|_| ())?;
        let record = self.record(reply, outcome, false);
        if !record.withhold_unconfirmed(&mut db).await.map_err(|_| ())? {
            record.save(&mut db).await.map_err(|_| ())?;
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
            release: !self.progress.sent || !self.progress.in_flight,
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
