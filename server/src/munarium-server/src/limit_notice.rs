// SPDX-License-Identifier: Apache-2.0
//! One notice for every request that still works but that a later release
//! refuses. REST sends it as a response header and gRPC as response metadata.
//! It has only compiled names and numbers, never text from the caller.

use axum::http::{HeaderMap, HeaderName, HeaderValue};
use munarium_limits::Limit;
use std::{
    future::Future,
    sync::{Arc, Mutex, PoisonError},
};

pub(crate) const HEADER: HeaderName = HeaderName::from_static("x-munarium-limit-notice");

type Notices = Arc<Mutex<Vec<HeaderValue>>>;

tokio::task_local! {
    static CURRENT: Notices;
}

/// Tell the caller that `requested` was answered with `used`. Only a row of
/// the limits table that names a later release sends this.
fn notify(limit: Limit, requested: i128, used: u64) {
    limit.record_notice();
    let Some(release) = limit.out_of_range().refused_from() else {
        return;
    };
    let text = format!(
        "limit={}; requested={requested}; used={used}; refused-from={release}",
        limit.definition().name
    );
    let Ok(value) = HeaderValue::try_from(text) else {
        return;
    };
    let _ = CURRENT.try_with(|notices| {
        let mut notices = notices.lock().unwrap_or_else(PoisonError::into_inner);
        if !notices.contains(&value) {
            notices.push(value);
        }
    });
}

/// The permitted value nearest to `requested`, with a notice if they differ.
pub(crate) fn adjust(limit: Limit, requested: i128) -> u64 {
    let (low, high) = (limit.definition().minimum, limit.max());
    let used = requested.clamp(low.into(), high.into()) as u64;
    if i128::from(used) != requested {
        notify(limit, requested, used);
    }
    used
}

/// Hits for one search. Zero has always meant the default.
pub(crate) fn search_top_k(requested: Option<u32>) -> usize {
    let limit = Limit::SearchTopK;
    match requested {
        None => limit.default_value() as usize,
        Some(0) => {
            notify(limit, 0, limit.default_value());
            limit.default_value() as usize
        }
        Some(k) => adjust(limit, k.into()) as usize,
    }
}

/// A turn takes a larger number as sent: the candidates that its runbook
/// permits still bound the passages.
pub(crate) fn turn_top_k(requested: Option<u32>) {
    let limit = Limit::TopK;
    match requested {
        Some(0) => notify(limit, 0, limit.default_value()),
        Some(k) if !limit.accepts(k.into()) => notify(limit, k.into(), k.into()),
        _ => {}
    }
}

/// Share the enclosing transport's notices with the dispatch task.
pub(crate) fn inherit<F: Future>(future: F) -> impl Future<Output = F::Output> {
    let notices = CURRENT.try_with(Clone::clone).ok();
    async move {
        match notices {
            Some(values) => CURRENT.scope(values, future).await,
            None => future.await,
        }
    }
}

/// The outermost transport sends all notices, including bridged calls.
pub(crate) async fn scope<F: Future>(future: F) -> (F::Output, Vec<HeaderValue>) {
    if CURRENT.try_with(|_| ()).is_ok() {
        return (future.await, Vec::new());
    }
    let notices = Notices::default();
    let output = CURRENT.scope(notices.clone(), future).await;
    let raised = std::mem::take(&mut *notices.lock().unwrap_or_else(PoisonError::into_inner));
    (output, raised)
}

pub(crate) fn write(headers: &mut HeaderMap, notices: Vec<HeaderValue>) {
    for notice in notices {
        headers.append(HEADER, notice);
    }
}
