// SPDX-License-Identifier: Apache-2.0
//! ClearView IR-0 to IR-4, I1 and I2 at the Server boundary, against an
//! in-process stub of the Munarium Lens endpoint profile (LENS-1).
//!
//! The stub follows the LENS-1 profile: strict request bodies, `{code, stage}`
//! refusals, the OpenAI-style discovery list with `stage`, `backend`,
//! `retrieval_model` and `dimensions`, and the reference backend's algorithm
//! (FNV-1a hashed term counts, L2-normalized; the rerank score is the share
//! of distinct query terms found in the document). It counts every call, so
//! a test can prove that nothing was sent. No model weights, no network beyond
//! loopback, no paid provider.
use crate::config::AuthMode;
use crate::rest::router;
use crate::state::AppState;
use axum::body::{to_bytes, Body};
use axum::extract::State as AxState;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::Router;
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use tower::ServiceExt;

const MGMT: &str = "ir-mgmt";
const READER: &str = "ir-reader";
const EMBED_MODEL: &str = "lens-reference/embedding-v1-1024d";
const OTHER_EMBED_MODEL: &str = "lens-reference/embedding-v2-1024d";
const RERANK_MODEL: &str = "lens-reference/rerank-v1";
const DIMS: usize = 1024;
const HARNESS_SOURCES: &[(&str, &str)] = &[
    (
        "orchid.txt",
        "The orchid nebula survey recorded faint fictional light.",
    ),
    (
        "survey.txt",
        "A study of fictional nebula maps and their orchid colours.",
    ),
    (
        "tables.txt",
        "Tables list fictional nebula catalogue numbers.",
    ),
];

// ---------------------------------------------------------------------------
// the Lens-profile stub
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    Healthy,
    /// 503 `inference_unavailable` on every inference route.
    Down,
    /// A rerank reply with a duplicated index (contract violation).
    Malformed,
    DuplicateEmbeddingIndex,
    MissingEmbedding,
    WrongEmbeddingDimension,
    NonFiniteEmbedding,
    WrongEmbeddingModel,
}

#[derive(Default)]
struct Calls {
    models: AtomicUsize,
    embeddings: AtomicUsize,
    rerank: AtomicUsize,
}

impl Calls {
    fn inference(&self) -> usize {
        self.embeddings.load(AtomicOrdering::SeqCst) + self.rerank.load(AtomicOrdering::SeqCst)
    }
    fn all(&self) -> usize {
        self.inference() + self.models.load(AtomicOrdering::SeqCst)
    }
}

struct Stub {
    calls: Calls,
    mode: StdMutex<Mode>,
    embeddings: StdMutex<Vec<EmbeddingRequest>>,
    pause_embedding: StdMutex<Option<(usize, Arc<EmbeddingPause>)>>,
    last_query: StdMutex<Option<String>>,
}

struct EmbeddingRequest {
    model: String,
    inputs: Vec<String>,
    bytes: usize,
}

#[derive(Default)]
struct EmbeddingPause {
    received: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

#[derive(Clone)]
struct StubHandle {
    stub: Arc<Stub>,
    base: String,
    server: Arc<tokio::task::JoinHandle<()>>,
}

impl StubHandle {
    fn set(&self, mode: Mode) {
        *self.stub.mode.lock().unwrap() = mode;
    }
    fn calls(&self) -> &Calls {
        &self.stub.calls
    }
    fn last_input(&self) -> Vec<String> {
        self.stub
            .embeddings
            .lock()
            .unwrap()
            .last()
            .map_or_else(Vec::new, |request| request.inputs.clone())
    }
    fn take_embeddings(&self) -> Vec<EmbeddingRequest> {
        std::mem::take(&mut *self.stub.embeddings.lock().unwrap())
    }
    fn pause_embedding_after(&self, completed: usize) -> Arc<EmbeddingPause> {
        let pause = Arc::new(EmbeddingPause::default());
        *self.stub.pause_embedding.lock().unwrap() = Some((completed, pause.clone()));
        pause
    }
    fn last_query(&self) -> Option<String> {
        self.stub.last_query.lock().unwrap().clone()
    }
    /// Stop serving: the port refuses connections from now on.
    fn shut_down(&self) {
        self.server.abort();
    }
}

fn tokens(text: &str) -> impl Iterator<Item = String> + '_ {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|p| !p.is_empty())
        .map(str::to_lowercase)
}

fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        hash ^= u64::from(b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// The LENS-1 reference embedding.
fn reference_embedding(input: &str) -> Vec<f32> {
    let mut counts = vec![0.0f64; DIMS];
    let mut any = false;
    for t in tokens(input) {
        counts[(fnv1a64(t.as_bytes()) % DIMS as u64) as usize] += 1.0;
        any = true;
    }
    if !any {
        counts[(fnv1a64(b"") % DIMS as u64) as usize] = 1.0;
    }
    let norm = counts.iter().map(|v| v * v).sum::<f64>().sqrt();
    counts.iter().map(|v| (v / norm) as f32).collect()
}

/// The LENS-1 reference rerank score.
fn reference_score(query: &str, document: &str) -> f32 {
    let q: BTreeSet<String> = tokens(query).collect();
    if q.is_empty() {
        return 0.0;
    }
    let d: BTreeSet<String> = tokens(document).collect();
    (q.intersection(&d).count() as f64 / q.len() as f64) as f32
}

fn refusal(status: StatusCode, code: &str, stage: &str) -> axum::response::Response {
    (status, axum::Json(json!({"code": code, "stage": stage}))).into_response()
}

/// Strict LENS-1 request parsing: JSON object, exactly the allowed fields.
fn strict(
    headers: &axum::http::HeaderMap,
    body: &[u8],
    allowed: &[&str],
    stage: &str,
) -> Result<serde_json::Map<String, Value>, axum::response::Response> {
    if headers
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .is_none_or(|v| !v.starts_with("application/json"))
    {
        return Err(refusal(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "unsupported_media_type",
            stage,
        ));
    }
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(body) else {
        return Err(refusal(StatusCode::BAD_REQUEST, "invalid_request", stage));
    };
    if map.keys().any(|k| !allowed.contains(&k.as_str())) {
        return Err(refusal(StatusCode::BAD_REQUEST, "invalid_request", stage));
    }
    Ok(map)
}

fn strings(v: Option<&Value>) -> Option<Vec<String>> {
    let arr = v?.as_array()?;
    if arr.is_empty() {
        return None;
    }
    arr.iter().map(|s| s.as_str().map(str::to_owned)).collect()
}

async fn stub_models(AxState(stub): AxState<Arc<Stub>>) -> axum::response::Response {
    stub.calls.models.fetch_add(1, AtomicOrdering::SeqCst);
    axum::Json(json!({"object": "list", "data": [
        {"id": EMBED_MODEL, "object": "model", "owned_by": "munarium-lens", "stage": "embedding",
         "backend": "reference", "retrieval_model": false, "dimensions": DIMS},
        {"id": OTHER_EMBED_MODEL, "object": "model", "owned_by": "munarium-lens", "stage": "embedding",
         "backend": "reference", "retrieval_model": false, "dimensions": DIMS},
        {"id": RERANK_MODEL, "object": "model", "owned_by": "munarium-lens", "stage": "reranking",
         "backend": "reference", "retrieval_model": false}
    ]}))
    .into_response()
}

async fn stub_embeddings(
    AxState(stub): AxState<Arc<Stub>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    stub.calls.embeddings.fetch_add(1, AtomicOrdering::SeqCst);
    let map = match strict(&headers, &body, &["model", "input"], "embedding") {
        Ok(m) => m,
        Err(r) => return r,
    };
    let (Some(model), Some(input)) = (
        map.get("model").and_then(Value::as_str),
        strings(map.get("input")),
    ) else {
        return refusal(StatusCode::BAD_REQUEST, "invalid_request", "embedding");
    };
    stub.embeddings.lock().unwrap().push(EmbeddingRequest {
        model: model.to_owned(),
        inputs: input.clone(),
        bytes: body.len(),
    });
    let mode = *stub.mode.lock().unwrap();
    if mode == Mode::Down {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "inference_unavailable",
            "embedding",
        );
    }
    if ![EMBED_MODEL, OTHER_EMBED_MODEL].contains(&model) {
        return refusal(StatusCode::NOT_FOUND, "model_not_found", "embedding");
    }
    let tokens_used: usize = input.iter().map(|i| tokens(i).count()).sum();
    // Rows deliberately reversed: Server must restore order from `index`.
    let mut data: Vec<Value> = input
        .iter()
        .enumerate()
        .rev()
        .map(|(i, text)| json!({"object": "embedding", "index": i, "embedding": reference_embedding(text)}))
        .collect();
    match mode {
        Mode::DuplicateEmbeddingIndex => data[1]["index"] = data[0]["index"].clone(),
        Mode::MissingEmbedding => {
            data.pop();
        }
        Mode::WrongEmbeddingDimension => data[0]["embedding"] = json!([1.0]),
        // Valid JSON and finite as f64, but overflows the storage f32.
        Mode::NonFiniteEmbedding => data[0]["embedding"][0] = json!(1e39),
        _ => {}
    }
    let model = if mode == Mode::WrongEmbeddingModel {
        "unrequested-model"
    } else {
        model
    };
    let response = axum::Json(json!({"object": "list", "model": model, "data": data,
        "usage": {"prompt_tokens": tokens_used, "total_tokens": tokens_used}}))
    .into_response();
    let pause = {
        let mut pending = stub.pause_embedding.lock().unwrap();
        match pending.as_mut() {
            Some((remaining, _)) if *remaining > 0 => {
                *remaining -= 1;
                None
            }
            _ => pending.take().map(|(_, pause)| pause),
        }
    };
    if let Some(pause) = pause {
        // The provider has done the work. Hold its response so the test can
        // retire the claim before Server receives the reply.
        pause.received.notify_one();
        pause.resume.notified().await;
    }
    response
}

