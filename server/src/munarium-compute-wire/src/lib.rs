// SPDX-License-Identifier: Apache-2.0
//! Private transport for one version of Server and its compute worker.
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

#[allow(clippy::result_large_err)] // tonic-generated method signatures
pub mod v1 {
    tonic::include_proto!("munarium.compute.v1");
}

#[allow(clippy::result_large_err)] // tonic-generated method signatures
pub mod v2 {
    tonic::include_proto!("munarium.compute.v2");
}

// The service must never log input, results, or tenant-specific metadata.
// Redact even when a caller formats an individual oneof or nested message.
macro_rules! redact {
    ($($ty:ty),+ $(,)?) => { $(
        impl std::fmt::Debug for $ty {
            fn fmt(&self,f:&mut std::fmt::Formatter<'_>)->std::fmt::Result {
                f.write_str(concat!(stringify!($ty)," { .. }"))
            }
        }
    )+ };
}
redact!(
    v1::DescribeRequest,
    v1::DescribeReply,
    v1::Limits,
    v1::Column,
    v1::Open,
    v1::RunRequest,
    v1::run_request::Frame,
    v1::RunReply,
    v1::run_reply::Frame,
    v1::Admitted,
    v1::Refused,
    v1::Failure,
    v1::Done,
    v1::CalendarYear,
    v1::DateCoverage,
    v1::done::Outcome,
    v2::Hello,
    v2::Demand,
    v2::Cleanup,
    v2::Head,
    v2::Membership,
    v2::ControlRequest,
    v2::control_request::Frame,
    v2::Profile,
    v2::Welcome,
    v2::Capacity,
    v2::Pull,
    v2::ControlReply,
    v2::control_reply::Frame,
    v2::Bind,
    v2::Ready,
    v2::TransferRequest,
    v2::transfer_request::Frame,
    v2::TransferReply,
    v2::transfer_reply::Frame
);

mod canonical;
pub mod queue;
pub use canonical::{canonicalize, CanonicalError};
mod protocol;
pub use canonical::MAX_DEPTH;
pub use protocol::*;
impl std::fmt::Debug for v1::FailureKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str_name())
    }
}
#[cfg(feature = "test-worker")]
pub mod fake;
