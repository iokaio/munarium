// SPDX-License-Identifier: Apache-2.0
//! Waits at existing explicit checkout and admission boundaries.

use sqlx::{pool::PoolConnection, PgPool, Postgres};
use std::future::{poll_fn, Future};
use std::sync::{
    atomic::{AtomicU64, Ordering::Relaxed},
    Arc,
};
use std::time::Instant;
use tokio::sync::{AcquireError, OwnedSemaphorePermit, Semaphore};

pub(crate) static DATABASE: Waits = Waits::new();
pub(crate) static EVIDENCE: Waits = Waits::new();
pub(crate) static INFERENCE: Waits = Waits::new();

pub(crate) struct Waits {
    requests: AtomicU64,
    waits: AtomicU64,
    nanos: AtomicU64,
}

// Dropping a pending future (including an outer timeout) ends its wait.
struct Pending<'a>(&'a AtomicU64, Instant);

impl Drop for Pending<'_> {
    fn drop(&mut self) {
        self.0
            .fetch_add(self.1.elapsed().as_nanos() as u64, Relaxed);
    }
}

impl Waits {
    const fn new() -> Self {
        Self {
            requests: AtomicU64::new(0),
            waits: AtomicU64::new(0),
            nanos: AtomicU64::new(0),
        }
    }

    pub(crate) fn sample(&self) -> (u64, u64, u64) {
        (
            self.requests.load(Relaxed),
            self.waits.load(Relaxed),
            self.nanos.load(Relaxed),
        )
    }

    async fn observe<F: Future>(&self, acquisition: F, eligible: bool) -> F::Output {
        self.requests.fetch_add(1, Relaxed);
        if !eligible {
            return acquisition.await;
        }
        let mut acquisition = std::pin::pin!(acquisition);
        let mut pending = None;
        poll_fn(|cx| {
            let result = acquisition.as_mut().poll(cx);
            if result.is_pending() && pending.is_none() {
                pending = Some(Pending(&self.nanos, Instant::now()));
                self.waits.fetch_add(1, Relaxed);
            }
            result
        })
        .await
    }

    pub(crate) async fn permit(
        &self,
        permits: Arc<Semaphore>,
    ) -> Result<OwnedSemaphorePermit, AcquireError> {
        self.observe(permits.acquire_owned(), true).await
    }

    pub(crate) async fn checkout(
        &self,
        pool: &PgPool,
    ) -> Result<PoolConnection<Postgres>, sqlx::Error> {
        // An idle checkout can still yield for SQLx's validation ping.
        // Restrict timing to explicit checkouts that see a saturated pool.
        let saturated = pool.size() == pool.options().get_max_connections() && pool.num_idle() == 0;
        self.observe(pool.acquire(), saturated).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::time::{sleep, timeout};

    #[tokio::test]
    async fn only_pending_permits_add_time_including_on_timeout() {
        let permits = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
        let stats = Waits::new();
        let held = stats.permit(permits.clone()).await.unwrap();
        assert_eq!(stats.sample(), (1, 0, 0));
        let limit = Duration::from_millis(10);
        assert!(timeout(limit, stats.permit(permits.clone())).await.is_err());
        let (requests, waits, elapsed) = stats.sample();
        assert_eq!((requests, waits), (2, 1));
        assert!(elapsed > 0);
        let (granted, ()) = tokio::join!(biased;
            stats.permit(permits.clone()), async { sleep(limit).await; drop(held); }
        );
        drop(granted.unwrap());
        let (requests, waits, later) = stats.sample();
        assert_eq!((requests, waits), (3, 2));
        assert!(later > elapsed);
        drop(stats.permit(permits).await.unwrap());
        assert_eq!(stats.sample(), (4, 2, later));
    }

    #[tokio::test]
    #[cfg_attr(
        not(munarium_test_database),
        ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
    )]
    async fn only_saturated_checkouts_add_time() {
        let url =
            std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("disposable database required");
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();
        let stats = Waits::new();
        let mut held = stats.checkout(&pool).await.unwrap();
        assert_eq!(stats.sample(), (1, 0, 0));
        let (granted, ()) = tokio::join!(biased;
            stats.checkout(&pool), async {
                sleep(Duration::from_millis(10)).await;
                held.return_to_pool().await;
            }
        );
        let (requests, waits, elapsed) = stats.sample();
        assert_eq!((requests, waits), (2, 1));
        assert!(elapsed > 0);
        granted.unwrap().return_to_pool().await;
        drop(stats.checkout(&pool).await.unwrap());
        assert_eq!(stats.sample(), (3, 1, elapsed));
        pool.close().await;
    }
}
