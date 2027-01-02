// SPDX-License-Identifier: Apache-2.0
//! A move owns a whole bucket or container. The root marker cannot
//! collide with any tenant-prefixed SourceKey.
use super::{ObjectPath, ObjectSourceStore, PutOptions, PutPayload};
use munarium_core::{KernelError, Result};
use object_store::{ObjectStoreExt as _, PutMode};
use std::future::{poll_fn, Future};

pub const MARKER: &str = "munarium-original-move";

fn failed<E>(_: E) -> KernelError {
    KernelError::Storage("cannot verify the original move destination".into())
}

impl ObjectSourceStore {
    /// A complete listing includes the destination marker. For a file root
    /// check the directory itself because normal listings hide staged uploads.
    pub async fn retired_store_empty(&self) -> Result<bool> {
        let mut keys = self.store.list(None);
        match poll_fn(|cx| keys.as_mut().poll_next(cx)).await {
            None => Ok(true),
            Some(Ok(_)) => Ok(false),
            Some(Err(e)) => Err(failed(e)),
        }
    }

    /// LocalFileSystem publishes a PUT by renaming a sibling named
    /// <destination>#<number>. A crash can leave that sibling behind.
    pub fn retired_file_absent(
        root: &str,
        key: &munarium_core::sources::SourceKey,
    ) -> Result<bool> {
        let local = object_store::local::LocalFileSystem::new_with_prefix(root).map_err(failed)?;
        let path = local
            .path_to_filesystem(&Self::object_path(key)?)
            .map_err(failed)?;
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| failed(()))?;
        let dir = path.parent().ok_or_else(|| failed(()))?;
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound
                    && std::path::Path::new(root).is_dir() =>
            {
                return Ok(true)
            }
            Err(e) => return Err(failed(e)),
        };
        let prefix = format!("{name}#");
        for entry in entries {
            let basename = entry.map_err(failed)?.file_name();
            let basename = basename.to_str().ok_or_else(|| failed(()))?;
            if basename == name
                || basename
                    .strip_prefix(&prefix)
                    .is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
            {
                return Ok(false);
            }
        }
        Ok(true)
    }

    pub async fn has_move_marker(&self) -> Result<bool> {
        match self.store.head(&ObjectPath::from(MARKER)).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(failed(e)),
        }
    }

    /// Create exclusively. A retry after an uncertain PUT reads the marker.
    pub async fn check_move_target(&self, marker: &str, initialize: bool) -> Result<()> {
        let path = ObjectPath::from(MARKER);
        let result = match self.store.get(&path).await {
            Ok(r) => r,
            Err(object_store::Error::NotFound { .. }) if initialize => {
                let mut keys = self.store.list(None);
                if poll_fn(|cx| keys.as_mut().poll_next(cx)).await.is_some() {
                    return Err(failed(()));
                }
                self.store
                    .put_opts(
                        &path,
                        PutPayload::from(marker.as_bytes().to_vec()),
                        PutOptions {
                            mode: PutMode::Create,
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(failed)?;
                self.store.get(&path).await.map_err(failed)?
            }
            Err(e) => return Err(failed(e)),
        };
        if result.meta.size != marker.len() as u64
            || result.bytes().await.map_err(failed)?.as_ref() != marker.as_bytes()
        {
            return Err(failed(()));
        }
        Ok(())
    }

    /// Report every key except the marker, including unrecognised objects.
    pub async fn visit_move_keys<F, Fut>(&self, mut visit: F) -> Result<()>
    where
        F: FnMut(Vec<String>) -> Fut,
        Fut: Future<Output = bool>,
    {
        let mut keys = self.store.list(None);
        let mut batch = Vec::new();
        while let Some(item) = poll_fn(|cx| keys.as_mut().poll_next(cx)).await {
            let key = item.map_err(failed)?.location.to_string();
            if key != MARKER {
                batch.push(key);
            }
            if batch.len() == 512 && !visit(std::mem::take(&mut batch)).await {
                return Err(failed(()));
            }
        }
        if !batch.is_empty() && !visit(batch).await {
            return Err(failed(()));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_core::sources::{SourceKey, SourceStore};
    use std::sync::Arc;

    #[test]
    fn staged_file_is_still_an_outstanding_copy() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_str().unwrap();
        let path = dir.path().join("demo");
        std::fs::create_dir(&path).unwrap();
        let key = SourceKey::new("demo", "original", "").unwrap();
        std::fs::write(path.join("original#1"), b"unfinished").unwrap();
        assert!(!ObjectSourceStore::retired_file_absent(root, &key).unwrap());
        std::fs::remove_file(path.join("original#1")).unwrap();
        assert!(ObjectSourceStore::retired_file_absent(root, &key).unwrap());
    }

    #[tokio::test]
    async fn marker_identifies_a_dedicated_destination() {
        let store = ObjectSourceStore::from_parts(
            Arc::new(object_store::memory::InMemory::new()),
            "s3",
            "test".into(),
        );
        assert!(store.check_move_target("one", false).await.is_err());
        store.check_move_target("one", true).await.unwrap();
        store.check_move_target("one", false).await.unwrap();
        assert!(store.check_move_target("two", true).await.is_err());
        store
            .put(
                &SourceKey::new("demo", "a", "").unwrap(),
                "text/plain",
                b"extra",
            )
            .await
            .unwrap();
        let mut names = Vec::new();
        store
            .visit_move_keys(|batch| {
                names.extend(batch);
                std::future::ready(true)
            })
            .await
            .unwrap();
        assert_eq!(names, ["demo/a"]);
    }
}
