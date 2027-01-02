// SPDX-License-Identifier: Apache-2.0
//! Test-only support shared across the crate's unit tests (1.6.0 unit S-18).
//!
//! - [`certs`]: a certificate authority and leaves generated for one test
//!   run, including each kind of bad certificate that the transport
//!   failure reasons name. Nothing here is ever written to the repository.
//! - [`stubs`]: loopback stub services, a Matrix and an OpenAI-compatible
//!   inference endpoint, that answer in a chosen condition over a chosen
//!   transport and record what reached them.
//!
//! The console page harness (`dashboard::page_harness`) uses both, and the
//! management client, inference status and transport units build their own
//! tests on them.

pub(crate) mod certs;
pub(crate) mod rust_sources;
mod sql_inventory;
pub(crate) mod stubs;
mod tenant_inventory;

// Requests for transport tests. Keeping these literals with test fixtures
// lets the source guard check the entire console tree, including its tests.
pub(crate) const FORWARDED_HTTP: &[(&str, &str)] = &[("x-forwarded-proto", "http")];
pub(crate) const FORWARDED_HTTPS: &[(&str, &str)] = &[
    ("x-forwarded-proto", "https"),
    ("forwarded", "proto=https"),
    ("x-forwarded-ssl", "on"),
];
