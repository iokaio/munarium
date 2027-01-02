// SPDX-License-Identifier: Apache-2.0

//! Process-local counters for ready stages. No model or request data is retained.

use std::fmt::Write;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::time::Instant;

use axum::extract::State;
use axum::http::header;
use axum::response::IntoResponse;

use crate::{Loading, StageState};

#[derive(Default)]
pub(crate) struct Metrics {
    pub(crate) requests: AtomicU64,
    pub(crate) waits: AtomicU64,
    pub(crate) wait_ns: AtomicU64,
    pub(crate) expired: AtomicU64,
    pub(crate) preparation_refused: AtomicU64,
    pub(crate) preparation_expired: AtomicU64,
    batches: AtomicU64,
    model_calls: AtomicU64,
    padded_positions: AtomicU64,
    items: AtomicU64,
    tokens: AtomicU64,
    execution_ns: AtomicU64,
}

impl Metrics {
    #[cfg(feature = "gte")]
    pub(crate) fn model_call(&self, positions: usize) {
        self.model_calls.fetch_add(1, Relaxed);
        self.padded_positions.fetch_add(positions as u64, Relaxed);
    }

    #[cfg(all(test, feature = "gte"))]
    pub(crate) fn model_counts(&self) -> (u64, u64) {
        (
            self.model_calls.load(Relaxed),
            self.padded_positions.load(Relaxed),
        )
    }

    /// Measure inside the blocking task, including work that outlives its caller.
    pub(crate) fn execute<T>(&self, items: usize, tokens: usize, run: impl FnOnce() -> T) -> T {
        let start = Instant::now();
        let output = run();
        self.execution_ns
            .fetch_add(start.elapsed().as_nanos() as u64, Relaxed);
        self.items.fetch_add(items as u64, Relaxed);
        self.tokens.fetch_add(tokens as u64, Relaxed);
        self.batches.fetch_add(1, Relaxed);
        output
    }
}

fn ready_metrics<B: ?Sized>(stage: &StageState<B>) -> Option<&Metrics> {
    match stage {
        StageState::Ready { admission, .. } => Some(&admission.metrics),
        _ => None,
    }
}

pub(crate) async fn scrape(State(loading): State<Loading>) -> impl IntoResponse {
    let mut text = String::new();
    text.push_str("# HELP munarium_lens_log_dropped_lines_total Log lines discarded by the queue or lost on output since process start.\n");
    text.push_str("# TYPE munarium_lens_log_dropped_lines_total counter\n");
    writeln!(
        text,
        "munarium_lens_log_dropped_lines_total {}",
        crate::output::dropped()
    )
    .unwrap();
    let state = loading.borrow().clone();
    if let Some(state) = state {
        let stages = [
            ("embedding", ready_metrics(&state.embedding)),
            ("reranking", ready_metrics(&state.reranking)),
        ];
        let mut counter = |name: &str, help: &str, field: fn(&Metrics) -> &AtomicU64| {
            let mut first = true;
            for (stage, metrics) in stages {
                let Some(metrics) = metrics else { continue };
                if first {
                    writeln!(text, "# HELP munarium_lens_{name} {help}").unwrap();
                    writeln!(text, "# TYPE munarium_lens_{name} counter").unwrap();
                    first = false;
                }
                let value = field(metrics).load(Relaxed);
                write!(text, "munarium_lens_{name}{{stage=\"{stage}\"}} ").unwrap();
                if name.ends_with("_seconds_total") {
                    writeln!(
                        text,
                        "{}.{:09}",
                        value / 1_000_000_000,
                        value % 1_000_000_000
                    )
                    .unwrap();
                } else {
                    writeln!(text, "{value}").unwrap();
                }
            }
        };
        counter(
            "preparation_refused_total",
            "Requests refused immediately because no tokenizer queue place was available.",
            |m| &m.preparation_refused,
        );
        counter(
            "preparation_expired_total",
            "Waits that expired before tokenization.",
            |m| &m.preparation_expired,
        );
        counter(
            "admission_requests_total",
            "Requests reaching stage admission.",
            |m| &m.requests,
        );
        counter(
            "admission_waits_total",
            "Requests that entered the bounded queue.",
            |m| &m.waits,
        );
        counter(
            "admission_wait_seconds_total",
            "Seconds spent waiting for a stage permit.",
            |m| &m.wait_ns,
        );
        counter(
            "admission_expired_total",
            "Queued requests whose admission timeout expired.",
            |m| &m.expired,
        );
        counter(
            "execution_batches_total",
            "Backend batches that returned, including errors.",
            |m| &m.batches,
        );
        counter(
            "model_calls_total",
            "ONNX Runtime calls attempted for admitted requests.",
            |m| &m.model_calls,
        );
        counter(
            "padded_positions_total",
            "Input positions submitted to ONNX Runtime, including padding.",
            |m| &m.padded_positions,
        );
        counter(
            "execution_items_total",
            "Items submitted in returned batches.",
            |m| &m.items,
        );
        counter(
            "execution_tokens_total",
            "Tokens submitted in returned batches.",
            |m| &m.tokens,
        );
        counter(
            "execution_seconds_total",
            "Seconds spent inside backend calls.",
            |m| &m.execution_ns,
        );
    }
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        text,
    )
}
