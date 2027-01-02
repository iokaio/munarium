// SPDX-License-Identifier: Apache-2.0
//! Private, bounded writes. Only verified bytes can reach publication.
use super::{SourceKey, SourceStore};
use crate::{KernelError, Result};
use async_trait::async_trait;
use bytes::Bytes;
use sha2::Digest as _;

#[derive(Debug, thiserror::Error)]
pub enum SourceWriteError {
    #[error(transparent)]
    Store(#[from] KernelError),
    #[error("unexpected source length {0}")]
    Length(usize),
    #[error("unexpected source digest {0}")]
    Digest(String),
}

pub type SourceWriteResult<T> = std::result::Result<T, SourceWriteError>;

/// Dropping an unfinished stage abandons it. No destination is deleted.
#[async_trait]
pub trait SourceWrite<'a>: Send {
    async fn write_chunk(&mut self, bytes: Bytes) -> SourceWriteResult<()>;
    fn verify(self: Box<Self>) -> SourceWriteResult<Box<dyn VerifiedWrite + 'a>>;
    async fn abort(self: Box<Self>) {}
}

/// Publish once, after the caller has acquired any required grant.
/// A failed finish does not restore a spent grant. A lost acknowledgement
/// can leave a complete object, so cleanup must never remove the destination.
#[async_trait]
pub trait VerifiedWrite: Send {
    async fn finish(self: Box<Self>) -> Result<String>;
    async fn abort(self: Box<Self>) {}
}

/// One original whose length and digest are known. Its bytes stay outside
/// memory until they are written.
#[async_trait]
pub trait StagedSource: Send {
    fn size(&self) -> usize;
    fn sha256(&self) -> &str;
    /// Pass every byte once and in order, in pieces that the store asked for.
    async fn write_to(self: Box<Self>, write: &mut dyn SourceWrite<'_>) -> SourceWriteResult<()>;
}

pub enum SourceContent<'a> {
    Bytes(&'a [u8]),
    Staged(Box<dyn StagedSource>),
}

impl SourceContent<'_> {
    pub fn size(&self) -> usize {
        match self {
            Self::Bytes(bytes) => bytes.len(),
            Self::Staged(staged) => staged.size(),
        }
    }

    pub fn sha256(&self) -> String {
        match self {
            Self::Bytes(bytes) => hex::encode(sha2::Sha256::digest(bytes)),
            Self::Staged(staged) => staged.sha256().to_owned(),
        }
    }

    /// Replace the original at `key`, whose hash must be that of this content.
    pub async fn store(
        self,
        store: &(impl SourceStore + ?Sized),
        key: &SourceKey,
        media_type: &str,
    ) -> Result<String> {
        let staged = match self {
            Self::Bytes(bytes) => return store.put(key, media_type, bytes).await,
            Self::Staged(staged) => staged,
        };
        let changed = |error| match error {
            SourceWriteError::Store(error) => error,
            SourceWriteError::Length(_) | SourceWriteError::Digest(_) => {
                KernelError::Storage("a staged original changed before it was stored".into())
            }
        };
        let size = staged.size();
        let mut write = store
            .begin_write(key, media_type, size, size)
            .await
            .map_err(changed)?;
        staged.write_to(write.as_mut()).await.map_err(changed)?;
        write.verify().map_err(changed)?.finish().await
    }
}

struct Buffered<'a, S: ?Sized> {
    store: &'a S,
    key: &'a SourceKey,
    media_type: &'a str,
    expected: usize,
    received: usize,
    single: Bytes,
    fragments: Vec<u8>,
}

/// Collect the value in memory and hand it to `put`. Also for a store that
/// writes pieces, when the value is small enough for a single one.
pub fn buffered<'a, S: SourceStore + ?Sized>(
    store: &'a S,
    key: &'a SourceKey,
    media_type: &'a str,
    expected: usize,
    limit: usize,
) -> SourceWriteResult<Box<dyn SourceWrite<'a> + 'a>> {
    if expected > limit {
        return Err(SourceWriteError::Length(expected));
    }
    Ok(Box::new(Buffered {
        store,
        key,
        media_type,
        expected,
        received: 0,
        single: Bytes::new(),
        fragments: Vec::new(),
    }))
}

impl<S: ?Sized> Buffered<'_, S> {
    fn bytes(&self) -> &[u8] {
        if self.fragments.is_empty() {
            &self.single
        } else {
            &self.fragments
        }
    }
}

#[async_trait]
impl<'a, S: SourceStore + ?Sized> SourceWrite<'a> for Buffered<'a, S> {
    async fn write_chunk(&mut self, bytes: Bytes) -> SourceWriteResult<()> {
        self.received = self.received.saturating_add(bytes.len());
        if self.received > self.expected {
            return Err(SourceWriteError::Length(self.received));
        }
        if bytes.is_empty() {
            return Ok(());
        }
        // Both current callers submit one admitted buffer. Even a short
        // submission must not allocate the remaining declared length.
        if self.single.is_empty() && self.fragments.is_empty() {
            self.single = bytes;
            return Ok(());
        }
        if self.fragments.is_empty() {
            self.fragments
                .try_reserve_exact(self.expected)
                .map_err(|_| {
                    KernelError::Storage("cannot allocate source staging buffer".into())
                })?;
            self.fragments.extend_from_slice(&self.single);
            self.single = Bytes::new();
        }
        self.fragments.extend_from_slice(&bytes);
        Ok(())
    }

    fn verify(self: Box<Self>) -> SourceWriteResult<Box<dyn VerifiedWrite + 'a>> {
        if self.received != self.expected || self.bytes().len() != self.expected {
            return Err(SourceWriteError::Length(self.received));
        }
        let digest = hex::encode(sha2::Sha256::digest(self.bytes()));
        if digest != self.key.content_hash {
            return Err(SourceWriteError::Digest(digest));
        }
        Ok(self)
    }
}

#[async_trait]
impl<S: SourceStore + ?Sized> VerifiedWrite for Buffered<'_, S> {
    async fn finish(self: Box<Self>) -> Result<String> {
        // Dispatch through the original store, including any retention guard.
        self.store
            .put(self.key, self.media_type, self.bytes())
            .await
    }
}
