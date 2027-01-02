// SPDX-License-Identifier: Apache-2.0
//! ClearView R1-T1 at the Server boundary: opt-in search-execution disclosure
//! on REST (collection and legacy shape paths) and typed gRPC, with the v1.4
//! response bytes unchanged on omission. The PostgreSQL/Datastore engine
//! comparison is `munarium-retrieval`'s `mirror_integration` test.
use super::*;
use crate::config::AuthMode;
use axum::body::{to_bytes, Body};
use munarium_proto::mmp::v1 as pb;
use pb::retrieval_service_server::RetrievalService;
use serde_json::{json, Value};
use tower::ServiceExt;

const TOKEN: &str = "r1-reader";

async fn post(router: &Router, body: Value) -> (u16, Vec<u8>) {
    post_to(router, "/v1/search", body).await
}

async fn post_to(router: &Router, uri: &str, body: Value) -> (u16, Vec<u8>) {
    let response = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(uri)
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("x-munarium-uid", "r1-user")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    (
        status,
        to_bytes(response.into_body(), 10_000_000)
            .await
            .unwrap()
            .to_vec(),
    )
}

fn expected_pg(limit: u64) -> Value {
    json!({
        "version": 1,
        "engine": "postgresql",
        "lexical_domain": munarium_retrieval::merge::PG_LEXICAL_DOMAIN,
        "legs": [
            {"leg": "lexical", "candidate_limit": limit, "fetched": null, "exhausted": null},
            {"leg": "vector", "candidate_limit": limit, "fetched": null, "exhausted": null}
        ]
    })
}

