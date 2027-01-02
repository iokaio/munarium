// SPDX-License-Identifier: Apache-2.0

//! Capture the reference service's real diagnostics on both output streams.
mod common;
#[path = "../telemetry_profile.rs"]
mod profile;
use serde_json::{Value, json};
use std::process::Command;

const ID: &str = "x-munarium-request-id";
const UPSTREAM: &str = "req-profile-upstream";
const USER: &str = "profile-user-7851";
const QUERY: &str = "fictional-query-3461";
const DOC: &str = "fictional-document-7367";
const KEY: &str = "fictional-credential-4017";

async fn requests() {
    let config = munarium_lens::Config::from_env().unwrap();
    let listener = tokio::net::TcpListener::bind(config.listen).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let (stop, shutdown) = tokio::sync::oneshot::channel();
    let service = tokio::spawn(async move {
        munarium_lens::serve_with(listener, &config, async move {
            let _ = shutdown.await;
        })
        .await
        .unwrap();
    });
    let body = json!({"model":"lens-reference/rerank-v1","query":QUERY,"documents":[DOC]});
    let response = common::request_with_headers(
        addr,
        "POST",
        "/v1/rerank",
        Some(&body.to_string()),
        &[
            ("Authorization", &format!("Bearer {KEY}")),
            ("x-munarium-uid", USER),
            (ID, UPSTREAM),
            (
                "traceparent",
                "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
            ),
            ("tracestate", "fixture=one"),
        ],
    )
    .await;
    let health = common::request(addr, "GET", "/healthz", None).await;
    // The service scrape is useful but does not meet the separate ops listener rule.
    let scrape_addr = addr;
    let metrics = common::request(scrape_addr, "GET", "/metrics", None).await;
    stop.send(()).unwrap();
    service.await.unwrap();
    assert_eq!(response.status, 200);
    assert_eq!(health.status, 204);
    assert_eq!(metrics.status, 200);
    assert!(metrics.head.contains("text/plain; version=0.0.4"));
    let text = &metrics.body;
    assert!([KEY, DOC, QUERY, USER].iter().all(|s| !text.contains(s)));
    let samples: Vec<_> = text.lines().filter(|line| !line.starts_with('#')).collect();
    assert!(text.contains("# TYPE munarium_lens_log_dropped_lines_total counter\n"));
    assert_eq!(
        samples
            .iter()
            .filter(|s| s.starts_with("munarium_lens_log_dropped_lines_total"))
            .count(),
        1
    );
    assert!(samples.contains(&"munarium_lens_log_dropped_lines_total 0"));
    let samples: Vec<_> = samples
        .into_iter()
        .filter(|s| *s != "munarium_lens_log_dropped_lines_total 0")
        .collect();
    assert!(!samples.is_empty());
    profile::verify(
        "lens",
        "metrics",
        &[
            (
                "metrics.ops",
                scrape_addr != addr && metrics.status == 200 && metrics.head.contains("text/plain"),
            ),
            (
                "metrics.names",
                samples.iter().all(|s| s.starts_with("munarium_lens_")),
            ),
            ("metrics.seconds", text.contains("_seconds")),
            (
                "metrics.counters",
                samples.iter().all(|s| s.contains("_total{")),
            ),
            ("metrics.buckets", text.contains("_bucket{")),
            (
                "metrics.labels",
                samples.iter().all(|s| {
                    s.split_once('{')
                        .is_some_and(|(_, labels)| labels.starts_with("stage=\"reranking\"} "))
                }),
            ),
            ("metrics.build", text.contains("build_info{")),
            ("metrics.contract", text.contains("outcome=\"")),
        ],
    );
    // Only send observations to the harness, never header values.
    let headers = json!({
        "accepted":response.head.contains(UPSTREAM),
        "returned":response.head.contains(ID),
        "health":health.head.contains(ID),
        "parent":response.head.contains("traceparent:"),
        "state":response.head.contains("tracestate:")
    });
    println!("\nprofile-headers {headers}");
}

fn capture(settings: &[(&str, &str)]) -> (String, String) {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.env_clear();
    if let Some(root) = std::env::var_os("SystemRoot") {
        child.env("SystemRoot", root);
    }
    let output = child
        .args(["--exact", "telemetry_profile", "--nocapture"])
        .env("LENS_TELEMETRY_PROFILE_TEST_CHILD", "1")
        .env("LENS_TLS", "disabled")
        .env("LENS_HOST", "127.0.0.1")
        .env("LENS_PORT", "0")
        .env("LENS_RERANKING_BACKEND", "reference")
        .envs(settings.iter().copied())
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "reference service or profile check failed"
    );
    (
        String::from_utf8(output.stdout).unwrap(),
        String::from_utf8(output.stderr).unwrap(),
    )
}

