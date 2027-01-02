// SPDX-License-Identifier: Apache-2.0
//! Write a large original without holding it in memory. Its pieces go to
//! PostgreSQL as one COPY of one row, so the stored value has the same form as
//! after an INSERT and every version of Server reads it.
use super::{original::Admission, PgSourceStore};
use crate::storage_err;
use munarium_core::{
    sources::{
        Bytes, SourceDigest, SourceHasher, SourceKey, SourceWrite, SourceWriteError,
        SourceWriteResult, VerifiedWrite,
    },
    KernelError, Result,
};
use sqlx::{Postgres, Transaction};
use std::sync::Arc;
use tokio::{
    sync::{mpsc, oneshot, OwnedSemaphorePermit, Semaphore},
    task::JoinHandle,
    time::timeout,
};

/// A value up to this size goes to PostgreSQL in one INSERT.
pub(super) const PIECE: usize = 8 * 1024 * 1024;
/// The driver copies each part that it sends.
const SEND: usize = 256 * 1024;

/// PostgreSQL holds each value in its own memory while it stores it. This
/// bounds the values that one Server sends at the same time.
pub(super) fn allowance(bytes: u64) -> Arc<Semaphore> {
    let bytes = bytes.max(munarium_core::sources::POSTGRES_SOURCE_LIMIT);
    let bytes = usize::try_from(bytes).unwrap_or(usize::MAX);
    Arc::new(Semaphore::new(bytes.min(Semaphore::MAX_PERMITS)))
}

enum Step {
    Piece(Bytes, oneshot::Sender<()>),
    Publish,
}

/// The task owns the transaction. Without `Publish` it ends the COPY and rolls
/// back, so that a cancelled request returns a clean connection.
pub(super) struct Write<'a> {
    key: &'a SourceKey,
    steps: mpsc::Sender<Step>,
    task: JoinHandle<sqlx::Result<()>>,
    hash: SourceHasher,
    received: usize,
    expected: usize,
}

struct Ready {
    steps: mpsc::Sender<Step>,
    task: JoinHandle<sqlx::Result<()>>,
    uri: String,
}

pub(super) async fn begin<'a>(
    store: &PgSourceStore,
    key: &'a SourceKey,
    expected: usize,
) -> Result<Write<'a>> {
    // As long as any other operation waits for a connection.
    let wait = store.pool.options().get_acquire_timeout();
    let permits = timeout(wait, permits(&store.uploads, &store.downloads, expected))
        .await
        .ok()
        .flatten()
        .ok_or_else(|| storage_err(sqlx::Error::PoolTimedOut))?;
    let mut tx = store.pool.begin().await.map_err(storage_err)?;
    crate::original_writers::pin(&mut tx).await?;
    // COPY cannot replace a row. This lock orders the removal of the old one
    // with every other writer of the path. The write trigger takes it too.
    crate::source_retention::lock_source(&mut tx, &key.tenant, &key.path).await?;
    let (steps, rest) = mpsc::channel(1);
    let row = (key.tenant.clone(), key.blob_name());
    Ok(Write {
        key,
        steps,
        task: tokio::spawn(async move {
            let _permits = permits;
            copy(tx, row, expected, rest).await
        }),
        hash: SourceHasher::default(),
        received: 0,
        expected,
    })
}

async fn permits(
    bytes: &Arc<Semaphore>,
    downloads: &Admission,
    len: usize,
) -> Option<(OwnedSemaphorePermit, OwnedSemaphorePermit)> {
    let bytes = bytes.clone().acquire_many_owned(u32::try_from(len).ok()?);
    Some((bytes.await.ok()?, downloads.connection().await?))
}

/// The header of a binary COPY and the one row up to its last column.
fn head(tenant: &str, name: &str, len: usize) -> Vec<u8> {
    let mut head = b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0".to_vec();
    head.extend_from_slice(&3i16.to_be_bytes());
    for text in [tenant, name] {
        head.extend_from_slice(&(text.len() as i32).to_be_bytes());
        head.extend_from_slice(text.as_bytes());
    }
    head.extend_from_slice(&(len as i32).to_be_bytes());
    head
}

