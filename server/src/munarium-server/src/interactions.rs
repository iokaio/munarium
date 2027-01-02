// SPDX-License-Identifier: Apache-2.0
//! Interaction capture: every /v1 request/response is recorded,
//! attributed to the caller-asserted uid, for audit and reporting.
//!
//! The PostgreSQL REST path transfers reserved bytes with each write.
//! Other callers still use best-effort enqueue until their adapters migrate.
//! The memory store logs and discards records.

pub(crate) mod archive;
pub(crate) mod bodies;
pub(crate) mod client;
mod durable;
#[cfg(test)]
mod paired_tests;
#[cfg(test)]
mod range_tests;
pub(crate) mod ranges;
mod refusals;
use durable::Write as Pending;
pub(crate) use durable::{unavailable, Ticket};
use munarium_store_pg::audit_split::receipts::{Reconciler, Route};
use munarium_store_pg::interactions::{self as store, Entry, Phase};
use serde_json::json;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

// Check decoded strings, including object keys. A literal backslash in
// the original JSON can otherwise look like a character escape.
fn fits_jsonb(v: &serde_json::Value) -> bool {
    use serde_json::Value;
    match v {
        Value::String(text) => !text.contains('\0'),
        Value::Array(items) => items.iter().all(fits_jsonb),
        Value::Object(fields) => fields
            .iter()
            .all(|(key, item)| !key.contains('\0') && fits_jsonb(item)),
        _ => true,
    }
}

/// Body capture cap comes from MUNARIUM_INTERACTION_BODY_MAX; bodies above it
/// (or non-JSON bodies) are stored as a {sha256, bytes_len} summary.
#[cfg(test)]
pub fn body_json(body: &[u8], cap: usize) -> Option<serde_json::Value> {
    capture(body, cap, &mut false)
}

pub(crate) fn capture(body: &[u8], cap: usize, captured: &mut bool) -> Option<serde_json::Value> {
    *captured = false;
    if body.is_empty() {
        return None;
    }
    if body.len() <= cap {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
            if fits_jsonb(&v) {
                *captured = true;
                return Some(v);
            }
        }
    }
    Some(body_summary(&crate::state::request_hash(body), body.len()))
}

pub fn body_summary(sha256: &str, bytes_len: usize) -> serde_json::Value {
    json!({ "sha256": sha256, "bytes_len": bytes_len })
}

/// The same for a reply that is kept in pieces.
pub(crate) fn reply_json(
    reply: &crate::body_budget::pieces::Pieces,
    cap: usize,
    captured: &mut bool,
) -> Option<serde_json::Value> {
    use sha2::Digest;
    if reply.len() <= cap {
        return capture(&reply.iter().collect::<Vec<_>>().concat(), cap, captured);
    }
    *captured = false;
    let mut hash = sha2::Sha256::new();
    reply.iter().for_each(|piece| hash.update(piece));
    Some(body_summary(&hex::encode(hash.finalize()), reply.len()))
}

/// The application that a token was issued to, and the subject of its grant.
/// Without a grant the subject is the application itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owner {
    pub application: String,
    pub subject: String,
}

#[derive(Debug, Clone)]
pub struct InteractionRecord {
    pub tenant_id: String,
    pub uid: String,
    pub session_id: Option<String>,
    pub request_id: String,
    pub plane: &'static str,
    /// The literal request line (`POST /v1/sessions/s-1/turns`) or RPC path;
    /// the audit trail's meaning of the column, never rewritten.
    pub method: String,
    /// The matched REST route template (`POST /v1/sessions/{id}/turns`), so
    /// the endpoints report groups requests to different ids as one route.
    /// `None` for gRPC and MCP rows, whose `method` is already bounded, and
    /// for REST requests that matched no route.
    pub route_template: Option<String>,
    pub runbook_ref: Option<String>,
    pub collection_ids: Option<Vec<String>>,
    pub token_jti: Option<String>,
    /// The application of `token_jti`, when the request has read it. Without
    /// it the writer reads the issuance of an application token.
    pub owner: Option<Owner>,
    /// Verbatim request and reply, distinguished before constructing a summary.
    pub(crate) captured: [bool; 2],
    pub request: Option<serde_json::Value>,
    pub response: Option<serde_json::Value>,
    pub status: Option<i32>,
    pub latency_ms: i32,
}