async fn stub_rerank(
    AxState(stub): AxState<Arc<Stub>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    stub.calls.rerank.fetch_add(1, AtomicOrdering::SeqCst);
    let map = match strict(
        &headers,
        &body,
        &["model", "query", "documents"],
        "reranking",
    ) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let (Some(model), Some(query), Some(documents)) = (
        map.get("model").and_then(Value::as_str),
        map.get("query")
            .and_then(Value::as_str)
            .filter(|q| !q.is_empty()),
        strings(map.get("documents")),
    ) else {
        return refusal(StatusCode::BAD_REQUEST, "invalid_request", "reranking");
    };
    *stub.last_query.lock().unwrap() = Some(query.to_string());
    let mode = *stub.mode.lock().unwrap();
    if mode == Mode::Down {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "inference_unavailable",
            "reranking",
        );
    }
    if model != RERANK_MODEL {
        return refusal(StatusCode::NOT_FOUND, "model_not_found", "reranking");
    }
    let mut scored: Vec<(usize, f32)> = documents
        .iter()
        .enumerate()
        .map(|(i, d)| (i, reference_score(query, d)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    let mut results: Vec<Value> = scored
        .iter()
        .map(|(i, s)| json!({"index": i, "relevance_score": s}))
        .collect();
    if mode == Mode::Malformed {
        results[1]["index"] = results[0]["index"].clone();
    }
    let used: usize = documents
        .iter()
        .map(|d| tokens(query).count() + tokens(d).count())
        .sum();
    axum::Json(json!({"model": model, "results": results,
        "usage": {"prompt_tokens": used, "total_tokens": used}}))
    .into_response()
}

async fn start_stub() -> StubHandle {
    let stub = Arc::new(Stub {
        calls: Calls::default(),
        mode: StdMutex::new(Mode::Healthy),
        embeddings: StdMutex::new(Vec::new()),
        pause_embedding: StdMutex::new(None),
        last_query: StdMutex::new(None),
    });
    let app = axum::Router::new()
        .route("/v1/models", axum::routing::get(stub_models))
        .route("/v1/embeddings", axum::routing::post(stub_embeddings))
        .route("/v1/rerank", axum::routing::post(stub_rerank))
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    StubHandle {
        stub,
        // The `/v1` form: Server must not append it twice.
        base: format!("http://{addr}/v1"),
        server: Arc::new(server),
    }
}

// ---------------------------------------------------------------------------
// harness
// ---------------------------------------------------------------------------

struct Harness {
    state: Arc<AppState>,
    router: Router,
    tenant: String,
    collection: String,
    hash_index: String,
    mgmt: &'static str,
    reader: &'static str,
}

impl Harness {
    fn scope(&self) -> crate::inference::TenantInference {
        self.state.inference_for(&self.tenant).unwrap()
    }
}

async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    token: &str,
    body: Option<Value>,
) -> (u16, Value) {
    let mut req = axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {token}"))
        .header("x-munarium-uid", "ir-operator");
    if body.is_some() {
        req = req.header("content-type", "application/json");
    }
    let response = router
        .clone()
        .oneshot(
            req.body(body.map_or_else(Body::empty, |b| Body::from(b.to_string())))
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

async fn search(h: &Harness, query: &str) -> (u16, Value) {
    search_at(h, query, None).await
}

async fn search_at(h: &Harness, query: &str, index_version: Option<&str>) -> (u16, Value) {
    let mut body = json!({"query": query, "filter": {"collections": ["alpha"]}});
    if let Some(pin) = index_version {
        body["index_version"] = json!(pin);
    }
    let mut req = axum::http::Request::builder()
        .method("POST")
        .uri("/v1/search")
        .header("authorization", format!("Bearer {}", h.reader))
        .header("x-munarium-uid", "ir-reader-user")
        .header("content-type", "application/json");
    req = req.header("accept", "application/json");
    let response = h
        .router
        .clone()
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 10_000_000).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn config_yaml(base: &str, daily: u64, shadow: Option<u64>) -> String {
    let shadow = shadow.map_or(String::new(), |s| format!(", shadowDailyTokens: {s}"));
    format!(
        "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: lens}}\nspec:\n  provider: openai-compatible\n  endpoint: {base}\n  models:\n    embed: [{EMBED_MODEL}]\n    rerank: [{RERANK_MODEL}]\n  inference: {{embedDimensions: {DIMS}, allowTestBackend: true}}\n  budgets: {{dailyTotalTokens: {daily}{shadow}}}\n"
    )
}

/// A tenant with one collection ("alpha", three sources) and its active
/// hash index. Inference is enabled only when `enabled`.
async fn harness(url: String, enabled: bool) -> Harness {
    harness_with_sources(url, enabled, HARNESS_SOURCES).await
}

async fn harness_with_sources(url: String, enabled: bool, sources: &[(&str, &str)]) -> Harness {
    harness_with_metrics(url, enabled, sources, None, false).await
}

async fn harness_with_metrics(
    url: String,
    enabled: bool,
    sources: &[(&str, &str)],
    metrics: Option<Arc<crate::metrics::Metrics>>,
    extraction_reuse: bool,
) -> Harness {
    let tenant = format!("ir-{}", uuid::Uuid::new_v4().simple());
    use crate::providers_api::usage_tests::{test_config, test_state_with_auth};

    let auth = AuthMode::Static(vec![
        (MGMT.into(), tenant.clone(), crate::config::StaticRole::Mgmt),
        (READER.into(), tenant.clone(), crate::config::StaticRole::Rw),
    ]);
    let state = if let Some(metrics) = metrics {
        let mut config = test_config(Some(url), auth, false);
        if extraction_reuse {
            config.source_store = crate::config::SourceStoreConfig::Pg;
        }
        AppState::new_with_metrics(config, metrics, extraction_reuse)
            .await
            .unwrap()
    } else {
        test_state_with_auth(Some(url), auth).await
    };
    state.inference.set_enabled(enabled);
    seed_harness(state, tenant, MGMT, READER, sources).await
}

async fn seed_harness(
    state: Arc<AppState>,
    tenant: String,
    mgmt: &'static str,
    reader: &'static str,
    sources: &[(&str, &str)],
) -> Harness {
    seed_named_harness(state, tenant, mgmt, reader, "alpha", sources).await
}

async fn seed_named_harness(
    state: Arc<AppState>,
    tenant: String,
    mgmt: &'static str,
    reader: &'static str,
    name: &str,
    sources: &[(&str, &str)],
) -> Harness {
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let collection = retrieval
        .ensure_collection(name, "article@1", 0, &[], None)
        .await
        .unwrap();
    for &(name, text) in sources {
        let (source, _, _) = retrieval
            .put_source("", "text/plain", name, Some("article@1"), text.as_bytes())
            .await
            .unwrap();
        retrieval
            .bind_source(&collection.id, &source, None)
            .await
            .unwrap();
    }
    let hash_index = retrieval
        .build_collection_index(&collection.id, 400, 1, true)
        .await
        .unwrap()
        .id;
    Harness {
        router: router(state.clone()),
        state,
        tenant,
        collection: collection.id,
        hash_index,
        mgmt,
        reader,
    }
}

async fn apply_config(h: &Harness, yaml: &str) {
    h.state.providers.apply(&h.tenant, yaml).await.unwrap();
}

async fn bind(h: &Harness, expected: u64, policy: Option<&str>, shadow: Value) -> (u16, Value) {
    let mut embedding = json!({"model": EMBED_MODEL, "query_instruction": "Query: "});
    let mut rerank = json!({"model": RERANK_MODEL, "max_candidates": 10});
    if let Some(p) = policy {
        embedding["policy"] = json!(p);
        rerank["policy"] = json!(p);
    }
    call(
        &h.router,
        "PUT",
        "/v1/collections/alpha/inference",
        h.mgmt,
        Some(
            json!({"expected_revision": expected, "provider_config": "lens",
            "embedding": embedding, "rerank": rerank, "shadow": shadow}),
        ),
    )
    .await
}

async fn enqueue_semantic(h: &Harness) -> munarium_store_pg::jobs::BuildJob {
    let (status, job) = call(
        &h.router,
        "POST",
        "/v1/index-build-jobs",
        h.reader,
        Some(json!({"kind": "semantic", "collection_id": h.collection})),
    )
    .await;
    assert_eq!(status, 200, "{job}");
    let jobs = munarium_store_pg::jobs::BuildJobs::new(h.state.pg_pool().unwrap().clone());
    jobs.get(&h.tenant, job["job_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap()
}

async fn build_semantic(h: &Harness) -> Value {
    let job = enqueue_semantic(h).await;
    crate::datastore_jobs::run_one_job(&h.state, &job, None, None)
        .await
        .unwrap()
}

async fn add_semantic_source(h: &Harness, filename: &str, text: &str) {
    let retrieval = h.state.retrieval_for(&h.tenant).unwrap();
    let (source, _, _) = retrieval
        .put_source(
            "",
            "text/plain",
            filename,
            Some("article@1"),
            text.as_bytes(),
        )
        .await
        .unwrap();
    retrieval
        .bind_source(&h.collection, &source, None)
        .await
        .unwrap();
}

async fn configure_semantic(h: &Harness, stub: &StubHandle, max_batch: usize, max_bytes: usize) {
    let yaml = config_yaml(&stub.base, 1_000_000, None)
        .replace(
            &format!("[{EMBED_MODEL}]"),
            &format!("[{EMBED_MODEL}, {OTHER_EMBED_MODEL}]"),
        )
        .replace(
            "allowTestBackend: true",
            &format!("allowTestBackend: true, maxBatch: {max_batch}, maxRequestBytes: {max_bytes}"),
        );
    apply_config(h, &yaml).await;
    let (status, probed) = probe(h).await;
    assert_eq!(status, 200, "{probed}");
    assert_eq!(probed["passed"], true, "{probed}");
}

async fn bind_embedding(h: &Harness, revision: u64, model: &str, prefix: &str) {
    let (status, bound) = bind_stages(
        h,
        revision,
        json!({"model": model, "passage_instruction": prefix}),
        Value::Null,
    )
    .await;
    assert_eq!(status, 200, "{bound}");
}

async fn stored_semantic_vectors(
    h: &Harness,
    built: &Value,
) -> Vec<(String, i32, String, Vec<f32>)> {
    let index = built["index_version_id"].as_str().unwrap();
    sqlx::query_as(
        "SELECT s.filename, c.ordinal, c.text, v.embedding::real[]
           FROM collection_chunks c
           JOIN sources s USING (tenant_id, source_id)
           JOIN semantic_chunk_vectors v USING (tenant_id, collection_id, index_version_id, chunk_id)
          WHERE c.tenant_id = $1 AND c.collection_id = $2 AND c.index_version_id = $3
          ORDER BY s.filename, c.ordinal",
    )
    .persistent(munarium_store_pg::session::named()).bind(&h.tenant)
    .bind(&h.collection)
    .bind(index)
    .fetch_all(h.state.pg_pool().unwrap())
    .await
    .unwrap()
}

async fn scalar_i64(h: &Harness, sql: &str) -> i64 {
    sqlx::query_scalar(sql)
        .bind(&h.tenant)
        .fetch_one(h.state.pg_pool().unwrap())
        .await
        .unwrap()
}

/// Probe, bind, build and enroll; returns the stub and the binding revision.
async fn enrolled(h: &Harness, policy: Option<&str>) -> (StubHandle, u64) {
    let stub = start_stub().await;
    apply_config(h, &config_yaml(&stub.base, 1_000_000, Some(50_000))).await;
    let (status, probed) = probe(h).await;
    assert_eq!(status, 200, "{probed}");
    assert_eq!(probed["passed"], true, "{probed}");
    let (status, bound) = bind(h, 0, policy, json!({})).await;
    assert_eq!(status, 200, "{bound}");
    let built = build_semantic(h).await;
    assert_eq!(built["complete"], true, "{built}");
    let (status, enrolled) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/enroll",
        h.mgmt,
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, 200, "{enrolled}");
    (stub, enrolled["revision"].as_u64().unwrap())
}

fn db_url(test: &str) -> Option<String> {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").ok();
    if url.is_none() {
        eprintln!("ClearView inference test {test} NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
    }
    url
}

// ---------------------------------------------------------------------------
// tests
// ---------------------------------------------------------------------------

#[tokio::test]
async fn semantic_metrics_attribute_endpoint_wait_and_reconcile_failures_and_cancellation() {
    use std::time::Duration;

    let Some(url) = db_url("semantic_metrics") else {
        return;
    };
    for outcome in ["completed", "failed", "cancelled"] {
        let metrics =
            Arc::new(crate::metrics::Metrics::from_lookup(|_| Some("true".into())).unwrap());
        let h = harness_with_metrics(
            url.clone(),
            true,
            HARNESS_SOURCES,
            Some(metrics.clone()),
            false,
        )
        .await;
        let stub = start_stub().await;
        configure_semantic(&h, &stub, 32, 64 * 1024).await;
        bind_embedding(&h, 0, EMBED_MODEL, "").await;
        let job = enqueue_semantic(&h).await;
        let build = crate::inference::run_semantic_job(h.scope(), &job, None, None, None);
        if outcome == "failed" {
            stub.set(Mode::Down);
            assert!(build.await.is_err());
        } else {
            let pause = stub.pause_embedding_after(0);
            let mut build = Box::pin(build);
            tokio::select! {
                _ = pause.received.notified() => {}
                result = &mut build => panic!("the endpoint should be pending: {result:?}"),
                _ = tokio::time::sleep(Duration::from_secs(30)) => panic!("endpoint was not called"),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            if outcome == "completed" {
                pause.resume.notify_one();
                assert_eq!(build.await.unwrap()["complete"], true);
            } else {
                drop(build);
                pause.resume.notify_one();
            }
        }
        let labels = format!("kind=\"semantic\",outcome=\"{outcome}\"");
        assert_eq!(
            metrics.counter_sum("munarium_pg_index_build_total", &labels),
            1
        );
        assert_eq!(
            metrics.counter_sum("munarium_pg_index_build_total", "kind=\"semantic\""),
            1
        );
        for source_outcome in ["intended", "indexed"] {
            assert_eq!(
                metrics.counter_sum(
                    "munarium_pg_index_build_sources_total",
                    &format!("{labels},source_outcome=\"{source_outcome}\"")
                ),
                HARNESS_SOURCES.len() as u64,
            );
        }
        assert_eq!(
            metrics.counter_sum("munarium_pg_index_build_sources_total", &labels),
            (2 * HARNESS_SOURCES.len()) as u64
        );
        let goodput = metrics.counter_sum(
            "munarium_pg_index_build_goodput_chunks_total",
            "kind=\"semantic\"",
        );
        assert_eq!(
            goodput,
            if outcome == "completed" {
                HARNESS_SOURCES.len() as u64
            } else {
                0
            }
        );
        let output = crate::metrics::render(&h.state);
        let mut phases = 0.0;
        let mut total = 0.0;
        let mut embed = 0.0;
        for line in output.lines().filter(|line| {
            line.starts_with("munarium_pg_index_build_duration_seconds_sum{")
                && line.contains(&labels)
        }) {
            let seconds: f64 = line.rsplit_once(' ').unwrap().1.parse().unwrap();
            if line.contains("phase=\"total\"") {
                total = seconds;
            } else {
                phases += seconds;
                if line.contains("phase=\"embed\"") {
                    embed = seconds;
                }
            }
        }
        let minimum_embed = if outcome == "failed" { 0.0 } else { 0.05 };
        assert!(embed > minimum_embed, "{outcome}: {embed}");
        assert!(total > embed);
        assert!(
            (total - phases).abs() <= 11e-6,
            "{outcome}: total={total} phases={phases}"
        );
        stub.shut_down();
    }
}

#[tokio::test]
async fn semantic_metrics_count_cache_hits_and_exclude_resumed_chunks_from_goodput() {
    let Some(url) = db_url("semantic_metrics_cache_and_resume") else {
        return;
    };
    let metrics = Arc::new(crate::metrics::Metrics::from_lookup(|_| Some("true".into())).unwrap());
    // The fixture's ordinary hash build primes the extraction cache.
    let h = harness_with_metrics(url, true, HARNESS_SOURCES, Some(metrics.clone()), true).await;
    let stub = start_stub().await;
    configure_semantic(&h, &stub, 32, 64 * 1024).await;
    bind_embedding(&h, 0, EMBED_MODEL, "").await;
    let fresh = build_semantic(&h).await;
    assert_eq!(fresh["complete"], true);
    let source_count = HARNESS_SOURCES.len() as u64;
    let completed = "kind=\"semantic\",outcome=\"completed\"";
    let goodput = || {
        metrics.counter_sum(
            "munarium_pg_index_build_goodput_chunks_total",
            "kind=\"semantic\"",
        )
    };
    assert_eq!(
        metrics.counter_sum("munarium_pg_index_build_total", completed),
        1
    );
    for source_outcome in ["intended", "cache_hit"] {
        assert_eq!(
            metrics.counter_sum(
                "munarium_pg_index_build_sources_total",
                &format!("{completed},source_outcome=\"{source_outcome}\""),
            ),
            source_count
        );
    }
    assert_eq!(
        metrics.counter_sum("munarium_pg_index_build_sources_total", completed),
        2 * source_count
    );
    assert_eq!(
        metrics.counter_sum("munarium_pg_index_build_source_bytes_total", completed),
        0
    );
    assert_eq!(goodput(), fresh["chunks"].as_u64().unwrap());

    // Build a second semantic space. Its logical commit survives the endpoint
    // failure and the retry fills the existing version's missing vectors.
    bind_embedding(&h, 2, OTHER_EMBED_MODEL, "").await;
    let job = enqueue_semantic(&h).await;
    stub.set(Mode::Down);
    assert!(
        crate::inference::run_semantic_job(h.scope(), &job, None, None, None)
            .await
            .is_err()
    );
    let pool = h.state.pg_pool().unwrap();
    let pending_index: String = sqlx::query_scalar(
        "SELECT id FROM index_versions
         WHERE tenant_id = $1 AND collection_id = $2 AND manifest ? 'semantic' AND id <> $3",
    )
    .bind(&h.tenant)
    .bind(&h.collection)
    .bind(fresh["index_version_id"].as_str().unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    let retrieval = h.state.retrieval_for(&h.tenant).unwrap();
    let pending = retrieval
        .semantic_coverage(&h.collection, &pending_index)
        .await
        .unwrap();
    assert!(pending.chunks > 0);
    assert_eq!(pending.vectors, 0);
    let before = goodput();

    stub.set(Mode::Healthy);
    let resumed = crate::inference::run_semantic_job(h.scope(), &job, None, None, None)
        .await
        .unwrap();
    assert_eq!(resumed["index_version_id"], pending_index);
    assert_eq!(resumed["complete"], true);
    assert_eq!(resumed["vectors"], pending.chunks);
    let reused = "kind=\"semantic\",outcome=\"already_built\"";
    assert_eq!(
        metrics.counter_sum("munarium_pg_index_build_total", reused),
        1
    );
    for source_outcome in ["intended", "reused"] {
        assert_eq!(
            metrics.counter_sum(
                "munarium_pg_index_build_sources_total",
                &format!("{reused},source_outcome=\"{source_outcome}\""),
            ),
            source_count
        );
    }
    assert_eq!(
        metrics.counter_sum("munarium_pg_index_build_sources_total", reused),
        2 * source_count
    );
    assert_eq!(goodput(), before);
    stub.shut_down();
}

#[tokio::test]
#[ignore = "manual overhead measurement against disposable PostgreSQL and a loopback stub"]
async fn pg_semantic_index_build_metrics_overhead() {
    use crate::metrics::{report_index_build_overhead, Metrics, INDEX_BUILD_OVERHEAD_PAIRS};
    use std::time::Instant;

    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("disposable database required");
    let registry = Arc::new(Metrics::from_lookup(|_| Some("true".into())).unwrap());
    let stub = start_stub().await;
    let text = "Fictional corpus fixture for semantic indexing and timing.\n\n".repeat(24);
    let names: Vec<_> = (0..12).map(|i| format!("trial-{i}.txt")).collect();
    let sources: Vec<_> = names
        .iter()
        .map(|name| (name.as_str(), text.as_str()))
        .collect();
    // Reuse both app states and connection pools across pairs. Fresh
    // collections give each build new logical chunks and vectors.
    let arms = [
        harness_with_metrics(
            url.clone(),
            true,
            &sources,
            Some(Arc::new(Metrics::default())),
            false,
        )
        .await,
        harness_with_metrics(url, true, &sources, Some(registry.clone()), false).await,
    ];
    for h in &arms {
        configure_semantic(h, &stub, 32, 64 * 1024).await;
    }
    let mut samples = Vec::with_capacity(INDEX_BUILD_OVERHEAD_PAIRS);
    for pair in 0..=INDEX_BUILD_OVERHEAD_PAIRS {
        let mut builds = Vec::with_capacity(2);
        for arm in &arms {
            let h = seed_named_harness(
                arm.state.clone(),
                arm.tenant.clone(),
                arm.mgmt,
                arm.reader,
                &format!("trial-{pair}"),
                &sources,
            )
            .await;
            bind_embedding(&h, 0, EMBED_MODEL, "").await;
            let job = enqueue_semantic(&h).await;
            builds.push((h, job));
        }
        let mut times = [0.0; 2];
        for arm in [pair % 2, 1 - pair % 2] {
            let (h, job) = &builds[arm];
            let start = Instant::now();
            let result = crate::inference::run_semantic_job(h.scope(), job, None, None, None)
                .await
                .unwrap();
            times[arm] = start.elapsed().as_secs_f64() * 1000.0;
            assert_eq!(result["complete"], true);
        }
        if pair > 0 {
            samples.push(times);
        }
    }
    stub.shut_down();
    assert_eq!(
        registry.counter_sum(
            "munarium_pg_index_build_total",
            "kind=\"semantic\",outcome=\"completed\""
        ),
        INDEX_BUILD_OVERHEAD_PAIRS as u64 + 1
    );
    assert!(
        report_index_build_overhead("semantic", &samples),
        "semantic path exceeded the overhead limit"
    );
}

#[tokio::test]
async fn semantic_job_snapshots_exact_recipe_and_reports_location_coverage() {
    let Some(url) = db_url("ix3_exact_location_coverage") else {
        return;
    };
    let h = harness_with_sources(url, true, &[("harbor.md", "Fictional harbor settlement.")]).await;
    crate::runbooks_api::op_apply_shape(
        &h.state, &h.tenant,
        "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: article, version: 1}\nspec:\n  chunking: {strategy: 'exact@1', max_chars: 64}\n",
        None, None,
    ).await.unwrap();
    let stub = start_stub().await;
    configure_semantic(&h, &stub, 32, 1024).await;
    bind_embedding(&h, 0, EMBED_MODEL, "Passage: ").await;
    let job = enqueue_semantic(&h).await;
    assert_eq!(job.params["chunker"], "exact@1");
    assert_eq!(job.params["max_chars"], 64);
    let result = crate::datastore_jobs::run_one_job(&h.state, &job, None, None)
        .await
        .unwrap();
    assert_eq!(result["complete"], true);
    assert_eq!(result["location_coverage"]["status"], "complete");
    assert_eq!(result["location_coverage"]["located_chunks"], 1);
}

#[tokio::test]
async fn semantic_inference_byte_splits_preserve_vectors_and_charge_only_sent_inputs() {
    let Some(url) = db_url("ix4_byte_splits") else {
        return;
    };
    let (packed, singleton) = tokio::join!(harness(url.clone(), true), harness(url, true));
    let stub = start_stub().await;
    for h in [&packed, &singleton] {
        // Both distinct strings fit alone and exceed the limit together only
        // after escaping. Duplicates all fit alongside their first occurrence.
        let escapes = "\\".repeat(260);
        let orchid = format!("orchid café {escapes}");
        for n in 0..8 {
            add_semantic_source(h, &format!("orchid-{n}.txt"), &orchid).await;
        }
        add_semantic_source(h, "cedar.txt", &format!("cedar atlas {escapes}")).await;
    }
    const LIMIT: usize = 1024;
    const PREFIX: &str = "Passage:\n";
    configure_semantic(&packed, &stub, 32, LIMIT).await;
    configure_semantic(&singleton, &stub, 1, LIMIT).await;
    bind_embedding(&packed, 0, EMBED_MODEL, PREFIX).await;
    bind_embedding(&singleton, 0, EMBED_MODEL, PREFIX).await;
    stub.take_embeddings();

    let packed_result = build_semantic(&packed).await;
    let packed_requests = stub.take_embeddings();
    let single_result = build_semantic(&singleton).await;
    let single_requests = stub.take_embeddings();
    assert_eq!(packed_result["complete"], true, "{packed_result}");
    assert_eq!(single_result["complete"], true, "{single_result}");
    assert_eq!(single_requests.len(), 12);
    assert!(single_requests
        .iter()
        .all(|request| request.inputs.len() == 1));
    assert!((2..single_requests.len()).contains(&packed_requests.len()));
    assert!(packed_requests.iter().all(|request| {
        request.bytes <= LIMIT
            && request.inputs.iter().collect::<BTreeSet<_>>().len() == request.inputs.len()
    }));
    let packed_rows = stored_semantic_vectors(&packed, &packed_result).await;
    assert_eq!(packed_rows.len(), 12);
    assert_eq!(
        packed_rows,
        stored_semantic_vectors(&singleton, &single_result).await
    );
    // The endpoint returns every multi-input reply in reverse order. Compare
    // each stored chunk with its own singleton to catch bad slot fan-out.
    for (_, _, text, vector) in packed_rows {
        let mut expected = reference_embedding(&format!("{PREFIX}{text}"));
        munarium_core::inference::normalize(&mut expected);
        assert_eq!(vector, expected);
    }
    let mut charges = Vec::new();
    for (h, requests) in [(&packed, packed_requests), (&singleton, single_requests)] {
        let rows: (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT count(*), COALESCE(sum(accounted_units), 0)::bigint,
                    COALESCE(sum(estimate_units), 0)::bigint,
                    count(*) FILTER (WHERE outcome = 'succeeded' AND usage_source = 'provider_reported')
               FROM inference_attempts WHERE tenant_id = $1 AND purpose = 'build'",
        )
        .bind(&h.tenant)
        .fetch_one(h.state.pg_pool().unwrap())
        .await
        .unwrap();
        let sent_tokens = requests
            .iter()
            .flat_map(|r| &r.inputs)
            .flat_map(|i| tokens(i))
            .count() as i64;
        let estimates = requests
            .iter()
            .map(|r| r.bytes.div_ceil(4) as i64 + 32)
            .sum::<i64>();
        assert_eq!(
            rows,
            (
                requests.len() as i64,
                sent_tokens,
                estimates,
                requests.len() as i64
            )
        );
        charges.push(sent_tokens);
    }
    assert!(charges[0] < charges[1]);
    stub.shut_down();
}

#[tokio::test]
async fn semantic_inference_never_combines_equal_text_across_tenants() {
    let Some(url) = db_url("ix4_tenant_isolation") else {
        return;
    };
    const OTHER_MGMT: &str = "ir-other-mgmt";
    const OTHER_READER: &str = "ir-other-reader";
    let a_tenant = format!("ir-{}", uuid::Uuid::new_v4().simple());
    let b_tenant = format!("ir-{}", uuid::Uuid::new_v4().simple());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        AuthMode::Static(vec![
            (
                MGMT.into(),
                a_tenant.clone(),
                crate::config::StaticRole::Mgmt,
            ),
            (
                READER.into(),
                a_tenant.clone(),
                crate::config::StaticRole::Rw,
            ),
            (
                OTHER_MGMT.into(),
                b_tenant.clone(),
                crate::config::StaticRole::Mgmt,
            ),
            (
                OTHER_READER.into(),
                b_tenant.clone(),
                crate::config::StaticRole::Rw,
            ),
        ]),
    )
    .await;
    state.inference.set_enabled(true);
    let (a, b) = tokio::join!(
        seed_harness(state.clone(), a_tenant, MGMT, READER, HARNESS_SOURCES),
        seed_harness(state, b_tenant, OTHER_MGMT, OTHER_READER, HARNESS_SOURCES),
    );
    let stub = start_stub().await;
    const SHARED: &str = "A common fictional atlas entry.";
    const A: &str = "Juniper tenant marker.";
    const B: &str = "Maple tenant marker.";
    for (h, marker) in [(&a, A), (&b, B)] {
        add_semantic_source(h, "common-1.txt", SHARED).await;
        add_semantic_source(h, "common-2.txt", SHARED).await;
        add_semantic_source(h, "tenant.txt", marker).await;
        configure_semantic(h, &stub, 32, 65536).await;
        bind_embedding(h, 0, EMBED_MODEL, "").await;
    }
    stub.take_embeddings();

    let mut foreign = enqueue_semantic(&b).await;
    foreign.scope_id = Some(a.collection.clone());
    assert!(
        crate::datastore_jobs::run_one_job(&b.state, &foreign, None, None)
            .await
            .is_err()
    );
    assert!(stub.take_embeddings().is_empty());

    let (a_result, b_result) = tokio::join!(build_semantic(&a), build_semantic(&b));
    assert_eq!(a_result["vectors"], 6);
    assert_eq!(b_result["vectors"], 6);
    let requests = stub.take_embeddings();
    assert_eq!(requests.len(), 2);
    let mut markers = BTreeSet::new();
    for request in &requests {
        assert_eq!(request.inputs.len(), 5);
        assert_eq!(
            request
                .inputs
                .iter()
                .filter(|s| s.as_str() == SHARED)
                .count(),
            1
        );
        match (
            request.inputs.iter().any(|s| s == A),
            request.inputs.iter().any(|s| s == B),
        ) {
            (true, false) => assert!(markers.insert(A)),
            (false, true) => assert!(markers.insert(B)),
            _ => panic!("request must contain exactly one tenant marker"),
        }
    }
    stub.shut_down();
}

#[tokio::test]
async fn semantic_inference_refuses_invalid_batches_and_rebuilds_for_new_spaces() {
    let Some(url) = db_url("ix4_reply_validation_and_identity") else {
        return;
    };
    let h = harness(url, true).await;
    let stub = start_stub().await;
    for filename in ["fiction-1.txt", "fiction-2.txt"] {
        add_semantic_source(&h, filename, "Fictional cedar grove.").await;
    }
    configure_semantic(&h, &stub, 32, 65536).await;
    bind_embedding(&h, 0, EMBED_MODEL, "First: ").await;
    stub.take_embeddings();
    let job = enqueue_semantic(&h).await;
    for (mode, reason) in [
        (Mode::DuplicateEmbeddingIndex, "duplicate_index"),
        (Mode::MissingEmbedding, "count_mismatch"),
        (Mode::WrongEmbeddingDimension, "dimension_mismatch"),
        (Mode::NonFiniteEmbedding, "nonfinite"),
        (Mode::WrongEmbeddingModel, "model_mismatch"),
    ] {
        stub.set(mode);
        let error = crate::datastore_jobs::run_one_job(&h.state, &job, None, None)
            .await
            .unwrap_err();
        assert!(error.to_string().contains(reason), "{mode:?}: {error}");
        assert_eq!(
            scalar_i64(
                &h,
                "SELECT count(*) FROM semantic_chunk_vectors WHERE tenant_id = $1"
            )
            .await,
            0
        );
        assert_eq!(
            stub.take_embeddings().len(),
            1,
            "invalid reply must not be retried"
        );
    }
    let (status, refused) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/enroll",
        MGMT,
        Some(json!({"expected_revision": 1})),
    )
    .await;
    assert_eq!(status, 409, "{refused}");

    stub.set(Mode::Healthy);
    let first = build_semantic(&h).await;
    let mut spaces = BTreeSet::from([first["semantic_identity"].as_str().unwrap().to_owned()]);
    assert_eq!(first["vectors"], 5);
    assert_eq!(stub.take_embeddings().len(), 1);
    for (revision, model, prefix) in [
        (2, EMBED_MODEL, "Second: "),
        (4, OTHER_EMBED_MODEL, "Second: "),
    ] {
        bind_embedding(&h, revision, model, prefix).await;
        let built = build_semantic(&h).await;
        assert_eq!(built["complete"], true, "{built}");
        assert_ne!(built["index_version_id"], first["index_version_id"]);
        assert!(spaces.insert(built["semantic_identity"].as_str().unwrap().to_owned()));
        let requests = stub.take_embeddings();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].model, model);
        assert!(requests[0].inputs.iter().all(|i| i.starts_with(prefix)));
    }
    stub.shut_down();
}

#[tokio::test]
async fn semantic_inference_refuses_one_oversized_input_before_recording_an_attempt() {
    use munarium_providers::OpenAiCompatibleEndpoint;

    let Some(url) = db_url("ix4_oversized_input") else {
        return;
    };
    const PASSAGE: &str = "A violet atlas entry.";
    let h = harness_with_sources(url, true, &[("atlas.txt", PASSAGE)]).await;
    let stub = start_stub().await;
    let prefix = "Q:\\\nβ".repeat(160);
    let bytes =
        OpenAiCompatibleEndpoint::embed_request_bytes(EMBED_MODEL, &[format!("{prefix}{PASSAGE}")]);
    configure_semantic(&h, &stub, 32, bytes - 1).await;
    bind_embedding(&h, 0, EMBED_MODEL, &prefix).await;
    let job = enqueue_semantic(&h).await;
    let before_calls = stub.calls().all();
    let attempts = "SELECT count(*) FROM inference_attempts WHERE tenant_id = $1";
    let before_attempts = scalar_i64(&h, attempts).await;

    let error = crate::inference::run_semantic_job(h.scope(), &job, None, None, None)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("(request_bytes)"), "{error}");
    assert_eq!(stub.calls().all(), before_calls);
    assert_eq!(
        scalar_i64(&h, attempts).await - before_attempts,
        0,
        "the oversized build must create zero attempt rows"
    );
    stub.shut_down();
}

#[tokio::test]
async fn semantic_inference_timeout_leaves_the_batch_pending() {
    use munarium_core::inference::StagePolicy;
    use munarium_providers::{parse_provider_config, OpenAiCompatibleEndpoint};
    use munarium_retrieval::inference::{EmbeddingStage, SemanticBuildLimits};
    use munarium_retrieval::SemanticSpace;
    use std::time::Duration;

    let Some(url) = db_url("ix4_batch_timeout") else {
        return;
    };
    let h = harness(url, true).await;
    let stub = start_stub().await;
    let cfg = parse_provider_config(&config_yaml(&stub.base, 1_000_000, None)).unwrap();
    let retrieval = h.state.retrieval_for(&h.tenant).unwrap();
    let space = SemanticSpace::from_descriptor(json!({"model": EMBED_MODEL}), DIMS).unwrap();
    let index = retrieval
        .build_semantic_index(&h.collection, 400, 1, &space)
        .await
        .unwrap();
    let stage = EmbeddingStage {
        policy: StagePolicy::Require,
        endpoint: Ok(Arc::new(
            OpenAiCompatibleEndpoint::new(
                &cfg.spec,
                &munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
            )
            .unwrap(),
        )),
        binding: "test".into(),
        model: EMBED_MODEL.into(),
        space,
        query_instruction: String::new(),
        passage_instruction: String::new(),
    };
    let pause = stub.pause_embedding_after(0);
    let error = retrieval
        .fill_semantic_index(
            &h.collection,
            &index.id,
            &stage,
            SemanticBuildLimits {
                max_batch: 32,
                max_request_bytes: 65536,
                batch_timeout: Duration::from_secs(2),
            },
            None,
            None,
        )
        .await
        .unwrap_err();
    pause.resume.notify_one();
    assert!(error.to_string().contains("(timeout)"), "{error}");
    assert_eq!(stub.take_embeddings().len(), 1);
    let coverage = retrieval
        .semantic_coverage(&h.collection, &index.id)
        .await
        .unwrap();
    assert_eq!((coverage.chunks, coverage.vectors), (3, 0));
    stub.shut_down();
}

#[tokio::test]
async fn semantic_inference_success_after_cancel_or_reclaim_cannot_write() {
    let Some(url) = db_url("ix4_fenced_storage") else {
        return;
    };
    in_isolated_job_database(url, check_semantic_job_fences).await;
}

#[tokio::test]
async fn semantic_inference_draining_signal_prevents_writes_after_a_deduplicated_call() {
    let Some(url) = db_url("ix4_stopped_batch") else {
        return;
    };
    in_isolated_job_database(url, check_semantic_draining_signal).await;
}

async fn in_isolated_job_database<F, Fut>(url: String, check: F)
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    use sqlx::Connection as _;

    // Claims are global. Use a fresh database so other suites cannot take
    // these jobs or have their jobs taken here.
    let name = format!("munarium_ix4_{}", uuid::Uuid::new_v4().simple());
    let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await
        .unwrap();
    let mut isolated_url = reqwest::Url::parse(&url).unwrap();
    isolated_url.set_path(&format!("/{name}"));
    let result = tokio::spawn(check(isolated_url.to_string())).await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&mut admin)
        .await
        .unwrap();
    result.unwrap();
}

