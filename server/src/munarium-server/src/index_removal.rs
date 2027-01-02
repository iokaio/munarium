// SPDX-License-Identifier: Apache-2.0
//! Removes the files of indexes that nothing uses any more.
//!
//! One Server at a time looks which artifacts are unused and gives them up
//! (`munarium_store_pg::index_removals`). After the recovery window all
//! Servers share the removal of the files. One window later each place is
//! looked at again, because a build that had stood still can have written
//! there. Without a recovery window nothing is given up.
pub(crate) mod erased;

use crate::state::AppState;
use munarium_core::{KernelError, Result};
use munarium_retrieval::mirror::ArtifactStoreFactory;
use munarium_store_pg::{
    cleanup,
    index_removals::{self, Removal},
};
use sqlx::PgPool;
use std::{
    num::NonZeroUsize,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    },
    time::Duration,
};
use tokio::{task::JoinSet, time::Instant};

/// The work in `cleanup_turns`.
const WORK: &str = "index_artifacts";
/// Time between two looks at what is due.
const LOOK: Duration = Duration::from_secs(300);
/// Time from the end of one search for unused artifacts to the next.
const SEARCH: Duration = Duration::from_secs(3600);
/// A Server that does not finish a removal within this time has stopped.
/// Two that remove the same files do no harm.
const LEASE: Duration = Duration::from_secs(900);
/// Versions, or given up artifacts, of one statement.
const PAGE: i64 = 1000;

/// What the metrics report.
#[derive(Default)]
pub(crate) struct Counts {
    pub(crate) waiting: AtomicU64,
    pub(crate) waiting_bytes: AtomicU64,
    pub(crate) removed: AtomicU64,
    pub(crate) failed: AtomicU64,
}

/// `MUNARIUM_DATASTORE_REMOVALS`. The work is one listing and some deletions,
/// so it is the store that limits it and not the processor.
pub(crate) fn at_once() -> std::result::Result<NonZeroUsize, String> {
    let processors = std::thread::available_parallelism().map_or(1, usize::from);
    crate::settings::values::DATASTORE_REMOVALS.read_or(&processors.to_string())
}

/// Without an end of idle sessions no default for the retention can cover the
/// versions that they use. Then the deployer names it.
fn pinned_for_ever(session_idle_ttl_secs: u64, retention: &str) -> bool {
    session_idle_ttl_secs == 0 && retention.parse::<u64>().is_err()
}

pub(crate) fn start(state: &Arc<AppState>, keep: Duration, at_once: NonZeroUsize) {
    let Some(pool) = state.pg_pool() else {
        return;
    };
    // A wrong value has already stopped the start.
    let Ok(Some(window)) = crate::recovery_window::seconds() else {
        tracing::info!(
            "MUNARIUM_RECOVERY_WINDOW_DAYS is not set, so the files of old index versions stay"
        );
        return;
    };
    let retention = crate::settings::DATASTORE_RETIRED_RETENTION.text();
    if pinned_for_ever(state.config.session_idle_ttl_secs, &retention) {
        tracing::warn!(
            "sessions never expire, so the files of old index versions stay until MUNARIUM_DATASTORE_RETIRED_RETENTION says how long a session may use one"
        );
        return;
    }
    let stores = match crate::datastore_builds::artifact_store_factory(&state.config.source_store) {
        Ok(stores) => stores,
        Err(error) => {
            tracing::warn!(%error, "the files of old index versions stay");
            return;
        }
    };
    let worker = Arc::new(Worker {
        pool: pool.clone(),
        stores,
        node: state.fleet.replica_id.clone(),
        window,
        keep,
        at_once: at_once.get(),
    });
    // Two workers, because the first search on an old installation is long.
    for searches in [true, false] {
        let (worker, state_of) = (worker.clone(), Arc::downgrade(state));
        state.workers.start(async move {
            // Servers that started together do not look at the same moment.
            let first = uuid::Uuid::now_v7().as_u128() % 60;
            tokio::time::sleep(Duration::from_secs(first as u64)).await;
            while let Some(state) = state_of.upgrade() {
                match searches {
                    true => worker.search(&state).await,
                    false => worker.remove(&state.metrics.removals).await,
                }
                drop(state);
                tokio::time::sleep(LOOK).await;
            }
        });
    }
}

struct Worker {
    pool: PgPool,
    stores: Arc<dyn ArtifactStoreFactory>,
    node: String,
    window: f64,
    /// `MUNARIUM_DATASTORE_RETIRED_RETENTION`.
    keep: Duration,
    at_once: usize,
}

