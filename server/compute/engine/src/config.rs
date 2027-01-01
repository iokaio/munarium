// SPDX-License-Identifier: Apache-2.0
// Identical memory layout and features in the compiler and the child.
pub fn settings(sandbox_bytes: u64) -> wasmtime::Config {
    let mut cfg = wasmtime::Config::new();
    cfg.consume_fuel(true)
        .epoch_interruption(true)
        .wasm_relaxed_simd(false)
        .wasm_simd(false)
        .wasm_backtrace_max_frames(None)
        .max_wasm_stack(8 * 1024 * 1024)
        .async_stack_size(10 * 1024 * 1024)
        .memory_init_cow(false)
        .memory_reservation(sandbox_bytes)
        .memory_guard_size(65536)
        .memory_reservation_for_growth(0);
    cfg
}
