// SPDX-License-Identifier: Apache-2.0
//! Keep the PostgreSQL admission wait outside the worker's execution budget.
//! Only the owner can publish readiness or authorize a later transfer.
use super::StageInput;
use crate::body_budget::staged::Staged;
use munarium_core::{
    sources::{
        SourceDigest, SourceHasher, SourceKey, SourceReadError, SourceReadResult, SourceReceiver,
        SourceStore, SOURCE_WINDOW,
    },
    KernelError,
};
use std::{
    io::{Read, Seek, Write},
    sync::Arc,
};
use tokio::{
    sync::Semaphore,
    task::spawn_blocking,
    time::{timeout_at, Instant},
};

// Bound entries in the original-read FIFO shared with ordinary downloads.
const READS: usize = 2;
static ORIGINAL_READS: Semaphore = Semaphore::const_new(READS);

pub(super) struct Prepared {
    source: Source,
    key: SourceKey,
    bytes: u64,
}

enum Source {
    Disk(Staged),
    Object(Arc<dyn SourceStore>),
}

pub(super) async fn prepare(input: StageInput<'_>) -> Result<Prepared, SourceReadError> {
    prepare_with(input, &ORIGINAL_READS).await
}

fn check_time(deadline: Instant) -> SourceReadResult {
    if Instant::now() >= deadline {
        return Err(SourceReadError::StageTimeout);
    }
    Ok(())
}

async fn prepare_with(
    input: StageInput<'_>,
    reads: &Semaphore,
) -> Result<Prepared, SourceReadError> {
    let StageInput {
        state,
        key,
        bytes,
        deadline,
    } = input;
    check_time(deadline)?;
    let store = state.source_store();
    let source = if store.backend_id() == "pg" {
        let disk = state
            .download_disk
            .reserve_compute(bytes)
            .ok_or(SourceReadError::Busy)?;
        timeout_at(deadline, async {
            let _permit = reads.acquire().await.map_err(|_| SourceReadError::Busy)?;
            check_time(deadline)?;
            let mut sink = Spool(Some(Staged::new(disk).await.map_err(|_| storage())?));
            // timeout_at can still poll the inner future after the deadline.
            check_time(deadline)?;
            let mut checked = Checked::new(&mut sink, bytes);
            let result = store.read_to(&key, bytes, &mut checked).await;
            checked.finish(result, &key).await?;
            Ok::<_, SourceReadError>(Source::Disk(sink.0.ok_or_else(storage)?))
        })
        .await
        .map_err(|_| SourceReadError::StageTimeout)??
    } else {
        // Current object backends need no admission permit. The caller will
        // recheck the immutable evidence reference before opening the stream.
        Source::Object(store.clone())
    };
    check_time(deadline)?;
    Ok(Prepared { source, key, bytes })
}

impl Prepared {
    #[cfg(test)]
    pub(super) fn for_object(store: Arc<dyn SourceStore>, key: SourceKey, bytes: u64) -> Self {
        Self {
            source: Source::Object(store),
            key,
            bytes,
        }
    }
    /// Consumed once after seal. The owner now enforces the run deadline.
    pub(super) async fn read_to(self, receiver: &mut dyn SourceReceiver) -> SourceReadResult {
        let mut checked = Checked::new(receiver, self.bytes);
        let result = match self.source {
            Source::Object(store) => store.read_to(&self.key, self.bytes, &mut checked).await,
            Source::Disk(file) => replay(file, self.bytes, &mut checked).await,
        };
        checked.finish(result, &self.key).await
    }
}

fn storage() -> KernelError {
    KernelError::Storage("evidence staging failed".into())
}

struct Spool(Option<Staged>);

#[async_trait::async_trait]
impl SourceReceiver for Spool {
    async fn receive(&mut self, _: u64, bytes: Vec<u8>) -> munarium_core::Result<()> {
        let file = self.0.take().ok_or_else(storage)?;
        self.0 = Some(
            file.update(move |f| f.write_all(&bytes))
                .await
                .map_err(|_| storage())?,
        );
        Ok(())
    }
}

async fn replay(mut file: Staged, len: u64, sink: &mut dyn SourceReceiver) -> SourceReadResult {
    let mut offset = 0;
    loop {
        // Each blocking read owns the reservation, even on cancellation.
        let (next, bytes) = spawn_blocking(move || {
            if offset == 0 {
                file.file.rewind().map_err(|_| storage())?;
            }
            let size = (len - offset).min(SOURCE_WINDOW as u64) as usize;
            let mut bytes = vec![0; size];
            file.file
                .read_exact(&mut bytes)
                .map_err(|e| match e.kind() {
                    std::io::ErrorKind::UnexpectedEof => SourceReadError::Integrity,
                    _ => storage().into(),
                })?;
            if offset + size as u64 == len
                && file.file.metadata().map_err(|_| storage())?.len() != len
            {
                return Err(SourceReadError::Integrity);
            }
            Ok((file, bytes))
        })
        .await
        .map_err(|_| storage())??;
        file = next;
        let end = offset + bytes.len() as u64;
        sink.receive(offset, bytes).await?;
        if end == len {
            return Ok(());
        }
        offset = end;
    }
}

// Object streams can split a window at any byte. Keep one window until
// the store also confirms EOF, even if the expected count was reached.
struct Checked<'a> {
    sink: &'a mut dyn SourceReceiver,
    len: u64,
    next: u64,
    hash: SourceHasher,
    last: Option<(u64, Vec<u8>)>,
    invalid: bool,
}

impl<'a> Checked<'a> {
    fn new(sink: &'a mut dyn SourceReceiver, len: u64) -> Self {
        Self {
            sink,
            len,
            next: 0,
            hash: SourceHasher::default(),
            last: None,
            invalid: false,
        }
    }

    async fn finish(self, result: SourceReadResult, key: &SourceKey) -> SourceReadResult {
        if self.invalid {
            return Err(SourceReadError::Integrity);
        }
        result?;
        match self.hash.finish(self.len) {
            SourceDigest::Complete { sha256, .. } if sha256 == key.content_hash => {}
            _ => return Err(SourceReadError::Integrity),
        }
        let (offset, bytes) = self.last.unwrap_or_default();
        self.sink.receive(offset, bytes).await?;
        Ok(())
    }
}

#[async_trait::async_trait]
impl SourceReceiver for Checked<'_> {
    async fn receive(&mut self, offset: u64, bytes: Vec<u8>) -> munarium_core::Result<()> {
        if offset != self.next
            || bytes.len() > SOURCE_WINDOW
            || bytes.len() as u64 > self.len - self.next
            || (bytes.is_empty() && (self.len != 0 || self.last.is_some()))
        {
            self.invalid = true;
            return Err(storage());
        }
        self.next += bytes.len() as u64;
        self.hash.update(&bytes);
        if let Some((start, previous)) = self.last.replace((offset, bytes)) {
            self.sink.receive(start, previous).await?;
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "staging_tests.rs"]
mod tests;