async fn copy(
    mut tx: Transaction<'static, Postgres>,
    (tenant, name): (String, String),
    len: usize,
    mut steps: mpsc::Receiver<Step>,
) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM source_blobs WHERE tenant_id=$1 AND blob_name=$2")
        .bind(&tenant)
        .bind(&name)
        .execute(&mut *tx)
        .await?;
    let mut copy = tx
        .copy_in_raw("COPY source_blobs (tenant_id, blob_name, bytes) FROM STDIN (FORMAT binary)")
        .await?;
    copy.send(head(&tenant, &name, len)).await?;
    loop {
        match steps.recv().await {
            Some(Step::Piece(bytes, sent)) => {
                for part in bytes.chunks(SEND) {
                    copy.send(part).await?;
                }
                drop(bytes);
                let _ = sent.send(());
            }
            Some(Step::Publish) => break,
            None => {
                copy.abort("the upload was not completed").await?;
                return tx.rollback().await;
            }
        }
    }
    copy.send(&(-1i16).to_be_bytes()[..]).await?;
    copy.finish().await?;
    tx.commit().await
}

/// Why the task ended before it got everything.
async fn failure(task: &mut JoinHandle<sqlx::Result<()>>) -> KernelError {
    match task.await {
        Ok(Err(error)) => storage_err(error),
        Ok(Ok(())) | Err(_) => KernelError::Storage("writing an original was interrupted".into()),
    }
}

#[async_trait::async_trait]
impl<'a> SourceWrite<'a> for Write<'a> {
    async fn write_chunk(&mut self, bytes: Bytes) -> SourceWriteResult<()> {
        self.received = self.received.saturating_add(bytes.len());
        if self.received > self.expected {
            return Err(SourceWriteError::Length(self.received));
        }
        self.hash.update(&bytes);
        // Wait until the piece is sent, so that memory holds only one.
        let (sent, done) = oneshot::channel();
        if self.steps.send(Step::Piece(bytes, sent)).await.is_err() || done.await.is_err() {
            return Err(failure(&mut self.task).await.into());
        }
        Ok(())
    }

    fn verify(self: Box<Self>) -> SourceWriteResult<Box<dyn VerifiedWrite + 'a>> {
        match self.hash.finish(self.expected as u64) {
            SourceDigest::Incomplete(_) => Err(SourceWriteError::Length(self.received)),
            SourceDigest::Complete { sha256, .. } if sha256 != self.key.content_hash => {
                Err(SourceWriteError::Digest(sha256))
            }
            SourceDigest::Complete { .. } => Ok(Box::new(Ready {
                steps: self.steps,
                task: self.task,
                uri: format!("pg://source_blobs/{}", self.key.blob_name()),
            })),
        }
    }

    async fn abort(self: Box<Self>) {
        drop(self.steps);
        let _ = self.task.await;
    }
}

#[async_trait::async_trait]
impl VerifiedWrite for Ready {
    async fn finish(mut self: Box<Self>) -> Result<String> {
        if self.steps.send(Step::Publish).await.is_err() {
            return Err(failure(&mut self.task).await);
        }
        match self.task.await {
            Ok(Ok(())) => Ok(self.uri),
            Ok(Err(error)) => Err(storage_err(error)),
            Err(_) => Err(KernelError::Storage(
                "writing an original was interrupted".into(),
            )),
        }
    }

    async fn abort(self: Box<Self>) {
        drop(self.steps);
        let _ = self.task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_head_of_a_copy_has_the_lengths_of_its_columns() {
        let head = head("té", "té/a", 513);
        assert_eq!(head[..19], b"PGCOPY\n\xff\r\n\0\0\0\0\0\0\0\0\0"[..]);
        assert_eq!(
            head[19..],
            b"\0\x03\0\0\0\x03t\xc3\xa9\0\0\0\x05t\xc3\xa9/a\0\0\x02\x01"[..]
        );
    }

    #[test]
    fn every_accepted_original_fits_into_the_allowance() {
        let limit = munarium_core::sources::POSTGRES_SOURCE_LIMIT;
        assert_eq!(allowance(0).available_permits() as u64, limit);
        assert_eq!(allowance(3 * limit).available_permits() as u64, 3 * limit);
        assert_eq!(
            allowance(u64::MAX).available_permits(),
            Semaphore::MAX_PERMITS
        );
    }
}
