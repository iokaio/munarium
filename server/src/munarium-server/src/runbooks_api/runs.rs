// SPDX-License-Identifier: Apache-2.0
//! Execution of runs under a lease (`munarium_store_pg::run_leases`).
//!
//! | The Server that executes a run | The run |
//! |---|---|
//! | records a step | the step, the run's state and the ledger event commit together, under the lease |
//! | finishes, fails a step or reaches an approval | `done`, `failed` or `awaiting_approval`, and the lease ends |
//! | stops | stays `running`. The lease ends after 30 s by the database clock, and the next Server to look continues the run |
//! | cannot reach the database | the work goes on, and its result waits for 45 s. It is recorded unless another Server has taken the run |
//! | continues a run | keeps completed steps and repeats the one that was under way. An approval that had not led to a completed step is asked for again |
//! | continues it for the fourth time without a completed step | marks the step and the run `failed` and says why |

use crate::state::AppState;
use munarium_core::{KernelError, Result};
use munarium_runbooks::StepState;
use munarium_store_pg::run_leases::{self, Interrupted, RunLease};
use sqlx::PgPool;
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use tokio::sync::oneshot;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout, Instant};
use uuid::Uuid;

/// A loss is known after one renewal and its answer: 10 s, and a lease lasts
/// for 30 s.
const RENEW_EVERY: Duration = Duration::from_secs(5);
/// Most of one renewal or release, including the wait for a connection.
const STATEMENT: Duration = Duration::from_secs(5);
/// How long a checkpoint waits for a database that does not answer.
const PATIENCE: Duration = Duration::from_secs(45);
/// Connections beside the pool for requests, counted in `crate::sizing`.
pub(crate) const CONNECTIONS: u32 = 1;
const LOOK_EVERY: Duration = Duration::from_secs(15);
/// Continuations that may end without a completed step. The next one fails
/// the run instead of repeating the step.
const CONTINUATIONS: i32 = 3;

/// The leases under which this process works. A sender that is dropped tells
/// the work that another Server has its run.
pub(crate) struct RunLeases {
    /// Absent with the memory store, which has no runs.
    pool: Option<PgPool>,
    held: Mutex<HashMap<Uuid, oneshot::Sender<()>>>,
    /// One connection, opened while runs are executed. Requests can use up
    /// the pool of the Server, but never delay a renewal.
    renewals: Option<PgPool>,
}

impl RunLeases {
    pub(crate) fn new(pool: Option<&PgPool>) -> Self {
        let renewals = pool.map(|pool| {
            munarium_store_pg::session::beside(pool, CONNECTIONS)
                .acquire_timeout(STATEMENT)
                .idle_timeout(4 * RENEW_EVERY)
                .connect_lazy_with((*pool.connect_options()).clone())
        });
        Self {
            pool: pool.cloned(),
            held: Mutex::default(),
            renewals,
        }
    }

    fn held(&self) -> MutexGuard<'_, HashMap<Uuid, oneshot::Sender<()>>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn renew(&self, tokens: &[Uuid]) -> Result<Vec<Uuid>> {
        let Some(pool) = &self.renewals else {
            return Ok(Vec::new());
        };
        timeout(STATEMENT, run_leases::renew(pool, tokens))
            .await
            .map_err(|_| KernelError::Storage("run lease renewal timed out".into()))?
    }

    /// Records the last state of a run that has no step left.
    pub(super) async fn finish(&self, lease: &RunLease) -> Result<()> {
        self.ready(lease).await?;
        let Some(pool) = &self.pool else {
            return Err(lease.lost());
        };
        lease.set_state(pool, Some("done"), true).await
    }

    /// Waits until the run may write: the database answers, and nobody else
    /// has taken the run. The result of a step that was under way during a
    /// network fault waits here.
    pub(super) async fn ready(&self, lease: &RunLease) -> Result<()> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            match self.renew(&[lease.token]).await {
                Ok(kept) if kept.contains(&lease.token) => return Ok(()),
                Ok(_) => return Err(lease.lost()),
                Err(error) if Instant::now() >= deadline => return Err(error),
                Err(_) => sleep(Duration::from_secs(1)).await,
            }
        }
    }
}

struct Held<'a>(&'a RunLeases, Uuid);

// Also when the caller leaves: without renewal the lease ends, and another
// Server continues the run.
impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.0.held().remove(&self.1);
    }
}

/// Executes `work` while this Server holds the lease, and then ends the lease.
pub(super) async fn under<T, F: Future<Output = Result<T>>>(
    leases: &RunLeases,
    lease: RunLease,
    work: impl FnOnce(RunLease) -> F,
) -> Result<T> {
    let (sender, taken) = oneshot::channel();
    leases.held().insert(lease.token, sender);
    let held = Held(leases, lease.token);
    let result = tokio::select! {
        biased;
        result = work(lease.clone()) => result,
        _ = taken => {
            tracing::warn!(tenant = %lease.tenant, run = %lease.run, "another Server took the run");
            return Err(lease.lost());
        }
    };
    drop(held);
    let released = match &leases.pool {
        Some(pool) => matches!(timeout(STATEMENT, lease.release(pool)).await, Ok(Ok(()))),
        None => false,
    };
    if !released {
        tracing::warn!(tenant = %lease.tenant, run = %lease.run, "could not release the run lease, which ends within half a minute");
    }
    result
}

