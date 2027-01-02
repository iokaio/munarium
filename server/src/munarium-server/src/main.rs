// SPDX-License-Identifier: Apache-2.0
//! Dispatch the isolated PDF child before starting the Server.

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
#![allow(clippy::result_large_err, clippy::too_many_arguments)]

fn main() {
    // The isolated PDF extraction child (R3/B4) is this same binary under a
    // private role argument. It dispatches before anything else runs: no
    // runtime, no logging, no configuration, and nothing read from the
    // (deliberately empty) environment.
    let mut args = std::env::args_os();
    if args.nth(1).as_deref()
        == Some(std::ffi::OsStr::new(
            munarium_extract::isolated::CHILD_ROLE_ARG,
        ))
    {
        let rest: Vec<std::ffi::OsString> = args.collect();
        std::process::exit(munarium_extract::isolated::run_child(&rest));
    }

    munarium_server::run();
}
