// SPDX-License-Identifier: Apache-2.0

use crate::config::{AuthMode, StaticRole};
use crate::providers_api::usage_tests::test_state_with_auth;
use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::Value;
use tower::ServiceExt;

#[tokio::test]
async fn document_limits_report_the_active_profile_and_the_word_bound() {
    use munarium_extract::IsolatedPdfLimits;
    for (larger, profile, ocr) in [
        (false, IsolatedPdfLimits::LEGACY_PROFILE, 50),
        (true, IsolatedPdfLimits::DEFAULT_PROFILE, 1000),
    ] {
        let mut state = test_state_with_auth(
            None,
            AuthMode::Static(vec![("read".into(), "fixture".into(), StaticRole::Ro)]),
        )
        .await;
        let extraction = &mut std::sync::Arc::get_mut(&mut state).unwrap().extraction;
        extraction.larger_workers = larger;
        extraction.pdf_extraction =
            crate::config::PdfExtractionConfig::Isolated(profile, Default::default());
        let (status, body) = fetch(&crate::rest::router(state), Some("read")).await;
        assert_eq!(status, StatusCode::OK);
        let rows = body["limits"].as_array().unwrap();
        for (key, expected) in [
            ("pdf.memory_bytes", profile.memory_bytes),
            ("pdf.cpu_seconds", profile.cpu_seconds),
            ("pdf.wall_ms", profile.wall_clock.as_millis() as u64),
            ("pdf.output_bytes", profile.max_output_bytes as u64),
            ("pdf.workers", profile.max_concurrent as u64),
            ("ocr.pages", ocr),
            ("docx.xml_bytes", 536_870_912),
        ] {
            let row = rows.iter().find(|row| row["name"] == key).unwrap();
            assert_eq!(row["value"], expected, "{key}");
        }
    }
}

