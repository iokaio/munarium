// SPDX-License-Identifier: Apache-2.0
//! A stated document date, from every upload form to the filtered answer.
use crate::{
    config::{AuthMode, StaticRole},
    state::AppState,
};
use axum::{
    body::{to_bytes, Body},
    Router,
};
use base64::Engine as _;
use serde_json::{json, Value};
use sha2::Digest as _;
use std::sync::Arc;
use tower::ServiceExt;

const TOKEN: &str = "dates-rw";

struct Api {
    router: Router,
    state: Arc<AppState>,
    tenant: String,
}

impl Api {
    async fn new(url: Option<String>) -> Self {
        let tenant = format!("dates-{}", uuid::Uuid::new_v4().simple());
        let state = crate::providers_api::usage_tests::test_state_with_auth(
            url,
            AuthMode::Static(vec![(TOKEN.into(), tenant.clone(), StaticRole::Rw)]),
        )
        .await;
        Self {
            router: crate::rest::router(state.clone()),
            state,
            tenant,
        }
    }

    async fn send(&self, request: axum::http::request::Builder, body: Body) -> (u16, Value) {
        let response = self
            .router
            .clone()
            .oneshot(
                request
                    .header("authorization", format!("Bearer {TOKEN}"))
                    .header("x-munarium-uid", "dates-user")
                    .body(body)
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 10_000_000).await.unwrap();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
        )
    }

    async fn post(&self, path: &str, body: Value) -> (u16, Value) {
        let request = axum::http::Request::post(path).header("content-type", "application/json");
        self.send(request, Body::from(body.to_string())).await
    }

    async fn get(&self, path: &str) -> (u16, Value) {
        self.send(axum::http::Request::get(path), Body::empty())
            .await
    }

    async fn put(&self, path: &str, date: Option<&str>, text: &str) -> (u16, Value) {
        let mut request = axum::http::Request::put("/v1/sources")
            .header("content-type", "text/plain")
            .header("x-filename", path);
        if let Some(date) = date {
            request = request.header("x-document-date", date);
        }
        self.send(request, Body::from(text.to_owned())).await
    }

    /// Paths found by a search for the word that every fixture contains.
    async fn found(&self, collection: &str, pin: &str, date: Value) -> Vec<String> {
        let filter = json!({"collections":[collection],"document_date":date});
        let (status, page) = self
            .post(
                "/v1/search",
                json!({"query":"orchid","filter":filter,"index_version":pin,"top_k":20}),
            )
            .await;
        assert_eq!(status, 200, "{page}");
        assert_eq!(page["filter"], filter);
        assert_eq!(page["documents_without_metadata_left_out"], true);
        let mut paths: Vec<_> = page["hits"]
            .as_array()
            .unwrap()
            .iter()
            .map(|h| h["source_path"].as_str().unwrap().to_owned())
            .collect();
        paths.sort();
        paths.dedup();
        paths
    }

    async fn build(&self, collection: &str) -> String {
        self.state
            .retrieval_for(&self.tenant)
            .unwrap()
            .build_collection_index(collection, 400, 1, true)
            .await
            .unwrap()
            .id
    }
}

fn file(path: &str, date: Option<&str>, text: &str) -> Value {
    let mut value = json!({
        "filename": path, "media_type": "text/plain",
        "content_base64": base64::engine::general_purpose::STANDARD.encode(text),
    });
    if let Some(date) = date {
        value["document_date"] = json!(date);
    }
    value
}

fn entry(path: &str, date: Option<&str>, text: &str) -> Value {
    let mut value = json!({
        "filename": path, "media_type": "text/plain", "bytes_len": text.len(),
        "sha256": hex::encode(sha2::Sha256::digest(text)),
    });
    if let Some(date) = date {
        value["document_date"] = json!(date);
    }
    value
}

#[tokio::test]
async fn a_malformed_range_is_refused_with_its_reason() {
    let api = Api::new(None).await;
    for (range, reason) in [
        (json!({}), "from"),
        (json!(["2026-01-01"]), "document_date"),
        (json!({"from":"2026-1-1"}), "YYYY-MM-DD"),
        (json!({"from":"2026-02-29"}), "YYYY-MM-DD"),
        (json!({"from":"2026-01-01T00:00:00Z"}), "YYYY-MM-DD"),
        (json!({"from":"0000-01-01"}), "YYYY-MM-DD"),
        (json!({"from":20260101}), "YYYY-MM-DD"),
        (json!({"from":"2026-01-02","to":"2026-01-01"}), "after"),
        (json!({"from":"2026-01-02","until":"2026-01-03"}), "until"),
    ] {
        let (status, problem) = api
            .post(
                "/v1/search",
                json!({"query":"orchid","filter":{"collections":["letters"],"document_date":range}}),
            )
            .await;
        assert_eq!(status, 400, "{range}: {problem}");
        assert!(
            problem["detail"].as_str().unwrap().contains(reason),
            "{range}: {problem}"
        );
    }
}

