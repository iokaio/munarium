// SPDX-License-Identifier: Apache-2.0

//! Per-stage admission: bounded work and timed queues for preparation and execution.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use crate::metrics::Metrics;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Admission was refused because capacity could not be obtained in time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Overloaded;

pub(crate) struct Admission {
    pub(crate) metrics: Arc<Metrics>,
    active: Slots,
    preparing: Slots,
    max_queue: usize,
    queue_timeout: Duration,
}

struct Slots {
    shared: Arc<Semaphore>,
    reserved: Option<Arc<Semaphore>>,
    waiting: AtomicUsize,
}

impl Slots {
    fn new(total: usize, reserve: bool) -> Self {
        Self {
            shared: Arc::new(Semaphore::new(total - usize::from(reserve))),
            reserved: reserve.then(|| Arc::new(Semaphore::new(1))),
            waiting: AtomicUsize::new(0),
        }
    }
    fn join_queue(&self, small: bool, limit: usize) -> Result<Waiting<'_>, Overloaded> {
        // In the embedding stage builds cannot fill the last waiting place.
        let reserve = usize::from(!small && self.reserved.is_some());
        let capacity = limit.saturating_sub(reserve);
        self.waiting
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < capacity).then_some(n + 1)
            })
            .map_err(|_| Overloaded)?;
        Ok(Waiting(&self.waiting))
    }

    fn try_take(&self, small: bool) -> Option<OwnedSemaphorePermit> {
        if small
            && let Some(permit) = self
                .reserved
                .as_ref()
                .and_then(|s| s.clone().try_acquire_owned().ok())
        {
            return Some(permit);
        }
        self.shared.clone().try_acquire_owned().ok()
    }
    async fn take(&self, small: bool) -> Result<OwnedSemaphorePermit, Overloaded> {
        let shared = self.shared.clone().acquire_owned();
        if small && let Some(slot) = &self.reserved {
            tokio::select! {
                biased;
                permit=slot.clone().acquire_owned()=>permit,
                permit=shared=>permit,
            }
        } else {
            shared.await
        }
        .map_err(|_| Overloaded)
    }
}

struct Waiting<'a>(&'a AtomicUsize);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Admission {
    #[cfg(test)]
    pub(crate) fn new(max_in_flight: usize, max_queue: usize, queue_timeout: Duration) -> Self {
        Self::for_stage(
            &crate::Limits {
                max_in_flight,
                max_queue,
                queue_timeout,
                ..Default::default()
            },
            false,
        )
    }

    pub(crate) fn for_stage(limits: &crate::Limits, model_embedding: bool) -> Self {
        let active = limits.max_in_flight;
        let reserve = model_embedding && active >= 2;
        Self {
            metrics: Arc::default(),
            active: Slots::new(active, reserve),
            preparing: Slots::new(active, reserve),
            max_queue: limits.max_queue,
            queue_timeout: limits.queue_timeout,
        }
    }

