// SPDX-License-Identifier: Apache-2.0
//! Linux compute service. Only a fresh child enters the engine.
#![cfg(target_os = "linux")]
#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]
#[cfg(all(feature = "test-engine", not(debug_assertions)))]
compile_error!("the test engine is restricted to debug builds");

pub mod capacity;
mod child;
mod large;
mod metrics;
mod queue;

mod supervisor;
mod tls;
pub use child::run as run_child;
pub use large::setting as large_setting;
pub use tls::{listen, Credentials};

use metrics::Metrics;
use munarium_compute_wire::v2::{done::Outcome, Done, Failure, FailureKind::*};
use sha2::{Digest, Sha256};
use std::time::Duration;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

pub type Error = Box<dyn std::error::Error + Send + Sync>;
/// Time allowed for Hello or Bind before any run is reserved.
const OPEN_WITHIN: Duration = Duration::from_secs(5);
/// Upper bound on old connections after credential replacement.
fn connection_age() -> Duration {
    #[cfg(feature = "test-engine")]
    if let Some(ms) = std::env::var("COMPUTE_TEST_CONNECTION_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        return Duration::from_millis(ms);
    }
    Duration::from_secs(60)
}
fn unavailable(reason: &str) -> Failure {
    Failure::new(ComputeUnavailable, reason, "Compute unavailable.")
}
fn expired() -> Failure {
    Failure::new(ComputeTimeout, "deadline", "Compute deadline exceeded.")
}
fn failed(f: Failure) -> Done {
    Done {
        outcome: Some(Outcome::Failure(f)),
        ..Default::default()
    }
}

pub async fn serve(
    listener: TcpListener,
    ops: TcpListener,
    credentials: Credentials,
    large: bool,
    stop: CancellationToken,
) -> Result<(), Error> {
    supervisor::prepare_parent()?;
    let mut hash = Sha256::new();
    std::io::copy(&mut std::fs::File::open("/proc/self/exe")?, &mut hash)?;
    queue::serve(
        listener,
        ops,
        credentials,
        large,
        stop,
        hash.finalize().to_vec(),
    )
    .await
}

#[test]
fn profiles_match() {
    use munarium_compute_wire::*;
    let fuel = (engine::BASE_FUEL, engine::FUEL_PER_BYTE);
    let profiles = [
        standard_limits(fuel.0, fuel.1),
        large_limits(fuel.0, fuel.1),
    ];
    let [l, large] = &profiles;
    for (l, p) in [(l, &engine::STANDARD), (large, &engine::LARGE)] {
        assert!(engine::Profile::named(&l.profile) == Some(p));
        assert_eq!((l.rows, l.table_bytes), (p.rows, p.table_bytes));
        assert_eq!(l.sandbox_bytes, p.sandbox_bytes);
        assert_eq!(l.process_bytes, p.process_bytes);
        assert_eq!(u64::from(l.run_millis), p.deadline_ms);
    }
    assert_eq!(large.request_millis, 45_000);
    assert_eq!(l.program_bytes, u64::from(engine::MAX_PROGRAM_BYTES));
    assert_eq!(l.output_bytes, u64::from(engine::MAX_OUTPUT_BYTES));
    assert_eq!(l.error_bytes, u64::from(engine::MAX_ERROR_BYTES));
    assert_eq!(MAX_DEPTH, engine::MAX_DEPTH as usize);
    assert_eq!(MAX_COLUMNS, engine::MAX_COLUMNS as usize);
    assert_eq!(l.fuel_base, engine::BASE_FUEL);
    assert_eq!(l.fuel_per_byte, engine::FUEL_PER_BYTE);
    assert_eq!(l.request_millis, 15_000);
}
