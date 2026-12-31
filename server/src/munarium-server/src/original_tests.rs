// SPDX-License-Identifier: Apache-2.0
use crate::{
    config::{AuthMode, SourceStoreConfig, StaticRole},
    state::AppState,
};
use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    response::Response,
};
use serde_json::{json, Value};
use tower::ServiceExt;

async fn get(app: &axum::Router, path: &str, token: &str, range: Option<&str>) -> Response {
    let mut req = Request::builder()
        .uri(path)
        .header("authorization", format!("Bearer {token}"))
        .header("x-munarium-uid", "reader");
    if let Some(range) = range {
        req = req.header("range", range);
    }
    app.clone()
        .oneshot(req.body(Body::empty()).unwrap())
        .await
        .unwrap()
}
async fn bytes(response: Response) -> Vec<u8> {
    to_bytes(response.into_body(), 2_000_000)
        .await
        .unwrap()
        .to_vec()
}
fn token(tenant: &str, level: i32, compartment: &str) -> String {
    munarium_access::issue(
        &[43; 32],
        "reader",
        tenant,
        level,
        vec![compartment.into()],
        vec!["query".into()],
        None,
        600,
        "original-reader".into(),
    )
    .unwrap()
    .0
}
async fn check_original(store: SourceStoreConfig, url: String) {
    let tenant = format!("original-{}", uuid::Uuid::new_v4().simple());
    let mut config = crate::providers_api::usage_tests::test_config(
        Some(url),
        AuthMode::Static(vec![("writer".into(), tenant.clone(), StaticRole::Rw)]),
        false,
    );
    config.token_secret = Some(vec![43; 32]);
    config.token_revocation_check = true;
    config.source_store = store;
    let mut data = b"<html><svg xmlns=\"http://www.w3.org/2000/svg\"><text>Original document text.</text></svg></html>\n".to_vec();
    data.extend(b"Original document text.\n".repeat(7000));
    let mut state = std::sync::Arc::into_inner(AppState::new(config).await.unwrap()).unwrap();
    let disk = crate::body_budget::Budget::disk(Some(&data.len().to_string())).unwrap();
    state.download_disk = disk.clone();
    let state = std::sync::Arc::new(state);
    let used = || disk.current.load(std::sync::atomic::Ordering::Relaxed);

    let app = crate::rest::router(state.clone());
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let pool = state.pg_pool().unwrap();
    let member = retrieval
        .ensure_collection("manuals", "text@1", 1, &["manuals".into()], None)
        .await
        .unwrap();
    let parent = retrieval
        .ensure_collection("published", "text@1", 2, &["published".into()], None)
        .await
        .unwrap();
    let (empty, empty_hash, _) = retrieval
        .put_source("", "text/plain", "manuals/empty.txt", None, b"")
        .await
        .unwrap();
    retrieval
        .bind_source(&member.id, &empty, None)
        .await
        .unwrap();
    let path = if state.source_store().backend_id() == "file" {
        "manuals/untrusted-name.html"
    } else {
        "manuals/\"quoted\r\nX-Bad: yes.html"
    };
    let (source, hash, _) = retrieval
        .put_source("", "text/plain", path, None, &data)
        .await
        .unwrap();
    retrieval
        .bind_source(&member.id, &source, None)
        .await
        .unwrap();
    let index = state
        .retrieval_for(&tenant)
        .unwrap()
        .with_exact_spans(2000)
        .build_collection_index(&member.id, 2000, 1, true)
        .await
        .unwrap();
    let empty_path = format!(
        "/v1.2/collections/{}/originals/{empty}/{empty_hash}?index_version={}",
        member.id, index.id
    );
    let empty_response = get(&app, &empty_path, &token(&tenant, 1, "manuals"), None).await;
    assert_eq!(empty_response.status(), 200);
    assert_eq!(empty_response.headers()["x-content-sha256"], empty_hash);
    assert!(bytes(empty_response).await.is_empty());
    assert_eq!(
        get(
            &app,
            &empty_path,
            &token(&tenant, 1, "manuals"),
            Some("bytes=0-")
        )
        .await
        .status(),
        416
    );
    let direct = format!(
        "/v1.2/collections/{}/originals/{source}/{hash}?index_version={}",
        member.id, index.id
    );
    let direct_reader = token(&tenant, 1, "manuals");
    let occupied = get(&app, &direct, &direct_reader, None).await;
    assert_eq!(occupied.status(), 200);
    assert_eq!(used(), data.len() as u64);
    let busy = get(&app, &direct, &direct_reader, Some("bytes=0-0")).await;
    assert_eq!(busy.status(), 503);
    assert_eq!(busy.headers()["retry-after"], "1");
    let refusal: Value = serde_json::from_slice(&bytes(busy).await).unwrap();
    assert!(refusal["type"].as_str().unwrap().ends_with("/overloaded"));
    assert!(refusal["detail"]
        .as_str()
        .unwrap()
        .contains("download.disk_bytes"));
    let metrics = crate::metrics::render(&state);
    assert!(metrics.contains(&format!("munarium_download_disk_bytes {}\n", data.len())));
    assert!(metrics.contains(&format!(
        "munarium_download_disk_peak_bytes {}\n",
        data.len()
    )));
    assert!(metrics.contains("munarium_download_disk_refusals_total 1\n"));
    assert!(metrics.contains("munarium_limit_refusals_total{limit=\"download.disk_bytes\"} "));
    drop(occupied);
    assert_eq!(used(), 0);
    let part = get(&app, &direct, &direct_reader, Some("bytes=0-0")).await;
    assert_eq!(part.status(), 206);
    assert_eq!(used(), 1);
    assert_eq!(bytes(part).await, data[..1]);
    assert_eq!(used(), 0);
    let reader = token(&tenant, 2, "published");
    let governed = format!(
        "/v1.2/collections/{}/originals/{source}/{hash}?index_version={}&publication_id=edition",
        parent.id, index.id
    );
    let policy = json!({"revision":0,"publications":[{"id":"edition","document_id":"manual","collection":member.id,"index_version":index.id,"source_id":source,"source_content_hash":hash,"effective_from":"2020-01-01","effective_until":null,"published_at":"2020-01-01T00:00:00Z","state":"approved"}]});
    let publish = |id: &str, policy: Value| {
        app.clone().oneshot(
            Request::builder()
                .method("PUT")
                .uri(format!("/v1.2/collections/{id}/governance"))
                .header("authorization", "Bearer writer")
                .header("x-munarium-uid", "editor")
                .header("content-type", "application/json")
                .body(Body::from(policy.to_string()))
                .unwrap(),
        )
    };
    let plain = get(&app, &direct, &token(&tenant, 1, "manuals"), None).await;
    assert_eq!(plain.status(), 200);
    assert_eq!(bytes(plain).await, data);
    let published = publish(&parent.id, policy).await.unwrap();
    assert_eq!(published.status(), StatusCode::OK);
    let mut stored: Value = serde_json::from_slice(&bytes(published).await).unwrap();
    let response = get(&app, &governed, &reader, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()["x-content-sha256"], hash);
    assert_eq!(
        response.headers()["content-disposition"],
        "attachment; filename=\"original.bin\""
    );
    assert_eq!(response.headers()["x-content-type-options"], "nosniff");
    assert_eq!(response.headers()["cache-control"], "private, no-store");
    assert!(response.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .contains("sandbox"));
    assert_eq!(response.headers()["content-length"], data.len().to_string());
    let audit: (String, String, String) = sqlx::query_as(
        "SELECT uid, source_hash, publication_id FROM original_reads
         WHERE tenant_id=$1 AND source_id=$2 AND publication_id='edition' AND outcome='authorized'",
    )
    .bind(&tenant)
    .bind(&source)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(audit, ("reader".into(), hash.clone(), "edition".into()));
    assert_eq!(bytes(response).await, data);
    let legacy = get(&app, &direct, &reader, None).await;
    assert_eq!(legacy.status(), 200);
    let mut stream = legacy.into_body().into_data_stream();
    use tokio_stream::StreamExt;
    let first = stream.next().await.unwrap().unwrap();
    assert_eq!(first.len(), 65536);
    assert_eq!(&first[..], &data[..65536]);
    assert_eq!(used(), data.len() as u64);
    drop(stream);
    assert_eq!(used(), 0);

    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    let grpc = crate::grpc_api::ServerApiSvc::new(state.clone());
    let mut input = tonic::Request::new(pb::ServerApiRequest {
        path_parameters: [
            ("id".into(), member.id.clone()),
            ("source_id".into(), source.clone()),
            ("sha256".into(), hash.clone()),
        ]
        .into(),
        query_parameters: vec![pb::ServerApiParameter {
            name: "index_version".into(),
            value: index.id.clone(),
        }],
        ..Default::default()
    });
    input
        .metadata_mut()
        .insert("authorization", format!("Bearer {reader}").parse().unwrap());
    let held = get(&app, &governed, &reader, None).await;
    assert_eq!(held.status(), 200);
    let mut duplicate = tonic::Request::new(input.get_ref().clone());
    *duplicate.metadata_mut() = input.metadata().clone();
    let refusal = grpc.download_original(duplicate).await.err().unwrap();
    assert_eq!(refusal.code(), tonic::Code::Unavailable);
    assert!(refusal.message().contains("download.disk_bytes"));
    drop(held);
    assert_eq!(used(), 0);
    let reply = grpc.download_original(input).await.unwrap();
    assert_eq!(used(), data.len() as u64);
    // Publication has changed the required clearance. Capacity must not
    // disclose that a protected original exists to a former reader.
    assert_eq!(get(&app, &direct, &direct_reader, None).await.status(), 404);
    assert_eq!(get(&app, &governed, &reader, None).await.status(), 503);
    assert_eq!(
        reply.metadata().get("x-content-sha256").unwrap(),
        hash.as_str()
    );
    let mut stream = reply.into_inner();
    let mut received = Vec::new();
    while let Some(piece) = stream.next().await {
        let piece = piece.unwrap();
        assert_eq!(piece.status, 200);
        assert!(piece.body.len() <= 65536);
        received.extend(piece.body);
    }
    assert_eq!(received, data);
    assert_eq!(used(), 0);
    for invalid in [
        token("elsewhere", 2, "published"),
        token(&tenant, 1, "published"),
        token(&tenant, 2, "other"),
    ] {
        let response = get(&app, &governed, &invalid, Some("bytes=0-3")).await;
        assert_eq!(response.status(), 404);
        let refusal = bytes(response).await;
        assert_eq!(
            refusal,
            bytes(get(&app, &governed.replace(&source, "unknown"), &invalid, None).await).await
        );
    }
    let range = get(&app, &governed, &reader, Some("bytes=65534-65539")).await;
    assert_eq!(range.status(), 206);
    assert_eq!(
        range.headers()["content-range"],
        format!("bytes 65534-65539/{}", data.len())
    );
    let part = &data[65534..65540];
    use sha2::Digest;
    assert_eq!(
        range.headers()["x-content-sha256"],
        hex::encode(sha2::Sha256::digest(part))
    );
    assert_eq!(bytes(range).await, part);
    for range in ["bytes=1-0", "bytes=999999-", "bytes=0-4,6-7", "bytes=-0"] {
        assert_eq!(
            get(&app, &governed, &reader, Some(range)).await.status(),
            416
        );
    }
    for (stored_type, expected) in [
        ("text/html", "text/html"),
        ("image/svg+xml", "image/svg+xml"),
        ("text/plain\r\nX-Bad: yes", "application/octet-stream"),
    ] {
        sqlx::query("UPDATE sources SET media_type=$3 WHERE tenant_id=$1 AND source_id=$2")
            .bind(&tenant)
            .bind(&source)
            .bind(stored_type)
            .execute(pool)
            .await
            .unwrap();
        let response = get(&app, &governed, &reader, Some("bytes=-4")).await;
        assert_eq!(response.headers()["content-type"], expected);
        assert_eq!(
            response.headers()["content-disposition"],
            "attachment; filename=\"original.bin\""
        );
        assert_eq!(bytes(response).await, &data[data.len() - 4..]);
    }
    let key = munarium_core::sources::SourceKey::new(&tenant, path, &hash).unwrap();
    let mut changed = data.clone();
    changed[65540] ^= 1;
    state
        .source_store()
        .put(&key, "text/plain", &changed)
        .await
        .unwrap();
    let damaged = get(&app, &governed, &reader, Some("bytes=0-2")).await;
    assert_eq!(damaged.status(), 409);
    assert!(String::from_utf8(bytes(damaged).await)
        .unwrap()
        .contains("evidence-hash-mismatch"));
    state.source_store().delete(&key).await.unwrap();
    let missing = get(&app, &governed, &reader, None).await;
    assert_eq!(missing.status(), 410);
    let problem = String::from_utf8(bytes(missing).await).unwrap();
    assert!(problem.contains("evidence-expired"));
    assert!(!problem.contains(path));
    state
        .source_store()
        .put(&key, "text/plain", &data)
        .await
        .unwrap();
    assert_eq!(
        get(&app, &governed, &reader, Some("bytes=0-4"))
            .await
            .status(),
        206
    );

    assert_eq!(
        get(&app, &direct, &token(&tenant, 1, "manuals"), None)
            .await
            .status(),
        404
    );
    retrieval
        .put_source("", "text/plain", path, None, b"replacement")
        .await
        .unwrap();
    assert_eq!(get(&app, &governed, &reader, None).await.status(), 410);
    retrieval
        .put_source("", "text/plain", path, None, &data)
        .await
        .unwrap();
    sqlx::query("UPDATE collections SET access_level=3 WHERE tenant_id=$1 AND id=$2")
        .bind(&tenant)
        .bind(&parent.id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        get(&app, &governed, &reader, Some("bytes=5-9"))
            .await
            .status(),
        404
    );
    sqlx::query("UPDATE collections SET access_level=2 WHERE tenant_id=$1 AND id=$2")
        .bind(&tenant)
        .bind(&parent.id)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(get(&app, &governed, &reader, None).await.status(), 200);
    stored["publications"][0]["state"] = json!("withdrawn");
    assert_eq!(publish(&parent.id, stored).await.unwrap().status(), 200);
    assert_eq!(
        get(&app, &governed, &reader, Some("bytes=5-9"))
            .await
            .status(),
        410
    );
    assert_eq!(get(&app, &direct, &reader, None).await.status(), 410);
    // Keep the retention refusal independent of the withdrawn publication.
    munarium_store_pg::source_retention::change(pool, &tenant, "manuals/empty.txt", "deny")
        .await
        .unwrap();
    assert_eq!(
        get(&app, &empty_path, &token(&tenant, 1, "manuals"), None)
            .await
            .status(),
        410
    );
    let refusal: (String, Option<String>) = sqlx::query_as(
        "SELECT collection_id, publication_id FROM original_reads
         WHERE tenant_id=$1 AND source_id=$2 AND requested_range IS NULL
         AND outcome='evidence-expired' ORDER BY id DESC LIMIT 1",
    )
    .bind(&tenant)
    .bind(&source)
    .fetch_one(pool)
    .await
    .unwrap();
    // An unrelated policy on the member cannot hide its governing publication.
    assert_eq!(
        publish(&member.id, json!({"revision":0}))
            .await
            .unwrap()
            .status(),
        200
    );
    let withdrawn = get(&app, &direct, &reader, None).await;
    assert_eq!(
        (withdrawn.status(), refusal),
        (StatusCode::GONE, (parent.id, Some("edition".into())))
    );
}

#[tokio::test]
async fn original_download_pg() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    check_original(SourceStoreConfig::Pg, url).await;
}

#[tokio::test]
async fn original_download_memory() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    check_original(SourceStoreConfig::Mem, url).await;
}

#[tokio::test]
async fn original_download_file() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    check_original(
        SourceStoreConfig::File {
            root: dir.path().display().to_string(),
        },
        url,
    )
    .await;
}