#[tokio::test]
async fn search_execution_is_disclosed_only_on_request() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("ClearView R1 PostgreSQL tests NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
        return;
    };
    let tenant = format!("r1-{}", uuid::Uuid::new_v4().simple());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        AuthMode::Static(vec![(
            TOKEN.into(),
            tenant.clone(),
            crate::config::StaticRole::Rw,
        )]),
    )
    .await;
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let collection = retrieval
        .ensure_collection("alpha", "article@1", 0, &[], None)
        .await
        .unwrap();
    for (name, text) in [
        ("alpha.txt", &b"Fictional orchid nebula evidence."[..]),
        ("beta.txt", &b"A fictional survey of the nebula."[..]),
    ] {
        let (source, _, _) = retrieval
            .put_source("", "text/plain", name, Some("article@1"), text)
            .await
            .unwrap();
        retrieval
            .bind_source(&collection.id, &source, None)
            .await
            .unwrap();
    }
    retrieval
        .build_collection_index(&collection.id, 400, 1, true)
        .await
        .unwrap();
    retrieval
        .build_index("article@1", 400, 1, true)
        .await
        .unwrap();
    let router = router(state.clone());
    // Shape builds and GetIndexVersion share a shape with a collection but
    // expose only the legacy manifest, including in the full-body audit.
    let response = router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/v1/indexes/article@1/build")
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("x-munarium-uid", "r1-builder")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 1_000_000).await.unwrap()).unwrap();
    assert!(body["manifest"].is_object());
    assert!(!body.to_string().contains("filter_sources"));
    let mut get = tonic::Request::new(pb::GetIndexVersionRequest {
        shape_ref: "article@1".into(),
    });
    get.metadata_mut()
        .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    let version = crate::grpc_data::RetrievalSvc {
        state: state.clone(),
    }
    .get_index_version(get)
    .await
    .unwrap()
    .into_inner();
    assert_eq!(version.index_version, body["index_version"]);
    assert_eq!(
        serde_json::from_str::<Value>(&version.manifest_json).unwrap(),
        body["manifest"]
    );
    let filter = crate::reports_api::AuditFilter {
        uid: Some("r1-builder".into()),
        bodies: true,
        ..Default::default()
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let audit = crate::reports_api::op_audit(&state, &tenant, &filter)
                .await
                .unwrap();
            if let Some(entry) = audit.entries.first() {
                assert_eq!(entry.response.as_ref(), Some(&body));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let default_pool = munarium_core::retrieval::SearchParams::default().candidate_n as u64;

    for base in [
        json!({"query": "orchid nebula", "filter": {"collections": ["alpha"]}}),
        json!({"query": "orchid nebula", "shape_ref": "article@1"}),
    ] {
        let (status, legacy) = post(&router, base.clone()).await;
        assert_eq!(status, 200);
        let legacy_value: Value = serde_json::from_slice(&legacy).unwrap();
        assert!(legacy_value.get("execution").is_none());
        assert!(!legacy_value["hits"].as_array().unwrap().is_empty());

        let mut off = base.clone();
        off["disclose_execution"] = json!(false);
        assert_eq!(
            post(&router, off).await.1,
            legacy,
            "false is the v1.4 response, byte for byte"
        );

        let mut on = base.clone();
        on["disclose_execution"] = json!(true);
        let (status, disclosed) = post(&router, on).await;
        assert_eq!(status, 200);
        let disclosed: dto::DisclosedSearchResponse = serde_json::from_slice(&disclosed).unwrap();
        // The hits and envelope are the same search; only `execution` is new.
        assert_eq!(serde_json::to_vec(&disclosed.result).unwrap(), legacy);
        assert_eq!(
            serde_json::to_value(disclosed.execution.unwrap()).unwrap(),
            expected_pg(if base.get("filter").is_some() {
                default_pool
            } else {
                munarium_retrieval::LEGACY_CANDIDATE_N as u64
            }),
            "PostgreSQL does not measure fetch counts or exhaustion: unknown, not zero"
        );
    }

    // `/v1.2/search` adds the same member on the same request.
    {
        let base = json!({"query": "orchid nebula", "collection": "alpha"});
        let (status, plain) = post_to(&router, "/v1.2/search", base.clone()).await;
        assert_eq!(status, 200);
        let mut expected: Value = serde_json::from_slice(&plain).unwrap();
        assert!(expected.get("execution").is_none());
        assert!(!expected["hits"].as_array().unwrap().is_empty());
        let mut on = base;
        on["disclose_execution"] = json!(true);
        let (status, disclosed) = post_to(&router, "/v1.2/search", on).await;
        assert_eq!(status, 200);
        expected["execution"] = expected_pg(default_pool);
        assert_eq!(
            serde_json::from_slice::<Value>(&disclosed).unwrap(),
            expected
        );
    }

    // The native bridge carries the same JSON, byte for byte, both ways.
    {
        use pb::server_api_service_server::ServerApiService;
        let native = crate::grpc_api::ServerApiSvc::new(state.clone());
        for body in [
            json!({"query": "orchid nebula", "shape_ref": "article@1"}),
            json!({"query": "orchid nebula", "shape_ref": "article@1", "disclose_execution": true}),
        ] {
            let mut request = tonic::Request::new(pb::ServerApiRequest {
                body: serde_json::to_vec(&body).unwrap(),
                ..Default::default()
            });
            request
                .metadata_mut()
                .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
            let bridged = native.hybrid_search(request).await.unwrap().into_inner();
            assert_eq!(bridged.body, post(&router, body).await.1);
        }
    }

    // Unknown stays unknown on an empty result, too.
    let (_, empty) = post(
        &router,
        json!({"query": "orchid", "shape_ref": "article@1", "top_k": 1, "index_version": "missing", "disclose_execution": true}),
    )
    .await;
    let empty: Value = serde_json::from_slice(&empty).unwrap();
    assert!(empty["type"].as_str().unwrap().ends_with("/not-found"));

    // Typed gRPC: a fresh message tag, present only when requested.
    let svc = crate::grpc_data::RetrievalSvc {
        state: state.clone(),
    };
    let call = |disclose: bool| {
        let mut request = tonic::Request::new(pb::HybridSearchRequest {
            query: "orchid nebula".into(),
            shape_ref: "article@1".into(),
            disclose_execution: disclose,
            ..Default::default()
        });
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        request
    };
    let legacy = svc.hybrid_search(call(false)).await.unwrap().into_inner();
    assert!(legacy.execution.is_none());
    let disclosed = svc.hybrid_search(call(true)).await.unwrap().into_inner();
    assert_eq!(disclosed.hits, legacy.hits);
    let execution = disclosed.execution.expect("requested execution");
    assert_eq!(
        (
            execution.version,
            execution.engine.as_str(),
            execution.lexical_domain.as_str()
        ),
        (
            1,
            "postgresql",
            munarium_retrieval::merge::PG_LEXICAL_DOMAIN
        )
    );
    assert_eq!(
        execution
            .legs
            .iter()
            .map(|l| (l.leg.as_str(), l.candidate_limit, l.fetched, l.exhausted))
            .collect::<Vec<_>>(),
        vec![
            ("lexical", Some(50), None, None),
            ("vector", Some(50), None, None)
        ]
    );
    // An older typed client's request (no field 6) decodes as `false`.
    use prost::Message;
    let old = pb::HybridSearchRequest {
        query: "q".into(),
        shape_ref: "article@1".into(),
        ..Default::default()
    }
    .encode_to_vec();
    assert!(
        !pb::HybridSearchRequest::decode(&old[..])
            .unwrap()
            .disclose_execution
    );
}

#[test]
fn the_disclosure_wrapper_adds_no_bytes_when_absent() {
    let result = dto::SearchResponse {
        hits: Vec::new(),
        envelope: dto::ProvenanceEnvelopeDto {
            chunk_ids: Vec::new(),
            source_ids: Vec::new(),
            source_paths: Vec::new(),
            source_content_hashes: Vec::new(),
            index_version: "idx-fixture".into(),
            event_watermark: 7,
            provider_fingerprint: None,
        },
    };
    let wrapped = dto::DisclosedSearchResponse {
        filter: None,
        documents_without_metadata_left_out: None,
        result: result.clone(),
        execution: None,
    };
    assert_eq!(
        serde_json::to_vec(&wrapped).unwrap(),
        serde_json::to_vec(&result).unwrap()
    );
    let request: dto::SearchRequest = serde_json::from_value(json!({"query": "q"})).unwrap();
    assert!(request.disclose_execution.is_none());
    assert!(serde_json::to_value(&request)
        .unwrap()
        .get("disclose_execution")
        .is_none());
}

#[tokio::test]
async fn metadata_filter_precedes_limits_and_preserves_version() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let tenant = format!("filter-{}", uuid::Uuid::new_v4().simple());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        AuthMode::Static(vec![(
            TOKEN.into(),
            tenant.clone(),
            crate::config::StaticRole::Rw,
        )]),
    )
    .await;
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let col = retrieval
        .ensure_collection("alpha", "article@1", 0, &[], None)
        .await
        .unwrap();
    let target = "notes/é/%_report.md";
    for i in 0..55 {
        let (path, media, text) = if i == 0 {
            (target.to_owned(), "text/markdown", "galaxy")
        } else {
            (format!("é/xy{i}.txt"), "text/plain", "orchid nebula")
        };
        let (source, _, _) = retrieval
            .put_source("", media, &path, Some("article@1"), text.as_bytes())
            .await
            .unwrap();
        retrieval.bind_source(&col.id, &source, None).await.unwrap();
    }
    let pin = retrieval
        .build_collection_index(&col.id, 400, 1, true)
        .await
        .unwrap()
        .id;
    let history = crate::collections_api::op_collection_indexes(&state, &tenant, &col.id, None)
        .await
        .unwrap();
    assert_eq!(history[0].id, pin);
    assert!(history[0].manifest.get("filter_sources").is_none());
    assert!(!history[0].manifest.to_string().contains(target));
    let router = router(state.clone());
    let query = |filter: Value| json!({"query":"orchid nebula","filter":filter,"index_version":pin,"top_k":1});
    let (_, raw) = post(&router, query(json!({"collections":["alpha"]}))).await;
    assert_ne!(
        serde_json::from_slice::<Value>(&raw).unwrap()["hits"][0]["source_path"],
        target
    );
    retrieval
        .put_source("", "text/plain", target, Some("article@1"), b"changed")
        .await
        .unwrap();
    let svc = crate::grpc_data::RetrievalSvc {
        state: state.clone(),
    };
    let mut old = tonic::Request::new(pb::HybridSearchRequest {
        query: "orchid nebula".into(),
        filter_json: json!({"collections":["alpha"]}).to_string(),
        ..Default::default()
    });
    old.metadata_mut()
        .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
    let status = svc.hybrid_search(old).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::InvalidArgument);
    assert!(status
        .message()
        .contains("search filter is REST-only today"));
    for filter in [
        json!({"collections":["alpha"],"source_path_prefixes":["notes/"]}),
        json!({"collections":["alpha"],"source_path_prefixes":["notes/é/%_"]}),
        json!({"collections":["alpha"],"media_types":["text/markdown"]}),
        json!({"collections":["alpha"],"source_path_prefixes":["missing","notes/é/%_"],"media_types":["image/png","text/markdown"]}),
    ] {
        let (status, raw) = post(&router, query(filter.clone())).await;
        let out: Value = serde_json::from_slice(&raw).unwrap();
        assert_eq!(status, 200, "{out}");
        assert_eq!(out["filter"], filter);
        assert_eq!(out["documents_without_metadata_left_out"], true);
        assert_eq!(out["hits"][0]["source_path"], target);
        let mut request = tonic::Request::new(pb::HybridSearchRequest {
            query: "orchid nebula".into(),
            top_k: 1,
            index_version: pin.clone(),
            filter_json: filter.to_string(),
            ..Default::default()
        });
        request
            .metadata_mut()
            .insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        let grpc = svc.hybrid_search(request).await.unwrap().into_inner();
        assert_eq!(grpc.hits[0].source_path, target);
        assert!(grpc.documents_without_metadata_left_out);
        assert_eq!(
            serde_json::from_str::<Value>(&grpc.filter_json).unwrap(),
            filter
        );
    }
    let (status,raw) = post(&router,query(json!({"collections":["alpha"],"source_path_prefixes":["notes/é/%_"],"media_types":["text/plain"]}))).await;
    assert_eq!(status, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&raw).unwrap()["hits"],
        json!([])
    );
    let pool = state.pg_pool().unwrap();
    let other = state.retrieval_for(&format!("{tenant}-other")).unwrap();
    let foreign = other
        .ensure_collection("foreign", "article@1", 0, &[], None)
        .await
        .unwrap();
    let (source, _, _) = other
        .put_source("", "text/plain", target, None, b"foreign document")
        .await
        .unwrap();
    other.bind_source(&foreign.id, &source, None).await.unwrap();
    other
        .build_collection_index(&foreign.id, 400, 1, true)
        .await
        .unwrap();
    let (code,raw)=post(&router,json!({"query":"orchid","filter":{"collections":[foreign.id],"source_path_prefixes":["notes/"]}})).await;
    assert_eq!(code, 404);
    assert!(!String::from_utf8(raw).unwrap().contains("foreign document"));
    // Model a retained, pre-snapshot version in this isolated fixture.
    sqlx::query(
        "WITH removed AS (DELETE FROM index_filter_sources WHERE tenant_id=$1 AND index_version_id=$2) UPDATE index_versions SET filter_sources_sha256=NULL WHERE tenant_id=$1 AND id=$2",
    )
    .bind(&tenant)
    .bind(&pin)
    .execute(pool)
    .await
    .unwrap();
    let prefix = query(json!({"collections":["alpha"],"source_path_prefixes":["notes/"]}));
    let (code, raw) = post(&router, prefix.clone()).await;
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&raw).unwrap()["hits"][0]["source_path"],
        target
    );
    let (code, raw) = post(
        &router,
        query(json!({"collections":["alpha"],"media_types":["text/plain"]})),
    )
    .await;
    assert_eq!(code, 400);
    assert!(String::from_utf8(raw).unwrap().contains("media type"));
    sqlx::query("DELETE FROM chunk_provenance WHERE tenant_id=$1 AND index_version_id=$2 AND source_path=$3")
        .bind(&tenant).bind(&pin).bind(target).execute(pool).await.unwrap();
    let (code, raw) = post(&router, prefix.clone()).await;
    assert_eq!(code, 200);
    assert_eq!(
        serde_json::from_slice::<Value>(&raw).unwrap()["hits"],
        json!([])
    );
    sqlx::query("DELETE FROM chunk_provenance WHERE tenant_id=$1 AND index_version_id=$2")
        .bind(&tenant)
        .bind(&pin)
        .execute(pool)
        .await
        .unwrap();
    let (code, raw) = post(&router, prefix).await;
    assert_eq!(code, 400);
    assert!(String::from_utf8(raw).unwrap().contains(&pin));
    assert_eq!(
        post(&router, query(json!({"collections":["alpha"]})))
            .await
            .0,
        200
    );
}

#[tokio::test]
async fn metadata_filter_unknown_member_is_refused() {
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        None,
        AuthMode::Static(vec![(
            TOKEN.into(),
            "filter-test".into(),
            crate::config::StaticRole::Rw,
        )]),
    )
    .await;
    let (status, raw) = post(
        &router(state),
        json!({"query":"orchid","filter":{"collections":["alpha"],"not_a_filter":["x"]}}),
    )
    .await;
    assert_eq!(status, 400);
    assert!(String::from_utf8(raw).unwrap().contains("not_a_filter"));
}
