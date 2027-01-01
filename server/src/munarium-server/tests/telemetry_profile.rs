// SPDX-License-Identifier: Apache-2.0
//! Exercise the binary's formatter before it opens listeners or a database.
#[path = "../../../telemetry_profile.rs"]
mod profile;

use serde_json::Value;
use std::process::Command;

fn boot(settings: &[(&str, &str)]) -> String {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_munarium-server"));
    cmd.env_clear();
    if let Some(root) = std::env::var_os("SystemRoot") {
        cmd.env("SystemRoot", root);
    }
    let out = cmd
        .env("TOKIO_WORKER_THREADS", "1")
        .env("MUNARIUM_TELEMETRY_TEST_UNKNOWN", "fixture")
        .envs(settings.iter().copied())
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2), "expected configuration refusal");
    String::from_utf8(out.stdout).unwrap()
}

#[test]
fn telemetry_profile_startup() {
    let default = boot(&[]);
    let common = boot(&[("MUNARIUM_LOG_FORMAT", "json")]);
    let filtered = boot(&[("MUNARIUM_LOG", "off")]);
    let original = common.clone();
    let line: Value =
        serde_json::from_str(original.lines().next().expect("a startup event")).unwrap();
    assert!(line["fields"]["message"]
        .as_str()
        .unwrap()
        .contains("unknown MUNARIUM"));
    let text = |s: &str| s.contains("WARN") && !s.starts_with('{');
    assert!(text(&boot(&[("MUNARIUM_LOG_FORMAT", "text")])));
    boot(&[("MUNARIUM_LOG", "bad=bogus")]);
    let image = include_str!("../../../Dockerfile");
    let source = concat!(
        include_str!("../src/main.rs"),
        include_str!("../src/lib.rs"),
        include_str!("../src/settings/catalog.rs")
    );
    let lock = include_str!("../../../Cargo.lock");
    let exporter = lock.contains("name = \"opentelemetry-otlp\"");
    let spec: Value =
        serde_json::from_str(include_str!("../../../telemetry-profile.json")).unwrap();
    let names = spec["spans"]["server"].as_array().unwrap();
    assert!(!names.is_empty());
    profile::verify(
        "server",
        "trace",
        &[
            ("trace.export", exporter),
            (
                "trace.spans",
                exporter && names.iter().all(|n| source.contains(n.as_str().unwrap())),
            ),
        ],
    );
    let field = |key: &str| line.get(key).or_else(|| line["fields"].get(key)).is_some();
    let stamp = line["timestamp"].as_str().unwrap();
    assert!(stamp.ends_with('Z') && stamp.contains('T'));
    profile::verify(
        "server",
        "log",
        &[
            ("log.filter", filtered.is_empty()),
            ("log.format", common.starts_with('{')),
            ("log.text", text(&default)),
            ("log.image", image.contains("LOG_FORMAT=json")),
            ("log.redact", source.contains("LOG_REDACT_TENANT")),
            (
                "log.json",
                original
                    .lines()
                    .all(|s| serde_json::from_str::<Value>(s).is_ok()),
            ),
            (
                "log.timestamp",
                stamp.len() == 24 && stamp.as_bytes()[19] == b'.',
            ),
            ("log.level", line["level"] == "WARN"),
            ("log.message", field("message")),
            ("log.service", field("service.name")),
            ("log.version", field("service.version")),
            ("log.instance", field("service.instance.id")),
            ("log.event", field("event.name")),
            ("log.error", field("error.code")),
            ("log.tenant", field("tenant_id")),
            ("log.trace", field("trace_id") && field("span_id")),
        ],
    );
}
