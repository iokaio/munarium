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
    KernelError, Result,
};
use object_store::MultipartUpload;

/// Large enough that a write needs few turns of the blocking pool. An original
/// that fits into one piece still takes a single PUT.
pub(crate) const FILE_PIECE: usize = 1024 * 1024;
/// Object stores refuse parts below 5 MiB, except for the last. Every piece
/// is one request, and some stores want all of them to have the same size.
pub(crate) const CLOUD_PIECE: usize = 8 * 1024 * 1024;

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
    /// None after the object is complete or the write was given up.
    upload: Option<Box<dyn MultipartUpload>>,
}

/// A client can disconnect at any time. Parts that were sent already cost
/// storage until they are removed, and only this value knows them.
impl Drop for Parts<'_> {
    fn drop(&mut self) {
        let (Some(mut upload), Ok(runtime)) =
            (self.upload.take(), tokio::runtime::Handle::try_current())
        else {
            return;
        };
        runtime.spawn(async move {
            let _ = upload.abort().await;
        });
    }
}

impl Parts<'_> {
    fn upload(&mut self) -> Result<&mut Box<dyn MultipartUpload>> {
        self.upload
            .as_mut()
            .ok_or_else(|| KernelError::Storage("the write has ended".into()))
    }

    async fn give_up(&mut self) {
        if let Ok(upload) = self.upload() {
            let _ = upload.abort().await;
        }
        self.upload = None;
    }
}