async fn check_semantic_draining_signal(url: String) {
    use munarium_providers::OpenAiCompatibleEndpoint;
    use munarium_store_pg::jobs::{BuildJobs, JobFence, JobSignal, StopReason};
    use std::time::Duration;

    const CEDAR: &str = "Fictional cedar grove.";
    const ATLAS: &str = "A violet atlas entry.";
    let h = harness_with_sources(
        url,
        true,
        &[
            ("cedar-1.txt", CEDAR),
            ("cedar-2.txt", CEDAR),
            ("atlas.txt", ATLAS),
        ],
    )
    .await;
    let stub = start_stub().await;
    let prefix = "Q:\\\nβ".repeat(80);
    let inputs = [format!("{prefix}{CEDAR}"), format!("{prefix}{ATLAS}")];
    let limit = OpenAiCompatibleEndpoint::embed_request_bytes(EMBED_MODEL, &inputs);
    configure_semantic(&h, &stub, 32, limit).await;
    bind_embedding(&h, 0, EMBED_MODEL, &prefix).await;
    stub.take_embeddings();

    let queued = enqueue_semantic(&h).await;
    let jobs = BuildJobs::new(h.state.pg_pool().unwrap().clone());
    let job = jobs
        .claim_any("ix4-draining", 60, 3)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(job.job_id, queued.job_id);
    let fence = JobFence::of_claim(&job, "ix4-draining");
    let signal = JobSignal::new();
    let pause = stub.pause_embedding_after(0);
    let (result, ()) = tokio::join!(
        crate::inference::run_semantic_job(h.scope(), &job, Some(&fence), Some(&signal), None),
        async {
            tokio::time::timeout(Duration::from_secs(30), pause.received.notified())
                .await
                .expect("the endpoint prepared its reply");
            let requests = stub.take_embeddings();
            assert_eq!(requests.len(), 1);
            // The actual wire body fits exactly after packing three chunks
            // into two whole inputs, including the escaped instruction.
            assert_eq!(requests[0].bytes, limit);
            assert_eq!(requests[0].inputs.len(), inputs.len());
            assert_eq!(
                requests[0].inputs.iter().collect::<BTreeSet<_>>(),
                inputs.iter().collect::<BTreeSet<_>>()
            );
            signal.stop(StopReason::Draining);
            pause.resume.notify_one();
        }
    );
    // Draining leaves the database claim current. The post-reply stop check
    // must prevent writes even though the database fence would allow them.
    assert!(jobs.is_current(&fence).await.unwrap());
    assert_eq!(
        scalar_i64(
            &h,
            "SELECT count(*) FROM semantic_chunk_vectors WHERE tenant_id = $1"
        )
        .await,
        0
    );
    assert_eq!(result.unwrap_err().to_string(), fence.stale().to_string());
    stub.shut_down();
}