/// Renews every lease of this process with one statement.
async fn renew(leases: &RunLeases) -> Result<()> {
    let tokens: Vec<Uuid> = leases.held().keys().copied().collect();
    if tokens.is_empty() {
        return Ok(());
    }
    let kept = leases.renew(&tokens).await?;
    let mut held = leases.held();
    for token in tokens.iter().filter(|token| !kept.contains(token)) {
        held.remove(token);
    }
    Ok(())
}

/// Keeps the leases of this process for as long as it lives.
pub(crate) fn start_renewals(state: &Arc<AppState>) {
    every(RENEW_EVERY, state, &state.run_leases, |leases| async move {
        if let Err(error) = renew(&leases).await {
            tracing::warn!(%error, "run leases could not be renewed");
        }
    });
}

/// Continues runs whose Server stopped, one after the other, while the
/// instance has a place for heavy work.
pub(crate) fn start_continuations(state: &Arc<AppState>) {
    every(LOOK_EVERY, state, state, |state| async move {
        loop {
            if state.draining.load(std::sync::atomic::Ordering::Relaxed) {
                return;
            }
            let Some(_place) = state.admission.rest.try_heavy() else {
                return;
            };
            match continue_one(&state).await {
                Ok(true) => {}
                Ok(false) => return,
                Err(error) => {
                    tracing::warn!(%error, "interrupted runs could not be read");
                    return;
                }
            }
        }
    });
}

/// Takes over one interrupted run and executes it, if there is one.
async fn continue_one(state: &Arc<AppState>) -> Result<bool> {
    let owner = &state.config.instance_id;
    let Some(run) = run_leases::take_interrupted(super::pool(state)?, owner).await? else {
        return Ok(false);
    };
    let name = run.lease.run.clone();
    // A task of its own, because a panic must not end the loop.
    let mut task = JoinSet::new();
    let server = state.clone();
    task.spawn(async move { resume(&server, run).await });
    if let Some(Err(error)) = task.join_next().await {
        tracing::error!(run = %name, %error, "an interrupted run did not finish");
    }
    Ok(true)
}

/// Runs `turn` with `value` until the value is gone.
fn every<T, F>(
    interval: Duration,
    state: &AppState,
    value: &Arc<T>,
    turn: impl Fn(Arc<T>) -> F + Send + 'static,
) where
    T: Send + Sync + 'static,
    F: Future<Output = ()> + Send + 'static,
{
    if state.pg_pool().is_none() {
        return;
    }
    let weak = Arc::downgrade(value);
    state.workers.start(async move {
        loop {
            sleep(interval).await;
            let Some(value) = weak.upgrade() else { return };
            turn(value).await;
        }
    });
}

/// Continues one interrupted run from its recorded steps.
async fn resume(state: &AppState, run: Interrupted) {
    let Interrupted {
        lease,
        runbook_ref,
        version_id,
        interruptions,
    } = run;
    let (tenant, id) = (lease.tenant.clone(), lease.run.clone());
    let version = version_id.as_deref();
    let result = under(&state.run_leases, lease, |lease| async move {
        if interruptions > CONTINUATIONS {
            return fail(
                state,
                &lease,
                version,
                "the Servers that executed this step stopped or lost the database before it was complete",
            )
            .await;
        }
        let doc = match super::load_runbook(state, &lease.tenant, &runbook_ref).await {
            Ok(doc) => doc,
            Err(error @ (KernelError::NotFound { .. } | KernelError::InvalidInput(_))) => {
                return fail(state, &lease, version, &error.to_string()).await;
            }
            Err(error) => return Err(error),
        };
        super::execute(state, &lease, &doc, version, None).await
    })
    .await;
    match result {
        Ok(now) => tracing::info!(%tenant, run = %id, state = %now, "continued an interrupted run"),
        Err(error) => {
            tracing::warn!(%tenant, run = %id, %error, "an interrupted run did not finish")
        }
    }
}

/// Ends a run that cannot be continued, at the step where it stands. A run
/// without such a step lacked only its final state.
async fn fail(
    state: &AppState,
    lease: &RunLease,
    version: Option<&str>,
    reason: &str,
) -> Result<String> {
    let run = super::op_get_run(state, &lease.tenant, &lease.run).await?;
    let Some(step) = run.steps.iter().find(|step| step.state != "done") else {
        state.run_leases.finish(lease).await?;
        return Ok("done".into());
    };
    let detail = serde_json::json!({ "error": reason });
    super::set_step(
        state,
        lease,
        step.ordinal as usize,
        &step.name,
        StepState::Failed,
        Some(detail),
        version,
    )
    .await?;
    Ok("failed".into())
}

#[cfg(test)]
mod tests;

#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// One turn of the loop now.
    pub(crate) async fn renew_now(state: &AppState) -> Result<()> {
        renew(&state.run_leases).await
    }

    /// Continues this run only, because tests share one database.
    pub(crate) async fn continue_run(state: &AppState, tenant: &str, run: &str) -> bool {
        let pool = crate::runbooks_api::pool(state).unwrap();
        let taken = run_leases::take_over(pool, tenant, run, "test")
            .await
            .unwrap();
        let found = taken.is_some();
        if let Some(run) = taken {
            resume(state, run).await;
        }
        found
    }
}
