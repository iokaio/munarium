// SPDX-License-Identifier: Apache-2.0
//! A private write that keeps no more than one piece in memory. The object
//! appears, or replaces an earlier one, only when `finish` completes it.
use crate::ObjectSourceStore;
use async_trait::async_trait;
use munarium_core::{
    sources::{
        Bytes, SourceDigest, SourceHasher, SourceKey, SourceWrite, SourceWriteError,
        SourceWriteResult, VerifiedWrite,
    },
    Result,
};
use object_store::{MultipartUpload, ObjectStoreExt as _};

/// Large enough that a write needs few turns of the blocking pool. An original
/// that fits into one piece still takes a single PUT.
pub(crate) const PIECE: usize = 1024 * 1024;

struct Parts<'a> {
    store: &'a ObjectSourceStore,
    key: &'a SourceKey,
    expected: usize,
    /// All the bytes offered, also those refused or not stored.
    received: usize,
    /// Only bytes whose write was confirmed. A failed or cancelled write
    /// leaves a gap, so the stage can never pass verification after it.
    stored: usize,
    hash: SourceHasher,
    // Dropping an unfinished local upload removes its file.
    upload: Box<dyn MultipartUpload>,
}

pub(crate) async fn begin<'a>(
    store: &'a ObjectSourceStore,
    key: &'a SourceKey,
    expected: usize,
    limit: usize,
) -> SourceWriteResult<Box<dyn SourceWrite<'a> + 'a>> {
    if expected > limit {
        return Err(SourceWriteError::Length(expected));
    }
    let upload = store
        .store
        .put_multipart(&ObjectSourceStore::object_path(key)?)
        .await
        .map_err(|e| store.storage_err("PUT", key, e))?;
    Ok(Box::new(Parts {
        store,
        key,
        expected,
        received: 0,
        stored: 0,
        hash: SourceHasher::default(),
        upload,
    }))
}

#[async_trait]
impl<'a> SourceWrite<'a> for Parts<'a> {
    async fn write_chunk(&mut self, bytes: Bytes) -> SourceWriteResult<()> {
        let len = bytes.len();
        self.received = self.received.saturating_add(len);
        if self.received > self.expected {
            return Err(SourceWriteError::Length(self.received));
        }
        if len == 0 {
            return Ok(());
        }
        self.hash.update(&bytes);
        self.upload
            .put_part(bytes.into())
            .await
            .map_err(|e| self.store.storage_err("PUT", self.key, e))?;
        self.stored += len;
        Ok(())
    }

    fn verify(mut self: Box<Self>) -> SourceWriteResult<Box<dyn VerifiedWrite + 'a>> {
        if self.received != self.expected || self.stored != self.expected {
            return Err(SourceWriteError::Length(self.received.min(self.stored)));
        }
        match std::mem::take(&mut self.hash).finish(self.expected as u64) {
            SourceDigest::Incomplete(n) => Err(SourceWriteError::Length(n as usize)),
            SourceDigest::Complete { sha256, .. } if sha256 != self.key.content_hash => {
                Err(SourceWriteError::Digest(sha256))
            }
            SourceDigest::Complete { .. } => Ok(self),
        }
    }

    async fn abort(mut self: Box<Self>) {
        let _ = self.upload.abort().await;
    }
}

#[async_trait]
impl VerifiedWrite for Parts<'_> {
    async fn finish(mut self: Box<Self>) -> Result<String> {
        self.upload
            .complete()
            .await
            .map_err(|e| self.store.storage_err("PUT", self.key, e))?;
        Ok(self.store.recorded_uri(self.key))
    }

    async fn abort(mut self: Box<Self>) {
        let _ = self.upload.abort().await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_core::sources::SourceStore;

    fn names(dir: &std::path::Path) -> Vec<String> {
        let mut names: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    async fn only_the_original(dir: &std::path::Path) {
        // An abandoned stage removes its file on the blocking pool.
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while names(dir) != ["table"] {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_large_original_appears_only_when_complete() {
        let dir = tempfile::tempdir().unwrap();
        let store = ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap();
        let data: Vec<u8> = (0..2 * PIECE + 7).map(|i| (i / 251) as u8).collect();
        let mut hash = SourceHasher::default();
        hash.update(&data);
        let SourceDigest::Complete { sha256, .. } = hash.finish(data.len() as u64) else {
            unreachable!()
        };
        let key = SourceKey::new("demo", "evidence/table", &sha256).unwrap();
        let folder = dir.path().join("demo").join("evidence");
        assert_eq!(store.write_piece(data.len()), PIECE);
        store.put(&key, "text/csv", b"earlier").await.unwrap();
        let begin = || store.begin_write(&key, "text/csv", data.len(), data.len());
        assert!(matches!(
            store.begin_write(&key, "text/csv", data.len(), data.len() - 1).await,
            Err(SourceWriteError::Length(n)) if n == data.len()
        ));

        // Too short, too long and changed content all leave the old original.
        let mut short = begin().await.unwrap();
        short
            .write_chunk(data[..PIECE].to_vec().into())
            .await
            .unwrap();
        assert!(matches!(short.verify(), Err(SourceWriteError::Length(n)) if n == PIECE));
        let mut long = begin().await.unwrap();
        long.write_chunk(data.clone().into()).await.unwrap();
        assert!(matches!(
            long.write_chunk("x".into()).await,
            Err(SourceWriteError::Length(n)) if n == data.len() + 1
        ));
        assert!(long.verify().is_err());
        let mut changed = data.clone();
        changed[PIECE] ^= 1;
        let mut wrong = begin().await.unwrap();
        for piece in changed.chunks(PIECE) {
            wrong.write_chunk(piece.to_vec().into()).await.unwrap();
        }
        assert!(matches!(wrong.verify(), Err(SourceWriteError::Digest(_))));
        let mut given_up = begin().await.unwrap();
        given_up.write_chunk(data.clone().into()).await.unwrap();
        given_up.verify().unwrap().abort().await;
        only_the_original(&folder).await;
        assert_eq!(store.get(&key).await.unwrap(), b"earlier");

        // Two writes of the same original do not share their private files.
        let (mut one, mut two) = (begin().await.unwrap(), begin().await.unwrap());
        for piece in data.chunks(PIECE) {
            one.write_chunk(piece.to_vec().into()).await.unwrap();
            two.write_chunk(piece.to_vec().into()).await.unwrap();
        }
        let (one, two) = (one.verify().unwrap(), two.verify().unwrap());
        assert_eq!(names(&folder).len(), 3);
        assert_eq!(store.get(&key).await.unwrap(), b"earlier");
        assert_eq!(one.finish().await.unwrap(), store.recorded_uri(&key));
        assert_eq!(store.get(&key).await.unwrap(), data);
        two.finish().await.unwrap();
        assert_eq!(names(&folder), ["table"]);
        assert_eq!(store.get(&key).await.unwrap(), data);
    }
}
