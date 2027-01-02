// SPDX-License-Identifier: Apache-2.0
//! Hand-rolled Prometheus text-format metrics (exposition format v0.0.4),
//! served by the ops plane at GET /metrics. Zero new crates by design: the
//! metric set is small and fixed, and the exporter crates pull a dependency
//! graph (metrics-util, quanta, sketches) that buys nothing at this scale —
//! the same trade §9 makes everywhere else. OTel export remains a documented
//! non-goal until a real backend demands it (architecture.md §12).
//!
//! Cardinality rules (load-bearing — a scrape target must stay bounded):
//! - `route` is the axum MatchedPath TEMPLATE (`/v1/versions/{version_id}/facts`),
//!   never the raw path; for gRPC it is the full method path (a bounded set).
//! - NO tenant/uid labels. Per-tenant and per-user analytics belong to the
//!   interactions table and the reports API, which aggregate across replicas
//!   naturally. Process metrics stay per-process and label-bounded.
//! - NO instance label: the scraper assigns `instance` per target, which is
//!   the cluster-correct posture (each replica is its own scrape target).
//!
//! Counters and histograms are recorded through `Metrics` (held in AppState);
//! gauges are polled at render time from live state so there is no sampler
//! task. `render(state)` assembles the whole exposition.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

use munarium_retrieval::build_metrics::{
    ExtractionCacheReason, IndexBuildKind, IndexBuildMetrics, IndexBuildObserver,
    IndexBuildOutcome, IndexBuildPhase, SourceOutcomes,
};

/// The last answer of `check_claim_values`.
pub(crate) static CLAIMS_CHECKED: AtomicBool = AtomicBool::new(false);

/// The parts of the table of claims. 0 until this Server has found them.
pub(crate) static CLAIM_PARTS: AtomicU64 = AtomicU64::new(0);

/// The last answer of `session_ranges::keep`.
pub(crate) static SESSION_RANGES: AtomicBool = AtomicBool::new(false);

/// Histogram buckets in seconds. Fixed for every duration metric: request
/// latencies and provider calls share a range from sub-10ms to the 30s
/// provider timeout.
pub const BUCKETS: [f64; 12] = [
    0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0, 30.0,
];

