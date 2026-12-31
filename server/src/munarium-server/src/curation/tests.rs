// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::config::{AuthMode, StaticRole};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
use serde_json::{json, Value};
use tower::ServiceExt;

const FLAGS: &str = "/v1/answer-feedback";
const TERMS: &str = "/v1/vocabulary-proposals";
const MARKER: &str = "private customer note";
fn flag() -> Value {
    json!({"session_id":"s","ordinal":1,"category":"wrong","note":MARKER})
}
fn proposal() -> Value {
    json!({"collection_id":"north-id","revision":7,"groups":[["car","auto"]],"reason":MARKER})
}

struct Fixture {
    state: Arc<AppState>,
    tenant: String,
    router: axum::Router,
}

impl Fixture {
    async fn new(url: Option<String>, max: usize) -> Self {
        let tenant = format!("curation-{}", uuid::Uuid::new_v4());
        let mut config = crate::providers_api::usage_tests::test_config(
            url,
            AuthMode::Static(vec![
                ("writer".into(), tenant.clone(), StaticRole::Rw),
                ("other".into(), format!("{tenant}-other"), StaticRole::Rw),
                ("read".into(), tenant.clone(), StaticRole::Ro),
            ]),
            false,
        );
        config.token_secret = Some(uuid::Uuid::new_v4().simple().to_string().into_bytes());
        let mut state = Arc::into_inner(AppState::new(config).await.unwrap()).unwrap();
        let limits = &mut state.curation;
        limits.max_records = max;
        limits.text_bytes = 32;
        limits.record_bytes = 1024;
        let state = Arc::new(state);
        let hits = json!([{
            "collection": "north", "chunk_id": "chunk", "source_id": "source",
            "source_path": "doc", "source_content_hash": "abc",
            "text": "never copy this passage", "score": 1.0
        }]);
        let envelopes = json!([
            {"collection": "north", "envelope": {"index_version": "north@8", "source_ids": ["source"]}},
            {"collection": "south", "envelope": {"index_version": "south@3", "source_ids": []}}
        ]);
        if let Some(pool) = state.pg_pool() {
            sqlx::query(
                "INSERT INTO collections(tenant_id,id,name,shape_ref,access_level,compartments)
                 VALUES($1,'north-id','north','x@1',1,'{blue}'),
                       ($1,'south-id','south','x@1',2,'{blue}')",
            )
            .bind(&tenant)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO collection_vocabularies(tenant_id,collection_id,vocabulary,revision)
                 VALUES($1,'north-id','{}',7)",
            )
            .bind(&tenant)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO sessions(tenant_id,id,uid,runbook_ref,access_level)
                 VALUES($1,'s','pat','run@7',2),
                       ($1,'lee-session','lee','run@7',2)",
            )
            .bind(&tenant)
            .execute(pool)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO session_turns
                 (tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope)
                 VALUES($1,'s',1,'pat','q','{north,south}',$2,$3),
                       ($1,'lee-session',1,'lee','q','{north,south}',$2,$3)",
            )
            .bind(&tenant)
            .bind(hits)
            .bind(envelopes)
            .execute(pool)
            .await
            .unwrap();
        } else {
            let mut mem = state.curation.memory.lock().await;
            let t = mem.tenants.entry(tenant.clone()).or_default();
            for (name, level) in [("north", 1), ("south", 2)] {
                let id = format!("{name}-id");
                t.collections.insert(
                    id.clone(),
                    Collection {
                        id,
                        name: name.into(),
                        access_level: level,
                        compartments: vec!["blue".into()],
                        status: "active".into(),
                        revision: 7,
                        withheld: false,
                    },
                );
            }
            t.turns.insert(
                ("s".into(), 1),
                Turn {
                    uid: "pat".into(),
                    runbook_ref: "run@7".into(),
                    collections_searched: vec!["north".into(), "south".into()],
                    hits: sqlx::types::Json(serde_json::from_value(hits).unwrap()),
                    envelope: sqlx::types::Json(serde_json::from_value(envelopes).unwrap()),
                },
            );
            let mut second = t.turns[&("s".into(), 1)].clone();
            second.uid = "lee".into();
            t.turns.insert(("lee-session".into(), 1), second);
        }
        Self {
            router: crate::rest::router(state.clone()),
            state,
            tenant,
        }
    }

    fn token(&self, uid: &str, level: i32, blue: bool, runbook: &str) -> String {
        self.scoped_token(
            uid,
            level,
            blue,
            runbook,
            vec![SCOPE_QUERY.into(), SCOPE_VOCABULARY.into()],
        )
    }

    fn scoped_token(
        &self,
        uid: &str,
        level: i32,
        blue: bool,
        runbook: &str,
        scopes: Vec<String>,
    ) -> String {
        munarium_access::issue(
            self.state.config.token_secret.as_ref().unwrap(),
            uid,
            &self.tenant,
            level,
            if blue { vec!["blue".into()] } else { vec![] },
            scopes,
            Some(vec![runbook.into()]),
            300,
            uuid::Uuid::new_v4().to_string(),
        )
        .unwrap()
        .0
    }

    async fn call(
        &self,
        path: &str,
        token: &str,
        uid: &str,
        key: &str,
        body: Value,
    ) -> (u16, Value) {
        let mut req = Request::builder()
            .method(if body.is_null() { "GET" } else { "POST" })
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("x-munarium-uid", uid)
            .header("content-type", "application/json");
        if !key.is_empty() {
            req = req.header("idempotency-key", key);
        }
        let res = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap();
        let status = res.status().as_u16();
        let bytes = to_bytes(res.into_body(), 4_000_000).await.unwrap();
        let json: Value = serde_json::from_slice(&bytes).unwrap();
        if status >= 400 {
            assert!(!json.to_string().contains(MARKER));
        }
        (status, json)
    }
    async fn post(&self, path: &str, key: &str, body: Value) -> (u16, Value) {
        self.call(path, "writer", "pat", key, body).await
    }
    async fn list(&self, path: &str, token: &str, uid: &str) -> Value {
        let (status, json) = self.call(path, token, uid, "", Value::Null).await;
        assert_eq!(status, 200, "{json}");
        json
    }
    fn rpc(&self, key: &str, body: Value) -> tonic::Request<pb::ServerApiRequest> {
        let mut req = tonic::Request::new(pb::ServerApiRequest {
            body: serde_json::to_vec(&body).unwrap(),
            ..Default::default()
        });
        req.metadata_mut()
            .insert("authorization", "Bearer writer".parse().unwrap());
        req.metadata_mut()
            .insert("munarium-uid", "pat".parse().unwrap());
        if !key.is_empty() {
            req.metadata_mut()
                .insert("idempotency-key", key.parse().unwrap());
        }
        req
    }
}

