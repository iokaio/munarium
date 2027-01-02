// SPDX-License-Identifier: Apache-2.0
//! Immutable audit bodies. The caller supplies the authoritative installation,
//! range and tenant. Never derive an object path from a captured JSON value.

use super::ObjectSourceStore;
use bytes::Bytes;
use object_store::{path::Path, GetOptions, ObjectStore, PutMode, PutOptions, UpdateVersion};
use sha2::{Digest, Sha256};
use std::{future::poll_fn, ops::Range, sync::Arc, time::Duration};
use tokio::{sync::Semaphore, time::timeout};
use uuid::Uuid;

mod retirement;
pub use retirement::{Page, Sweep};
#[cfg(test)]
mod tests;

/// No provider messages or names from the object store enter the audit log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Configuration,
    InvalidGroup,
    Unavailable,
    Mismatch,
    SweepStopped,
}

type Result<T> = std::result::Result<T, Error>;

/// Inputs for an enabled destination. Leave the store absent for inline storage.
/// Times are per operation, except read_timeout which also bounds a whole page
/// at the caller. The caller holds the original captures under its audit budget.
#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub group_bytes: usize,
    pub memory_bytes: usize,
    pub concurrent_uploads: usize,
    pub collect: Duration,
    pub upload_timeout: Duration,
    pub read_timeout: Duration,
    pub recovery_window: Duration,
}

impl Settings {
    /// One collection window per group. Zero adds no delay. An operator
    /// can trade latency for fewer writes by increasing collect.
    pub fn new(
        group_bytes: usize,
        memory_bytes: usize,
        concurrent_uploads: usize,
        upload_timeout: Duration,
        read_timeout: Duration,
        recovery_window: Duration,
    ) -> Result<Self> {
        let settings = Self {
            group_bytes,
            memory_bytes,
            concurrent_uploads,
            collect: Duration::ZERO,
            upload_timeout,
            read_timeout,
            recovery_window,
        };
        settings.validate()?;
        Ok(settings)
    }

    /// Reserve room for the encoded object, a bounded verification read and
    /// its descriptors. The input buffers belong to the caller.
    fn validate(self) -> Result<()> {
        let required = self
            .group_bytes
            .checked_mul(3)
            .and_then(|n| n.checked_mul(self.concurrent_uploads));
        if self.group_bytes < size_of::<Body>()
            || self.group_bytes > isize::MAX as usize
            || self.concurrent_uploads == 0
            || self.concurrent_uploads > Semaphore::MAX_PERMITS
            || required.is_none_or(|n| n > self.memory_bytes)
            || self.read_timeout.is_zero()
            || self.upload_timeout.is_zero()
            || self.recovery_window <= self.read_timeout
            || self.collect >= self.upload_timeout
            || [self.read_timeout, self.upload_timeout, self.recovery_window]
                .iter()
                .any(|d| std::time::Instant::now().checked_add(*d).is_none())
        {
            return Err(Error::Configuration);
        }
        Ok(())
    }
}

/// One side of one audit row. Offsets and lengths refer to the serialized
/// bytes in the object. They are independent of the original HTTP byte count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Body {
    pub object: Uuid,
    pub object_bytes: u64,
    pub offset: u64,
    pub len: u64,
    pub sha256: [u8; 32],
}

pub struct AuditBodies {
    store: Arc<dyn ObjectStore>,
    installation: Uuid,
    settings: Settings,
    uploads: Semaphore,
}

impl AuditBodies {
    /// The backend must be dedicated to this installation. All cloud writes
    /// use read-back because PutResult supplies no confirmed SHA-256.
    pub fn new(
        backend: &ObjectSourceStore,
        installation: Uuid,
        settings: Settings,
    ) -> Result<Self> {
        settings.validate()?;
        if installation.is_nil() || !matches!(backend.backend_id, "s3" | "az" | "gcs" | "file") {
            return Err(Error::Configuration);
        }
        Ok(Self {
            store: backend.object_store(),
            installation,
            settings,
            uploads: Semaphore::new(settings.concurrent_uploads),
        })
    }

    pub fn settings(&self) -> Settings {
        self.settings
    }

    fn prefix(&self, range: Uuid) -> Result<Path> {
        if range.is_nil() {
            return Err(Error::InvalidGroup);
        }
        Ok(Path::from(format!("{}/{}", self.installation, range)))
    }

    fn key(&self, range: Uuid, tenant: &str, object: Uuid) -> Result<Path> {
        if tenant.is_empty() || object.is_nil() {
            return Err(Error::InvalidGroup);
        }
        let tenant = format!("{:x}", Sha256::digest(tenant.as_bytes()));
        Ok(self.prefix(range)?.join(tenant).join(object.to_string()))
    }

