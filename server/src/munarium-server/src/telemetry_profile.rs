// SPDX-License-Identifier: Apache-2.0
//! Check the capture middleware, both outbound clients and the real ops scrape.
#[path = "../../../telemetry_profile.rs"]
pub(crate) mod profile;

use crate::test_support::{
    certs::RunPki,
    stubs::{self, Condition, Transport},
};
use axum::{
    body::Body,
    http::{Request, StatusCode},
    response::IntoResponse,
    Json,
};
use munarium_core::inference::{InferenceEndpoint, RerankCall};
use serde_json::{json, Value};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tower::ServiceExt;

const ID: &str = "x-munarium-request-id";
const UPSTREAM: &str = "req-profile-upstream";
const PARENT: &str = "00-4bf92f3577b34da6a3ce929d0e0e4736-00f067aa0ba902b7-01";
const QUERY: &str = "fictional-query-3461";
const DOC: &str = "fictional-document-7367";
const KEY: &str = "fictional-credential-4017";
const USER: &str = "profile-user-7851";

#[tokio::test]
async fn telemetry_profile_requests() {
    let logs = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .event_format(crate::SqlxOptionLogFormat(crate::logging::Log::new(true)))
        .with_writer(Arc::new(logs.reopen().unwrap()))
        .finish();
    // With only one dispatcher, a thread without this subscriber can cache
    // the HTTP span as disabled when it reaches the callsite first.
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let pki = RunPki::generate();
    let matrix = stubs::matrix(&pki, Transport::Plaintext, Condition::Healthy).await;
    matrix.set(
        "GET",
        "/version",
        stubs::Reply::Json(
            200,
            serde_json::from_str(include_str!(
                "../../../tests/fixtures/matrix-management/version.json"
            ))
            .unwrap(),
        ),
    );
    let lens = stubs::inference(&pki, Transport::Plaintext, Condition::Healthy).await;
    lens.set(
        "POST",
        "/v1/rerank",
        stubs::Reply::Json(
            200,
            json!({"model":"r","results":[{"index":0,"relevance_score":0.8}]}),
        ),
    );
    // A separate provider uses the same outbound transport. It must never
    // receive the context destined for Matrix and Lens.
    let other = stubs::Stub::start(&pki, Transport::Plaintext).await;
    other.set(
        "GET",
        "/api/tags",
        stubs::Reply::Json(200, json!({"models":[{"name":"fixture"}]})),
    );
    let local = munarium_providers::parse_provider_config(&format!(
        "apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {{name: other}}
spec:
  provider: ollama
  endpoint: {}
  models:
    complete: [fixture]
    fast: fixture
",
        other.url()
    ))
    .unwrap();
    let provider = Arc::new(munarium_providers::build_provider(&local).unwrap());
    let mut config = crate::providers_api::usage_tests::test_config(
        None,
        crate::config::AuthMode::Static(vec![(
            KEY.into(),
            "profile-tenant".into(),
            crate::config::StaticRole::Mgmt,
        )]),
        false,
    );
    config.matrix_base_url = Some(matrix.url());
    let memory = crate::body_budget::Budget::new(None, None).unwrap();
    let client = crate::matrix_mgmt::Client::from_config(&config, memory)
        .unwrap()
        .unwrap();
    let url = lens.url();
    let yaml = format!(
        "apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {{name: lens}}
spec:
  provider: openai-compatible
  endpoint: {url}/v1
  models:
    rerank: [r]
  budgets: {{dailyTotalTokens: 1000}}
"
    );
    let doc = munarium_providers::parse_provider_config(&yaml).unwrap();
    let endpoint = munarium_providers::openai_compatible::OpenAiCompatibleEndpoint::new(
        &doc.spec,
        &config.outbound,
    )
    .unwrap();
    let state = crate::state::AppState::new(config).await.unwrap();
    let req = Request::post("/v1/providers/row-403/inference-probe")
        .header("authorization", format!("Bearer {KEY}"))
        .header("content-type", "application/json")
        .header("x-munarium-uid", USER)
        .header(ID, UPSTREAM)
        .header("traceparent", PARENT)
        .header("tracestate", "fixture=one")
        .body(Body::from(
            json!({"query":QUERY,"documents":[DOC]}).to_string(),
        ))
        .unwrap();
    let tenant = crate::rest::auth_ctx(&state, req.headers()).unwrap();
    // Emit an event inside the production request span and call the production
    // clients there so the test also observes future automatic propagation.
    let client = Arc::new(client);
    let endpoint = Arc::new(endpoint);
    let app = axum::Router::new()
        .route(
            "/v1/providers/{name}/inference-probe",
            axum::routing::post(
                move |axum::Extension(id): axum::Extension<crate::middleware::RequestId>,
                      Json(body): Json<Value>| {
                    let client = client.clone();
                    let endpoint = endpoint.clone();
                    let provider = provider.clone();
                    async move {
                        assert!(body["query"] == QUERY && body["documents"][0] == DOC);
                        tracing::info!("profile request");
                        client.version(&id.0).await.unwrap();
                        assert!(provider.health().await.unwrap().healthy);
                        endpoint
                            .rerank(RerankCall {
                                model: "r",
                                query: QUERY,
                                documents: &[DOC.into()],
                                deadline: Instant::now() + Duration::from_secs(5),
                            })
                            .await
                            .unwrap();
                        StatusCode::OK
                    }
                },
            ),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::capture,
        ))
        .layer(axum::middleware::from_fn(
            |req: Request<Body>, next: axum::middleware::Next| async move {
                let context =
                    munarium_providers::request_context::Context::read(req.headers(), true);
                crate::correlation::run(context, req, next).await
            },
        ));
    let response = app.oneshot(req).await.unwrap();
    assert_eq!(response.status(), 200);
    let id = response.headers()[ID].to_str().unwrap();
    let parent = response.headers()["traceparent"].to_str().unwrap();
    assert_eq!(&parent[3..35], &PARENT[3..35]);
    assert_ne!(&parent[36..52], &PARENT[36..52]);
    assert_eq!(response.headers()["tracestate"], "fixture=one");
    let unrelated = other.seen();
    assert_eq!(unrelated.len(), 1);
    let carries_context = |headers: &[(String, String)]| {
        headers.iter().any(|(name, _)| {
            [ID, "traceparent", "tracestate"]
                .iter()
                .any(|key| name.eq_ignore_ascii_case(key))
        })
    };
    assert!(!carries_context(&unrelated[0].headers));
    // Negative controls for each forbidden header, including an empty value.
    for name in [ID, "traceparent", "tracestate"] {
        let mut polluted = unrelated[0].headers.clone();
        polluted.push((name.into(), String::new()));
        assert!(carries_context(&polluted), "{name}");
    }
    let real = crate::rest::router(state.clone());
    const DISCARDED: &str = "discarded-fixture-750";
    for req in [
        Request::get("/healthz")
            .header(ID, DISCARDED)
            .header(ID, "other-id"),
        Request::get("/healthz").header(ID, format!("{DISCARDED} bad")),
    ] {
        let rejected = real
            .clone()
            .oneshot(req.body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(rejected.status(), 200);
        assert!(rejected.headers()[ID].to_str().unwrap().starts_with("req-"));
    }
    let get = |url| Request::get(url).body(Body::empty()).unwrap();
    let health = real.clone().oneshot(get("/healthz")).await.unwrap();
    assert_eq!(health.status(), 200);
    let ordinary = real
        .oneshot(
            Request::get("/v1/sessions/fixture")
                .header("traceparent", PARENT)
                .header("tracestate", "fixture=one")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert!(!ordinary.status().is_success());
    let outside = ordinary.headers()["traceparent"].to_str().unwrap();
    assert_ne!(&outside[3..35], &PARENT[3..35]);
    assert!(outside.ends_with("-00") && !ordinary.headers().contains_key("tracestate"));
    let console = state
        .console_audit
        .begin(
            &tenant,
            None,
            crate::dashboard::SignInKind::Token,
            None,
            crate::console_audit::ServerAction::SignIn,
        )
        .await
        .unwrap()
        .finish_response(
            &state.console_audit,
            crate::console_audit::Completion::Ok,
            StatusCode::OK.into_response(),
        )
        .await;
    let scrape = crate::ops::router(state)
        .oneshot(get("/metrics"))
        .await
        .unwrap();
    assert_eq!(scrape.status(), 200);
    let prometheus = scrape.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/plain");
    let metrics = String::from_utf8(
        axum::body::to_bytes(scrape.into_body(), usize::MAX)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    let log = std::fs::read_to_string(logs.path()).unwrap();
    let event = log
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|v| v["fields"]["message"] == "profile request")
        .unwrap();
    profile::verify(
        "server",
        "safety",
        &[
            ("safety.markers", markers_absent(&log, &metrics)),
            (
                "safety.user",
                !log.contains(USER) && !metrics.contains(USER),
            ),
        ],
    );
    profile::verify(
        "server",
        "trace_fields",
        &[(
            "log.trace",
            event["trace_id"] == parent[3..35] && event["span_id"] == parent[36..52],
        )],
    );
    assert!(!log.contains("fixture=one") && !log.contains(DISCARDED));
    assert!(log
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .any(|line| line["link.trace_id"] == PARENT[3..35]));
    assert!(log
        .lines()
        .filter_map(|s| serde_json::from_str::<Value>(s).ok())
        .any(|line| line["target"] == "munarium_requests"
            && line["level"] == "DEBUG"
            && line["request_id"] == UPSTREAM));
    assert_eq!(console.headers()[ID], console.headers()["x-request-id"]);
    let outbound = |calls: Vec<stubs::Seen>| {
        assert_eq!(calls.len(), 1);
        for (key, expected) in [
            (ID, id),
            ("traceparent", parent),
            ("tracestate", "fixture=one"),
        ] {
            let values: Vec<_> = calls[0]
                .headers
                .iter()
                .filter(|(k, _)| k == key)
                .map(|(_, v)| v.as_str())
                .collect();
            assert_eq!(values, [expected]);
        }
        let has = |key: &str| {
            calls[0]
                .headers
                .iter()
                .any(|(k, v)| k == key && !v.is_empty() && (key != ID || v == id))
        };
        (has(ID), has("traceparent"), has("tracestate"))
    };
    let m = outbound(matrix.seen());
    let l = outbound(lens.seen());
    profile::verify(
        "server",
        "server_only",
        &[
            (
                "console.legacy",
                console.headers().contains_key("x-request-id"),
            ),
            ("console.standard", console.headers().contains_key(ID)),
            ("matrix.request", m.0),
            ("lens.request", l.0),
            ("matrix.trace", m.1 && m.2),
            ("lens.trace", l.1 && l.2),
        ],
    );
    profile::verify(
        "server",
        "http",
        &[
            ("http.accept", id == UPSTREAM),
            (
                "http.return",
                !id.is_empty() && ordinary.headers().contains_key(ID),
            ),
            (
                "http.all",
                health.headers().contains_key(ID) && console.headers().contains_key(ID),
            ),
            ("http.log", event["request_id"] == id),
            ("http.parent", m.1 || l.1),
            ("http.state", m.2 || l.2),
            (
                "http.trust",
                include_str!("settings/catalog.rs").contains("TRACE_TRUST_INBOUND"),
            ),
        ],
    );
    check_metrics(&metrics, prometheus);
}

fn markers_absent(log: &str, metrics: &str) -> bool {
    [QUERY, DOC, KEY]
        .iter()
        .all(|s| !log.contains(s) && !metrics.contains(s))
}

#[test]
fn telemetry_profile_rejects_markers_in_either_stream() {
    for marker in [QUERY, DOC, KEY] {
        assert!(!markers_absent(&format!("event {marker}"), "sample 1"));
        assert!(!markers_absent(
            "event",
            &format!(r#"sample{{label="{marker}"}} 1"#)
        ));
    }
}

fn check_metrics(text: &str, prometheus: bool) {
    let route = "route=\"/v1/providers/{name}/inference-probe\"";
    let counter = text
        .lines()
        .find(|l| l.starts_with("munarium_http_requests_total{") && l.contains(route))
        .unwrap();
    let buckets: Vec<_> = text
        .lines()
        .filter(|l| {
            l.starts_with("munarium_http_request_duration_seconds_bucket{") && l.contains(route)
        })
        .map(|l| l.split("le=\"").nth(1).unwrap().split('"').next().unwrap())
        .collect();
    assert_eq!(buckets.last(), Some(&"+Inf"));
    let profile: Value =
        serde_json::from_str(include_str!("../../../telemetry-profile.json")).unwrap();
    let expected: Vec<_> = profile["duration_seconds"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n.as_f64().unwrap().to_string())
        .collect();
    let build = text
        .lines()
        .find(|l| l.starts_with("munarium_build_info{"))
        .unwrap();
    assert!(build.contains("version=\""));
    let bounded = counter.contains(
        r#"plane="rest",route="/v1/providers/{name}/inference-probe",method="POST",status_class="2xx"} 1"#,
    );
    profile::verify(
        "server",
        "metrics",
        &[
            ("metrics.ops", prometheus),
            ("metrics.names", counter.starts_with("munarium_")),
            (
                "metrics.seconds",
                text.contains("munarium_http_request_duration_seconds_sum{"),
            ),
            (
                "metrics.counters",
                text.contains("# TYPE munarium_http_requests_total counter"),
            ),
            ("metrics.buckets", buckets[..buckets.len() - 1] == expected),
            (
                "metrics.labels",
                bounded && !text.contains("row-403") && !text.contains("profile-tenant"),
            ),
            ("metrics.build", build.contains("revision=\"")),
            (
                "metrics.contract",
                text.contains("munarium_server_matrix_calls_total{"),
            ),
        ],
    );
}

#[tokio::test]
async fn telemetry_profile_user_attribution_stays_in_audit() {
    use crate::middleware::{capture, GrpcCaptureLayer};
    use tower::Layer;

    let logs = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_max_level(tracing::Level::DEBUG)
        .event_format(crate::SqlxOptionLogFormat(crate::logging::Log::new(true)))
        .with_writer(Arc::new(logs.reopen().unwrap()))
        .finish();
    let _second = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _guard = tracing::subscriber::set_default(subscriber);
    let mut config = crate::providers_api::usage_tests::test_config(
        None,
        crate::config::AuthMode::Static(vec![(
            KEY.into(),
            "west".into(),
            crate::config::StaticRole::Mgmt,
        )]),
        false,
    );
    let secret = uuid::Uuid::new_v4().simple().to_string().into_bytes();
    let token = munarium_access::issue(
        &secret,
        "fictional-subject-3269",
        "west",
        0,
        vec![],
        vec!["capabilities_read".into()],
        None,
        300,
        uuid::Uuid::new_v4().to_string(),
    )
    .unwrap()
    .0;
    config.token_secret = Some(secret);
    let state = crate::state::AppState::new(config).await.unwrap();

    const CALLER: &str = "fictional-user-7264";
    const SEGMENT: &str = "fictional-path-2873";
    let mismatch = crate::rest::router(state.clone())
        .oneshot(
            Request::get("/v1/capabilities")
                .header("authorization", format!("Bearer {token}"))
                .header("x-munarium-uid", CALLER)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(mismatch.status(), StatusCode::FORBIDDEN);
    let problem = axum::body::to_bytes(mismatch.into_body(), 8192)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&problem).contains("uid-mismatch"));
    let mut ids = Vec::new();
    for status in [StatusCode::OK, StatusCode::FORBIDDEN] {
        let app = axum::Router::new()
            .route(
                "/v1/sessions/{id}",
                axum::routing::get(move || async move {
                    tracing::info!(status = status.as_u16(), "profile HTTP handler");
                    status
                }),
            )
            .layer(axum::middleware::from_fn_with_state(state.clone(), capture));
        let reply = app
            .oneshot(
                Request::get(format!("/v1/sessions/{SEGMENT}"))
                    .header("x-munarium-uid", CALLER)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reply.status(), status);
        ids.push(reply.headers()[ID].to_str().unwrap().to_owned());
    }

    let rpc = tower::service_fn(|_: Request<tonic::body::BoxBody>| async {
        tracing::info!("profile RPC handler");
        Ok::<_, std::convert::Infallible>(tonic::Status::permission_denied("refused").into_http())
    });
    let reply = GrpcCaptureLayer {
        state: state.clone(),
    }
    .layer(rpc)
    .oneshot(
        Request::post("/mmp.v1.CommandService/CreateVersion")
            .header("authorization", format!("Bearer {KEY}"))
            .header("munarium-uid", CALLER)
            .header(ID, UPSTREAM)
            .header("traceparent", PARENT)
            .header("tracestate", "fixture=one")
            .body(tonic::body::empty_body())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(reply.headers()["grpc-status"], "7");
    assert_eq!(reply.headers()[ID], UPSTREAM);
    assert!(!reply.headers()["traceparent"]
        .to_str()
        .unwrap()
        .contains(&PARENT[3..35]));
    assert!(!reply.headers().contains_key("tracestate"));
    drop(reply);

    const UNKNOWN: &str = "/mmp.v1.CommandService/FictionalCallerPath84";
    let unknown = tower::service_fn(|_: Request<tonic::body::BoxBody>| async {
        tracing::info!("unrecognized RPC handler");
        Ok::<_, std::convert::Infallible>(tonic::Status::unimplemented("unknown").into_http())
    });
    let unknown = GrpcCaptureLayer {
        state: state.clone(),
    }
    .layer(unknown)
    .oneshot(
        Request::post(UNKNOWN)
            .header("authorization", format!("Bearer {KEY}"))
            .header("munarium-uid", CALLER)
            .header(ID, UPSTREAM)
            .header("traceparent", PARENT)
            .header("tracestate", "fixture=one")
            .body(tonic::body::empty_body())
            .unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(unknown.headers()["grpc-status"], "12");
    drop(unknown);
    state.interactions_tx.flush().await;
    assert_eq!(
        crate::interactions::TEST_TAP
            .lock()
            .unwrap()
            .iter()
            .filter(|(user, _, _)| user == CALLER)
            .count(),
        3
    );

    let log = std::fs::read_to_string(logs.path()).unwrap();
    let events: Vec<Value> = log
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let mut exposed = Vec::new();
    for (status, id) in [200, 403].into_iter().zip(ids) {
        let event = events
            .iter()
            .find(|e| {
                e["fields"]["message"] == "profile HTTP handler" && e["fields"]["status"] == status
            })
            .unwrap();
        assert_eq!(event["request_id"], id);
        assert_eq!(event["path"], "/v1/sessions/{id}");
        assert_eq!(event["method"], "GET");
        assert!(event.get("span").is_none());
        if event.to_string().contains(CALLER) {
            exposed.push(format!("HTTP {status}"));
        }
    }
    let rpc = events
        .iter()
        .find(|e| e["fields"]["message"] == "profile RPC handler")
        .unwrap();
    assert!(rpc["request_id"].is_string());
    assert_eq!(rpc["tenant_id"], "west");
    assert_eq!(rpc["method"], "/mmp.v1.CommandService/CreateVersion");
    let unknown = events
        .iter()
        .find(|e| e["fields"]["message"] == "unrecognized RPC handler")
        .unwrap();
    assert!(unknown.get("method").is_none());
    assert!(!log.contains("FictionalCallerPath84"));
    if rpc.to_string().contains(CALLER) {
        exposed.push("gRPC refusal".into());
    }
    let writes: Vec<_> = events
        .iter()
        .filter(|e| e["fields"]["message"] == "interaction (memory store; not persisted)")
        .collect();
    assert_eq!(writes.len(), 3);
    if writes.iter().any(|e| e.to_string().contains(CALLER)) {
        exposed.push("memory writer".into());
    }
    assert!(exposed.is_empty(), "user ID recorded in {exposed:?}");
    assert!(writes.iter().all(|e| e["fields"]["request_id"].is_string()));
    for marker in [CALLER, SEGMENT, "fictional-subject-3269", KEY, &token] {
        assert!(!log.contains(marker));
        assert!(!crate::metrics::render(&state).contains(marker));
    }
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
        let config = crate::providers_api::usage_tests::test_config(
            None,
            crate::config::AuthMode::Disabled,
            false,
        );
        let state = crate::state::AppState::new(config).await.unwrap();
        let app = crate::rest::router(state.clone());
        let line = "x".repeat(32 * 1024);
        for _ in 0..96 {
            tracing::info!(%line,"fill output");
        }
        let get = |url| Request::get(url).body(Body::empty()).unwrap();
        assert_eq!(
            app.clone().oneshot(get("/healthz")).await.unwrap().status(),
            200
        );
        let reply = app.oneshot(get("/v1/sessions/fixture")).await.unwrap();
        assert!(reply.status().is_client_error());
        assert!(reply.headers().contains_key("traceparent"));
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
            .find_map(|s| s.strip_prefix("munarium_log_dropped_lines_total "))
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
