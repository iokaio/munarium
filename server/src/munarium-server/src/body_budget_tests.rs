// SPDX-License-Identifier: Apache-2.0
use super::*;
use axum::http::Request;

#[path = "reply_tests.rs"]
mod reply_tests;

#[tokio::test]
async fn early_ingest_refusal_survives_an_in_flight_http1_upload() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    let state = state_with(12, 0, 0, static_auth()).await;
    let app = crate::rest::router(state);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(crate::rest_socket::RestListener(listener), app)
            .await
            .unwrap()
    });
    for (chunked, size) in [(true, 1), (false, 1), (true, 4 << 20), (false, 4 << 20)] {
        let mut client = TcpStream::connect(addr).await.unwrap();
        // Exercise the larger uploads on a connection already used by a client.
        if size > 1 {
            let head = format!("HEAD /version HTTP/1.1\r\nHost: {addr}\r\n\r\n");
            client.write_all(head.as_bytes()).await.unwrap();
            let mut reply = Vec::new();
            while !reply.ends_with(b"\r\n\r\n") {
                assert!(reply.len() < 8192);
                reply.push(client.read_u8().await.unwrap());
            }
            assert!(reply.starts_with(b"HTTP/1.1 200 "));
        }
        let framing = if chunked {
            "Transfer-Encoding: chunked".to_owned()
        } else {
            format!("Content-Length: {size}")
        };
        let headers = format!(
            "POST /v1/ingest HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer r\r\n\
             X-Munarium-Uid: tester\r\nContent-Type: application/json\r\n{framing}\r\n\r\n"
        );
        client.write_all(headers.as_bytes()).await.unwrap();
        // Synchronize on the early response, leaving it unread like a client
        // that finishes its send before switching to receive.
        let mut first = [0; 1];
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), client.peek(&mut first))
            .await
            .expect("refusal must not wait for a body")
            .unwrap();
        assert_eq!(n, 1);
        if chunked {
            client
                .write_all(format!("{size:x}\r\n").as_bytes())
                .await
                .unwrap();
        }
        client.write_all(&vec![b'x'; size]).await.unwrap();
        if chunked {
            client.write_all(b"\r\n0\r\n\r\n").await.unwrap();
        }
        let mut reply = String::new();
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            client.read_to_string(&mut reply),
        )
        .await
        .unwrap()
        .unwrap();
        assert!(reply.starts_with("HTTP/1.1 403 "), "{reply}");
        assert!(reply.contains("scope-missing"), "{reply}");
    }
    server.abort();
}

fn unread() -> Body {
    Body::from_stream(tokio_stream::iter(std::iter::from_fn(|| {
        panic!("refusal polled the request body");
        #[allow(unreachable_code)]
        Some(Ok::<_, std::io::Error>(axum::body::Bytes::new()))
    })))
}

#[tokio::test]
async fn credentials_and_length_precede_body_collection() {
    let state = state_with(12, 0, 0, static_auth()).await;
    for declared in [None, Some(8_388_608), Some(300_000_000)] {
        for (method, path, token, status, slug) in [
            ("PUT", "/v1/sources", None, 401, "unauthenticated"),
            (
                "PUT",
                "/v1/sources",
                Some("invalid"),
                401,
                "unauthenticated",
            ),
            ("PUT", "/v1/sources", Some("r"), 403, "forbidden"),
            ("POST", "/v1/ingest", Some("r"), 403, "scope-missing"),
            ("POST", "/v1/ingest/batch", Some("m"), 403, "forbidden"),
            (
                "PUT",
                "/v1/evidence/absent/bytes?grant=missing",
                Some("w"),
                403,
                "evidence-grant-invalid",
            ),
            ("POST", "/v1/access-tokens", Some("w"), 403, "forbidden"),
            ("GET", "/v1/reviews", Some("w"), 403, "forbidden"),
            ("GET", "/v1/reviews/flag-1", Some("r"), 403, "forbidden"),
            ("POST", "/v1/reviews/flag-1", Some("w"), 403, "forbidden"),
        ] {
            let mut req = Request::builder()
                .method(method)
                .uri(path)
                .header("x-munarium-uid", "tester");
            if let Some(token) = token {
                req = req.header("authorization", format!("Bearer {token}"));
            }
            if let Some(n) = declared {
                req = req.header("content-length", n);
            }
            let reply = crate::rest::router(state.clone())
                .oneshot(req.body(unread()).unwrap())
                .await
                .unwrap();
            assert_eq!(reply.status(), status, "{path}");
            let body = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
            assert!(
                String::from_utf8_lossy(&body).contains(slug),
                "{path} {body:?}"
            );
        }
    }
}

#[tokio::test]
async fn a_declared_excess_and_missing_platform_peer_do_not_read_data() {
    let state = state_with(1, 0, 0, static_auth()).await;
    let _busy = hold_all(&state.admission.rest.ordinary);
    let app = crate::rest::router(state.clone());
    let req = Request::get("/v1/sources").body(Body::empty()).unwrap();
    assert_eq!(app.clone().oneshot(req).await.unwrap().status(), 503);
    let req = Request::put("/v1/sources")
        .header("x-munarium-uid", "tester")
        .body(unread())
        .unwrap();
    assert_eq!(app.oneshot(req).await.unwrap().status(), 401);
    for (path, status) in [("/v1/sources", 413), ("/v1/platform/t/records", 403)] {
        let req = Request::builder()
            .method(if status == 413 { "PUT" } else { "POST" })
            .uri(path)
            .header("x-munarium-uid", "tester")
            .header("content-type", "application/json")
            .header("authorization", "Bearer w")
            .header("content-length", 300_000_000);
        let reply = crate::rest::router(state.clone())
            .oneshot(req.body(unread()).unwrap())
            .await
            .unwrap();
        assert_eq!(reply.status(), status, "{path}");
    }
}

#[tokio::test]
async fn console_checks_session_before_forms_and_bounds_public_login() {
    let state = state_with(1, 0, 0, static_auth()).await;
    for len in [65536, 65537] {
        let req = Request::post("/admin/login")
            .header("content-type", "application/x-www-form-urlencoded")
            .header("content-length", len)
            .body(if len == 65536 {
                Body::from("x".repeat(len))
            } else {
                unread()
            })
            .unwrap();
        let reply = crate::rest::router(state.clone())
            .oneshot(req)
            .await
            .unwrap();
        assert_eq!(reply.status() == 413, len == 65537);
    }
    for (path, status) in [("/admin/logout", 303), ("/admin/login", 413)] {
        let req = Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("content-length", 1_000_000);
        let reply = crate::rest::router(state.clone())
            .oneshot(req.body(unread()).unwrap())
            .await
            .unwrap();
        assert_eq!(reply.status(), status, "{path}");
    }
}