async fn check_semantic_job_fences(url: String) {
    use munarium_store_pg::jobs::{BuildJobs, JobFence, JobSignal};
    use std::time::Duration;

    let h = harness(url, true).await;
    let stub = start_stub().await;
    configure_semantic(&h, &stub, 1, 65536).await;
    bind_embedding(&h, 0, EMBED_MODEL, "").await;
    stub.take_embeddings();
    let pool = h.state.pg_pool().unwrap();
    let jobs = BuildJobs::new(pool.clone());
    let vector_count = "SELECT count(*) FROM semantic_chunk_vectors WHERE tenant_id = $1";

    for (cancel, committed) in [(true, 0), (false, 1)] {
        let queued = enqueue_semantic(&h).await;
        let old = jobs.claim_any("ix4-old", 60, 3).await.unwrap().unwrap();
        assert_eq!(old.job_id, queued.job_id);
        let fence = JobFence::of_claim(&old, "ix4-old");
        let stale = fence.stale().to_string();
        let pause = stub.pause_embedding_after(committed as usize);
        let state = h.state.clone();
        let old_id = old.job_id.clone();
        let running = tokio::spawn(async move {
            // Leave the signal unset to exercise the database fence even if
            // a worker has yet to observe the loss of its claim.
            let signal = JobSignal::new();
            crate::datastore_jobs::run_one_job(&state, &old, Some(&fence), Some(&signal)).await
        });
        tokio::time::timeout(Duration::from_secs(10), pause.received.notified())
            .await
            .unwrap();
        assert_eq!(scalar_i64(&h, vector_count).await, committed);
        let reclaimed = if cancel {
            assert!(jobs.cancel(&h.tenant, &old_id).await.unwrap());
            None
        } else {
            sqlx::query("UPDATE index_build_jobs SET claimed_at = now() - interval '2 minutes' WHERE tenant_id = $1 AND job_id = $2")
                .bind(&h.tenant)
                .bind(&old_id)
                .execute(pool)
                .await
                .unwrap();
            let new = jobs.claim_any("ix4-new", 60, 3).await.unwrap().unwrap();
            assert_eq!(new.job_id, old_id);
            assert_eq!(new.attempts, 2);
            Some(new)
        };
        pause.resume.notify_one();
        assert_eq!(running.await.unwrap().unwrap_err().to_string(), stale);
        assert_eq!(scalar_i64(&h, vector_count).await, committed);
        assert_eq!(stub.take_embeddings().len(), committed as usize + 1);

        if let Some(new) = reclaimed {
            let fence = JobFence::of_claim(&new, "ix4-new");
            let built = crate::datastore_jobs::run_one_job(&h.state, &new, Some(&fence), None)
                .await
                .unwrap();
            assert_eq!(built["complete"], true, "{built}");
            assert_eq!(built["vectors"], 3);
            assert_eq!(
                stub.take_embeddings().len(),
                2,
                "resume must only embed the missing chunks"
            );
        }
    }
    assert_eq!(scalar_i64(&h, "SELECT count(*) FROM inference_attempts WHERE tenant_id = $1 AND purpose = 'build' AND outcome = 'succeeded' AND accounted_units > 0").await, 5);
    stub.shut_down();
}

/// COMPAT-T4: installation alone sends nothing. Default-off and even
/// enabled-but-unbound searches make zero outbound calls and return the
/// v1.4 response; the probe is refused while disabled; the hash index id is
/// the v1.4 identity.
#[tokio::test]
async fn default_off_makes_zero_outbound_calls() {
    let Some(url) = db_url("default_off") else {
        return;
    };
    let h = harness(url, false).await;
    let stub = start_stub().await;
    apply_config(&h, &config_yaml(&stub.base, 1_000_000, None)).await;

    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 200);
    assert!(body.get("execution").is_none(), "{body}");
    assert_eq!(body["envelope"]["index_version"], h.hash_index.as_str());
    assert_eq!(
        body["envelope"]["provider_fingerprint"],
        "local/local-hash@1/256"
    );

    let (status, refused) = call(
        &h.router,
        "POST",
        "/v1/providers/lens/inference-probe",
        MGMT,
        None,
    )
    .await;
    assert_eq!(status, 409, "{refused}");
    assert!(refused["type"]
        .as_str()
        .unwrap()
        .ends_with("/inference-not-qualified"));

    // A binding exists but the deployment switch is off: still nothing sent.
    let (status, _) = bind(&h, 0, None, json!({})).await;
    assert_eq!(status, 200);
    let (status, _) = search(&h, "orchid nebula").await;
    assert_eq!(status, 200);

    // Enabled, a binding, but nothing enrolled: still the v1.4 path.
    h.state.inference.set_enabled(true);
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 200);
    assert!(body.get("execution").is_none());
    assert_eq!(stub.calls().all(), 0, "no outbound call of any kind");
    assert_eq!(
        scalar_i64(
            &h,
            "SELECT count(*) FROM inference_attempts WHERE tenant_id = $1"
        )
        .await,
        0
    );
}

/// IR-1 to IR-4 end to end: probe, bind, queued semantic build, enroll,
/// serve both stages with receipts, then roll back with the endpoint down.
#[tokio::test]
async fn enrollment_serves_both_stages_and_rollback_needs_no_endpoint() {
    let Some(url) = db_url("lifecycle") else {
        return;
    };
    let h = harness(url, true).await;
    let (status, pinned) = search_at(&h, "orchid nebula survey", Some(&h.hash_index)).await;
    assert_eq!(status, 200, "{pinned}");
    let (stub, revision) = enrolled(&h, None).await;

    let (_, described) = call(
        &h.router,
        "GET",
        "/v1/collections/alpha/inference",
        MGMT,
        None,
    )
    .await;
    let semantic = described["semantic_index_id"].as_str().unwrap().to_string();
    // Index identity separation: a new index id beside the hash index.
    assert_ne!(semantic, h.hash_index);
    assert_eq!(described["active_index_id"], semantic.as_str());
    assert_eq!(described["prior_index_id"], h.hash_index.as_str());
    assert_eq!(described["state"], "enrolled");
    assert_eq!(described["semantic_chunks"], described["semantic_vectors"]);

    let before = stub.calls().inference();
    let (status, body) = search(&h, "orchid nebula survey").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["envelope"]["index_version"], semantic.as_str());
    assert!(body["envelope"]["provider_fingerprint"]
        .as_str()
        .unwrap()
        .starts_with("endpoint/sem-"));
    let stages = body["execution"]["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 2, "{body}");
    assert_eq!(stages[0]["stage"], "embedding");
    assert_eq!(stages[0]["applied"], true);
    assert_eq!(stages[0]["policy"], "require");
    assert_eq!(stages[1]["stage"], "reranking");
    assert_eq!(stages[1]["applied"], true);
    assert_eq!(
        stub.calls().inference(),
        before + 2,
        "one embed, one rerank"
    );
    // Reranked by the reference score: the hit holding every query token first.
    assert_eq!(body["hits"][0]["source_path"], "orchid.txt");
    // Citation identities survive the reorder.
    let chunk_ids: Vec<&Value> = body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| &h["chunk_id"])
        .collect();
    assert_eq!(
        body["envelope"]["chunk_ids"]
            .as_array()
            .unwrap()
            .iter()
            .collect::<Vec<_>>(),
        chunk_ids
    );

    // I2 attribution: serving attempts name the reader; build attempts the
    // job's initiating caller, with the job id.
    let rows = sqlx::query(
        "SELECT purpose, caller, job_id, collection_ids, usage_source FROM inference_attempts
          WHERE tenant_id = $1 ORDER BY started_at",
    )
    .bind(&h.tenant)
    .fetch_all(h.state.pg_pool().unwrap())
    .await
    .unwrap();
    use sqlx::Row as _;
    let serving: Vec<_> = rows
        .iter()
        .filter(|r| r.get::<String, _>("purpose") == "serving")
        .collect();
    assert_eq!(serving.len(), 2);
    assert!(serving
        .iter()
        .all(|r| r.get::<String, _>("caller") == "ir-reader-user"));
    assert!(serving
        .iter()
        .all(|r| r.get::<Vec<String>, _>("collection_ids") == vec![h.collection.clone()]));
    let build: Vec<_> = rows
        .iter()
        .filter(|r| r.get::<String, _>("purpose") == "build")
        .collect();
    assert!(!build.is_empty());
    assert!(build
        .iter()
        .all(|r| r.get::<String, _>("caller") == "ir-operator"
            && r.get::<Option<String>, _>("job_id").is_some()
            && r.get::<Option<String>, _>("usage_source").as_deref() == Some("provider_reported")));

    // Rollback with the endpoint gone: no call, the prior index serves.
    stub.shut_down();
    let calls = stub.calls().all();
    let (status, rolled) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/rollback",
        MGMT,
        Some(json!({"expected_revision": revision})),
    )
    .await;
    assert_eq!(status, 200, "{rolled}");
    assert_eq!(rolled["state"], "rolled_back");
    assert_eq!(rolled["active_index_id"], h.hash_index.as_str());
    let (status, body) = search(&h, "orchid nebula survey").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["envelope"]["index_version"], h.hash_index.as_str());
    assert_eq!(
        body["hits"], pinned["hits"],
        "restored hash candidates replay the pin"
    );
    assert!(
        body.get("execution").is_none(),
        "a rolled-back read is the v1.4 read"
    );
    assert_eq!(stub.calls().all(), calls);

    // A stale revision is a head conflict.
    let (status, _) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/rollback",
        MGMT,
        Some(json!({"expected_revision": revision})),
    )
    .await;
    assert_eq!(status, 409);
}

