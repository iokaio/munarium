// SPDX-License-Identifier: Apache-2.0
//! Verify the exact stored revision before releasing any part of it. Keep
//! only the requested interval in an anonymous file, owned by the response.
use super::{damaged, unavailable, ApiError};
use crate::body_budget::{Budget, Reservation};
use munarium_core::{
    sources::{
        SourceDigest, SourceHasher, SourceKey, SourceReadError, SourceReceiver, SourceStore,
        SOURCE_WINDOW,
    },
    KernelError,
};
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    future::Future,
    io::{self, Read, Seek, Write},
    ops::Range,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::task::{spawn_blocking, JoinHandle};

// Fields drop in order. Even an in-flight filesystem call owns both the
// handle and its reservation until the call finishes and the handle closes.
struct Staged {
    file: File,
    _disk: Reservation,
}

impl Staged {
    async fn create(pool: &Arc<Budget>, size: u64) -> Result<Self, ApiError> {
        let disk = pool.reserve(usize::try_from(size).map_err(|_| unavailable())?)?;
        spawn_blocking(move || {
            Ok(Self {
                file: tempfile::tempfile().map_err(|_| unavailable())?,
                _disk: disk,
            })
        })
        .await
        .map_err(|_| unavailable())?
    }

    async fn update(
        mut self,
        action: impl FnOnce(&mut File) -> io::Result<()> + Send + 'static,
    ) -> Result<Self, ApiError> {
        spawn_blocking(move || {
            action(&mut self.file).map_err(|_| unavailable())?;
            Ok(self)
        })
        .await
        .map_err(|_| unavailable())?
    }
}

enum Reader {
    Ready(Staged),
    Reading(JoinHandle<io::Result<(Staged, Vec<u8>)>>),
    Closed,
}

pub(super) struct Verified {
    reader: Reader,
    remaining: u64,
    sent: Sha256,
    pub digest: String,
}

// The sink never owns a public response. Only a complete and verified
// read can turn the private file into a Reader.
struct Selection {
    file: Option<Staged>,
    full: SourceHasher,
    selected: Option<Sha256>,
    part: Range<u64>,
    len: u64,
    next: u64,
    invalid: bool,
}

fn at_capacity(document_bytes: u64, phase: &'static str) -> ApiError {
    tracing::warn!(parent: None, document_bytes, phase, "original read reached its time limit");
    ApiError::Custom(super::CustomError::overloaded())
}

fn staging_error() -> KernelError {
    KernelError::Storage("original staging failed".into())
}

#[async_trait::async_trait]
impl SourceReceiver for Selection {
    async fn receive(&mut self, offset: u64, bytes: Vec<u8>) -> munarium_core::Result<()> {
        if offset != self.next
            || bytes.len() > SOURCE_WINDOW
            || bytes.len() as u64 > self.len - self.next
        {
            self.invalid = true;
            return Err(staging_error());
        }
        self.next += bytes.len() as u64;
        self.full.update(&bytes);
        let start = self.part.start.max(offset);
        let end = self.part.end.min(self.next);
        if start < end {
            let range = (start - offset) as usize..(end - offset) as usize;
            if let Some(selected) = self.selected.as_mut() {
                selected.update(&bytes[range.clone()]);
            }
            let file = self.file.take().ok_or_else(staging_error)?;
            self.file = Some(
                file.update(move |f| f.write_all(&bytes[range]))
                    .await
                    .map_err(|_| staging_error())?,
            );
        }
        Ok(())
    }
}

impl Verified {
    pub async fn open(
        store: &dyn SourceStore,
        key: &SourceKey,
        len: u64,
        part: Range<u64>,
        pool: &Arc<Budget>,
    ) -> Result<Self, ApiError> {
        let remaining = part.end - part.start;
        let mut selection = Selection {
            file: Some(Staged::create(pool, remaining).await?),
            full: SourceHasher::default(),
            selected: (remaining != len).then(Sha256::new),
            part,
            len,
            next: 0,
            invalid: false,
        };
        let result = store.read_to(key, len, &mut selection).await;
        if selection.invalid {
            return Err(damaged());
        }
        result.map_err(|error| match error {
            SourceReadError::Busy => at_capacity(len, "admission"),
            SourceReadError::StageTimeout => at_capacity(len, "staging"),
            SourceReadError::Integrity => damaged(),
            SourceReadError::Store(error) => super::read_error(error),
        })?;
        let SourceDigest::Complete { sha256, .. } = selection.full.finish(len) else {
            return Err(damaged());
        };
        if sha256 != key.content_hash {
            return Err(damaged());
        }
        let digest = selection
            .selected
            .map(|hash| hex::encode(hash.finalize()))
            .unwrap_or(sha256);
        let file = selection
            .file
            .ok_or_else(unavailable)?
            .update(|f| f.rewind())
            .await?;
        Ok(Self {
            reader: Reader::Ready(file),
            remaining,
            sent: Sha256::new(),
            digest,
        })
    }
}