/// (name, type, help) for every metric this process may emit. Render emits
/// HELP/TYPE only for metrics with at least one series (plus build_info and
/// the polled gauges, which always exist).
const METRICS_META: &[(&str, &str, &str)] = &[
    ("munarium_db_pool_requests_total", "counter", "Explicit database checkouts attempted."),
    ("munarium_db_pool_waits_total", "counter", "Explicit checkouts pending at pool saturation."),
    ("munarium_db_pool_wait_seconds_total", "counter", "Elapsed seconds pending on saturated explicit checkouts."),
    ("munarium_claims_checked", "gauge", "1 while every stored claim is known to be readable, so that fact reads with a limit or a scope read only their part."),
    ("munarium_claim_parts", "gauge", "Parts of the table of claims, that of the claims from before included. 0 while the table is not divided."),
    ("munarium_session_ranges_ready", "gauge", "1 while the turns of sessions are in ranges by time and the range after the present one exists."),
    ("munarium_gate_reads_total", "counter", "Reads of a lineage for the checks of an append, by what was read."),
    ("munarium_admission_requests_total", "counter", "Permit requests at the evidence and inference queues."),
    ("munarium_admission_waits_total", "counter", "Permit requests that had to wait."),
    ("munarium_admission_wait_seconds_total", "counter", "Elapsed seconds waiting for evidence or inference admission."),
    ("munarium_direct_build_memory_wait_seconds_total", "counter", "Elapsed seconds pending direct build memory reservation."),
    ("munarium_cache_entries", "gauge", "Entries held by each observed process cache."),
    ("munarium_cache_bytes", "gauge", "Resident payload bytes where the cache tracks them."),
    ("munarium_download_disk_bytes", "gauge", "Bytes currently reserved for staging original downloads, evidence uploads and Code Mode tables."),
    ("munarium_download_disk_peak_bytes", "gauge", "Highest simultaneous staging disk reservation in bytes since process start."),
    ("munarium_download_disk_refusals_total", "counter", "Staging disk reservations refused since process start."),
    ("munarium_direct_build_memory_bytes", "gauge", "Preparation bytes held by spooled direct builds."),
    ("munarium_direct_build_memory_waits_total", "counter", "Direct build waits for process memory before claiming."),
    ("munarium_direct_build_space_stops_total", "counter", "Direct builds stopped for insufficient staging space."),
    ("munarium_direct_build_space_unknown_total", "counter", "Direct builds continuing after a failed free space reading."),
    ("munarium_certified_answers_total", "counter", "Certified answers reused by question path."),
    ("munarium_audit_memory_bytes", "gauge", "Bytes currently reserved for audit records."),
    ("munarium_audit_memory_peak_bytes", "gauge", "Highest simultaneous reservation for audit records in bytes since process start."),
    ("munarium_audit_memory_refusals_total", "counter", "Requests refused without room for their audit record since process start."),
    ("munarium_request_memory_bytes", "gauge", "Bytes currently reserved in the process large buffer pool."),
    ("munarium_request_memory_peak_bytes", "gauge", "Highest simultaneous reservation in bytes since process start."),
    ("munarium_request_memory_refusals_total", "counter", "Large buffer reservations refused since process start."),
    ("munarium_request_memory_replies_above_total", "counter", "Replies larger than the memory reserved for them since process start."),
    ("munarium_audit_export_delay_seconds", "gauge", "Age of the oldest event in the current audit export batch."),
    ("munarium_audit_export_last_success_seconds", "gauge", "Unix time of the last complete acknowledgment or zero."),
    ("munarium_audit_export_last_write_seconds", "gauge", "Unix time of the last syslog batch written to the TLS connection or zero. Receipt is unknown."),
    ("munarium_audit_export_stored_batches", "gauge", "Pending durable audit batches per configured slot."),
    ("munarium_audit_export_failure", "gauge", "Current audit export failure by bounded class and slot."),
    ("munarium_vocabulary_truncations_total", "counter", "Questions with matching vocabulary terms omitted at the addition limit."),
    ("munarium_log_dropped_lines_total", "counter", "Log lines discarded by the queue or lost on output since process start."),
    ("munarium_limit_refusals_total", "counter", "Refused operations by compiled limit name on this process."),
    ("munarium_limit_notices_total", "counter", "Requests answered outside a limit that a later release refuses, by compiled limit name on this process."),
    (
        "munarium_console_signin_refused_total",
        "counter",
        "Console sign-ins refused before tenant verification, by reason.",
    ),
    (
        "munarium_mcp_requests_total",
        "counter",
        "MCP endpoint requests by JSON-RPC method (bounded set) and outcome.",
    ),
    (
        "munarium_mcp_tool_calls_total",
        "counter",
        "MCP tool calls by tool and outcome (completed, refused, receipt, audit-refused, ...).",
    ),
    (
        "munarium_mcp_admissions_total",
        "counter",
        "Confirmed durable MCP admissions (A6) by tool and form.",
    ),
    (
        "munarium_mcp_audit_refusals_total",
        "counter",
        "MCP tool calls refused because the durable admission was not confirmed, by reason.",
    ),
    (
        "munarium_mcp_dispatches_total",
        "counter",
        "MCP tool handlers started after a confirmed admission, by tool.",
    ),
    (
        "munarium_mcp_generation_excess_tokens_total",
        "counter",
        "Provider-reported MCP tokens settled above their reservation estimates.",
    ),
    (
        "munarium_mcp_whole_table_totals_total",
        "counter",
        "Requests for the exact whole-table read totals on the console, by outcome (completed, busy, no-connection, timeout, abandoned, failed).",
    ),
    (
        "munarium_replica_events_total",
        "counter",
        "Physical standby reads, fallbacks and routing state changes by event.",
    ),
    (
        "munarium_build_info",
        "gauge",
        "Build metadata; value is always 1.",
    ),
    (
        "munarium_process_info",
        "gauge",
        "Names this process with a value that is new after each start; value is always 1.",
    ),
    (
        "munarium_http_requests_total",
        "counter",
        "Requests served, by plane, route template, method, and status class.",
    ),
    (
        "munarium_http_request_duration_seconds",
        "histogram",
        "Request latency by plane and route template.",
    ),
    (
        "munarium_db_pool_connections",
        "gauge",
        "Open connections in the sqlx pool (postgres store only).",
    ),
    (
        "munarium_db_pool_idle",
        "gauge",
        "Idle connections in the sqlx pool (postgres store only).",
    ),
    // Replica, pool and queue diagnostics (SCALE-3, scale_diagnostics.rs).
    (
        "munarium_db_pool_max_connections",
        "gauge",
        "Configured MUNARIUM_DB_MAX_CONNS for the sqlx pool (postgres store only).",
    ),
    (
        "munarium_replica_count",
        "gauge",
        "Configured MUNARIUM_REPLICA_COUNT. Compare with the number of live scrape targets.",
    ),
    (
        "munarium_evidence_delete_retries",
        "gauge",
        "Manual evidence deletions refused during an original store move that still need a retry. Absent when the count is unavailable.",
    ),
    (
        "munarium_index_build_queue_up",
        "gauge",
        "1 when this scrape read the durable build-job backlog, 0 when the read failed (the backlog series are then absent). Postgres store only.",
    ),
    (
        "munarium_index_build_jobs",
        "gauge",
        "Open durable build jobs across all tenants, by state (pending|running). Every replica reports the same shared queue.",
    ),
    (
        "munarium_index_build_oldest_pending_seconds",
        "gauge",
        "Age of the oldest pending durable build job across all tenants; 0 when none is pending.",
    ),
    (
        "munarium_index_artifacts_waiting",
        "gauge",
        "Index artifacts that nothing uses any more and whose files wait for the end of the recovery window.",
    ),
    (
        "munarium_index_artifacts_waiting_bytes",
        "gauge",
        "Bytes of the index artifacts whose files wait for their removal.",
    ),
    (
        "munarium_index_artifacts_removed_total",
        "counter",
        "Index artifacts whose files this replica removed after the recovery window.",
    ),
    (
        "munarium_index_artifact_removal_failures_total",
        "counter",
        "Index artifacts whose files this replica could not remove. Each one is tried again.",
    ),
    (
        "munarium_audit_retention_retries_total","counter","Audit maintenance passes deferred after errors, including lock timeouts.",
    ),
    (
        "munarium_audit_oldest_overdue_range_end_timestamp_seconds","gauge","Unix end time of oldest overdue audit range including holds, zero if none.",
    ),
    (
        "munarium_audit_ranges_low",
        "gauge",
        "One when this replica last confirmed less than two days of remaining PostgreSQL audit ranges.",
    ),
    (
        "munarium_interactions_queue_depth",
        "gauge",
        "Interaction records waiting in the bounded writer channel.",
    ),
    (
        "munarium_audit_refusals_total",
        "counter",
        "Requests refused before dispatch by audit memory or writer availability, by reason.",
    ),
    (
        "munarium_interactions_dropped_total",
        "counter",
        "Interaction records rejected by the writer queue or unconfirmed at shutdown.",
    ),
    (
        "munarium_interactions_insert_failures_total",
        "counter",
        "Interaction rows that failed to insert (write error, not saturation).",
    ),
    (
        "munarium_provider_calls_total",
        "counter",
        "Provider invocations by provider, model, kind (complete|embed), and outcome.",
    ),
    (
        "munarium_provider_call_duration_seconds",
        "histogram",
        "Provider invocation latency by provider and kind.",
    ),
    (
        "munarium_provider_tokens_total",
        "counter",
        "Completion tokens by provider, model, and direction (input|output).",
    ),
    (
        "munarium_runbook_step_transitions_total",
        "counter",
        "Runbook step state transitions, by resulting state.",
    ),
    (
        "munarium_load_shed_total",
        "counter",
        "Requests refused 503 overloaded by the concurrency-limit load shed.",
    ),
    // Admission by work class (R7/B3, admission.rs). Labelled by plane,
    // class (ordinary|control|heavy) and slot or pool only: the classes are a
    // fixed allowlist, so the series set is bounded, and no tenant label.
    (
        "munarium_admission_total",
        "counter",
        "Requests admitted, by plane, work class (ordinary|control|heavy) and slot (ordinary|reserve).",
    ),
    (
        "munarium_admission_shed_total",
        "counter",
        "Requests shed 503 overloaded, by plane and work class; each is also counted in munarium_load_shed_total.",
    ),
    (
        "munarium_admission_slots",
        "gauge",
        "Configured admission capacity per plane and pool (ordinary|reserve|heavy); reserve and heavy appear only when enabled.",
    ),
    (
        "munarium_admission_slots_in_use",
        "gauge",
        "Admission slots held now, per plane and pool (ordinary|reserve|heavy).",
    ),
    // Derived-index builds. Labelled by mode and outcome
    // only: a tenant, collection, version or artifact label here would
    // multiply cardinality by the corpus count and publish the tenant list to
    // anyone who can scrape.
    (
        "munarium_index_build_total",
        "counter",
        "Derived-index builds, by mode (mirror|direct) and outcome          (published|converged|already_built|deferred|failed).",
    ),
    (
        "munarium_index_build_chunks_total",
        "counter",
        "Chunks sealed into derived-index artifacts, by mode and outcome.",
    ),
    (
        "munarium_index_build_bytes_total",
        "counter",
        "Component bytes sealed into derived-index artifacts, by mode and outcome.",
    ),
    (
        "munarium_index_build_duration_seconds",
        "histogram",
        "Derived-index build time by mode and phase (export|seal|publish|total).",
    ),
    (
        "munarium_pg_index_build_total",
        "counter",
        "Observed PostgreSQL index build attempts by kind and outcome.",
    ),
    (
        "munarium_pg_extraction_cache_total",
        "counter",
        "Governed extraction cache activity by reason.",
    ),
    (
        "munarium_pg_index_build_duration_seconds",
        "histogram",
        "PostgreSQL index build wall time by kind, outcome and exclusive phase, plus total.",
    ),
    (
        "munarium_pg_index_build_sources_total",
        "counter",
        "Intended and reconciled source counts by index build kind, build outcome and source outcome.",
    ),
    (
        "munarium_pg_index_build_source_bytes_total",
        "counter",
        "Source bytes read by index build kind and outcome, including unsuccessful attempts.",
    ),
    (
        "munarium_pg_index_build_goodput_chunks_total",
        "counter",
        "Chunks committed by complete, newly built PostgreSQL indexes, by kind.",
    ),
    // ClearView ART1/ART2: a build whose result was a fleet-blocked pin.
    // Labelled by damage mode and action only; the ids go to the log.
    (
        "munarium_artifact_publication_blocked_total",
        "counter",
        "Builds whose result was a fleet-blocked artifact, by damage mode (observe|enforce) and action (refused|published).",
    ),
];

struct Histogram {
    buckets: [AtomicU64; BUCKETS.len()],
    sum_micros: AtomicU64,
    count: AtomicU64,
}

impl Histogram {
    fn new() -> Self {
        Self {
            buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            sum_micros: AtomicU64::new(0),
            count: AtomicU64::new(0),
        }
    }

    fn observe(&self, seconds: f64) {
        for (i, upper) in BUCKETS.iter().enumerate() {
            if seconds <= *upper {
                self.buckets[i].fetch_add(1, Ordering::Relaxed);
            }
        }
        self.sum_micros
            .fetch_add((seconds * 1e6).max(0.0) as u64, Ordering::Relaxed);
        self.count.fetch_add(1, Ordering::Relaxed);
    }
}

/// Series key: metric name + rendered label pairs (sorted at call sites by
/// construction — every call site passes labels in one fixed order).
type Key = (&'static str, String);

#[derive(Default)]
pub struct Metrics {
    pub(crate) audit_retries: AtomicU64,
    pub(crate) audit_overdue: AtomicU64,
    pub(crate) audit_horizon: AtomicU64,
    pub(crate) removals: crate::index_removal::Counts,
    pub(crate) export: crate::audit_export::Monitor,
    counters: RwLock<HashMap<Key, Arc<AtomicU64>>>,
    histograms: RwLock<HashMap<Key, Arc<Histogram>>>,
    index_build_enabled: bool,
}

/// Escape a label value per the exposition format: backslash, double quote,
/// and newline.
pub fn escape_label(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for c in v.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(c),
        }
    }
    out
}

/// Render one label set from (name, value) pairs — values get escaped.
pub fn labels(pairs: &[(&str, &str)]) -> String {
    let mut out = String::new();
    for (i, (k, v)) in pairs.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push_str(k);
        out.push_str("=\"");
        out.push_str(&escape_label(v));
        out.push('"');
    }
    out
}

