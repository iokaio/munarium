// SPDX-License-Identifier: Apache-2.0
#[path = "src/config.rs"]
mod config;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-changed=src/config.rs");
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS")? != "linux" {
        return Ok(());
    }
    let dir = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    for (name, module, mib) in [
        ("guest.cwasm", guest::STANDARD, 128),
        ("guest-large.cwasm", guest::LARGE, 512),
    ] {
        let mut cfg = config::settings(mib << 20);
        cfg.target(&std::env::var("TARGET")?)?
            .cranelift_nan_canonicalization(true);
        let compiled = wasmtime::Engine::new(&cfg)?.precompile_module(module)?;
        std::fs::write(dir.join(name), compiled)?;
    }
    Ok(())
}
