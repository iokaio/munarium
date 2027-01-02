// SPDX-License-Identifier: Apache-2.0
//! Documents for `PUT /v1/sources` and `IngestService.PutSource`. A small one
//! stays in memory. A large one goes to a private file as it arrives, if the
//! store can take it in pieces.
use super::{unavailable, AppState, Received, Staged, Upload, VerifiedFile};
use crate::{
    body_budget::{self, Reservation},
    error::ApiError,
    quotas::{self, Refusal},
};
use axum::body::Body;
use bytes::Bytes;
use http_body_util::BodyExt;
use munarium_core::{
    sources::{SourceDigest, SourceHasher},
    KernelError,
};
use munarium_limits::Limit;
use std::io::Write;
use tokio::time::{timeout_at, Instant};

/// What fits into one request of any kind. Servers up to 1.6 take no larger
/// document and load every stored one without a limit.
const REQUEST: usize = Limit::UploadBytes.max() as usize;

pub(crate) fn configured() -> munarium_core::Result<u64> {
    let name = crate::settings::DOCUMENT_BYTES.name;
    let value = crate::settings::values::DOCUMENT_BYTES
        .read()
        .map_err(KernelError::InvalidInput)?;
    Limit::DocumentBytes
        .check(value)
        .map_err(|e| KernelError::InvalidInput(format!("{name}: {e}")))?;
    Ok(value)
}

/// The size above which a document goes to a file, or `None` if the store
/// needs the whole document in memory anyway.
pub(crate) fn threshold(state: &AppState) -> Option<usize> {
    let largest = state.document_limit() as usize;
    let piece = state.source_store().write_piece(largest);
    // The audit record can hold a whole JSON document up to this size.
    (piece < largest).then(|| piece.max(state.config.interaction_body_max))
}

pub(crate) struct Document {
    head: Vec<u8>,
    memory: Reservation,
    file: Option<(Staged, SourceHasher)>,
    len: usize,
    declared: usize,
    threshold: usize,
    /// Every Server can work with a document of this size.
    permitted: usize,
}

impl Document {
    pub(crate) fn new(state: &AppState, declared: Option<u64>) -> Result<Self, ApiError> {
        let declared = declared.unwrap_or_default() as usize;
        let threshold = threshold(state).unwrap_or(usize::MAX);
        let memory = if declared <= threshold { declared } else { 0 };
        Ok(Self {
            head: Vec::new(),
            memory: state.memory.reserve(memory)?,
            file: None,
            len: 0,
            declared,
            threshold,
            permitted: REQUEST,
        })
    }

    /// An older Server would later read this document whole into its memory.
    async fn permit(&mut self, state: &AppState) -> Result<(), ApiError> {
        if self.len.max(self.declared) <= self.permitted {
            return Ok(());
        }
        if let Some(old) = crate::replica_fleet::without_large_documents(state).await? {
            return Err(KernelError::InvalidInput(format!(
                "a document above {REQUEST} bytes needs a Server that supports it on every replica. Replica {}, version {}, does not. Finish the update first",
                old.replica_id, old.version
            ))
            .into());
        }
        self.permitted = usize::MAX;
        Ok(())
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) async fn push(&mut self, state: &AppState, bytes: Bytes) -> Result<(), ApiError> {
        self.len = self.len.saturating_add(bytes.len());
        self.permit(state).await?;
        if self.file.is_none() && self.len.max(self.declared) <= self.threshold {
            if self.head.capacity() < self.len {
                // Without a declared length, double the space so that many
                // small frames do not each copy everything before them.
                let doubled = (2 * self.head.capacity()).min(self.threshold);
                let size = self.len.max(self.declared).max(doubled);
                self.memory.grow_to(size)?;
                self.head.reserve_exact(size - self.head.len());
            }
            self.head.extend_from_slice(&bytes);
            return Ok(());
        }
        let (mut stage, mut hash) = match self.file.take() {
            Some(file) => file,
            None => {
                let disk = state.download_disk.reserve(self.len.max(self.declared))?;
                let head = std::mem::take(&mut self.head);
                let mut hash = SourceHasher::default();
                hash.update(&head);
                let stage = Staged::new(disk).await.map_err(unavailable)?;
                let stage = stage.update(move |file| file.write_all(&head)).await;
                self.memory.shrink_to(0);
                (stage.map_err(unavailable)?, hash)
            }
        };
        stage.grow(self.len)?;
        hash.update(&bytes);
        let stage = stage
            .update(move |file| file.write_all(&bytes))
            .await
            .map_err(unavailable)?;
        self.file = Some((stage, hash));
        Ok(())
    }

    pub(crate) async fn finish(self, state: &AppState) -> Result<Upload, ApiError> {
        let Some((stage, hash)) = self.file else {
            return Ok(Upload::Memory(body_budget::held(self.head, self.memory)));
        };
        drop(self.memory);
        match hash.finish(self.len as u64) {
            SourceDigest::Complete { sha256, .. } => Ok(Upload::File(
                VerifiedFile::new(state, stage, self.len, sha256).await?,
            )),
            // A failed write left a gap.
            SourceDigest::Incomplete(_) => {
                Err(unavailable(std::io::ErrorKind::Other.into()).into())
            }
        }
    }
}

/// As `body_budget::collect_upload`, for a store that takes pieces.
pub(crate) async fn receive(
    state: &AppState,
    mut body: Body,
    declared: Option<u64>,
    mut upload: Option<&mut quotas::bytes::Upload>,
) -> Result<Received, Refusal> {
    let (limit, idle) = (Limit::DocumentBytes, state.request_idle);
    let cap = state.document_limit() as usize;
    body_budget::check_length(declared, limit, cap)?;
    let mut document = Document::new(state, declared)?;
    let stopped = || body_budget::timed_out(Limit::RequestIdle, idle.as_secs());
    // An empty frame does not count as progress.
    let mut deadline = Instant::now() + idle;
    loop {
        if Instant::now() >= deadline {
            return Err(stopped().into());
        }
        let Some(frame) = timeout_at(deadline, body.frame())
            .await
            .map_err(|_| stopped())?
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
        let len = document.len().saturating_add(bytes.len());
        if len > cap {
            let detail = limit.refusal(cap as u64, Some(len as u64));
            return Err(body_budget::too_large(detail).into());
        }
        if declared.is_some_and(|n| n < len as u64) {
            return Err(body_budget::mismatch().into());
        }
        if let Some(upload) = upload.as_deref_mut() {
            upload.grow(len).await?;
        }
        document.push(state, bytes).await?;
        deadline = Instant::now() + idle;
    }
    if declared.is_some_and(|n| n != document.len() as u64) {
        return Err(body_budget::mismatch().into());
    }
    Ok(match document.finish(state).await? {
        Upload::File(file) => Received::file(file),
        Upload::Memory(body) => Received {
            marker: Default::default(),
            body,
            summary: None,
        },
    })
}
