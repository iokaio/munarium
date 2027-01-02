// SPDX-License-Identifier: Apache-2.0
//! The private call between Servers that answer requests and Servers that hold
//! search indexes.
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
    tonic::include_proto!("munarium.search.v1");
}

/// Raised when a Server of the release before would misread a message. A new
/// optional field does not raise it.
pub const PROTOCOL: u32 = 1;

// Queries and passages must never reach a log, also not through a message that
// contains one of these.
macro_rules! redact {
    ($($ty:ty),+ $(,)?) => { $(
        impl std::fmt::Debug for $ty {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(concat!(stringify!($ty), " { .. }"))
            }
        }
    )+ };
}
redact!(
    v1::QueryRequest,
    v1::Artifact,
    v1::LexicalPlan,
    v1::Demotion,
    v1::Vector,
    v1::Filter,
    v1::Document,
    v1::QueryReply,
    v1::Hit,
    v1::Work,
    v1::PartRequest,
    v1::part_request::Step,
    v1::Nothing,
    v1::Find,
    v1::Read,
    v1::PartReply,
    v1::part_reply::Given,
    v1::Figures,
    v1::Found,
    v1::FoundWords,
    v1::Scored,
    v1::Nearest,
    v1::Near,
    v1::Passages,
    v1::Passage,
    v1::Record,
    v1::ReadyRequest,
    v1::ReadyReply,
);
