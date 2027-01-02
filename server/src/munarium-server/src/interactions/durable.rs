// SPDX-License-Identifier: Apache-2.0
//! An operation keeps the same identity across admission, completion and replay.
use super::refusals::{allowance, Reason, Refusals};
use super::{InteractionRecord, InteractionSender, BATCH_BYTES};
use crate::body_budget::{Budget, Reservation};
use crate::error::CustomError;
use chrono::{DateTime, Utc};
use munarium_core::KernelError;
use munarium_store_pg::interactions::Phase;
use std::sync::Arc;
use tokio::sync::oneshot;

#[derive(Clone)]
pub(super) struct Stamp {
    pub id: String,
    pub at: DateTime<Utc>,
    pub admitted_as: Option<String>,
}

impl Stamp {
    pub(super) fn new() -> Self {
        let now = Utc::now();
        Self {
            id: format!("int-{}", uuid::Uuid::now_v7().simple()),
            at: DateTime::from_timestamp_micros(now.timestamp_micros()).unwrap_or(now),
            admitted_as: None,
        }
    }
}

pub(super) struct Write {
    pub row: InteractionRecord,
    pub links: Option<super::bodies::Links>,
    pub failed: bool,
    pub request: Option<Box<str>>,
    pub response: Option<Box<str>>,
    pub stamp: Stamp,
    pub phase: Phase,
    pub done: Option<oneshot::Sender<bool>>,
    pub _charge: Option<Arc<Reservation>>,
}

impl Write {
    // Keep only compact owned JSON texts in the queue. A parsed array
    // of short values can need much more space than its encoding.
    pub(super) fn legacy(mut row: InteractionRecord) -> Self {
        Self {
            request: row.request.take().map(|v| v.to_string().into_boxed_str()),
            response: row.response.take().map(|v| v.to_string().into_boxed_str()),
            row,
            links: None,
            failed: false,
            stamp: Stamp::new(),
            phase: Phase::Result,
            done: None,
            _charge: None,
        }
    }

    pub(super) fn bytes(&self, instance: &str) -> usize {
        self.row.bind_bytes(instance)
            + self.stamp.admitted_as.as_ref().map_or(0, String::len)
            + self.request.as_deref().map_or(0, str::len)
            + self.response.as_deref().map_or(0, str::len)
    }
}

// Include two body summaries even when verbatim capture is disabled.
const METADATA: usize = 4096;
fn record_bytes(cap: usize) -> usize {
    cap.max(256).saturating_mul(2).saturating_add(METADATA)
}

fn writer_space(pool: &Arc<Budget>, cap: usize) -> Result<Reservation, String> {
    let largest = record_bytes(cap);
    let encoded = BATCH_BYTES
        .max(largest)
        .saturating_add(allowance(pool.limit));
    let needed = encoded.saturating_add(largest);
    let message = || {
        format!("MUNARIUM_AUDIT_MEMORY_BYTES needs at least {needed} bytes for refusal counters, a statement and one interaction")
    };
    if needed as u64 > pool.limit {
        return Err(message());
    }
    pool.reserve_exact(encoded).map_err(|_| message())
}

/// What the admission of a record needs, fixed when the process starts.
pub(super) struct Admission {
    pub refusals: Arc<Refusals>,
    memory: Arc<Budget>,
    body_max: usize,
    instance_id: String,
    // A caller waits for its admission as long as for a connection.
    wait: std::time::Duration,
}

impl Admission {
    /// Also returns the space that the writer keeps for its statement.
    pub(super) async fn start(
        workers: &crate::lifecycle::Workers,
        pool: &sqlx::PgPool,
        metrics: Arc<crate::metrics::Metrics>,
        instance_id: String,
        memory: &Arc<Budget>,
        body_max: usize,
    ) -> munarium_core::Result<(Reservation, Self)> {
        let space = writer_space(memory, body_max).map_err(KernelError::InvalidInput)?;
        let refusals = Refusals::start(workers, pool, metrics, memory.limit)
            .await
            .map_err(|_| KernelError::Storage("audit writer registration failed".into()))?;
        let admission = Self {
            refusals,
            memory: memory.clone(),
            body_max,
            instance_id,
            wait: pool.options().get_acquire_timeout(),
        };
        Ok((space, admission))
    }
}

pub(crate) struct Ticket {
    queue: InteractionSender,
    stamp: Stamp,
    charge: Arc<Reservation>,
    timeout: std::time::Duration,
}

pub(crate) fn unavailable() -> CustomError {
    let mut error = CustomError::overloaded();
    error.detail =
        "The audit writer could not confirm admission. Retry after a short delay.".into();
    error
}

// Only the task waiting for admission knows that dispatch never started.
// Closing the receiver first lets the writer skip a queued admission. If
// insertion already started, the same FIFO writer deletes it after commit.
struct Opening<'a> {
    ticket: &'a Ticket,
    ack: oneshot::Receiver<bool>,
    row: Option<InteractionRecord>,
}

impl Drop for Opening<'_> {
    fn drop(&mut self) {
        if let Some(row) = self.row.take() {
            self.ack.close();
            if self.ticket.submit(row, Phase::Cancel).is_err() {
                tracing::warn!(
                    event.name = crate::logging::AUDIT_WRITE,
                    "audit writer closed before admission cancellation"
                );
            }
        }
    }
}

