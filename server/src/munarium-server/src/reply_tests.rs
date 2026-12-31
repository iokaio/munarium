// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::body_budget::SMALL;
use axum::{
    routing::{post, put},
    Router,
};
use bytes::Bytes;
use http_body_util::BodyExt;
use munarium_proto::mmp::v1 as pb;
use prost::Message;

const SIZE: usize = SMALL + 1;

fn writes(state: &Arc<AppState>, count: Arc<AtomicUsize>) -> Router {
    let write = move || async move {
        count.fetch_add(1, Ordering::Relaxed);
        Bytes::from(vec![b'x'; SIZE])
    };
    Router::new()
        .route("/v1/versions", post(write.clone()))
        .route("/v1/sources", put(write))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::capture,
        ))
}

fn records(uid: &str) -> usize {
    crate::interactions::TEST_TAP
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .iter()
        .filter(|(id, _, _)| id == uid)
        .count()
}

async fn check_pressure(state: &Arc<AppState>, count: Arc<AtomicUsize>) {
    assert!(state.memory.current.load(Ordering::Relaxed) > state.memory.limit);
    let req = Request::put("/v1/sources")
        .header("authorization", "Bearer w")
        .header("content-length", SIZE)
        .body(unread())
        .unwrap();
    let reply = writes(state, count.clone()).oneshot(req).await.unwrap();
    assert_eq!(reply.status(), 503);
    let bytes = axum::body::to_bytes(reply.into_body(), 4096).await.unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("overloaded"));
    assert_eq!(count.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn completed_rest_write_is_delivered_and_recorded() {
    let state = state_with(4, 0, 0, static_auth()).await;
    let busy = state.memory.reserve(state.memory.limit as usize).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let uid = "rest-completed-write";
    let req = Request::post("/v1/versions")
        .header("authorization", "Bearer w")
        .header("x-munarium-uid", uid)
        .body(Body::from("{}"))
        .unwrap();
    let reply = writes(&state, count.clone()).oneshot(req).await.unwrap();
    assert_eq!(reply.status(), 200);
    check_pressure(&state, count).await;
    let data = axum::body::to_bytes(reply.into_body(), SIZE).await.unwrap();
    assert_eq!(data.as_ref(), vec![b'x'; SIZE]);
    assert_eq!(records(uid), 1);
    assert_eq!(
        state.memory.current.load(Ordering::Relaxed),
        state.memory.limit + SIZE as u64
    );
    drop(data);
    assert_eq!(
        state.memory.current.load(Ordering::Relaxed),
        state.memory.limit
    );
    drop(busy);
    assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn completed_write_with_unreadable_reply_is_recorded() {
    let state = state_with(4, 0, 0, static_auth()).await;
    let app = Router::new()
        .route(
            "/v1/versions",
            post(|| async {
                Body::from_stream(tokio_stream::iter([Err::<Bytes, _>(
                    std::io::Error::other("read failed"),
                )]))
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::capture,
        ));
    let uid = "unreadable-write";
    let req = Request::post("/v1/versions")
        .header("authorization", "Bearer w")
        .header("x-munarium-uid", uid)
        .body(Body::from("{}"))
        .unwrap();
    let reply = app.oneshot(req).await.unwrap();
    assert_eq!(records(uid), 1);
    assert_eq!(reply.status(), 200);
    assert!(axum::body::to_bytes(reply.into_body(), 4096)
        .await
        .unwrap()
        .is_empty());
    assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
}

fn rpc(path: &str, uid: &str) -> Request<tonic::body::BoxBody> {
    let message = pb::ServerApiRequest {
        body: b"{}".to_vec(),
        ..Default::default()
    }
    .encode_to_vec();
    let mut frame = vec![0];
    frame.extend_from_slice(&(message.len() as u32).to_be_bytes());
    frame.extend(message);
    Request::post(path)
        .header("authorization", "Bearer w")
        .header("munarium-uid", uid)
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .body(tonic::body::BoxBody::new(
            http_body_util::Full::new(Bytes::from(frame)).map_err(|never| match never {}),
        ))
        .unwrap()
}

#[tokio::test]
async fn completed_bridge_write_is_delivered_and_recorded() {
    let state = state_with(4, 0, 0, static_auth()).await;
    let busy = state.memory.reserve(state.memory.limit as usize).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let uid = "bridge-completed-write";
    let svc = pb::server_api_service_server::ServerApiServiceServer::new(
        crate::grpc_api::ServerApiSvc::with_router(state.clone(), writes(&state, count.clone())),
    );
    let layer = crate::middleware::GrpcCaptureLayer {
        state: state.clone(),
    };
    let reply = tower::Layer::layer(&layer, svc)
        .oneshot(rpc("/mmp.v1.ServerApiService/CreateVersion", uid))
        .await
        .unwrap();
    assert!(
        reply.headers().get("grpc-status").is_none(),
        "{:?}",
        reply.headers()
    );
    check_pressure(&state, count).await;
    let bytes = reply.into_body().collect().await.unwrap().to_bytes();
    assert!(state.memory.current.load(Ordering::Relaxed) > state.memory.limit);
    let result = pb::ServerApiResponse::decode(&bytes[5..]).unwrap();
    assert_eq!(result.status, 200);
    assert_eq!(result.body, vec![b'x'; SIZE]);
    assert_eq!(records(uid), 1);
    drop((bytes, result, busy));
    assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn completed_native_write_is_delivered_and_recorded() {
    let state = state_with(4, 0, 0, static_auth()).await;
    let busy = state.memory.reserve(state.memory.limit as usize).unwrap();
    let count = Arc::new(AtomicUsize::new(0));
    let calls = count.clone();
    let uid = "native-completed-write";
    let svc = tower::service_fn(move |_: Request<tonic::body::BoxBody>| {
        calls.fetch_add(1, Ordering::Relaxed);
        async {
            let body = http_body_util::Full::new(Bytes::from(vec![b'x'; SIZE]))
                .map_err(|never| match never {});
            Ok::<_, std::convert::Infallible>(axum::http::Response::new(tonic::body::BoxBody::new(
                body,
            )))
        }
    });
    let layer = crate::middleware::GrpcCaptureLayer {
        state: state.clone(),
    };
    let mut reply = tower::Layer::layer(&layer, svc)
        .oneshot(rpc("/mmp.v1.CommandService/CreateVersion", uid))
        .await
        .unwrap();
    let data = reply
        .body_mut()
        .frame()
        .await
        .unwrap()
        .unwrap()
        .into_data()
        .unwrap();
    assert_eq!(data.as_ref(), vec![b'x'; SIZE]);
    check_pressure(&state, count).await;
    drop(reply);
    assert_eq!(
        state.memory.current.load(Ordering::Relaxed),
        state.memory.limit + SIZE as u64
    );
    drop((data, busy));
    assert_eq!(records(uid), 1);
    assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
}

#[test]
fn over_limit_accounting_is_exact_even_past_the_gauge_range() {
    let pool = crate::body_budget::Budget::new(None, Some("100")).unwrap();
    let first = pool.reply(SIZE);
    assert_eq!(pool.current.load(Ordering::Relaxed), SIZE as u64);
    assert_eq!(pool.reserve(SIZE).unwrap_err().slug, "overloaded");
    let second = pool.reply(usize::MAX);
    assert_eq!(
        pool.current.load(Ordering::Relaxed),
        (SIZE as u64).saturating_add(usize::MAX as u64)
    );
    drop(second);
    assert_eq!(pool.current.load(Ordering::Relaxed), SIZE as u64);
    drop(first);
    assert_eq!(pool.current.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn cancellation_during_reply_collection_keeps_the_record() {
    let state = state_with(4, 0, 0, static_auth()).await;
    use tokio_stream::StreamExt;
    let uid = "cancelled-completed-write";
    let app = Router::new()
        .route(
            "/v1/versions",
            post(|| async {
                Body::from_stream(
                    tokio_stream::iter([Ok::<_, std::io::Error>(Bytes::from(vec![0u8; SIZE]))])
                        .chain(tokio_stream::pending()),
                )
            }),
        )
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::capture,
        ));
    let req = Request::post("/v1/versions")
        .header("authorization", "Bearer w")
        .header("x-munarium-uid", uid)
        .body(Body::from("{}"))
        .unwrap();
    let mut work = Box::pin(app.oneshot(req));
    assert!(
        std::future::poll_fn(|cx| std::task::Poll::Ready(
            std::future::Future::poll(work.as_mut(), cx).is_pending()
        ))
        .await
    );
    assert_eq!(state.memory.current.load(Ordering::Relaxed), SIZE as u64);
    drop(work);
    assert_eq!(records(uid), 1);
    assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
}
#[tokio::test]
async fn every_registered_operation_has_its_own_body_rule() {
    let state = state_with(4, 0, 0, static_auth()).await;
    let routes = crate::rest::native_routes();
    let router: Router = routes.router.with_state(state);
    let mut checked = 0;
    for path in routes.paths.into_iter().filter(|p| p.starts_with("/v1")) {
        let req = Request::builder()
            .uri(concrete(path))
            .method("OPTIONS")
            .body(Body::empty())
            .unwrap();
        let reply = router.clone().oneshot(req).await.unwrap();
        let allow = reply.headers()["allow"].to_str().unwrap();
        for method in allow.split(',').map(str::trim).filter(|m| *m != "HEAD") {
            assert!(
                crate::body_access::rule(method, path).is_some(),
                "{method} {path}"
            );
            checked += 1;
        }
    }
    assert!(checked > 140, "only {checked} methods reached");
    assert!(crate::body_access::rule("POST", "/v1/unlisted").is_none());
}

#[tokio::test]
async fn application_key_routes_use_the_public_allowance() {
    use crate::body_budget::PUBLIC;
    let state = state_with(4, 0, 0, static_auth()).await;
    let app = Router::new()
        .route("/v1/applications", post(|| async { "registered" }))
        .route("/v1/application-tokens", post(|| async { "exchange" }))
        .route("/v1/application-grants", post(|| async { "grants" }))
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::middleware::capture,
        ));
    for (path, token, len, status) in [
        ("/v1/applications", "w", PUBLIC, 403),
        ("/v1/applications", "m", PUBLIC, 200),
        ("/v1/application-tokens", "application-key", PUBLIC, 200),
        ("/v1/application-tokens", "application-key", PUBLIC + 1, 413),
        ("/v1/application-grants", "application-key", PUBLIC, 200),
        ("/v1/application-grants", "application-key", PUBLIC + 1, 413),
    ] {
        let body = if status == 200 {
            Body::from(vec![0u8; len])
        } else {
            unread()
        };
        let req = Request::post(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-length", len)
            .body(body)
            .unwrap();
        assert_eq!(
            app.clone().oneshot(req).await.unwrap().status(),
            status,
            "{path}"
        );
    }
}