/// Handlers that know their domain context (sessions/turns, runbook ops)
/// insert this into the RESPONSE extensions; the capture middleware folds it
/// into the interaction row.
#[derive(Debug, Clone, Default)]
pub struct InteractionMeta {
    pub filter: Option<serde_json::Value>,
    pub session_id: Option<String>,
    pub runbook_ref: Option<String>,
    pub collection_ids: Option<Vec<String>>,
    /// Set by handlers whose response carries a secret (e.g. a minted
    /// capability JWT): the capture middleware then stores a redaction
    /// marker instead of the response body, upholding the "token material is
    /// NEVER stored" contract (tokens_api / migration 0010 / IssueTokenResponse).
    pub redact_response: bool,
}

/// The stored stand-in for a secret-bearing response body.
pub fn redacted() -> serde_json::Value {
    json!({ "redacted": "response contains secret material; not stored" })
}

/// Test-only copy of every enqueued record's `(uid, method, route_template)`,
/// so memory-store tests can see what the writer would persist. Tests run in
/// parallel and share it: filter by a uid unique to the test.
#[cfg(test)]
pub(crate) static TEST_TAP: std::sync::Mutex<Vec<(String, String, Option<String>)>> =
    std::sync::Mutex::new(Vec::new());

const QUEUE_SIZE: usize = 1024;
// Even a builder configured with the chart's smallest allowed one-second
// gap between drain and termination has time left to exit.
pub(crate) const FLUSH_LIMIT: std::time::Duration = std::time::Duration::from_millis(500);

pub type InteractionSender = Arc<InteractionQueue>;

/// Interaction capture of one process: its queue, its writer and its counters.
struct Inputs {
    results: mpsc::UnboundedSender<Pending>,
    openings: Option<mpsc::UnboundedSender<Pending>>,
}

pub struct InteractionQueue {
    pub(crate) route: Option<Route>,
    // Absent without PostgreSQL, where no record is stored.
    admission: Option<durable::Admission>,
    // All handles share the only sender. Taking it closes admission even
    // when the writer is stuck acquiring a database connection.
    sender: Mutex<Option<Inputs>>,
    pending: Arc<AtomicU64>,
    online: Arc<AtomicBool>,
    lifetime: tokio::sync::watch::Sender<()>,
    writer: tokio::task::AbortHandle,
    metrics: Arc<crate::metrics::Metrics>,
}

impl InteractionQueue {
    fn sender(&self) -> std::sync::MutexGuard<'_, Option<Inputs>> {
        self.sender.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn max_capacity(&self) -> usize {
        QUEUE_SIZE
    }

    pub fn capacity(&self) -> usize {
        QUEUE_SIZE.saturating_sub(self.pending.load(Ordering::Relaxed) as usize)
    }

    fn accepting(&self) -> bool {
        self.online.load(Ordering::Acquire)
            && self.sender().as_ref().is_some_and(|s| {
                !s.results.is_closed() && !s.openings.as_ref().is_some_and(|t| t.is_closed())
            })
    }

    // A durable write already owns its byte reservation. Only legacy
    // producers use a row count. Completion needs no additional permits.
    fn publish(&self, value: Pending) -> Result<(), (mpsc::error::TrySendError<()>, String)> {
        let lock = self.sender();
        let Some(tx) = lock.as_ref() else {
            return Err((mpsc::error::TrySendError::Closed(()), value.row.tenant_id));
        };
        if value.done.is_none() && self.capacity() == 0 {
            return Err((mpsc::error::TrySendError::Full(()), value.row.tenant_id));
        }
        self.pending.fetch_add(1, Ordering::Relaxed);
        let tx = if value.phase == Phase::Result {
            &tx.results
        } else {
            tx.openings.as_ref().unwrap_or(&tx.results)
        };
        tx.send(value).map_err(|e| {
            self.pending.fetch_sub(1, Ordering::Relaxed);
            (mpsc::error::TrySendError::Closed(()), e.0.row.tenant_id)
        })
    }

    #[cfg(test)]
    pub fn is_closed(&self) -> bool {
        self.lifetime.is_closed()
    }

    pub async fn closed(&self) {
        self.lifetime.closed().await;
    }

