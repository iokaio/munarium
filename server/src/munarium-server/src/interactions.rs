// SPDX-License-Identifier: Apache-2.0
//! Interaction capture: every /v1 request/response is recorded,
//! attributed to the caller-asserted uid, for audit and reporting.
//!
//! Records ride a bounded mpsc channel to one writer task so capture never
//! blocks the request path. When the channel is saturated the record is
//! dropped with a warning (audit is best-effort under overload by design —
//! the alternative, backpressuring the data plane on audit writes, is worse).
//! On the memory store records are logged at debug and discarded.

use serde_json::json;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

/// Body capture cap comes from MUNARIUM_INTERACTION_BODY_MAX; bodies above it
/// (or non-JSON bodies) are stored as a {sha256, bytes_len} summary.
pub fn body_json(body: &[u8], cap: usize) -> Option<serde_json::Value> {
    if body.is_empty() {
        return None;
    }
    if body.len() <= cap {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(body) {
            return Some(v);
        }
    }
    Some(json!({
        "sha256": crate::state::request_hash(body),
        "bytes_len": body.len(),
    }))
}

#[derive(Debug)]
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

pub struct InteractionQueue {
    // All handles share the only sender. Taking it closes admission even
    // when the writer is stuck acquiring a database connection.
    sender: Mutex<Option<mpsc::Sender<InteractionRecord>>>,
    pending: Arc<AtomicU64>,
    lifetime: tokio::sync::watch::Sender<()>,
    writer: tokio::task::AbortHandle,
}

impl InteractionQueue {
    fn sender(&self) -> std::sync::MutexGuard<'_, Option<mpsc::Sender<InteractionRecord>>> {
        self.sender.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn max_capacity(&self) -> usize {
        QUEUE_SIZE
    }

    pub fn capacity(&self) -> usize {
        self.sender()
            .as_ref()
            .map_or(QUEUE_SIZE, mpsc::Sender::capacity)
    }

    #[cfg(test)]
    pub fn is_closed(&self) -> bool {
        self.lifetime.is_closed()
    }

    pub async fn closed(&self) {
        self.lifetime.closed().await;
    }

    // Preserve the tenant for the export monitor only on rejection. No
    // tenant cloning or destination accounting under the sender lock.
    fn enqueue(
        &self,
        rec: InteractionRecord,
    ) -> Result<(), (mpsc::error::TrySendError<()>, String)> {
        let sender = self.sender();
        let slot = match sender
            .as_ref()
            .ok_or(mpsc::error::TrySendError::Closed(()))
            .and_then(mpsc::Sender::try_reserve)
        {
            Ok(slot) => slot,
            Err(error) => return Err((error, rec.tenant_id)),
        };
        // Count before publishing, including the row being inserted.
        self.pending.fetch_add(1, Ordering::Relaxed);
        slot.send(rec);
        Ok(())
    }