// The metric maps are append-only: every write is one
// `entry().or_insert_with()` plus an atomic add or `Histogram::observe`, none of
// which can unwind part-way. A poisoned guard (a panic elsewhere while a write
// guard was held) is therefore recovered instead of turning every later
// request into a panic. The unpoisoned path is the same `Ok` branch `expect`
// took, so the per-request hot path is unchanged (P15/R32).
fn read<T>(lock: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(PoisonError::into_inner)
}

fn write<T>(lock: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    lock.write().unwrap_or_else(PoisonError::into_inner)
}

impl Metrics {
    const INDEX_BUILD_SETTING: &str = "MUNARIUM_PG_INDEX_BUILD_METRICS";

    pub(crate) fn from_env() -> Result<Self, String> {
        let value = match std::env::var(Self::INDEX_BUILD_SETTING) {
            Ok(value) => Some(value),
            Err(std::env::VarError::NotPresent) => None,
            Err(std::env::VarError::NotUnicode(_)) => {
                return Err(format!(
                    "{} must be true or false",
                    Self::INDEX_BUILD_SETTING
                ));
            }
        };
        Self::from_lookup(|_| value)
    }

    pub(crate) fn from_lookup(lookup: impl FnOnce(&str) -> Option<String>) -> Result<Self, String> {
        let index_build_enabled = match lookup(Self::INDEX_BUILD_SETTING).as_deref() {
            None | Some("false") => false,
            Some("true") => true,
            Some(_) => {
                return Err(format!(
                    "{} must be true or false",
                    Self::INDEX_BUILD_SETTING
                ))
            }
        };
        Ok(Self {
            index_build_enabled,
            ..Self::default()
        })
    }

    pub(crate) fn index_build_enabled(&self) -> bool {
        self.index_build_enabled
    }

    /// The sum of a counter's series whose label text contains `needle`
    /// (empty matches every series). Read by the console's replica-scoped
    /// health page; the sum covers every tenant this replica serves.
    pub fn counter_sum(&self, metric: &str, needle: &str) -> u64 {
        read(&self.counters)
            .iter()
            .filter(|((m, l), _)| *m == metric && l.contains(needle))
            .map(|(_, c)| c.load(Ordering::Relaxed))
            .sum()
    }

    pub fn inc(&self, metric: &'static str, labels: String) {
        self.inc_by(metric, labels, 1);
    }

    pub fn inc_by(&self, metric: &'static str, labels: String, n: u64) {
        // Read-lock fast path; write lock only on first sight of a series.
        {
            let map = read(&self.counters);
            if let Some(c) = map.get(&(metric, labels.clone())) {
                c.fetch_add(n, Ordering::Relaxed);
                return;
            }
        }
        let mut map = write(&self.counters);
        map.entry((metric, labels))
            .or_insert_with(|| Arc::new(AtomicU64::new(0)))
            .fetch_add(n, Ordering::Relaxed);
    }

    pub fn observe(&self, metric: &'static str, labels: String, seconds: f64) {
        {
            let map = read(&self.histograms);
            if let Some(h) = map.get(&(metric, labels.clone())) {
                h.observe(seconds);
                return;
            }
        }
        let mut map = write(&self.histograms);
        map.entry((metric, labels))
            .or_insert_with(|| Arc::new(Histogram::new()))
            .observe(seconds);
    }

    /// Deterministic render of the recorded counters and histograms: series
    /// sorted by (metric, labels) so scrapes and tests see a stable order.
    fn render_recorded(&self, out: &mut String, emitted_help: &mut Vec<&'static str>) {
        let counters: Vec<(Key, u64)> = {
            let map = read(&self.counters);
            let mut v: Vec<_> = map
                .iter()
                .map(|(k, c)| (k.clone(), c.load(Ordering::Relaxed)))
                .collect();
            v.sort();
            v
        };
        for ((metric, labels), value) in counters {
            help_type_once(out, metric, emitted_help);
            if labels.is_empty() {
                out.push_str(&format!("{metric} {value}\n"));
            } else {
                out.push_str(&format!("{metric}{{{labels}}} {value}\n"));
            }
        }

        let histos: Vec<(Key, Arc<Histogram>)> = {
            let map = read(&self.histograms);
            let mut v: Vec<_> = map.iter().map(|(k, h)| (k.clone(), h.clone())).collect();
            v.sort_by(|a, b| a.0.cmp(&b.0));
            v
        };
        for ((metric, labels), h) in histos {
            help_type_once(out, metric, emitted_help);
            let sep = if labels.is_empty() { "" } else { "," };
            for (i, upper) in BUCKETS.iter().enumerate() {
                let n = h.buckets[i].load(Ordering::Relaxed);
                out.push_str(&format!(
                    "{metric}_bucket{{{labels}{sep}le=\"{upper}\"}} {n}\n"
                ));
            }
            let count = h.count.load(Ordering::Relaxed);
            out.push_str(&format!(
                "{metric}_bucket{{{labels}{sep}le=\"+Inf\"}} {count}\n"
            ));
            let sum = h.sum_micros.load(Ordering::Relaxed) as f64 / 1e6;
            if labels.is_empty() {
                out.push_str(&format!("{metric}_sum {sum}\n"));
                out.push_str(&format!("{metric}_count {count}\n"));
            } else {
                out.push_str(&format!("{metric}_sum{{{labels}}} {sum}\n"));
                out.push_str(&format!("{metric}_count{{{labels}}} {count}\n"));
            }
        }
    }
}

impl IndexBuildObserver for Metrics {
    fn extraction_cache(&self, reason: ExtractionCacheReason) {
        self.inc(
            "munarium_pg_extraction_cache_total",
            labels(&[("reason", reason.as_str())]),
        );
    }

    fn index_build_finished(&self, report: &IndexBuildMetrics) {
        let kind = match report.kind {
            IndexBuildKind::Collection => "collection",
            IndexBuildKind::Shape => "shape",
            IndexBuildKind::Direct => "direct",
            IndexBuildKind::DirectSpool => "direct_spool",
            IndexBuildKind::Semantic => "semantic",
        };
        let outcome = match report.outcome {
            IndexBuildOutcome::Completed => "completed",
            IndexBuildOutcome::AlreadyBuilt => "already_built",
            IndexBuildOutcome::Partial => "partial",
            IndexBuildOutcome::Deferred => "deferred",
            IndexBuildOutcome::Failed => "failed",
            IndexBuildOutcome::Cancelled => "cancelled",
        };
        let base = [("kind", kind), ("outcome", outcome)];
        self.inc("munarium_pg_index_build_total", labels(&base));
        if report.source_bytes > 0 {
            self.inc_by(
                "munarium_pg_index_build_source_bytes_total",
                labels(&base),
                report.source_bytes,
            );
        }
        if report.outcome == IndexBuildOutcome::Completed && report.committed_chunks > 0 {
            self.inc_by(
                "munarium_pg_index_build_goodput_chunks_total",
                labels(&[("kind", kind)]),
                report.committed_chunks,
            );
        }

        let SourceOutcomes {
            intended,
            indexed,
            cache_hit,
            reused,
            empty,
            failed,
            deferred,
            cancelled,
            uncommitted,
            not_attempted,
        } = report.sources;
        for (source_outcome, count) in [
            ("intended", intended),
            ("indexed", indexed),
            ("cache_hit", cache_hit),
            ("reused", reused),
            ("empty", empty),
            ("failed", failed),
            ("deferred", deferred),
            ("cancelled", cancelled),
            ("uncommitted", uncommitted),
            ("not_attempted", not_attempted),
        ] {
            if count > 0 {
                self.inc_by(
                    "munarium_pg_index_build_sources_total",
                    labels(&[base[0], base[1], ("source_outcome", source_outcome)]),
                    count,
                );
            }
        }

        let phases = report.phase_durations().map(|(phase, elapsed)| {
            let phase = match phase {
                IndexBuildPhase::Plan => "plan",
                IndexBuildPhase::Fetch => "fetch",
                IndexBuildPhase::Extract => "extract",
                IndexBuildPhase::Prepare => "prepare",
                IndexBuildPhase::Write => "write",
                IndexBuildPhase::Commit => "commit",
                IndexBuildPhase::Maintenance => "maintenance",
                IndexBuildPhase::Finish => "finish",
                IndexBuildPhase::Cache => "cache",
                IndexBuildPhase::Verify => "verify",
                IndexBuildPhase::Stage => "stage",
                IndexBuildPhase::SpoolSync => "spool_sync",
                IndexBuildPhase::Seal => "seal",
                IndexBuildPhase::Publish => "publish",
                IndexBuildPhase::Embed => "embed",
            };
            (phase, elapsed)
        });
        for (phase, elapsed) in phases.chain([("total", report.total)]) {
            self.observe(
                "munarium_pg_index_build_duration_seconds",
                labels(&[base[0], base[1], ("phase", phase)]),
                elapsed.as_secs_f64(),
            );
        }
        tracing::debug!(?report, "PostgreSQL index build measured");
    }
}