    pub(crate) async fn flush(&self) {
        if self.sender().take().is_none() {
            return;
        }
        let flush = async {
            let counters = async {
                if let Some(admission) = &self.admission {
                    if admission.refusals.save(true).await.is_err() {
                        tracing::warn!("audit refusal counts unconfirmed at shutdown");
                    }
                }
            };
            tokio::join!(self.closed(), counters);
        };
        if tokio::time::timeout(FLUSH_LIMIT, flush).await.is_err() {
            self.writer.abort();
        }
        let dropped = self.pending.load(Ordering::Relaxed);
        if dropped != 0 {
            self.metrics.inc_by(
                "munarium_interactions_dropped_total",
                String::new(),
                dropped,
            );
            tracing::warn!(
                event.name = crate::logging::AUDIT_SHUTDOWN,
                dropped,
                "interaction writes unconfirmed at shutdown"
            );
        }
    }

    /// Non-blocking enqueue; drops with a warning (and a counter — dashboards
    /// see saturation, log greps are not the only witness) when the writer is
    /// saturated.
    pub fn record(&self, rec: InteractionRecord) {
        #[cfg(test)]
        TEST_TAP.lock().unwrap_or_else(|p| p.into_inner()).push((
            rec.uid.clone(),
            rec.method.clone(),
            rec.route_template.clone(),
        ));
        if let Err((e, tenant)) = self.publish(Pending::legacy(rec)) {
            self.metrics.export.loss(&tenant, false);
            self.metrics
                .inc("munarium_interactions_dropped_total", String::new());
            tracing::warn!(event.name = crate::logging::AUDIT_DROP, error = %e, "interaction record dropped (writer saturated or closed)");
        }
    }
}

// Bound one statement, independently of the total queue capacity. A
// previously accepted larger record travels alone, never split or discarded.
const BATCH_ROWS: usize = 64;
const BATCH_BYTES: usize = 1024 * 1024;

