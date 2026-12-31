// SPDX-License-Identifier: Apache-2.0
//! Retry pacing: jittered exponential backoff without a rand dependency
//! (subsecond clock nanos are jitter enough for pacing).

use std::time::Duration;

/// Jittered backoff for attempt n (1-based): base 2^(n-1) * 100ms, ±50%,
/// clamped to [50ms, 2s].
fn backoff(attempt: u32) -> Duration {
    let base_ms = 100u64.saturating_mul(1 << attempt.saturating_sub(1).min(6));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let jitter = nanos % base_ms.max(1);
    let ms = (base_ms / 2 + jitter).clamp(50, 2_000);
    Duration::from_millis(ms)
}

pub(crate) async fn jitter_sleep(attempt: u32) {
    tokio::time::sleep(backoff(attempt)).await;
}

pub(crate) fn usable_delay(delay: Option<Duration>) -> Option<Duration> {
    delay.filter(|d| *d <= Duration::from_secs(86_400))
}

/// Keep pacing data local to an attempt. A hint must never change the
/// public variant that a caller matches after the last attempt.
#[cfg(any(feature = "rest", feature = "grpc"))]
pub(crate) struct AttemptError {
    pub error: crate::MunariumError,
    pub delay: Option<Duration>,
}

#[cfg(any(feature = "rest", feature = "grpc"))]
impl From<crate::MunariumError> for AttemptError {
    fn from(error: crate::MunariumError) -> Self {
        Self { error, delay: None }
    }
}

#[cfg(any(feature = "rest", feature = "grpc"))]
impl AttemptError {
    pub async fn wait(self, attempt: u32, timeout: Option<Duration>) -> crate::Result<()> {
        let delay = backoff(attempt).max(usable_delay(self.delay).unwrap_or_default());
        if timeout.is_some_and(|limit| delay > limit) {
            return Err(self.error);
        }
        tokio::time::sleep(delay).await;
        Ok(())
    }
}