fn help_type_once(out: &mut String, metric: &'static str, emitted: &mut Vec<&'static str>) {
    if emitted.contains(&metric) {
        return;
    }
    emitted.push(metric);
    if let Some((name, kind, help)) = METRICS_META.iter().find(|(n, _, _)| *n == metric) {
        out.push_str(&format!("# HELP {name} {help}\n# TYPE {name} {kind}\n"));
    }
}

/// Map an HTTP status code to its class label.
pub fn status_class(status: u16) -> &'static str {
    match status / 100 {
        1 => "1xx",
        2 => "2xx",
        3 => "3xx",
        4 => "4xx",
        5 => "5xx",
        _ => "other",
    }
}

/// The full exposition with no asynchronously read samples. The ops plane
/// uses [`render_with`].
#[cfg(test)]
pub fn render(state: &crate::state::AppState) -> String {
    render_with(state, &[])
}

/// [`render`] plus `extra` samples read asynchronously by the caller (the
/// ops plane's build-queue read). Samples of one metric must be adjacent.
pub fn render_with(
    state: &crate::state::AppState,
    extra: &[crate::scale_diagnostics::Sample],
) -> String {
    let mut out = String::with_capacity(4096);
    #[cfg(feature = "code-mode")]
    crate::mcp_compute::queue_metrics::render(state, &mut out);
    let mut emitted: Vec<&'static str> = Vec::new();

    if let Some(reads) = state.replica_reads() {
        help_type_once(&mut out, "munarium_replica_events_total", &mut emitted);
        for (event, count) in reads.counters() {
            out.push_str(&format!(
                "munarium_replica_events_total{{event=\"{event}\"}} {count}\n"
            ));
        }
    }

    help_type_once(&mut out, "munarium_build_info", &mut emitted);
    out.push_str(&format!(
        "munarium_build_info{{version=\"{}\"}} 1\n",
        env!("CARGO_PKG_VERSION")
    ));

    static PROCESS: std::sync::LazyLock<uuid::Uuid> = std::sync::LazyLock::new(uuid::Uuid::now_v7);
    help_type_once(&mut out, "munarium_process_info", &mut emitted);
    out.push_str(&format!(
        "munarium_process_info{{process=\"{}\"}} 1\n",
        PROCESS.simple()
    ));

    help_type_once(&mut out, "munarium_log_dropped_lines_total", &mut emitted);
    out.push_str(&format!(
        "munarium_log_dropped_lines_total {}\n",
        crate::logging::output::dropped()
    ));

    help_type_once(&mut out, "munarium_limit_refusals_total", &mut emitted);
    for limit in munarium_limits::Limit::ALL {
        out.push_str(&format!(
            "munarium_limit_refusals_total{{limit=\"{}\"}} {}\n",
            limit.definition().name,
            limit.refusals()
        ));
    }

    help_type_once(&mut out, "munarium_limit_notices_total", &mut emitted);
    for limit in munarium_limits::Limit::ALL {
        if limit.out_of_range().refused_from().is_some() {
            out.push_str(&format!(
                "munarium_limit_notices_total{{limit=\"{}\"}} {}\n",
                limit.definition().name,
                limit.notices()
            ));
        }
    }

    help_type_once(&mut out, "munarium_gate_reads_total", &mut emitted);
    for (read, count) in &crate::service::GATE_READS {
        out.push_str(&format!(
            "munarium_gate_reads_total{{read=\"{read}\"}} {}\n",
            count.load(Ordering::Relaxed)
        ));
    }

    if let Some(pool) = state.pg_pool() {
        help_type_once(&mut out, "munarium_claims_checked", &mut emitted);
        out.push_str(&format!(
            "munarium_claims_checked {}\n",
            u8::from(CLAIMS_CHECKED.load(Ordering::Relaxed))
        ));
        help_type_once(&mut out, "munarium_claim_parts", &mut emitted);
        out.push_str(&format!(
            "munarium_claim_parts {}\n",
            CLAIM_PARTS.load(Ordering::Relaxed)
        ));
        help_type_once(&mut out, "munarium_session_ranges_ready", &mut emitted);
        out.push_str(&format!(
            "munarium_session_ranges_ready {}\n",
            u8::from(SESSION_RANGES.load(Ordering::Relaxed))
        ));
        help_type_once(&mut out, "munarium_db_pool_connections", &mut emitted);
        out.push_str(&format!("munarium_db_pool_connections {}\n", pool.size()));
        help_type_once(&mut out, "munarium_db_pool_idle", &mut emitted);
        out.push_str(&format!("munarium_db_pool_idle {}\n", pool.num_idle()));
        help_type_once(&mut out, "munarium_db_pool_max_connections", &mut emitted);
        out.push_str(&format!(
            "munarium_db_pool_max_connections {}\n",
            state.config.db_max_conns
        ));
    }

    render_waits_and_caches(state, &mut out, &mut emitted);

    help_type_once(&mut out, "munarium_replica_count", &mut emitted);
    out.push_str(&format!(
        "munarium_replica_count {}\n",
        state.config.replica_count
    ));

    for (metric, labels, value) in extra.iter().chain(state.metrics.export.samples().iter()) {
        help_type_once(&mut out, metric, &mut emitted);
        if labels.is_empty() {
            out.push_str(&format!("{metric} {value}\n"));
        } else {
            out.push_str(&format!("{metric}{{{labels}}} {value}\n"));
        }
    }

    if state.pg_pool().is_some() {
        for (key, value) in [
            (
                "munarium_audit_retention_retries_total",
                &state.metrics.audit_retries,
            ),
            (
                "munarium_audit_oldest_overdue_range_end_timestamp_seconds",
                &state.metrics.audit_overdue,
            ),
            (
                "munarium_index_artifacts_waiting",
                &state.metrics.removals.waiting,
            ),
            (
                "munarium_index_artifacts_waiting_bytes",
                &state.metrics.removals.waiting_bytes,
            ),
            (
                "munarium_index_artifacts_removed_total",
                &state.metrics.removals.removed,
            ),
            (
                "munarium_index_artifact_removal_failures_total",
                &state.metrics.removals.failed,
            ),
        ] {
            help_type_once(&mut out, key, &mut emitted);
            out.push_str(&format!("{key} {}\n", value.load(Ordering::Relaxed)));
        }
        help_type_once(&mut out, "munarium_audit_ranges_low", &mut emitted);
        let low = u8::from(crate::interactions::ranges::short(&state.metrics));
        out.push_str(&format!("munarium_audit_ranges_low {low}\n"));
    }
    let tx = &state.interactions_tx;
    let depth = tx.max_capacity().saturating_sub(tx.capacity());
    help_type_once(&mut out, "munarium_interactions_queue_depth", &mut emitted);
    out.push_str(&format!("munarium_interactions_queue_depth {depth}\n"));

    // Admission capacity and use per plane and pool (R7/B3), polled live.
    let usage: Vec<(&str, &str, usize, usize)> = [&state.admission.rest, &state.admission.grpc]
        .into_iter()
        .flat_map(|plane| {
            plane
                .usage()
                .into_iter()
                .map(move |(pool, capacity, in_use)| (plane.plane, pool, capacity, in_use))
        })
        .collect();
    help_type_once(&mut out, "munarium_admission_slots", &mut emitted);
    for (plane, pool, capacity, _) in &usage {
        let l = labels(&[("plane", plane), ("pool", pool)]);
        out.push_str(&format!("munarium_admission_slots{{{l}}} {capacity}\n"));
    }
    help_type_once(&mut out, "munarium_admission_slots_in_use", &mut emitted);
    for (plane, pool, _, in_use) in &usage {
        let l = labels(&[("plane", plane), ("pool", pool)]);
        out.push_str(&format!(
            "munarium_admission_slots_in_use{{{l}}} {in_use}\n"
        ));
    }

    for (name, counter) in [
        ("munarium_download_disk_bytes", &state.download_disk.current),
        (
            "munarium_download_disk_peak_bytes",
            &state.download_disk.peak,
        ),
        (
            "munarium_download_disk_refusals_total",
            &state.download_disk.refusals,
        ),
        (
            "munarium_direct_build_memory_bytes",
            &state.memory.build_bytes,
        ),
        ("munarium_audit_memory_bytes", &state.audit_memory.current),
        ("munarium_audit_memory_peak_bytes", &state.audit_memory.peak),
        (
            "munarium_audit_memory_refusals_total",
            &state.audit_memory.refusals,
        ),
        ("munarium_request_memory_bytes", &state.memory.current),
        ("munarium_request_memory_peak_bytes", &state.memory.peak),
        (
            "munarium_request_memory_refusals_total",
            &state.memory.refusals,
        ),
        (
            "munarium_request_memory_replies_above_total",
            &state.memory.above,
        ),
    ] {
        help_type_once(&mut out, name, &mut emitted);
        out.push_str(&format!(
            "{name} {}\n",
            counter.load(std::sync::atomic::Ordering::Relaxed)
        ));
    }
    state.metrics.render_recorded(&mut out, &mut emitted);
    out
}

