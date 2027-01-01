// SPDX-License-Identifier: Apache-2.0
#[path = "src/config.rs"]
mod config;
const SANDBOX_BYTES: u64 = 128 * 1024 * 1024;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=src/config.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS")? != "linux" {
        return Ok(());
    }
    let mut cfg = config::settings();
    cfg.target(&std::env::var("TARGET")?)?
        .cranelift_nan_canonicalization(true);
    let engine = wasmtime::Engine::new(&cfg)?;
    let compiled = engine.precompile_module(guest::MODULE)?;
    let dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    std::fs::write(dir.join("guest.cwasm"), compiled)?;
    Ok(())
}