async fn contract(url: Option<String>) {
    let f = Fixture::new(url.clone(), 20).await;
    let (status, first) = f.post(FLAGS, "one", flag()).await;
    assert_eq!(status, 200, "{first}");
    assert_eq!(first["author"], "pat");
    assert!(first["created_at"].is_string());
    let snapshot = &first["content"]["answer"];
    assert_eq!(snapshot["runbook_ref"], "run@7");
    assert_eq!(snapshot["indexes"][1]["index_version"], "south@3");
    assert_eq!(snapshot["citations"][0]["chunk_id"], "chunk");
    assert!(!first.to_string().contains("never copy"));
    assert_eq!(f.post(FLAGS, "one", flag()).await.1, first);
    let mut next = flag();
    next["category"] = json!("outdated");
    next["link"] = json!({"corrects":first["id"]});
    let (code, error) = f.post(FLAGS, "one", next.clone()).await;
    assert_eq!(code, 422);
    assert!(error["type"]
        .as_str()
        .unwrap()
        .ends_with("idempotency-mismatch"));
    for (token, uid) in [("writer", "lee"), ("other", "pat")] {
        assert_eq!(f.call(FLAGS, token, uid, "foreign", flag()).await.0, 404);
    }
    assert_eq!(f.list(FLAGS, "other", "pat").await["records"], json!([]));
    let (a, b) = tokio::join!(
        f.post(FLAGS, "two", next.clone()),
        f.post(FLAGS, "two", next)
    );
    assert_eq!(a.0, 200);
    assert_eq!(a, b);
    let page = f.list("/v1/answer-feedback?limit=1", "writer", "pat").await;
    assert_eq!(page["records"], json!([first]));
    let cursor = page["next_after"].as_i64().unwrap();
    let mut withdrawal = flag();
    withdrawal["category"] = json!("unsupported");
    withdrawal["link"] = json!({"withdraws":a.1["id"]});
    withdrawal.as_object_mut().unwrap().remove("note");
    let third = f.post(FLAGS, "three", withdrawal).await;
    assert_eq!(third.0, 200);
    assert!(third.1["content"]["answer"]["feedback"]["note"].is_null());
    let more = f
        .list(&format!("{FLAGS}?after={cursor}"), "writer", "pat")
        .await;
    assert_eq!(more["records"], json!([a.1, third.1]));
    assert!(more["next_after"].is_null());

    let p = f.post(TERMS, "terms", proposal()).await;
    assert_eq!(p.0, 200, "{}", p.1);
    assert_eq!(p.1["content"]["vocabulary"]["revision"], 7);
    assert_eq!(f.post(TERMS, "terms", proposal()).await, p);
    let mut stale = proposal();
    stale["revision"] = json!(6);
    assert_eq!(f.post(TERMS, "stale", stale).await.0, 400);
    let mut wrong = proposal();
    wrong["link"] = json!({"withdraws":first["id"]});
    assert_eq!(f.post(TERMS, "wrong", wrong.clone()).await.0, 404);
    wrong["link"] = json!({"corrects":p.1["id"]});
    assert_eq!(f.call(TERMS, "writer", "lee", "link", wrong).await.0, 404);
    assert_eq!(
        f.call(TERMS, "read", "pat", "readonly", proposal()).await.0,
        403
    );
    assert_eq!(
        f.call(TERMS, "writer", "lee", "terms", proposal()).await.0,
        422
    );
    assert_eq!(
        f.call(TERMS, "other", "pat", "terms", proposal()).await.0,
        404
    );
    assert_eq!(f.post(TERMS, "one", proposal()).await.0, 422);
    let lower = f.token("pat", 0, true, "run");
    let outsider = f.token("lee", 1, true, "run");
    let no_compartment = f.token("lee", 2, false, "run");
    let restricted = f.token("lee", 2, true, "other");
    let cleared = f.token("lee", 2, true, "run");
    assert_eq!(
        f.call(TERMS, &lower, "pat", "inaccessible", proposal())
            .await
            .0,
        404
    );
    assert_eq!(f.call(FLAGS, &lower, "pat", "fresh", flag()).await.0, 404);
    assert_eq!(
        f.call(FLAGS, &lower, "pat", "one", flag()).await,
        (200, first.clone())
    );
    assert_eq!(f.list(FLAGS, &lower, "pat").await["records"][0], first);
    assert_eq!(f.list(TERMS, &lower, "pat").await["records"][0], p.1);
    assert_eq!(f.call(TERMS, &lower, "pat", "terms", proposal()).await, p);
    let other_runbook = f.token("pat", 2, true, "other");
    assert_eq!(
        f.list(FLAGS, &other_runbook, "pat").await["records"],
        json!([])
    );
    assert_eq!(
        f.call(FLAGS, &other_runbook, "pat", "one", flag()).await.0,
        404
    );
    for token in [&outsider, &no_compartment, &restricted] {
        assert_eq!(f.list(FLAGS, token, "lee").await["records"], json!([]));
    }
    assert_eq!(
        f.list(TERMS, &no_compartment, "lee").await["records"],
        json!([])
    );
    assert_eq!(f.list(FLAGS, &cleared, "lee").await["records"][0], first);
    assert_eq!(
        f.list(TERMS, &cleared, "lee").await["records"],
        json!([p.1])
    );

    let grpc = crate::grpc_api::ServerApiSvc::new(f.state.clone());
    let err = grpc
        .create_answer_feedback(f.rpc("one", flag()))
        .await
        .unwrap_err();
    assert_eq!(err.code(), tonic::Code::InvalidArgument);
    assert!(!err.message().contains(MARKER));
    let answer = grpc
        .create_answer_feedback(f.rpc("grpc", flag()))
        .await
        .unwrap()
        .into_inner();
    let again = grpc
        .create_answer_feedback(f.rpc("grpc", flag()))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(answer.body, again.body);
    let terms = grpc
        .create_vocabulary_proposal(f.rpc("grpc-p", proposal()))
        .await
        .unwrap()
        .into_inner();
    for (path, row, reply) in [
        (
            FLAGS,
            answer,
            grpc.list_answer_feedback(f.rpc("", Value::Null))
                .await
                .unwrap()
                .into_inner(),
        ),
        (
            TERMS,
            terms,
            grpc.list_vocabulary_proposals(f.rpc("", Value::Null))
                .await
                .unwrap()
                .into_inner(),
        ),
    ] {
        let page = f.list(path, "writer", "pat").await;
        assert_eq!(serde_json::from_slice::<Value>(&reply.body).unwrap(), page);
        assert_eq!(
            page["records"].as_array().unwrap().last().unwrap(),
            &serde_json::from_slice::<Value>(&row.body).unwrap()
        );
    }

    if let Some(pool) = f.state.pg_pool() {
        let rev: i64 =
            sqlx::query_scalar("SELECT revision FROM collection_vocabularies WHERE tenant_id=$1")
                .bind(&f.tenant)
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(rev, 7);
        let mut count = 0;
        for _ in 0..50 {
            count = sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM interactions
                 WHERE tenant_id=$1 AND method LIKE '%answer-feedback%'",
            )
            .bind(&f.tenant)
            .fetch_one(pool)
            .await
            .unwrap();
            if count >= 8 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        assert!(count >= 8);
        let copies: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM interactions WHERE tenant_id=$1
                  AND (request::text LIKE $2 OR response::text LIKE $2)
                UNION ALL SELECT 1 FROM idempotency_keys
                  WHERE tenant_id=$1 AND response_body LIKE $2)",
        )
        .bind(&f.tenant)
        .bind(format!("%{MARKER}%"))
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(!copies);
        sqlx::query(
            "INSERT INTO source_retention(tenant_id,source_id,path,denied)
             VALUES($1,'source','doc',true)",
        )
        .bind(&f.tenant)
        .execute(pool)
        .await
        .unwrap();
    } else {
        f.state
            .curation
            .memory
            .lock()
            .await
            .tenants
            .get_mut(&f.tenant)
            .unwrap()
            .denied
            .insert("source".into());
    }
    assert_eq!(f.list(FLAGS, "writer", "pat").await["records"], json!([]));
    assert_eq!(f.post(FLAGS, "one", flag()).await.0, 404);
    if let Some(pool) = f.state.pg_pool() {
        // Isolate removal of the turn from the earlier denial.
        sqlx::query("DELETE FROM source_retention WHERE tenant_id=$1")
            .bind(&f.tenant)
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM session_turns WHERE tenant_id=$1")
            .bind(&f.tenant)
            .execute(pool)
            .await
            .unwrap();
    } else {
        let mut mem = f.state.curation.memory.lock().await;
        let t = mem.tenants.get_mut(&f.tenant).unwrap();
        t.turns.clear();
        t.denied.clear();
    }
    assert_eq!(f.list(FLAGS, "writer", "pat").await["records"], json!([]));
    assert_eq!(f.post(FLAGS, "gone", flag()).await.0, 404);
    assert_eq!(f.post(FLAGS, "one", flag()).await.0, 404);
    assert!(!crate::metrics::render(&f.state).contains(MARKER));
    limits(url).await;
}