impl InteractionRecord {
    fn bind_bytes(&self, instance_id: &str) -> usize {
        // Eighteen bind lengths, the generated id, status and latency. The
        // fixed allowance also covers placeholders and the text[] header.
        let mut size = 512
            + self.tenant_id.len()
            + self.uid.len()
            + self.request_id.len()
            + self.plane.len()
            + self.method.len()
            + instance_id.len();
        for field in [
            &self.session_id,
            &self.runbook_ref,
            &self.token_jti,
            &self.route_template,
        ] {
            size += field.as_ref().map_or(0, String::len);
        }
        if let Some(owner) = &self.owner {
            size += owner.application.len() + owner.subject.len();
        }
        if let Some(ids) = &self.collection_ids {
            for id in ids {
                size += 4 + id.len();
            }
        }
        // Count the actual JSONB text, including escapes, without retaining
        // another copy. This only runs when more than one row is ready.
        struct Count(usize);
        impl std::io::Write for Count {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0 += buf.len();
                Ok(buf.len())
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut count = Count(size);
        for body in [&self.request, &self.response].into_iter().flatten() {
            count.0 += 1;
            if serde_json::to_writer(&mut count, body).is_err() {
                return BATCH_BYTES;
            }
        }
        count.0
    }
}

/// One writer task per process, draining to the interactions table. Every
/// row is stamped with this instance's id (MUNARIUM_INSTANCE_ID resolution) so
/// N-replica debugging can tell which instance served a call.
///
/// `memory` is the pool for audit records and `body_max` the largest body that
/// a record keeps. Together they decide whether a request can be recorded.
pub(crate) async fn start(
    workers: &crate::lifecycle::Workers,
    source: (Option<sqlx::PgPool>, Option<Route>),
    metrics: Arc<crate::metrics::Metrics>,
    instance_id: String,
    memory: &Arc<crate::body_budget::Budget>,
    body_max: usize,
    storage: Option<bodies::Storage>,
) -> munarium_core::Result<InteractionSender> {
    let (mut pool, route) = source;
    if let Some(active) = route.clone() {
        pool = Some(active.destination().clone());
        workers.start(async move {
            let mut worker = Reconciler::default();
            loop {
                let wait = match worker.step(&active).await {
                    Ok(0) => 1000,
                    Ok(_) => 10,
                    Err(_) => {
                        tracing::warn!("Audit receipt confirmation is delayed");
                        1000
                    }
                };
                tokio::time::sleep(std::time::Duration::from_millis(wait)).await;
            }
        });
    }
    let (space, admission) = match &pool {
        Some(pool) => {
            let (space, admission) = durable::Admission::start(
                workers,
                pool,
                metrics.clone(),
                instance_id.clone(),
                memory,
                body_max,
            )
            .await?;
            (Some(space), Some(admission))
        }
        None => (None, None),
    };
    let upload_space = storage
        .as_ref()
        .map(|store| {
            let plan = store.settings();
            memory
                .reserve_exact(3 * plan.group_bytes * plan.concurrent_uploads)
                .map_err(|_| {
                    munarium_core::KernelError::InvalidInput(
                        "insufficient audit upload memory".into(),
                    )
                })
        })
        .transpose()?;
    let (results, rx) = mpsc::unbounded_channel::<Pending>();
    let (openings, early) = if storage.is_some() {
        let (tx, rx) = mpsc::unbounded_channel();
        (Some(tx), Some(rx))
    } else {
        (None, None)
    };
    let tx = Inputs { results, openings };
    let online = Arc::new(AtomicBool::new(true));
    let available = online.clone();
    let pending = Arc::new(AtomicU64::new(0));
    let outstanding = pending.clone();
    // Both receivers live exactly as long as the writer, including
    // cancellation on startup failure and unexpected task exit.
    let (lifetime, guard) = tokio::sync::watch::channel(());
    let counters = metrics.clone();
    let writer_route = route.clone();
    let writer = workers.start(async move {
        let _guard = guard;
        let _space = (space, upload_space);
        let writer = Writer {
            route: writer_route,
            pool,
            metrics,
            instance_id,
            outstanding,
            available,
        };
        // Cancellations stay behind their admissions. An upload cannot
        // block unrelated requests waiting to enter the ledger.
        if let Some(early) = early {
            tokio::join!(writer.drain(early, None), writer.drain(rx, storage));
        } else {
            writer.drain(rx, None).await;
        }
    });
    Ok(Arc::new(InteractionQueue {
        route,
        admission,
        online,
        sender: Mutex::new(Some(tx)),
        pending,
        lifetime,
        writer,
        metrics: counters,
    }))
}

struct Writer {
    route: Option<Route>,
    pool: Option<sqlx::PgPool>,
    metrics: Arc<crate::metrics::Metrics>,
    instance_id: String,
    outstanding: Arc<AtomicU64>,
    available: Arc<AtomicBool>,
}

impl Writer {
    async fn drain(
        &self,
        mut rx: mpsc::UnboundedReceiver<Pending>,
        storage: Option<bodies::Storage>,
    ) {
        let Self {
            route,
            pool,
            metrics,
            instance_id,
            outstanding,
            available,
        } = self;
        let mut rows = Vec::new();
        let mut deferred = None;
        loop {
            let rec = match deferred.take() {
                Some(row) => row,
                None => match rx.recv().await {
                    Some(row) => row,
                    None => break,
                },
            };
            let Some(pool) = pool.as_ref() else {
                tracing::debug!(request_id = %rec.row.request_id, plane = rec.row.plane, "interaction (memory store; not persisted)");
                outstanding.fetch_sub(1, Ordering::Relaxed);
                continue;
            };
            rows.push(rec);
            if let Some(store) = storage.as_ref() {
                let delay = store.settings().collect;
                if !delay.is_zero() && !rx.is_closed() && rx.len() < BATCH_ROWS - 1 {
                    tokio::time::sleep(delay).await;
                }
            }
            if !rx.is_empty() {
                let mut bytes = rows[0].bytes(instance_id);
                while rows.len() < BATCH_ROWS && bytes < BATCH_BYTES {
                    let Ok(row) = rx.try_recv() else { break };
                    let next = row.bytes(instance_id);
                    if next > BATCH_BYTES - bytes {
                        deferred = Some(row);
                        break;
                    }
                    bytes += next;
                    rows.push(row);
                }
            }
            // Never create an admission for a caller who already timed out
            // waiting for a previous batch. Completions survive disconnect.
            rows.retain(|item| {
                let expired = item.phase == Phase::Admission
                    && item.done.as_ref().is_some_and(|tx| tx.is_closed());
                if expired {
                    outstanding.fetch_sub(1, Ordering::Relaxed);
                }
                !expired
            });
            if rows.is_empty() {
                continue;
            }
            if let Some(route) = route {
                for item in &mut rows {
                    if let Err(_err) = resolve_owner(&route.pair.work, item).await {
                        item.failed = true;
                    }
                }
            }
            if let Some(store) = storage.as_ref() {
                if bodies::prepare(store, pool, &mut rows).await.is_err() {
                    for item in &mut rows {
                        item.failed = true;
                    }
                }
            }
            // A rejected statement rolls back the whole group. Keep each
            // good half together and acknowledge in submission order.
            let mut later = Vec::new();
            loop {
                let ok = !rows.iter().any(|r| r.failed)
                    && persist(pool, instance_id, &rows, available, route.as_ref())
                        .await
                        .is_ok();
                if !ok && rows.len() > 1 {
                    later.push(rows.split_off(rows.len() / 2));
                    continue;
                }
                for mut item in rows.drain(..) {
                    if !ok {
                        metrics.export.loss(&item.row.tenant_id, true);
                        metrics.inc("munarium_interactions_insert_failures_total", String::new());
                        tracing::warn!(
                            event.name = crate::logging::AUDIT_WRITE,
                            "interaction write unconfirmed"
                        );
                    }
                    if ok || !rx.is_closed() {
                        outstanding.fetch_sub(1, Ordering::Relaxed);
                    }
                    if let Some(done) = item.done.take() {
                        drop(item);
                        let _ = done.send(ok);
                    }
                }
                let Some(next) = later.pop() else { break };
                rows = next;
            }
        }
    }
}

// Ambiguous connection loss must never mint a second identity. No connection
// is checked out while backing off. A rejected statement with a definite
// data error is split by the writer.
async fn persist(
    pool: &sqlx::PgPool,
    instance: &str,
    rows: &[Pending],
    online: &AtomicBool,
    route: Option<&Route>,
) -> Result<(), sqlx::Error> {
    let mut repaired = false;
    let mut delay = std::time::Duration::from_millis(25);
    loop {
        match write_batch(pool, instance, rows, route).await {
            Err(e @ sqlx::Error::Protocol(_)) if route.is_some() => return Err(e),
            Ok(()) => {
                online.store(true, Ordering::Release);
                return Ok(());
            }
            Err(e)
                if !repaired
                    && matches!(&e,sqlx::Error::Database(d) if d.code().as_deref()==Some("23514") && d.table()==Some("interactions")) =>
            {
                online.store(true, Ordering::Release);
                repaired = true;
                if ranges::repair(pool, rows.iter().map(|item| item.stamp.at))
                    .await
                    .is_err()
                {
                    return Err(e);
                }
            }
            Err(e) if matches!(&e,sqlx::Error::Database(d) if d.code().is_some_and(|c| c.starts_with("22") || c.starts_with("23"))) =>
            {
                online.store(true, Ordering::Release);
                return Err(e);
            }
            Err(e) if rows.iter().all(|r| r.done.is_none()) => return Err(e),
            Err(e) if matches!(&e,sqlx::Error::Database(d) if d.code().is_some_and(|c| c.starts_with("42"))) =>
            {
                online.store(true, Ordering::Release);
                return Err(e);
            }
            Err(_) => {
                if online.swap(false, Ordering::AcqRel) {
                    tracing::warn!(
                        event.name = crate::logging::AUDIT_WRITE,
                        "audit primary unavailable, retrying queued writes"
                    );
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(std::time::Duration::from_secs(1));
            }
        }
    }
}

/// Tenants whose records needed the issuance.
#[cfg(test)]
pub(crate) static LOOKED_UP: std::sync::Mutex<std::collections::BTreeSet<String>> =
    std::sync::Mutex::new(std::collections::BTreeSet::new());

async fn resolve_owner(work: &sqlx::PgPool, item: &mut Pending) -> sqlx::Result<()> {
    let r = &mut item.row;
    if item.phase != Phase::Result
        || r.owner.is_some()
        || !r
            .token_jti
            .as_deref()
            .is_some_and(crate::applications::is_application_token)
    {
        return Ok(());
    }
    r.owner = munarium_store_pg::audit_split::receipts::owner(
        work,
        &r.tenant_id,
        &r.uid,
        r.token_jti.as_deref().unwrap_or_default(),
    )
    .await?
    .map(|(application, subject)| Owner {
        application,
        subject,
    });
    Ok(())
}

#[cfg(test)]
async fn insert(pool: &sqlx::PgPool, instance: &str, rows: &[Pending]) -> sqlx::Result<()> {
    write_batch(pool, instance, rows, None).await
}

async fn write_batch(
    pool: &sqlx::PgPool,
    instance_id: &str,
    rows: &[Pending],
    route: Option<&Route>,
) -> Result<(), sqlx::Error> {
    // The check of an application token normally leaves its owner with the
    // request. Only a record without it needs the issuance.
    let lookup = route.is_none()
        && rows.iter().any(|item| {
            let token = item.row.token_jti.as_deref();
            item.phase == Phase::Result
                && item.row.owner.is_none()
                && token.is_some_and(crate::applications::is_application_token)
        });
    #[cfg(test)]
    if lookup {
        let mut seen = LOOKED_UP.lock().unwrap_or_else(|e| e.into_inner());
        seen.extend(rows.iter().map(|item| item.row.tenant_id.clone()));
    }
    store::insert(pool, instance_id, rows.iter().map(entry), lookup, route).await
}

fn entry(item: &Pending) -> Entry<'_, bodies::Links> {
    let row = &item.row;
    Entry {
        phase: item.phase,
        links: item.links.as_ref(),
        tenant_id: &row.tenant_id,
        id: &item.stamp.id,
        created_at: item.stamp.at,
        admitted_as: item.stamp.admitted_as.as_deref(),
        uid: &row.uid,
        session_id: row.session_id.as_deref(),
        request_id: &row.request_id,
        plane: row.plane,
        method: &row.method,
        route_template: row.route_template.as_deref(),
        runbook_ref: row.runbook_ref.as_deref(),
        collection_ids: row.collection_ids.as_deref(),
        token_jti: row.token_jti.as_deref(),
        request: item.request.as_deref(),
        response: item.response.as_deref(),
        status: row.status,
        latency_ms: row.latency_ms,
        application_id: row.owner.as_ref().map(|o| o.application.as_str()),
        grant_subject: row.owner.as_ref().map(|o| o.subject.as_str()),
    }
}

#[cfg(test)]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn interaction_writer_batches_ready_rows_before_shutdown() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let state = crate::AppState::new(cfg).await.unwrap();
    // The current-thread runtime cannot drain until we yield. Two large
    // rows cannot share a statement, but the preceding small rows can.
    let row = |n: usize| InteractionRecord {
        captured: [false; 2],
        tenant_id: "batch".into(),
        uid: "reader".into(),
        request_id: format!("r{n}"),
        plane: "rest",
        method: "GET /v1/collections".into(),
        session_id: None,
        route_template: None,
        runbook_ref: None,
        collection_ids: None,
        token_jti: None,
        owner: None,
        request: None,
        response: None,
        status: Some(200),
        latency_ms: 1,
    };
    for n in 0..BATCH_ROWS + 2 {
        let mut rec = row(n);
        if n >= BATCH_ROWS {
            rec.response = Some(json!("x".repeat(BATCH_BYTES / 2)));
        }
        state.interactions_tx.record(rec);
    }
    let drained = || async {
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while state.interactions_tx.pending.load(Ordering::Relaxed) != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    };
    drained().await;
    let db = state.pg_pool().unwrap();
    let transactions: Vec<i64> = sqlx::query_scalar(
        "SELECT count(*) FROM interactions WHERE tenant_id='batch' GROUP BY xmin::text ORDER BY count(*) DESC"
    ).fetch_all(db).await.unwrap();
    assert_eq!(transactions, [BATCH_ROWS as i64, 1, 1]);
    let mut invalid = row(100);
    invalid.uid.push('\0');
    state.interactions_tx.record(invalid);
    for n in 101..108 {
        state.interactions_tx.record(row(n));
    }
    drained().await;
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_interactions_insert_failures_total", ""),
        1
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM interactions WHERE tenant_id='batch' AND request_id='r101'"
        )
        .fetch_one(db)
        .await
        .unwrap(),
        1
    );
    let groups: Vec<i64> = sqlx::query_scalar(
        "SELECT count(*) FROM interactions WHERE tenant_id='batch' AND request_id IN
         ('r101','r102','r103','r104','r105','r106','r107') GROUP BY xmin::text ORDER BY count(*)",
    )
    .fetch_all(db)
    .await
    .unwrap();
    assert_eq!(groups, [1, 2, 4]);
    state.interactions_tx.flush().await;
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_interactions_dropped_total", ""),
        0
    );
}
