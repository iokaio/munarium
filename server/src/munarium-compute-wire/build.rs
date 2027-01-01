// SPDX-License-Identifier: Apache-2.0
fn main() -> Result<(), Box<dyn std::error::Error>> {
    std::env::set_var("PROTOC", protoc_bin_vendored::protoc_bin_path()?);
    tonic_build::configure()
        .skip_debug(".munarium.compute.v1")
        .skip_debug(".munarium.compute.v2")
        .compile_protos(&["compute.proto", "queue.proto"], &["."])?;
    Ok(())
}