#[tokio::test]
async fn telemetry_profile() {
    if std::env::var("LENS_TELEMETRY_PROFILE_TEST_CHILD").as_deref() == Ok("1") {
        tokio::time::timeout(std::time::Duration::from_secs(10), requests())
            .await
            .unwrap();
        return;
    }
    let (out, err) = capture(&[
        ("MUNARIUM_LOG_FORMAT", "json"),
        ("MUNARIUM_TRACE_TRUST_INBOUND", "true"),
    ]);
    let (default_out, default) = capture(&[]);
    let (filtered_out, filtered) = capture(&[("MUNARIUM_LOG", "off")]);
    let log = [&out, &err, &default_out, &default, &filtered_out, &filtered]
        .into_iter()
        .map(String::as_str)
        .collect::<String>();
    assert!(err.contains("Lens listening on 127.0.0.1:"));
    profile::verify(
        "lens",
        "safety",
        &[
            (
                "safety.markers",
                [KEY, DOC, QUERY].iter().all(|s| !log.contains(s)),
            ),
            ("safety.user", !log.contains(USER)),
        ],
    );
    let header: Value = serde_json::from_str(
        out.lines()
            .find_map(|line| line.strip_prefix("profile-headers "))
            .unwrap(),
    )
    .unwrap();
    assert!(err.contains("trace_id=4bf92f3577b34da6a3ce929d0e0e4736"));
    assert!(!err.contains("fixture=one"));
    assert!(default.contains("link.trace_id=4bf92f3577b34da6a3ce929d0e0e4736"));
    assert!(!default.contains(" trace_id=4bf92f3577b34da6a3ce929d0e0e4736"));
    let source = concat!(
        include_str!("../src/correlation.rs"),
        include_str!("../src/lib.rs"),
        include_str!("../src/config.rs"),
        include_str!("../src/main.rs")
    );
    profile::verify(
        "lens",
        "http",
        &[
            (
                "http.accept",
                header["accepted"] == true || log.contains(UPSTREAM),
            ),
            ("http.return", header["returned"] == true),
            (
                "http.all",
                header["returned"] == true && header["health"] == true,
            ),
            ("http.log", log.contains(UPSTREAM)),
            (
                "http.parent",
                header["parent"] == true || log.contains("4bf92f3577b34da6a3ce929d0e0e4736"),
            ),
            (
                "http.state",
                header["state"] == true || log.contains("fixture=one"),
            ),
            ("http.trust", source.contains("TRACE_TRUST_INBOUND")),
        ],
    );
    let line = out
        .lines()
        .find_map(|s| serde_json::from_str::<Value>(s).ok())
        .unwrap_or_default();
    let field = |key: &str| line.get(key).or_else(|| line["fields"].get(key)).is_some();
    profile::verify(
        "lens",
        "log",
        &[
            ("log.filter", filtered.is_empty()),
            ("log.format", line.is_object()),
            (
                "log.text",
                default.contains("WARN") || default_out.contains("WARN"),
            ),
            (
                "log.image",
                include_str!("../Dockerfile").contains("LOG_FORMAT=json"),
            ),
            ("log.redact", source.contains("LOG_REDACT_TENANT")),
            ("log.json", line.is_object()),
            ("log.timestamp", field("timestamp")),
            ("log.level", field("level")),
            ("log.message", field("message")),
            ("log.service", field("service.name")),
            ("log.version", field("service.version")),
            ("log.instance", field("service.instance.id")),
            ("log.event", field("event.name")),
            ("log.error", field("error.code")),
            ("log.tenant", field("tenant_id")),
            (
                "log.trace",
                err.contains(" trace_id=") && err.contains(" span_id="),
            ),
        ],
    );
    let spec: Value = serde_json::from_str(include_str!("../telemetry-profile.json")).unwrap();
    let names = spec["spans"]["lens"].as_array().unwrap();
    assert!(!names.is_empty());
    let exporter = include_str!("../Cargo.lock").contains("name = \"opentelemetry-otlp\"");
    profile::verify(
        "lens",
        "trace",
        &[
            ("trace.export", exporter),
            (
                "trace.spans",
                exporter && names.iter().all(|n| source.contains(n.as_str().unwrap())),
            ),
        ],
    );
}