async fn limits(url: Option<String>) {
    let f = Fixture::new(url.clone(), 2).await;
    for (path, input, field) in [(FLAGS, flag(), "note"), (TERMS, proposal(), "reason")] {
        assert_eq!(f.post(path, "", input.clone()).await.0, 400);
        assert_eq!(f.post(path, &"k".repeat(257), input.clone()).await.0, 400);
        let mut over = input.clone();
        over[field] = json!("é".repeat(17));
        assert_eq!(f.post(path, "over", over).await.0, 400);
        let mut extra = input.clone();
        extra["author"] = json!(MARKER);
        assert_eq!(f.post(path, "extra", extra).await.0, 400);
        for q in ["?limit=0", "?limit=101", "?after=-1"] {
            assert_eq!(f.post(&format!("{path}{q}"), "", Value::Null).await.0, 400);
        }
    }
    let mut invented = flag();
    invented["runbook_ref"] = json!("invented@1");
    assert_eq!(f.post(FLAGS, "invented", invented).await.0, 400);
    let mut invalid = flag();
    invalid["category"] = json!(MARKER);
    assert_eq!(f.post(FLAGS, "category", invalid).await.0, 400);
    let mut blank = proposal();
    blank["reason"] = json!(" ");
    assert_eq!(f.post(TERMS, "blank", blank).await.0, 400);
    for groups in [
        json!([["only"]]),
        json!([["case", "CASE"]]),
        json!([(0..51).map(|i| format!("term{i}")).collect::<Vec<_>>()]),
    ] {
        let mut invalid = proposal();
        invalid["groups"] = groups;
        assert_eq!(f.post(TERMS, "groups", invalid).await.0, 400);
    }
    let separate = Fixture::new(url.clone(), 1).await;
    separate.state.fleet.set_environment(&separate.tenant);
    let mut many = proposal();
    many["groups"] = json!([(0..50).map(|i| format!("p{i}")).collect::<Vec<_>>()]);
    if separate.state.pg_pool().is_some() {
        let (status, error) = separate.post(TERMS, "not-ready", many.clone()).await;
        assert_eq!(status, 400);
        assert!(error["detail"]
            .as_str()
            .unwrap()
            .contains("vocabulary.phrases"));
        crate::replica_fleet::beat(&separate.state).await.unwrap();
    }
    let (status, result) = separate.post(TERMS, "ready", many).await;
    assert_eq!(status, 200, "{result}");
    let mut large = proposal();
    large["groups"] = json!([["a", "x".repeat(121)]]);
    assert_eq!(f.post(TERMS, "term", large.clone()).await.0, 400);
    large["groups"] = json!([(0..11)
        .map(|n| format!("{}-{n}", "z".repeat(100)))
        .collect::<Vec<_>>()]);
    assert_eq!(f.post(TERMS, "bytes", large).await.0, 400);
    // This fits on the wire. The stored revision, id and attribution push it over.
    let mut near = proposal();
    near["groups"] = json!([(0..8)
        .map(|n| format!("{}-{n}", "z".repeat(107)))
        .collect::<Vec<_>>()]);
    let parsed: VocabularyProposal = serde_json::from_value(near.clone()).unwrap();
    assert!(
        serde_json::to_vec(&("pat", Submission::Vocabulary(parsed)))
            .unwrap()
            .len()
            <= 1024
    );
    let (status, problem) = f.post(TERMS, "stored-bytes", near).await;
    assert_eq!(status, 400);
    assert!(problem["detail"]
        .as_str()
        .unwrap()
        .contains("stored record"));
    let mut valid = flag();
    valid["note"] = json!("é".repeat(16));
    let mut exact = proposal();
    exact["reason"] = json!("é".repeat(16));
    let (a, b) = tokio::join!(
        f.post(FLAGS, "left", valid.clone()),
        f.post(TERMS, "right", exact)
    );
    assert_eq!((a.0, b.0), (200, 200));
    assert_ne!(a.1["id"], b.1["id"]);
    assert_eq!(f.post(FLAGS, "third", flag()).await.0, 429);
    assert_eq!(f.post(FLAGS, "left", valid).await, a);
    assert_eq!(
        f.call(TERMS, "writer", "lee", "separate", proposal())
            .await
            .0,
        200
    );
    let last = Fixture::new(url, 1).await;
    let (a, b) = tokio::join!(
        last.post(FLAGS, "last-flag", flag()),
        last.post(TERMS, "last-proposal", proposal())
    );
    assert!(matches!((a.0, b.0), (200, 429) | (429, 200)));
}

