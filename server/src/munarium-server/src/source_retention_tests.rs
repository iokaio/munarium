// SPDX-License-Identifier: Apache-2.0
use super::*;
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use munarium_proto::mmp::v1::{
    self as pb, server_api_service_server::ServerApiService, session_service_server::SessionService,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

async fn call(
    router: &axum::Router,
    method: &str,
    path: &str,
    token: &str,
    body: Value,
) -> (u16, Value) {
    let response = router
        .clone()
        .oneshot(
            Request::builder()
                .method(method)
                .uri(path)
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    (
        status,
        serde_json::from_slice(&to_bytes(response.into_body(), 1_000_000).await.unwrap()).unwrap(),
    )
}
fn native(token: &str, body: Value) -> tonic::Request<pb::ServerApiRequest> {
    let mut request = tonic::Request::new(pb::ServerApiRequest {
        body: serde_json::to_vec(&body).unwrap(),
        ..Default::default()
    });
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    request
}

#[tokio::test]
async fn post_denial_rebuild_has_rest_and_grpc_parity() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: isolated PostgreSQL required");
        return;
    };
    let tenant = format!("post-denial-{}", uuid::Uuid::new_v4().simple());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        crate::config::AuthMode::Static(vec![
            (
                "admin".into(),
                tenant.clone(),
                crate::config::StaticRole::Mgmt,
            ),
            (
                "reader".into(),
                tenant.clone(),
                crate::config::StaticRole::Ro,
            ),
            (
                "writer".into(),
                tenant.clone(),
                crate::config::StaticRole::Rw,
            ),
        ]),
    )
    .await;
    let router = crate::rest::router(state.clone());
    let grpc = crate::grpc_api::ServerApiSvc::new(state.clone());
    let pool = state.pg_pool().unwrap();
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let shape = "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: articles, version: 1}\nspec:\n  fact:\n    schema: {type: object}\n";
    crate::runbooks_api::op_apply_shape(&state, &tenant, shape, None, None)
        .await
        .unwrap();
    for (path, text) in [
        ("articles/denied.txt", "orchid warranty classifiedphrase"),
        ("articles/permitted.txt", "orchid warranty exchange window"),
    ] {
        retrieval
            .put_source("", "text/plain", path, None, text.as_bytes())
            .await
            .unwrap();
    }
    let book = "apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: {name: prefix, version: 1}\nspec:\n  collections:\n    - name: articles\n      shape: articles@1\n      sources: {filenamePrefix: articles/}\n  steps:\n    - resolveSources: {}\n    - buildIndex: {}\n    - verify: {}\n    - cutover: {}\n";
    crate::runbooks_api::op_apply_runbook(&state, &tenant, book)
        .await
        .unwrap();
    let prefix_run = "/v1/runbooks/prefix/runs";
    let (status, run) = call(&router, "POST", prefix_run, "writer", Value::Null).await;
    assert_eq!(status, 200, "{run}");
    assert_eq!(run["state"], "done");
    let col = retrieval.collection_by_name("articles").await.unwrap();
    let prior = retrieval
        .active_collection_index(&col.id)
        .await
        .unwrap()
        .unwrap();
    let search = json!({"collection":"articles","query":"orchid warranty"});
    let search_path = "/v1.2/search";
    let (status, before) = call(&router, "POST", search_path, "reader", search.clone()).await;
    assert_eq!(status, 200, "{before}");
    assert_eq!(before["hits"].as_array().unwrap().len(), 2);
    let denied_id = before["hits"]
        .as_array()
        .unwrap()
        .iter()
        .find(|hit| hit["source_path"] == "articles/denied.txt")
        .unwrap()["source_id"]
        .as_str()
        .unwrap();
    let source_hash = retrieval.source_info(denied_id).await.unwrap().content_hash;
    let explicit_book = book
        .replace("name: prefix", "name: explicit")
        .replace("name: articles\n", "name: exact\n")
        .replace(
            "filenamePrefix: articles/",
            &format!("contentHashes: ['{source_hash}']"),
        );
    crate::runbooks_api::op_apply_runbook(&state, &tenant, &explicit_book)
        .await
        .unwrap();
    // An upgraded collection has its bindings but no recorded origins.
    sqlx::query(
        "DELETE FROM collection_source_binding_origins WHERE tenant_id=$1 AND collection_id=$2",
    )
    .bind(&tenant)
    .bind(&col.id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO collection_vocabularies(tenant_id,collection_id,vocabulary)
                 VALUES($1,$2,$3)",
    )
    .bind(&tenant)
    .bind(&col.id)
    .bind(json!({"groups":[["orchid warranty","classifiedphrase"]],
                     "origin":"generated","sampled_sources":[denied_id],"status":"ready"}))
    .execute(pool)
    .await
    .unwrap();
    let count_terms = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM vocabulary_phrases WHERE tenant_id=$1 AND collection_id=$2",
        )
        .bind(&tenant)
        .bind(&col.id)
        .fetch_one(pool)
    };
    crate::vocabulary_api::Expansion::new("classifiedphrase")
        .rules(&state, &tenant, &col.id)
        .await
        .unwrap();
    assert_eq!(count_terms().await.unwrap(), 2);
    assert_eq!(
        call(
            &router,
            "POST",
            "/v1/source-retention",
            "admin",
            json!({"path":"articles/denied.txt","action":"deny"})
        )
        .await
        .0,
        200
    );

    let run_request = |name: &str| {
        let mut request = native("writer", Value::Null);
        request
            .get_mut()
            .path_parameters
            .insert("name".into(), name.into());
        request
    };
    let assert_denied = |(status, body): (u16, Value)| {
        assert_eq!(status, 410, "{body}");
        assert!(
            body["type"].as_str().unwrap().ends_with("/source-denied"),
            "{body}"
        );
    };
    assert_denied(call(&router, "POST", search_path, "reader", search.clone()).await);
    assert_eq!(
        grpc.search_collection(native("reader", search.clone()))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::FailedPrecondition
    );
    assert_denied(
        call(
            &router,
            "POST",
            "/v1/runbooks/explicit/runs",
            "writer",
            Value::Null,
        )
        .await,
    );
    assert_eq!(
        grpc.run_runbook(run_request("explicit"))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::FailedPrecondition
    );

    let rebuilt = grpc
        .run_runbook(run_request("prefix"))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(rebuilt.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&rebuilt.body).unwrap()["state"],
        "done"
    );
    let (status, rerun) = call(&router, "POST", prefix_run, "writer", Value::Null).await;
    assert_eq!(status, 200, "{rerun}");
    assert_eq!(rerun["state"], "done");
    let current = retrieval
        .active_collection_index(&col.id)
        .await
        .unwrap()
        .unwrap();
    assert_ne!(prior, current);
    assert_eq!(count_terms().await.unwrap(), 0);
    let (status, result) = call(&router, "POST", search_path, "reader", search.clone()).await;
    assert_eq!(status, 200, "{result}");
    assert_eq!(result["hits"].as_array().unwrap().len(), 1);
    assert_eq!(result["hits"][0]["source_path"], "articles/permitted.txt");
    assert!(!result.to_string().contains("classifiedphrase"));
    let vocabulary = crate::vocabulary_api::load(&state, &tenant, &col.id)
        .await
        .unwrap();
    assert!(vocabulary.groups.is_empty());
    assert!(vocabulary.sampled_sources.is_empty());
    let source_path = format!("/v1/sources/{denied_id}");
    assert_denied(call(&router, "GET", &source_path, "reader", Value::Null).await);
    let mut denied_source = native("reader", Value::Null);
    denied_source
        .get_mut()
        .path_parameters
        .insert("source_id".into(), denied_id.into());
    assert_eq!(
        grpc.get_source(denied_source).await.unwrap_err().code(),
        tonic::Code::FailedPrecondition
    );
    let grpc_result = grpc
        .search_collection(native("reader", search.clone()))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(grpc_result.status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&grpc_result.body).unwrap()["hits"],
        result["hits"]
    );
    let mut pin = search;
    pin["index_version"] = json!(prior);
    assert_denied(call(&router, "POST", search_path, "reader", pin.clone()).await);
    assert_eq!(
        grpc.search_collection(native("reader", pin))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::FailedPrecondition
    );

    sqlx::query("INSERT INTO collection_inference_bindings
                    (tenant_id,collection_id,revision,state,provider_config,timeout_ms,prior_index_id,updated_by)
                 VALUES($1,$2,1,'enrolled','fixture',1000,$3,'fixture')")
        .bind(&tenant).bind(&col.id).bind(&prior).execute(pool).await.unwrap();
    let rollback = json!({"expected_revision":1});
    assert_denied(
        call(
            &router,
            "POST",
            "/v1/collections/articles/inference/rollback",
            "admin",
            rollback.clone(),
        )
        .await,
    );
    let mut request = native("admin", rollback);
    request
        .get_mut()
        .path_parameters
        .insert("id".into(), "articles".into());
    assert_eq!(
        grpc.rollback_inference(request).await.unwrap_err().code(),
        tonic::Code::FailedPrecondition
    );
    let activate = json!({"index_version_id":prior,"expected_active":current});
    let activation_path = format!("/v1/collections/{}/activate-index", col.id);
    assert_denied(
        call(
            &router,
            "POST",
            &activation_path,
            "writer",
            activate.clone(),
        )
        .await,
    );
    let mut request = native("writer", activate);
    request
        .get_mut()
        .path_parameters
        .insert("collection_id".into(), col.id.clone());
    assert_eq!(
        grpc.activate_collection_index(request)
            .await
            .unwrap_err()
            .code(),
        tonic::Code::FailedPrecondition
    );
    assert_eq!(
        retrieval
            .active_collection_index(&col.id)
            .await
            .unwrap()
            .as_deref(),
        Some(current.as_str())
    );

    sqlx::query(
        "DELETE FROM collection_inference_bindings WHERE tenant_id=$1 AND collection_id=$2",
    )
    .bind(&tenant)
    .bind(&col.id)
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(
        call(
            &router,
            "POST",
            "/v1/source-retention",
            "admin",
            json!({"path":"articles/permitted.txt","action":"deny"})
        )
        .await
        .0,
        200
    );
    let (status, empty_run) = call(&router, "POST", prefix_run, "writer", Value::Null).await;
    assert_eq!(status, 200, "{empty_run}");
    assert_eq!(empty_run["state"], "done");
    let (status, empty) = call(
        &router,
        "POST",
        search_path,
        "reader",
        json!({"collection":"articles","query":"orchid warranty"}),
    )
    .await;
    assert_eq!(status, 200, "{empty}");
    assert_eq!(empty["hits"], json!([]));
}