    /// Submit one tenant's ready group immediately. Collection, if enabled,
    /// happens before calling this method. No key is returned until verified.
    pub async fn write(&self, range: Uuid, tenant: &str, bodies: &[&[u8]]) -> Result<Vec<Body>> {
        timeout(
            self.settings.upload_timeout,
            self.upload(range, tenant, bodies, Uuid::new_v4()),
        )
        .await
        .map_err(|_| Error::Unavailable)?
    }

    async fn upload(
        &self,
        range: Uuid,
        tenant: &str,
        bodies: &[&[u8]],
        object: Uuid,
    ) -> Result<Vec<Body>> {
        let key = self.key(range, tenant, object)?;
        let limit = self.settings.group_bytes;
        if bodies.is_empty() || bodies.len() > limit / size_of::<Body>() {
            return Err(Error::InvalidGroup);
        }
        let total = bodies.iter().try_fold(0usize, |n, b| {
            if b.is_empty() || b.len() > limit - n {
                Err(Error::InvalidGroup)
            } else {
                Ok(n + b.len())
            }
        })?;
        let _permit = self
            .uploads
            .acquire()
            .await
            .map_err(|_| Error::Unavailable)?;
        let mut data = Vec::new();
        let mut refs = Vec::new();
        data.try_reserve_exact(total)
            .map_err(|_| Error::Unavailable)?;
        refs.try_reserve_exact(bodies.len())
            .map_err(|_| Error::Unavailable)?;
        for body in bodies {
            refs.push(Body {
                object,
                object_bytes: total as u64,
                offset: data.len() as u64,
                len: body.len() as u64,
                sha256: Sha256::digest(body).into(),
            });
            data.extend_from_slice(body);
        }
        let data = Bytes::from(data);
        self.store
            .put_opts(
                &key,
                data.clone().into(),
                PutOptions {
                    mode: PutMode::Create,
                    ..Default::default()
                },
            )
            .await
            .map_err(|_| Error::Unavailable)?;
        self.verify(&key, &data).await?;
        Ok(refs)
    }

    async fn verify(&self, key: &Path, data: &[u8]) -> Result<()> {
        let total = data.len() as u64;
        let (stored, _) = self.fetch(key, 0..total, total).await?;
        if data != stored {
            return Err(Error::Mismatch);
        }
        Ok(())
    }

    /// Limit the single requested body even when a descriptor is incorrect.
    /// The caller accounts for returned bytes until it releases its page.
    pub async fn read(
        &self,
        range: Uuid,
        tenant: &str,
        body: &Body,
        max_bytes: usize,
    ) -> Result<Vec<u8>> {
        let key = self.key(range, tenant, body.object)?;
        let end = body.offset.checked_add(body.len).ok_or(Error::Mismatch)?;
        if body.len == 0 || body.len > max_bytes as u64 || end > body.object_bytes {
            return Err(Error::Mismatch);
        }
        let (data, _) = timeout(
            self.settings.read_timeout,
            self.fetch(&key, body.offset..end, body.object_bytes),
        )
        .await
        .map_err(|_| Error::Unavailable)??;
        if <[u8; 32]>::from(Sha256::digest(&data)) != body.sha256 {
            return Err(Error::Mismatch);
        }
        Ok(data)
    }

    async fn fetch(
        &self,
        key: &Path,
        span: Range<u64>,
        total: u64,
    ) -> Result<(Vec<u8>, UpdateVersion)> {
        let size = usize::try_from(span.end - span.start).map_err(|_| Error::Mismatch)?;
        let opts = GetOptions::default().with_range(Some(span.clone()));
        let get = self
            .store
            .get_opts(key, opts)
            .await
            .map_err(|_| Error::Unavailable)?;
        if get.meta.size != total || get.range != span {
            return Err(Error::Mismatch);
        }
        let version = UpdateVersion {
            e_tag: get.meta.e_tag.clone(),
            version: get.meta.version.clone(),
        };
        let mut stream = get.into_stream();
        let mut data = Vec::new();
        data.try_reserve_exact(size)
            .map_err(|_| Error::Unavailable)?;
        while let Some(chunk) = poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            let chunk = chunk.map_err(|_| Error::Unavailable)?;
            if chunk.len() > size - data.len() {
                return Err(Error::Mismatch);
            }
            data.extend_from_slice(&chunk);
        }
        if data.len() != size {
            return Err(Error::Mismatch);
        }
        Ok((data, version))
    }
}
