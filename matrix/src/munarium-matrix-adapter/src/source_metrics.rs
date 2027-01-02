// SPDX-License-Identifier: Apache-2.0
//! Fixed, process-wide observations of structured source reads.
//! The kernel and the wire checkpoint do not carry operational metrics.

use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

pub static DYNAMODB: SourceMetrics = SourceMetrics::new();
pub static COSMOS: SourceMetrics = SourceMetrics::new();

#[derive(Default)]
pub struct SourceMetrics {
    throttles: AtomicU64,
    pass_bytes: AtomicU64,
}

impl SourceMetrics {
    pub const fn new() -> Self {
        Self {
            throttles: AtomicU64::new(0),
            pass_bytes: AtomicU64::new(0),
        }
    }

    pub fn throttled(&self) {
        self.throttles.fetch_add(1, Relaxed);
    }

    pub fn throttles(&self) -> u64 {
        self.throttles.load(Relaxed)
    }

    /// Keep the last complete pass. Bounded response lengths fit with
    /// an offset of one, leaving zero for the initial unknown state.
    pub fn pass(&self, bytes: Option<u64>) {
        if let Some(encoded) = bytes.and_then(|size| size.checked_add(1)) {
            self.pass_bytes.store(encoded, Relaxed);
        }
    }

    pub fn bytes(&self) -> Option<u64> {
        self.pass_bytes.load(Relaxed).checked_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn source_observations_keep_the_last_complete_pass() {
        let stats = SourceMetrics::default();
        assert_eq!(stats.bytes(), None);
        stats.pass(Some(12));
        assert_eq!(stats.bytes(), Some(12));
        stats.pass(None);
        assert_eq!(stats.bytes(), Some(12));
        stats.pass(Some(0));
        assert_eq!(stats.bytes(), Some(0));
        assert_eq!(stats.throttles(), 0);
    }
}