// No producer task or queue. Only the next requested chunk can be in flight.
// Withhold the last fragment on a short or changed staging read.
impl tokio_stream::Stream for Verified {
    type Item = io::Result<bytes::Bytes>;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let mut read = match std::mem::replace(&mut self.reader, Reader::Closed) {
            Reader::Closed => return Poll::Ready(None),
            Reader::Reading(read) => read,
            Reader::Ready(_) if self.remaining == 0 => return Poll::Ready(None),
            Reader::Ready(mut file) => {
                let size = self.remaining.min(SOURCE_WINDOW as u64) as usize;
                spawn_blocking(move || {
                    let mut bytes = vec![0; size];
                    file.file.read_exact(&mut bytes)?;
                    Ok((file, bytes))
                })
            }
        };
        let (file, bytes) = match Pin::new(&mut read).poll(cx) {
            Poll::Pending => {
                self.reader = Reader::Reading(read);
                return Poll::Pending;
            }
            Poll::Ready(Ok(Ok(part))) => part,
            Poll::Ready(_) => {
                return Poll::Ready(Some(Err(io::Error::other("original read interrupted"))))
            }
        };
        self.remaining -= bytes.len() as u64;
        self.sent.update(&bytes);
        if self.remaining > 0 {
            self.reader = Reader::Ready(file);
        } else if hex::encode(self.sent.clone().finalize()) != self.digest {
            return Poll::Ready(Some(Err(io::Error::other("original digest mismatch"))));
        }
        Poll::Ready(Some(Ok(bytes.into())))
    }
}