#[tokio::test]
async fn every_upload_form_keeps_the_stated_date_and_an_inclusive_range_finds_it() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("document date PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
        return;
    };
    let api = Api::new(Some(url)).await;
    let retrieval = api.state.retrieval_for(&api.tenant).unwrap();
    let collection = retrieval
        .ensure_collection("letters", "article@1", 0, &[], None)
        .await
        .unwrap()
        .id;

    // Nothing of a refused upload is kept.
    for wrong in ["2026-02-30", "01/02/2026", "2026-01-01 ", "", "+2026-01-01"] {
        let (status, problem) = api.put("refused.txt", Some(wrong), "orchid").await;
        assert_eq!(status, 400, "{wrong:?}: {problem}");
        let (status, problem) = api
            .post(
                "/v1/ingest",
                file("refused-json.txt", Some(wrong), "orchid"),
            )
            .await;
        assert_eq!(status, 400, "{wrong:?}: {problem}");
        for path in ["refused.txt", "refused-json.txt"] {
            let id = munarium_core::sources::source_id(&api.tenant, path);
            assert_eq!(api.get(&format!("/v1/sources/{id}")).await.0, 404);
        }
    }

    let (status, put) = api
        .put("put.txt", Some("2026-01-01"), "orchid letter one")
        .await;
    assert_eq!(status, 200, "{put}");
    assert_eq!(put["document_date"], "2026-01-01");
    let (status, single) = api
        .post(
            "/v1/ingest",
            file("single.txt", Some("2026-02-15"), "orchid letter two"),
        )
        .await;
    assert_eq!(status, 200, "{single}");
    assert_eq!(single["document_date"], "2026-02-15");
    let (status, batch) = api
        .post(
            "/v1/ingest/batch",
            json!({"files":[
                file("batch.txt", Some("2026-03-31"), "orchid letter three"),
                file("undated.txt", None, "orchid letter four"),
                file("wrong.txt", Some("2026-04-31"), "orchid letter five"),
            ]}),
        )
        .await;
    assert_eq!(status, 200, "{batch}");
    assert_eq!(batch["results"][0]["document_date"], "2026-03-31");
    assert!(batch["results"][1].get("document_date").is_none());
    assert!(batch["results"][2]["error"]
        .as_str()
        .unwrap()
        .contains("YYYY-MM-DD"));

    // Both bulk manifests carry the date, and a chunk has to agree with it.
    let text = "orchid letter six";
    for (path, multipart) in [("bulk.txt", false), ("parts.txt", true)] {
        let listed = entry(path, Some("2026-05-10"), text);
        let id = if multipart {
            let (_, open) = api
                .post("/v1/ingest/bulk/manifest", json!({"total":1}))
                .await;
            let id = open["bulk_id"].as_str().unwrap().to_owned();
            for _ in 0..2 {
                let (status, part) = api
                    .post(
                        &format!("/v1/ingest/bulk/{id}/parts"),
                        json!({"part":1,"files":[listed]}),
                    )
                    .await;
                assert_eq!(status, 200, "{part}");
            }
            let (status, changed) = api
                .post(
                    &format!("/v1/ingest/bulk/{id}/parts"),
                    json!({"part":1,"files":[entry(path, Some("2026-05-11"), text)]}),
                )
                .await;
            assert_eq!(status, 400, "{changed}");
            api.post(&format!("/v1/ingest/bulk/{id}/seal"), json!({}))
                .await;
            id
        } else {
            let (status, open) = api.post("/v1/ingest/bulk", json!({"files":[listed]})).await;
            assert_eq!(status, 200, "{open}");
            assert_eq!(open["needed"], json!([path]));
            open["bulk_id"].as_str().unwrap().to_owned()
        };
        let chunk = format!("/v1/ingest/bulk/{id}/chunk");
        let (_, other) = api
            .post(&chunk, json!({"files":[file(path, None, text)]}))
            .await;
        assert!(
            other["results"][0]["error"]
                .as_str()
                .unwrap()
                .contains("document_date"),
            "{other}"
        );
        let (_, sent) = api
            .post(
                &chunk,
                json!({"files":[file(path, Some("2026-05-10"), text)]}),
            )
            .await;
        assert_eq!(sent["results"][0]["document_date"], "2026-05-10", "{sent}");
        let (_, done) = api
            .post(&format!("/v1/ingest/bulk/{id}/complete"), json!({}))
            .await;
        assert_eq!(done["status"], "completed", "{done}");
    }

    for path in [
        "put.txt",
        "single.txt",
        "batch.txt",
        "undated.txt",
        "bulk.txt",
        "parts.txt",
    ] {
        let id = munarium_core::sources::source_id(&api.tenant, path);
        retrieval.bind_source(&collection, &id, None).await.unwrap();
        let (_, info) = api.get(&format!("/v1/sources/{id}")).await;
        assert_eq!(info.get("document_date").is_none(), path == "undated.txt");
    }
    let pin = api.build(&collection).await;
    for (range, expected) in [
        (
            json!({"from":"2026-01-01","to":"2026-03-31"}),
            vec!["batch.txt", "put.txt", "single.txt"],
        ),
        (
            json!({"from":"2026-01-02","to":"2026-03-30"}),
            vec!["single.txt"],
        ),
        (
            json!({"from":"2026-03-31"}),
            vec!["batch.txt", "bulk.txt", "parts.txt"],
        ),
        (json!({"to":"2026-01-01"}), vec!["put.txt"]),
        (
            json!({"from":"2026-02-15","to":"2026-02-15"}),
            vec!["single.txt"],
        ),
        (json!({"from":"2030-01-01"}), vec![]),
        (
            json!({"from":"0001-01-01","to":"9999-12-31"}),
            vec![
                "batch.txt",
                "bulk.txt",
                "parts.txt",
                "put.txt",
                "single.txt",
            ],
        ),
    ] {
        assert_eq!(
            api.found("letters", &pin, range.clone()).await,
            expected,
            "{range}"
        );
    }

    // The same bytes with another date are a change, not a replay.
    assert_eq!(
        api.put("put.txt", Some("2026-01-01"), "orchid letter one")
            .await
            .1["already_existed"],
        true
    );
    let (_, open) = api
        .post(
            "/v1/ingest/bulk",
            json!({"files":[
                entry("put.txt", Some("2027-01-01"), "orchid letter one"),
                entry("single.txt", None, "orchid letter two"),
                entry("batch.txt", Some("2026-03-31"), "orchid letter three"),
            ]}),
        )
        .await;
    assert_eq!(open["needed"], json!(["put.txt", "single.txt"]), "{open}");
    assert_eq!(open["already_present"], 1);
    let (_, moved) = api
        .put("put.txt", Some("2027-01-01"), "orchid letter one")
        .await;
    assert_eq!(moved["already_existed"], false);
    // The old version keeps its date. The next build makes a new version.
    let january = json!({"from":"2026-01-01","to":"2026-01-31"});
    assert_eq!(
        api.found("letters", &pin, january.clone()).await,
        ["put.txt"]
    );
    let next = api.build(&collection).await;
    assert_ne!(next, pin);
    assert!(api.found("letters", &next, january).await.is_empty());
    assert_eq!(
        api.found("letters", &next, json!({"from":"2027-01-01"}))
            .await,
        ["put.txt"]
    );
    // An upload states all metadata of its path, so no date removes it. The
    // answer says that it is gone, also to a loader that knows no dates.
    assert!(moved.get("document_date_removed").is_none());
    let (_, undated) = api.put("put.txt", None, "orchid letter one").await;
    assert!(undated.get("document_date").is_none());
    assert_eq!(undated["document_date_removed"], true);
    assert_eq!(undated["already_existed"], false);
    let (_, file_plane) = api
        .post("/v1/ingest", file("single.txt", None, "other words"))
        .await;
    assert_eq!(file_plane["document_date_removed"], true, "{file_plane}");
    let (_, again) = api.put("put.txt", None, "orchid letter one").await;
    assert!(again.get("document_date_removed").is_none());
    assert_eq!(again["already_existed"], true);
    let last = api.build(&collection).await;
    assert_ne!(last, next);
    assert!(api
        .found("letters", &last, json!({"from":"2027-01-01"}))
        .await
        .is_empty());
    assert_eq!(
        api.found("letters", &next, json!({"from":"2027-01-01"}))
            .await,
        ["put.txt"]
    );
}

