// SPDX-License-Identifier: Apache-2.0
//! Observe the validator and the private Prometheus router without a database.
#[path = "../../../telemetry_profile.rs"]
pub(crate) mod profile;
use super::{op_record, request_id, router, tests::state_with_role, VIA_API};
use crate::config::Role;
use axum::{body::Body, http::Request};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);
impl std::io::Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn telemetry_profile_single_execution_refusal() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .event_format(crate::logging::Log::new(true))
        .with_writer(move || writer.clone())
        .finish();
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let intent = include_str!("../../../contract/examples/query-intent.structured.json");
    let reply = router(state_with_role(Role::All))
        .oneshot(
            Request::post("/v1/contracts/missing/execute")
                .header("content-type", "application/json")
                .header("x-munarium-request-id", "fixture-once")
                .body(Body::from(intent))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(reply.status(), 403);
    let output = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let events: Vec<_> = output
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).unwrap())
        .filter(|line| line["event.name"] == crate::logging::PROBLEM)
        .collect();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["level"], "INFO");
    assert_eq!(events[0]["tenant_id"], "tenant-default");
    assert_eq!(events[0]["request_id"], "fixture-once");
    assert_eq!(events[0]["error.code"], "policy-denied");
}

#[tokio::test]
async fn telemetry_profile_requests() {
    let log = Log::default();
    let writer = log.clone();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .event_format(crate::logging::Log::new(true))
        .with_writer(move || writer.clone())
        .finish();
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    tracing::info!("profile capture started");
    let state = state_with_role(Role::All);
    let api = router(state.clone());
    let id = "x-munarium-request-id";
    let upstream = "req-profile-upstream";
    let asset = "apiVersion: munarium.ioka.io/v1
kind: DataSource
metadata: { name: fictional-document-7367, version: 1 }
spec:
  adapter: postgres
";
    let req = Request::post("/v1/assets/validate?find=fictional-query-3461")
        .header(id, upstream)
        .header(
            "traceparent",
            "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
        )
        .header("tracestate", "fixture=one")
        .header("authorization", "Bearer fictional-credential-4017")
        .header("x-munarium-uid", "profile-user-7851")
        .header("content-type", "text/yaml")
        .body(Body::from(asset))
        .unwrap();
    // Use the same extraction and journal constructor as execute_contract.
    let record = op_record("execute", request_id(req.headers()), VIA_API);
    let response = api.clone().oneshot(req).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()[id], upstream);
    let outside = response.headers()["traceparent"].to_str().unwrap();
    assert!(!outside.contains("4bf92f3577b34da6a3ce929d0e0e4736"));
    assert!(outside.ends_with("-00") && !response.headers().contains_key("tracestate"));
    let trusted = axum::Router::new()
        .route("/", axum::routing::get(|| async {}))
        .layer(axum::middleware::from_fn(
            |req: Request<Body>, next: axum::middleware::Next| {
                crate::correlation::run(true, req, next)
            },
        ))
        .oneshot(
            Request::get("/")
                .header(
                    "traceparent",
                    "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01",
                )
                .header("tracestate", "fixture=one")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(trusted.headers()["traceparent"]
        .to_str()
        .unwrap()
        .contains("4bf92f3577b34da6a3ce929d0e0e4736"));
    let get = |url| Request::get(url).body(Body::empty()).unwrap();
    let health = api.oneshot(get("/healthz")).await.unwrap();
    assert_eq!(health.status(), 200);
    state
        .metrics
        .execution("ok", std::time::Duration::from_millis(42));
    let scrape = crate::ops::router(state)
        .oneshot(get("/metrics"))
        .await
        .unwrap();
    assert_eq!(scrape.status(), 200);
    let prometheus = scrape.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain");
    let text = String::from_utf8(
        axum::body::to_bytes(scrape.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let log = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(log.contains("profile capture started"));
    assert!(!log.contains("fixture=one"));
    let observed = log
        .lines()
        .filter_map(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .any(|line| {
            line["level"] == "DEBUG"
                && line["target"] == "munarium_requests"
                && line["request_id"] == upstream
                && line["trace_id"] == outside[3..35]
                && line["span_id"] == outside[36..52]
                && line["link.trace_id"] == "4bf92f3577b34da6a3ce929d0e0e4736"
        });
    profile::verify("matrix", "trace_fields", &[("log.trace", observed)]);
    profile::verify(
        "matrix",
        "safety",
        &[
            (
                "safety.markers",
                [
                    "fictional-query-3461",
                    "fictional-document-7367",
                    "fictional-credential-4017",
                ]
                .iter()
                .all(|s| !text.contains(s) && !log.contains(s)),
            ),
            (
                "safety.user",
                !log.contains("profile-user-7851") && !text.contains("profile-user-7851"),
            ),
        ],
    );
    profile::verify(
        "matrix",
        "http",
        &[
            (
                "http.accept",
                record.request_id.as_deref() == Some(upstream),
            ),
            ("http.return", response.headers().contains_key(id)),
            (
                "http.all",
                health.headers().contains_key(id) && response.headers().contains_key(id),
            ),
            ("http.log", log.contains(upstream)),
            (
                "http.parent",
                response.headers().contains_key("traceparent")
                    || log.contains("4bf92f3577b34da6a3ce929d0e0e4736"),
            ),
            (
                "http.state",
                trusted.headers()["tracestate"] == "fixture=one",
            ),
            (
                "http.trust",
                include_str!("correlation.rs").contains("TRACE_TRUST_INBOUND"),
            ),
        ],
    );
    let build = text
        .lines()
        .find(|l| l.starts_with("munarium_matrix_build_info{"))
        .unwrap();
    assert!(build.contains("version=\"") && build.contains("role=\""));
    let counter = text
        .lines()
        .find(|l| l.contains("executions_total{"))
        .unwrap();
    let buckets: Vec<_> = text
        .lines()
        .filter(|l| l.contains("execute_duration_") && l.contains("_bucket{"))
        .map(|l| l.split("le=\"").nth(1).unwrap().split('"').next().unwrap())
        .collect();
    assert_eq!(buckets.last(), Some(&"+Inf"));
    let spec: serde_json::Value =
        serde_json::from_str(include_str!("../../../telemetry-profile.json")).unwrap();
    let expected: Vec<_> = spec["duration_seconds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| (n.as_f64().unwrap() * 1000.).to_string())
        .collect();
    profile::verify(
        "matrix",
        "metrics",
        &[
            ("metrics.ops", prometheus),
            ("metrics.names", counter.starts_with("munarium_matrix_")),
            (
                "metrics.seconds",
                text.contains("execute_duration_seconds_sum{"),
            ),
            (
                "metrics.counters",
                text.contains("executions_total counter"),
            ),
            ("metrics.buckets", buckets[..buckets.len() - 1] == expected),
            (
                "metrics.labels",
                counter.ends_with("{result=\"ok\"} 1") && !text.contains(upstream),
            ),
            ("metrics.build", build.contains("revision=\"")),
            ("metrics.contract", counter.contains("outcome=\"")),
        ],
    );
}

// The parent never reads its child's stdout. Use a separate process so a
// regression has a deadline and cannot hold the rest of the suite open.
#[tokio::test]
async fn telemetry_profile_unread_log_pipe() {
    use std::{
        env,
        process::{Command, Stdio},
        time::{Duration, Instant},
    };
    const CHILD: &str = "PROFILE_UNREAD_PIPE_CHILD";
    if env::var_os(CHILD).is_some() {
        crate::logging::init();
        let state = state_with_role(Role::All);
        let app = router(state.clone());
        let line = "x".repeat(32 * 1024);
        for _ in 0..96 {
            tracing::info!(%line,"fill output");
        }
        let get = |url| Request::get(url).body(Body::empty()).unwrap();
        assert_eq!(
            app.clone().oneshot(get("/healthz")).await.unwrap().status(),
            200
        );
        let intent = include_str!("../../../contract/examples/query-intent.structured.json");
        let req = Request::post("/v1/contracts/missing/execute")
            .header("content-type", "application/json")
            .body(Body::from(intent))
            .unwrap();
        let reply = app.oneshot(req).await.unwrap();
        assert_eq!(reply.status(), 403);
        let scrape = crate::ops::router(state)
            .oneshot(get("/metrics"))
            .await
            .unwrap();
        assert_eq!(scrape.status(), 200);
        let bytes = axum::body::to_bytes(scrape.into_body(), usize::MAX)
            .await
            .unwrap();
        let dropped = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .find_map(|s| s.strip_prefix("munarium_matrix_log_dropped_lines_total "))
            .unwrap()
            .parse::<u64>()
            .unwrap();
        assert!(dropped > 0);
        tracing::error!("last diagnostic");
        // The sentinel also proves the subprocess actually ran this test.
        crate::logging::output::exit(42);
    }

    let mut cmd = Command::new(env::current_exe().unwrap());
    cmd.env_clear();
    for name in ["SystemRoot", "TEMP", "TMP", "TMPDIR"] {
        if let Some(value) = env::var_os(name) {
            cmd.env(name, value);
        }
    }
    let mut child = cmd
        .args(["telemetry_profile_unread_log_pipe", "--nocapture"])
        .env(CHILD, "1")
        .env("MUNARIUM_LOG_FORMAT", "json")
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            assert_eq!(status.code(), Some(42));
            break;
        }
        if start.elapsed() > Duration::from_secs(15) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("unread output held a request or shutdown");
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
