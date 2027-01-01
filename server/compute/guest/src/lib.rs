// SPDX-License-Identifier: Apache-2.0
//! Import-free WebAssembly interpreter embedded in the compute worker.
//! Both modules come from the same sources. Only their fixed memory differs.

pub const STANDARD: &[u8] = include_bytes!("../guest.wasm");
pub const LARGE: &[u8] = include_bytes!("../guest-large.wasm");