pub(super) fn select(value: &str, len: u64) -> Option<Range<u64>> {
    let (unit, bounds) = value.split_once('=')?;
    if len == 0 || !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (a, b) = bounds.split_once('-')?;
    let number = |n: &str| {
        n.bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| n.parse::<u64>().ok())
            .flatten()
    };
    let (start, end) = if a.is_empty() {
        (len.saturating_sub(number(b)?), len)
    } else {
        (
            number(a)?,
            if b.is_empty() {
                len
            } else {
                number(b)?.saturating_add(1).min(len)
            },
        )
    };
    (start < end).then_some(start..end)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio_stream::StreamExt;

    #[tokio::test]
    async fn a_short_or_changed_staged_file_never_completes() {
        for bytes in [b"ab".as_slice(), b"abd"] {
            let pool = Budget::disk(Some("3")).unwrap();
            let mut file = Staged::create(&pool, 3).await.unwrap();
            file.file.write_all(bytes).unwrap();
            file.file.rewind().unwrap();
            let mut body = Verified {
                reader: Reader::Ready(file),
                remaining: 3,
                sent: Sha256::new(),
                digest: hex::encode(Sha256::digest(b"abc")),
            };
            let mut delivered = 0;
            loop {
                match body.next().await {
                    Some(Ok(chunk)) => delivered += chunk.len(),
                    Some(Err(_)) => break,
                    None => panic!("damaged file appeared complete"),
                }
            }
            assert!(delivered < 3);
            assert!(body.next().await.is_none());
            assert_eq!(pool.current.load(std::sync::atomic::Ordering::Relaxed), 0);
        }
    }

    #[tokio::test]
    async fn download_disk_counts_only_the_selected_interval_and_releases_on_disconnect() {
        let store = munarium_store_mem::MemSourceStore::new();
        let bytes = vec![7; SOURCE_WINDOW + 1];
        let len = bytes.len() as u64;
        let key = SourceKey::new("t", "source", &hex::encode(Sha256::digest(&bytes))).unwrap();
        store.put(&key, "text/plain", &bytes).await.unwrap();
        let pool = Budget::disk(Some(&len.to_string())).unwrap();
        let open = |part| Verified::open(&store, &key, len, part, &pool);
        let mut selected = open(0..1).await.unwrap();
        assert!(matches!(open(0..len).await, Err(ApiError::Custom(e)) if e.slug == "overloaded"));
        assert_eq!(&selected.next().await.unwrap().unwrap()[..], &[7]);
        let mut full = open(0..len).await.unwrap();
        assert_eq!(full.next().await.unwrap().unwrap().len(), SOURCE_WINDOW);
        assert!(matches!(open(1..2).await,Err(ApiError::Custom(e)) if e.slug == "overloaded"));
        drop(full);
        let mut retry = open(0..len).await.unwrap();
        assert_eq!(retry.next().await.unwrap().unwrap().len(), SOURCE_WINDOW);
        assert_eq!(retry.next().await.unwrap().unwrap().len(), 1);
        assert!(retry.next().await.is_none());
        store
            .put(&key, "text/plain", &vec![0; bytes.len()])
            .await
            .unwrap();
        assert!(
            matches!(open(0..len).await, Err(ApiError::Custom(e)) if e.slug == "evidence-hash-mismatch")
        );
        store.put(&key, "text/plain", &bytes).await.unwrap();
        assert!(open(0..len).await.is_ok());
    }

    #[tokio::test]
    async fn download_disk_default_floor_and_competing_readers() {
        use std::sync::atomic::Ordering::Relaxed;
        let default = Budget::disk(None).unwrap();
        let size = 256 * 1024 * 1024;
        assert_eq!(default.limit, (512 * size) as u64);
        assert_eq!(
            default.limit,
            munarium_limits::Limit::PlaneRequests.default_value()
                * munarium_limits::Limit::UploadBytes.max()
        );
        let slots: Vec<_> = (0..512).map(|_| default.reserve(size).unwrap()).collect();
        assert!(default.reserve(1).is_err());
        drop(slots);
        assert_eq!(default.current.load(Relaxed), 0);
        for invalid in ["0", "-5", "1MiB"] {
            assert!(Budget::disk(Some(invalid)).is_err());
        }

        let pool = Budget::disk(Some("9")).unwrap();
        let mut jobs = tokio::task::JoinSet::new();
        for _ in 0..32 {
            let disk = pool.clone();
            jobs.spawn(async move { Staged::create(&disk, 3).await });
        }
        let mut held = vec![];
        while let Some(result) = jobs.join_next().await {
            match result.unwrap() {
                Ok(file) => held.push(file),
                Err(ApiError::Custom(e)) => {
                    assert_eq!(e.slug, "overloaded");
                    assert!(e.detail.contains("download.disk_bytes"));
                }
                _ => panic!("unexpected staging error"),
            }
        }
        assert_eq!(held.len(), 3);
        assert_eq!(pool.current.load(Relaxed), 9);
        assert_eq!(pool.peak.load(Relaxed), 9);
        assert_eq!(pool.refusals.load(Relaxed), 29);
        drop(held);
        assert_eq!(pool.current.load(Relaxed), 0);
    }

    #[tokio::test]
    async fn download_disk_keeps_cancelled_operations_charged_until_close() {
        use std::sync::atomic::Ordering::Relaxed;
        let pool = Budget::disk(Some("1")).unwrap();
        let file = Staged::create(&pool, 1).await.unwrap();
        let (started, ready) = tokio::sync::oneshot::channel();
        let (release, waiting) = std::sync::mpsc::channel();
        let job = tokio::spawn(file.update(move |f| {
            started.send(()).unwrap();
            waiting
                .recv_timeout(std::time::Duration::from_secs(10))
                .unwrap();
            f.write_all(b"x")
        }));
        ready.await.unwrap();
        job.abort();
        assert!(matches!(job.await,Err(e) if e.is_cancelled()));
        assert_eq!(pool.current.load(Relaxed), 1);
        assert!(pool.reserve(1).is_err());
        release.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while pool.current.load(Relaxed) != 0 {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        let file = Staged::create(&pool, 1).await.unwrap();
        assert!(file
            .update(|_| Err(io::Error::other("write failed")))
            .await
            .is_err());
        assert_eq!(pool.current.load(Relaxed), 0);
        let file = Staged::create(&pool, 1).await.unwrap();
        assert!(file.update(|_| panic!("test unwind")).await.is_err());
        assert_eq!(pool.current.load(Relaxed), 0);
    }
    #[tokio::test]
    async fn range_verification_checks_the_tail_before_returning_a_slice() {
        use std::sync::atomic::Ordering::Relaxed;
        let store = munarium_store_mem::MemSourceStore::new();
        let mut bytes = vec![7; 2 * SOURCE_WINDOW + 1];
        let len = bytes.len() as u64;
        bytes[SOURCE_WINDOW - 1..SOURCE_WINDOW + 2].copy_from_slice(b"abc");
        let key = SourceKey::new("t", "source", &hex::encode(Sha256::digest(&bytes))).unwrap();
        let pool = Budget::disk(Some("3")).unwrap();
        let start = SOURCE_WINDOW as u64 - 1;
        let open = || Verified::open(&store, &key, len, start..start + 3, &pool);

        // The selected bytes are intact. Only the later, unselected window changed.
        bytes[2 * SOURCE_WINDOW] ^= 1;
        store.put(&key, "text/plain", &bytes).await.unwrap();
        assert!(
            matches!(open().await, Err(ApiError::Custom(e)) if e.slug == "evidence-hash-mismatch")
        );
        assert_eq!(pool.current.load(Relaxed), 0);

        bytes[2 * SOURCE_WINDOW] ^= 1;
        store.put(&key, "text/plain", &bytes).await.unwrap();
        let mut response = open().await.unwrap();
        assert_eq!(response.digest, hex::encode(Sha256::digest(b"abc")));
        assert_eq!(pool.current.load(Relaxed), 3);
        assert_eq!(&response.next().await.unwrap().unwrap()[..], b"abc");
        assert!(response.next().await.is_none());
        assert_eq!(pool.current.load(Relaxed), 0);
    }

    #[derive(Clone, Copy)]
    enum Delivery<'a> {
        Original,
        Available(&'a tokio::sync::Semaphore),
        Truncated,
        WrongOffset,
        Timeout,
        Revoked,
    }

    #[async_trait::async_trait]
    impl SourceStore for Delivery<'_> {
        async fn put(&self, _: &SourceKey, _: &str, _: &[u8]) -> munarium_core::Result<String> {
            unreachable!()
        }
        async fn get(&self, _: &SourceKey) -> munarium_core::Result<Vec<u8>> {
            panic!("original download requested the whole object")
        }
        async fn read_window(
            &self,
            _: &SourceKey,
            _: u64,
        ) -> munarium_core::Result<(u64, Vec<u8>)> {
            panic!("original download requested a separate window")
        }
        async fn read_to(
            &self,
            _: &SourceKey,
            len: u64,
            sink: &mut dyn munarium_core::sources::SourceReceiver,
        ) -> munarium_core::sources::SourceReadResult {
            use munarium_core::sources::SourceReadError;
            assert_eq!(len, 5);
            let _budget = if let Self::Available(bytes) = self {
                Some(
                    bytes
                        .try_acquire_many(len as u32)
                        .map_err(|_| SourceReadError::Busy)?,
                )
            } else {
                None
            };
            sink.receive(0, b"ab".to_vec()).await?;
            if matches!(self, Self::Timeout) {
                return Err(SourceReadError::StageTimeout);
            }
            if matches!(self, Self::Truncated) {
                return Ok(());
            }
            let offset = if matches!(self, Self::WrongOffset) {
                3
            } else {
                2
            };
            sink.receive(offset, b"cde".to_vec()).await?;
            if matches!(self, Self::Revoked) {
                return Err(munarium_store_pg::source_retention::denied().into());
            }
            Ok(())
        }
        async fn exists(&self, _: &SourceKey) -> munarium_core::Result<bool> {
            unreachable!()
        }
        async fn delete(&self, _: &SourceKey) -> munarium_core::Result<()> {
            unreachable!()
        }
        fn backend_id(&self) -> &'static str {
            "test"
        }
    }

    #[tokio::test]
    async fn range_verification_uses_one_read_and_withholds_failed_stages() {
        use axum::response::IntoResponse;
        use std::sync::atomic::Ordering::Relaxed;
        let key = SourceKey::new("t", "original", &hex::encode(Sha256::digest(b"abcde"))).unwrap();
        let pool = Budget::disk(Some("2")).unwrap();
        let allowance = tokio::sync::Semaphore::new(5);
        let pending = allowance.acquire().await.unwrap();
        let store = Delivery::Available(&allowance);
        for (store, status) in [
            (store, 503),
            (Delivery::Timeout, 503),
            (Delivery::Revoked, 410),
            (Delivery::WrongOffset, 409),
            (Delivery::Truncated, 409),
        ] {
            let Err(error) = Verified::open(&store, &key, 5, 1..2, &pool).await else {
                panic!("released an unverified stage");
            };
            let response = error.into_response();
            assert_eq!(response.status(), status);
            if status == 503 {
                assert_eq!(response.headers()["retry-after"], "1");
                let body = axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap();
                let problem: serde_json::Value = serde_json::from_slice(&body).unwrap();
                assert!(problem["type"].as_str().unwrap().ends_with("/overloaded"));
                assert_eq!(problem["retryable"], true);
                assert_eq!(problem["retry_action"], "repeat");
            }
            assert_eq!(pool.current.load(Relaxed), 0);
        }
        // One byte of disk does not reduce the byte allowance required for the full read.
        drop(pending);
        let mut retry = Verified::open(&store, &key, 5, 1..2, &pool).await.unwrap();
        assert_eq!(pool.current.load(Relaxed), 1);
        assert_eq!(&retry.next().await.unwrap().unwrap()[..], b"b");
        assert!(retry.next().await.is_none());
        let mut body = Verified::open(&Delivery::Original, &key, 5, 1..3, &pool)
            .await
            .unwrap();
        assert_eq!(&body.next().await.unwrap().unwrap()[..], b"bc");
        assert!(body.next().await.is_none());
        assert_eq!(pool.current.load(Relaxed), 0);
    }
}
