// SPDX-License-Identifier: Apache-2.0
//! Where the bytes are, and what is there under one name.
use crate::config::SourceStoreConfig;
use crate::datastore_builds::{artifact_object_store, local_artifact_root};
use munarium_core::sources::{SourceDigest, SourceKey, SourceStore};
use munarium_core::{KernelError, Result};
use munarium_store_objects::ObjectSourceStore;
use munarium_store_pg::PgSourceStore;
use sqlx::PgPool;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Reads of a local file, beside the processor cache and not the file.
const FILE_READ: usize = 1024 * 1024;

#[derive(Debug, PartialEq)]
pub(super) enum Found {
    Nothing,
    Bytes { len: u64, sha256: Option<String> },
}

pub(super) enum Place {
    Database(PgSourceStore),
    /// The root is kept because opening a folder store would create it.
    Files(Arc<ObjectSourceStore>, PathBuf),
    Objects(Arc<ObjectSourceStore>),
}

fn folder(root: &str, what: &str) -> Result<PathBuf> {
    let path = PathBuf::from(root);
    if !path.is_dir() {
        return Err(KernelError::InvalidInput(format!(
            "{what} directory {root:?} does not exist; the check does not create it"
        )));
    }
    Ok(path)
}

impl Place {
    /// The store of originals and sealed evidence, as Server would open it.
    pub(super) fn originals(config: &SourceStoreConfig, pool: &PgPool) -> Result<Self> {
        use SourceStoreConfig as S;
        let bucket = match config {
            S::Pg => return Ok(Self::Database(PgSourceStore::new(pool.clone()))),
            S::Mem => {
                return Err(KernelError::InvalidInput(
                    "originals in memory cannot be checked".into(),
                ))
            }
            S::File { root } => {
                let path = folder(root, "the originals")?;
                return Ok(Self::Files(Arc::new(ObjectSourceStore::local(root)?), path));
            }
            S::Azure { container, .. } => container,
            S::S3 { bucket, .. } | S::Gcs { bucket, .. } => bucket,
        };
        artifact_object_store(config, bucket).map(Self::Objects)
    }

    pub(super) fn search_artifacts(config: &SourceStoreConfig) -> Result<Self> {
        let var =
            |name: &str, default: &str| std::env::var(name).unwrap_or_else(|_| default.into());
        match var("MUNARIUM_DATASTORE_ARTIFACT_STORE", "file").as_str() {
            "file" => {
                let root = local_artifact_root()?;
                let path = folder(&root, "the search artifact")?;
                Ok(Self::Files(
                    Arc::new(ObjectSourceStore::local(&root)?),
                    path,
                ))
            }
            "az" | "s3" | "gcs" => {
                let bucket = var("MUNARIUM_DATASTORE_ARTIFACT_CONTAINER", "indexes");
                artifact_object_store(config, &bucket).map(Self::Objects)
            }
            other => Err(KernelError::InvalidInput(format!(
                "MUNARIUM_DATASTORE_ARTIFACT_STORE must be file|az|s3|gcs, got {other:?}"
            ))),
        }
    }

    /// What a row records for an original in this store.
    pub(super) fn backend(&self) -> &'static str {
        match self {
            Self::Database(_) => "pg",
            Self::Files(store, _) | Self::Objects(store) => store.backend_id(),
        }
    }

    /// Without a credential. A report belongs to one pair of stores.
    pub(super) fn location(&self) -> String {
        match self {
            Self::Database(_) => "pg".into(),
            Self::Files(store, _) | Self::Objects(store) => store.location().into(),
        }
    }

    pub(super) async fn answers(&self) -> Result<()> {
        match self {
            Self::Database(_) => Ok(()),
            Self::Files(_, root) => std::fs::read_dir(root)
                .map(drop)
                .map_err(|e| KernelError::Storage(format!("directory: {}", e.kind()))),
            Self::Objects(store) => store.answers().await,
        }
    }

    /// An original or sealed evidence. `want` is the size that the row names.
    pub(super) async fn original(&self, key: &SourceKey, want: u64, digest: bool) -> Result<Found> {
        let store: &dyn SourceStore = match self {
            Self::Database(store) => store,
            Self::Files(store, _) | Self::Objects(store) => store.as_ref(),
        };
        // Past the end, a window gives the size and no bytes.
        let len = match store.read_window(key, want).await {
            Ok((len, _)) => len,
            Err(KernelError::NotFound { .. }) => return Ok(Found::Nothing),
            Err(e) => return Err(e),
        };
        if !digest || len != want {
            return Ok(Found::Bytes { len, sha256: None });
        }
        match store.digest(key).await {
            Ok(digest) => found(digest),
            Err(KernelError::NotFound { .. }) => Ok(Found::Nothing),
            Err(e) => Err(e),
        }
    }

    /// One component of a search artifact under its prefix.
    pub(super) async fn component(
        &self,
        prefix: &str,
        component: &str,
        want: u64,
        digest: bool,
    ) -> Result<Found> {
        let component = munarium_datastore::verify::normalize_component_path(component)
            .map_err(|_| KernelError::InvalidInput("component path".into()))?;
        let name = format!("{}/{component}", prefix.trim_matches('/'));
        if name.split('/').any(|part| matches!(part, "" | "." | "..")) {
            return Err(KernelError::InvalidInput("artifact prefix".into()));
        }
        let store = match self {
            Self::Files(_, root) => {
                let path = root.join(name);
                return tokio::task::spawn_blocking(move || file(&path, want, digest))
                    .await
                    .map_err(|_| KernelError::Storage("reading a file stopped".into()))?;
            }
            Self::Objects(store) => store,
            Self::Database(_) => {
                return Err(KernelError::Storage("no store of search artifacts".into()))
            }
        };
        match store.stored_len(&name).await? {
            None => Ok(Found::Nothing),
            Some(len) if digest && len == want => found(store.stored_digest(&name, len).await?),
            Some(len) => Ok(Found::Bytes { len, sha256: None }),
        }
    }
}

fn found(digest: SourceDigest) -> Result<Found> {
    match digest {
        SourceDigest::Complete { bytes_len, sha256 } => Ok(Found::Bytes {
            len: bytes_len,
            sha256: Some(sha256),
        }),
        SourceDigest::Incomplete(_) => Err(KernelError::Storage("the read ended early".into())),
    }
}

/// Server writes these files under their plain names, without the escapes
/// that the client of an object store would add.
fn file(path: &Path, want: u64, digest: bool) -> Result<Found> {
    let failed = |e: std::io::Error| KernelError::Storage(format!("file: {}", e.kind()));
    let meta = match std::fs::metadata(path) {
        Ok(meta) if meta.is_file() => meta,
        Ok(_) => return Ok(Found::Nothing),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(Found::Nothing)
        }
        Err(e) => return Err(failed(e)),
    };
    if !digest || meta.len() != want {
        return Ok(Found::Bytes {
            len: meta.len(),
            sha256: None,
        });
    }
    let mut file = std::fs::File::open(path).map_err(failed)?;
    let mut hash = munarium_core::sources::SourceHasher::default();
    let mut buffer = vec![0; FILE_READ];
    loop {
        match file.read(&mut buffer).map_err(failed)? {
            0 => return found(hash.finish(want)),
            n => hash.update(&buffer[..n]),
        }
    }
}
