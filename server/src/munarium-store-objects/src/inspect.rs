// SPDX-License-Identifier: Apache-2.0
//! What a store holds under one name, for a check that changes nothing.
use super::{ObjectPath, ObjectSourceStore};
use munarium_core::sources::{SourceDigest, SourceHasher};
use munarium_core::{KernelError, Result};
use object_store::ObjectStoreExt as _;
use std::future::poll_fn;

/// One ranged read. A digest of a large object makes several, so the time
/// limit of a request does not limit the size of the object.
const READ_BYTES: u64 = 8 * 1024 * 1024;

impl ObjectSourceStore {
    /// The store without a credential, such as `s3://bucket`.
    pub fn location(&self) -> &str {
        &self.uri_prefix
    }

    /// Whether the store answers a listing. Some stores answer "absent" for
    /// every name in a bucket that does not exist, and "forbidden" for an
    /// absent name if the caller may not list. Both show here.
    pub async fn answers(&self) -> Result<()> {
        let nowhere = ObjectPath::from("munarium-object-check/nothing-is-stored-here");
        let mut names = self.store.list(Some(&nowhere));
        match poll_fn(|cx| names.as_mut().poll_next(cx)).await {
            Some(Err(e)) => Err(KernelError::Storage(format!(
                "{} LIST: {e}",
                self.backend_id
            ))),
            _ => Ok(()),
        }
    }

    /// The size of the object, `None` if there is none.
    pub async fn stored_len(&self, name: &str) -> Result<Option<u64>> {
        match self.store.head(&ObjectPath::from(name)).await {
            Ok(meta) => Ok(Some(meta.size)),
            Err(object_store::Error::NotFound { .. }) => Ok(None),
            Err(e) => Err(self.inspect_err("HEAD", e)),
        }
    }

    /// The digest of an object of this size.
    pub async fn stored_digest(&self, name: &str, len: u64) -> Result<SourceDigest> {
        let path = ObjectPath::from(name);
        let mut hash = SourceHasher::default();
        let mut at = 0;
        while at < len {
            let end = len.min(at + READ_BYTES);
            let bytes = self
                .store
                .get_range(&path, at..end)
                .await
                .map_err(|e| self.inspect_err("GET", e))?;
            hash.update(&bytes);
            at = end;
        }
        Ok(hash.finish(len))
    }

    // The name can contain a customer's words. The caller names the row.
    fn inspect_err(&self, verb: &str, _: object_store::Error) -> KernelError {
        KernelError::Storage(format!("{} {verb} failed", self.backend_id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    #[tokio::test]
    async fn size_digest_and_absence_are_told_apart() {
        let inner = Arc::new(object_store::memory::InMemory::new());
        let store = ObjectSourceStore::from_parts(inner.clone(), "s3", "s3://bucket".into());
        store.answers().await.unwrap();
        // Longer than one read, so the digest spans two.
        let bytes = vec![7u8; READ_BYTES as usize + 3];
        inner
            .put(&ObjectPath::from("v1/a/part.bin"), bytes.clone().into())
            .await
            .unwrap();
        let len = store.stored_len("v1/a/part.bin").await.unwrap().unwrap();
        assert_eq!(len, bytes.len() as u64);
        let mut whole = SourceHasher::default();
        whole.update(&bytes);
        assert_eq!(
            store.stored_digest("v1/a/part.bin", len).await.unwrap(),
            whole.finish(len)
        );
        assert_eq!(store.stored_len("v1/a/absent").await.unwrap(), None);
    }

    /// The command runs on a restored store that must stay as it is.
    #[tokio::test]
    async fn a_look_creates_nothing_in_a_folder() {
        let dir = tempfile::tempdir().unwrap();
        let store = ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap();
        store.answers().await.unwrap();
        assert_eq!(store.stored_len("v1/a/part.bin").await.unwrap(), None);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }
}