    /// Limit pending blocking work even when handlers are cancelled.
    pub(crate) async fn prepare<R: Send + 'static>(
        &self,
        count: usize,
        run: impl FnOnce() -> R + Send + 'static,
    ) -> Result<R, crate::Refusal> {
        let small = count <= 2;
        let permit = if let Some(permit) = self.preparing.try_take(small) {
            permit
        } else {
            let full = (crate::StatusCode::SERVICE_UNAVAILABLE, "overloaded");
            let _waiting = self
                .preparing
                .join_queue(small, self.max_queue)
                .map_err(|_| {
                    self.metrics
                        .preparation_refused
                        .fetch_add(1, Ordering::Relaxed);
                    full
                })?;
            tokio::time::timeout(self.queue_timeout, self.preparing.take(small))
                .await
                .map_err(|_| {
                    self.metrics
                        .preparation_expired
                        .fetch_add(1, Ordering::Relaxed);
                    full
                })?
                .map_err(|_| crate::INFERENCE_FAILED)?
        };
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            run()
        })
        .await
        .map_err(|_| crate::INFERENCE_FAILED)
    }

    #[cfg(test)]
    pub(crate) async fn admit(&self) -> Result<OwnedSemaphorePermit, Overloaded> {
        self.admit_for(1).await
    }

    /// Take an execution slot, waiting in the bounded queue for at most the
    /// queue timeout. The returned permit is held until the work finishes,
    /// including blocking work that outlives a disconnected caller.
    pub(crate) async fn admit_for(&self, count: usize) -> Result<OwnedSemaphorePermit, Overloaded> {
        let small = count <= 2;
        self.metrics.requests.fetch_add(1, Ordering::Relaxed);
        if let Some(permit) = self.active.try_take(small) {
            return Ok(permit);
        }
        let _waiting = self.active.join_queue(small, self.max_queue)?;
        self.metrics.waits.fetch_add(1, Ordering::Relaxed);
        let start = Instant::now();
        let result = tokio::time::timeout(self.queue_timeout, self.active.take(small)).await;
        self.metrics
            .wait_ns
            .fetch_add(start.elapsed().as_nanos() as u64, Ordering::Relaxed);
        match result {
            Ok(Ok(permit)) => Ok(permit),
            Ok(Err(_)) => Err(Overloaded),
            Err(_) => {
                self.metrics.expired.fetch_add(1, Ordering::Relaxed);
                Err(Overloaded)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn bulk_cannot_take_small_preparation_or_execution() {
        let stage = Admission::for_stage(
            &crate::Limits {
                max_in_flight: 2,
                max_queue: 0,
                ..Default::default()
            },
            true,
        );
        let _permit = stage.admit_for(3).await.unwrap();
        let _tokenizer = stage.preparing.take(false).await.unwrap();
        assert!(stage.admit_for(3).await.is_err());
        let runtime_thread = std::thread::current().id();
        assert_ne!(
            stage
                .prepare(2, || std::thread::current().id())
                .await
                .unwrap(),
            runtime_thread
        );
        assert!(stage.admit_for(2).await.is_ok());
    }

    #[tokio::test]
    async fn full_tokenizer_queue_refuses_immediately_and_cancellation_frees_a_place() {
        let stage = Admission::new(1, 1, Duration::from_secs(5));
        let held = stage.preparing.take(false).await.unwrap();
        {
            let mut waiting = std::pin::pin!(stage.prepare(1, || ()));
            tokio::select! {biased;
                _=&mut waiting=>panic!("first request should wait"),
                _=std::future::ready(())=>{}
            }
            assert_eq!(stage.preparing.waiting.load(Ordering::SeqCst), 1);
            tokio::select! {biased;
                result=stage.prepare(1, || ())=>assert_eq!(
                    result, Err((crate::StatusCode::SERVICE_UNAVAILABLE, "overloaded"))
                ),
                _=std::future::ready(())=>panic!("full queue must refuse without waiting"),
            }
        }
        assert_eq!(stage.preparing.waiting.load(Ordering::SeqCst), 0);
        assert_eq!(stage.metrics.preparation_expired.load(Ordering::Relaxed), 0);
        assert_eq!(stage.metrics.preparation_refused.load(Ordering::Relaxed), 1);
        drop(held);
        assert_eq!(stage.prepare(1, || 42).await, Ok(42));
    }

    #[tokio::test]
    async fn preparation_waits_until_release_and_counts_expiry() {
        let stage = Admission::new(1, 1, Duration::from_secs(5));
        let held = stage.preparing.take(false).await.unwrap();
        let mut work = std::pin::pin!(stage.prepare(1, || 42));
        tokio::select! {biased;
            _=&mut work=>panic!("preparation should wait"),
            _=tokio::task::yield_now()=>{}
        }
        drop(held);
        assert_eq!(work.await, Ok(42));
        let stage = Admission::new(1, 1, Duration::from_millis(10));
        let _held = stage.preparing.take(false).await.unwrap();
        assert_eq!(stage.prepare(1, || ()).await.unwrap_err().1, "overloaded");
        assert_eq!(stage.metrics.preparation_expired.load(Ordering::Relaxed), 1);
        assert_eq!(stage.metrics.preparation_refused.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn all_waiting_questions_can_use_the_next_small_slot() {
        let stage = Arc::new(Admission::for_stage(
            &crate::Limits {
                max_in_flight: 2,
                max_queue: 3,
                ..Default::default()
            },
            true,
        ));
        let _bulk = stage.admit_for(4).await.unwrap();
        let held = stage.admit_for(1).await.unwrap();
        let mut tasks = Vec::new();
        for _ in 0..3 {
            let stage = stage.clone();
            tasks.push(tokio::spawn(
                async move { stage.admit_for(1).await.map(drop) },
            ));
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while stage.active.waiting.load(Ordering::SeqCst) < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
        drop(held);
        for task in tasks {
            assert_eq!(task.await.unwrap(), Ok(()));
        }
    }

    #[tokio::test]
    async fn refuses_immediately_when_the_queue_is_full() {
        let admission = Admission::new(1, 0, Duration::from_secs(5));
        let held = admission.admit().await.unwrap();
        assert_eq!(admission.admit().await.unwrap_err(), Overloaded);
        drop(held);
        assert!(admission.admit().await.is_ok());
        let stats = &admission.metrics;
        assert_eq!(stats.requests.load(Ordering::Relaxed), 3);
        assert_eq!(stats.waits.load(Ordering::Relaxed), 0);
        assert_eq!(stats.wait_ns.load(Ordering::Relaxed), 0);
        assert_eq!(stats.expired.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn queued_work_times_out_then_the_queue_slot_is_released() {
        let admission = Admission::new(1, 1, Duration::from_millis(20));
        let _held = admission.admit().await.unwrap();
        assert_eq!(admission.admit().await.unwrap_err(), Overloaded);
        assert_eq!(admission.active.waiting.load(Ordering::SeqCst), 0);
        let stats = &admission.metrics;
        assert_eq!(stats.expired.load(Ordering::Relaxed), 1);
        assert_eq!(stats.waits.load(Ordering::Relaxed), 1);
        assert!(stats.wait_ns.load(Ordering::Relaxed) > 0);
    }

    #[tokio::test]
    async fn queued_work_runs_when_a_slot_frees_in_time() {
        let admission = Arc::new(Admission::new(1, 1, Duration::from_secs(5)));
        let held = admission.admit().await.unwrap();
        let waiter = tokio::spawn({
            let admission = Arc::clone(&admission);
            async move { admission.admit().await.map(drop) }
        });
        while admission.active.waiting.load(Ordering::SeqCst) == 0 {
            tokio::task::yield_now().await;
        }
        // A third caller finds the one queue place taken.
        assert_eq!(admission.admit().await.unwrap_err(), Overloaded);
        drop(held);
        assert_eq!(waiter.await.unwrap(), Ok(()));
        let stats = &admission.metrics;
        assert_eq!(stats.requests.load(Ordering::Relaxed), 3);
        assert_eq!(stats.expired.load(Ordering::Relaxed), 0);
        assert_eq!(stats.waits.load(Ordering::Relaxed), 1);
        assert!(stats.wait_ns.load(Ordering::Relaxed) > 0);
    }
}
