// SPDX-License-Identifier: Apache-2.0
//! ClearView IR-3 on multi-collection reads (design 8.6 "Multi-collection
//! recommendation", I1, I2, SC2): post-merge group reranking and one shared
//! query embedding per compatible group, through session turns against an
//! in-process Lens-profile stub serving two reranking models.
//!
//! The stub's reranker is controlled per model: `Identity` returns the fused
//! order, `Reverse` the reversed order and `Down` a 503. Comparing a read
//! under `Identity` with the same read under `Reverse` shows exactly which
//! fused positions each group may reorder. Fixture text is fictional.
use super::*;

const RERANK_B: &str = "lens-reference/rerank-v2";
const UID: &str = "ir-fan-user";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Rerank {
    Identity,
    Reverse,
    Down,
}

#[derive(Default)]
struct FanCalls {
    last_inputs: StdMutex<Vec<String>>,
    embeddings: AtomicUsize,
    rerank_a: AtomicUsize,
    rerank_b: AtomicUsize,
}

struct FanStub {
    documents: StdMutex<Vec<Vec<String>>>,
    calls: FanCalls,
    modes: StdMutex<std::collections::HashMap<String, Rerank>>,
}

#[derive(Clone)]
struct FanStubHandle {
    stub: Arc<FanStub>,
    base: String,
}

impl FanStubHandle {
    fn set(&self, model: &str, mode: Rerank) {
        self.stub
            .modes
            .lock()
            .unwrap()
            .insert(model.to_string(), mode);
    }
    fn embeddings(&self) -> usize {
        self.stub.calls.embeddings.load(AtomicOrdering::SeqCst)
    }
    fn reranks(&self) -> (usize, usize) {
        (
            self.stub.calls.rerank_a.load(AtomicOrdering::SeqCst),
            self.stub.calls.rerank_b.load(AtomicOrdering::SeqCst),
        )
    }
}

async fn fan_models(AxState(_): AxState<Arc<FanStub>>) -> axum::response::Response {
    let rerank = |id: &str| {
        json!({"id": id, "object": "model", "owned_by": "munarium-lens", "stage": "reranking",
               "backend": "reference", "retrieval_model": false})
    };
    axum::Json(json!({"object": "list", "data": [
        {"id": EMBED_MODEL, "object": "model", "owned_by": "munarium-lens", "stage": "embedding",
         "backend": "reference", "retrieval_model": false, "dimensions": DIMS},
        rerank(RERANK_MODEL), rerank(RERANK_B)
    ]}))
    .into_response()
}

async fn fan_embeddings(
    AxState(stub): AxState<Arc<FanStub>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    stub.calls.embeddings.fetch_add(1, AtomicOrdering::SeqCst);
    let map = match strict(&headers, &body, &["model", "input"], "embedding") {
        Ok(m) => m,
        Err(r) => return r,
    };
    let Some(input) = strings(map.get("input")) else {
        return refusal(StatusCode::BAD_REQUEST, "invalid_request", "embedding");
    };
    stub.calls.last_inputs.lock().unwrap().clone_from(&input);
    let used: usize = input.iter().map(|i| tokens(i).count()).sum();
    let data: Vec<Value> = input
        .iter()
        .enumerate()
        .map(|(i, text)| json!({"object": "embedding", "index": i, "embedding": reference_embedding(text)}))
        .collect();
    axum::Json(json!({"object": "list", "model": EMBED_MODEL, "data": data,
        "usage": {"prompt_tokens": used, "total_tokens": used}}))
    .into_response()
}

async fn fan_rerank(
    AxState(stub): AxState<Arc<FanStub>>,
    headers: axum::http::HeaderMap,
    body: axum::body::Bytes,
) -> axum::response::Response {
    let map = match strict(
        &headers,
        &body,
        &["model", "query", "documents"],
        "reranking",
    ) {
        Ok(m) => m,
        Err(r) => return r,
    };
    let (Some(model), Some(documents)) = (
        map.get("model").and_then(Value::as_str),
        strings(map.get("documents")),
    ) else {
        return refusal(StatusCode::BAD_REQUEST, "invalid_request", "reranking");
    };
    match model {
        RERANK_MODEL => stub.calls.rerank_a.fetch_add(1, AtomicOrdering::SeqCst),
        RERANK_B => stub.calls.rerank_b.fetch_add(1, AtomicOrdering::SeqCst),
        _ => return refusal(StatusCode::NOT_FOUND, "model_not_found", "reranking"),
    };
    let mode = stub
        .modes
        .lock()
        .unwrap()
        .get(model)
        .copied()
        .unwrap_or(Rerank::Identity);
    stub.documents.lock().unwrap().push(documents.clone());
    let n = documents.len();
    let results: Vec<Value> = match mode {
        Rerank::Down => {
            return refusal(
                StatusCode::SERVICE_UNAVAILABLE,
                "inference_unavailable",
                "reranking",
            )
        }
        Rerank::Identity => (0..n)
            .map(|i| json!({"index": i, "relevance_score": (n - i) as f64}))
            .collect(),
        Rerank::Reverse => (0..n)
            .map(|i| json!({"index": i, "relevance_score": i as f64}))
            .collect(),
    };
    axum::Json(json!({"model": model, "results": results,
        "usage": {"prompt_tokens": n * 4, "total_tokens": n * 4}}))
    .into_response()
}

