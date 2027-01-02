// SPDX-License-Identifier: Apache-2.0
//! The extraction thread owns the whole reservation until decoding ends.
//! One attempt takes all its bytes or none, including on cancellation.
use crate::{Cancellation, Extracted, ExtractionMethod, FailureClass};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

type TryReserve = dyn Fn(usize, bool) -> Result<Box<dyn Send>, String> + Send + Sync;

#[derive(Clone)]
pub struct ExtractionMemory {
    capacity: usize,
    reserve: Arc<TryReserve>,
}

impl ExtractionMemory {
    /// Only the last attempt records a refusal. Earlier attempts can
    /// succeed when another request or extraction releases its guard.
    pub fn new<G: Send + 'static>(
        capacity: usize,
        reserve: impl Fn(usize, bool) -> Result<G, String> + Send + Sync + 'static,
    ) -> Self {
        Self {
            capacity,
            reserve: Arc::new(move |size, final_try| {
                reserve(size, final_try).map(|guard| Box::new(guard) as Box<dyn Send>)
            }),
        }
    }

    pub fn reserve(&self, size: usize) -> Result<Box<dyn Send>, String> {
        (self.reserve)(size, true)
    }

    pub(crate) fn check(&self, size: usize, method: ExtractionMethod) -> Result<(), Extracted> {
        if size > self.capacity {
            let _ = (self.reserve)(size, true);
            let capacity = self.capacity;
            let reason = format!(
                "request.memory_bytes: extraction requires {size} bytes, configured pool is {capacity} bytes. Reduce the document size or increase the pool."
            );
            return Err(Extracted::failed(method, FailureClass::Deferred, reason));
        }
        Ok(())
    }

    /// Wait on a blocking thread, taking the entire reservation or none.
    pub fn acquire(
        &self,
        size: usize,
        method: ExtractionMethod,
        wait: Duration,
        cancel: &Cancellation,
    ) -> Result<Box<dyn Send>, Extracted> {
        self.check(size, method)?;
        let start = Instant::now();
        loop {
            if cancel.is_cancelled() {
                return Err(Extracted::failed(
                    method,
                    FailureClass::Cancelled,
                    "cancelled while waiting for extraction memory",
                ));
            }
            let remaining = wait.saturating_sub(start.elapsed());
            match (self.reserve)(size, remaining.is_zero()) {
                Ok(guard) => return Ok(guard),
                Err(detail) if remaining.is_zero() => {
                    return Err(Extracted::failed(
                        method,
                        FailureClass::Deferred,
                        format!(
                            "request.memory_bytes: {size} bytes unavailable after {} ms. {detail}",
                            wait.as_millis()
                        ),
                    ))
                }
                Err(_) => std::thread::sleep(remaining.min(Duration::from_millis(20))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_wait_distinguishes_impossible_and_temporary_reservations() {
        let pool = ExtractionMemory::new(100, |_, last| {
            if last {
                Err::<(), _>("busy".to_owned())
            } else {
                panic!("an impossible or zero-wait request retried")
            }
        });
        let request = |size, wait| {
            pool.acquire(size, ExtractionMethod::Table, wait, &Cancellation::new())
                .err()
                .unwrap()
        };
        let impossible = request(101, Duration::from_secs(120));
        assert_eq!(impossible.failure, Some(FailureClass::Deferred));
        let note = impossible.note.unwrap();
        for phrase in [
            "request.memory_bytes",
            "requires 101 bytes",
            "pool is 100 bytes",
        ] {
            assert!(note.contains(phrase), "{note}");
        }
        let temporary = request(100, Duration::ZERO);
        assert!(temporary.note.unwrap().contains("unavailable after 0 ms"));
    }
}