#[tokio::test]
async fn grpc_uploads_require_route_access_before_decoding() {
    let state = state_with(3, 0, 0, static_auth()).await;
    for path in [
        "/mmp.v1.IngestService/IngestFiles",
        "/mmp.v1.IngestService/PutSource",
        "/mmp.v1.ServerApiService/IngestBatch",
        "/mmp.v1.ServerApiService/PutSource",
    ] {
        for (token, expected) in [(None, "16"), (Some("invalid"), "16"), (Some("r"), "7")] {
            let stub = tower::service_fn(|_req: Request<tonic::body::BoxBody>| async {
                Ok::<_, std::convert::Infallible>(axum::http::Response::new(
                    tonic::body::empty_body(),
                ))
            });
            for declared in [false, true] {
                let svc = tower::Layer::layer(
                    &crate::middleware::GrpcCaptureLayer {
                        state: state.clone(),
                    },
                    stub,
                );
                let mut req = Request::post(path).header("munarium-uid", "tester");
                if let Some(t) = token {
                    req = req.header("authorization", format!("Bearer {t}"));
                }
                if declared {
                    req = req.header("content-length", 8_000_000);
                }
                let body =
                    tonic::body::BoxBody::new(http_body_util::BodyExt::map_err(unread(), |_| {
                        tonic::Status::cancelled("test")
                    }));
                let reply = svc.oneshot(req.body(body).unwrap()).await.unwrap();
                assert_eq!(
                    reply
                        .headers()
                        .get("grpc-status")
                        .and_then(|s| s.to_str().ok()),
                    Some(expected),
                    "{path}"
                );
            }
        }
    }
}
#[tokio::test]
async fn exact_budget_growth_disconnect_error_and_unwind() {
    use crate::body_budget::{collect, Budget, SMALL};
    use munarium_limits::Limit;
    let cap = SMALL + 4096;
    let pool = Budget::new(None, Some(&cap.to_string())).unwrap();
    let active = || pool.current.load(Ordering::Relaxed);
    let mut reservation = pool.reserve(SMALL).unwrap();
    assert_eq!(active(), 0);
    reservation.grow_to(cap).unwrap();
    assert_eq!(active(), cap as u64);
    assert_eq!(reservation.grow_to(cap + 1).unwrap_err().slug, "overloaded");
    assert_eq!(active(), cap as u64);
    drop(reservation);
    let p = pool.clone();
    assert!(std::panic::catch_unwind(move || {
        let _guard = p.reserve(cap).unwrap();
        panic!("test unwind")
    })
    .is_err());
    assert_eq!(active(), 0);
    let (tx, rx) = tokio::sync::mpsc::channel(2);
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    let task = tokio::spawn({
        let p = pool.clone();
        async move {
            collect(
                &p,
                body,
                None,
                Limit::UploadBytes,
                crate::rest::MAX_SOURCE_BYTES,
                std::time::Duration::from_secs(60),
            )
            .await
        }
    });
    tx.send(Ok::<_, std::io::Error>(bytes::Bytes::from(vec![0; cap])))
        .await
        .unwrap();
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while active() == 0 {
            tokio::task::yield_now().await
        }
    })
    .await
    .unwrap();
    assert_eq!(active(), cap as u64);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(active(), 0);
    for n in [cap - 1, cap + 1] {
        let e = collect(
            &pool,
            Body::from(vec![0; n]),
            Some(cap as u64),
            Limit::UploadBytes,
            crate::rest::MAX_SOURCE_BYTES,
            std::time::Duration::from_secs(60),
        )
        .await
        .unwrap_err();
        assert_eq!(e.status, 400);
        assert_eq!(active(), 0);
    }
    let body = Body::from_stream(tokio_stream::iter([
        Ok(bytes::Bytes::from(vec![0; cap])),
        Err(std::io::Error::other("disconnected")),
    ]));
    assert_eq!(
        collect(
            &pool,
            body,
            None,
            Limit::UploadBytes,
            crate::rest::MAX_SOURCE_BYTES,
            std::time::Duration::from_secs(60),
        )
        .await
        .unwrap_err()
        .status,
        413
    );
    assert_eq!(active(), 0);
    let bytes = collect(
        &pool,
        Body::from(vec![0; cap]),
        None,
        Limit::UploadBytes,
        crate::rest::MAX_SOURCE_BYTES,
        std::time::Duration::from_secs(60),
    )
    .await
    .unwrap();
    assert_eq!(active(), cap as u64);
    drop(bytes);
    assert_eq!(active(), 0);
}

#[tokio::test]
async fn ordinary_json_extractor_accepts_a_full_command_only() {
    let state = state_with(16, 0, 0, static_auth()).await;
    let router = crate::rest::router(state.clone());
    let mut bytes = serde_json::to_vec(&state.config.max_tokens).unwrap();
    for (size, status) in [(8_388_608, 200), (8_388_609, 413)] {
        bytes.resize(size, b' ');
        let req = Request::post("/v1/max-tokens")
            .header("authorization", "Bearer w")
            .header("content-type", "application/json")
            .body(Body::from(bytes.clone()))
            .unwrap();
        assert_eq!(router.clone().oneshot(req).await.unwrap().status(), status);
        assert_eq!(
            state
                .memory
                .current
                .load(std::sync::atomic::Ordering::Relaxed),
            0
        );
    }
}

#[tokio::test]
async fn larger_body_requires_a_credential_and_budget_before_polling() {
    let state = state_with(16, 0, 0, static_auth()).await;
    let app = crate::rest::router(state.clone());
    let _held = state.memory.reserve(state.memory.limit as usize).unwrap();
    for (path, bytes) in [
        ("/v1/evidence", 13_281_964),
        ("/v1/access-tokens", 8_388_608),
    ] {
        for (auth, status) in [
            (None, 401),
            (Some(if path == "/v1/evidence" { "w" } else { "m" }), 503),
        ] {
            let mut req = Request::post(path)
                .header("content-length", bytes)
                .header("x-munarium-uid", "tester");
            if let Some(t) = auth {
                req = req.header("authorization", format!("Bearer {t}"));
            }
            let response = app
                .clone()
                .oneshot(req.body(unread()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), status, "{path}");
        }
    }
}

