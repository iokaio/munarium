// SPDX-License-Identifier: Apache-2.0
//! Exercise the built CLI, including the public grader in the root checkout.
#[test]
fn evaluation() {
    let python = if cfg!(windows) { "python" } else { "python3" };
    let status = std::process::Command::new(python)
        .args(["-B", "tests/evaluation.py", env!("CARGO_BIN_EXE_mmctl")])
        .status()
        .expect("Python 3.10 or newer is required for QA1 parity");
    assert!(status.success());
}
