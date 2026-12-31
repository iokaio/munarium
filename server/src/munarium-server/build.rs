// SPDX-License-Identifier: Apache-2.0
//! Tells the tests whether a test database was configured when they were
//! built, so that a PostgreSQL test without one is reported as ignored and
//! never as passed. It has no effect on the server binary.

const DATABASE: &str = "MUNARIUM_TEST_DATABASE_URL";

fn main() {
    println!("cargo::rustc-check-cfg=cfg(munarium_test_database)");
    println!("cargo::rerun-if-env-changed={DATABASE}");
    println!("cargo::rerun-if-changed=build.rs");
    if std::env::var_os(DATABASE).is_some_and(|url| !url.is_empty()) {
        println!("cargo::rustc-cfg=munarium_test_database");
    }
}
