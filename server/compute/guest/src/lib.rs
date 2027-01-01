// SPDX-License-Identifier: Apache-2.0
//! Import-free WebAssembly interpreter embedded in the compute worker.

pub const MODULE: &[u8] = include_bytes!("../guest.wasm");