#[tokio::test]
async fn records_in_memory() {
    contract(None).await;
}

#[tokio::test]
async fn records_in_postgres() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL unavailable");
        return;
    };
    contract(Some(url)).await;
}

// A query-only caller must get the same page as if other authors had no rows.
async fn flag_pages(url: Option<String>) {
    let f = Fixture::new(url, 300).await;
    let (status, foreign) = f.post(FLAGS, "foreign", flag()).await;
    assert_eq!(status, 200);
    let reader = f.scoped_token("lee", 2, true, "run", vec![SCOPE_QUERY.into()]);
    let curator = f.token("lee", 2, true, "run");
    let lowered = f.token("lee", 1, true, "run");
    let page = |token: String, after: i64, limit: usize| {
        let f = &f;
        async move {
            let rest = f
                .list(
                    &format!("{FLAGS}?limit={limit}&after={after}"),
                    &token,
                    "lee",
                )
                .await;
            let mut req = f.rpc("", Value::Null);
            req.metadata_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            req.metadata_mut()
                .insert("munarium-uid", "lee".parse().unwrap());
            req.get_mut().query_parameters = vec![
                pb::ServerApiParameter {
                    name: "limit".into(),
                    value: limit.to_string(),
                },
                pb::ServerApiParameter {
                    name: "after".into(),
                    value: after.to_string(),
                },
            ];
            let rpc = crate::grpc_api::ServerApiSvc::new(f.state.clone())
                .list_answer_feedback(req)
                .await
                .unwrap()
                .into_inner();
            assert_eq!(serde_json::from_slice::<Value>(&rpc.body).unwrap(), rest);
            rest
        }
    };
    let empty = json!({"records":[],"next_after":null});
    assert_eq!(page(reader.clone(), 0, 1).await, empty);
    assert_eq!(
        page(curator.clone(), 0, 1).await["records"],
        json!([foreign])
    );
    assert_eq!(page(lowered, 0, 1).await, empty);

    let own = |key: &'static str| {
        let f = &f;
        let reader = &reader;
        async move {
            let mut input = flag();
            input["session_id"] = json!("lee-session");
            let (status, row) = f.call(FLAGS, reader, "lee", key, input).await;
            assert_eq!(status, 200);
            row
        }
    };
    let first = own("first").await;
    let first_id = first["id"].as_i64().unwrap();
    // More than the eight batches of 32 in the bounded page scan.
    for n in 0..257 {
        assert_eq!(f.post(FLAGS, &format!("foreign-{n}"), flag()).await.0, 200);
    }
    assert_eq!(page(reader.clone(), first_id, 1).await, empty);
    assert_eq!(
        page(reader.clone(), 0, 1).await,
        json!({"records":[first],"next_after":null})
    );
    assert_eq!(
        page(curator, first_id, 1).await["records"][0]["author"],
        "pat"
    );
    let second = own("second").await;
    assert_eq!(
        page(reader.clone(), 0, 2).await,
        json!({"records":[first,second],"next_after":null})
    );
    let start = page(reader.clone(), 0, 1).await;
    assert_eq!(start, json!({"records":[first],"next_after":first_id}));
    let third = own("third").await;
    let middle = page(reader.clone(), first_id, 1).await;
    assert_eq!(
        middle,
        json!({"records":[second],"next_after":second["id"]})
    );
    assert_eq!(
        page(reader.clone(), second["id"].as_i64().unwrap(), 1).await,
        json!({"records":[third],"next_after":null})
    );
}

