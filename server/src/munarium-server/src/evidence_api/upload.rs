// SPDX-License-Identifier: Apache-2.0
//! Only the native REST grant PUT reaches this collector.
use super::{hash_mismatch, length_mismatch, AppState, EvidenceManifest};
use crate::{
    body_budget::{self, staged::Staged},
    error::CustomError,
    quotas::Refusal,
};
use axum::body::Body;
use bytes::Bytes;
use http_body_util::BodyExt;
use munarium_core::{
    sources::{SourceDigest, SourceHasher},
    KernelError,
};
use munarium_limits::Limit;
use std::{io::Write, time::Duration};
use tokio::time::{timeout_at, Instant};

/// This marker distinguishes a native upload from an already admitted bridge call.
#[derive(Clone, Copy)]
pub(crate) struct FromFile;

fn unavailable(_: std::io::Error) -> KernelError {
    KernelError::Storage("evidence staging unavailable".into())
}

fn timed_out(limit: Limit) -> Refusal {
    CustomError {
        slug: "invalid-input",
        status: axum::http::StatusCode::BAD_REQUEST,
        code: tonic::Code::InvalidArgument,
        title: "invalid request body",
        detail: limit.refusal(limit.default_value(), None),
    }
    .into()
}

// Route tests accelerate only these two timers, leaving the database clock alone.
#[cfg(test)]
tokio::task_local! { pub(crate) static TEST_SECOND: Duration; }

fn duration(limit: Limit) -> Duration {
    #[cfg(test)]
    if let Ok(second) = TEST_SECOND.try_with(|second| *second) {
        return second * limit.default_value() as u32;
    }
    Duration::from_secs(limit.default_value())
}

pub(crate) async fn receive(
    state: &AppState,
    mut body: Body,
    declared: Option<u64>,
    manifest: &EvidenceManifest,
) -> Result<Bytes, Refusal> {
    let expected = usize::try_from(manifest.bytes_len)
        .map_err(|_| Refusal::Failure(length_mismatch(manifest, 0)))?;
    let limit = Limit::UploadBytes;
    body_budget::check_length(Some(expected as u64), limit, limit.max() as usize)?;
    let disk = state.download_disk.reserve(expected)?;
    // A trickle of data cannot renew the receive deadline. Leave a minute
    // inside the initial ten-minute quota lease for publication.
    let end = Instant::now() + duration(Limit::UploadTime);
    let stage = timeout_at(end, async {
        let mut stage = Staged::new(disk).await.map_err(unavailable)?;
        let mut hash = SourceHasher::default();
        let mut len = 0usize;
        let idle = duration(Limit::UploadIdle);
        let mut deadline = Instant::now() + idle;
        loop {
            if Instant::now() >= end {
                return Err(timed_out(Limit::UploadTime));
            }
            if Instant::now() >= deadline {
                return Err(timed_out(Limit::UploadIdle));
            }
            let Some(frame) = timeout_at(deadline, body.frame())
                .await
                .map_err(|_| timed_out(Limit::UploadIdle))?
            else {
                break;
            };
            let frame =
                frame.map_err(|_| body_budget::too_large("could not read request body".into()))?;
            let Ok(bytes) = frame.into_data() else {
                continue;
            };
            if bytes.is_empty() {
                continue;
            }
            deadline = Instant::now() + idle;
            len = len.saturating_add(bytes.len());
            body_budget::check_length(Some(len as u64), limit, limit.max() as usize)?;
            if declared.is_some_and(|n| n < len as u64) {
                return Err(body_budget::mismatch().into());
            }
            if len > expected {
                return Err(Refusal::Failure(length_mismatch(manifest, len as u64)));
            }
            hash.update(&bytes);
            stage = stage
                .update(move |file| file.write_all(&bytes))
                .await
                .map_err(unavailable)?;
        }
        if declared.is_some_and(|n| n != len as u64) {
            return Err(body_budget::mismatch().into());
        }
        let SourceDigest::Complete { sha256, .. } = hash.finish(expected as u64) else {
            return Err(Refusal::Failure(length_mismatch(manifest, len as u64)));
        };
        if manifest.artifact_hash.strip_prefix("sha256:") != Some(&sha256) {
            return Err(Refusal::Failure(hash_mismatch(manifest, &sha256)));
        }
        Ok(stage)
    })
    .await
    .map_err(|_| timed_out(Limit::UploadTime))??;
    let memory = state.memory.reserve(expected)?;
    Ok(stage
        .into_bytes(expected, memory)
        .await
        .map_err(unavailable)?)
}
