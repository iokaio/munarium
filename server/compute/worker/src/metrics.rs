// SPDX-License-Identifier: Apache-2.0
use axum::{extract::State, http::StatusCode, routing::get, Router};
use munarium_compute_wire::v1::Failure;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    Arc, Mutex,
};
use tokio::sync::Semaphore;

// Never let arbitrary child-supplied strings become labels or log fields.
// Protocol admission and transport codes originate in the parent.
fn diagnostic(code: &str) -> &str {
    match code {
        ""
        | "busy"
        | "cancelled"
        | "child"
        | "chunk_length"
        | "deadline"
        | "duplicate_columns"
        | "encoding"
        | "engine_fault"
        | "frame_order"
        | "header_mismatch"
        | "incompatible"
        | "invalid_columns"
        | "invalid_reply"
        | "limit"
        | "malformed_csv"
        | "memory"
        | "metadata"
        | "output"
        | "program_bytes"
        | "program_hash_mismatch"
        | "row_count_mismatch"
        | "rows"
        | "short_input"
        | "shutdown"
        | "spawn"
        | "stored_bytes"
        | "table_bytes"
        | "table_too_large"
        | "too_many_rows"
        | "transfer"
        | "work" => code,
        _ => "unknown",
    }
}

#[test]
fn no_unrecognized_diagnostics() {
    let m = Metrics::new(Arc::new(Semaphore::new(2)));
    m.record(Some(&Failure {
        limit: "sensitive_limit".into(),
        ..Failure::new(
            munarium_compute_wire::v1::FailureKind::ProgramFailed,
            "sensitive_reason",
            "sensitive_message",
        )
    }));
    let body = m.render();
    assert!(!body.contains("sensitive"));
    assert!(body.contains("unknown"));
}

pub struct Metrics {
    slots: Arc<Semaphore>,
    refused_connections: AtomicU64,
    tls_ok: AtomicBool,
    quarantined: AtomicU64,
    success: AtomicU64,
    failures: AtomicU64,
    last: Mutex<String>,
    capacity_ok: AtomicBool,
    capacity: Mutex<Option<String>>,
}

impl Metrics {
    pub fn new(slots: Arc<Semaphore>) -> Self {
        Self {
            slots,
            refused_connections: AtomicU64::new(0),
            tls_ok: AtomicBool::new(true),
            quarantined: AtomicU64::new(0),
            success: AtomicU64::new(0),
            failures: AtomicU64::new(0),
            last: Mutex::default(),
            capacity_ok: AtomicBool::new(true),
            capacity: Mutex::default(),
        }
    }
    pub fn tls(&self, ok: bool) {
        if self.tls_ok.swap(ok, Relaxed) != ok {
            tracing::info!(tls_ready = ok, "credentials changed")
        }
    }
    pub fn connection_refused(&self) {
        if self.refused_connections.fetch_add(1, Relaxed) == 0 {
            tracing::warn!("COMPUTE_CONNECTIONS exhausted");
        }
    }
    pub fn shutdown(&self) {
        self.slots.close()
    }
    pub fn quarantine(&self) {
        self.quarantined.fetch_add(1, Relaxed);
        tracing::warn!("run slot withheld until its cleanup is confirmed");
    }
    pub fn recovered(&self) {
        self.quarantined.fetch_sub(1, Relaxed);
        tracing::info!("run slot returned");
    }
    pub fn record(&self, failure: Option<&Failure>) {
        if let Some(f) = failure {
            // Only fixed worker codes and numeric positions. Never format a
            // request, program error message, column name, digest or result.
            let problem = f.kind().as_str_name();
            let limit = diagnostic(&f.limit);
            let reason = diagnostic(&f.reason);
            let line = f.line.unwrap_or(0);
            let column = f.column.unwrap_or(0);
            self.failures.fetch_add(1, Relaxed);
            tracing::info!(problem, limit, reason, line, column, "compute failed");
            if let Ok(mut last) = self.last.lock() {
                *last=format!("compute_last_failure{{problem=\"{problem}\",limit=\"{limit}\",reason=\"{reason}\"}} 1\n");
            }
        } else {
            self.success.fetch_add(1, Relaxed);
            tracing::info!("compute completed");
        }
    }
    pub fn capacity(
        &self,
        healthy: bool,
        room: Option<crate::capacity::Snapshot>,
        peers: usize,
        drain: bool,
    ) {
        self.capacity_ok.store(healthy, Relaxed);
        let mut text = format!(
            "compute_capacity_ready {}\ncompute_control_peers {}\ncompute_draining {}\n",
            u8::from(healthy),
            peers,
            u8::from(drain)
        );
        if let Some(r) = room {
            use std::fmt::Write;
            let _=writeln!(text,"compute_capacity_shrunk {}\ncompute_memory_pressure {}\ncompute_usable_bytes {}\ncompute_reserved_bytes {}\ncompute_usable_millicores {}\ncompute_reserved_millicores {}\ncompute_reserved_runs {}",u8::from(r.shrunk),u8::from(r.pressure),r.usable.bytes,r.reserved.bytes,r.usable.millicores,r.reserved.millicores,r.reserved.runs);
        }
        if let Ok(mut slot) = self.capacity.lock() {
            *slot = Some(text)
        }
    }
    pub fn ready(&self) -> bool {
        self.capacity_ok.load(Relaxed)
            && self.tls_ok.load(Relaxed)
            && self.quarantined.load(Relaxed) == 0
            && !self.slots.is_closed()
    }
    fn render(&self) -> String {
        let room = self
            .capacity
            .lock()
            .ok()
            .and_then(|s| s.clone())
            .unwrap_or_else(|| {
                format!(
                    "compute_slots_available {}\n",
                    self.slots.available_permits()
                )
            });
        format!("{room}compute_connections_refused_total {}\ncompute_slots_quarantined {}\ncompute_success_total {}\ncompute_failures_total {}\ncompute_tls_ready {}\n{}",
            self.refused_connections.load(Relaxed),self.quarantined.load(Relaxed),self.success.load(Relaxed),
            self.failures.load(Relaxed),u8::from(self.tls_ok.load(Relaxed)),self.last.lock().map(|v|v.clone()).unwrap_or_default())
    }
    pub fn routes(self: Arc<Self>) -> Router {
        Router::new()
            .route("/live", get(|| async { StatusCode::OK }))
            .route(
                "/ready",
                get(|State(m): State<Arc<Self>>| async move {
                    if m.ready() {
                        StatusCode::OK
                    } else {
                        StatusCode::SERVICE_UNAVAILABLE
                    }
                }),
            )
            .route(
                "/metrics",
                get(|State(m): State<Arc<Self>>| async move { m.render() }),
            )
            .with_state(self)
    }
}
