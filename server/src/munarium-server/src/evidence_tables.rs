// SPDX-License-Identifier: Apache-2.0
//! Verified evidence tables in memory. Each table is loaded once however many
//! readers ask for it, and different tables load at the same time. Callers
//! check authorization, ask for room and record the access for every reader
//! before it joins: a table that is present or arriving says nothing about who
//! may see it.

use crate::body_budget::{Budget, Reservation};
use crate::error::{ApiError, CustomError};
use munarium_core::byte_lru::ByteLru;
use munarium_core::evidence::EvidenceManifest;
use munarium_core::evidence_csv::VerifiedCsvTable;
use munarium_core::sources::{SourceKey, SourceStore};
use munarium_core::KernelError;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::{watch, Semaphore};

type ApiResult<T> = Result<T, ApiError>;
type Loaded = ApiResult<Arc<EvidenceTable>>;

/// A verified table. One that the cache did not take keeps the request memory
/// of its load until the last reader has finished with it.
pub(crate) struct EvidenceTable {
    table: VerifiedCsvTable,
    _memory: Option<Reservation>,
}

impl std::ops::Deref for EvidenceTable {
    type Target = VerifiedCsvTable;
    fn deref(&self) -> &VerifiedCsvTable {
        &self.table
    }
}

pub(crate) struct EvidenceTables {
    tables: Mutex<Tables>,
    // Verification and parsing use a processor each.
    parsing: Arc<Semaphore>,
}

struct Tables {
    kept: ByteLru<SourceKey, Arc<EvidenceTable>>,
    loading: HashMap<SourceKey, Loading>,
    loads: u64,
}

struct Loading {
    id: u64,
    // Only readers hold receivers, so the load ends when the last one leaves.
    result: watch::Sender<Option<Loaded>>,
}

/// What one reader waits for. Dropping it leaves the load to the others.
pub(crate) enum TableRead {
    Kept(Arc<EvidenceTable>),
    Loading(watch::Receiver<Option<Loaded>>),
}

impl TableRead {
    pub(crate) async fn table(self) -> Loaded {
        let mut result = match self {
            Self::Kept(table) => return Ok(table),
            Self::Loading(result) => result,
        };
        let value = result.wait_for(Option::is_some).await;
        value
            .ok()
            .and_then(|value| value.clone())
            .unwrap_or_else(|| {
                Err(
                    KernelError::Storage("evidence table load ended without a result".into())
                        .into(),
                )
            })
    }
}

impl EvidenceTables {
    pub(crate) fn new(cache_bytes: usize) -> Arc<Self> {
        let processors = std::thread::available_parallelism().map_or(1, usize::from);
        Arc::new(Self {
            tables: Mutex::new(Tables {
                kept: ByteLru::new(cache_bytes),
                loading: HashMap::new(),
                loads: 0,
            }),
            parsing: Arc::new(Semaphore::new(processors)),
        })
    }

    /// Tables kept now, and the bytes charged for them.
    pub(crate) fn occupancy(&self) -> (usize, usize) {
        let tables = self.tables();
        (tables.kept.len(), tables.kept.bytes())
    }

    fn tables(&self) -> MutexGuard<'_, Tables> {
        self.tables.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The table, if it is at hand.
    pub(crate) fn present(&self, key: &SourceKey) -> Option<Arc<EvidenceTable>> {
        self.tables().kept.get(key).cloned()
    }

    /// Request memory for a load of this table, for the stored bytes and the
    /// table beside them. None while the table is present or arriving. A full
    /// pool refuses unless `admitted` says that the operation has been let in
    /// already. Nothing is read yet.
    pub(crate) fn room(
        &self,
        memory: &Arc<Budget>,
        key: &SourceKey,
        manifest: &EvidenceManifest,
        admitted: bool,
    ) -> Result<Option<Reservation>, CustomError> {
        let mut tables = self.tables();
        if tables.kept.get(key).is_some() || tables.loading.contains_key(key) {
            return Ok(None);
        }
        drop(tables);
        reserve(memory, manifest, admitted).map(Some)
    }