/// I1-T1: with the policy omitted, an outage is a typed refusal and never a
/// fallback; an explicit `prefer` serves the disclosed fallbacks; an invalid
/// rerank reply fails the stage.
#[tokio::test]
async fn outage_refuses_by_default_and_prefer_discloses_the_fallback() {
    let Some(url) = db_url("outage") else { return };
    let h = harness(url, true).await;
    let (stub, revision) = enrolled(&h, None).await;

    stub.set(Mode::Down);
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 503, "{body}");
    assert!(body["type"]
        .as_str()
        .unwrap()
        .ends_with("/inference-stage-unavailable"));
    assert!(body["detail"].as_str().unwrap().contains("stage=embedding"));
    assert_eq!(body["retry_action"], "retry_later");
    assert!(body.get("hits").is_none(), "no partial or fallback result");

    stub.set(Mode::Malformed);
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 503, "{body}");
    assert!(body["detail"].as_str().unwrap().contains("stage=reranking"));
    assert!(body["detail"]
        .as_str()
        .unwrap()
        .contains("reason=duplicate_index"));

    let refused = scalar_i64(
        &h,
        "SELECT count(*) FROM inference_stage_events WHERE tenant_id = $1 AND outcome = 'refused'",
    )
    .await;
    assert_eq!(refused, 2);

    // Explicit operator selection of `prefer`.
    let (status, rebound) = bind(&h, revision, Some("prefer"), json!({})).await;
    assert_eq!(status, 200, "{rebound}");
    stub.set(Mode::Down);
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 200, "{body}");
    let stages = body["execution"]["stages"].as_array().unwrap();
    assert_eq!(stages[0]["applied"], false);
    assert_eq!(stages[0]["fallback"], "lexical_only");
    assert_eq!(stages[0]["state"], "unavailable");
    assert_eq!(stages[0]["policy"], "prefer");
    assert_eq!(stages[0]["policy_revision"], revision + 1);
    assert_eq!(stages[1]["applied"], false);
    assert_eq!(stages[1]["fallback"], "fused_order");
    let legs: Vec<&str> = body["execution"]["legs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| l["leg"].as_str().unwrap())
        .collect();
    assert_eq!(legs, vec!["lexical"], "the vector leg is absent, not faked");
    assert!(!body["hits"].as_array().unwrap().is_empty());
    let fallbacks = scalar_i64(
        &h,
        "SELECT count(*) FROM inference_stage_events WHERE tenant_id = $1 AND outcome = 'fallback'",
    )
    .await;
    assert_eq!(fallbacks, 2);
}

/// I2: a denied reservation dispatches nothing; probe drift expires the
/// stage; shadow work reserves only from its own allocation and is metered
/// separately.
#[tokio::test]
async fn budgets_gate_dispatch_and_shadow_is_metered_separately() {
    let Some(url) = db_url("budgets") else { return };
    let h = harness(url, true).await;
    let stub = start_stub().await;
    // Room for the probe and the build, then a cap the serving share cannot
    // meet: shadow 3,000 of a 12,000 cap.
    apply_config(&h, &config_yaml(&stub.base, 12_000, Some(3_000))).await;
    let (_, probe) = call(
        &h.router,
        "POST",
        "/v1/providers/lens/inference-probe",
        MGMT,
        None,
    )
    .await;
    assert_eq!(probe["passed"], true, "{probe}");

    // Bound, not enrolled, with shadow reranking: serving is the v1.4 path,
    // the shadow comparison is metered as shadow.
    let (status, bound) = bind(&h, 0, None, json!({"rerank": true})).await;
    assert_eq!(status, 200, "{bound}");
    let (status, body) = search(&h, "orchid nebula survey").await;
    assert_eq!(status, 200);
    assert!(
        body.get("execution").is_none(),
        "shadow never changes the response"
    );
    let mut compared = 0;
    for _ in 0..50 {
        compared = scalar_i64(
            &h,
            "SELECT count(*) FROM inference_shadow_comparisons WHERE tenant_id = $1 AND outcome = 'compared'",
        )
        .await;
        if compared > 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(compared, 1);
    let shadow_reserved = scalar_i64(
        &h,
        "SELECT count(*) FROM token_budget_reservations WHERE tenant_id = $1 AND tier = 'shadow'",
    )
    .await;
    assert_eq!(
        shadow_reserved, 1,
        "shadow reserves from its own allocation"
    );
    assert_eq!(
        scalar_i64(
            &h,
            "SELECT count(*) FROM inference_attempts WHERE tenant_id = $1 AND purpose = 'shadow'"
        )
        .await,
        1
    );

    // Exhaust the serving share; the next serving call is denied before
    // dispatch: zero outbound calls, a typed budget refusal.
    let built = build_semantic(&h).await;
    assert_eq!(built["complete"], true, "{built}");
    let (status, enrolled) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/enroll",
        MGMT,
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, 200, "{enrolled}");
    sqlx::query(
        "INSERT INTO token_budget_reservations (id, tenant_id, config_name, tier, day, units, state)
         VALUES ($1 || '-fill', $1, 'lens', 'all', (now() AT TIME ZONE 'UTC')::date, 9000, 'settled')",
    )
    .bind(&h.tenant)
    .execute(h.state.pg_pool().unwrap())
    .await
    .unwrap();
    let before = stub.calls().all();
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 503, "{body}");
    assert!(body["detail"]
        .as_str()
        .unwrap()
        .contains("state=budget_exhausted"));
    assert_eq!(stub.calls().all(), before, "denied admission sends nothing");

    // Drift: a changed configuration text expires the probe.
    apply_config(&h, &config_yaml(&stub.base, 1_000_000, Some(3_000))).await;
    let (_, described) = call(
        &h.router,
        "GET",
        "/v1/collections/alpha/inference",
        MGMT,
        None,
    )
    .await;
    assert_eq!(
        described["stages"][0]["state"], "probe_failed",
        "{described}"
    );
    assert_eq!(described["stages"][0]["reason"], "no_current_probe");
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 503);
    assert!(body["detail"]
        .as_str()
        .unwrap()
        .contains("state=probe_failed"));
    assert_eq!(stub.calls().all(), before);
}

// ---------------------------------------------------------------------------
// SC2: shared and dedicated placement
// ---------------------------------------------------------------------------

/// A configuration like [`config_yaml`] with a declared placement.
fn placed_yaml(base: &str, placement: &str) -> String {
    config_yaml(base, 1_000_000, Some(50_000)).replace(
        "allowTestBackend: true}",
        &format!("allowTestBackend: true, placement: {placement}}}"),
    )
}

async fn bind_placed(h: &Harness, expected: u64, placement: Option<Value>) -> (u16, Value) {
    let mut body = json!({"expected_revision": expected, "provider_config": "lens",
        "embedding": {"model": EMBED_MODEL, "query_instruction": "Query: "},
        "rerank": {"model": RERANK_MODEL, "max_candidates": 10}});
    if let Some(p) = placement {
        body["placement"] = p;
    }
    call(
        &h.router,
        "PUT",
        "/v1/collections/alpha/inference",
        h.mgmt,
        Some(body),
    )
    .await
}

async fn probe(h: &Harness) -> (u16, Value) {
    call(
        &h.router,
        "POST",
        "/v1/providers/lens/inference-probe",
        h.mgmt,
        None,
    )
    .await
}

async fn describe_stage_reasons(h: &Harness) -> Vec<Value> {
    let (_, described) = call(
        &h.router,
        "GET",
        "/v1/collections/alpha/inference",
        h.mgmt,
        None,
    )
    .await;
    described["stages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| json!([s["state"], s["reason"]]))
        .collect()
}

fn refused_for(body: &Value, reason: &str) -> bool {
    body["detail"].as_str().is_some_and(|d| d.contains(reason))
}

/// SC2 rule, unit level: coverage, undeclared, dedicated and processing.
#[test]
fn sc2_placement_check_rules() {
    use munarium_api_types::inference::InferencePlacementRequirement as Req;
    use munarium_providers::openai_compatible::{Placement, PlacementMode};
    let rules = |pairs: &[(&str, &str)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let shared = Placement {
        mode: PlacementMode::Shared,
        tenants: vec!["t-a".into(), "t-b".into()],
        processing: rules(&[("location", "eu"), ("retention", "none")]),
    };
    let dedicated = Placement {
        mode: PlacementMode::Dedicated,
        tenants: vec![],
        processing: rules(&[("location", "eu")]),
    };
    let req = |isolation: &str, pairs: &[(&str, &str)]| Req {
        isolation: isolation.into(),
        processing: rules(pairs),
    };
    let check = crate::inference::placement_check;
    // Phase 6: nothing declared, nothing required.
    assert_eq!(check("t-a", None, None), Ok(()));
    // Coverage applies with or without a requirement.
    assert_eq!(check("t-a", Some(&shared), None), Ok(()));
    assert_eq!(
        check("t-c", Some(&shared), None),
        Err("placement_tenant_not_covered")
    );
    assert_eq!(
        check("t-c", Some(&shared), Some(&req("shared", &[]))),
        Err("placement_tenant_not_covered")
    );
    assert_eq!(check("t-c", Some(&dedicated), None), Ok(()));
    assert_eq!(
        check("t-a", None, Some(&req("shared", &[]))),
        Err("placement_undeclared")
    );
    assert_eq!(
        check("t-a", Some(&shared), Some(&req("dedicated", &[]))),
        Err("placement_dedicated_required")
    );
    assert_eq!(
        check(
            "t-a",
            Some(&dedicated),
            Some(&req("dedicated", &[("location", "eu")]))
        ),
        Ok(())
    );
    assert_eq!(
        check("t-a", Some(&dedicated), Some(&req("shared", &[]))),
        Ok(()),
        "a dedicated pool satisfies a collection that permits sharing"
    );
    assert_eq!(
        check(
            "t-a",
            Some(&shared),
            Some(&req("shared", &[("location", "eu")]))
        ),
        Ok(())
    );
    for incompatible in [
        &[("location", "us")][..],
        &[("retention", "30d")][..],
        &[("isolation", "process")][..],
    ] {
        assert_eq!(
            check("t-a", Some(&shared), Some(&req("shared", incompatible))),
            Err("placement_processing_incompatible"),
            "{incompatible:?}"
        );
    }
}

/// SC2-T2 (local): a shared pool that does not explicitly list the tenant
/// receives nothing on probe, bind, serving or build paths; listing the
/// tenant admits it; withdrawing coverage stops it again before any send.
#[tokio::test]
async fn sc2_shared_placement_requires_explicit_tenant_coverage() {
    let Some(url) = db_url("sc2_coverage") else {
        return;
    };
    let h = harness(url, true).await;
    let stub = start_stub().await;
    let uncovered = "{mode: shared, tenants: [ir-other-tenant], processing: {location: eu}}";
    apply_config(&h, &placed_yaml(&stub.base, uncovered)).await;
    let (status, body) = probe(&h).await;
    assert_eq!(status, 409, "{body}");
    assert!(refused_for(&body, "placement_tenant_not_covered"), "{body}");
    let (status, body) = bind_placed(&h, 0, None).await;
    assert_eq!(status, 409, "{body}");
    assert!(refused_for(&body, "placement_tenant_not_covered"), "{body}");
    assert_eq!(stub.calls().all(), 0, "nothing reaches an uncovered pool");

    let covered = format!(
        "{{mode: shared, tenants: [ir-other-tenant, {}], processing: {{location: eu}}}}",
        h.tenant
    );
    apply_config(&h, &placed_yaml(&stub.base, &covered)).await;
    let (status, body) = probe(&h).await;
    assert_eq!((status, &body["passed"]), (200, &json!(true)), "{body}");
    let (status, bound) = bind_placed(&h, 0, None).await;
    assert_eq!(status, 200, "{bound}");
    assert_eq!(
        bound["placement"],
        json!({"isolation": "shared", "processing": {"location": "eu"}}),
        "a first binding records the declared placement"
    );
    assert_eq!(build_semantic(&h).await["complete"], true);
    let (status, body) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/enroll",
        MGMT,
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 200, "{body}");

    // Coverage withdrawn: every stage stops before any client is used.
    apply_config(&h, &placed_yaml(&stub.base, uncovered)).await;
    assert_eq!(
        describe_stage_reasons(&h).await,
        vec![
            json!(["unconfigured", "placement_tenant_not_covered"]),
            json!(["unconfigured", "placement_tenant_not_covered"])
        ]
    );
    let before = stub.calls().all();
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 503, "{body}");
    assert!(refused_for(&body, "placement_tenant_not_covered"), "{body}");
    let (status, job) = call(
        &h.router,
        "POST",
        "/v1/index-build-jobs",
        READER,
        Some(json!({"kind": "semantic", "collection_id": h.collection})),
    )
    .await;
    assert_eq!(status, 200, "{job}");
    let jobs = munarium_store_pg::jobs::BuildJobs::new(h.state.pg_pool().unwrap().clone());
    let job = jobs
        .get(&h.tenant, job["job_id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert!(
        crate::datastore_jobs::run_one_job(&h.state, &job, None, None)
            .await
            .is_err()
    );
    assert_eq!(stub.calls().all(), before, "zero sends after coverage ends");
}

/// SC2-T3 (local): the dedicated pool is lost and the configuration is
/// repointed at a shared pool that covers the tenant and passes its probe.
/// The binding recorded `dedicated`, so the stages refuse and the shared
/// pool receives no content, under `require` and under `prefer` alike; a
/// rebind that omits the requirement keeps it; only an explicit `shared`
/// requirement admits the shared pool.
#[tokio::test]
async fn sc2_lost_dedicated_capacity_never_falls_over_to_a_shared_pool() {
    let Some(url) = db_url("sc2_dedicated") else {
        return;
    };
    let h = harness(url, true).await;
    let dedicated = start_stub().await;
    let shared = start_stub().await;
    apply_config(&h, &placed_yaml(&dedicated.base, "{mode: dedicated}")).await;
    assert_eq!(probe(&h).await.0, 200);
    let (status, bound) = bind_placed(&h, 0, None).await;
    assert_eq!(status, 200, "{bound}");
    assert_eq!(bound["placement"], json!({"isolation": "dedicated"}));
    assert_eq!(build_semantic(&h).await["complete"], true);
    let (status, body) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/enroll",
        MGMT,
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let revision = body["revision"].as_u64().unwrap();
    assert_eq!(search(&h, "orchid nebula").await.0, 200);

    // Dedicated capacity is lost; the configuration now names a shared pool.
    dedicated.shut_down();
    let shared_placement = format!(
        "{{mode: shared, tenants: [{}], processing: {{location: eu}}}}",
        h.tenant
    );
    apply_config(&h, &placed_yaml(&shared.base, &shared_placement)).await;
    let (status, body) = probe(&h).await;
    assert_eq!(status, 200, "{body}");
    let after_probe = shared.calls().inference();
    assert_eq!(
        describe_stage_reasons(&h).await,
        vec![
            json!(["unconfigured", "placement_dedicated_required"]),
            json!(["unconfigured", "placement_dedicated_required"])
        ]
    );
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 503, "{body}");
    assert!(refused_for(&body, "placement_dedicated_required"), "{body}");

    // A rebind that omits the requirement keeps `dedicated` and is refused.
    let (status, body) = bind_placed(&h, revision, None).await;
    assert_eq!(status, 409, "{body}");
    assert!(refused_for(&body, "placement_dedicated_required"), "{body}");

    // Under `prefer` the collection's own fallback applies, still with no
    // dispatch to the shared pool. (Set directly: the bind itself is
    // refused while the requirement cannot be met.)
    sqlx::query(
        "UPDATE collection_inference_bindings
            SET embedding = embedding || '{\"policy\": \"prefer\"}'::jsonb,
                rerank = rerank || '{\"policy\": \"prefer\"}'::jsonb
          WHERE tenant_id = $1",
    )
    .bind(&h.tenant)
    .execute(h.state.pg_pool().unwrap())
    .await
    .unwrap();
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 200, "{body}");
    let stages = body["execution"]["stages"].as_array().unwrap();
    assert_eq!(stages[0]["fallback"], "lexical_only", "{body}");
    assert_eq!(stages[0]["reason"], "placement_dedicated_required");
    assert_eq!(stages[1]["fallback"], "fused_order");
    assert_eq!(
        shared.calls().inference(),
        after_probe,
        "no content reached the shared pool"
    );

    // Only an explicit operator decision admits the shared pool.
    let (status, body) = bind_placed(&h, revision, Some(json!({"isolation": "shared"}))).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["placement"], json!({"isolation": "shared"}));
    for stage in describe_stage_reasons(&h).await {
        assert!(
            !stage[1].as_str().unwrap_or("").starts_with("placement_"),
            "{stage}"
        );
    }
}