#[tokio::test]
async fn flag_pages_in_memory() {
    flag_pages(None).await;
}

#[tokio::test]
async fn flag_pages_in_postgres() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL unavailable");
        return;
    };
    flag_pages(Some(url)).await;
}

#[tokio::test]
async fn database_failure_logs_only_operation_and_class() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL unavailable");
        return;
    };
    let f = Fixture::new(Some(url), 2).await;
    let (status, row) = f.post(FLAGS, "ok", flag()).await;
    assert_eq!(status, 200);
    let mut record: CurationRecord = serde_json::from_value(row).unwrap();
    record.author = "fixture-author".into();
    let mut tx = f.state.pg_pool().unwrap().begin().await.unwrap();
    // Shadow only this transaction's insert. PostgreSQL includes the failed
    // row in the check violation detail, which must never reach tracing.
    sqlx::query(
        "CREATE TEMP TABLE curation_records
        (LIKE public.curation_records, CHECK (id < 0)) ON COMMIT DROP",
    )
    .execute(&mut *tx)
    .await
    .unwrap();

    struct Log(Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let output = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_max_level(tracing::Level::WARN)
        .with_writer(move || Log(writer.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let err = Store::Pg(tx)
        .save(&f.state, &f.tenant, "failed", "dummy", &record)
        .await
        .unwrap_err();
    let (status, problem) = crate::error::to_problem(&err);
    assert_eq!(status, axum::http::StatusCode::INTERNAL_SERVER_ERROR);
    assert_eq!(
        problem.detail.as_deref(),
        Some("storage error; see the server log for this request id")
    );
    let logs = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    assert_eq!(logs.lines().count(), 1);
    assert_eq!(logs.matches("23514").count(), 1);
    assert!(logs.contains("insert_record"));
    for private in [MARKER, "fixture-author", &f.tenant, "Failing row"] {
        assert!(!logs.contains(private));
    }
}

#[tokio::test]
async fn body_authority_checks_each_feedback_scope_before_reading() {
    let f = Fixture::new(None, 20).await;
    for (path, scope, wrong, body) in [
        (FLAGS, SCOPE_QUERY, SCOPE_VOCABULARY, flag()),
        (TERMS, SCOPE_VOCABULARY, SCOPE_QUERY, proposal()),
    ] {
        let right = f.scoped_token("pat", 2, true, "run", vec![scope.into()]);
        let (status, result) = f.call(path, &right, "pat", scope, body).await;
        assert!((200..300).contains(&status), "{status} {result}");
        let denied = f.scoped_token("pat", 2, true, "run", vec![wrong.into()]);
        let unread = Body::from_stream(tokio_stream::iter(std::iter::from_fn(
            || -> Option<Result<bytes::Bytes, std::io::Error>> {
                panic!("read before scope check")
            },
        )));
        let req = Request::post(path)
            .header("authorization", format!("Bearer {denied}"))
            .header("content-type", "application/json")
            .body(unread)
            .unwrap();
        assert_eq!(f.router.clone().oneshot(req).await.unwrap().status(), 403);
    }
}

#[tokio::test]
async fn filtered_native_search_admits_query_scoped_access_before_decode() {
    let f = Fixture::new(None, 20).await;
    for scope in [SCOPE_QUERY, SCOPE_VOCABULARY] {
        let token = f.scoped_token("pat", 2, true, "run", vec![scope.into()]);
        let req = Request::post("/mmp.v1.RetrievalService/HybridSearch")
            .header("authorization", format!("Bearer {token}"))
            .body(())
            .unwrap();
        let check = crate::grpc_body::typed(&f.state, req.headers(), req.uri().path()).await;
        assert_eq!(check.is_ok(), scope == SCOPE_QUERY);
    }
}