fn render_waits_and_caches(
    state: &crate::state::AppState,
    out: &mut String,
    emitted: &mut Vec<&'static str>,
) {
    use crate::waits::{DATABASE, EVIDENCE, INFERENCE};
    let seconds = |ns: u64| ns as f64 / 1_000_000_000.0;
    if state.pg_pool().is_some() {
        let (requests, waits, elapsed) = DATABASE.sample();
        for (name, value) in [
            ("munarium_db_pool_requests_total", requests.to_string()),
            ("munarium_db_pool_waits_total", waits.to_string()),
            (
                "munarium_db_pool_wait_seconds_total",
                seconds(elapsed).to_string(),
            ),
        ] {
            help_type_once(out, name, emitted);
            out.push_str(&format!("{name} {value}\n"));
        }
    }
    let (e_requests, e_waits, e_ns) = EVIDENCE.sample();
    let (i_requests, i_waits, i_ns) = INFERENCE.sample();
    for (name, evidence, inference) in [
        (
            "munarium_admission_requests_total",
            e_requests.to_string(),
            i_requests.to_string(),
        ),
        (
            "munarium_admission_waits_total",
            e_waits.to_string(),
            i_waits.to_string(),
        ),
        (
            "munarium_admission_wait_seconds_total",
            seconds(e_ns).to_string(),
            seconds(i_ns).to_string(),
        ),
    ] {
        help_type_once(out, name, emitted);
        out.push_str(&format!("{name}{{queue=\"evidence\"}} {evidence}\n"));
        out.push_str(&format!("{name}{{queue=\"inference\"}} {inference}\n"));
    }
    let memory = "munarium_direct_build_memory_wait_seconds_total";
    help_type_once(out, memory, emitted);
    out.push_str(&format!(
        "{memory} {}\n",
        seconds(state.memory.build_wait_ns.load(Ordering::Relaxed))
    ));

    let (rows, bytes) = state.evidence_tables.occupancy();
    let embeddings = state.providers.cached_embeddings();
    let validations = state.shapes.cached();
    let parts = state.datastore_parts();
    let l1 = parts.map(|p| p.cache.occupancy());
    let entries = "munarium_cache_entries";
    help_type_once(out, entries, emitted);
    for (cache, count) in [
        ("embedding", Some(embeddings.0)),
        ("evidence", Some(rows)),
        ("l0", parts.map(|p| p.l0.len())),
        ("l1", l1.map(|(count, _)| count)),
        ("validation", Some(validations.0)),
    ] {
        if let Some(value) = count {
            out.push_str(&format!("{entries}{{cache=\"{cache}\"}} {value}\n"));
        }
    }
    let size = "munarium_cache_bytes";
    help_type_once(out, size, emitted);
    for (cache, bytes) in [
        ("embedding", embeddings.1),
        ("evidence", bytes),
        ("validation", validations.1),
    ] {
        out.push_str(&format!("{size}{{cache=\"{cache}\"}} {bytes}\n"));
    }
    if let Some(parts) = parts {
        let open = parts.l0.resident_bytes();
        out.push_str(&format!("{size}{{cache=\"l0\"}} {open}\n"));
    }
    if let Some((_, value)) = l1 {
        out.push_str(&format!("{size}{{cache=\"l1\"}} {value}\n"));
    }
}

#[cfg(test)]
pub(crate) const INDEX_BUILD_OVERHEAD_PAIRS: usize = 20;