/// SC2: processing rules must match; a requirement needs a declaration; an
/// existing Phase 6 configuration and binding are unchanged.
#[tokio::test]
async fn sc2_processing_rules_must_be_compatible_and_phase6_is_unchanged() {
    let Some(url) = db_url("sc2_processing") else {
        return;
    };
    let h = harness(url, true).await;
    let stub = start_stub().await;
    apply_config(&h, &config_yaml(&stub.base, 1_000_000, Some(50_000))).await;
    let (status, bound) = bind_placed(&h, 0, None).await;
    assert_eq!(status, 200, "{bound}");
    assert!(bound.get("placement").is_none(), "Phase 6 shape: {bound}");
    let history: Value = sqlx::query_scalar(
        "SELECT binding FROM collection_inference_binding_history WHERE tenant_id = $1",
    )
    .bind(&h.tenant)
    .fetch_one(h.state.pg_pool().unwrap())
    .await
    .unwrap();
    assert!(history.get("placement").is_none(), "{history}");

    let (status, body) = bind_placed(&h, 1, Some(json!({"isolation": "shared"}))).await;
    assert_eq!(status, 409, "{body}");
    assert!(refused_for(&body, "placement_undeclared"), "{body}");
    let (status, body) = bind_placed(&h, 1, Some(json!({"isolation": "pooled"}))).await;
    assert_eq!(status, 400, "{body}");

    let declared = format!(
        "{{mode: shared, tenants: [{}], processing: {{location: eu, retention: 30d}}}}",
        h.tenant
    );
    apply_config(&h, &placed_yaml(&stub.base, &declared)).await;
    // The existing Phase 6 binding is not pinned by a later declaration.
    let (status, body) = bind_placed(&h, 1, None).await;
    assert_eq!(status, 200, "{body}");
    assert!(body.get("placement").is_none(), "{body}");
    for (requirement, reason) in [
        (
            json!({"isolation": "shared", "processing": {"location": "eu", "retention": "none"}}),
            "placement_processing_incompatible",
        ),
        (
            json!({"isolation": "shared", "processing": {"jurisdiction": "eu"}}),
            "placement_processing_incompatible",
        ),
        (
            json!({"isolation": "dedicated"}),
            "placement_dedicated_required",
        ),
    ] {
        let (status, body) = bind_placed(&h, 2, Some(requirement.clone())).await;
        assert_eq!(status, 409, "{requirement}: {body}");
        assert!(refused_for(&body, reason), "{requirement}: {body}");
    }
    let (status, body) = bind_placed(
        &h,
        2,
        Some(json!({"isolation": "shared", "processing": {"location": "eu"}})),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        body["placement"],
        json!({"isolation": "shared", "processing": {"location": "eu"}})
    );

    // A later incompatible declaration stops the stages before any send.
    let moved = format!(
        "{{mode: shared, tenants: [{}], processing: {{location: us, retention: 30d}}}}",
        h.tenant
    );
    apply_config(&h, &placed_yaml(&stub.base, &moved)).await;
    assert_eq!(
        describe_stage_reasons(&h).await,
        vec![
            json!(["unconfigured", "placement_processing_incompatible"]),
            json!(["unconfigured", "placement_processing_incompatible"])
        ]
    );
    assert_eq!(stub.calls().inference(), 0);
}

// ---------------------------------------------------------------------------
// Qwen3 instructions (hub ADR 0029)
// ---------------------------------------------------------------------------

/// The Qwen3 model cards' example retrieval task.
const QWEN3_TASK: &str =
    "Given a web search query, retrieve relevant passages that answer the query";

async fn bind_stages(h: &Harness, expected: u64, embedding: Value, rerank: Value) -> (u16, Value) {
    call(
        &h.router,
        "PUT",
        &format!("/v1/collections/{}/inference", h.collection),
        h.mgmt,
        Some(
            json!({"expected_revision": expected, "provider_config": "lens",
            "embedding": embedding, "rerank": rerank}),
        ),
    )
    .await
}

fn rerank_receipt(body: &Value) -> &Value {
    let stages = body["execution"]["stages"].as_array().unwrap();
    assert_eq!(stages[1]["stage"], "reranking", "{body}");
    &stages[1]
}

/// The rerank instruction: unset sends the query and records the identity
/// exactly as before; set sends the Qwen3-Reranker card's query part and
/// records an identity that changes with the instruction.
#[tokio::test]
async fn rerank_instruction_is_the_qwen3_card_query_and_part_of_the_identity() {
    let Some(url) = db_url("rerank_instruction") else {
        return;
    };
    let h = harness(url, true).await;
    let (stub, revision) = enrolled(&h, None).await;
    let embedding = json!({"model": EMBED_MODEL, "query_instruction": "Query: "});

    // Unset: the wire query is the read's query, byte for byte, and the
    // identity is the model name, as in Phase 6.
    let (status, body) = search(&h, "orchid nebula survey").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(stub.last_query().as_deref(), Some("orchid nebula survey"));
    assert_eq!(rerank_receipt(&body)["identity"], RERANK_MODEL);
    assert_eq!(rerank_receipt(&body)["applied"], true);
    let (_, described) = call(
        &h.router,
        "GET",
        "/v1/collections/alpha/inference",
        MGMT,
        None,
    )
    .await;
    assert!(
        described["rerank"].get("instruction").is_none(),
        "{described}"
    );
    assert_eq!(described["stages"][1]["identity"], RERANK_MODEL);
    let semantic = described["semantic_index_id"].clone();
    let stored: Value =
        sqlx::query_scalar("SELECT rerank FROM collection_inference_bindings WHERE tenant_id = $1")
            .bind(&h.tenant)
            .fetch_one(h.state.pg_pool().unwrap())
            .await
            .unwrap();
    assert!(stored.get("instruction").is_none(), "{stored}");

    // Malformed instructions are refused before anything is stored.
    let long = "x".repeat(1_025);
    for bad in ["", "   ", "two\nlines", "tab\there", long.as_str()] {
        let (status, body) = bind_stages(
            &h,
            revision,
            embedding.clone(),
            json!({"model": RERANK_MODEL, "max_candidates": 10, "instruction": bad}),
        )
        .await;
        assert_eq!(status, 400, "{bad:?}: {body}");
    }

    // Set: a rebind; the wire query is exactly the card's query part.
    let (status, rebound) = bind_stages(
        &h,
        revision,
        embedding.clone(),
        json!({"model": RERANK_MODEL, "max_candidates": 10, "instruction": QWEN3_TASK}),
    )
    .await;
    assert_eq!(status, 200, "{rebound}");
    assert_eq!(rebound["rerank"]["instruction"], QWEN3_TASK);
    assert_eq!(
        rebound["semantic_index_id"], semantic,
        "the semantic space is unchanged"
    );
    let (status, body) = search(&h, "orchid nebula survey").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        stub.last_query().unwrap().as_bytes(),
        b"<Instruct>: Given a web search query, retrieve relevant passages that answer the query\n<Query>: orchid nebula survey"
    );
    let first = rerank_receipt(&body)["identity"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(
        first.starts_with(&format!("{RERANK_MODEL}#instruct-")),
        "{first}"
    );
    assert!(
        !first.contains("web search"),
        "the identity carries no instruction text"
    );
    assert_eq!(rerank_receipt(&body)["policy_revision"], revision + 1);
    assert_eq!(rebound["stages"][1]["identity"], first.as_str());
    assert_eq!(body["hits"][0]["source_path"], "orchid.txt");

    // A changed instruction is a changed identity.
    let (status, changed) = bind_stages(
        &h,
        revision + 1,
        embedding.clone(),
        json!({"model": RERANK_MODEL, "max_candidates": 10,
               "instruction": "Find the passage that answers the question"}),
    )
    .await;
    assert_eq!(status, 200, "{changed}");
    let (_, body) = search(&h, "orchid nebula survey").await;
    let second = rerank_receipt(&body)["identity"].as_str().unwrap();
    assert!(second.starts_with(&format!("{RERANK_MODEL}#instruct-")));
    assert_ne!(second, first);
    assert_eq!(
        stub.last_query().as_deref(),
        Some(
            "<Instruct>: Find the passage that answers the question\n<Query>: orchid nebula survey"
        )
    );

    // Removing it restores the unchanged query and the model identity.
    let (status, _) = bind_stages(
        &h,
        revision + 2,
        embedding,
        json!({"model": RERANK_MODEL, "max_candidates": 10}),
    )
    .await;
    assert_eq!(status, 200);
    let (_, body) = search(&h, "orchid nebula survey").await;
    assert_eq!(rerank_receipt(&body)["identity"], RERANK_MODEL);
    assert_eq!(stub.last_query().as_deref(), Some("orchid nebula survey"));
}

/// The embedding `query_instruction` is a full literal prefix. The Qwen3
/// recommendation, `Instruct: {task}\nQuery:` with no trailing space, puts
/// the card's exact query on the wire; passages carry no prefix.
#[tokio::test]
async fn qwen3_embedding_query_instruction_is_the_card_format() {
    let Some(url) = db_url("qwen3_embedding_prefix") else {
        return;
    };
    let h = harness(url, true).await;
    let stub = start_stub().await;
    apply_config(&h, &config_yaml(&stub.base, 1_000_000, None)).await;
    let (_, probe) = call(
        &h.router,
        "POST",
        "/v1/providers/lens/inference-probe",
        MGMT,
        None,
    )
    .await;
    assert_eq!(probe["passed"], true, "{probe}");
    let instruction = format!("Instruct: {QWEN3_TASK}\nQuery:");
    let (status, bound) = bind_stages(
        &h,
        0,
        json!({"model": EMBED_MODEL, "query_instruction": instruction}),
        json!({"model": RERANK_MODEL, "max_candidates": 10, "instruction": QWEN3_TASK}),
    )
    .await;
    assert_eq!(status, 200, "{bound}");
    let built = build_semantic(&h).await;
    assert_eq!(built["complete"], true, "{built}");
    assert!(
        stub.last_input()
            .iter()
            .all(|p| !p.starts_with("Instruct:")),
        "passages are sent without a prefix"
    );
    let (status, enrolled) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/enroll",
        MGMT,
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, 200, "{enrolled}");
    let (status, body) = search(&h, "orchid nebula survey").await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        stub.last_input()[0].as_bytes(),
        b"Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:orchid nebula survey"
    );
    assert_eq!(
        stub.last_query().unwrap().as_bytes(),
        b"<Instruct>: Given a web search query, retrieve relevant passages that answer the query\n<Query>: orchid nebula survey"
    );
}