    /// Joins the load of this table or starts it in `room`. It asks for room
    /// itself only if the table has left since.
    pub(crate) fn enter(
        self: &Arc<Self>,
        store: &Arc<dyn SourceStore>,
        memory: &Arc<Budget>,
        key: SourceKey,
        manifest: &EvidenceManifest,
        admitted: bool,
        room: Option<Reservation>,
    ) -> Result<TableRead, CustomError> {
        let mut tables = self.tables();
        if let Some(table) = tables.kept.get(&key) {
            return Ok(TableRead::Kept(table.clone()));
        }
        if let Some(loading) = tables.loading.get(&key) {
            return Ok(TableRead::Loading(loading.result.subscribe()));
        }
        let memory = match room {
            Some(room) => room,
            None => reserve(memory, manifest, admitted)?,
        };
        tables.loads += 1;
        let id = tables.loads;
        let (result, reader) = watch::channel(None);
        let loading = Loading {
            id,
            result: result.clone(),
        };
        tables.loading.insert(key.clone(), loading);
        drop(tables);
        let load = Load {
            tables: self.clone(),
            id,
            key,
            result,
        };
        tokio::spawn(load.run(store.clone(), manifest.clone(), memory));
        Ok(TableRead::Loading(reader))
    }

    /// Forgets a table whose bytes are being removed. Readers who already
    /// wait for it are served, later ones do not meet it here.
    pub(crate) fn discard(&self, key: &SourceKey) {
        let mut tables = self.tables();
        tables.kept.remove(key);
        tables.loading.remove(key);
    }
}

fn reserve(
    memory: &Arc<Budget>,
    manifest: &EvidenceManifest,
    admitted: bool,
) -> Result<Reservation, CustomError> {
    let bytes = manifest.bytes_len as usize;
    if !admitted {
        return memory.copies(bytes, 2);
    }
    Ok(memory.reply(if bytes > crate::body_budget::SMALL {
        bytes.saturating_mul(2)
    } else {
        0
    }))
}

struct Load {
    tables: Arc<EvidenceTables>,
    id: u64,
    key: SourceKey,
    result: watch::Sender<Option<Loaded>>,
}

impl Load {
    async fn run(
        self,
        store: Arc<dyn SourceStore>,
        manifest: EvidenceManifest,
        memory: Reservation,
    ) {
        let parsing = self.tables.parsing.clone();
        let read = read(&store, &self.key, manifest, memory, parsing);
        tokio::pin!(read);
        let loaded = loop {
            tokio::select! {
                loaded = &mut read => break loaded,
                () = self.result.closed() => if self.abandon() { return },
            }
        };
        let result = loaded.map(|(table, memory)| self.keep(table, memory));
        // Removed first, so nobody joins a load that has ended.
        self.finish();
        self.result.send_replace(Some(result));
    }

    /// Ends a load that nobody waits for. Readers join under the same lock.
    fn abandon(&self) -> bool {
        let mut tables = self.tables.tables();
        let unread = self.result.receiver_count() == 0;
        if unread {
            self.remove(&mut tables);
        }
        unread
    }

    fn keep(&self, table: VerifiedCsvTable, memory: Reservation) -> Arc<EvidenceTable> {
        let size = table.resident_bytes();
        let mut tables = self.tables.tables();
        // A table discarded meanwhile goes to its readers only.
        let current = tables
            .loading
            .get(&self.key)
            .is_some_and(|l| l.id == self.id);
        if !current || !tables.kept.fits(size) {
            return Arc::new(EvidenceTable {
                table,
                _memory: Some(memory),
            });
        }
        let table = Arc::new(EvidenceTable {
            table,
            _memory: None,
        });
        tables.kept.insert(self.key.clone(), table.clone(), size);
        drop(tables);
        drop(memory);
        table
    }

    fn finish(&self) {
        self.remove(&mut self.tables.tables());
    }

    fn remove(&self, tables: &mut Tables) {
        if tables
            .loading
            .get(&self.key)
            .is_some_and(|l| l.id == self.id)
        {
            tables.loading.remove(&self.key);
        }
    }
}

// A load that panics must not leave its place behind.
impl Drop for Load {
    fn drop(&mut self) {
        self.finish();
    }
}

async fn read(
    store: &Arc<dyn SourceStore>,
    key: &SourceKey,
    manifest: EvidenceManifest,
    memory: Reservation,
    parsing: Arc<Semaphore>,
) -> ApiResult<(VerifiedCsvTable, Reservation)> {
    let bytes = store.get(key).await?;
    let place = parsing.acquire_owned().await;
    let work = tokio::task::spawn_blocking(move || {
        let _place = place;
        crate::evidence_api::verify_bytes(&manifest, &bytes)?;
        let table = VerifiedCsvTable::parse(bytes, manifest.schema.columns.len())
            .map_err(|detail| ApiError::Custom(CustomError::evidence_malformed(detail)))?;
        Ok((table, memory))
    });
    work.await.unwrap_or_else(|_| {
        Err(KernelError::Storage("evidence table verification ended early".into()).into())
    })
}