async fn start_fan_stub() -> FanStubHandle {
    let stub = Arc::new(FanStub {
        documents: StdMutex::default(),
        calls: FanCalls::default(),
        modes: StdMutex::new(Default::default()),
    });
    let app = axum::Router::new()
        .route("/v1/models", axum::routing::get(fan_models))
        .route("/v1/embeddings", axum::routing::post(fan_embeddings))
        .route("/v1/rerank", axum::routing::post(fan_rerank))
        .with_state(stub.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    FanStubHandle {
        stub,
        base: format!("http://{addr}/v1"),
    }
}

struct Fan {
    state: Arc<AppState>,
    router: Router,
    tenant: String,
    /// name -> collection id
    ids: std::collections::HashMap<String, String>,
    stub: FanStubHandle,
}

/// A tenant with collections alpha, beta, gamma and delta (three fictional
/// sources each, every one matching the query) and runbooks over them; the
/// endpoint configuration is applied and probed, nothing is bound.
async fn fan(url: String) -> Fan {
    let tenant = format!("irf-{}", uuid::Uuid::new_v4().simple());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        crate::config::AuthMode::Static(vec![
            (MGMT.into(), tenant.clone(), crate::config::StaticRole::Mgmt),
            (READER.into(), tenant.clone(), crate::config::StaticRole::Rw),
        ]),
    )
    .await;
    state.inference.set_enabled(true);
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let mut ids = std::collections::HashMap::new();
    for name in ["alpha", "beta", "gamma", "delta"] {
        let collection = retrieval
            .ensure_collection(name, "article@1", 0, &[], None)
            .await
            .unwrap();
        for (i, extra) in ["survey light", "maps colours", "catalogue numbers"]
            .iter()
            .enumerate()
        {
            let text = format!("The fictional orchid nebula {name} record {i}: {extra}.");
            let (source, _, _) = retrieval
                .put_source(
                    "",
                    "text/plain",
                    &format!("{name}-{i}.txt"),
                    Some("article@1"),
                    text.as_bytes(),
                )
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
        ids.insert(name.to_string(), collection.id);
    }
    for (runbook, collections) in [("abc", "alpha, beta, gamma"), ("abd", "alpha, beta, delta")] {
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: {{ name: {runbook}, version: 1 }}\nspec:\n  collections: [{}]\n  steps: [{{ buildIndex: {{}} }}]\n",
            collections
                .split(", ")
                .map(|c| format!("{{ name: {c}, shape: article@1 }}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        sqlx::query("INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, $2, $3)")
            .bind(&tenant)
            .bind(format!("{runbook}@1"))
            .bind(yaml)
            .execute(state.pg_pool().unwrap())
            .await
            .unwrap();
    }
    let stub = start_fan_stub().await;
    let router = router(state.clone());
    let f = Fan {
        state,
        router,
        tenant,
        ids,
        stub,
    };
    let yaml = format!(
        "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: lens}}\nspec:\n  provider: openai-compatible\n  endpoint: {}\n  models:\n    embed: [{EMBED_MODEL}]\n    rerank: [{RERANK_MODEL}, {RERANK_B}]\n  inference: {{embedDimensions: {DIMS}, allowTestBackend: true}}\n  budgets: {{dailyTotalTokens: 1000000, shadowDailyTokens: 50000}}\n",
        f.stub.base
    );
    f.state.providers.apply(&f.tenant, &yaml).await.unwrap();
    let (status, probe) = call(
        &f.router,
        "POST",
        "/v1/providers/lens/inference-probe",
        MGMT,
        None,
    )
    .await;
    assert_eq!(status, 200, "{probe}");
    assert_eq!(probe["passed"], true, "{probe}");
    f
}

impl Fan {
    async fn bind(
        &self,
        name: &str,
        expected: u64,
        instruction: &str,
        rerank_model: &str,
        policy: &str,
    ) -> u64 {
        self.bind_shadow(name, expected, instruction, rerank_model, policy, json!({}))
            .await
    }

    /// Bind with an explicit `shadow` authorization.
    async fn bind_shadow(
        &self,
        name: &str,
        expected: u64,
        instruction: &str,
        rerank_model: &str,
        policy: &str,
        shadow: Value,
    ) -> u64 {
        let (status, bound) = call(
            &self.router,
            "PUT",
            &format!("/v1/collections/{name}/inference"),
            MGMT,
            Some(json!({"expected_revision": expected, "provider_config": "lens",
                "embedding": {"model": EMBED_MODEL, "query_instruction": instruction, "policy": policy},
                "rerank": {"model": rerank_model, "max_candidates": 10, "policy": policy},
                "shadow": shadow})),
        )
        .await;
        assert_eq!(status, 200, "{bound}");
        bound["revision"].as_u64().unwrap()
    }

    /// Bind, build the semantic index and enroll; returns the revision.
    async fn enroll(&self, name: &str, instruction: &str, rerank_model: &str, policy: &str) -> u64 {
        self.bind(name, 0, instruction, rerank_model, policy).await;
        let (status, job) = call(
            &self.router,
            "POST",
            "/v1/index-build-jobs",
            READER,
            Some(json!({"kind": "semantic", "collection_id": self.ids[name]})),
        )
        .await;
        assert_eq!(status, 200, "{job}");
        let jobs = munarium_store_pg::jobs::BuildJobs::new(self.state.pg_pool().unwrap().clone());
        let job = jobs
            .get(&self.tenant, job["job_id"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        let built = crate::datastore_jobs::run_one_job(&self.state, &job, None, None)
            .await
            .unwrap();
        assert_eq!(built["complete"], true, "{built}");
        let (status, enrolled) = call(
            &self.router,
            "POST",
            &format!("/v1/collections/{name}/inference/enroll"),
            MGMT,
            Some(json!({"expected_revision": 2})),
        )
        .await;
        assert_eq!(status, 200, "{enrolled}");
        enrolled["revision"].as_u64().unwrap()
    }

    async fn session(&self, runbook: &str) -> String {
        let access = munarium_access::AccessCtx {
            uid: UID.into(),
            tenant_id: self.tenant.clone(),
            level: 0,
            compartments: Vec::new(),
            all_compartments: false,
            scopes: vec![munarium_access::SCOPE_QUERY.into()],
            runbooks: None,
            mcp_sets: None,
            jti: String::new(),
        };
        crate::sessions_api::op_create_session(&self.state, &access, runbook)
            .await
            .unwrap()
            .session_id
    }

    /// One turn, retrieval only: (status, body, raw bytes).
    async fn turn(&self, session: &str, extra: Value) -> (u16, Value, Vec<u8>) {
        let mut body = json!({"query": "orchid nebula", "complete": false, "top_k": 12});
        if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
            b.extend(e.clone());
        }
        let response = self
            .router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri(format!("/v1/sessions/{session}/turns"))
                    .header("authorization", format!("Bearer {READER}"))
                    .header("x-munarium-uid", UID)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 10_000_000)
            .await
            .unwrap()
            .to_vec();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            bytes,
        )
    }

    /// Serving attempts as (stage, model, sorted collection ids).
    async fn serving_attempts(&self) -> Vec<(String, String, Vec<String>)> {
        use sqlx::Row as _;
        let rows = sqlx::query(
            "SELECT stage, model, collection_ids FROM inference_attempts
              WHERE tenant_id = $1 AND purpose = 'serving' ORDER BY started_at, attempt_id",
        )
        .bind(&self.tenant)
        .fetch_all(self.state.pg_pool().unwrap())
        .await
        .unwrap();
        let mut out: Vec<_> = rows
            .iter()
            .map(|r| {
                let mut ids: Vec<String> = r.get("collection_ids");
                ids.sort();
                (r.get("stage"), r.get("model"), ids)
            })
            .collect();
        out.sort();
        out
    }

    async fn clear_attempts(&self) {
        sqlx::query("DELETE FROM inference_attempts WHERE tenant_id = $1")
            .bind(&self.tenant)
            .execute(self.state.pg_pool().unwrap())
            .await
            .unwrap();
    }

    fn sorted_ids(&self, names: &[&str]) -> Vec<String> {
        let mut ids: Vec<String> = names.iter().map(|n| self.ids[*n].clone()).collect();
        ids.sort();
        ids
    }
}

/// The served order as (collection, chunk_id).
fn order(body: &Value) -> Vec<(String, String)> {
    body["hits"]
        .as_array()
        .unwrap()
        .iter()
        .map(|h| {
            (
                h["collection"].as_str().unwrap().to_string(),
                h["chunk_id"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn positions(order: &[(String, String)], collection: &str) -> Vec<usize> {
    order
        .iter()
        .enumerate()
        .filter(|(_, (c, _))| c == collection)
        .map(|(i, _)| i)
        .collect()
}

fn chunks_at(order: &[(String, String)], at: &[usize]) -> Vec<String> {
    at.iter().map(|&i| order[i].1.clone()).collect()
}

fn receipt<'a>(body: &'a Value, collection: &str, stage: &str) -> Option<&'a Value> {
    body["execution"]["stages"]
        .as_array()?
        .iter()
        .find(|s| s["collection"] == collection && s["stage"] == stage)
}

/// Design 8.6 with B on a different reranking model and C unenrolled. Each
/// group reorders only within the fused positions it held; the unenrolled
/// member never moves; one rerank call per group, each charged to its own
/// collections, and the shared query embedding charged once to both.
#[tokio::test]
async fn group_rerank_keeps_each_group_in_its_fused_positions() {
    let Some(url) = db_url("fanout_groups") else {
        return;
    };
    let f = fan(url).await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "require").await;
    f.enroll("beta", "Query: ", RERANK_B, "require").await;
    let session = f.session("abc").await;

    // Both rerankers return the fused order: the baseline.
    f.clear_attempts().await;
    let (embeds, (ra, rb)) = (f.stub.embeddings(), f.stub.reranks());
    let (status, fused, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{fused}");
    let fused_order = order(&fused);
    let (a, b, c) = (
        positions(&fused_order, "alpha"),
        positions(&fused_order, "beta"),
        positions(&fused_order, "gamma"),
    );
    assert!(a.len() >= 2 && b.len() >= 2 && !c.is_empty(), "{fused}");
    assert_eq!(
        f.stub.embeddings(),
        embeds + 1,
        "one shared query embedding"
    );
    assert_eq!(
        f.stub.reranks(),
        (ra + 1, rb + 1),
        "one rerank call per group"
    );
    for name in ["alpha", "beta"] {
        for stage in ["embedding", "reranking"] {
            let r =
                receipt(&fused, name, stage).unwrap_or_else(|| panic!("{name} {stage}: {fused}"));
            assert_eq!(r["applied"], true, "{r}");
            assert_eq!(r["state"], "ready", "{r}");
        }
    }
    assert_eq!(
        receipt(&fused, "alpha", "reranking").unwrap()["identity"],
        RERANK_MODEL
    );
    assert_eq!(
        receipt(&fused, "beta", "reranking").unwrap()["identity"],
        RERANK_B
    );
    assert_eq!(
        receipt(&fused, "alpha", "reranking").unwrap()["scored"],
        a.len().min(10) as u64
    );
    assert!(receipt(&fused, "gamma", "embedding").is_none());
    assert!(receipt(&fused, "gamma", "reranking").is_none());

    // I2: the shared embedding is one attempt naming both collections; each
    // rerank attempt names its own group's collection and model.
    assert_eq!(f.serving_attempts().await, {
        let mut want = vec![
            (
                "embedding".to_string(),
                EMBED_MODEL.to_string(),
                f.sorted_ids(&["alpha", "beta"]),
            ),
            (
                "reranking".to_string(),
                RERANK_MODEL.to_string(),
                f.sorted_ids(&["alpha"]),
            ),
            (
                "reranking".to_string(),
                RERANK_B.to_string(),
                f.sorted_ids(&["beta"]),
            ),
        ];
        want.sort();
        want
    });

    // A's reranker reverses A's head: only A's positions change.
    f.stub.set(RERANK_MODEL, Rerank::Reverse);
    let (status, body, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{body}");
    let served = order(&body);
    assert_eq!(served.len(), fused_order.len());
    assert_eq!(positions(&served, "alpha"), a);
    assert_eq!(positions(&served, "beta"), b);
    assert_eq!(positions(&served, "gamma"), c);
    let mut reversed = chunks_at(&fused_order, &a);
    reversed.reverse();
    assert_eq!(chunks_at(&served, &a), reversed);
    assert_eq!(chunks_at(&served, &b), chunks_at(&fused_order, &b));
    assert_eq!(chunks_at(&served, &c), chunks_at(&fused_order, &c));

    // B's reranker reverses too: each within its own positions.
    f.stub.set(RERANK_B, Rerank::Reverse);
    let (status, body, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{body}");
    let served = order(&body);
    let mut b_reversed = chunks_at(&fused_order, &b);
    b_reversed.reverse();
    assert_eq!(chunks_at(&served, &a), reversed);
    assert_eq!(chunks_at(&served, &b), b_reversed);
    assert_eq!(chunks_at(&served, &c), chunks_at(&fused_order, &c));
}

/// A member whose own binding timeout ends its search statement: the turn
/// fails without an availability policy and under `require`; under `report`
/// the member is a gap and contributes nothing.
#[tokio::test]
async fn a_member_that_meets_its_binding_timeout_is_a_gap_under_report() {
    let Some(url) = db_url("fanout_timeout") else {
        return;
    };
    let f = fan(url).await;
    f.enroll("beta", "Query: ", RERANK_B, "require").await;
    let pool = f.state.pg_pool().unwrap().clone();
    sqlx::query("UPDATE collection_inference_bindings SET timeout_ms = 900 WHERE tenant_id = $1")
        .bind(&f.tenant)
        .execute(&pool)
        .await
        .unwrap();
    let session = f.session("abc").await;

    // The lock outlasts beta's timeout. alpha and gamma have no deadline over
    // REST, so their statements wait for it and then answer.
    let turn = |extra: Value| {
        let (f, pool, session) = (&f, &pool, &session);
        async move {
            let mut holder = pool.begin().await.unwrap();
            sqlx::query("LOCK TABLE collection_chunks IN ACCESS EXCLUSIVE MODE")
                .execute(&mut *holder)
                .await
                .unwrap();
            let (reply, ()) = tokio::join!(f.turn(session, extra), async {
                tokio::time::sleep(std::time::Duration::from_secs(3)).await;
                holder.rollback().await.unwrap();
            });
            (reply.0, reply.1)
        }
    };

    let (status, body) = turn(json!({})).await;
    assert_eq!(status, 503, "{body}");
    assert!(
        body["detail"].as_str().unwrap().contains("reason=deadline"),
        "{body}"
    );

    let (status, body) = turn(json!({"collection_availability": "require"})).await;
    assert_eq!(status, 424, "{body}");
    assert!(body.to_string().contains("binding_timeout"), "{body}");

    let (status, body) = turn(json!({"collection_availability": "report"})).await;
    assert_eq!(status, 200, "{body}");
    let served = order(&body);
    assert!(positions(&served, "beta").is_empty(), "{body}");
    assert!(!positions(&served, "alpha").is_empty(), "{body}");
    assert_eq!(body["coverage"]["complete"], false, "{body}");
    let beta = body["coverage"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["collection"] == "beta")
        .unwrap();
    assert_eq!(beta["outcome"], "unavailable", "{body}");
    assert_eq!(beta["reason"], "binding_timeout", "{body}");
}

/// I1 per group: B (`require`) down refuses the turn, or under an explicit
/// availability policy withdraws only B's evidence; A (`prefer`) down keeps
/// A's fused order with the disclosed fallback while B still reranks.
#[tokio::test]
async fn group_outage_follows_each_groups_own_policy() {
    let Some(url) = db_url("fanout_outage") else {
        return;
    };
    let f = fan(url).await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "prefer").await;
    f.enroll("beta", "Query: ", RERANK_B, "require").await;
    let session = f.session("abc").await;
    let (status, fused, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{fused}");
    let fused_order = order(&fused);
    let (a, b) = (
        positions(&fused_order, "alpha"),
        positions(&fused_order, "beta"),
    );

    // B's endpoint down, A healthy and reversing.
    f.stub.set(RERANK_B, Rerank::Down);
    f.stub.set(RERANK_MODEL, Rerank::Reverse);
    let (status, body, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 503, "{body}");
    assert!(body["type"]
        .as_str()
        .unwrap()
        .ends_with("/inference-stage-unavailable"));
    assert!(body["detail"].as_str().unwrap().contains("stage=reranking"));
    assert!(body.get("hits").is_none(), "no partial or fallback result");

    // Under `report`: B is unavailable and contributes nothing; A and the
    // unenrolled C are served, A reranked.
    let (status, body, _) = f
        .turn(&session, json!({"collection_availability": "report"}))
        .await;
    assert_eq!(status, 200, "{body}");
    let served = order(&body);
    assert!(positions(&served, "beta").is_empty(), "{body}");
    let beta = body["coverage"]["members"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["collection"] == "beta")
        .unwrap();
    assert_eq!(beta["outcome"], "unavailable");
    assert_eq!(beta["reason"], "inference_unavailable");
    let mut a_reversed = chunks_at(&fused_order, &a);
    a_reversed.reverse();
    let served_alpha: Vec<String> = served
        .iter()
        .filter(|(c, _)| c == "alpha")
        .map(|(_, id)| id.clone())
        .collect();
    assert_eq!(served_alpha, a_reversed);
    assert_eq!(
        receipt(&body, "beta", "reranking").unwrap()["applied"],
        false
    );
    assert_eq!(
        receipt(&body, "beta", "reranking").unwrap()["fallback"],
        Value::Null
    );

    // A's endpoint down under `prefer`, B healthy and reversing.
    f.stub.set(RERANK_MODEL, Rerank::Down);
    f.stub.set(RERANK_B, Rerank::Reverse);
    let (status, body, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{body}");
    let served = order(&body);
    assert_eq!(
        chunks_at(&served, &a),
        chunks_at(&fused_order, &a),
        "fused order kept"
    );
    let mut b_reversed = chunks_at(&fused_order, &b);
    b_reversed.reverse();
    assert_eq!(chunks_at(&served, &b), b_reversed);
    let ra = receipt(&body, "alpha", "reranking").unwrap();
    assert_eq!(ra["applied"], false);
    assert_eq!(ra["fallback"], "fused_order");
    assert_eq!(ra["policy"], "prefer");
    assert_eq!(ra["state"], "unavailable");
    assert_eq!(
        receipt(&body, "beta", "reranking").unwrap()["applied"],
        true
    );

    let events: Vec<(String, String)> = sqlx::query_as(
        "SELECT collection_id, outcome FROM inference_stage_events
          WHERE tenant_id = $1 AND stage = 'reranking' ORDER BY recorded_at",
    )
    .bind(&f.tenant)
    .fetch_all(f.state.pg_pool().unwrap())
    .await
    .unwrap();
    assert!(
        events.contains(&(f.ids["beta"].clone(), "refused".into())),
        "{events:?}"
    );
    assert!(
        events.contains(&(f.ids["alpha"].clone(), "fallback".into())),
        "{events:?}"
    );
}

/// One query embedding serves the compatible members (same configuration,
/// space and inputs) and is charged once; a member with a different query
/// instruction (a different semantic space) gets its own call. The three
/// members share one reranker binding, so they rerank as one group.
#[tokio::test]
async fn shared_embedding_is_one_call_per_compatible_group() {
    let Some(url) = db_url("fanout_embedding") else {
        return;
    };
    let f = fan(url).await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "require").await;
    f.enroll("beta", "Query: ", RERANK_MODEL, "require").await;
    f.enroll("delta", "Find: ", RERANK_MODEL, "require").await;
    let session = f.session("abd").await;
    f.clear_attempts().await;
    let (embeds, (ra, rb)) = (f.stub.embeddings(), f.stub.reranks());
    let (status, body, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(
        f.stub.embeddings(),
        embeds + 2,
        "one call per compatible group"
    );
    assert_eq!(f.stub.reranks(), (ra + 1, rb), "one group, one rerank call");
    for name in ["alpha", "beta", "delta"] {
        assert_eq!(receipt(&body, name, "embedding").unwrap()["applied"], true);
        assert_eq!(receipt(&body, name, "reranking").unwrap()["applied"], true);
    }
    let mut want = vec![
        (
            "embedding".to_string(),
            EMBED_MODEL.to_string(),
            f.sorted_ids(&["alpha", "beta"]),
        ),
        (
            "embedding".to_string(),
            EMBED_MODEL.to_string(),
            f.sorted_ids(&["delta"]),
        ),
        (
            "reranking".to_string(),
            RERANK_MODEL.to_string(),
            f.sorted_ids(&["alpha", "beta", "delta"]),
        ),
    ];
    want.sort();
    assert_eq!(
        f.serving_attempts().await,
        want,
        "each physical call charged once"
    );
}

/// COMPAT: a turn over collections none of which is enrolled is the v1.4
/// turn, with inference enabled, a probed configuration and a bound (not
/// enrolled) member: same hits and envelopes, no `execution`, no call.
#[tokio::test]
async fn unenrolled_fan_out_is_unchanged() {
    let Some(url) = db_url("fanout_unenrolled") else {
        return;
    };
    let f = fan(url).await;
    let session = f.session("abc").await;
    let (status, before, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{before}");
    f.bind("alpha", 0, "Query: ", RERANK_MODEL, "require").await;
    let (calls, (ra, rb)) = (f.stub.embeddings(), f.stub.reranks());
    let (status, after, bytes) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{after}");
    assert!(after.get("execution").is_none(), "{after}");
    let keys: BTreeSet<&str> = after
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        BTreeSet::from([
            "session_id",
            "ordinal",
            "collections_searched",
            "skipped",
            "hits",
            "envelopes"
        ])
    );
    for member in ["collections_searched", "skipped", "hits", "envelopes"] {
        assert_eq!(
            serde_json::to_vec(&before[member]).unwrap(),
            serde_json::to_vec(&after[member]).unwrap(),
            "{member}"
        );
    }
    assert!(!String::from_utf8(bytes).unwrap().contains("stages"));
    assert_eq!(f.stub.embeddings(), calls);
    assert_eq!(f.stub.reranks(), (ra, rb));
}

// ---------------------------------------------------------------------------
// POST /v1.2/query
// ---------------------------------------------------------------------------

const ANSWERS: &str = "fan-answers";

/// An Ollama-profile answer provider that records every request and answers
/// `insufficient` without citations. The prompt lists the packed passages in
/// the order the query placed its merged hits, which is how these tests read
/// the served order of `/v1.2/query` (its response carries cited references
/// only).
#[derive(Clone)]
struct AnswerStub {
    requests: Arc<StdMutex<Vec<Value>>>,
}

impl AnswerStub {
    fn count(&self) -> usize {
        self.requests.lock().unwrap().len()
    }

    /// The latest prompt's passages as (collection id, text).
    fn last_passages(&self) -> Vec<(String, String)> {
        let requests = self.requests.lock().unwrap();
        let body = requests.last().expect("an answer request");
        let prompt = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .find(|m| m["role"] == "user")
            .and_then(|m| m["content"].as_str())
            .unwrap();
        let prompt: Value = serde_json::from_str(prompt).unwrap();
        prompt["passages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                (
                    p["historical_pin"]["collection"]
                        .as_str()
                        .unwrap()
                        .to_string(),
                    p["content"]["text"].as_str().unwrap().to_string(),
                )
            })
            .collect()
    }
}

async fn answer_chat(
    AxState(requests): AxState<Arc<StdMutex<Vec<Value>>>>,
    axum::Json(body): axum::Json<Value>,
) -> axum::response::Response {
    requests.lock().unwrap().push(body.clone());
    let content = json!({"status": "insufficient",
        "answer": "The fictional files do not settle this.", "citations": []});
    axum::Json(
        json!({"model": body["model"], "done": true, "done_reason": "stop",
        "message": {"role": "assistant", "content": content.to_string()},
        "prompt_eval_count": 20, "eval_count": 12}),
    )
    .into_response()
}

impl Fan {
    /// Configure the tenant's answer provider (the Server-governed
    /// composition every `/v1.2/query` uses) as a loopback stub.
    async fn with_answers(&self) -> AnswerStub {
        let requests = Arc::new(StdMutex::new(Vec::<Value>::new()));
        let app = axum::Router::new()
            .route("/api/chat", axum::routing::post(answer_chat))
            .with_state(requests.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: {ANSWERS}}}\nspec:\n  provider: ollama\n  endpoint: {endpoint}\n  models:\n    complete: [fan-answer-model]\n    fast: fan-answer-model\n"
        );
        self.state
            .providers
            .apply(&self.tenant, &yaml)
            .await
            .unwrap();
        let (status, mut settings) = call(
            &self.router,
            "GET",
            "/v1.2/vocabulary-settings",
            READER,
            None,
        )
        .await;
        assert_eq!(status, 200, "{settings}");
        settings["provider"] = json!(ANSWERS);
        settings["tier"] = json!("fast");
        let (status, saved) = call(
            &self.router,
            "PUT",
            "/v1.2/vocabulary-settings",
            READER,
            Some(settings),
        )
        .await;
        assert_eq!(status, 200, "{saved}");
        AnswerStub { requests }
    }

    /// One `/v1.2/query` over the named collections: (status, body, raw bytes).
    async fn query(&self, names: &[&str], extra: Value) -> (u16, Value, Vec<u8>) {
        let mut body = json!({"question": "orchid nebula", "collections": names});
        if let (Some(b), Some(e)) = (body.as_object_mut(), extra.as_object()) {
            b.extend(e.clone());
        }
        let response = self
            .router
            .clone()
            .oneshot(
                axum::http::Request::builder()
                    .method("POST")
                    .uri("/v1.2/query")
                    .header("authorization", format!("Bearer {READER}"))
                    .header("x-munarium-uid", UID)
                    .header("content-type", "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 10_000_000)
            .await
            .unwrap()
            .to_vec();
        (
            status,
            serde_json::from_slice(&bytes).unwrap_or(Value::Null),
            bytes,
        )
    }

    async fn count(&self, sql: &str) -> i64 {
        sqlx::query_scalar(sql)
            .bind(&self.tenant)
            .fetch_one(self.state.pg_pool().unwrap())
            .await
            .unwrap()
    }
}

/// Design 8.6 on `/v1.2/query`: A on reranking model 1, B on model 2, C
/// unenrolled. Each group reorders only within the merged positions it
/// held, C never moves, one rerank call per group and one shared query
/// embedding; the receipts name collection ids and the attempt rows are
/// attributed to the collections each call served.
#[tokio::test]
async fn query_reranks_groups_within_merged_positions() {
    let Some(url) = db_url("fanout_query_groups") else {
        return;
    };
    let f = fan(url).await;
    let answers = f.with_answers().await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "require").await;
    f.enroll("beta", "Query: ", RERANK_B, "require").await;
    let (alpha, beta, gamma) = (
        f.ids["alpha"].as_str(),
        f.ids["beta"].as_str(),
        f.ids["gamma"].as_str(),
    );
    let names = ["alpha", "beta", "gamma"];

    // Both rerankers return the merged order: the baseline.
    f.clear_attempts().await;
    let (embeds, (ra, rb)) = (f.stub.embeddings(), f.stub.reranks());
    let (status, body, _) = f.query(&names, json!({})).await;
    assert_eq!(status, 200, "{body}");
    let merged = answers.last_passages();
    let (a, b, c) = (
        positions(&merged, alpha),
        positions(&merged, beta),
        positions(&merged, gamma),
    );
    assert!(a.len() >= 2 && b.len() >= 2 && !c.is_empty(), "{merged:?}");
    assert_eq!(
        f.stub.embeddings(),
        embeds + 1,
        "one shared query embedding"
    );
    assert_eq!(
        f.stub.reranks(),
        (ra + 1, rb + 1),
        "one rerank call per group"
    );

    // Disclosure: one receipt per enrolled member and stage, keyed by the
    // collection id on this route; none for the unenrolled member.
    assert_eq!(body["execution"]["version"], 1, "{body}");
    let stages = body["execution"]["stages"].as_array().unwrap();
    assert_eq!(stages.len(), 4, "{body}");
    for s in stages {
        let collection = s["collection"].as_str().unwrap();
        assert!(collection == alpha || collection == beta, "{s}");
    }
    for id in [alpha, beta] {
        for stage in ["embedding", "reranking"] {
            let r = receipt(&body, id, stage).unwrap_or_else(|| panic!("{id} {stage}: {body}"));
            assert_eq!(r["applied"], true, "{r}");
            assert_eq!(r["state"], "ready", "{r}");
        }
    }
    assert_eq!(
        receipt(&body, alpha, "reranking").unwrap()["identity"],
        RERANK_MODEL
    );
    assert_eq!(
        receipt(&body, beta, "reranking").unwrap()["identity"],
        RERANK_B
    );
    assert_eq!(
        receipt(&body, alpha, "reranking").unwrap()["scored"],
        a.len().min(10) as u64
    );
    assert!(receipt(&body, gamma, "embedding").is_none());
    assert!(receipt(&body, gamma, "reranking").is_none());

    // I2: the shared embedding is one attempt naming both collections; each
    // rerank attempt names its own group's collection and model.
    let mut want = vec![
        (
            "embedding".to_string(),
            EMBED_MODEL.to_string(),
            f.sorted_ids(&["alpha", "beta"]),
        ),
        (
            "reranking".to_string(),
            RERANK_MODEL.to_string(),
            f.sorted_ids(&["alpha"]),
        ),
        (
            "reranking".to_string(),
            RERANK_B.to_string(),
            f.sorted_ids(&["beta"]),
        ),
    ];
    want.sort();
    assert_eq!(f.serving_attempts().await, want);

    // A's reranker reverses A's head: only A's positions change.
    f.stub.set(RERANK_MODEL, Rerank::Reverse);
    let (status, body, _) = f.query(&names, json!({})).await;
    assert_eq!(status, 200, "{body}");
    let served = answers.last_passages();
    assert_eq!(served.len(), merged.len());
    assert_eq!(positions(&served, alpha), a);
    assert_eq!(positions(&served, beta), b);
    assert_eq!(positions(&served, gamma), c);
    let mut a_reversed = chunks_at(&merged, &a);
    a_reversed.reverse();
    assert_eq!(chunks_at(&served, &a), a_reversed);
    assert_eq!(chunks_at(&served, &b), chunks_at(&merged, &b));
    assert_eq!(chunks_at(&served, &c), chunks_at(&merged, &c));

    // B's reranker reverses too: each within its own positions.
    f.stub.set(RERANK_B, Rerank::Reverse);
    let (status, body, _) = f.query(&names, json!({})).await;
    assert_eq!(status, 200, "{body}");
    let served = answers.last_passages();
    let mut b_reversed = chunks_at(&merged, &b);
    b_reversed.reverse();
    assert_eq!(chunks_at(&served, &a), a_reversed);
    assert_eq!(chunks_at(&served, &b), b_reversed);
    assert_eq!(chunks_at(&served, &c), chunks_at(&merged, &c));
}

/// I1 per group on `/v1.2/query`, which has no availability policy: B
/// (`require`) down refuses the whole query before any answer is composed;
/// A (`prefer`) down keeps A's merged order with `fused_order` while B still
/// reranks.
#[tokio::test]
async fn query_group_outage_follows_each_groups_own_policy() {
    let Some(url) = db_url("fanout_query_outage") else {
        return;
    };
    let f = fan(url).await;
    let answers = f.with_answers().await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "prefer").await;
    f.enroll("beta", "Query: ", RERANK_B, "require").await;
    let (alpha, beta) = (f.ids["alpha"].as_str(), f.ids["beta"].as_str());
    let names = ["alpha", "beta", "gamma"];
    let (status, body, _) = f.query(&names, json!({})).await;
    assert_eq!(status, 200, "{body}");
    let merged = answers.last_passages();
    let (a, b) = (positions(&merged, alpha), positions(&merged, beta));

    // The route accepts no availability policy, so a require refusal cannot
    // be turned into a withdrawal.
    let (status, body, _) = f
        .query(&names, json!({"collection_availability": "report"}))
        .await;
    assert_eq!(status, 400, "{body}");

    // B's endpoint down, A healthy and reversing: the query is refused and
    // nothing is sent to the answer provider.
    f.stub.set(RERANK_B, Rerank::Down);
    f.stub.set(RERANK_MODEL, Rerank::Reverse);
    let composed = answers.count();
    let (status, body, _) = f.query(&names, json!({})).await;
    assert_eq!(status, 503, "{body}");
    assert!(body["type"]
        .as_str()
        .unwrap()
        .ends_with("/inference-stage-unavailable"));
    assert!(body["detail"].as_str().unwrap().contains("stage=reranking"));
    assert!(
        body.get("content").is_none(),
        "no partial or fallback answer"
    );
    assert_eq!(answers.count(), composed, "no answer composed");

    // A's endpoint down under `prefer`, B healthy and reversing.
    f.stub.set(RERANK_MODEL, Rerank::Down);
    f.stub.set(RERANK_B, Rerank::Reverse);
    let (status, body, _) = f.query(&names, json!({})).await;
    assert_eq!(status, 200, "{body}");
    let served = answers.last_passages();
    assert_eq!(positions(&served, alpha), a);
    assert_eq!(positions(&served, beta), b);
    assert_eq!(
        chunks_at(&served, &a),
        chunks_at(&merged, &a),
        "merged order kept"
    );
    let mut b_reversed = chunks_at(&merged, &b);
    b_reversed.reverse();
    assert_eq!(chunks_at(&served, &b), b_reversed);
    let ra = receipt(&body, alpha, "reranking").unwrap();
    assert_eq!(ra["applied"], false);
    assert_eq!(ra["fallback"], "fused_order");
    assert_eq!(ra["policy"], "prefer");
    assert_eq!(ra["state"], "unavailable");
    assert_eq!(receipt(&body, beta, "reranking").unwrap()["applied"], true);

    let events: Vec<(String, String)> = sqlx::query_as(
        "SELECT collection_id, outcome FROM inference_stage_events
          WHERE tenant_id = $1 AND stage = 'reranking' ORDER BY recorded_at",
    )
    .bind(&f.tenant)
    .fetch_all(f.state.pg_pool().unwrap())
    .await
    .unwrap();
    assert!(
        events.contains(&(beta.to_string(), "refused".into())),
        "{events:?}"
    );
    assert!(
        events.contains(&(alpha.to_string(), "fallback".into())),
        "{events:?}"
    );
}

/// COMPAT on `/v1.2/query`: a query over collections none of which is
/// enrolled (inference enabled, a probed configuration, one member bound
/// but not enrolled) is byte-identical to the v1.4 query, carries no
/// `execution` and makes no inference call.
#[tokio::test]
async fn unenrolled_query_fan_out_is_unchanged() {
    let Some(url) = db_url("fanout_query_unenrolled") else {
        return;
    };
    let f = fan(url).await;
    let answers = f.with_answers().await;
    let names = ["alpha", "beta", "gamma"];
    let (status, before, before_bytes) = f.query(&names, json!({})).await;
    assert_eq!(status, 200, "{before}");
    let before_passages = answers.last_passages();
    f.bind("alpha", 0, "Query: ", RERANK_MODEL, "require").await;
    let (calls, (ra, rb)) = (f.stub.embeddings(), f.stub.reranks());
    let (status, after, after_bytes) = f.query(&names, json!({})).await;
    assert_eq!(status, 200, "{after}");
    assert!(after.get("execution").is_none(), "{after}");
    assert_eq!(before_bytes, after_bytes, "byte-identical response");
    assert_eq!(
        answers.last_passages(),
        before_passages,
        "same packed passages"
    );
    assert_eq!(f.stub.embeddings(), calls);
    assert_eq!(f.stub.reranks(), (ra, rb));
}

// ---------------------------------------------------------------------------
// shadow reranking of a fan-out
// ---------------------------------------------------------------------------

/// Members with `shadow.rerank` and no serving reranker are grouped after
/// the merged order is fixed: one shadow call per group, metered from the
/// shadow allocation only (I2 carve-out), each member's comparison recorded,
/// and the served turn unchanged. alpha and beta share model 1 (one group),
/// gamma is on model 2 (its own group).
#[tokio::test]
async fn fan_out_shadow_rerank_is_grouped_and_metered_as_shadow() {
    let Some(url) = db_url("fanout_shadow") else {
        return;
    };
    let f = fan(url).await;
    let session = f.session("abc").await;
    let (status, before, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{before}");
    let shadow = json!({"rerank": true});
    f.bind_shadow(
        "alpha",
        0,
        "Query: ",
        RERANK_MODEL,
        "require",
        shadow.clone(),
    )
    .await;
    f.bind_shadow(
        "beta",
        0,
        "Query: ",
        RERANK_MODEL,
        "require",
        shadow.clone(),
    )
    .await;
    f.bind_shadow("gamma", 0, "Query: ", RERANK_B, "require", shadow)
        .await;
    // A shadow reranker that would reverse its head must not move anything.
    f.stub.set(RERANK_MODEL, Rerank::Reverse);
    f.clear_attempts().await;
    let serving_reserved = f
        .count(
            "SELECT count(*) FROM token_budget_reservations WHERE tenant_id = $1 AND tier = 'all'",
        )
        .await;
    let (embeds, (ra, rb)) = (f.stub.embeddings(), f.stub.reranks());

    let (status, body, _) = f.turn(&session, json!({})).await;
    assert_eq!(status, 200, "{body}");
    assert!(
        body.get("execution").is_none(),
        "shadow is never disclosed as serving: {body}"
    );
    for member in ["collections_searched", "skipped", "hits", "envelopes"] {
        assert_eq!(
            serde_json::to_vec(&before[member]).unwrap(),
            serde_json::to_vec(&body[member]).unwrap(),
            "{member}: shadow never changes the served turn"
        );
    }

    // The shadow work runs in spawned tasks: wait for every comparison and
    // for every attempt to close, then briefly for any straggler that
    // should not exist.
    for _ in 0..100 {
        let compared = f
            .count("SELECT count(*) FROM inference_shadow_comparisons WHERE tenant_id = $1")
            .await;
        let open = f
            .count("SELECT count(*) FROM inference_attempts WHERE tenant_id = $1 AND finished_at IS NULL")
            .await;
        if compared >= 3 && open == 0 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;

    assert_eq!(f.stub.embeddings(), embeds, "nothing serves");
    assert_eq!(
        f.stub.reranks(),
        (ra + 1, rb + 1),
        "one shadow call per group"
    );
    assert!(
        f.serving_attempts().await.is_empty(),
        "nothing charged to serving"
    );
    assert_eq!(
        f.count(
            "SELECT count(*) FROM token_budget_reservations WHERE tenant_id = $1 AND tier = 'all'"
        )
        .await,
        serving_reserved,
        "no serving reservation"
    );
    // Each shadow attempt names its group's collections and reserved from
    // the shadow allocation.
    /// (stage, model, collection ids, reservation tier, outcome)
    type Attempt = (String, String, Vec<String>, Option<String>, String);
    let attempts: Vec<Attempt> = sqlx::query_as(
        "SELECT a.stage, a.model, a.collection_ids, r.tier, a.outcome
           FROM inference_attempts a
           LEFT JOIN token_budget_reservations r
             ON r.tenant_id = a.tenant_id AND r.id = a.reservation_id
          WHERE a.tenant_id = $1 AND a.purpose = 'shadow'",
    )
    .bind(&f.tenant)
    .fetch_all(f.state.pg_pool().unwrap())
    .await
    .unwrap();
    let mut attempts: Vec<_> = attempts
        .into_iter()
        .map(|(stage, model, mut ids, tier, outcome)| {
            ids.sort();
            (stage, model, ids, tier, outcome)
        })
        .collect();
    attempts.sort();
    let shadow_tier = Some("shadow".to_string());
    let mut want = vec![
        (
            "reranking".to_string(),
            RERANK_MODEL.to_string(),
            f.sorted_ids(&["alpha", "beta"]),
            shadow_tier.clone(),
            "succeeded".to_string(),
        ),
        (
            "reranking".to_string(),
            RERANK_B.to_string(),
            f.sorted_ids(&["gamma"]),
            shadow_tier,
            "succeeded".to_string(),
        ),
    ];
    want.sort();
    assert_eq!(attempts, want);

    // Each member records how its group's head would have moved, over the
    // index it was served from. alpha and beta share a six-candidate head
    // that model 1 reverses; gamma's model 2 keeps its three in order.
    type Row = (
        String,
        String,
        String,
        i32,
        Option<bool>,
        Option<i32>,
        String,
        Option<String>,
        String,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT collection_id, kind, outcome, k, top1_agrees, moved_positions,
                served_index_id, candidate_index_id, caller
           FROM inference_shadow_comparisons WHERE tenant_id = $1 ORDER BY collection_id",
    )
    .bind(&f.tenant)
    .fetch_all(f.state.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(rows.len(), 3, "one comparison per member: {rows:?}");
    let served = order(&body);
    assert_eq!(
        positions(&served, "alpha").len() + positions(&served, "beta").len(),
        6,
        "{body}"
    );
    let served_index = |name: &str| {
        body["envelopes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["collection"] == name)
            .and_then(|e| e["envelope"]["index_version"].as_str())
            .unwrap()
            .to_string()
    };
    for (name, k, top1, moved) in [
        ("alpha", 6, false, 6),
        ("beta", 6, false, 6),
        ("gamma", 3, true, 0),
    ] {
        let row = rows
            .iter()
            .find(|r| r.0 == f.ids[name])
            .unwrap_or_else(|| panic!("{name}: {rows:?}"));
        assert_eq!(
            (row.1.as_str(), row.2.as_str(), row.3, row.4, row.5),
            ("rerank", "compared", k, Some(top1), Some(moved)),
            "{name}: {row:?}"
        );
        assert_eq!(row.6, served_index(name), "{name}");
        assert_eq!(row.7, None);
        assert_eq!(row.8, UID);
    }
}

#[derive(Clone, Default)]
struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for Logs {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

// A local completion fixture. The answer is never sent outside this process's loopback listeners.
async fn support_session(f: &Fan, mode: &str, answer: &str) -> String {
    support_session_with_window(f, mode, answer, "", 16_000).await
}

async fn support_session_with_window(
    f: &Fan,
    mode: &str,
    answer: &str,
    windows: &str,
    context: usize,
) -> String {
    let content = answer.to_owned();
    let app = Router::new().route(
        "/api/chat",
        // Read the entire prompt before replying. Otherwise a large request
        // can still be in flight when the fixture closes the connection.
        axum::routing::post(move |_: axum::body::Bytes| {
            let content = content.clone();
            async move {
                axum::Json(json!({"model":"fixed","done":true,"done_reason":"stop",
            "message":{"role":"assistant","content":content},"prompt_eval_count":9,"eval_count":3}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let name = format!("fixture-{mode}");
    f.state.providers.apply(&f.tenant,&format!(
        "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{ name: {name} }}\nspec:\n  provider: ollama\n  endpoint: http://{addr}\n  models: {{ complete: [fixed], fast: fixed }}\n{windows}"
    )).await.unwrap();
    let yaml = format!(
        r#"
apiVersion: munarium.ioka.io/v1
kind: Runbook
metadata: {{ name: {name}, version: 1 }}
spec:
  collections: [{{ name: alpha, shape: article@1 }}]
  models:
    tasks:
      completion: {{ provider: {name}, model: fixed }}
  completion:
    promptTemplate: "{{query}}\n{{context}}"
    contextCharBudget: {context}
    statementSupport: {mode}
    verification: {{ quotes: true, citations: true, maxRetries: 0 }}
  steps: [{{ buildIndex: {{}} }}]
"#
    );
    sqlx::query("INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, $2, $3)")
        .bind(&f.tenant)
        .bind(format!("{name}@1"))
        .bind(yaml)
        .execute(f.state.pg_pool().unwrap())
        .await
        .unwrap();
    f.session(&name).await
}

#[tokio::test]
async fn statement_support_disclose_and_refuse_before_delivery() {
    let Some(url) = db_url("statement_support") else {
        return;
    };
    let f = fan(url).await;
    let text = "# Topic\nThe fictional gate closes.Heads up?";
    let off = support_session(&f, "off", text).await;
    let (status, legacy, _) = f.turn(&off, json!({"complete": true})).await;
    assert_eq!(status, 200);
    assert_eq!(legacy["completion"]["text"], text);
    assert_eq!(legacy["completion"]["model_context"]["window"], "unknown");
    assert_eq!(
        legacy["completion"]["model_context"]["passages_sent"],
        legacy["hits"].as_array().unwrap().len()
    );
    assert!(legacy["completion"].get("statement_support").is_none());
    let id = support_session(&f, "disclose", text).await;
    let (status, turn, _) = f.turn(&id, json!({"complete":true})).await;
    assert_eq!(status, 200, "{turn}");
    assert_eq!(turn["completion"]["text"], text);
    let receipt = &turn["completion"]["statement_support"];
    assert_eq!(receipt["unsupported"], 1);
    assert_eq!(receipt["not_statement"], 2);
    assert_eq!(receipt["results"][1]["reason"], "uncited");
    let stored = crate::sessions_api::op_get_session(&f.state, &f.tenant, &id)
        .await
        .unwrap();
    assert_eq!(
        stored.turns[0].completion.as_ref().unwrap()["statement_support"],
        *receipt
    );
    assert!(
        crate::sessions_api::op_get_session(&f.state, "another-tenant", &id)
            .await
            .is_err()
    );

    use munarium_proto::mmp::v1::{session_service_server::SessionService, TurnRequest};
    let svc = crate::grpc_platform::SessionSvc {
        state: f.state.clone(),
    };
    let request = |session: &str| {
        let mut req = tonic::Request::new(TurnRequest {
            decline_certified: false,
            session_id: session.to_owned(),
            query: "orchid nebula".into(),
            complete: true,
            ..Default::default()
        });
        req.metadata_mut()
            .insert("authorization", format!("Bearer {READER}").parse().unwrap());
        req.metadata_mut()
            .insert("munarium-uid", UID.parse().unwrap());
        req
    };
    let grpc = svc.turn(request(&id)).await.unwrap().into_inner();
    let completion = grpc.completion.unwrap();
    assert_eq!(completion.text, text);
    let grpc_receipt = completion.statement_support.unwrap();
    assert_eq!(grpc_receipt.unsupported, 1);
    assert_eq!(grpc_receipt.results[1].reason, "uncited");

    let logs = Logs::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    tracing::info!("support fixture ready");
    let marker = "The fictional oak marker must stay private";
    let answer = format!("He said \"{marker}\" [alpha/unknown].");
    let strict = support_session(&f, "refuse", &answer).await;
    let (status, problem, bytes) = f.turn(&strict, json!({"complete":true})).await;
    assert_eq!(status, 424);
    assert!(!String::from_utf8_lossy(&bytes).contains(marker));
    assert!(problem.to_string().contains("statement-support-refused"));
    let stream = f
        .router
        .clone()
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri(format!("/v1/sessions/{strict}/turns/stream"))
                .header("authorization", format!("Bearer {READER}"))
                .header("x-munarium-uid", UID)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"query":"orchid nebula","complete":true}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let events = String::from_utf8(
        to_bytes(stream.into_body(), 1_000_000)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    assert!(events.contains("statement-support-refused"));
    assert!(!events.contains(marker));
    let status = svc.turn(request(&strict)).await.unwrap_err();
    assert_eq!(status.code(), tonic::Code::FailedPrecondition);
    assert!(!format!("{status:?}").contains(marker));
    let history = crate::sessions_api::op_get_session(&f.state, &f.tenant, &strict)
        .await
        .unwrap();
    let mut lower = munarium_access::AccessCtx::unrestricted(UID, &f.tenant);
    lower.level = history.access_level - 1;
    assert!(
        crate::statement_support::check_history(&f.state, &lower, &history)
            .await
            .is_err()
    );
    let mut restricted = munarium_access::AccessCtx::unrestricted(UID, &f.tenant);
    restricted.runbooks = Some(vec!["other-runbook".to_owned()]);
    assert!(
        crate::statement_support::check_history(&f.state, &restricted, &history)
            .await
            .is_err()
    );
    let captured = String::from_utf8(logs.0.lock().unwrap().clone()).unwrap();
    assert!(captured.contains("support fixture ready"));
    assert!(!captured.contains(marker));
    assert_eq!(history.turns.len(), 3);
    for t in history.turns {
        let stored = t.completion.unwrap();
        assert_eq!(stored["statement_support"]["refused"], true);
        assert!(!stored.to_string().contains(marker));
    }
}

#[tokio::test]
async fn statement_support_cited_without_limits_is_not_checked() {
    let Some(url) = db_url("statement_support_missing") else {
        return;
    };
    let f = fan(url).await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "require").await;
    let (_, body, _) = f.turn(&f.session("abc").await, json!({})).await;
    let (_, chunk) = order(&body).into_iter().find(|p| p.0 == "alpha").unwrap();
    let id = support_session(&f, "disclose", &format!("Orchid nebula [alpha/{chunk}].")).await;
    let (status, turn, _) = f.turn(&id, json!({"complete":true})).await;
    assert_eq!(status, 200, "{turn}");
    let result = &turn["completion"]["statement_support"]["results"][0];
    assert_eq!(result["result"], "not_checked");
    assert_eq!(result["reason"], "missing_limits");
}

#[tokio::test]
async fn statement_support_uses_enrollment_and_budget_for_cited_passages_only() {
    use crate::statement_support::{Check, Settings};
    use munarium_runbooks::StatementSupport::{Disclose, Refuse};
    let Some(url) = db_url("statement_support_governed") else {
        return;
    };
    let f = fan(url).await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "require").await;
    let (_, turn, _) = f.turn(&f.session("abc").await, json!({})).await;
    let hits: Vec<munarium_api_types::TurnHitDto> =
        serde_json::from_value(turn["hits"].clone()).unwrap();
    let alpha: Vec<_> = hits.iter().filter(|h| h.collection == "alpha").collect();
    assert_eq!(alpha.len(), 3);
    let context=alpha.iter().take(2).map(|h|format!("{}\n",json!({
        "source_role":"document_hit","citation_id":format!("alpha/{}",h.chunk_id),"content":{"text":h.text}
    }))).collect::<String>();
    let answer = format!(
        "Two records [alpha/{}] [alpha/{}].",
        alpha[0].chunk_id, alpha[1].chunk_id
    );
    let ids = f.ids.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
    let access = munarium_access::AccessCtx::unrestricted(UID, &f.tenant);
    let settings = Settings::parse(
        &json!({"model_revision":RERANK_MODEL,"weak":1.0,"supported":2.0}).to_string(),
    )
    .unwrap();
    let run = |who, config| Check::new(&f.state, who, &ids, &context, &hits, config);
    let before = f.stub.reranks().0;
    let receipt = run(&access, settings.as_ref()).run(Refuse, &answer).await;
    assert_eq!(receipt.supported, 1, "{receipt:?}");
    assert!(!receipt.refused);
    assert_eq!(receipt.results[0].passages, 2);
    assert_eq!(
        receipt.results[0].model_revision.as_deref(),
        Some(RERANK_MODEL)
    );
    assert_eq!(receipt.results[0].limits.unwrap().supported, 2.0);
    assert_eq!(f.stub.reranks().0, before + 1);
    assert_eq!(
        f.stub.stub.documents.lock().unwrap().last().unwrap(),
        &[alpha[0].text.clone(), alpha[1].text.clone()]
    );
    let one = format!("One record [alpha/{}].", alpha[0].chunk_id);
    let weak = run(&access, settings.as_ref()).run(Refuse, &one).await;
    assert!(weak.refused);
    assert_eq!(weak.weak, 1);
    let before = f.stub.reranks().0;
    let wrong =
        Settings::parse(&json!({"model_revision":RERANK_B,"weak":0.0,"supported":1.0}).to_string())
            .unwrap();
    let changed = run(&access, wrong.as_ref()).run(Disclose, &answer).await;
    assert_eq!(changed.results[0].reason.as_deref(), Some("model_revision"));
    let unserved = format!("Other [alpha/{}].", alpha[2].chunk_id);
    let other = munarium_access::AccessCtx::unrestricted(UID, "another-tenant");
    let mut lower = access.clone();
    lower.level = -1;
    for (who, text) in [(&access, &unserved), (&other, &answer), (&lower, &answer)] {
        let result = run(who, settings.as_ref()).run(Refuse, text).await;
        assert_eq!(
            result.results[0].reason.as_deref(),
            Some("passage_not_readable")
        );
        assert!(result.refused);
    }
    assert_eq!(f.stub.reranks().0, before);
    // Never report one collection's limits against a different revision.
    f.enroll("beta", "Query: ", RERANK_B, "require").await;
    let before = f.stub.reranks().0;
    let beta = hits.iter().find(|h| h.collection == "beta").unwrap();
    let both = format!(
        "{context}{}\n",
        json!({
            "source_role":"document_hit","citation_id":format!("beta/{}",beta.chunk_id),
            "content":{"text":beta.text}
        })
    );
    let mixed = format!(
        "Mixed [alpha/{}] [beta/{}].",
        alpha[0].chunk_id, beta.chunk_id
    );
    let result = Check::new(&f.state, &access, &ids, &both, &hits, settings.as_ref())
        .run(Refuse, &mixed)
        .await;
    assert!(result.refused);
    assert_eq!(result.results[0].reason.as_deref(), Some("model_revision"));
    assert_eq!(result.results[0].model_revision.as_deref(), Some(RERANK_B));
    assert_eq!(result.results[0].result, "not_checked");
    assert!(result.results[0].limits.is_none());
    assert_eq!(f.stub.reranks().0, before);
    // Hold the real process permits. Cancelling a queued sentence spends nothing.
    let permits = f.state.inference.test_permits();
    let capacity = permits.available_permits();
    let held = permits.acquire_many(capacity as u32).await.unwrap();
    let task = run(&access, settings.as_ref()).run(Disclose, &answer);
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), task)
            .await
            .is_err()
    );
    drop(held);
    assert_eq!(permits.available_permits(), capacity);
    assert_eq!(f.stub.reranks().0, before);
    sqlx::query("INSERT INTO token_budget_reservations (id, tenant_id, config_name, tier, day, units, state)
         VALUES ($1 || '-fill', $1, 'lens', 'all', (now() AT TIME ZONE 'UTC')::date, 1000000, 'settled')")
        .bind(&f.tenant).execute(f.state.pg_pool().unwrap()).await.unwrap();
    let capped = run(&access, settings.as_ref()).run(Disclose, &answer).await;
    assert_eq!(
        capped.results[0].reason.as_deref(),
        Some("budget_exhausted")
    );
    assert_eq!(permits.available_permits(), capacity);
    assert_eq!(f.stub.reranks().0, before);
}

#[tokio::test]
async fn session_window_omits_whole_passages_and_checks_before_inference() {
    let Some(url) = db_url("session_window") else {
        return;
    };
    let f = fan(url).await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "require").await;
    let id = support_session_with_window(
        &f,
        "off",
        "Ok.",
        "  contextWindows: {fixed: 2500}\n",
        16_000,
    )
    .await;
    let before = f.stub.embeddings();
    let (status, refusal, _) = f
        .turn(
            &id,
            json!({"complete":true, "query": "orchid nebula   ".repeat(2_000)}),
        )
        .await;
    assert_eq!(status, 400);
    assert!(refusal.to_string().contains("contextWindows"), "{refusal}");
    assert_eq!(f.stub.embeddings(), before);
    let (status, turn, _) = f.turn(&id, json!({"complete":true})).await;
    assert_eq!(status, 200, "{turn}");
    assert!(!turn["hits"].as_array().unwrap().is_empty());
    let receipt = &turn["completion"]["model_context"];
    assert_eq!(receipt["window_tokens"], 2500);
    assert_eq!(receipt["passages_sent"], 0);
    assert_eq!(
        receipt["passages_omitted"],
        turn["hits"].as_array().unwrap().len()
    );
}

#[tokio::test]
async fn long_queries_fit_the_embedding_request_before_dispatch() {
    let Some(url) = db_url("long_embedding") else {
        return;
    };
    let f = fan(url).await;
    f.enroll("alpha", "Query: ", RERANK_MODEL, "require").await;
    let id = support_session(&f, "off", "Ok.").await;
    for (question, shorter) in [
        ("orchid nebula   ".repeat(2_000), false),
        (format!("orchid nebula {}", "\u{0001}".repeat(31986)), true),
    ] {
        assert_eq!(question.len(), 32_000);
        let (code, turn, _) = f.turn(&id, json!({"query":question})).await;
        assert_eq!(code, 200, "{turn}");
        let inputs = f.stub.stub.calls.last_inputs.lock().unwrap();
        let encoded =
            munarium_providers::OpenAiCompatibleEndpoint::embed_request_bytes(EMBED_MODEL, &inputs);
        assert!(encoded <= 65536);
        assert!(inputs[0].starts_with("Query: orchid nebula"));
        assert_eq!(inputs[0].ends_with(&question), !shorter);
        let reported = turn["shortened_stages"]
            .as_array()
            .is_some_and(|stages| stages.iter().any(|s| s == "embedding"));
        assert_eq!(reported, shorter, "{turn}");
        eprintln!("32,000-byte embedding shortened={shorter} request bytes={encoded}");
    }
}

#[tokio::test]
async fn session_support_keeps_fifty_distinct_citations_in_history() {
    let Some(url) = db_url("many_citations") else {
        return;
    };
    let f = fan(url).await;
    let retrieval = f.state.retrieval_for(&f.tenant).unwrap();
    let id = &f.ids["alpha"];
    for i in 0..47 {
        let text = format!("Orchid nebula, fictional record {i}.");
        let (source, _, _) = retrieval
            .put_source(
                "",
                "text/plain",
                &format!("notes-{i}.txt"),
                Some("article@1"),
                text.as_bytes(),
            )
            .await
            .unwrap();
        retrieval.bind_source(id, &source, None).await.unwrap();
    }
    retrieval
        .build_collection_index(id, 400, 1, true)
        .await
        .unwrap();
    let session = support_session_with_window(&f, "off", "Ok.", "", 100_000).await;
    let (_, read, _) = f.turn(&session, json!({"top_k":50})).await;
    let labels: Vec<_> = order(&read)
        .into_iter()
        .map(|(name, chunk)| format!("[{name}/{chunk}]"))
        .collect();
    assert_eq!(labels.len(), 50);
    let answer = format!("Orchid nebula {}.", labels.join(" "));
    let session = support_session_with_window(&f, "disclose", &answer, "", 100_000).await;
    let question = "orchid nebula   ".repeat(2_000);
    let (status, turn, _) = f
        .turn(
            &session,
            json!({"complete":true,"top_k":50,"query":question}),
        )
        .await;
    assert_eq!(status, 200, "{turn}");
    let receipt = &turn["completion"]["statement_support"];
    assert_eq!(receipt["results"][0]["passages"], 50);
    let stored = crate::sessions_api::op_get_session(&f.state, &f.tenant, &session)
        .await
        .unwrap();
    assert_eq!(stored.turns[0].query, question);
    let record = stored.turns[0].completion.as_ref().unwrap();
    assert_eq!(record["text"], answer);
    assert_eq!(record["statement_support"], *receipt);
    assert_eq!(record["model_context"]["passages_sent"], 50);
}