// ---------------------------------------------------------------------------
// the governed path is the only path
// ---------------------------------------------------------------------------

/// `POST /v1/providers` with a YAML body, as the tenant's rw caller.
async fn apply_rest(h: &Harness, yaml: &str) -> (u16, Value) {
    let response = h
        .router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/v1/providers")
                .header("authorization", format!("Bearer {}", h.reader))
                .header("x-munarium-uid", "ir-operator")
                .header("content-type", "text/yaml")
                .body(Body::from(yaml.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// The generic provider routes (`embed`, `complete`, `health`) refuse an
/// `openai-compatible` configuration with a typed problem and send nothing,
/// whatever the deployment switch, placement, probe or budget would say:
/// tenant text never reaches an inference endpoint unmetered.
#[tokio::test]
async fn generic_provider_routes_never_reach_an_inference_endpoint() {
    let Some(url) = db_url("generic_routes") else {
        return;
    };
    let h = harness(url, false).await;
    let stub = start_stub().await;
    // A shared pool that does not list this tenant.
    let uncovered = "{mode: shared, tenants: [ir-other-tenant], processing: {location: eu}}";
    apply_config(&h, &placed_yaml(&stub.base, uncovered)).await;
    for enabled in [false, true] {
        h.state.inference.set_enabled(enabled);
        for (method, uri, token, body) in [
            (
                "POST",
                "/v1/providers/lens/embed",
                READER,
                Some(json!({"inputs": ["confidential tenant text"]})),
            ),
            (
                "POST",
                "/v1/providers/lens/embed",
                READER,
                Some(json!({"inputs": ["confidential tenant text"], "model": EMBED_MODEL})),
            ),
            (
                "POST",
                "/v1/providers/lens/complete",
                READER,
                Some(json!({"prompt": "confidential tenant text", "model": EMBED_MODEL})),
            ),
            ("GET", "/v1/providers/lens/health", READER, None),
            ("GET", "/v1/providers/lens/health", MGMT, None),
        ] {
            let (status, body) = call(&h.router, method, uri, token, body).await;
            assert_eq!(status, 409, "{enabled} {method} {uri}: {body}");
            assert!(
                body["type"]
                    .as_str()
                    .is_some_and(|t| t.ends_with("/inference-not-qualified")),
                "{uri}: {body}"
            );
            assert!(refused_for(&body, "governed inference routes"), "{body}");
        }
    }
    assert_eq!(stub.calls().all(), 0, "no outbound call of any kind");
    for table in ["token_budget_reservations", "inference_attempts"] {
        assert_eq!(
            scalar_i64(
                &h,
                &format!("SELECT count(*) FROM {table} WHERE tenant_id = $1")
            )
            .await,
            0,
            "{table}: nothing was metered because nothing was sent"
        );
    }
}

/// I2: the daily cap is required of an inference configuration at apply,
/// and a stored configuration without one (written before the rule) is
/// neither probed nor served: zero outbound calls.
#[tokio::test]
async fn an_inference_configuration_without_a_daily_cap_sends_nothing() {
    let Some(url) = db_url("daily_cap_required") else {
        return;
    };
    let h = harness(url, true).await;
    let (stub, _) = enrolled(&h, None).await;
    let capped = config_yaml(&stub.base, 1_000_000, Some(50_000));
    let uncapped = capped.replace(
        "  budgets: {dailyTotalTokens: 1000000, shadowDailyTokens: 50000}\n",
        "",
    );
    assert_ne!(capped, uncapped);
    // A stored uncapped text (as if applied before the rule) with a passing
    // probe recorded after it: still nothing is probed, built or served.
    let pool = h.state.pg_pool().unwrap();
    sqlx::query(
        "UPDATE provider_configs SET yaml = $3, text_changed_at = now()
          WHERE tenant_id = $1 AND name = $2",
    )
    .bind(&h.tenant)
    .bind("lens")
    .bind(&uncapped)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO inference_probes
             (tenant_id, probe_id, provider_config, config_hash, endpoint_fingerprint,
              passed, checks, probed_by, probed_at)
         VALUES ($1, 'forged-probe', 'lens', $2, 'fp', true, '[]'::jsonb, 'test',
                 now() + interval '1 second')",
    )
    .bind(&h.tenant)
    .bind(crate::state::request_hash(uncapped.as_bytes()))
    .execute(pool)
    .await
    .unwrap();
    let before = stub.calls().all();
    let (status, body) = probe(&h).await;
    assert_eq!(status, 409, "{body}");
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 503, "{body}");
    assert!(refused_for(&body, "state=unconfigured"), "{body}");
    assert_eq!(
        stub.calls().all(),
        before,
        "an uncapped configuration sends nothing"
    );
    // And such a text can no longer be applied.
    let (status, body) = apply_rest(&h, &uncapped).await;
    assert_eq!(status, 400, "{body}");
    assert!(refused_for(&body, "dailyTotalTokens"), "{body}");
}

/// IR-1: a probe is valid only after the configuration text's latest change.
/// Re-applying identical text keeps it; a change and a revert to the earlier
/// text expire it, and the stages refuse with zero calls until a new probe.
#[tokio::test]
async fn reverting_a_configuration_needs_a_fresh_probe() {
    let Some(url) = db_url("probe_revert") else {
        return;
    };
    let h = harness(url, true).await;
    let (stub, _) = enrolled(&h, None).await;
    let a = config_yaml(&stub.base, 1_000_000, Some(50_000));
    let b = config_yaml(&stub.base, 2_000_000, Some(50_000));
    apply_config(&h, &a).await;
    assert_eq!(
        describe_stage_reasons(&h).await,
        vec![json!(["ready", null]), json!(["ready", null])],
        "identical text is not drift"
    );
    apply_config(&h, &b).await;
    apply_config(&h, &a).await;
    assert_eq!(
        describe_stage_reasons(&h).await,
        vec![
            json!(["probe_failed", "no_current_probe"]),
            json!(["probe_failed", "no_current_probe"])
        ],
        "a revert does not revive the earlier probe"
    );
    let before = stub.calls().all();
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 503, "{body}");
    assert!(refused_for(&body, "state=probe_failed"), "{body}");
    assert_eq!(stub.calls().all(), before);
    let (status, body) = probe(&h).await;
    assert_eq!((status, &body["passed"]), (200, &json!(true)), "{body}");
    let (status, body) = search(&h, "orchid nebula").await;
    assert_eq!(status, 200, "{body}");
}

#[path = "inference_fanout_tests.rs"]
mod fanout;

#[tokio::test]
async fn metadata_filter_precedes_semantic_candidates_and_reranking() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        return;
    };
    let h = harness_with_sources(
        url,
        true,
        &[
            ("a.txt", "orchid nebula"),
            ("b.txt", "orchid galaxy"),
            ("c.txt", "garden orchard"),
        ],
    )
    .await;
    let (stub, _) = enrolled(&h, None).await;
    let filter = json!({"collections":["alpha"],"source_path_prefixes":["c."]});
    let (status, out) = call(
        &h.router,
        "POST",
        "/v1/search",
        h.reader,
        Some(json!({"query":"orchid nebula","top_k":1,"filter":filter})),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(out["hits"][0]["source_path"], "c.txt");
    let before = stub.calls().rerank.load(AtomicOrdering::SeqCst);
    let filter = json!({"collections":["alpha"],"source_path_prefixes":["b.", "c."]});
    let (status, out) = call(
        &h.router,
        "POST",
        "/v1/search",
        h.reader,
        Some(json!({"query":"orchid nebula","top_k":2,"filter":filter})),
    )
    .await;
    assert_eq!(status, 200, "{out}");
    assert_eq!(stub.calls().rerank.load(AtomicOrdering::SeqCst), before + 1);
    assert_eq!(out["hits"].as_array().unwrap().len(), 2);
    assert_eq!(out["hits"][0]["source_path"], "b.txt");
    assert_eq!(out["hits"][1]["source_path"], "c.txt");
}