#[tokio::test]
async fn spreadsheet_limits_match_the_report_and_uploads_stay_unchanged() {
    let state = test_state_with_auth(
        None,
        AuthMode::Static(vec![("read".into(), "fixture".into(), StaticRole::Ro)]),
    )
    .await;
    let (_, body) = fetch(&crate::rest::router(state), Some("read")).await;
    for (name, bound) in [
        ("workbook.cells", 10_000_000),
        ("workbook.text_bytes", 67_108_864),
        ("workbook.xls_bytes", 134_217_728),
        ("workbook.archive_bytes", 1_073_741_824),
        ("upload.bytes", 268_435_456),
    ] {
        let row = body["limits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == name)
            .unwrap();
        for field in ["value", "default", "maximum"] {
            assert_eq!(row[field], bound, "{name} {field}");
        }
    }
}

#[tokio::test]
async fn parallel_spreadsheet_builds_wait_and_publish_both_documents() {
    use std::sync::atomic::Ordering;
    use std::time::Duration;

    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let state = test_state_with_auth(Some(url), AuthMode::Disabled).await;
    let tenant = format!("lake-{}", uuid::Uuid::new_v4());
    let pg = state.retrieval_for(&tenant).unwrap().with_exact_spans(64);
    let mut collections = Vec::new();
    // On every platform use two real CSV documents and the same default
    // process pool as the isolated workbook worker. Sparse padding leaves
    // only two values but each reservation exceeds half the default pool.
    for name in ["Pier", "Bay"] {
        let col = pg
            .ensure_collection(name, "para", 0, &[], None)
            .await
            .unwrap()
            .id;
        let data = format!("{name},Open\n{}", " ".repeat(44 * 1024 * 1024));
        let (id, _, _) = pg
            .put_source(
                "",
                "text/csv",
                &format!("{name}.csv"),
                Some("para"),
                data.as_bytes(),
            )
            .await
            .unwrap();
        pg.bind_source(&col, &id, None).await.unwrap();
        collections.push((col, id, name));
    }
    let memory = crate::body_budget::Budget::new(None, None).unwrap();
    let held = memory.reserve(memory.limit as usize).unwrap();
    let waiting = [
        std::sync::Arc::new(tokio::sync::Notify::new()),
        std::sync::Arc::new(tokio::sync::Notify::new()),
    ];
    let builders = waiting.each_ref().map(|notify| {
        let notify = notify.clone();
        let pool = memory.extraction_pool();
        pg.reference().clone().with_extraction_budget(move |size| {
            let result = pool.reserve(size);
            if result.is_err() {
                notify.notify_one();
            }
            result
        })
    });
    let build = |i: usize| builders[i].build_collection_index(&collections[i].0, 400, 7, false);
    let both = async { tokio::join!(build(0), build(1)) };
    tokio::pin!(both);
    // Neither should publish a version missing its source under pressure.
    tokio::select! {
        _ = async {tokio::join!(waiting[0].notified(), waiting[1].notified());} => (),
        result = &mut both => panic!("published while full: {result:?}"),
        _ = tokio::time::sleep(Duration::from_secs(60)) => panic!("builds did not both wait"),
    }
    drop(held);
    let (first, second) = tokio::time::timeout(Duration::from_secs(60), both)
        .await
        .unwrap();
    for ((col, id, name), version) in collections.iter().zip([first.unwrap(), second.unwrap()]) {
        assert!(version.manifest.get("deferred_sources").is_none());
        assert_eq!(
            pg.source_info(id)
                .await
                .unwrap()
                .extraction_status
                .as_deref(),
            Some("ok")
        );
        let mut chunks = Vec::new();
        pg.reference()
            .export_collection_chunks(col, &version.id, |chunk| {
                chunks.push(chunk.text);
                Ok(())
            })
            .await
            .unwrap();
        assert_eq!(chunks, [*name, "Open"]);
    }
    assert_eq!(memory.current.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn spreadsheet_extraction_defers_under_memory_pressure_and_retries() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let state = test_state_with_auth(Some(url), AuthMode::Disabled).await;
    let tenant = format!("lake-{}", uuid::Uuid::new_v4());
    let worker = munarium_extract::IsolatedPdfExtractor::new(
        "unused".into(),
        munarium_extract::IsolatedPdfLimits {
            queue_wait: std::time::Duration::ZERO,
            ..munarium_extract::IsolatedPdfLimits::DEFAULT_PROFILE
        },
    )
    .unwrap();
    let pg = state
        .retrieval_for(&tenant)
        .unwrap()
        .reference()
        .clone()
        .with_extractors(std::sync::Arc::new(
            munarium_extract::ExtractorRegistry::new().with_isolated_pdf(worker),
        ))
        .with_exact_spans(64);
    let col = pg
        .ensure_collection("lake", "para", 0, &[], None)
        .await
        .unwrap()
        .id;
    let data = format!("Lake{}Open\n", ",".repeat(100_000));
    let (id, _, _) = pg
        .put_source("", "text/csv", "lake.csv", Some("para"), data.as_bytes())
        .await
        .unwrap();
    pg.bind_source(&col, &id, None).await.unwrap();
    let held = state.memory.reserve(state.memory.limit as usize).unwrap();
    let attempt = pg.build_collection_index(&col, 400, 7, false).await;
    assert!(
        state
            .memory
            .refusals
            .load(std::sync::atomic::Ordering::Relaxed)
            > 0
    );
    assert!(attempt.unwrap().manifest.get("deferred_sources").is_some());
    drop(held);
    let retry = pg
        .build_collection_index(&col, 400, 7, false)
        .await
        .unwrap();
    assert!(retry.manifest.get("deferred_sources").is_none());
    assert_eq!(
        pg.source_info(&id)
            .await
            .unwrap()
            .extraction_status
            .as_deref(),
        Some("ok")
    );
    assert_eq!(
        state
            .memory
            .current
            .load(std::sync::atomic::Ordering::Relaxed),
        0
    );
}

async fn fetch(router: &axum::Router, token: Option<&str>) -> (StatusCode, Value) {
    let mut request = Request::get("/v1/limits").header("x-munarium-uid", "test");
    if let Some(t) = token {
        request = request.header("authorization", format!("Bearer {t}"));
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

#[tokio::test]
async fn limits_require_authentication_even_in_development() {
    for auth in [
        AuthMode::Disabled,
        AuthMode::Static(vec![("valid".into(), "fixture".into(), StaticRole::Ro)]),
    ] {
        let state = test_state_with_auth(None, auth).await;
        let router = crate::rest::router(state);
        for token in [None, Some("unknown")] {
            assert_eq!(fetch(&router, token).await.0, StatusCode::UNAUTHORIZED);
        }
    }
}

#[tokio::test]
async fn limits_follow_the_callers_budget() {
    let tenant = format!("fixture-{}", uuid::Uuid::new_v4());
    let state = test_state_with_auth(
        std::env::var("MUNARIUM_TEST_DATABASE_URL").ok(),
        AuthMode::Static(vec![
            ("read".into(), tenant.clone(), StaticRole::Ro),
            ("other".into(), format!("other-{tenant}"), StaticRole::Rw),
        ]),
    )
    .await;
    let mut budgets = state.config.max_tokens;
    budgets.turn_completion = 3456;
    state
        .max_tokens
        .replace(&state, &tenant, budgets)
        .await
        .unwrap();
    let router = crate::rest::router(state.clone());
    for (token, expected, source) in [("read", 3456, "tenant"), ("other", 2048, "environment")] {
        let (status, body) = fetch(&router, Some(token)).await;
        assert_eq!(status, StatusCode::OK);
        assert!(!body.to_string().contains(&tenant));
        let rows = body["limits"].as_array().unwrap();
        let row = |name: &str| rows.iter().find(|row| row["name"] == name).unwrap();
        assert_eq!(row("tokens.turn_completion")["value"], expected);
        assert_eq!(row("tokens.turn_completion")["source"], source);
        assert_eq!(row("upload.bytes")["value"], 268435456);
        for (name, previous, current) in [
            ("extraction.text_bytes", 16_777_216, 134_217_728),
            ("extraction.coordinate_bytes", 1_048_576, 16_777_216),
        ] {
            let effective = if state.extraction.larger_cache {
                current
            } else {
                previous
            };
            assert_eq!(row(name)["value"], effective);
            assert_eq!(row(name)["maximum"], effective);
            assert_eq!(row(name)["default"], current);
            assert_eq!(row(name)["owner"], "deployment operator");
        }
        for (name, setting, default, maximum) in [
            ("answer.sources", "MUNARIUM_ANSWER_MAX_SOURCES", 32, 200),
            (
                "answer.source_bytes",
                "MUNARIUM_ANSWER_MAX_SOURCE_BYTES",
                100_000,
                1_048_576,
            ),
            ("answer.citations", "MUNARIUM_ANSWER_MAX_CITATIONS", 4, 50),
            ("answer.bytes", "MUNARIUM_ANSWER_MAX_BYTES", 16_000, 64_000),
        ] {
            let chosen = std::env::var(setting)
                .map(|v| v.parse::<u64>().unwrap())
                .unwrap_or(default);
            assert_eq!(row(name)["minimum"], 1);
            assert_eq!(row(name)["value"], chosen);
            assert_eq!(row(name)["default"], default);
            assert_eq!(row(name)["maximum"], maximum);
            assert_eq!(row(name)["scope"], "deployment");
        }
        assert_eq!(
            row("requests.reserve")["maximum"],
            row("requests.plane")["value"].as_u64().unwrap() - 1
        );
        assert_eq!(
            row("requests.heavy")["maximum"],
            row("requests.ordinary")["value"]
        );
        assert_eq!(row("session.candidate_pool")["default"], 100);
        assert_eq!(row("session.probe_candidates")["default"], 50);
        assert_eq!(row("pdf.wall_ms")["minimum"], 10);
        assert_eq!(row("pdf.output_bytes")["minimum"], 1);
        assert_eq!(row("inference.rerank_document_bytes")["value"], 8192);
        assert!(row("query.output_tokens")["default"].is_null());
        assert!(row("session.collections")["value"].is_null());
        if state.pg_pool().is_some() {
            assert_eq!(row("vocabulary.sample_documents")["value"], 12);
            assert_eq!(row("vocabulary.document_chars")["value"], 4000);
            assert!(row("database.connections")["value"].is_number());
        }
        assert!(rows.iter().all(|row| row.get("refusals").is_none()));
    }
}

/// Compare the raw PUT and the whole JSON request, framing included.
/// A rejected replacement must leave the original object intact.
#[tokio::test]
#[ignore = "256 MiB uploads and a disposable PostgreSQL database"]
async fn upload_at_the_document_limit() {
    use base64::Engine as _;
    use munarium_core::sources::SourceKey;
    use sha2::{Digest, Sha256};

    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("private database");
    for framed in [false, true] {
        let tenant = format!("upload-{}", uuid::Uuid::new_v4());
        let auth = AuthMode::Static(vec![("write".into(), tenant.clone(), StaticRole::Rw)]);
        let state = test_state_with_auth(Some(url.clone()), auth).await;
        let router = crate::rest::router(state.clone());
        // Leave 96 bytes of the request for JSON and trailing whitespace.
        let length = if framed { 201_326_520 } else { 268_435_456 };
        let mut stored = None;
        for size in [268_435_456, 268_435_457] {
            let mut file = vec![b'x'; if framed { length } else { size }];
            file[0] = if size == 268_435_456 { b'a' } else { b'b' };
            let end = file.len();
            file[end - 6..].copy_from_slice(b"Harbor");
            let digest = format!("{:x}", Sha256::digest(&file));
            let (request, payload) = if framed {
                let mut json = String::with_capacity(size);
                json.push_str(
                    r#"{"filename":"lake.txt","media_type":"text/plain","content_base64":""#,
                );
                base64::engine::general_purpose::STANDARD.encode_string(&file, &mut json);
                drop(file);
                json.push_str("\"}");
                let mut bytes = json.into_bytes();
                assert!(bytes.len() <= size);
                bytes.resize(size, b' ');
                (
                    Request::post("/v1/ingest").header("content-type", "application/json"),
                    bytes,
                )
            } else {
                (
                    Request::put("/v1/sources")
                        .header("x-filename", "lake.txt")
                        .header("content-type", "text/plain")
                        .header("x-content-sha256", &digest),
                    file,
                )
            };
            let response = router
                .clone()
                .oneshot(
                    request
                        .header("authorization", "Bearer write")
                        .header("x-munarium-uid", "writer")
                        .body(Body::from(payload))
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
            let body: Value = serde_json::from_slice(&bytes).unwrap();
            eprintln!("framed={framed} body={size} status={status}");
            if size == 268_435_456 {
                assert_eq!(status, StatusCode::OK, "{body}");
                if framed {
                    assert_eq!(body["sha256"], digest);
                } else {
                    assert_eq!(body["bytes_len"], size);
                    assert_eq!(body["content_hash"], digest);
                }
                stored = Some(SourceKey::new(&tenant, "lake.txt", &digest).unwrap());
            } else {
                assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
                for expected in ["upload.bytes", "268435456", "268435457"] {
                    assert!(
                        body["detail"].as_str().unwrap().contains(expected),
                        "{body}"
                    );
                }
            }
        }
        let key = stored.unwrap();
        let bytes = state.source_store().get(&key).await.unwrap();
        assert_eq!(bytes.len(), length);
        assert!(bytes.ends_with(b"Harbor"));
        let pg = state.retrieval_for(&tenant).unwrap();
        let info = pg.source_info(&key.source_id()).await.unwrap();
        assert_eq!(info.content_hash, format!("{:x}", Sha256::digest(&bytes)));
    }
}

#[tokio::test]
async fn limits_table_reports_the_body_limit_the_handler_enforces() {
    let state = test_state_with_auth(
        None,
        AuthMode::Static(vec![("read".into(), "fixture".into(), StaticRole::Ro)]),
    )
    .await;
    let router = crate::rest::router(state);
    let cap = 8_388_608;
    for size in [cap - 1, cap, cap + 1] {
        let response = router
            .clone()
            .oneshot(
                Request::get("/v1/max-tokens")
                    .header("authorization", "Bearer read")
                    .header("x-munarium-uid", "test")
                    .body(Body::from(vec![b' '; size]))
                    .unwrap(),
            )
            .await
            .unwrap();
        if size <= cap {
            assert_eq!(response.status(), StatusCode::OK);
        } else {
            assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
            let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
            #[derive(serde::Deserialize)]
            struct LegacyProblem {
                #[serde(rename = "type")]
                kind: String,
                status: u16,
                detail: String,
            }
            let problem: LegacyProblem = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(problem.status, 413);
            assert!(problem.kind.ends_with("/invalid-input"));
            for expected in ["request.bytes", "8388608", "8388609"] {
                assert!(problem.detail.contains(expected), "{}", problem.detail);
            }
        }
    }
    let (_, body) = fetch(&router, Some("read")).await;
    let row = body["limits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "request.bytes")
        .unwrap();
    for field in ["value", "default", "maximum"] {
        assert_eq!(row[field], cap);
    }
}

#[tokio::test]
async fn limits_reject_data_plane_capabilities() {
    let mut config =
        crate::providers_api::usage_tests::test_config(None, AuthMode::Static(vec![]), false);
    let key = [49; 32];
    config.token_secret = Some(key.to_vec());
    let state = crate::state::AppState::new(config).await.unwrap();
    let now = chrono::Utc::now().timestamp();
    let token = munarium_access::mint(
        &key,
        &munarium_access::AccessClaims {
            sub: "test".into(),
            ten: "fixture".into(),
            lvl: 0,
            cmp: vec![],
            scopes: vec!["query".into()],
            rb: None,
            mcp_sets: None,
            jti: "limits-test".into(),
            iat: now,
            exp: now + 600,
        },
    )
    .unwrap();
    let (status, body) = fetch(&crate::rest::router(state), Some(&token)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.get("limits").is_none());
}

#[tokio::test]
async fn named_rpc_and_rest_return_the_same_limits_and_refusals() {
    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    let state = test_state_with_auth(
        None,
        AuthMode::Static(vec![("read".into(), "fixture".into(), StaticRole::Ro)]),
    )
    .await;
    let router = crate::rest::router(state.clone());
    let service = crate::grpc_api::ServerApiSvc::new(state.clone());
    let request = |size: usize| {
        let mut req = tonic::Request::new(pb::ServerApiRequest {
            body: vec![b' '; size],
            ..Default::default()
        });
        req.metadata_mut()
            .insert("munarium-uid", "test".parse().unwrap());
        req.metadata_mut()
            .insert("authorization", "Bearer read".parse().unwrap());
        req
    };
    let response = service.get_limits(request(0)).await.unwrap().into_inner();
    assert_eq!(response.status, 200);
    let actual: Value = serde_json::from_slice(&response.body).unwrap();
    assert_eq!(actual, fetch(&router, Some("read")).await.1);
    let mut unauthorized = request(0);
    unauthorized.metadata_mut().remove("authorization");
    assert_eq!(
        service.get_limits(unauthorized).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
    let limit = munarium_limits::Limit::RequestBytes;
    let before = limit.refusals();
    assert_eq!(
        service
            .get_limits(request(8_388_608))
            .await
            .unwrap()
            .into_inner()
            .status,
        200
    );
    let err = service.get_limits(request(8_388_609)).await.unwrap_err();
    assert_eq!(err.code(), tonic::Code::ResourceExhausted);
    for expected in ["request.bytes", "8388608", "8388609"] {
        assert!(err.message().contains(expected), "{err}");
    }
    assert!(limit.refusals() > before);
    let output = crate::metrics::render(&state);
    let rows = output
        .lines()
        .filter(|line| line.starts_with("munarium_limit_refusals_total{"))
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), munarium_limits::Limit::ALL.len());
    for id in munarium_limits::Limit::ALL {
        let prefix = format!(
            "munarium_limit_refusals_total{{limit=\"{}\"}} ",
            id.definition().name
        );
        assert!(rows.iter().any(|line| line.starts_with(&prefix)));
    }
}

#[tokio::test]
async fn changed_admission_bounds_move_the_report_and_the_refusal_together() {
    use crate::admission::{AdmissionConfig, WorkClass};
    use crate::providers_api::usage_tests::test_config;
    for (ceiling, reserve, heavy) in [(5, 1, 2), (11, 3, 5)] {
        let auth = AuthMode::Static(vec![("read".into(), "fixture".into(), StaticRole::Ro)]);
        let config = AdmissionConfig::new(ceiling, reserve, heavy).unwrap();
        let mut server = test_config(None, auth, false);
        server.max_concurrency = ceiling;
        let state = crate::state::AppState::new_with_mcp_admission(
            server,
            config,
            crate::mcp::McpSettings {
                whole_table_reads_timeout_secs: 29,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let router = crate::rest::router(state.clone());
        let (status, body) = fetch(&router, Some("read")).await;
        assert_eq!(status, StatusCode::OK);
        let row = |name: &str| {
            body["limits"]
                .as_array()
                .unwrap()
                .iter()
                .find(|row| row["name"] == name)
                .unwrap()
        };
        assert_eq!(row("requests.reserve")["value"], reserve);
        assert_eq!(row("requests.reserve")["maximum"], ceiling - 1);
        assert_eq!(row("requests.heavy")["maximum"], ceiling - reserve);
        assert_eq!(row("mcp.requests")["value"], (ceiling - reserve) / 2);
        assert_eq!(row("mcp.whole_table_reads_timeout_secs")["value"], 29);
        assert_eq!(row("mcp.whole_table_reads_timeout_secs")["default"], 15);
        assert_eq!(row("mcp.whole_table_totals")["value"], 1);
        assert_eq!(row("mcp.whole_table_totals")["fixed"], true);
        let (entries, bytes) = crate::metadata_filter::limits().unwrap();
        assert_eq!(row("metadata_filter.values")["value"], entries);
        assert_eq!(row("metadata_filter.value_bytes")["value"], bytes);
        assert_eq!(row("metadata_filter.values")["default"], 16);
        assert_eq!(row("metadata_filter.value_bytes")["default"], 1024);
        assert_eq!(row("curation.records")["value"], state.curation.max_records);
        assert_eq!(
            row("curation.text_bytes")["value"],
            state.curation.text_bytes
        );
        assert_eq!(
            row("curation.text_bytes")["maximum"],
            state.curation.record_bytes
        );
        assert_eq!(
            row("curation.record_bytes")["value"],
            state.curation.record_bytes
        );
        for (name, class, cap) in [
            ("requests.heavy", WorkClass::Heavy, heavy),
            ("requests.ordinary", WorkClass::Ordinary, ceiling - reserve),
        ] {
            assert_eq!(row(name)["value"], cap);
            let admit = || state.admission.rest.admit(&state.metrics, class, |_| false);
            let mut held = (0..cap - 1).map(|_| admit().unwrap()).collect::<Vec<_>>();
            held.push(admit().unwrap());
            let refusal = admit().unwrap_err();
            assert_eq!(refusal.status, StatusCode::SERVICE_UNAVAILABLE);
            assert_eq!(refusal.slug, "overloaded");
            assert!(
                refusal
                    .detail
                    .contains(&format!("{name} limit {cap} requests")),
                "{}",
                refusal.detail
            );
            held.pop();
            assert!(admit().is_ok());
        }
        assert!(AdmissionConfig::new(ceiling, ceiling, heavy)
            .unwrap_err()
            .contains("requests.reserve"));
        assert!(
            AdmissionConfig::new(ceiling, reserve, ceiling - reserve + 1)
                .unwrap_err()
                .contains("requests.heavy")
        );
    }
}

#[tokio::test]
async fn download_disk_limit_reports_process_capacity() {
    let state = test_state_with_auth(
        None,
        AuthMode::Static(vec![("read".into(), "t".into(), StaticRole::Ro)]),
    )
    .await;
    let mut state = std::sync::Arc::into_inner(state).unwrap();
    state.download_disk = crate::body_budget::Budget::disk(Some("65537")).unwrap();
    let (status, body) = fetch(
        &crate::rest::router(std::sync::Arc::new(state)),
        Some("read"),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let row = body["limits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["name"] == "download.disk_bytes")
        .expect("disk setting absent");
    assert_eq!(row["value"], 65_537);
    assert_eq!(row["source"], "environment");
    assert_eq!(row["default"], 137_438_953_472_u64);
    assert_eq!(row["minimum"], 1);
    assert_eq!(row["scope"], "deployment");
}