pub(crate) async fn begin<'a>(
    store: &'a ObjectSourceStore,
    key: &'a SourceKey,
    media_type: &str,
    expected: usize,
    limit: usize,
) -> SourceWriteResult<Box<dyn SourceWrite<'a> + 'a>> {
    if expected > limit {
        return Err(SourceWriteError::Length(expected));
    }
    let upload = store
        .store
        .put_multipart_opts(
            &ObjectSourceStore::object_path(key)?,
            store.attributes(media_type).into(),
        )
        .await
        .map_err(|e| store.storage_err("PUT", key, e))?;
    Ok(Box::new(Parts {
        store,
        key,
        expected,
        received: 0,
        stored: 0,
        hash: SourceHasher::default(),
        upload: Some(upload),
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
        let part = self.upload()?.put_part(bytes.into());
        part.await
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
        self.give_up().await;
    }
}

#[async_trait]
impl VerifiedWrite for Parts<'_> {
    async fn finish(mut self: Box<Self>) -> Result<String> {
        let result = self.upload()?.complete().await;
        // After a lost reply the object can be complete, and removing its parts
        // changes nothing then. A refused request keeps the earlier object.
        if let Err(error) = result {
            self.give_up().await;
            return Err(self.store.storage_err("PUT", self.key, error));
        }
        self.upload = None;
        Ok(self.store.recorded_uri(self.key))
    }

    async fn abort(mut self: Box<Self>) {
        self.give_up().await;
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
        let data: Vec<u8> = (0..2 * FILE_PIECE + 7).map(|i| (i / 251) as u8).collect();
        let mut hash = SourceHasher::default();
        hash.update(&data);
        let SourceDigest::Complete { sha256, .. } = hash.finish(data.len() as u64) else {
            unreachable!()
        };
        let key = SourceKey::new("demo", "evidence/table", &sha256).unwrap();
        let folder = dir.path().join("demo").join("evidence");
        assert_eq!(store.write_piece(data.len()), FILE_PIECE);
        store.put(&key, "text/csv", b"earlier").await.unwrap();
        let begin = || store.begin_write(&key, "text/csv", data.len(), data.len());
        assert!(matches!(
            store.begin_write(&key, "text/csv", data.len(), data.len() - 1).await,
            Err(SourceWriteError::Length(n)) if n == data.len()
        ));

        // Too short, too long and changed content all leave the old original.
        let mut short = begin().await.unwrap();
        short
            .write_chunk(data[..FILE_PIECE].to_vec().into())
            .await
            .unwrap();
        assert!(matches!(short.verify(), Err(SourceWriteError::Length(n)) if n == FILE_PIECE));
        let mut long = begin().await.unwrap();
        long.write_chunk(data.clone().into()).await.unwrap();
        assert!(matches!(
            long.write_chunk("x".into()).await,
            Err(SourceWriteError::Length(n)) if n == data.len() + 1
        ));
        assert!(long.verify().is_err());
        let mut changed = data.clone();
        changed[FILE_PIECE] ^= 1;
        let mut wrong = begin().await.unwrap();
        for piece in changed.chunks(FILE_PIECE) {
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
        for piece in data.chunks(FILE_PIECE) {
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

    #[derive(Debug, Default)]
    struct Sent {
        parts: Vec<usize>,
        completed: bool,
        aborted: bool,
    }

    /// An object store that keeps parts until they are completed or removed.
    #[derive(Debug)]
    struct Cloud {
        sent: std::sync::Arc<std::sync::Mutex<Sent>>,
        refuse_part: bool,
        refuse_complete: bool,
    }

    fn refusal() -> object_store::Error {
        object_store::Error::Generic {
            store: "test",
            source: "refused".into(),
        }
    }

    #[async_trait]
    impl MultipartUpload for Cloud {
        fn put_part(&mut self, data: object_store::PutPayload) -> object_store::UploadPart {
            self.sent.lock().unwrap().parts.push(data.content_length());
            let refused = self.refuse_part;
            Box::pin(async move {
                if refused {
                    Err(refusal())
                } else {
                    Ok(())
                }
            })
        }
        async fn complete(&mut self) -> object_store::Result<object_store::PutResult> {
            if self.refuse_complete {
                return Err(refusal());
            }
            self.sent.lock().unwrap().completed = true;
            Ok(object_store::PutResult {
                e_tag: None,
                version: None,
                extensions: Default::default(),
            })
        }
        async fn abort(&mut self) -> object_store::Result<()> {
            self.sent.lock().unwrap().aborted = true;
            Ok(())
        }
    }

    #[tokio::test]
    async fn parts_of_an_unfinished_object_are_removed() {
        let memory = std::sync::Arc::new(object_store::memory::InMemory::new());
        let store = ObjectSourceStore::from_parts(memory, "s3", "s3://bucket".into());
        // SHA-256 of "abcd".
        let hash = "88d4266fd4e6338d13b845fcf289579d209c897823b9217da3e161936f031589";
        let key = SourceKey::new("demo", "evidence/table", hash).unwrap();
        let start = |refuse_part, refuse_complete| {
            let sent = std::sync::Arc::new(std::sync::Mutex::new(Sent::default()));
            let write: Box<dyn SourceWrite<'_> + '_> = Box::new(Parts {
                store: &store,
                key: &key,
                expected: 4,
                received: 0,
                stored: 0,
                hash: SourceHasher::default(),
                upload: Some(Box::new(Cloud {
                    sent: sent.clone(),
                    refuse_part,
                    refuse_complete,
                })),
            });
            (write, sent)
        };
        let state = |sent: &std::sync::Mutex<Sent>| {
            let sent = sent.lock().unwrap();
            (sent.completed, sent.aborted)
        };

        let (mut write, sent) = start(false, false);
        write.write_chunk("ab".into()).await.unwrap();
        write.write_chunk("cd".into()).await.unwrap();
        let ready = write.verify().unwrap();
        assert_eq!(state(&sent), (false, false));
        ready.finish().await.unwrap();
        tokio::task::yield_now().await;
        assert_eq!(state(&sent), (true, false));
        assert_eq!(sent.lock().unwrap().parts, [2, 2]);

        // A disconnect drops the write, before or after verification.
        let (mut write, sent) = start(false, false);
        write.write_chunk("abcd".into()).await.unwrap();
        drop(write.verify().unwrap());
        tokio::task::yield_now().await;
        assert_eq!(state(&sent), (false, true));
        let (mut write, sent) = start(false, false);
        write.write_chunk("abcx".into()).await.unwrap();
        assert!(write.verify().is_err());
        tokio::task::yield_now().await;
        assert_eq!(state(&sent), (false, true));

        // A part that the store refused can never become part of an object.
        let (mut write, sent) = start(true, false);
        assert!(write.write_chunk("abcd".into()).await.is_err());
        assert!(write.verify().is_err());
        tokio::task::yield_now().await;
        assert_eq!(state(&sent), (false, true));
        let (mut write, sent) = start(false, true);
        write.write_chunk("abcd".into()).await.unwrap();
        assert!(write.verify().unwrap().finish().await.is_err());
        assert_eq!(state(&sent), (false, true));
    }

    #[tokio::test]
    async fn a_large_object_keeps_its_media_type() {
        use object_store::ObjectStoreExt as _;
        let memory = std::sync::Arc::new(object_store::memory::InMemory::new());
        let mut store = ObjectSourceStore::from_parts(memory.clone(), "az", "https://x".into());
        store.attach_content_type = true;
        let data = vec![7; CLOUD_PIECE + 1];
        let mut hash = SourceHasher::default();
        hash.update(&data);
        let SourceDigest::Complete { sha256, .. } = hash.finish(data.len() as u64) else {
            unreachable!()
        };
        let key = SourceKey::new("demo", "large.pdf", &sha256).unwrap();
        let mut write = store
            .begin_write(&key, "application/pdf", data.len(), data.len())
            .await
            .unwrap();
        for piece in data.chunks(store.write_piece(data.len())) {
            write.write_chunk(piece.to_vec().into()).await.unwrap();
        }
        assert!(!store.exists(&key).await.unwrap());
        write.verify().unwrap().finish().await.unwrap();
        let path = ObjectSourceStore::object_path(&key).unwrap();
        let stored = memory.get(&path).await.unwrap();
        assert_eq!(
            stored
                .attributes
                .get(&object_store::Attribute::ContentType)
                .map(|v| v.as_ref()),
            Some("application/pdf")
        );
        assert!(stored.bytes().await.unwrap() == data);
    }
}