/// In datastore mode a semantic collection that the selector leaves on
/// PostgreSQL is searched there, alone and with others. One that it routes to
/// the datastore is refused, and nothing is sent to the endpoint, until a copy
/// with the learned vectors serves. Then it gives the same ranking.
#[tokio::test]
async fn datastore_mode_searches_semantic_collections_on_both_engines() {
    use munarium_datastore::hydrate::{CacheBudget, L1Cache};
    use munarium_retrieval::backfill::backfill_one;
    use munarium_retrieval::damage::{DamageGuard, DamageMode};
    use munarium_retrieval::inference::FanOutRead;
    use munarium_retrieval::mirror::{
        LocalStoreFactory, MirrorContext, MirrorOutcome, MirrorTarget, VectorPolicy,
    };
    use munarium_retrieval::{Retrieval, RetrievalMode};
    use munarium_store_pg::artifacts::{ArtifactCatalog, BindingSlot};
    use munarium_store_pg::attempts::BuildAttempts;
    use munarium_store_pg::rollout::{RolloutChange, RolloutSelector};

    let Some(url) = db_url("datastore_mode_semantic") else {
        return;
    };
    let h = harness(url, true).await;
    let (stub, _) = enrolled(&h, None).await;
    let pool = h.state.pg_pool().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let budget = CacheBudget::new(64 * 1024 * 1024, 32 * 1024 * 1024).unwrap();
    let parts = crate::datastore_serving::DatastoreParts::from_parts(
        Arc::new(L1Cache::new(dir.path().join("l1"), budget).unwrap()),
        Arc::new(LocalStoreFactory::new(dir.path())),
        munarium_retrieval::executor::L0Cache::new(1),
        Arc::new(DamageGuard::new(DamageMode::Off, "test")),
        None,
        None,
    );
    let pg = h.state.retrieval_for(&h.tenant).unwrap();
    let service = Retrieval::new(pg.reference().clone(), RetrievalMode::Datastore)
        .with_serving(parts.serving_plane(pool, &h.tenant))
        .with_inference(Arc::new(crate::inference::Governor {
            runtime: h.state.inference.clone(),
            tenant: h.tenant.clone(),
            decided: Default::default(),
        }));
    let prepared = service.prepare_query("orchid nebula", &Default::default());
    let col = h.collection.as_str();

    let (found, execution) = service
        .search_documents(col, &prepared, None, None, None)
        .await
        .unwrap();
    assert!(!found.hits.is_empty());
    assert_eq!(execution.engine, "postgresql");
    assert!(execution.stages[0].applied, "{:?}", execution.stages);
    let read = FanOutRead::default();
    let before = stub.calls().inference();
    service
        .prepare_fan_out(&read, &[(col, None, &prepared)])
        .await;
    assert_eq!(stub.calls().inference(), before + 1);
    let (found, _) = service
        .search_fan_out(&read, col, &prepared, None)
        .await
        .unwrap();
    assert!(!found.hits.is_empty());
    assert_eq!(stub.calls().inference(), before + 1, "the vector is reused");

    RolloutSelector::new(pool.clone(), &h.tenant)
        .create(
            "collection",
            col,
            RolloutChange {
                serving: "datastore",
                prewarm_staged: false,
                changed_by: "test",
                reason: None,
            },
        )
        .await
        .unwrap();
    let read = FanOutRead::default();
    service
        .prepare_fan_out(&read, &[(col, None, &prepared)])
        .await;
    let refused = service
        .search_documents(col, &prepared, None, None, None)
        .await
        .unwrap_err();
    assert!(
        refused.to_string().contains("engine_unsupported"),
        "{refused}"
    );
    assert_eq!(stub.calls().inference(), before + 1, "nothing was sent");

    let (version, _) = pg
        .reference()
        .resolve_index_version(col, None)
        .await
        .unwrap();
    let mut ctx = MirrorContext {
        part_passages: None,
        catalog: ArtifactCatalog::new(pool.clone(), &h.tenant),
        attempts: BuildAttempts::new(pool.clone(), &h.tenant),
        stores: Arc::new(LocalStoreFactory::new(dir.path())),
        node_id: "test".into(),
        staging_root: dir.path().join("staging"),
        artifact_prefix: "v1".into(),
        tenant_path_hash: "t0000".into(),
        faults: None,
        observer: None,
        vector_policy: VectorPolicy {
            approx_threshold: None,
            ..Default::default()
        },
        job_fence: None,
        job_signal: None,
        publication_damage: None,
    };
    let target = MirrorTarget::Collection { collection_id: col };
    backfill_one(&ctx, pg.reference(), target, &version)
        .await
        .unwrap();
    let catalog = ctx.catalog.clone();
    let staged = || catalog.binding(&version, BindingSlot::Staged);
    let older = staged().await.unwrap().unwrap();
    // A copy of an earlier release names no space. It never answers, and the
    // next build takes its place.
    sqlx::query(
        "UPDATE index_artifacts SET artifact_plan_sha256='earlier release',
                artifact_plan=jsonb_set(artifact_plan, '{shaper,decisions}', '[]')
          WHERE index_version_id=$1 AND artifact_id=$2",
    )
    .bind(&version)
    .bind(&older.artifact_id)
    .execute(pool)
    .await
    .unwrap();
    ctx.catalog
        .promote_staged(&version, older.generation, 0, "test", None)
        .await
        .unwrap();
    let refused = service
        .search_documents(col, &prepared, None, None, None)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("engine_unsupported"));
    let refused = service
        .activate_collection_index(col, &version)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("holds no vectors of sem-"));
    ctx.catalog
        .bind_new(
            &version,
            BindingSlot::Staged,
            &older.artifact_id,
            "test",
            None,
        )
        .await
        .unwrap();
    backfill_one(&ctx, pg.reference(), target, &version)
        .await
        .unwrap();
    let newer = staged().await.unwrap().unwrap();
    assert_ne!(newer.artifact_id, older.artifact_id);
    let plan: Value = sqlx::query_scalar(
        "SELECT artifact_plan FROM index_artifacts WHERE index_version_id=$1 AND artifact_id=$2",
    )
    .bind(&version)
    .bind(&newer.artifact_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(plan["shaper"]["decisions"][1]["chosen"]
        .as_str()
        .unwrap()
        .starts_with("sem-"));
    // Another threshold does not build a second copy.
    ctx.vector_policy.approx_threshold = Some(1);
    let again = backfill_one(&ctx, pg.reference(), target, &version)
        .await
        .unwrap();
    assert!(
        matches!(&again, MirrorOutcome::AlreadyBuilt { artifact_id } if *artifact_id == newer.artifact_id),
        "{again:?}"
    );
    ctx.catalog
        .promote_staged(&version, newer.generation, 1, "test", None)
        .await
        .unwrap();

    assert_eq!(stub.calls().inference(), before + 1, "nothing was sent");
    let (copied, execution) = service
        .search_documents(col, &prepared, None, None, None)
        .await
        .unwrap();
    assert_eq!(execution.engine, "datastore");
    assert!(execution.stages[0].applied, "{:?}", execution.stages);
    let ranks = |r: &munarium_core::retrieval::SearchResult| {
        let hits = r.hits.iter();
        hits.map(|h| (h.chunk_id.clone(), h.vector_rank))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    assert_eq!(ranks(&copied), ranks(&found));
    assert_eq!(
        copied.envelope.provider_fingerprint,
        found.envelope.provider_fingerprint
    );
    let read = FanOutRead::default();
    let sent = stub.calls().inference();
    service
        .prepare_fan_out(&read, &[(col, None, &prepared)])
        .await;
    assert_eq!(stub.calls().inference(), sent + 1);
    let only = munarium_retrieval::inference::DocumentFilter {
        prefixes: vec!["tables".into()],
        ..Default::default()
    };
    let (filtered, _) = service
        .search_documents(col, &prepared, None, None, Some(&only))
        .await
        .unwrap();
    assert!(!filtered.hits.is_empty());
    assert!(filtered.hits.iter().all(|h| h.source_path == "tables.txt"));
}

/// A large collection gets a semantic index without passages or vectors in
/// PostgreSQL. What an earlier index of the same space or an interrupted build
/// already paid for is not embedded again.
#[tokio::test]
async fn a_semantic_index_has_its_passages_only_in_parts() {
    use munarium_datastore::hydrate::{CacheBudget, L1Cache};
    use munarium_retrieval::damage::{DamageGuard, DamageMode};
    use munarium_retrieval::direct::DirectSpoolLimits;
    use munarium_retrieval::mirror::{BuildPhase, LocalStoreFactory, MirrorContext, VectorPolicy};
    use munarium_retrieval::{Retrieval, RetrievalMode};
    use munarium_store_pg::artifacts::{ArtifactCatalog, BindingSlot};
    use munarium_store_pg::attempts::BuildAttempts;
    use munarium_store_pg::jobs::JobFence;
    use munarium_store_pg::rollout::{RolloutChange, RolloutSelector};

    let Some(url) = db_url("semantic_in_parts") else {
        return;
    };
    let names: Vec<String> = (0..8).map(|i| format!("doc{i}.txt")).collect();
    let texts: Vec<String> = (0..8).map(|i| format!("orchid nebula entry {i}")).collect();
    let sources: Vec<(&str, &str)> = names
        .iter()
        .zip(&texts)
        .map(|(name, text)| (name.as_str(), text.as_str()))
        .collect();
    let h = harness_with_sources(url, true, &sources).await;
    let stub = start_stub().await;
    configure_semantic(&h, &stub, 1, 65536).await;
    bind_embedding(&h, 0, EMBED_MODEL, "").await;
    let rows = build_semantic(&h).await;
    assert_eq!(rows["complete"], true, "{rows}");
    let rows = rows["index_version_id"].as_str().unwrap();
    let (status, enrolled) = call(
        &h.router,
        "POST",
        "/v1/collections/alpha/inference/enroll",
        h.mgmt,
        Some(json!({"expected_revision": 2})),
    )
    .await;
    assert_eq!(status, 200, "{enrolled}");

    let pool = h.state.pg_pool().unwrap();
    let col = h.collection.as_str();
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(dir.path().join("staging")).unwrap();
    let stores = Arc::new(LocalStoreFactory::new(dir.path().join("l2")));
    let budget = CacheBudget::new(64 * 1024 * 1024, 32 * 1024 * 1024).unwrap();
    let served = crate::datastore_serving::DatastoreParts::from_parts(
        Arc::new(L1Cache::new(dir.path().join("l1"), budget).unwrap()),
        stores.clone(),
        munarium_retrieval::executor::L0Cache::new(4),
        Arc::new(DamageGuard::new(DamageMode::Off, "test")),
        None,
        None,
    );
    let pg = h.state.retrieval_for(&h.tenant).unwrap();
    let pg = pg.reference();
    let service = Retrieval::new(pg.clone(), RetrievalMode::Datastore)
        .with_serving(served.serving_plane(pool, &h.tenant))
        .with_inference(Arc::new(crate::inference::Governor {
            runtime: h.state.inference.clone(),
            tenant: h.tenant.clone(),
            decided: Default::default(),
        }));
    let prepared = service.prepare_query("orchid nebula", &Default::default());
    let (before, execution) = service
        .search_documents(col, &prepared, None, None, None)
        .await
        .unwrap();
    assert_eq!(execution.engine, "postgresql");
    let change = RolloutChange {
        serving: "datastore",
        prewarm_staged: false,
        changed_by: "test",
        reason: None,
    };
    RolloutSelector::new(pool.clone(), &h.tenant)
        .create("collection", col, change)
        .await
        .unwrap();

    let ctx = MirrorContext {
        part_passages: Some(3),
        catalog: ArtifactCatalog::new(pool.clone(), &h.tenant),
        attempts: BuildAttempts::new(pool.clone(), &h.tenant),
        stores,
        node_id: "test".into(),
        staging_root: dir.path().join("staging"),
        artifact_prefix: "v1".into(),
        tenant_path_hash: "t0000".into(),
        faults: None,
        observer: None,
        // Above the 3 passages of a part and below the 8 of the version.
        vector_policy: VectorPolicy {
            approx_threshold: Some(5),
            ..Default::default()
        },
        job_fence: None,
        job_signal: None,
        publication_damage: None,
    };
    // `fail_at` names the part that is ready when the build stops.
    let build = async |fail_at: Option<usize>| {
        let job = enqueue_semantic(&h).await;
        let own = |sql: &'static str| sqlx::query(sql).bind(&h.tenant).bind(&job.job_id);
        own("UPDATE index_build_jobs
                SET state = 'running', claimed_by = 'test', claimed_at = 'infinity', attempts = 1
              WHERE tenant_id = $1 AND job_id = $2")
        .execute(pool)
        .await
        .unwrap();
        let fence = JobFence {
            tenant_id: h.tenant.clone(),
            job_id: job.job_id.clone(),
            node_id: "test".into(),
            generation: 1,
        };
        let mut ctx = ctx.clone();
        ctx.job_fence = Some(fence.clone());
        if let Some(fail_at) = fail_at {
            let ready = std::sync::atomic::AtomicUsize::new(0);
            let after_export = move |phase| match phase {
                BuildPhase::AfterExport
                    if ready.fetch_add(1, std::sync::atomic::Ordering::Relaxed) == fail_at =>
                {
                    Err(munarium_core::KernelError::Storage("stop".into()))
                }
                _ => Ok(()),
            };
            ctx.faults = Some(Arc::new(after_export));
        }
        let mut scope = h.scope();
        scope.retrieval = scope.retrieval.with_passages_in_parts_from(Some(1));
        let limits = DirectSpoolLimits::new(2, 1024 * 1024, 1024 * 1024).unwrap();
        let parts = crate::inference::SemanticParts { ctx, limits };
        let built =
            crate::inference::run_semantic_job(scope, &job, Some(&fence), None, Some(parts)).await;
        // Only one build of a collection may be open.
        own("DELETE FROM index_build_jobs WHERE tenant_id = $1 AND job_id = $2")
            .execute(pool)
            .await
            .unwrap();
        built
    };
    let embedded = || -> Vec<String> {
        let requests = stub.take_embeddings().into_iter();
        requests.flat_map(|request| request.inputs).collect()
    };
    let stored = async |version: &str| -> (i64, i64) {
        sqlx::query_as(
            "SELECT (SELECT count(*) FROM collection_chunks WHERE index_version_id = $1),
                    (SELECT count(*) FROM semantic_chunk_vectors WHERE index_version_id = $1)",
        )
        .bind(version)
        .fetch_one(pool)
        .await
        .unwrap()
    };
    let serve = async |version: &str| {
        let staged = ctx.catalog.binding(version, BindingSlot::Staged).await;
        let staged = staged.unwrap().unwrap();
        ctx.catalog
            .promote_staged(version, staged.generation, 0, "test", None)
            .await
            .unwrap();
        service
            .activate_collection_index(col, version)
            .await
            .unwrap();
    };

    // The vectors of the index with rows are used again.
    embedded();
    let first = build(None).await.unwrap();
    assert_eq!(first["complete"], true, "{first}");
    assert_eq!(first["vectors"], 8, "{first}");
    assert!(embedded().is_empty());
    let first = first["index_version_id"].as_str().unwrap();
    assert!(pg.in_parts(first).await.unwrap());
    assert_eq!(stored(first).await, (0, 0));
    // The threshold counts the version: every part has the approximate index,
    // where the build has it compiled in.
    let sealed = ctx.catalog.artifacts_for_version(first).await.unwrap();
    assert!(sealed.len() > 2);
    let engines: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT artifact_plan->'vector'->>'engine_id' FROM index_artifacts
          WHERE tenant_id=$1 AND index_version_id=$2",
    )
    .bind(&h.tenant)
    .bind(first)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(engines.len(), sealed.len());
    let engine = if cfg!(feature = "vector-diskann") {
        "diskann"
    } else {
        "munarium-flat"
    };
    assert!(
        engines.iter().all(|e| e.as_deref() == Some(engine)),
        "{engines:?}"
    );
    let changed = pg.changed_documents(col, rows, first).await;
    assert!(changed.unwrap().is_empty());
    serve(first).await;
    let (after, execution) = service
        .search_documents(col, &prepared, None, None, None)
        .await
        .unwrap();
    assert_eq!(execution.engine, "datastore");
    assert!(execution.stages[0].applied, "{:?}", execution.stages);
    let ranks = |r: &munarium_core::retrieval::SearchResult| {
        let hits = r.hits.iter();
        hits.map(|h| (h.chunk_id.clone(), h.vector_rank))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    assert!(!before.hits.is_empty());
    assert_eq!(ranks(&after), ranks(&before));
    embedded();

    // Only new documents are embedded, and an interrupted build keeps what it
    // paid for, also for the part after a finished one.
    for name in ["new 1", "new 2", "new 3", "new 4", "new 5"] {
        add_semantic_source(&h, &format!("{name}.txt"), &format!("violet {name}")).await;
    }
    build(Some(1)).await.unwrap_err();
    let mut sent = embedded();
    sent.sort();
    let new = [
        "violet new 1",
        "violet new 2",
        "violet new 3",
        "violet new 4",
        "violet new 5",
    ];
    assert_eq!(sent, new);
    let waiting: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM semantic_chunk_vectors v
           JOIN index_passage_places p
             ON p.tenant_id = v.tenant_id AND p.index_version_id = v.index_version_id
          WHERE v.tenant_id = $1",
    )
    .bind(&h.tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(waiting, 2, "the finished part keeps no vectors here");
    let second = build(None).await.unwrap();
    assert!(embedded().is_empty());
    assert_eq!(second["complete"], true, "{second}");
    assert_eq!(second["vectors"], 13, "{second}");
    let second = second["index_version_id"].as_str().unwrap();
    assert_eq!(stored(second).await, (0, 0));
    serve(second).await;

    // A document that is denied meanwhile goes to no provider.
    for name in ["last one", "last two"] {
        add_semantic_source(&h, &format!("{name}.txt"), &format!("amber {name}")).await;
    }
    let pause = stub.pause_embedding_after(0);
    let (refused, ()) = tokio::join!(build(None), async {
        pause.received.notified().await;
        for path in ["last one.txt", "last two.txt"] {
            munarium_store_pg::source_retention::change(pool, &h.tenant, path, "deny")
                .await
                .unwrap();
        }
        pause.resume.notify_one();
    });
    let refused = refused.unwrap_err().to_string();
    assert!(refused.contains("was denied while"), "{refused}");
    assert_eq!(embedded().len(), 1);
    stub.shut_down();
}

/// A search statement that meets the binding's timeout gives the refusal of
/// that timeout, and under `prefer` an embedder that hangs is still answered
/// from the words.
#[tokio::test]
async fn pg_search_statements_end_with_the_binding_timeout() {
    let Some(url) = db_url("search_statement_deadline") else {
        return;
    };
    in_isolated_job_database(url, |url| async move {
        use std::time::Duration;
        let h = harness(url, true).await;
        let (stub, _) = enrolled(&h, Some("prefer")).await;
        let pool = h.state.pg_pool().unwrap().clone();
        let timeout = Duration::from_millis(900);
        sqlx::query("UPDATE collection_inference_bindings SET timeout_ms = 900")
            .execute(&pool)
            .await
            .unwrap();

        let pause = stub.pause_embedding_after(0);
        let started = std::time::Instant::now();
        let (status, answer) = search(&h, "orchid nebula").await;
        assert_eq!(status, 200, "{answer}");
        assert!(!answer["hits"].as_array().unwrap().is_empty(), "{answer}");
        assert!(started.elapsed() >= timeout, "{:?}", started.elapsed());
        pause.resume.notify_one();

        let mut holder = pool.begin().await.unwrap();
        sqlx::query("LOCK TABLE collection_chunks IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *holder)
            .await
            .unwrap();
        let (status, refused) =
            tokio::time::timeout(Duration::from_secs(20), search(&h, "orchid nebula"))
                .await
                .expect("the statement ends although the lock is held");
        assert_eq!(status, 503, "{refused}");
        let refused = refused.to_string();
        assert!(refused.contains("inference-stage-unavailable"), "{refused}");
        assert!(refused.contains("reason=deadline"), "{refused}");
    })
    .await;
}
