// SPDX-License-Identifier: Apache-2.0
//! Only the native REST grant PUT reaches this collector.
pub(crate) mod document;

use super::{hash_mismatch, length_mismatch, AppState, EvidenceManifest};
use crate::{
    body_budget::{self, staged::Staged, Reservation},
    error::ApiError,
    quotas::Refusal,
};
use axum::body::Body;
use bytes::Bytes;
use http_body_util::BodyExt;
use munarium_core::{
    sources::{SourceDigest, SourceHasher, SourceWrite, SourceWriteResult, StagedSource},
    KernelError,
};
use munarium_limits::Limit;
use std::{
    io::{Seek, Write},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::time::{timeout_at, Instant};

/// This marker distinguishes a native upload from an already admitted bridge call.
/// It carries the verified file when the store writes the artifact in pieces.
#[derive(Clone, Default)]
pub(crate) struct FromFile(Arc<Mutex<Option<VerifiedFile>>>);

impl FromFile {
    pub(crate) fn take(&self) -> Option<VerifiedFile> {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).take()
    }
}

/// An artifact whose length and digest were checked as it arrived. It stays
/// in its private file, and only one piece at a time is read back.
pub(crate) struct VerifiedFile {
    stage: Staged,
    len: usize,
    piece: usize,
    memory: Arc<Reservation>,
    sha256: String,
}

impl VerifiedFile {
    /// Rewind a complete file and reserve the memory for one piece.
    async fn new(
        state: &AppState,
        stage: Staged,
        len: usize,
        sha256: String,
    ) -> Result<Self, ApiError> {
        let piece = state.source_store().write_piece(len);
        let memory = Arc::new(state.memory.reserve_exact(piece)?);
        let stage = stage
            .update(|file| file.rewind())
            .await
            .map_err(unavailable)?;
        Ok(Self {
            stage,
            len,
            piece,
            memory,
            sha256,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    async fn write_to(mut self, write: &mut dyn SourceWrite<'_>) -> SourceWriteResult<()> {
        while self.len != 0 {
            let n = self.len.min(self.piece);
            let (stage, bytes) = self
                .stage
                .read_piece(n, self.memory.clone())
                .await
                .map_err(unavailable)?;
            self.stage = stage;
            self.len -= n;
            write.write_chunk(bytes).await?;
        }
        Ok(())
    }
}

#[async_trait::async_trait]
impl StagedSource for VerifiedFile {
    fn size(&self) -> usize {
        self.len
    }
    fn sha256(&self) -> &str {
        &self.sha256
    }
    async fn write_to(self: Box<Self>, write: &mut dyn SourceWrite<'_>) -> SourceWriteResult<()> {
        (*self).write_to(write).await
    }
}

/// The bytes of one artifact on their way to the store.
pub(crate) enum Upload {
    Memory(Bytes),
    File(VerifiedFile),
}

impl From<Bytes> for Upload {
    fn from(bytes: Bytes) -> Self {
        Self::Memory(bytes)
    }
}

impl Upload {
    pub(super) fn len(&self) -> usize {
        match self {
            Self::Memory(bytes) => bytes.len(),
            Self::File(file) => file.len(),
        }
    }

    pub(super) async fn write_to(self, write: &mut dyn SourceWrite<'_>) -> SourceWriteResult<()> {
        match self {
            Self::Memory(bytes) => write.write_chunk(bytes).await,
            Self::File(file) => file.write_to(write).await,
        }
    }
}

/// What the middleware passes on: the marker, the body of the request and,
/// for a file, what the audit record says about the body.
pub(crate) struct Received {
    pub(crate) marker: FromFile,
    pub(crate) body: Bytes,
    pub(crate) summary: Option<serde_json::Value>,
}

impl Received {
    fn file(file: VerifiedFile) -> Self {
        let summary = crate::interactions::body_summary(&file.sha256, file.len);
        Self {
            marker: FromFile(Arc::new(Mutex::new(Some(file)))),
            body: Bytes::new(),
            summary: Some(summary),
        }
    }
}

fn unavailable(_: std::io::Error) -> KernelError {
    KernelError::Storage("upload staging unavailable".into())
}

fn timed_out(limit: Limit) -> Refusal {
    body_budget::timed_out(limit, limit.default_value()).into()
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
) -> Result<Received, Refusal> {
    let expected = usize::try_from(manifest.bytes_len)
        .map_err(|_| Refusal::Failure(length_mismatch(manifest, 0)))?;
    let limit = Limit::UploadBytes;
    body_budget::check_length(Some(expected as u64), limit, limit.max() as usize)?;
    let disk = state.download_disk.reserve(expected)?;
    // A trickle of data cannot renew the receive deadline. Leave a minute
    // inside the initial ten-minute quota lease for publication.
    let end = Instant::now() + duration(Limit::UploadTime);
    let (stage, sha256) = timeout_at(end, async {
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
        Ok((stage, sha256))
    })
    .await
    .map_err(|_| timed_out(Limit::UploadTime))??;
    if state.source_store().write_piece(expected) < expected {
        return Ok(Received::file(
            VerifiedFile::new(state, stage, expected, sha256).await?,
        ));
    }
    let memory = state.memory.reserve(expected)?;
    Ok(Received {
        marker: FromFile::default(),
        body: stage
            .into_bytes(expected, memory)
            .await
            .map_err(unavailable)?,
        summary: None,
    })
}