impl Ticket {
    pub(crate) fn effect(&self) -> Option<munarium_store_pg::audit_split::receipts::Effect> {
        Some(munarium_store_pg::audit_split::receipts::Effect {
            coverage: self.queue.route.as_ref()?.active.clone(),
            tenant: self.stamp.admitted_as.clone()?,
            id: self.stamp.id.clone(),
            at: self.stamp.at,
        })
    }
    pub(crate) async fn begin(
        queue: &InteractionSender,
        row: InteractionRecord,
        effect: bool,
    ) -> Result<Self, CustomError> {
        let admission = queue.admission.as_ref().ok_or_else(unavailable)?;
        let refuse = |reason| admission.refusals.count(&row.tenant_id, reason);
        let bytes = record_bytes(admission.body_max)
            .saturating_add(row.bind_bytes(&admission.instance_id))
            .saturating_add(row.tenant_id.len());
        let mut ticket = Self {
            queue: queue.clone(),
            timeout: admission.wait,
            stamp: Stamp::new(),
            charge: Arc::new(
                admission
                    .memory
                    .reserve_exact(bytes)
                    .inspect_err(|_| refuse(Reason::Memory))?,
            ),
        };
        if !ticket.queue.accepting() {
            refuse(Reason::Writer);
            return Err(unavailable());
        }
        if effect {
            ticket.stamp.admitted_as = Some(row.tenant_id.clone());
            let mut opening = Opening {
                ticket: &ticket,
                ack: ticket
                    .submit(row.clone(), Phase::Admission)
                    .inspect_err(|_| refuse(Reason::Writer))?,
                row: Some(row),
            };
            if !matches!(
                tokio::time::timeout(ticket.timeout, &mut opening.ack).await,
                Ok(Ok(true))
            ) {
                if let Some(tenant) = &ticket.stamp.admitted_as {
                    admission.refusals.count(tenant, Reason::Writer);
                }
                return Err(unavailable());
            }
            opening.row = None;
        }
        Ok(ticket)
    }

    fn submit(
        &self,
        mut row: InteractionRecord,
        phase: Phase,
    ) -> Result<oneshot::Receiver<bool>, CustomError> {
        let (done, rx) = oneshot::channel();
        self.queue
            .publish(Write {
                request: row.request.take().map(|v| v.to_string().into_boxed_str()),
                response: row.response.take().map(|v| v.to_string().into_boxed_str()),
                row,
                links: None,
                failed: false,
                stamp: self.stamp.clone(),
                phase,
                done: Some(done),
                _charge: Some(self.charge.clone()),
            })
            .map_err(|_| unavailable())?;
        Ok(rx)
    }

    pub(crate) fn complete(
        mut self,
        row: InteractionRecord,
    ) -> impl std::future::Future<Output = bool> + Send + 'static {
        // Publish before the first await. Dropping the client future cannot
        // remove the record or release the writer's memory.
        if let Some(charge) = Arc::get_mut(&mut self.charge) {
            let size = METADATA
                + row.bind_bytes("")
                + self.stamp.admitted_as.as_ref().map_or(0, String::len);
            charge.grow_reply(size);
            charge.shrink_to(size);
        }
        let result = self.submit(row, Phase::Result);
        let timeout = self.timeout;
        async move {
            match result {
                Ok(rx) => matches!(tokio::time::timeout(timeout, rx).await, Ok(Ok(true))),
                Err(_) => false,
            }
        }
    }
}

#[cfg(test)]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn admission_cancelled_before_dispatch() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let state = crate::AppState::new(cfg).await.unwrap();
    let row = InteractionRecord {
        captured: [false; 2],
        tenant_id: "cancel".into(),
        uid: "writer".into(),
        request_id: "abandoned".into(),
        plane: "rest",
        method: "POST /v1/collections".into(),
        session_id: None,
        route_template: None,
        runbook_ref: None,
        collection_ids: None,
        token_jti: None,
        owner: None,
        request: None,
        response: None,
        status: None,
        latency_ms: 0,
    };
    // Stop polling between submission and acceptance of the acknowledgement.
    let mut opening = Box::pin(Ticket::begin(&state.interactions_tx, row.clone(), true));
    tokio::select! {
        biased;
        _ = &mut opening => panic!("admission must wait for the writer"),
        _ = std::future::ready(()) => {}
    }
    let count = || async {
        while state
            .interactions_tx
            .pending
            .load(std::sync::atomic::Ordering::Relaxed)
            != 0
        {
            tokio::task::yield_now().await;
        }
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM audit_interactions WHERE tenant_id=$1 AND request_id=$2",
        )
        .bind(&row.tenant_id)
        .bind(&row.request_id)
        .fetch_one(state.pg_pool().unwrap())
        .await
        .unwrap()
    };
    let limit = std::time::Duration::from_secs(10);
    assert_eq!(tokio::time::timeout(limit, count()).await.unwrap(), 1);
    drop(opening);
    assert_eq!(tokio::time::timeout(limit, count()).await.unwrap(), 0);
}