#[tokio::test]
async fn retention_authority_sessions_and_provider_effect_denial() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: isolated PostgreSQL required");
        return;
    };
    let tenant = format!("retention-api-{}", uuid::Uuid::new_v4().simple());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        crate::config::AuthMode::Static(vec![
            (
                "admin".into(),
                tenant.clone(),
                crate::config::StaticRole::Mgmt,
            ),
            (
                "reader".into(),
                tenant.clone(),
                crate::config::StaticRole::Ro,
            ),
            (
                "writer".into(),
                tenant.clone(),
                crate::config::StaticRole::Rw,
            ),
            (
                "other".into(),
                format!("other-{tenant}"),
                crate::config::StaticRole::Mgmt,
            ),
        ]),
    )
    .await;
    let router = crate::rest::router(state.clone());
    let native_api = crate::grpc_api::ServerApiSvc::new(state.clone());
    for role in ["reader", "writer"] {
        assert_eq!(
            call(
                &router,
                "POST",
                "/v1/source-retention",
                role,
                json!({"path":"fixture.txt","action":"deny"})
            )
            .await
            .0,
            403
        );
        assert_eq!(
            call(&router, "GET", "/v1/source-retention", role, Value::Null)
                .await
                .0,
            403
        );
        assert_eq!(
            native_api
                .change_source_retention(native(
                    role,
                    json!({"path":"fixture.txt","action":"deny"})
                ))
                .await
                .unwrap_err()
                .code(),
            tonic::Code::PermissionDenied
        );
    }
    assert_eq!(
        call(&router, "GET", "/v1/source-retention", "other", Value::Null)
            .await
            .1["records"],
        json!([])
    );
    for path in ["../outside", "evidence/fixture", &"x".repeat(1025)] {
        assert_eq!(
            call(
                &router,
                "POST",
                "/v1/source-retention",
                "admin",
                json!({"path":path,"action":"deny"})
            )
            .await
            .0,
            400
        );
    }
    assert_eq!(
        call(
            &router,
            "POST",
            "/v1/source-retention",
            "admin",
            json!({"path":"x".repeat(1024),"action":"hold"})
        )
        .await
        .0,
        200
    );
    assert_eq!(
        call(
            &router,
            "POST",
            "/v1/source-retention",
            "admin",
            json!({"path":"fictional.txt","action":"restore"})
        )
        .await
        .0,
        400
    );
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let col = retrieval
        .ensure_collection("articles", "article@1", 0, &[], None)
        .await
        .unwrap();
    let (source, _, _) = retrieval
        .put_source(
            "",
            "text/plain",
            "fictional.txt",
            Some("article@1"),
            b"Fictional orchid evidence.",
        )
        .await
        .unwrap();
    retrieval.bind_source(&col.id, &source, None).await.unwrap();
    retrieval
        .build_collection_index(&col.id, 400, 1, true)
        .await
        .unwrap();
    // A non-PG original cannot be advertised as erased by the PG-only cleaner.
    assert_eq!(
        call(
            &router,
            "POST",
            "/v1/source-retention",
            "admin",
            json!({"path":"fictional.txt","action":"deny-and-erase-pg-original"})
        )
        .await
        .0,
        400
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let observed = calls.clone();
    let app=axum::Router::new().route("/api/chat",axum::routing::post(move || { observed.fetch_add(1,Ordering::SeqCst); async {Json(json!({"message":{"content":"fictional reply"},"done":true,"done_reason":"stop","prompt_eval_count":2,"eval_count":2}))} }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let provider = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    state.providers.apply(&state,&tenant,&format!("apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: fixture}}\nspec:\n  provider: ollama\n  endpoint: {endpoint}\n  models: {{fast: fixture, capable: fixture}}\n")).await.unwrap();
    let yaml="apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: {name: retention, version: 1}\nspec:\n  collections: [{name: articles, shape: article@1}]\n  models:\n    tasks:\n      completion: {provider: fixture, tier: fast}\n  completion: {promptTemplate: '{query} {context}', maxTokens: 64}\n  steps: [{buildIndex: {}}]\n";
    sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) VALUES($1,'retention@1',$2)")
        .bind(&tenant)
        .bind(yaml)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
    let access = munarium_access::AccessCtx::unrestricted("fixture-user", &tenant);
    let session = crate::sessions_api::op_create_session(&state, &access, "retention")
        .await
        .unwrap();
    let request =
        || serde_json::from_value(json!({"query":"orchid evidence","complete":true})).unwrap();
    let before =
        crate::sessions_api::op_turn(&state, &access, &session.session_id, request(), None)
            .await
            .unwrap()
            .0;
    assert!(!before.hits.is_empty());
    assert!(calls.load(Ordering::SeqCst) > 0);
    calls.store(0, Ordering::SeqCst);
    let changed = native_api
        .change_source_retention(native(
            "admin",
            json!({"path":"fictional.txt","action":"deny"}),
        ))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        serde_json::from_slice::<Value>(&changed.body).unwrap()["denied"],
        true
    );
    assert!(
        crate::sessions_api::op_turn(&state, &access, &session.session_id, request(), None)
            .await
            .unwrap_err()
            .to_string()
            .contains("source-denied")
    );
    assert_eq!(
        call(
            &router,
            "GET",
            &format!("/v1/sessions/{}", session.session_id),
            "reader",
            Value::Null
        )
        .await
        .0,
        410
    );
    let typed = crate::grpc_platform::SessionSvc {
        state: state.clone(),
    };
    let mut req = tonic::Request::new(pb::GetSessionRequest {
        session_id: session.session_id.clone(),
    });
    req.metadata_mut()
        .insert("authorization", "Bearer reader".parse().unwrap());
    assert_eq!(
        typed.get_session(req).await.unwrap_err().code(),
        tonic::Code::FailedPrecondition
    );
    assert!(crate::vocabulary_api::load(&state, &tenant, &col.id)
        .await
        .is_err());
    assert_eq!(
        calls.load(Ordering::SeqCst),
        0,
        "denial precedes provider submission, including a retained session"
    );
    assert!(
        !crate::sessions_api::op_get_session(&state, &tenant, &session.session_id)
            .await
            .unwrap()
            .turns
            .is_empty(),
        "trusted audit history remains retained"
    );
    let listed = native_api
        .list_source_retention(native("admin", Value::Null))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        serde_json::from_slice::<Value>(&listed.body).unwrap()["records"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    provider.abort();
}