#[cfg(test)]
pub(crate) fn report_index_build_overhead(kind: &str, pairs: &[[f64; 2]]) -> bool {
    fn median(mut values: Vec<f64>) -> f64 {
        values.sort_by(f64::total_cmp);
        let mid = values.len() / 2;
        (values[mid - 1] + values[mid]) / 2.0
    }
    assert_eq!(pairs.len(), INDEX_BUILD_OVERHEAD_PAIRS);
    let off = median(pairs.iter().map(|pair| pair[0]).collect());
    let on = median(pairs.iter().map(|pair| pair[1]).collect());
    let overhead = median(pairs.iter().map(|[off, on]| on - off).collect());
    let limit = f64::max(1.0, 0.05 * off);
    println!(
        "{kind}: {} pairs, off {off:.3} ms, on {on:.3} ms, paired overhead {overhead:+.3} ms (limit {limit:.3} ms)",
        pairs.len()
    );
    overhead <= limit
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::datastore_builds::MetricsObserver;
    use munarium_retrieval::build_metrics::BuildObserver;
    use std::time::Duration;

    const INDEX_BUILD_KINDS: [(IndexBuildKind, &str, &[&str]); 5] = [
        (IndexBuildKind::Collection, "collection", &[]),
        (IndexBuildKind::Shape, "shape", &[]),
        (
            IndexBuildKind::Direct,
            "direct",
            &["cache", "verify", "stage", "seal", "publish"],
        ),
        (
            IndexBuildKind::DirectSpool,
            "direct_spool",
            &["cache", "verify", "stage", "spool_sync", "seal", "publish"],
        ),
        (
            IndexBuildKind::Semantic,
            "semantic",
            &[
                "cache",
                "verify",
                "stage",
                "spool_sync",
                "seal",
                "publish",
                "embed",
            ],
        ),
    ];
    const BASE_PHASES: [&str; 8] = [
        "plan",
        "fetch",
        "extract",
        "prepare",
        "write",
        "commit",
        "maintenance",
        "finish",
    ];

    fn sample_index_build_report(
        kind: IndexBuildKind,
        outcome: IndexBuildOutcome,
    ) -> IndexBuildMetrics {
        use IndexBuildOutcome::*;

        let sources = match (kind, outcome) {
            (IndexBuildKind::Shape, Cancelled) => SourceOutcomes {
                intended: 2,
                cancelled: 1,
                uncommitted: 1,
                ..Default::default()
            },
            (IndexBuildKind::Collection, Failed) => SourceOutcomes {
                intended: 2,
                failed: 1,
                not_attempted: 1,
                ..Default::default()
            },
            (
                IndexBuildKind::Direct | IndexBuildKind::DirectSpool | IndexBuildKind::Semantic,
                Completed,
            ) => SourceOutcomes {
                intended: 2,
                indexed: 1,
                cache_hit: 1,
                ..Default::default()
            },
            (_, AlreadyBuilt) => SourceOutcomes {
                intended: 2,
                reused: 2,
                ..Default::default()
            },
            (_, Partial) => SourceOutcomes {
                intended: 2,
                indexed: 1,
                empty: 1,
                ..Default::default()
            },
            (_, Deferred) => SourceOutcomes {
                intended: 2,
                indexed: 1,
                deferred: 1,
                ..Default::default()
            },
            // Failure and cancellation can happen after the chunks commit.
            (_, Completed | Failed | Cancelled) => SourceOutcomes {
                intended: 2,
                indexed: 2,
                ..Default::default()
            },
        };
        let phases = [Duration::from_millis(10); IndexBuildPhase::ALL.len()];
        let mut report = IndexBuildMetrics {
            kind,
            outcome,
            sources,
            source_bytes: if outcome == AlreadyBuilt { 0 } else { 20 },
            committed_chunks: if sources.indexed > 0 { 3 } else { 0 },
            phases,
            total: Duration::ZERO,
        };
        report.total = report.phase_durations().map(|(_, duration)| duration).sum();
        report
    }

    fn sampled_index_build_metrics() -> Metrics {
        let metrics = Metrics::default();
        for (kind, _, _) in INDEX_BUILD_KINDS {
            for outcome in [
                IndexBuildOutcome::Completed,
                IndexBuildOutcome::AlreadyBuilt,
                IndexBuildOutcome::Partial,
                IndexBuildOutcome::Deferred,
                IndexBuildOutcome::Failed,
                IndexBuildOutcome::Cancelled,
            ] {
                metrics.index_build_finished(&sample_index_build_report(kind, outcome));
            }
        }
        metrics
    }

    #[test]
    fn pg_index_build_metrics_switch_accepts_only_true_false_or_unset() {
        for (value, expected) in [(None, false), (Some("false"), false), (Some("true"), true)] {
            let metrics = Metrics::from_lookup(|key| {
                assert_eq!(key, "MUNARIUM_PG_INDEX_BUILD_METRICS");
                value.map(str::to_owned)
            })
            .unwrap();
            assert_eq!(metrics.index_build_enabled(), expected);
        }
        for value in ["", "1", "yes", "TRUE"] {
            let error = Metrics::from_lookup(|_| Some(value.to_owned()))
                .err()
                .unwrap();
            assert_eq!(
                error,
                "MUNARIUM_PG_INDEX_BUILD_METRICS must be true or false"
            );
        }
    }

    #[test]
    fn pg_index_build_metrics_observer_drops_disabled_observations() {
        let report = sample_index_build_report(IndexBuildKind::Shape, IndexBuildOutcome::Completed);
        for value in [None, Some("false"), Some("true")] {
            let metrics = Arc::new(Metrics::from_lookup(|_| value.map(str::to_owned)).unwrap());
            MetricsObserver::new(metrics.clone()).index_build_finished(&report);
            let mut out = String::new();
            metrics.render_recorded(&mut out, &mut Vec::new());
            if value == Some("true") {
                assert!(out.contains(
                    "munarium_pg_index_build_total{kind=\"shape\",outcome=\"completed\"} 1"
                ));
            } else {
                assert!(out.is_empty(), "disabled observer recorded {out}");
            }
        }
    }

    #[test]
    fn extraction_cache_metrics_use_the_bounded_reason_label() {
        let metrics = Metrics::default();
        for reason in [
            ExtractionCacheReason::Hit,
            ExtractionCacheReason::Hit,
            ExtractionCacheReason::MissAbsent,
            ExtractionCacheReason::MissDescriptor,
            ExtractionCacheReason::BlockedRetention,
            ExtractionCacheReason::HashMismatch,
        ] {
            metrics.extraction_cache(reason);
        }
        let mut output = String::new();
        metrics.render_recorded(&mut output, &mut Vec::new());
        let counter = "munarium_pg_extraction_cache_total";
        assert!(output.contains(&format!("# TYPE {counter} counter")));
        for (reason, count) in [
            ("hit", 2),
            ("miss_absent", 1),
            ("miss_descriptor", 1),
            ("blocked_retention", 1),
            ("hash_mismatch", 1),
        ] {
            assert!(output.contains(&format!("{counter}{{reason=\"{reason}\"}} {count}\n")));
        }
    }

    #[test]
    fn pg_index_build_metrics_render_all_families_with_metadata_and_declared_labels() {
        let metrics = sampled_index_build_metrics();
        let mut out = String::new();
        metrics.render_recorded(&mut out, &mut Vec::new());
        for (name, kind, suffix) in [
            ("munarium_pg_index_build_total", "counter", ""),
            (
                "munarium_pg_index_build_duration_seconds",
                "histogram",
                "_count",
            ),
            ("munarium_pg_index_build_sources_total", "counter", ""),
            ("munarium_pg_index_build_source_bytes_total", "counter", ""),
            (
                "munarium_pg_index_build_goodput_chunks_total",
                "counter",
                "",
            ),
        ] {
            assert!(
                out.contains(&format!("# HELP {name} ")),
                "missing help for {name}"
            );
            assert!(
                out.contains(&format!("# TYPE {name} {kind}\n")),
                "missing type for {name}"
            );
            for (_, build_kind, _) in INDEX_BUILD_KINDS {
                assert!(
                    out.contains(&format!("\n{name}{suffix}{{kind=\"{build_kind}\"")),
                    "missing {build_kind} samples for {name}"
                );
            }
        }
        for line in out.lines().filter(|line| !line.starts_with('#')) {
            let (name, rest) = line.split_once('{').unwrap();
            let (label_text, _) = rest.split_once('}').unwrap();
            let keys: Vec<_> = label_text
                .split(',')
                .map(|pair| pair.split_once('=').unwrap().0)
                .collect();
            let expected: &[&str] = match name {
                "munarium_pg_index_build_total" | "munarium_pg_index_build_source_bytes_total" => {
                    &["kind", "outcome"]
                }
                "munarium_pg_index_build_sources_total" => &["kind", "outcome", "source_outcome"],
                "munarium_pg_index_build_goodput_chunks_total" => &["kind"],
                "munarium_pg_index_build_duration_seconds_bucket" => {
                    &["kind", "outcome", "phase", "le"]
                }
                "munarium_pg_index_build_duration_seconds_sum"
                | "munarium_pg_index_build_duration_seconds_count" => &["kind", "outcome", "phase"],
                _ => panic!("unexpected series: {name}"),
            };
            assert_eq!(keys, expected, "{line}");
            let value = |key| {
                label_text
                    .split(',')
                    .filter_map(|pair| pair.split_once('='))
                    .find_map(|(k, v)| (k == key).then(|| v.trim_matches('"')))
            };
            let (_, _, extra_phases) = INDEX_BUILD_KINDS
                .into_iter()
                .find(|(_, kind, _)| Some(*kind) == value("kind"))
                .unwrap();
            if let Some(phase) = value("phase") {
                assert!(
                    phase == "total"
                        || BASE_PHASES.contains(&phase)
                        || extra_phases.contains(&phase),
                    "{line}"
                );
            }
            if let Some(outcome) = value("outcome") {
                assert!(
                    [
                        "completed",
                        "already_built",
                        "partial",
                        "deferred",
                        "failed",
                        "cancelled"
                    ]
                    .contains(&outcome),
                    "{line}"
                );
            }
            if let Some(outcome) = value("source_outcome") {
                assert!(
                    [
                        "intended",
                        "indexed",
                        "cache_hit",
                        "reused",
                        "empty",
                        "failed",
                        "deferred",
                        "cancelled",
                        "uncommitted",
                        "not_attempted"
                    ]
                    .contains(&outcome),
                    "{line}"
                );
            }
        }
    }

    #[test]
    fn pg_index_build_metrics_reconcile_and_only_count_complete_goodput() {
        let metrics = sampled_index_build_metrics();
        let mut out = String::new();
        metrics.render_recorded(&mut out, &mut Vec::new());
        let samples: Vec<_> = out.lines().filter(|line| !line.starts_with('#')).collect();
        assert_eq!(metrics.counter_sum("munarium_pg_index_build_total", ""), 30);
        let goodput: Vec<_> = samples
            .iter()
            .filter(|line| line.starts_with("munarium_pg_index_build_goodput_chunks_total"))
            .copied()
            .collect();
        assert_eq!(
            goodput,
            [
                "munarium_pg_index_build_goodput_chunks_total{kind=\"collection\"} 3",
                "munarium_pg_index_build_goodput_chunks_total{kind=\"direct\"} 3",
                "munarium_pg_index_build_goodput_chunks_total{kind=\"direct_spool\"} 3",
                "munarium_pg_index_build_goodput_chunks_total{kind=\"semantic\"} 3",
                "munarium_pg_index_build_goodput_chunks_total{kind=\"shape\"} 3",
            ]
        );
        for (_, kind, extra_phases) in INDEX_BUILD_KINDS {
            for outcome in [
                "completed",
                "already_built",
                "partial",
                "deferred",
                "failed",
                "cancelled",
            ] {
                let base = format!("kind=\"{kind}\",outcome=\"{outcome}\"");
                let source_samples = samples.iter().filter(|line| {
                    line.starts_with("munarium_pg_index_build_sources_total{")
                        && line.contains(&base)
                });
                let (mut intended, mut accounted_for) = (0, 0);
                for sample in source_samples {
                    let count: u64 = sample.rsplit_once(' ').unwrap().1.parse().unwrap();
                    if sample.contains("source_outcome=\"intended\"") {
                        intended += count;
                    } else {
                        accounted_for += count;
                    }
                }
                assert_eq!((intended, accounted_for), (2, 2), "{base}");
                if outcome != "already_built" {
                    let line = format!("munarium_pg_index_build_source_bytes_total{{{base}}} 20");
                    assert!(samples.contains(&line.as_str()), "missing sample {line}");
                }
            }
            let base = format!("kind=\"{kind}\",outcome=\"completed\"");
            let duration_samples = samples.iter().filter(|line| {
                line.starts_with("munarium_pg_index_build_duration_seconds_sum{")
                    && line.contains(&base)
            });
            let (mut total, mut phases) = (0.0, 0.0);
            for sample in duration_samples {
                let seconds: f64 = sample.rsplit_once(' ').unwrap().1.parse().unwrap();
                if sample.contains("phase=\"total\"") {
                    total += seconds;
                } else {
                    phases += seconds;
                }
            }
            for phase in BASE_PHASES.into_iter().chain(extra_phases.iter().copied()) {
                assert!(
                    samples.iter().any(|line| line
                        .starts_with("munarium_pg_index_build_duration_seconds_count{")
                        && line.contains(&base)
                        && line.contains(&format!("phase=\"{phase}\""))),
                    "missing phase {phase} for {base}"
                );
            }
            let expected = (BASE_PHASES.len() + extra_phases.len()) as f64 / 100.0;
            assert!((total - expected).abs() < 0.000_01, "{base}");
            assert!((phases - total).abs() < 0.000_01, "{base}");
        }
        for outcome in ["cancelled", "uncommitted"] {
            let line = format!("munarium_pg_index_build_sources_total{{kind=\"shape\",outcome=\"cancelled\",source_outcome=\"{outcome}\"}} 1");
            assert!(samples.contains(&line.as_str()), "missing sample {line}");
        }
    }

    /// Fresh builds over identical fixture bytes, alternating observer order.
    /// The paired median overhead budget is max(5% of baseline median, 1 ms).
    #[tokio::test]
    #[ignore = "manual overhead measurement against disposable PostgreSQL"]
    async fn pg_index_build_metrics_overhead() {
        use munarium_store_pg::PgStore;
        use std::time::Instant;

        let url =
            std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("disposable database required");
        let tenant = format!("ix0-overhead-{}", uuid::Uuid::new_v4());
        let store = PgStore::connect_with_pool_size(&url, &tenant, 2)
            .await
            .unwrap();
        let baseline = crate::state::pg_retrieval_for_tests(store.pool().clone(), &tenant);
        let registry = Arc::new(Metrics::default());
        let instrumented = baseline.clone().with_index_build_observer(registry.clone());
        let text = "Fictional corpus fixture for indexing and timing.\n\n".repeat(24);
        const PAIRS: usize = 20;
        const SOURCES: usize = 12;
        let mut over_budget = Vec::new();

        for kind in [IndexBuildKind::Collection, IndexBuildKind::Shape] {
            let mut baseline_ms = Vec::with_capacity(PAIRS);
            let mut enabled_ms = Vec::with_capacity(PAIRS);
            for pair in 0..=PAIRS {
                let mut scopes = Vec::with_capacity(2);
                for arm in 0..2 {
                    let scope = format!("ix0-{kind:?}-{pair}-{arm}").to_lowercase();
                    let shape = format!("{scope}@1");
                    let collection = if kind == IndexBuildKind::Collection {
                        Some(
                            baseline
                                .ensure_collection(&scope, &shape, 0, &[], None)
                                .await
                                .unwrap(),
                        )
                    } else {
                        None
                    };
                    for source in 0..SOURCES {
                        let path = format!("{scope}/{source}.txt");
                        let (sid, _, _) = baseline
                            .put_source("", "text/plain", &path, Some(&shape), text.as_bytes())
                            .await
                            .unwrap();
                        if let Some(col) = &collection {
                            baseline.bind_source(&col.id, &sid, None).await.unwrap();
                        }
                    }
                    scopes.push((shape, collection));
                }
                // Stage both fixtures up front so no uploads or DDL separate
                // the measurements within a pair.
                let mut results = [0.0; 2];
                let arms = [&baseline, &instrumented];
                for arm in [pair % 2, 1 - pair % 2] {
                    let retrieval = arms[arm];
                    let (shape, collection) = &scopes[arm];
                    let start = Instant::now();
                    if let Some(col) = collection {
                        retrieval
                            .build_collection_index(&col.id, 400, 1, true)
                            .await
                            .unwrap();
                    } else {
                        retrieval.build_index(shape, 400, 1, true).await.unwrap();
                    }
                    results[arm] = start.elapsed().as_secs_f64() * 1000.0;
                }
                if pair > 0 {
                    baseline_ms.push(results[0]);
                    enabled_ms.push(results[1]);
                }
            }
            let median = |mut samples: Vec<f64>| {
                samples.sort_by(f64::total_cmp);
                (samples[PAIRS / 2 - 1] + samples[PAIRS / 2]) / 2.0
            };
            let overhead = median(
                baseline_ms
                    .iter()
                    .zip(&enabled_ms)
                    .map(|(off, on)| on - off)
                    .collect(),
            );
            let off = median(baseline_ms);
            let on = median(enabled_ms);
            let budget = (off * 0.05).max(1.0);
            println!("{kind:?}: {PAIRS} pairs of {SOURCES} sources, baseline {off:.3} ms, enabled {on:.3} ms, paired delta {overhead:+.3} ms, budget {budget:.3} ms");
            if overhead > budget {
                over_budget.push(kind);
            }
        }
        assert!(
            over_budget.is_empty(),
            "overhead budget exceeded for {over_budget:?}"
        );
        assert_eq!(
            registry.counter_sum("munarium_pg_index_build_total", "outcome=\"completed\""),
            2 * (PAIRS as u64 + 1)
        );
        assert_eq!(
            registry.counter_sum("munarium_pg_index_build_total", ""),
            2 * (PAIRS as u64 + 1)
        );
    }

    #[tokio::test]
    #[ignore = "manual overhead measurement against disposable PostgreSQL"]
    async fn pg_direct_index_build_metrics_overhead() {
        use munarium_retrieval::direct::DirectSpoolLimits;
        use munarium_retrieval::mirror::{LocalStoreFactory, MirrorContext, VectorPolicy};
        use munarium_retrieval::{Retrieval, RetrievalMode};
        use munarium_store_pg::{
            artifacts::ArtifactCatalog, attempts::BuildAttempts, jobs::JobFence, PgStore,
        };
        use std::time::Instant;

        let url =
            std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("disposable database required");
        let tenant = format!("ix0-direct-overhead-{}", uuid::Uuid::new_v4().simple());
        let store = PgStore::connect_with_pool_size(&url, &tenant, 4)
            .await
            .unwrap();
        let baseline = crate::state::pg_retrieval_for_tests(store.pool().clone(), &tenant);
        let registry = Arc::new(Metrics::from_lookup(|_| Some("true".into())).unwrap());
        let staging = tempfile::tempdir().unwrap();
        let artifacts = tempfile::tempdir().unwrap();
        let context = MirrorContext {
            part_passages: None,
            catalog: ArtifactCatalog::new(store.pool().clone(), &tenant),
            attempts: BuildAttempts::new(store.pool().clone(), &tenant),
            stores: Arc::new(LocalStoreFactory::new(artifacts.path())),
            node_id: "ix0-trial".into(),
            staging_root: staging.path().to_owned(),
            artifact_prefix: "v1".into(),
            tenant_path_hash: "t0000".into(),
            faults: None,
            observer: None,
            vector_policy: VectorPolicy {
                approx_threshold: None,
                ..Default::default()
            },
            job_fence: None,
            job_signal: None,
            publication_damage: None,
        };
        let limits = DirectSpoolLimits::new(2, 4 * 1024 * 1024, 16 * 1024 * 1024)
            .unwrap()
            .with_seal_bytes(32 * 1024 * 1024)
            .unwrap();
        let text = "Fictional corpus fixture for direct indexing and timing.\n\n".repeat(24);
        let mut within_budget = true;
        for (kind, spooled, warm) in [
            ("direct", false, false),
            ("direct_spool", true, false),
            ("direct_cache_hit", false, true),
        ] {
            let pg = baseline.clone().with_extraction_reuse(warm);
            let arms = [&pg, &pg.clone().with_index_build_observer(registry.clone())];
            let mut samples = Vec::with_capacity(INDEX_BUILD_OVERHEAD_PAIRS);
            for pair in 0..=INDEX_BUILD_OVERHEAD_PAIRS {
                let mut builds = Vec::with_capacity(2);
                for arm in 0..2 {
                    let name = format!("{kind}-{pair}-{arm}");
                    let col = pg
                        .ensure_collection(&name, "trial@1", 0, &[], None)
                        .await
                        .unwrap();
                    for source in 0..12 {
                        let path = format!("{name}/{source}.txt");
                        let (id, _, _) = pg
                            .put_source("", "text/plain", &path, None, text.as_bytes())
                            .await
                            .unwrap();
                        pg.bind_source(&col.id, &id, None).await.unwrap();
                    }
                    if warm {
                        pg.build_collection_index(&col.id, 400, 1, false)
                            .await
                            .unwrap();
                    }
                    let mut context = context.clone();
                    if spooled {
                        let job = format!("trial-{name}");
                        sqlx::query(
                            "INSERT INTO index_build_jobs
                                (tenant_id,job_id,kind,scope_kind,scope_id,state,claimed_by,claimed_at,attempts,requested_by)
                             VALUES ($1,$2,'direct','collection',$3,'running',$4,'infinity',1,'test')",
                        ).bind(&tenant).bind(&job).bind(&col.id).bind(&context.node_id)
                            .execute(store.pool()).await.unwrap();
                        context.job_fence = Some(JobFence {
                            tenant_id: tenant.clone(),
                            job_id: job,
                            node_id: context.node_id.clone(),
                            generation: 1,
                        });
                    }
                    builds.push((col.id, context));
                }
                let mut times = [0.0; 2];
                for arm in [pair % 2, 1 - pair % 2] {
                    let retrieval = Retrieval::new(arms[arm].clone(), RetrievalMode::Postgres);
                    let (collection, context) = &builds[arm];
                    let start = Instant::now();
                    let outcome = retrieval
                        .build_collection_direct_with_limits(
                            context,
                            collection,
                            400,
                            1,
                            spooled.then_some(limits),
                        )
                        .await
                        .unwrap();
                    times[arm] = start.elapsed().as_secs_f64() * 1000.0;
                    assert!(outcome.committed);
                }
                if pair > 0 {
                    samples.push(times);
                }
            }
            within_budget &= report_index_build_overhead(kind, &samples);
        }
        let attempts = INDEX_BUILD_OVERHEAD_PAIRS as u64 + 1;
        assert_eq!(
            registry.counter_sum("munarium_pg_index_build_total", "outcome=\"completed\""),
            3 * attempts
        );
        assert_eq!(
            registry.counter_sum("munarium_pg_index_build_total", ""),
            3 * attempts
        );
        assert_eq!(
            registry.counter_sum(
                "munarium_pg_index_build_sources_total",
                "source_outcome=\"cache_hit\""
            ),
            12 * attempts
        );
        assert!(
            within_budget,
            "one or more direct paths exceeded the overhead limit"
        );
    }

    #[test]
    fn a_poisoned_metrics_lock_keeps_recording_and_rendering() {
        // P15/R32: `.expect("metrics lock")` ran on every request, so one
        // panic while a write guard was held made every later request panic.
        let m = Arc::new(Metrics::default());
        m.inc("munarium_load_shed_total", String::new());
        let held = m.clone();
        let _ = std::thread::spawn(move || {
            let _c = held.counters.write().unwrap();
            let _h = held.histograms.write().unwrap();
            panic!("poison both metric maps");
        })
        .join();
        assert!(m.counters.is_poisoned() && m.histograms.is_poisoned());
        m.inc("munarium_load_shed_total", String::new());
        m.inc("munarium_http_requests_total", labels(&[("plane", "rest")]));
        m.observe(
            "munarium_http_request_duration_seconds",
            String::new(),
            0.02,
        );
        let mut out = String::new();
        m.render_recorded(&mut out, &mut Vec::new());
        assert!(out.contains("munarium_load_shed_total 2"), "{out}");
        assert!(
            out.contains("munarium_http_requests_total{plane=\"rest\"} 1"),
            "{out}"
        );
        assert!(
            out.contains("munarium_http_request_duration_seconds_count 1"),
            "{out}"
        );
    }

    #[test]
    fn label_escaping_covers_the_three_specials() {
        assert_eq!(escape_label(r#"a"b\c"#), r#"a\"b\\c"#);
        assert_eq!(escape_label("line\nbreak"), "line\\nbreak");
        assert_eq!(
            labels(&[("route", "/v1/x"), ("q", "say \"hi\"")]),
            r#"route="/v1/x",q="say \"hi\"""#
        );
    }

    #[test]
    fn histogram_buckets_are_cumulative_and_inf_equals_count() {
        let h = Histogram::new();
        h.observe(0.003); // below every bound
        h.observe(0.3); // lands at 0.5 and above
        h.observe(99.0); // above every bound — only +Inf sees it
        let le_005 = h.buckets[0].load(Ordering::Relaxed);
        let le_05 = h.buckets[6].load(Ordering::Relaxed);
        let le_30 = h.buckets[BUCKETS.len() - 1].load(Ordering::Relaxed);
        assert_eq!(le_005, 1);
        assert_eq!(le_05, 2);
        assert_eq!(le_30, 2, "99s falls outside every finite bucket");
        assert_eq!(h.count.load(Ordering::Relaxed), 3, "+Inf count sees all");
    }

    #[test]
    fn render_order_is_deterministic_and_counters_accumulate() {
        let m = Metrics::default();
        m.inc(
            "munarium_http_requests_total",
            labels(&[("plane", "rest"), ("route", "/b")]),
        );
        m.inc(
            "munarium_http_requests_total",
            labels(&[("plane", "rest"), ("route", "/a")]),
        );
        m.inc(
            "munarium_http_requests_total",
            labels(&[("plane", "rest"), ("route", "/a")]),
        );
        let mut out = String::new();
        let mut emitted = Vec::new();
        m.render_recorded(&mut out, &mut emitted);
        let a = out
            .find(r#"route="/a"} 2"#)
            .expect("series /a with count 2");
        let b = out
            .find(r#"route="/b"} 1"#)
            .expect("series /b with count 1");
        assert!(a < b, "series must render label-sorted:\n{out}");
        assert!(out.starts_with("# HELP munarium_http_requests_total"));
    }

    #[tokio::test]
    async fn wait_and_cache_samples_keep_unknown_values_absent() {
        let state = crate::providers_api::usage_tests::test_state_with_auth(
            None,
            crate::config::AuthMode::Disabled,
        )
        .await;
        let before = render(&state);
        assert!(!before.contains("munarium_db_pool_wait_seconds_total"));
        assert!(before.contains("munarium_direct_build_memory_wait_seconds_total 0\n"));
        for queue in ["inference", "evidence"] {
            assert!(before.contains(&format!(
                "munarium_admission_wait_seconds_total{{queue=\"{queue}\"}} "
            )));
        }
        assert!(before.contains("munarium_cache_entries{cache=\"embedding\"} 0\n"));
        assert!(before.contains("munarium_cache_bytes{cache=\"evidence\"} 0\n"));
        assert!(before.contains("munarium_cache_bytes{cache=\"embedding\"} 0\n"));
        assert!(before.contains("munarium_cache_bytes{cache=\"validation\"} 0\n"));
        assert!(!before.contains("munarium_cache_entries{cache=\"l1\"}"));
        let one = munarium_core::provider::EmbeddingResponse {
            vectors: vec![vec![1.0]],
            dimensions: 1,
            request_hash: "private-hash".into(),
        };
        for _ in 0..2 {
            state
                .providers
                .cache_embedding("private-tenant", "private-hash", &one);
        }
        let after = render(&state);
        assert!(after.contains("munarium_cache_entries{cache=\"embedding\"} 1\n"));
        assert!(!after.contains("private-tenant"));
        assert!(!after.contains("private-hash"));
    }

    #[test]
    fn every_recorded_metric_name_has_meta() {
        // The registry is the HELP/TYPE source; a name without meta renders
        // bare, which some scrapers reject. Keep the two lists in sync.
        for name in [
            "munarium_http_requests_total",
            "munarium_http_request_duration_seconds",
            "munarium_audit_refusals_total",
            "munarium_interactions_dropped_total",
            "munarium_interactions_insert_failures_total",
            "munarium_provider_calls_total",
            "munarium_provider_call_duration_seconds",
            "munarium_provider_tokens_total",
            "munarium_runbook_step_transitions_total",
            "munarium_load_shed_total",
            "munarium_admission_total",
            "munarium_admission_shed_total",
            "munarium_admission_slots",
            "munarium_admission_slots_in_use",
            "munarium_db_pool_max_connections",
            "munarium_replica_count",
            "munarium_index_build_queue_up",
            "munarium_index_build_jobs",
            "munarium_index_build_oldest_pending_seconds",
        ] {
            assert!(
                METRICS_META.iter().any(|(n, _, _)| *n == name),
                "metric '{name}' missing from METRICS_META"
            );
        }
    }

    #[test]
    fn status_classes() {
        assert_eq!(status_class(200), "2xx");
        assert_eq!(status_class(404), "4xx");
        assert_eq!(status_class(503), "5xx");
        assert_eq!(status_class(101), "1xx");
    }
}