impl Worker {
    async fn search(&self, state: &AppState) {
        match crate::replica_fleet::index_removal_possible(state).await {
            Ok(true) => match self.give_up().await {
                Ok(0) => {}
                Ok(artifacts) => tracing::info!(artifacts, "unused index artifacts given up"),
                Err(error) => tracing::warn!(%error, "the search for unused indexes failed"),
            },
            Ok(false) => tracing::info!(
                "an older Server was seen lately, so unused index artifacts stay for now"
            ),
            Err(error) => tracing::warn!(%error, "the search for unused indexes was put off"),
        }
    }

    async fn remove(&self, counts: &Counts) {
        if let Err(error) = self.remove_due(counts).await {
            tracing::warn!(%error, "the removal of unused index files failed");
        }
        match index_removals::waiting(&self.pool).await {
            Ok((artifacts, bytes)) => {
                counts.waiting.store(artifacts, Relaxed);
                counts.waiting_bytes.store(bytes, Relaxed);
            }
            Err(error) => tracing::warn!(%error, "waiting index files were not counted"),
        }
    }

    /// Looks at all versions once, if that is due, and returns the number of
    /// artifacts that it gave up. After each version the database has four
    /// times as long for its other work.
    async fn give_up(&self) -> Result<u64> {
        let pool = &self.pool;
        let Some(turn) = cleanup::take_work(pool, WORK).await.map_err(stored)? else {
            return Ok(0);
        };
        let mut renewed = Instant::now();
        let mut given_up = 0;
        let mut after = (String::new(), String::new());
        loop {
            let page = index_removals::versions_after(pool, (&after.0, &after.1), PAGE).await?;
            for (tenant, version) in &page {
                if renewed.elapsed() > cleanup::TURN / 5 {
                    if !turn.renew(pool).await.map_err(stored)? {
                        return Ok(given_up);
                    }
                    renewed = Instant::now();
                }
                let start = Instant::now();
                match index_removals::retire(pool, tenant, version, self.keep).await {
                    Ok(artifacts) => given_up += artifacts,
                    // The others do not wait for this one.
                    Err(error) => {
                        tracing::warn!(%version, %error, "an index version was not looked at")
                    }
                }
                tokio::time::sleep(start.elapsed() * 4).await;
            }
            while index_removals::release(pool, PAGE).await? == PAGE as u64 {}
            let last = page.len() < PAGE as usize;
            match page.into_iter().next_back() {
                Some(version) if !last => after = version,
                _ => break,
            }
        }
        turn.finish(pool, SEARCH).await.map_err(stored)?;
        Ok(given_up)
    }

    /// Removes all files whose time has come. After the first failure it
    /// takes nothing more, because the store has probably a problem.
    async fn remove_due(&self, counts: &Counts) -> Result<()> {
        let mut running = JoinSet::new();
        let mut failure = None;
        loop {
            let free = self.at_once - running.len();
            if failure.is_none() && free > 0 {
                let (pool, node) = (&self.pool, &self.node);
                match index_removals::claim(pool, node, self.window, LEASE, free).await {
                    Ok(due) => {
                        for removal in due {
                            running.spawn(remove(self.stores.clone(), removal));
                        }
                    }
                    Err(error) => failure = Some(error),
                }
            }
            let Some(done) = running.join_next().await else {
                return failure.map_or(Ok(()), Err);
            };
            let done = done.map_err(|e| KernelError::Storage(format!("removal: {e}")));
            let recorded = match done.and_then(|done| done) {
                Ok((removal, files)) => {
                    if removal.again && files > 0 {
                        tracing::warn!(
                            artifact = %removal.artifact_id,
                            files,
                            "files that a build wrote after the removal are removed too"
                        );
                    }
                    let recorded = index_removals::finish(&self.pool, &self.node, &removal).await;
                    recorded.map(|()| removal.again)
                }
                Err(error) => Err(error),
            };
            match recorded {
                Ok(again) => {
                    counts.removed.fetch_add(u64::from(!again), Relaxed);
                }
                Err(error) => {
                    counts.failed.fetch_add(1, Relaxed);
                    failure.get_or_insert(error);
                }
            }
        }
    }
}

async fn remove(stores: Arc<dyn ArtifactStoreFactory>, removal: Removal) -> Result<(Removal, u64)> {
    tokio::task::spawn_blocking(move || {
        let store = stores.store_for_prefix(&removal.artifact_uri)?;
        let files = store.remove_all().map_err(|e| {
            KernelError::Storage(format!("files of artifact {}: {e}", removal.artifact_id))
        })?;
        Ok((removal, files))
    })
    .await
    .map_err(|e| KernelError::Storage(format!("removal: {e}")))?
}

fn stored(error: sqlx::Error) -> KernelError {
    KernelError::Storage(format!("turn for unused index files: {error}"))
}

#[cfg(test)]
mod tests;