#[tokio::test]
async fn a_version_built_without_dates_refuses_the_range_until_it_is_built_again() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("document date upgrade test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
        return;
    };
    let api = Api::new(Some(url)).await;
    let retrieval = api.state.retrieval_for(&api.tenant).unwrap();
    let collection = retrieval
        .ensure_collection("letters", "article@1", 0, &[], None)
        .await
        .unwrap()
        .id;
    let text = "orchid letter one";
    let (_, put) = api.put("one.txt", None, text).await;
    retrieval
        .bind_source(&collection, put["source_id"].as_str().unwrap(), None)
        .await
        .unwrap();
    // What a server without this feature leaves behind: a version with path
    // and media type, without dates and without the mark.
    let old = api.build(&collection).await;
    sqlx::query("UPDATE index_versions SET filter_dates_recorded=false WHERE id=$1")
        .bind(&old)
        .execute(crate::runbooks_api::pool(&api.state).unwrap())
        .await
        .unwrap();
    let range = json!({"from":"2026-03-31","to":"2026-03-31"});
    let refused = || async {
        let (status, problem) = api
            .post(
                "/v1/search",
                json!({"query":"orchid","index_version":old,
                    "filter":{"collections":["letters"],"document_date":range}}),
            )
            .await;
        assert_eq!(status, 400, "{problem}");
        let detail = problem["detail"].as_str().unwrap();
        assert!(
            detail.contains("document date") && detail.contains("again"),
            "{detail}"
        );
    };
    api.put("one.txt", Some("2026-03-31"), text).await;
    refused().await;
    let new = api.build(&collection).await;
    assert_ne!(new, old);
    assert_eq!(api.found("letters", &new, range.clone()).await, ["one.txt"]);
    // The new build did not write today's date into the old version.
    refused().await;

    // Without a date in the collection the same version only gets the mark.
    api.put("one.txt", None, text).await;
    assert_eq!(api.build(&collection).await, old);
    assert!(api.found("letters", &old, range.clone()).await.is_empty());
}