    pub(crate) async fn flush(&self, metrics: &crate::metrics::Metrics) {
        if self.sender().take().is_none() {
            return;
        }
        if tokio::time::timeout(FLUSH_LIMIT, self.closed())
            .await
            .is_err()
        {
            self.writer.abort();
        }
        let dropped = self.pending.load(Ordering::Relaxed);
        if dropped != 0 {
            metrics.inc_by(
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
}

/// Non-blocking enqueue; drops with a warning (and a counter — dashboards
/// see saturation, log greps are not the only witness) when the writer is
/// saturated.
pub fn record(state: &crate::state::AppState, rec: InteractionRecord) {
    #[cfg(test)]
    TEST_TAP.lock().unwrap_or_else(|p| p.into_inner()).push((
        rec.uid.clone(),
        rec.method.clone(),
        rec.route_template.clone(),
    ));
    if let Err((e, tenant)) = state.interactions_tx.enqueue(rec) {
        state.metrics.export.loss(&tenant, false);
        state
            .metrics
            .inc("munarium_interactions_dropped_total", String::new());
        tracing::warn!(event.name = crate::logging::AUDIT_DROP, error = %e, "interaction record dropped (writer saturated or closed)");
    }
}

// Bound one statement, independently of the total queue capacity. A
// previously accepted larger record travels alone, never split or discarded.
const BATCH_ROWS: usize = 64;
const BATCH_BYTES: usize = 1024 * 1024;

impl InteractionRecord {
    fn bind_bytes(&self, instance_id: &str) -> usize {
        // Sixteen bind lengths, the generated id, status and latency. The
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
pub fn spawn_writer(
    workers: &crate::lifecycle::Workers,
    pool: Option<sqlx::PgPool>,
    metrics: std::sync::Arc<crate::metrics::Metrics>,
    instance_id: String,
) -> InteractionSender {
    let (tx, mut rx) = mpsc::channel::<InteractionRecord>(QUEUE_SIZE);
    let pending = Arc::new(AtomicU64::new(0));
    let outstanding = pending.clone();
    // The only receiver lives exactly as long as the writer, including
    // cancellation on startup failure and unexpected task exit.
    let (lifetime, guard) = tokio::sync::watch::channel(());
    let writer = workers.start(async move {
        let _guard = guard;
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
                tracing::debug!(request_id = %rec.request_id, plane = rec.plane, "interaction (memory store; not persisted)");
                outstanding.fetch_sub(1, Ordering::Relaxed);
                continue;
            };
            rows.push(rec);
            // Drain the ready prefix before taking a connection. Never
            // delay a lone row or wait for a batch to fill.
            if !rx.is_empty() {
                let mut bytes = rows[0].bind_bytes(&instance_id);
                while rows.len() < BATCH_ROWS && bytes < BATCH_BYTES {
                    let Ok(row) = rx.try_recv() else { break };
                    let next = row.bind_bytes(&instance_id);
                    if next > BATCH_BYTES - bytes {
                        deferred = Some(row);
                        break;
                    }
                    bytes += next;
                    rows.push(row);
                }
            }
            let result = insert(pool, &instance_id, &rows).await;
            if rows.len() > 1 && matches!(&result, Err(sqlx::Error::Database(e))
                if e.code().is_some_and(|c| c.starts_with("22") || c.starts_with("23"))) {
                // A data or constraint error rejected the entire statement. Isolate a
                // bad row without replaying a write of uncertain outcome.
                for row in &rows {
                    if let Err(e) = insert(pool, &instance_id, std::slice::from_ref(row)).await {
                        metrics.export.loss(&row.tenant_id, true);
                        metrics.inc("munarium_interactions_insert_failures_total", String::new());
                        if rx.is_closed() {
                            // flush accounts for unconfirmed rows at shutdown.
                            continue;
                        }
                        tracing::warn!(event.name = crate::logging::AUDIT_WRITE, sqlstate = ?e.as_database_error().and_then(|err| err.code()), "interaction insert failed");
                    }
                    outstanding.fetch_sub(1, Ordering::Relaxed);
                }
            } else if let Err(e) = result {
                for row in &rows {
                    metrics.export.loss(&row.tenant_id, true);
                }
                metrics.inc_by("munarium_interactions_insert_failures_total", String::new(), rows.len() as u64);
                if !rx.is_closed() {
                    outstanding.fetch_sub(rows.len() as u64, Ordering::Relaxed);
                    tracing::warn!(event.name = crate::logging::AUDIT_WRITE, sqlstate = ?e.as_database_error().and_then(|err| err.code()), "interaction insert failed");
                }
            } else {
                outstanding.fetch_sub(rows.len() as u64, Ordering::Relaxed);
            }
            rows.clear();
        }
    });
    Arc::new(InteractionQueue {
        sender: Mutex::new(Some(tx)),
        pending,
        lifetime,
        writer,
    })
}

async fn insert(
    pool: &sqlx::PgPool,
    instance_id: &str,
    rows: &[InteractionRecord],
) -> Result<(), sqlx::Error> {
    let mut query = sqlx::QueryBuilder::new(
        "INSERT INTO interactions
           (tenant_id, id, uid, session_id, request_id, plane, method,
            runbook_ref, collection_ids, token_jti, request, response,
            status, latency_ms, instance_id, route_template, application_id, grant_subject)
         SELECT r.*, a.application_id, coalesce(a.grant_subject, a.application_id)
         FROM (",
    );
    query.push_values(rows, |mut b, rec| {
        b.push_bind(&rec.tenant_id)
            .push_bind(format!("int-{}", uuid::Uuid::now_v7().simple()))
            .push_bind(&rec.uid)
            .push_bind(&rec.session_id)
            .push_bind(&rec.request_id)
            .push_bind(rec.plane)
            .push_bind(&rec.method)
            .push_bind(&rec.runbook_ref)
            .push_bind(&rec.collection_ids)
            .push_bind(&rec.token_jti)
            .push_bind(&rec.request)
            .push_bind(&rec.response)
            .push_bind(rec.status)
            .push_bind(rec.latency_ms)
            .push_bind(instance_id)
            .push_bind(&rec.route_template);
    });
    query.push(
        ") AS r(tenant_id, id, uid, session_id, request_id, plane, method,
                runbook_ref, collection_ids, token_jti, request, response,
                status, latency_ms, instance_id, route_template)
         LEFT JOIN access_tokens a
           ON a.tenant_id = r.tenant_id AND a.jti = r.token_jti AND a.uid = r.uid",
    );
    query.build().execute(pool).await?;
    Ok(())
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
        record(&state, rec);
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
    record(&state, invalid);
    record(&state, row(101));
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
    state.interactions_tx.flush(&state.metrics).await;
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_interactions_dropped_total", ""),
        0
    );
}