#[tokio::test]
async fn exhausted_upload_pool_allows_health_and_ordinary_bodies() {
    let state = state_with(16, 0, 0, static_auth()).await;
    let app = crate::rest::router(state.clone());
    let cap = state.memory.limit;
    let report = crate::settings::limits::report(&state, "t").await.unwrap();
    let row = report
        .limits
        .iter()
        .find(|row| row.name == "request.memory_bytes")
        .unwrap();
    assert_eq!(row.value, Some(cap));
    assert_eq!(row.default, Some(state.memory.default));
    assert_eq!(row.source, state.memory.source);
    let held = state.memory.reserve(cap as usize).unwrap();
    let request = Request::put("/v1/sources")
        .header("authorization", "Bearer w")
        .header("content-length", 8_388_608)
        .body(unread())
        .unwrap();
    let reply = app.clone().oneshot(request).await.unwrap();
    assert_eq!(reply.status(), 503);
    assert_eq!(reply.headers()["retry-after"], "1");
    for (path, body) in [
        ("/healthz", Body::empty()),
        ("/v1/max-tokens", Body::from(vec![0; 2_097_152])),
    ] {
        let reply = app
            .clone()
            .oneshot(
                Request::get(path)
                    .header("authorization", "Bearer r")
                    .body(body)
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(reply.status(), 200);
    }
    assert_eq!(metric(&state, "munarium_request_memory_bytes"), cap);
    assert_eq!(metric(&state, "munarium_request_memory_peak_bytes"), cap);
    assert_eq!(metric(&state, "munarium_request_memory_refusals_total"), 1);
    drop(held);
    assert_eq!(metric(&state, "munarium_request_memory_bytes"), 0);
}

#[test]
fn container_default_and_override_are_explicit() {
    use crate::body_budget::Budget;
    let gib = 1u64 << 30;
    for (container, configured, limit, source) in [
        (None, None, gib, "default"),
        (Some(gib), None, gib, "upgrade_floor"),
        (Some(gib / 2), None, gib / 2, "upgrade_floor"),
        (Some(8 * gib), None, 4 * gib, "container"),
        (Some(8 * gib), Some("12345678"), 12345678, "environment"),
    ] {
        let pool = Budget::new(container, configured).unwrap();
        assert_eq!((pool.limit, pool.source), (limit, source));
    }
    for invalid in ["0", "-1", "overflow", "18446744073709551616"] {
        assert!(Budget::new(None, Some(invalid)).is_err());
    }
}

async fn denied_capability(state: &Arc<AppState>, token: &str, slug: &str) {
    for declared in [false, true] {
        let mut req = Request::post("/v1/ingest")
            .header("x-munarium-uid", "tester")
            .header("authorization", format!("Bearer {token}"));
        if declared {
            req = req.header("content-length", 8_388_608);
        }
        let reply = crate::rest::router(state.clone())
            .oneshot(req.body(unread()).unwrap())
            .await
            .unwrap();
        assert_eq!(reply.status(), 401);
        let bytes = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
        assert!(String::from_utf8_lossy(&bytes).contains(slug), "{bytes:?}");
        for credential in [None, Some(token)] {
            let mut req = Request::post("/mcp")
                .header("content-type", "application/json")
                .header("accept", "application/json");
            if let Some(t) = credential {
                req = req.header("authorization", format!("Bearer {t}"));
            }
            if declared {
                req = req.header("content-length", 8_388_608);
            }
            let reply = crate::rest::router(state.clone())
                .oneshot(req.body(unread()).unwrap())
                .await
                .unwrap();
            assert_eq!(reply.status(), 401);
        }
        for path in [
            "/mmp.v1.IngestService/IngestFiles",
            "/mmp.v1.ServerApiService/IngestBatch",
        ] {
            let stub = tower::service_fn(|_: Request<tonic::body::BoxBody>| async {
                Ok::<_, std::convert::Infallible>(axum::http::Response::new(
                    tonic::body::empty_body(),
                ))
            });
            let service = tower::Layer::layer(
                &crate::middleware::GrpcCaptureLayer {
                    state: state.clone(),
                },
                stub,
            );
            let mut req = Request::post(path)
                .header("munarium-uid", "tester")
                .header("authorization", format!("Bearer {token}"));
            if declared {
                req = req.header("content-length", 8_388_608);
            }
            let body =
                tonic::body::BoxBody::new(http_body_util::BodyExt::map_err(unread(), |_| {
                    tonic::Status::cancelled("test")
                }));
            let reply = service.oneshot(req.body(body).unwrap()).await.unwrap();
            assert_eq!(reply.headers()["grpc-status"], "16", "{path}");
        }
    }
}

#[tokio::test]
async fn expired_capability_stops_before_a_frame() {
    let mut cfg = test_config(32, static_auth());
    cfg.token_secret = Some(vec![47; 32]);
    let state = AppState::new_with_mcp(
        cfg,
        crate::mcp::McpSettings {
            enabled: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let time = chrono::Utc::now().timestamp();
    let claims = munarium_access::AccessClaims {
        sub: "tester".into(),
        ten: "t".into(),
        lvl: 1,
        cmp: vec![],
        scopes: vec!["ingest".into()],
        rb: None,
        mcp_sets: None,
        jti: "tok-expired".into(),
        iat: time - 3600,
        exp: time - 1800,
    };
    let token = munarium_access::mint(&[47; 32], &claims).unwrap();
    denied_capability(&state, &token, "token-expired").await;
}

#[tokio::test]
async fn revoked_capability_stops_before_a_frame() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let mut cfg = test_config(32, static_auth());
    cfg.token_secret = Some(vec![47; 32]);
    cfg.store = StoreKind::Postgres;
    cfg.database_url = Some(url);
    cfg.token_revocation_check = true;
    let state = AppState::new_with_mcp(
        cfg,
        crate::mcp::McpSettings {
            enabled: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let tenant = format!("body-{}", uuid::Uuid::new_v4().simple());
    let (token, _) = munarium_access::issue(
        &[47; 32],
        "tester",
        &tenant,
        1,
        vec![],
        vec!["ingest".into()],
        None,
        600,
        "tok-revoked".into(),
    )
    .unwrap();
    sqlx::query("INSERT INTO access_tokens (tenant_id,jti,uid,access_level,scopes,issued_by,expires_at,revoked_at) VALUES ($1,'tok-revoked','tester',1,ARRAY['ingest'],'manager',now()+interval '10 minutes',now())")
        .bind(&tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    denied_capability(&state, &token, "token-revoked").await;
}

#[tokio::test]
async fn grpc_checks_split_frame_length_and_reserves_before_decode() {
    use bytes::Bytes;
    use http_body_util::BodyExt;
    let state = state_with(16, 0, 0, static_auth()).await;
    let path = "/mmp.v1.IngestService/PutSource";
    let cap = crate::grpc_body::limit(path);
    for size in [cap + 1, cap] {
        let header = (size as u32).to_be_bytes();
        let body = Body::from_stream(tokio_stream::iter([
            Ok::<_, std::io::Error>(Bytes::from(vec![0, header[0], header[1]])),
            Ok(Bytes::from(vec![header[2], header[3]])),
        ]));
        let req = Request::post(path)
            .body(tonic::body::BoxBody::new(
                body.map_err(|_| tonic::Status::cancelled("test")),
            ))
            .unwrap();
        let (mut req, hold) = crate::grpc_body::guard(&state, req, None, Bytes::new()).unwrap();
        req.body_mut().frame().await.unwrap().unwrap();
        assert_eq!(metric(&state, "munarium_request_memory_bytes"), 0);
        let result = req.body_mut().frame().await.unwrap();
        if size > cap {
            assert_eq!(result.unwrap_err().code(), tonic::Code::OutOfRange);
        } else {
            result.unwrap();
            assert_eq!(
                metric(&state, "munarium_request_memory_bytes"),
                2 * cap as u64
            );
        }
        drop((req, hold));
        assert_eq!(metric(&state, "munarium_request_memory_bytes"), 0);
    }
    let _full = state.memory.reserve(state.memory.limit as usize).unwrap();
    let body = tonic::body::BoxBody::new(unread().map_err(|_| tonic::Status::cancelled("test")));
    let req = Request::post(path)
        .header("content-length", 8_388_608)
        .body(body)
        .unwrap();
    let declared = crate::grpc_body::length(&req).unwrap();
    let err = crate::grpc_body::guard(&state, req, declared, Bytes::new()).unwrap_err();
    assert_eq!(err.code(), tonic::Code::ResourceExhausted);
}

#[tokio::test]
async fn ingest_files_checks_expansion_before_shared_operation() {
    use munarium_proto::mmp::v1::{self as pb, ingest_service_server::IngestService};
    let state = state_with(16, 0, 0, static_auth()).await;
    let _full = state.memory.reserve(state.memory.limit as usize).unwrap();
    let mut req = tonic::Request::new(pb::IngestFilesRequest {
        files: vec![pb::IngestFile {
            content: vec![1; crate::body_budget::SMALL + 1],
            ..Default::default()
        }],
    });
    req.metadata_mut()
        .insert("authorization", "Bearer w".parse().unwrap());
    req.metadata_mut()
        .insert("munarium-uid", "tester".parse().unwrap());
    let svc = crate::grpc_data::IngestSvc { state };
    assert_eq!(
        svc.ingest_files(req).await.unwrap_err().code(),
        tonic::Code::ResourceExhausted
    );
}

#[tokio::test]
async fn bridge_reads_only_the_parameter_fields_and_replays_the_original_request() {
    use http_body_util::BodyExt;
    use prost::Message;
    let args = munarium_proto::mmp::v1::ServerApiRequest {
        path_parameters: [("evidence_id".into(), "ev-id".into())]
            .into_iter()
            .collect(),
        query_parameters: vec![munarium_proto::mmp::v1::ServerApiParameter {
            name: "grant".into(),
            value: "one-use".into(),
        }],
        body: vec![0x61; 128 * 1024],
        ..Default::default()
    };
    let mut framed = vec![0];
    framed.extend_from_slice(&(args.encoded_len() as u32).to_be_bytes());
    args.encode(&mut framed).unwrap();
    for split in [0, 3, 6, 19] {
        let input = Body::from_stream(tokio_stream::iter([
            Ok::<_, std::io::Error>(bytes::Bytes::copy_from_slice(&framed[..split])),
            Ok(bytes::Bytes::copy_from_slice(&framed[split..])),
        ]));
        let mut body =
            tonic::body::BoxBody::new(input.map_err(|_| tonic::Status::cancelled("test")));
        let (params, prefix) =
            crate::grpc_body::parameters(&mut body, crate::rest::MAX_SOURCE_BYTES)
                .await
                .unwrap();
        assert_eq!(params.path_parameters, args.path_parameters);
        assert_eq!(params.query_parameters, args.query_parameters);
        assert!(params.body.is_empty());
        assert_eq!(prefix.len(), params.encoded_len() + 6);
        let tail = body.collect().await.unwrap().to_bytes();
        assert_eq!([prefix.as_ref(), tail.as_ref()].concat(), framed);
    }
}

#[tokio::test]
async fn expired_and_signed_out_sessions_never_poll_a_form() {
    use crate::console_sessions::{self, ConsoleSessionSettings};
    for expired in [true, false] {
        let settings = ConsoleSessionSettings::enabled();
        let name = settings.cookie_name();
        let state = AppState::new_with_console(test_config(16, static_auth()), settings)
            .await
            .unwrap();
        let ctx = state.authenticate(Some("m")).unwrap();
        let handle = console_sessions::create(&state, &ctx, "m")
            .await
            .unwrap()
            .unwrap();
        if expired {
            state
                .console
                .advance_clock(console_sessions::DEFAULT_IDLE_SECS as i64 + 1);
        } else {
            assert!(console_sessions::sign_out(&state, &handle)
                .await
                .unwrap()
                .is_some());
        }
        for declared in [false, true] {
            let mut req = Request::post("/admin/tokens/issue")
                .header("cookie", format!("{name}={handle}"))
                .header("content-type", "application/x-www-form-urlencoded");
            if declared {
                req = req.header("content-length", 8_388_608);
            }
            let response = crate::rest::router(state.clone())
                .oneshot(req.body(unread()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), 303);
        }
    }
}

/// A full pool for audit records refuses at once by its own name, counts the
/// refusal and leaves the request memory alone.
#[test]
fn audit_memory_is_a_pool_of_its_own_that_refuses_when_full() {
    use crate::body_budget::Budget;
    use std::sync::atomic::Ordering::Relaxed;
    let pool = Budget::share(munarium_limits::Limit::AuditMemory, 1000, 1000, "default");
    let mut record = pool.reserve_exact(600).unwrap();
    let refused = pool.reserve_exact(401).unwrap_err();
    assert_eq!(refused.slug, "overloaded");
    assert!(
        refused.detail.contains("audit.memory_bytes"),
        "{}",
        refused.detail
    );
    assert_eq!(pool.refusals.load(Relaxed), 1);
    // The record turned out smaller, which leaves room for the next one.
    record.shrink_to(100);
    let other = pool.reserve_exact(900).unwrap();
    assert_eq!(pool.current.load(Relaxed), 1000);
    record.shrink_to(500);
    assert_eq!(pool.current.load(Relaxed), 1000, "shrinking never grows");
    drop((record, other));
    assert_eq!(pool.current.load(Relaxed), 0);
    assert_eq!(pool.peak.load(Relaxed), 1000);
}

/// The first half of a JSON body arrives in parts with a pause before each.
/// Then the body ends, or stops if `stall` is set.
fn slow_body(parts: usize, pause: std::time::Duration, stall: bool) -> Body {
    let (tx, rx) = tokio::sync::mpsc::channel(1);
    tokio::spawn(async move {
        for part in 0..parts {
            tokio::time::sleep(pause).await;
            let text = if part == 0 { "{" } else { " " };
            tx.send(Ok::<bytes::Bytes, std::io::Error>(text.into()))
                .await
                .ok();
        }
        if stall {
            // An empty part is not progress.
            tx.send(Ok(Default::default())).await.ok();
            tx.closed().await;
        } else {
            tx.send(Ok("}".into())).await.ok();
        }
    });
    Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx))
}

#[tokio::test]
async fn a_stalled_body_ends_and_gives_back_its_place_and_memory() {
    use crate::body_budget::collect;
    use munarium_limits::Limit;
    use std::{sync::atomic::Ordering::Relaxed, time::Duration};
    let idle = Duration::from_secs(1);
    let admission = AdmissionConfig::new(1, 0, 0).unwrap();
    let mcp = crate::mcp::McpSettings {
        enabled: true,
        ..Default::default()
    };
    let mut config = test_config(1, static_auth());
    config.token_secret = Some(vec![47; 32]);
    let scopes = ["ingest", "mcp", "query"].map(String::from).to_vec();
    let id = "tok-stalled".to_string();
    let (token, _) =
        munarium_access::issue(&[47; 32], "tester", "t", 1, vec![], scopes, None, 600, id).unwrap();
    let state = AppState::new_with_mcp_admission(config, admission, mcp).await;
    let mut state = state.unwrap();
    Arc::get_mut(&mut state).unwrap().request_idle = idle;
    let app = crate::rest::router(state.clone());
    let post = |path: &str, body: Body| {
        let request = Request::post(path)
            .header("authorization", format!("Bearer {token}"))
            .header("x-munarium-uid", "tester")
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("content-length", 4_194_304)
            .body(body)
            .unwrap();
        app.clone().oneshot(request)
    };
    for path in ["/v1/ingest", "/mcp"] {
        let refused = post(path, slow_body(2, Duration::ZERO, true));
        let held = async {
            while state.memory.current.load(Relaxed) == 0 {
                tokio::task::yield_now().await;
            }
        };
        let limit = Duration::from_secs(10);
        let (reply, ()) = tokio::time::timeout(limit, async { tokio::join!(refused, held) })
            .await
            .expect("a stalled body ends");
        let reply = reply.unwrap();
        assert_eq!(reply.status(), 400, "{path}");
        let text = axum::body::to_bytes(reply.into_body(), 65536)
            .await
            .unwrap();
        let text = String::from_utf8(text.to_vec()).unwrap();
        assert!(
            text.contains("request.idle_seconds limit 1 seconds"),
            "{text}"
        );
        assert_eq!(state.memory.current.load(Relaxed), 0, "{path}");
        assert_eq!(state.admission.rest.usage(), [("ordinary", 1, 0)], "{path}");
    }
    // Longer than the limit in total, never silent for that long.
    let started = std::time::Instant::now();
    let body = slow_body(4, Duration::from_millis(400), false);
    let bytes = collect(&state.memory, body, None, Limit::RequestBytes, 64, idle).await;
    assert_eq!(bytes.unwrap(), "{   }");
    assert!(started.elapsed() > idle);
}

#[tokio::test]
async fn a_stalled_grpc_body_ends_and_gives_back_its_place_and_memory() {
    use http_body_util::BodyExt;
    use std::{sync::atomic::Ordering::Relaxed, time::Duration};
    let idle = Duration::from_secs(1);
    let mut state = state_with(1, 0, 0, static_auth()).await;
    Arc::get_mut(&mut state).unwrap().request_idle = idle;
    // Reads the body as a handler does and answers with its error.
    let reader = tower::service_fn(|req: Request<tonic::body::BoxBody>| async {
        let reply = match req.into_body().collect().await {
            Ok(_) => axum::http::Response::new(tonic::body::empty_body()),
            Err(e) => e.into_http(),
        };
        Ok::<_, std::convert::Infallible>(reply)
    });
    let call = |path: &str, body: Body| {
        let layer = crate::middleware::GrpcCaptureLayer {
            state: state.clone(),
        };
        let request = Request::post(path)
            .header("authorization", "Bearer w")
            .header("munarium-uid", "tester")
            .body(tonic::body::BoxBody::new(
                body.map_err(|_| tonic::Status::cancelled("test")),
            ))
            .unwrap();
        let svc = tower::Layer::layer(&layer, reader);
        tokio::time::timeout(Duration::from_secs(10), svc.oneshot(request))
    };
    // A message of 4 MiB of which one byte arrives.
    let start = || {
        let (tx, rx) = tokio::sync::mpsc::channel(4);
        for part in [&[0, 0, 64, 0, 0, 10][..], &[]] {
            let part = Ok::<_, std::io::Error>(bytes::Bytes::from_static(part));
            tx.try_send(part).unwrap();
        }
        let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
        (tx, body)
    };
    for path in [
        "/mmp.v1.IngestService/PutSource",
        "/mmp.v1.ServerApiService/IngestBatch",
        "/mmp.v1.ServerApiService/PutBytes",
    ] {
        let (_tx, body) = start();
        let reply = call(path, body).await.expect("a stalled call ends");
        let reply = reply.unwrap();
        let status = tonic::Status::from_header_map(reply.headers()).unwrap();
        assert_eq!(status.code(), tonic::Code::InvalidArgument, "{path}");
        let text = status.message();
        assert!(
            text.contains("request.idle_seconds limit 1 seconds"),
            "{text}"
        );
        drop(reply);
        assert_eq!(state.memory.current.load(Relaxed), 0, "{path}");
        for plane in [&state.admission.rest, &state.admission.grpc] {
            assert_eq!(plane.usage(), [("ordinary", 1, 0)], "{path}");
        }
    }
    // Longer than the limit in total, never silent for that long.
    let started = std::time::Instant::now();
    let message = slow_body(4, Duration::from_millis(400), false);
    let frame = Body::from_stream(tokio_stream::once(Ok::<_, std::io::Error>(
        bytes::Bytes::from_static(&[0, 0, 0, 0, 5]),
    )));
    let body = Body::new(http_body_util::StreamBody::new(
        tokio_stream::StreamExt::chain(
            http_body_util::BodyStream::new(frame),
            http_body_util::BodyStream::new(message),
        ),
    ));
    let reply = call("/mmp.v1.IngestService/PutSource", body).await.unwrap();
    assert!(!reply.unwrap().headers().contains_key("grpc-status"));
    assert!(started.elapsed() > idle);
}

#[tokio::test]
async fn a_reply_takes_over_the_room_reserved_for_it() {
    use crate::body_budget::{delivered, finished, response, Budget, FEWER_ROWS, SMALL};
    let pool = Budget::new(None, Some(&(8 * SMALL).to_string())).unwrap();
    let held = || pool.current.load(Ordering::Relaxed);
    let above = || pool.above.load(Ordering::Relaxed);
    let body = |len: usize| Body::from(vec![b'x'; len]);

    let room = pool.room(6 * SMALL, FEWER_ROWS).unwrap();
    assert_eq!(held(), 6 * SMALL as u64);
    // No room is left, and waiting for it helps.
    let full = response(pool.room(3 * SMALL, FEWER_ROWS).unwrap_err());
    assert_eq!(full.status(), 503);
    assert_eq!(full.headers()["retry-after"], "1");
    // Handlers pass it on in the extensions, which clone it.
    let bytes = finished(&pool, Some(room.clone()), body(2 * SMALL), 0).await;
    assert_eq!(held(), 2 * SMALL as u64);
    assert_eq!(pool.peak.load(Ordering::Relaxed), 6 * SMALL as u64);
    drop(bytes);
    assert_eq!(held(), 0);

    // A small reply gives everything back, and so does a caller who left.
    let room = pool.room(6 * SMALL, FEWER_ROWS).unwrap();
    let bytes = delivered(&pool, Some(room), vec![b'x'; 10].into());
    assert_eq!((held(), bytes.len()), (0, 10));
    drop(pool.room(6 * SMALL, FEWER_ROWS).unwrap());
    // A small one may also come without any room, and is not above it.
    let room = pool.room(0, FEWER_ROWS).unwrap();
    drop(delivered(&pool, Some(room), vec![b'x'; SMALL].into()));
    assert_eq!((held(), above()), (0, 0));

    // A reply above its room is counted in full and is visible.
    for reserved in [100, 3 * SMALL] {
        let room = pool.room(reserved, FEWER_ROWS).unwrap();
        let bytes = finished(&pool, Some(room), body(4 * SMALL), 0).await;
        assert_eq!(held(), 4 * SMALL as u64);
        drop(bytes);
    }
    assert_eq!((held(), above()), (0, 2));

    // The part that the caller of an inner request holds is not counted again.
    for reserved in [None, Some(2 * SMALL)] {
        let room = reserved.map(|size| pool.room(size, FEWER_ROWS).unwrap());
        let bytes = finished(&pool, room, body(5 * SMALL), 3 * SMALL).await;
        assert_eq!((held(), bytes.len()), (2 * SMALL as u64, 5 * SMALL));
    }
    assert_eq!((held(), above()), (0, 2));

    // No waiting helps a reply that is larger than the whole pool.
    let never = pool.room(8 * SMALL + 1, FEWER_ROWS).unwrap_err();
    assert!(never.detail.contains("request.memory_bytes limit"));
    assert!(never.detail.contains(FEWER_ROWS), "{}", never.detail);
    let never = response(never);
    assert_eq!(never.status(), 413);
    assert!(!never.headers().contains_key("retry-after"));
}

/// The memory store has no audit trail, so a read that gets past the pool
/// fails in another way.
#[tokio::test]
async fn a_full_pool_refuses_lists_before_their_query() {
    let state = state_with(8, 0, 0, static_auth()).await;
    let router = crate::rest::router(state.clone());
    let ask = |role: &str, path: &str| {
        let request = Request::get(path)
            .header("authorization", format!("Bearer {role}"))
            .header("x-munarium-uid", "tester")
            .body(Body::empty())
            .unwrap();
        let router = router.clone();
        async move { router.oneshot(request).await.unwrap().status().as_u16() }
    };
    for (role, path) in [
        ("m", "/v1/reports/audit?bodies=true&limit=100"),
        ("w", "/v1/answer-feedback?limit=100"),
        ("w", "/v1/vocabulary-proposals?limit=100"),
        ("m", "/v1/reviews?limit=100"),
    ] {
        let busy = state.memory.reserve(state.memory.limit as usize).unwrap();
        assert_eq!(ask(role, path).await, 503, "{path}");
        drop(busy);
        assert_ne!(ask(role, path).await, 503, "{path}");
        assert_eq!(state.memory.current.load(Ordering::Relaxed), 0, "{path}");
    }
}

#[tokio::test]
async fn a_reply_of_unknown_size_reserves_each_piece_before_it_grows() {
    use crate::body_budget::{finished, response, Budget, FEWER_ROWS, SMALL};
    let pool = Budget::new(None, Some(&(8 * SMALL).to_string())).unwrap();
    let held = || pool.current.load(Ordering::Relaxed);
    let rows = |mib: usize| vec!["a\"b".repeat(1 << 18); mib];
    for mib in [0, 1, 4] {
        let whole = serde_json::to_vec(&rows(mib)).unwrap();
        let reply = pool.json(&rows(mib), FEWER_ROWS).unwrap();
        assert_eq!(reply.headers()["content-type"], "application/json");
        let (mut parts, body) = reply.into_parts();
        let reply = finished(&pool, parts.extensions.remove(), body, 0).await;
        // No piece is larger than the step, whatever the whole reply is.
        assert!(reply.iter().all(|piece| piece.len() <= 1 << 20));
        assert_eq!(reply.iter().collect::<Vec<_>>().concat(), whole);
        let counted = if whole.len() > SMALL { whole.len() } else { 0 };
        assert_eq!(held(), counted as u64);
        let stored = crate::interactions::reply_json(&reply, 1000, &mut false).unwrap();
        assert_eq!(Some(stored), crate::interactions::body_json(&whole, 1000));
        let body = reply.into_body();
        let length = http_body::Body::size_hint(&body).exact();
        assert_eq!(length, Some(whole.len() as u64));
        assert_eq!(axum::body::to_bytes(body, usize::MAX).await.unwrap(), whole);
        assert_eq!(held(), 0);
    }
    assert_eq!(pool.above.load(Ordering::Relaxed), 0);

    // A full pool refuses the next step, and nothing stays reserved.
    let busy = pool.reserve(5 * SMALL).unwrap();
    let full = pool.json(&rows(4), FEWER_ROWS).unwrap_err();
    assert_eq!(response(full).status(), 503);
    assert_eq!(held(), 5 * SMALL as u64);
    drop(busy);
    let never = pool.json(&rows(16), FEWER_ROWS).unwrap_err();
    assert_eq!(response(never).status(), 413);
    assert_eq!(held(), 0);
}

/// The rows of a read are charged while they arrive, and its reply beside them.
#[tokio::test]
async fn rows_and_their_reply_are_each_counted_once() {
    use crate::body_budget::{finished, response, Budget, FEWER_ROWS, SMALL};
    use munarium_core::KernelError;
    use munarium_store_pg::metered::RowMeter;
    let pool = Budget::new(None, Some(&(8 * SMALL).to_string())).unwrap();
    let held = || pool.current.load(Ordering::Relaxed) as usize;
    let text = || Ok::<_, KernelError>("x".repeat(2 * SMALL));

    let read = pool.reading(FEWER_ROWS);
    assert!(read.take(SMALL));
    assert_eq!(held(), 0);
    assert!(read.take(4 * SMALL));
    assert_eq!(held(), 5 * SMALL);
    read.give_back(SMALL);
    assert_eq!(held(), 4 * SMALL);
    let (mut parts, body) = read.json(text()).unwrap().into_parts();
    let most = pool.peak.load(Ordering::Relaxed) as usize;
    assert!((6 * SMALL..=7 * SMALL).contains(&most), "{most}");
    let reply = finished(&pool, parts.extensions.remove(), body, 0).await;
    assert_eq!((held(), reply.len()), (2 * SMALL + 2, 2 * SMALL + 2));
    drop(reply);
    assert_eq!(held(), 0);

    // Rows that are gone leave their room to the reply.
    assert!(read.take(7 * SMALL));
    read.without_rows();
    assert_eq!(held(), 0);
    drop(read.message(text()).unwrap());

    // The same for gRPC, where the reservation waits in the response.
    assert!(read.take(4 * SMALL));
    let reply = read.message(text()).unwrap();
    assert!((6 * SMALL..6 * SMALL + 10).contains(&held()), "{}", held());
    drop(reply);
    assert_eq!(held(), 0);

    // The read ends with the reason of the pool, and nothing stays reserved.
    let busy = pool.reserve(5 * SMALL).unwrap();
    let ended = || Err::<String, _>(KernelError::Overloaded("no room".into()));
    assert!(read.take(3 * SMALL) && !read.take(SMALL));
    assert_eq!(response(read.json(ended()).unwrap_err()).status(), 503);
    assert_eq!(held(), 5 * SMALL);
    drop(busy);
    assert!(read.take(7 * SMALL) && !read.take(2 * SMALL));
    let never = response(read.json(ended()).unwrap_err());
    assert_eq!(never.status(), 413);
    assert!(!never.headers().contains_key("retry-after"));
    assert!(read.take(3 * SMALL));
    let other = Err::<String, _>(KernelError::InvalidInput("no".into()));
    assert_eq!(response(read.json(other).unwrap_err()).status(), 400);
    assert_eq!(held(), 0);
}

#[tokio::test]
async fn a_large_list_is_refused_while_the_pool_is_full() {
    let state = state_with(8, 0, 0, static_auth()).await;
    let router = crate::rest::router(state.clone());
    let ask = |method: &str, path: &str, body: serde_json::Value| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", "Bearer w")
            .header("x-munarium-uid", "tester")
            .header("idempotency-key", method)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        router.clone().oneshot(request)
    };
    let none = serde_json::Value::Null;
    let made = ask("POST", "/v1/versions", serde_json::json!({})).await;
    let made = axum::body::to_bytes(made.unwrap().into_body(), 4096).await;
    let made: serde_json::Value = serde_json::from_slice(&made.unwrap()).unwrap();
    let version = made["version_id"].as_str().unwrap();
    let path = format!("/v1/versions/{version}/digests");
    for scope in ["a", "b", "c"] {
        let digest = serde_json::json!({
            "version_id": version, "tier": 1, "scope_path": scope, "content": "d".repeat(1 << 20),
            "content_hash": "h", "built_from_seq": 0,
        });
        let written = ask("PUT", &path, digest).await.unwrap();
        assert_eq!(written.status(), 200);
    }
    let busy = state.memory.reserve(state.memory.limit as usize).unwrap();
    let refused = ask("GET", &path, none.clone()).await.unwrap();
    assert_eq!(refused.status(), 503);
    assert_eq!(refused.headers()["retry-after"], "1");
    drop(busy);
    let reply = ask("GET", &path, none).await.unwrap();
    assert_eq!(reply.status(), 200);
    let bytes = axum::body::to_bytes(reply.into_body(), 4 << 20).await;
    assert!(bytes.unwrap().len() > 3 << 20);
    assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
}

/// Matrix replies to reads wait for room, and hold nothing before the first
/// byte if their length is known.
#[tokio::test]
async fn a_matrix_reply_waits_for_room_but_not_for_ever() {
    use crate::body_budget::waiting::{read_remote, Unread, Wait};
    use crate::body_budget::{Budget, SMALL};
    use std::time::Duration;
    use tokio::time::{sleep, timeout, Instant};
    let known = || async { vec![b'x'; 2 * SMALL] };
    let unknown = || async {
        let part = Ok::<_, std::io::Error>(bytes::Bytes::from(vec![b'x'; SMALL]));
        let parts = [part, Ok(vec![b'x'; SMALL].into())];
        Body::from_stream(tokio_stream::iter(parts))
    };
    let app = axum::Router::new()
        .route("/known", axum::routing::get(known))
        .route("/unknown", axum::routing::get(unknown));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let pool = Budget::new(None, Some(&(5 * SMALL).to_string())).unwrap();
    let held = || pool.current.load(Ordering::Relaxed);
    let limit = Duration::from_secs(60);
    let read = |path: &str, left: Duration, deadline: Duration| {
        let (pool, get) = (pool.clone(), http.get(format!("{base}{path}")));
        tokio::spawn(async move {
            let wait = Wait::new(left, Instant::now() + deadline);
            read_remote(&pool, get.send().await.unwrap(), wait).await
        })
    };
    for path in ["/known", "/unknown"] {
        let busy = pool.reserve(4 * SMALL).unwrap();
        let waiting = read(path, limit, limit);
        sleep(Duration::from_millis(200)).await;
        assert!(!waiting.is_finished(), "{path}");
        assert_eq!(held(), 4 * SMALL as u64, "{path}");
        // A caller who leaves ends the wait.
        let left = read(path, limit, limit);
        sleep(Duration::from_millis(50)).await;
        left.abort();
        assert!(left.await.unwrap_err().is_cancelled());
        drop(busy);
        let bytes = timeout(limit, waiting).await.unwrap().unwrap().unwrap();
        assert_eq!(bytes.len(), 2 * SMALL, "{path}");
        assert_eq!(held(), 4 * SMALL as u64, "{path}");
        drop(bytes);
        assert_eq!((held(), pool.refusals.load(Ordering::Relaxed)), (0, 0));
    }
    // Neither past the longest wait nor past the deadline of the request.
    let short = Duration::from_millis(100);
    let busy = pool.reserve(4 * SMALL).unwrap();
    for (left, deadline) in [(short, limit), (limit, short)] {
        let ended = timeout(Duration::from_secs(30), read("/known", left, deadline)).await;
        assert!(matches!(ended.unwrap().unwrap(), Err(Unread::NoRoom(_))));
    }
    drop(busy);
    assert_eq!((held(), pool.refusals.load(Ordering::Relaxed)), (0, 2));
    // A reply that the whole pool cannot hold is not waited for.
    let small = Budget::new(None, Some(&(3 * SMALL).to_string())).unwrap();
    let reply = http.get(format!("{base}/known")).send().await.unwrap();
    let wait = Wait::new(limit, Instant::now() + limit);
    let never = timeout(Duration::from_secs(30), read_remote(&small, reply, wait)).await;
    let Err(Unread::NoRoom(never)) = never.unwrap() else {
        panic!("the reply does not fit");
    };
    assert_eq!(never.slug, "result-too-large");
    server.abort();
}

/// One HTTP/1.1 exchange on a connection that stays open: the request, its body
/// in a write of its own, and the head of the reply in lower case. The body of
/// the reply is read and dropped. `None` when the connection ends instead.
async fn exchange_on(
    client: &mut tokio::net::TcpStream,
    head: &str,
    body: &str,
    chunked: bool,
) -> Option<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let framing = match (chunked, body.len()) {
        (true, _) => "Transfer-Encoding: chunked\r\n".to_owned(),
        (false, 0) => String::new(),
        (false, n) => format!("Content-Length: {n}\r\n"),
    };
    let head = format!("{head}Host: test\r\nX-Munarium-Uid: tester\r\n{framing}\r\n");
    client.write_all(head.as_bytes()).await.ok()?;
    if !body.is_empty() {
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let sent = match chunked {
            true => format!("{:x}\r\n{body}\r\n0\r\n\r\n", body.len()),
            false => body.to_owned(),
        };
        let _ = client.write_all(sent.as_bytes()).await;
    }
    let read = async {
        let mut reply = Vec::new();
        while !reply.ends_with(b"\r\n\r\n") {
            reply.push(client.read_u8().await.ok()?);
        }
        let reply = String::from_utf8(reply).unwrap().to_ascii_lowercase();
        let length = reply
            .lines()
            .find_map(|line| line.strip_prefix("content-length: "))
            .map_or(0, |n| n.parse().unwrap());
        client.read_exact(&mut vec![0; length]).await.ok()?;
        Some(reply)
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), read)
        .await
        .expect("a reply or the end of the connection")
}