#[tokio::test]
async fn grpc_uploads_and_searches_carry_the_document_date() {
    use crate::pb::{
        self, ingest_service_server::IngestService as _,
        retrieval_service_server::RetrievalService as _,
        server_api_service_server::ServerApiService as _,
    };
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("document date gRPC test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
        return;
    };
    let api = Api::new(Some(url)).await;
    fn request<T>(message: T) -> tonic::Request<T> {
        let mut request = tonic::Request::new(message);
        let meta = request.metadata_mut();
        meta.insert("authorization", format!("Bearer {TOKEN}").parse().unwrap());
        meta.insert("munarium-uid", "dates-user".parse().unwrap());
        request
    }
    let retrieval = api.state.retrieval_for(&api.tenant).unwrap();
    let collection = retrieval
        .ensure_collection("letters", "article@1", 0, &[], None)
        .await
        .unwrap()
        .id;
    let ingest = crate::grpc_data::IngestSvc {
        state: api.state.clone(),
    };
    let file = |path: &str, date: &str| pb::IngestFile {
        filename: path.into(),
        media_type: "text/plain".into(),
        content: path.as_bytes().to_vec(),
        document_date: date.into(),
        collections: vec!["letters".into()],
        ..Default::default()
    };
    let send = |files| ingest.ingest_files(request(pb::IngestFilesRequest { files }));
    let results = send(vec![
        file("orchid one", "2026-03-31"),
        file("orchid two", ""),
        file("orchid three", "31.03.2026"),
    ])
    .await
    .unwrap()
    .into_inner()
    .results;
    assert_eq!(results[0].document_date, "2026-03-31");
    assert_eq!(results[1].document_date, "");
    assert!(results[2].error.contains("YYYY-MM-DD"));
    let gone = send(vec![file("orchid one", "")])
        .await
        .unwrap()
        .into_inner();
    assert!(gone.results[0].document_date_removed);
    send(vec![file("orchid one", "2026-03-31")]).await.unwrap();

    let bridge = crate::grpc_api::ServerApiSvc::new(api.state.clone());
    let upload = |date: &str| pb::ServerApiRequest {
        body: b"orchid four".to_vec(),
        content_type: "text/plain".into(),
        source_headers: [("x-filename", "orchid four"), ("x-document-date", date)]
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .into(),
        ..Default::default()
    };
    let put = bridge
        .put_source(request(upload("2026-03-01")))
        .await
        .unwrap();
    let put: Value = serde_json::from_slice(&put.into_inner().body).unwrap();
    assert_eq!(put["document_date"], "2026-03-01");
    retrieval
        .bind_source(&collection, put["source_id"].as_str().unwrap(), None)
        .await
        .unwrap();
    let wrong = bridge.put_source(request(upload("2026-3-1"))).await;
    assert_eq!(wrong.unwrap_err().code(), tonic::Code::InvalidArgument);

    let pin = api.build(&collection).await;
    let filter = json!({"collections":["letters"],"document_date":{"from":"2026-03-02"}});
    let found = crate::grpc_data::RetrievalSvc {
        state: api.state.clone(),
    }
    .hybrid_search(request(pb::HybridSearchRequest {
        query: "orchid".into(),
        index_version: pin,
        filter_json: filter.to_string(),
        ..Default::default()
    }))
    .await
    .unwrap()
    .into_inner();
    assert_eq!(found.hits.len(), 1);
    assert_eq!(found.hits[0].source_path, "orchid one");
    assert!(found.documents_without_metadata_left_out);
    assert_eq!(
        serde_json::from_str::<Value>(&found.filter_json).unwrap(),
        filter
    );
}