/// A reply given while the request body is unread says that the connection
/// closes, so that a client does not send its next request on it.
#[tokio::test]
async fn a_reply_before_the_end_of_the_request_body_names_the_close() {
    use tokio::net::{TcpListener, TcpStream};

    let state = state_with(12, 0, 0, static_auth()).await;
    let app = crate::rest_socket::served(crate::rest::router(state));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(crate::rest_socket::RestListener(listener), app)
            .await
            .unwrap()
    });
    let json = "Content-Type: application/json\r\n";
    let next = "GET /version HTTP/1.1\r\n";
    let search = r#"{"query":"crane"}"#;

    // Refused, and the body is not read.
    for chunked in [false, true] {
        let mut client = TcpStream::connect(addr).await.unwrap();
        let head = format!("POST /v1.2/search HTTP/1.1\r\nAuthorization: Bearer m\r\n{json}");
        let reply = exchange_on(&mut client, &head, search, chunked)
            .await
            .unwrap();
        assert!(reply.starts_with("http/1.1 403 "), "{reply}");
        if !reply.contains("\r\nconnection: close\r\n") {
            let after = exchange_on(&mut client, next, "", false).await;
            panic!("no close named, and the next request got {after:?}");
        }
        assert!(exchange_on(&mut client, next, "", false).await.is_none());
    }

    // Accepted with a body, refused after its body was read, and refused
    // without a body: the connection serves the next request.
    let mut client = TcpStream::connect(addr).await.unwrap();
    for (head, body, status) in [
        (
            format!(
                "POST /v1/versions HTTP/1.1\r\nAuthorization: Bearer w\r\n\
                 Idempotency-Key: kept\r\n{json}"
            ),
            "{}",
            "200",
        ),
        (
            format!("POST /v1/versions HTTP/1.1\r\nAuthorization: Bearer w\r\n{json}"),
            "{",
            "400",
        ),
        (
            "GET /v1/reports/sessions HTTP/1.1\r\nAuthorization: Bearer r\r\n".to_owned(),
            "",
            "403",
        ),
    ] {
        let reply = exchange_on(&mut client, &head, body, false).await.unwrap();
        assert!(reply.starts_with(&format!("http/1.1 {status} ")), "{reply}");
        assert!(!reply.contains("connection: close"), "{reply}");
    }
    let reply = exchange_on(&mut client, next, "", false).await.unwrap();
    assert!(reply.starts_with("http/1.1 200 "), "{reply}");
    server.abort();

    // HTTP/2 refuses one stream and keeps the connection, and forbids the header.
    let request = Request::builder()
        .method("POST")
        .uri("/v1.2/search")
        .version(axum::http::Version::HTTP_2)
        .header("authorization", "Bearer m")
        .header("content-type", "application/json")
        .body(Body::from(search))
        .unwrap();
    let state = state_with(12, 0, 0, static_auth()).await;
    let app = crate::rest_socket::served(crate::rest::router(state));
    let reply = tower::ServiceExt::oneshot(app, request).await.unwrap();
    assert_eq!(reply.status(), 403);
    assert!(!reply.headers().contains_key("connection"));
}
