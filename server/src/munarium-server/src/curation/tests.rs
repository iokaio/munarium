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
                ("manager".into(), tenant.clone(), StaticRole::Mgmt),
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
                    hits: serde_json::from_value(hits).unwrap(),
                    envelope: serde_json::from_value(envelopes).unwrap(),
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
        .save(&f.state.curation, &f.tenant, "failed", "dummy", &record)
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

const QUEUE: &str = "/v1/reviews";

fn review_database() -> Option<String> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("Review PostgreSQL test NOT RUN. MUNARIUM_TEST_DATABASE_URL is unset.");
        return None;
    };
    Some(url)
}

#[tokio::test]
async fn review_refuses_an_application_token() {
    if review_database().is_none() {
        return;
    }
    let tenant = format!("review-app-{}", uuid::Uuid::new_v4());
    let (state, bearer) = crate::application_tests::query_application(&tenant).await;
    let response = crate::rest::router(state)
        .oneshot(
            Request::get(QUEUE)
                .header("authorization", format!("Bearer {bearer}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 403);
    let body: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 65536).await.unwrap()).unwrap();
    assert!(body["type"].as_str().unwrap().ends_with("/scope-missing"));
}

async fn review_person_scopes(url: Option<String>) {
    let f = Fixture::new(url, 20).await;
    for scope in [
        munarium_access::SCOPE_AUDIT_READ,
        munarium_access::SCOPE_OPS_READ,
    ] {
        let (code, flag) = f.post(FLAGS, &format!("submit-{scope}"), flag()).await;
        assert_eq!(code, 200);
        let path = format!("{QUEUE}/flag-{}", flag["id"]);
        let (code, issued) = f
            .call(
                "/v1/access-tokens",
                "manager",
                "ops",
                "",
                json!({
                    "uid":"lee","access_level":2,"compartments":["blue"],"runbook_refs":["run"],
                    "scopes":[scope,"review"],"ttl_secs":60
                }),
            )
            .await;
        assert_eq!(code, 200);
        let token = issued["token"].as_str().unwrap();
        assert_eq!(
            f.list(QUEUE, token, "lee").await["items"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            f.call(
                &path,
                token,
                "lee",
                &format!("take-{scope}"),
                operation("assign", 0)
            )
            .await
            .0,
            200
        );
        let mut change = operation("decide", 1);
        change["decision"] = json!("dismiss");
        let (code, result) = f
            .call(&path, token, "lee", &format!("decide-{scope}"), change)
            .await;
        assert_eq!(code, 200);
        assert_eq!(result["actor"], "lee");
        assert_eq!(result["actor_kind"], "capability");
        assert_eq!(f.list(QUEUE, token, "lee").await["items"], json!([]));
    }
}

#[tokio::test]
async fn review_person_scopes_memory() {
    review_person_scopes(None).await
}
#[tokio::test]
async fn review_person_scopes_postgres() {
    if let Some(url) = review_database() {
        review_person_scopes(Some(url)).await
    }
}

async fn review_occurrences(url: Option<String>) {
    let f = Fixture::new(url.clone(), 20).await;
    let store = f.state.store_for(&f.tenant).await.unwrap();
    let v = store.create_version(None, None).await.unwrap();
    let finding = munarium_core::types::GateFinding {
        rule_id: "gate.test".into(),
        severity: munarium_core::types::Severity::Warn,
        message: MARKER.into(),
        scope_path: None,
        detail: None,
    };
    store
        .record_findings(&v, 0, &[finding.clone(), finding])
        .await
        .unwrap();
    let page = format!("{QUEUE}?kind=finding&limit=1");
    let first = f.list(&page, "manager", "lee").await;
    assert_eq!(first["items"].as_array().unwrap().len(), 1);
    assert!(!first.to_string().contains(MARKER));
    let next = format!("{page}&cursor={}", first["next_cursor"].as_str().unwrap());
    let second = f.list(&next, "manager", "lee").await;
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_ne!(first["items"][0]["id"], second["items"][0]["id"]);
    assert!(second["next_cursor"].is_null());
    assert_eq!(
        f.call(&next, "manager", "pat", "", Value::Null).await.0,
        400
    );
    assert_eq!(
        f.call(
            &next.replace("finding", "flag"),
            "manager",
            "lee",
            "",
            Value::Null
        )
        .await
        .0,
        400
    );
    if let Some(url) = url {
        let cfg = crate::providers_api::usage_tests::test_config(
            Some(url),
            AuthMode::Static(vec![("manager".into(), f.tenant.clone(), StaticRole::Mgmt)]),
            false,
        );
        let state = AppState::new(cfg).await.unwrap();
        let restarted = Fixture {
            router: crate::rest::router(state.clone()),
            tenant: f.tenant.clone(),
            state,
        };
        assert_eq!(restarted.list(&page, "manager", "lee").await, first);
        assert_eq!(restarted.list(&next, "manager", "lee").await, second);
    }
}

/// In an own database: a removed range is for all tenants.
#[tokio::test]
async fn a_flag_stays_in_both_lists_when_its_turn_is_removed() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let f = Fixture::new(Some(url), 20).await;
    let (status, stored) = f.post(FLAGS, "one", flag()).await;
    assert_eq!(status, 200, "{stored}");
    let pool = f.state.pg_pool().unwrap();
    let lists = async || {
        let flags = f.list(FLAGS, "writer", "pat").await["records"].clone();
        let queue = f
            .list(&format!("{QUEUE}?kind=flag"), "manager", "lee")
            .await;
        let count = |list: &Value| list.as_array().unwrap().len();
        (count(&flags), count(&queue["items"]))
    };
    assert_eq!(lists().await, (1, 1));
    sqlx::raw_sql(
        "DELETE FROM session_turns;
         UPDATE sessions SET state = 'closed', last_turn_at = now();",
    )
    .execute(pool)
    .await
    .unwrap();
    // Gone for another reason.
    assert_eq!(lists().await, (0, 0));
    sqlx::query(
        "INSERT INTO session_range_removals (range_name, from_id, to_id, kept_days, removed_at)
         VALUES ('first', '', 't', 1, now())",
    )
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(lists().await, (1, 1));
    sqlx::query("UPDATE sessions SET state = 'expired'")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(lists().await.1, 0);
}

#[tokio::test]
async fn review_occurrences_memory() {
    review_occurrences(None).await;
}

#[tokio::test]
async fn review_occurrences_postgres() {
    if let Some(url) = review_database() {
        review_occurrences(Some(url)).await;
    }
}

fn operation(action: &str, expected_head: i64) -> Value {
    json!({"action":action,"expected_head":expected_head,"reason":MARKER})
}
async fn review_contract(url: Option<String>) {
    let f = Fixture::new(url, 30).await;
    let (_, flagged) = f.post(FLAGS, "flag", flag()).await;
    let (_, term) = f.post(TERMS, "term", proposal()).await;
    let id = format!("flag-{}", flagged["id"]);
    let item = format!("{QUEUE}/{id}");
    let proposal_path = format!("{QUEUE}/proposal-{}", term["id"]);
    for token in ["read", "writer", "other"] {
        assert_eq!(f.call(QUEUE, token, "lee", "", Value::Null).await.0, 403);
        assert_eq!(
            f.call(&item, token, "lee", "take", operation("assign", 0))
                .await
                .0,
            403
        );
    }
    for scope in munarium_access::KNOWN_SCOPES
        .iter()
        .copied()
        .filter(|s| *s != "review")
    {
        let token = f.scoped_token("lee", 2, true, "run", vec![scope.into()]);
        assert_eq!(
            f.call(QUEUE, &token, "lee", "", Value::Null).await.0,
            403,
            "{scope}"
        );
    }
    let reviewer =
        |uid: &str, level| f.scoped_token(uid, level, true, "run", vec!["review".into()]);
    let lee = reviewer("lee", 2);
    let pat = reviewer("pat", 2);
    let low = reviewer("lee", 1);
    assert_eq!(
        f.list(QUEUE, &lee, "lee").await["items"]
            .as_array()
            .unwrap()
            .len(),
        2
    );
    assert_eq!(f.call(&item, &low, "lee", "", Value::Null).await.0, 404);
    let mut decision = operation("decide", 1);
    decision["decision"] = json!("dismiss");
    for (i, path) in [&item, &proposal_path].into_iter().enumerate() {
        assert_eq!(
            f.call(
                path,
                &pat,
                "pat",
                &format!("own{i}"),
                operation("assign", 0)
            )
            .await
            .0,
            200
        );
        for token in [&pat[..], "manager"] {
            assert_eq!(
                f.call(path, token, "pat", "own-decision", decision.clone())
                    .await
                    .0,
                403
            );
        }
        assert_eq!(
            f.call(
                path,
                &pat,
                "pat",
                &format!("release{i}"),
                operation("release", 1)
            )
            .await
            .0,
            200
        );
    }
    let take = operation("assign", 2);
    let (code, taken) = f.call(&item, &lee, "lee", "take", take.clone()).await;
    assert_eq!(code, 200, "{taken}");
    assert_eq!(
        f.call(&item, &lee, "lee", "take", take.clone()).await.1,
        taken
    );
    assert_eq!(
        f.call(&item, &lee, "lee", "take", operation("assign", 3))
            .await
            .0,
        422
    );
    assert_eq!(
        f.list(
            &format!("{QUEUE}?state=assigned&assignee=lee&collection=north-id&kind=flag"),
            &lee,
            "lee"
        )
        .await["items"][0]["id"],
        id
    );
    let fixture = &f;
    let change_level = |level: i32| async move {
        let f = fixture;
        if let Some(pool) = f.state.pg_pool() {
            sqlx::query(
                "UPDATE collections SET access_level=$2 WHERE tenant_id=$1 AND id='south-id'",
            )
            .bind(&f.tenant)
            .bind(level)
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
                .collections
                .get_mut("south-id")
                .unwrap()
                .access_level = level;
        }
    };
    change_level(3).await;
    assert_eq!(f.call(&item, &lee, "lee", "take", take).await.0, 404);
    assert_eq!(f.call(&item, &lee, "lee", "", Value::Null).await.0, 404);
    decision["expected_head"] = json!(3);
    assert_eq!(
        f.call(&item, &lee, "lee", "hidden", decision.clone())
            .await
            .0,
        404
    );
    change_level(2).await;
    // A matching asserted name cannot use a JWT holder's assignment.
    assert_eq!(
        f.call(&item, "manager", "lee", "asserted", decision.clone())
            .await
            .0,
        403
    );
    let (a, b) = tokio::join!(
        f.call(&item, &lee, "lee", "one", decision.clone()),
        f.call(&item, &lee, "lee", "two", decision.clone())
    );
    assert!(matches!((a.0, b.0), (200, 409) | (409, 200)), "{a:?} {b:?}");
    let (key, winner) = if a.0 == 200 {
        ("one", &a.1)
    } else {
        ("two", &b.1)
    };
    let conflict = if a.0 == 409 { &a.1 } else { &b.1 };
    assert_eq!(conflict["expected"], 3);
    assert_eq!(conflict["actual"], 4);
    // The flag author supplied a name with a static credential.
    assert_eq!(winner["separation_checked"], false);
    assert_eq!(&f.call(&item, &lee, "lee", key, decision).await.1, winner);
    let detail = f.list(&item, "manager", "ops").await;
    assert_eq!(detail["history"].as_array().unwrap().len(), 4);
    assert_eq!(detail["history"][3]["actor"], "lee");
    assert_eq!(detail["history"][3]["reason"], MARKER);
    assert_eq!(
        f.call(&item, "manager", "ops", "again", operation("reopen", 4))
            .await
            .0,
        200
    );
    let mut withdraw = flag();
    withdraw["link"] = json!({"withdraws":flagged["id"]});
    let (during, removed) = tokio::join!(
        f.list(&item, &lee, "lee"),
        f.post(FLAGS, "withdraw", withdraw)
    );
    assert_eq!(removed.0, 200);
    match during["item"]["state"].as_str().unwrap() {
        "unassigned" => assert_eq!(during["subject"]["id"], flagged["id"]),
        "ended" => assert!(during["subject"].is_null()),
        state => panic!("unexpected state {state}"),
    }
    let ended = f.list(&item, &lee, "lee").await;
    if let Some(pool) = f.state.pg_pool() {
        let mut count = 0;
        for _ in 0..50 {
            count = sqlx::query_scalar::<_,i64>(
                "SELECT count(*) FROM interactions WHERE tenant_id=$1 AND method LIKE '%/reviews/%'"
            ).bind(&f.tenant).fetch_one(pool).await.unwrap();
            if count >= 8 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(40)).await;
        }
        assert!(count >= 8);
        let copies: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT FROM interactions WHERE tenant_id=$1 AND method LIKE '%/reviews%'
                AND (request::text LIKE $2 OR response::text LIKE $2))",
        )
        .bind(&f.tenant)
        .bind(format!("%{MARKER}%"))
        .fetch_one(pool)
        .await
        .unwrap();
        assert!(!copies);
    }
    assert_eq!(ended["item"]["ended_by"], "withdrawn");
    assert!(ended["subject"].is_null());
    assert_eq!(
        f.list(&format!("{QUEUE}?kind=flag"), &lee, "lee").await["items"],
        json!([])
    );
}
#[tokio::test]
async fn review_actions_memory() {
    review_contract(None).await;
}
#[tokio::test]
async fn review_actions_postgres() {
    if let Some(url) = review_database() {
        review_contract(Some(url)).await;
    }
}

async fn review_links(url: Option<String>) {
    use munarium_core::{
        storage::NewClaim,
        types::{ClaimStatus, GateFinding, Severity},
    };
    let f = Fixture::new(url, 20).await;
    let (_, term) = f.post(TERMS, "proposal", proposal()).await;
    let proposal_path = format!("{QUEUE}/proposal-{}", term["id"]);
    let (_, flagged) = f.post(FLAGS, "flag", flag()).await;
    let flag_path = format!("{QUEUE}/flag-{}", flagged["id"]);
    let store = f.state.store_for(&f.tenant).await.unwrap();
    let v = store.create_version(None, None).await.unwrap();
    let mut disputed = NewClaim::fact("fruit", "color", "blue");
    disputed.status = ClaimStatus::Disputed;
    let blocked = store.append_claim(&v, disputed, Some(0)).await.unwrap();
    let finding = GateFinding {
        rule_id: "gate.test".into(),
        severity: Severity::Warn,
        message: "test".into(),
        scope_path: None,
        detail: None,
    };
    store.record_findings(&v, 1, &[finding]).await.unwrap();
    let dispute_path = format!("{QUEUE}/dispute-{}", blocked.id);
    assert_eq!(
        f.list(&dispute_path, "manager", "ops").await["subject"],
        json!(blocked)
    );
    let lee = f.scoped_token("lee", 2, true, "run", vec!["review".into()]);
    let all = f.list(QUEUE, "manager", "ops").await;
    assert_eq!(all["items"].as_array().unwrap().len(), 4);
    let finding_id = all["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["kind"] == "finding")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let occurrence = f
        .list(&format!("{QUEUE}/{finding_id}"), "manager", "ops")
        .await;
    assert_eq!(occurrence["subject"]["finding"]["message"], "test");
    assert!(occurrence["subject"]["finding"].get("finding_id").is_none());
    let visible = f.list(QUEUE, &lee, "lee").await;
    assert_eq!(visible["items"].as_array().unwrap().len(), 2);
    assert!(!visible.to_string().contains(&blocked.id));
    assert!(!visible.to_string().contains(finding_id));
    for path in [&dispute_path, &format!("{QUEUE}/{finding_id}")] {
        for input in [Value::Null, operation("assign", 0)] {
            let actual = f.call(path, &lee, "lee", "hidden", input.clone()).await;
            let unknown = f
                .call("/v1/reviews/absent", &lee, "lee", "hidden", input)
                .await;
            assert_eq!(actual.0, 404);
            for field in ["type", "kind", "id", "detail"] {
                assert_eq!(actual.1[field], unknown.1[field]);
            }
        }
    }
    for (i, path) in [&dispute_path, &proposal_path, &flag_path]
        .into_iter()
        .enumerate()
    {
        assert_eq!(
            f.call(
                path,
                "manager",
                "ops",
                &format!("assign{i}"),
                operation("assign", 0)
            )
            .await
            .0,
            200
        );
    }
    let mut decision = operation("decide", 1);
    decision["decision"] = json!("confirm");
    let (code, action) = f
        .call(&flag_path, "manager", "ops", "confirmed", decision.clone())
        .await;
    assert_eq!(code, 200);
    assert_eq!(action["asserted"], true);
    assert_eq!(action["separation_checked"], false);
    assert_eq!(action["author_unknown"], false);
    decision["decision"] = json!("accept");
    decision["vocabulary_revision"] = json!(8);
    assert_eq!(
        f.call(
            &proposal_path,
            "manager",
            "ops",
            "revision",
            decision.clone()
        )
        .await
        .0,
        400
    );
    if let Some(pool) = f.state.pg_pool() {
        sqlx::query("UPDATE collection_vocabularies SET revision=8 WHERE tenant_id=$1 AND collection_id='north-id'").bind(&f.tenant).execute(pool).await.unwrap();
    } else {
        f.state
            .curation
            .memory
            .lock()
            .await
            .tenants
            .get_mut(&f.tenant)
            .unwrap()
            .collections
            .get_mut("north-id")
            .unwrap()
            .revision = 8;
    }
    assert_eq!(
        f.call(&proposal_path, "manager", "ops", "revision", decision)
            .await
            .0,
        200
    );
    let other = store.create_version(None, None).await.unwrap();
    let unrelated = store
        .append_claim(&other, NewClaim::fact("fruit", "color", "red"), Some(0))
        .await
        .unwrap();
    let foreign = f
        .state
        .store_for(&format!("{}-else", f.tenant))
        .await
        .unwrap();
    let version = foreign.create_version(None, None).await.unwrap();
    let different = foreign
        .append_claim(&version, NewClaim::fact("fruit", "color", "red"), Some(0))
        .await
        .unwrap();
    let mut resolution = operation("decide", 1);
    resolution["decision"] = json!("resolve");
    for id in [&unrelated.id[..], &different.id, "missing"] {
        resolution["superseding_claim"] = json!(id);
        assert_eq!(
            f.call(
                &dispute_path,
                "manager",
                "ops",
                "resolve",
                resolution.clone()
            )
            .await
            .0,
            400
        );
    }
    let mut correction = NewClaim::fact("fruit", "color", "red");
    correction.supersedes_id = Some(blocked.id.clone());
    let next = store.append_claim(&v, correction, Some(1)).await.unwrap();
    let ended = f.list(&dispute_path, "manager", "ops").await;
    assert_eq!(ended["item"]["ended_by"], "superseded");
    assert_eq!(ended["item"]["author_unknown"], true);
    assert_eq!(ended["item"]["separation_checked"], false);
    assert_eq!(
        f.list(&format!("{QUEUE}?kind=dispute"), "manager", "ops")
            .await["items"],
        json!([])
    );
    assert_eq!(
        f.call(
            &dispute_path,
            "manager",
            "ops",
            "late",
            operation("release", 1)
        )
        .await
        .0,
        400
    );
    resolution["superseding_claim"] = json!(next.id);
    let (status, action) = f
        .call(&dispute_path, "manager", "ops", "resolve", resolution)
        .await;
    assert_eq!(status, 200, "{action}");
    assert_eq!(action["author_unknown"], true);
    assert_eq!(action["separation_checked"], false);
    assert_eq!(
        store.get_claim(&blocked.id).await.unwrap().unwrap(),
        blocked
    );
    assert_eq!(store.head(&v).await.unwrap(), 2);
    if let Some(pool) = f.state.pg_pool() {
        sqlx::query("UPDATE sessions SET state='expired' WHERE tenant_id=$1")
            .bind(&f.tenant)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(
            f.call(&flag_path, "manager", "ops", "", Value::Null)
                .await
                .0,
            404
        );
    }
}
#[tokio::test]
async fn review_links_memory() {
    review_links(None).await;
}
#[tokio::test]
async fn review_links_postgres() {
    if let Some(url) = review_database() {
        review_links(Some(url)).await;
    }
}

#[tokio::test]
async fn review_scale_postgres() {
    let Some(url) = review_database() else {
        return;
    };
    let f = Fixture::new(Some(url), 20).await;
    sqlx::query(
        "INSERT INTO gate_findings(tenant_id,version_id,seq,rule_id,severity,message)
       SELECT $1,'version',n,'gate.test','warn','sample' FROM generate_series(1,50000) n",
    )
    .bind(&f.tenant)
    .execute(f.state.pg_pool().unwrap())
    .await
    .unwrap();
    let start = std::time::Instant::now();
    let page = f.list(QUEUE, "manager", "ops").await;
    eprintln!(
        "First review page for 50000 open findings took {:?}",
        start.elapsed()
    );
    assert_eq!(page["items"].as_array().unwrap().len(), 25);
    assert!(page["next_cursor"].is_string());
}

#[tokio::test]
async fn review_grpc_and_rest_share_the_stream() {
    let f = Fixture::new(None, 30).await;
    let (_, flagged) = f.post(FLAGS, "flag", flag()).await;
    let id = format!("flag-{}", flagged["id"]);
    let path = format!("{QUEUE}/{id}");
    let grpc = crate::grpc_api::ServerApiSvc::new(f.state.clone());
    let rpc = |key: &str, body: Value, item: Option<&str>| {
        let mut req = f.rpc(key, body);
        req.metadata_mut()
            .insert("authorization", "Bearer manager".parse().unwrap());
        req.metadata_mut()
            .insert("munarium-uid", "lee".parse().unwrap());
        if let Some(item) = item {
            req.get_mut()
                .path_parameters
                .insert("id".into(), item.into());
        }
        req
    };
    let list = grpc
        .list_reviews(rpc("", Value::Null, None))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        serde_json::from_slice::<Value>(&list.body).unwrap(),
        f.list(QUEUE, "manager", "lee").await
    );
    let take = operation("assign", 0);
    let assigned = grpc
        .change_review(rpc("take", take.clone(), Some(&id)))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        serde_json::from_slice::<Value>(&assigned.body).unwrap(),
        f.call(&path, "manager", "lee", "take", take).await.1
    );
    assert_eq!(
        grpc.change_review(rpc("second", operation("assign", 0), Some(&id)))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::Aborted
    );
    let detail = grpc
        .get_review(rpc("", Value::Null, Some(&id)))
        .await
        .unwrap()
        .into_inner();
    assert_eq!(
        serde_json::from_slice::<Value>(&detail.body).unwrap(),
        f.list(&path, "manager", "lee").await
    );
    assert_eq!(
        grpc.get_review(rpc("", Value::Null, Some("flag-999")))
            .await
            .unwrap_err()
            .code(),
        tonic::Code::NotFound
    );
}

#[tokio::test]
async fn review_requires_authentication() {
    let mut config =
        crate::providers_api::usage_tests::test_config(None, AuthMode::Disabled, false);
    config.token_secret = Some(uuid::Uuid::new_v4().simple().to_string().into_bytes());
    let state = AppState::new(config).await.unwrap();
    let f = Fixture {
        router: crate::rest::router(state.clone()),
        state,
        tenant: "tenant-default".into(),
    };
    assert_eq!(
        f.call(QUEUE, "manager", "lee", "", Value::Null).await.0,
        403
    );
    assert_eq!(
        f.call(
            "/v1/reviews/flag-1",
            "manager",
            "lee",
            "take",
            operation("assign", 0)
        )
        .await
        .0,
        403
    );
    assert_eq!(
        f.call(
            "/v1/access-tokens",
            "manager",
            "lee",
            "issue",
            json!({"uid":"lee","access_level":1,"scopes":["review"],"compartments":[]})
        )
        .await
        .0,
        403
    );
}

#[tokio::test]
async fn review_console_identity_and_limits() {
    use super::review::{apply, detail, Reviewer};
    let f = Fixture::new(None, 20).await;
    let (_, flagged) = f.post(FLAGS, "flag", flag()).await;
    let (_, term) = f.post(TERMS, "proposal", proposal()).await;
    let operator =
        |name: &str, view| Reviewer::operator(&f.tenant, name, Some("console".into()), view);
    let author = operator("pat", false);
    let other = operator("lee", false);
    let view = operator("lee", true);
    let input = |act: &str, head: i64| {
        let mut body = operation(act, head);
        if act == "decide" {
            body["decision"] = json!("dismiss");
        }
        serde_json::from_value::<super::review::ReviewChange>(body).unwrap()
    };
    for id in [
        format!("flag-{}", flagged["id"]),
        format!("proposal-{}", term["id"]),
    ] {
        let action = |who, key: &str, change| {
            let key = format!("{key}-{id}");
            let state = &f.state;
            let target = &id;
            async move { apply(state, who, target, &key, change).await }
        };
        action(&author, "a", input("assign", 0)).await.unwrap();
        assert!(matches!(
            action(&author, "d", input("decide", 1)).await,
            Err(KernelError::Forbidden(_))
        ));
        action(&author, "r", input("release", 1)).await.unwrap();
        let mut take = input("assign", 2);
        take.reason = Some("é".repeat(1025));
        assert!(matches!(
            action(&other, "t", take.clone()).await,
            Err(KernelError::InvalidInput(_))
        ));
        take.reason = Some("é".repeat(1024));
        action(&other, "t", take).await.unwrap();
        assert!(matches!(
            action(&view, "d", input("decide", 3)).await,
            Err(KernelError::Forbidden(_))
        ));
        let saved = action(&other, "d", input("decide", 3)).await.unwrap();
        // A console subject belongs to a different identity namespace.
        assert!(!saved.separation_checked && !saved.asserted);
        assert_eq!(saved.issuer.as_deref(), Some("console"));
        assert_eq!(
            detail(&f.state, &view, &id, None)
                .await
                .unwrap()
                .history
                .len(),
            4
        );
    }
}

async fn review_override(url: Option<String>) {
    use super::review::{apply, Reviewer};
    let f = Fixture::new(url, 30).await;
    let (_, record) = f.post(FLAGS, "flag", flag()).await;
    let id = format!("flag-{}", record["id"]);
    let path = format!("{QUEUE}/{id}");
    let taker = f.scoped_token("lee", 2, true, "run", vec!["review".into()]);
    let other = f.scoped_token("sam", 2, true, "run", vec!["review".into()]);
    let mut decision = operation("decide", 1);
    decision["decision"] = json!("confirm");
    assert_eq!(
        f.call(&path, &taker, "lee", "take", operation("assign", 0))
            .await
            .0,
        200
    );
    assert_eq!(
        f.call(&path, &other, "sam", "release", operation("release", 1))
            .await
            .0,
        403
    );
    assert_eq!(
        f.call(&path, "manager", "ops", "decide", decision.clone())
            .await
            .0,
        403
    );
    let (code, released) = f
        .call(&path, "manager", "ops", "release", operation("release", 1))
        .await;
    assert_eq!(code, 200, "{released}");
    assert_eq!(released["actor"], "ops");
    assert_eq!(released["asserted"], true);
    decision["expected_head"] = json!(2);
    assert_eq!(
        f.call(&path, "manager", "ops", "decide", decision).await.0,
        400
    );
    assert_eq!(
        f.call(&path, &taker, "lee", "again", operation("assign", 2))
            .await
            .0,
        200
    );
    let release = || serde_json::from_value(operation("release", 3)).unwrap();
    let console = |view| Reviewer::operator(&f.tenant, "admin", Some("console".into()), view);
    assert!(matches!(
        apply(&f.state, &console(true), &id, "view", release()).await,
        Err(KernelError::Forbidden(_))
    ));
    let saved = apply(&f.state, &console(false), &id, "console", release())
        .await
        .unwrap();
    assert_eq!(saved.actor, "admin");
    assert!(!saved.asserted);
    assert_eq!(
        f.list(&path, "manager", "ops").await["item"]["state"],
        "unassigned"
    );
}

#[tokio::test]
async fn review_override_memory() {
    review_override(None).await
}
#[tokio::test]
async fn review_override_postgres() {
    if let Some(url) = review_database() {
        review_override(Some(url)).await
    }
}

async fn review_identity(url: Option<String>) {
    let f = Fixture::new(url, 30).await;
    let author = f.token("pat", 2, true, "run");
    let reviewer = f.scoped_token("lee", 2, true, "run", vec!["review".into()]);
    for (n, token, kind) in [
        (0, "writer", "asserted"),
        (1, &author[..], "capability"),
        (2, &author[..], "capability"),
    ] {
        let (code, created) = f
            .call(TERMS, token, "pat", &format!("create{n}"), proposal())
            .await;
        assert_eq!(code, 200, "{created}");
        assert_eq!(created["author_kind"], kind);
        let id = created["id"].as_i64().unwrap();
        let path = format!("{QUEUE}/proposal-{id}");
        if n == 2 {
            if let Some(pool) = f.state.pg_pool() {
                sqlx::query("UPDATE curation_records SET record=record-'author_kind' WHERE tenant_id=$1 AND id=$2")
                    .bind(&f.tenant).bind(id).execute(pool).await.unwrap();
            } else {
                let mut mem = f.state.curation.memory.lock().await;
                let record = mem
                    .tenants
                    .get_mut(&f.tenant)
                    .unwrap()
                    .records
                    .get_mut(&id)
                    .unwrap();
                let mut old = json!(&*record);
                old.as_object_mut().unwrap().remove("author_kind");
                *record = serde_json::from_value(old).unwrap();
            }
        }
        assert_eq!(
            f.call(
                &path,
                &reviewer,
                "lee",
                &format!("take{n}"),
                operation("assign", 0)
            )
            .await
            .0,
            200
        );
        let mut decision = operation("decide", 1);
        decision["decision"] = json!("accept");
        let (code, action) = f
            .call(&path, &reviewer, "lee", &format!("decide{n}"), decision)
            .await;
        assert_eq!(code, 200, "{action}");
        assert_eq!(action["separation_checked"], n == 1);
        assert_eq!(action["actor_kind"], "capability");
        assert_eq!(action["author_kind"], if n == 2 { "unknown" } else { kind });
        let detail = f.list(&path, &reviewer, "lee").await;
        assert_eq!(detail["item"]["author"], "pat");
        assert_eq!(detail["item"]["separation_checked"], n == 1);
    }
}
#[tokio::test]
async fn review_identity_memory() {
    review_identity(None).await
}
#[tokio::test]
async fn review_identity_postgres() {
    if let Some(url) = review_database() {
        review_identity(Some(url)).await
    }
}

#[tokio::test]
#[ignore = "manual measurement with one million findings in isolated PostgreSQL"]
async fn review_million_postgres() {
    let f = Fixture::new(
        Some(std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap()),
        20,
    )
    .await;
    let pool = f.state.pg_pool().unwrap();
    sqlx::query("INSERT INTO gate_findings(tenant_id,version_id,seq,rule_id,severity,message)
                 SELECT $1,'scale-million',n,'gate.test','warn','example' FROM generate_series(1,1000000) n")
        .bind(&f.tenant).execute(pool).await.unwrap();
    sqlx::query("ANALYZE gate_findings")
        .execute(pool)
        .await
        .unwrap();
    let start = std::time::Instant::now();
    let page = f.list(QUEUE, "manager", "ops").await;
    eprintln!("million page {:?}", start.elapsed());
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), 25);
    let path = format!("{QUEUE}/{}", rows[0]["id"].as_str().unwrap());
    let start = std::time::Instant::now();
    let detail = f.list(&path, "manager", "ops").await;
    eprintln!("million detail {:?}", start.elapsed());
    assert_eq!(detail["item"], rows[0]);
    let start = std::time::Instant::now();
    assert_eq!(
        f.call(&path, "manager", "ops", "take", operation("assign", 0))
            .await
            .0,
        200
    );
    eprintln!("million assign {:?}", start.elapsed());
    let mut decision = operation("decide", 1);
    decision["decision"] = json!("acknowledge");
    let start = std::time::Instant::now();
    assert_eq!(
        f.call(&path, "manager", "ops", "decide", decision).await.0,
        200
    );
    eprintln!("million decision {:?}", start.elapsed());
}

async fn review_batches(url: Option<String>) {
    let f = Fixture::new(url, 20).await;
    let store = f.state.store_for(&f.tenant).await.unwrap();
    let v = store.create_version(None, None).await.unwrap();
    let finding = munarium_core::types::GateFinding {
        rule_id: "gate.test".into(),
        severity: munarium_core::types::Severity::Warn,
        message: "example".into(),
        detail: None,
        scope_path: None,
    };
    store
        .record_findings(&v, 0, &vec![finding; 105])
        .await
        .unwrap();
    let first = f.list("/v1/reviews?limit=100", "manager", "ops").await;
    let cursor = first["next_cursor"].as_str().unwrap();
    let mut ids = first["items"].as_array().unwrap().clone();
    assert_eq!(ids.len(), 100);
    let last = f
        .list(
            &format!("/v1/reviews?limit=100&cursor={cursor}"),
            "manager",
            "ops",
        )
        .await;
    assert!(last["next_cursor"].is_null());
    ids.extend_from_slice(last["items"].as_array().unwrap());
    assert_eq!(ids.len(), 105);
    let number = |i: &Value| {
        i["id"]
            .as_str()
            .unwrap()
            .strip_prefix("finding-")
            .unwrap()
            .parse::<i64>()
            .unwrap()
    };
    assert!(ids.windows(2).all(|w| number(&w[0]) < number(&w[1])));
    let path = format!("{QUEUE}/finding-{}", number(&ids[104]));
    let alias = format!("{QUEUE}/finding-0{}", number(&ids[104]));
    assert_eq!(
        f.call(&alias, "manager", "ops", "", Value::Null).await.0,
        404
    );
    assert_eq!(
        f.call(&path, "manager", "ops", "take", operation("assign", 0))
            .await
            .0,
        200
    );
    // The only assignment lies beyond the first hundred subjects.
    let assigned = f
        .list("/v1/reviews?assignee=ops&state=assigned", "manager", "ops")
        .await;
    assert_eq!(assigned["items"].as_array().unwrap().len(), 1);
    assert_eq!(assigned["items"][0]["id"], ids[104]["id"]);
}
#[tokio::test]
async fn review_batches_memory() {
    review_batches(None).await
}
#[tokio::test]
async fn review_batches_postgres() {
    if let Some(url) = review_database() {
        review_batches(Some(url)).await
    }
}

async fn apply_review(f: &Fixture, id: &str, actor: &str, action: &str, head: i64) {
    let mut body = operation(action, head);
    if action == "decide" {
        body["decision"] = json!("dismiss");
    }
    let (status, result) = f
        .call(
            &format!("{QUEUE}/{id}"),
            "manager",
            actor,
            &format!("{action}-{id}"),
            body,
        )
        .await;
    assert_eq!(status, 200, "{result}");
}

#[tokio::test]
#[ignore = "manual filtered-page measurement with one million open findings in isolated PostgreSQL"]
async fn review_filtered_million_postgres() {
    use std::time::{Duration, Instant};
    let f = Fixture::new(
        Some(std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap()),
        20,
    )
    .await;
    let pool = f.state.pg_pool().unwrap();
    // Place every action at the far end of the key range. Leave one million
    // open after deciding 30. Another 30 assignments have been released.
    sqlx::query("INSERT INTO gate_findings(tenant_id,version_id,seq,rule_id,severity,message)
                 SELECT $1,'scale-filtered',n,'gate.test','warn','example' FROM generate_series(1,1000030) n")
        .bind(&f.tenant).execute(pool).await.unwrap();
    let ids = sqlx::query_scalar::<_,i64>("SELECT finding_id FROM gate_findings WHERE tenant_id=$1 ORDER BY finding_id DESC LIMIT 240")
        .bind(&f.tenant).fetch_all(pool).await.unwrap();
    assert_eq!(ids.len(), 240);
    for (n, id) in ids.iter().enumerate() {
        let id = format!("finding-{id}");
        let actor = if n >= 220 { "lee" } else { "ops" };
        apply_review(&f, &id, actor, "assign", 0).await;
        if n < 60 {
            apply_review(&f, &id, actor, if n < 30 { "decide" } else { "release" }, 1).await;
        }
    }
    sqlx::query("ANALYZE gate_findings, review_actions")
        .execute(pool)
        .await
        .unwrap();
    let mut slow = Vec::new();
    for (filter, count, more) in [
        ("state=decided", 25, true),
        ("state=assigned", 25, true),
        ("state=ended", 0, false),
        ("assignee=lee", 20, false),
        ("assignee=nobody", 0, false),
    ] {
        let path = format!("{QUEUE}?{filter}");
        let start = Instant::now();
        let page =
            tokio::time::timeout(Duration::from_secs(3), f.list(&path, "manager", "ops")).await;
        let elapsed = start.elapsed();
        if elapsed >= Duration::from_millis(500) {
            slow.push(filter);
        }
        let Ok(page) = page else {
            eprintln!("filtered {filter} timed out after {elapsed:?}");
            continue;
        };
        eprintln!("filtered {filter} {elapsed:?}");
        assert_eq!(page["items"].as_array().unwrap().len(), count);
        assert_eq!(page["next_cursor"].is_string(), more);
    }
    assert!(
        slow.is_empty(),
        "pages taking at least half a second: {slow:?}"
    );
}

async fn review_filtered_mixed(url: Option<String>) {
    use munarium_core::{
        storage::NewClaim,
        types::{ClaimStatus, GateFinding, Severity},
    };
    let f = Fixture::new(url, 20).await;
    let store = f.state.store_for(&f.tenant).await.unwrap();
    let v = store.create_version(None, None).await.unwrap();
    let mut claim = NewClaim::fact("fruit", "color", "blue");
    claim.status = ClaimStatus::Disputed;
    store.append_claim(&v, claim, Some(0)).await.unwrap();
    let finding = GateFinding {
        rule_id: "gate.test".into(),
        severity: Severity::Warn,
        message: "example".into(),
        detail: None,
        scope_path: None,
    };
    store
        .record_findings(&v, 1, &vec![finding; 10])
        .await
        .unwrap();
    let mut flags = Vec::new();
    for n in 0..3 {
        let (status, row) = f.post(FLAGS, &format!("flag{n}"), flag()).await;
        assert_eq!(status, 200);
        flags.push(row["id"].clone());
        assert_eq!(f.post(TERMS, &format!("term{n}"), proposal()).await.0, 200);
    }
    // One dispute, ten findings, three flags and three proposals, in key order.
    let initial = f.list(QUEUE, "manager", "ops").await;
    let items = initial["items"].as_array().unwrap();
    assert_eq!(items.len(), 17);
    for (n, row) in items.iter().enumerate() {
        if n == 5 || n == 12 {
            continue;
        }
        let id = row["id"].as_str().unwrap();
        let actor = if n == 16 { "lee" } else { "ops" };
        apply_review(&f, id, actor, "assign", 0).await;
        if matches!(n, 1 | 2 | 14) {
            apply_review(&f, id, actor, "decide", 1).await;
        }
        if n == 2 {
            apply_review(&f, id, actor, "reopen", 2).await;
        }
        if n == 3 {
            apply_review(&f, id, actor, "release", 1).await;
        }
    }
    for (n, id) in flags.iter().take(2).enumerate() {
        let mut withdraw = flag();
        withdraw["link"] = json!({"withdraws":id});
        assert_eq!(
            f.post(FLAGS, &format!("withdraw{n}"), withdraw).await.0,
            200
        );
    }
    let token = f.scoped_token("lee", 2, true, "run", vec!["review".into()]);
    for (filter, credential, expected) in [
        (
            "state=assigned",
            "manager",
            vec![0, 4, 6, 7, 8, 9, 10, 13, 15, 16],
        ),
        ("state=decided", "manager", vec![1, 14]),
        ("state=ended", "manager", vec![11, 12]),
        (
            "assignee=ops",
            "manager",
            vec![0, 4, 6, 7, 8, 9, 10, 13, 15],
        ),
        (
            "state=all&assignee=ops",
            "manager",
            vec![0, 4, 6, 7, 8, 9, 10, 11, 13, 15],
        ),
        ("state=ended&assignee=ops", "manager", vec![11]),
        (
            "state=assigned&kind=finding",
            "manager",
            vec![4, 6, 7, 8, 9, 10],
        ),
        ("assignee=lee", "manager", vec![16]),
        ("assignee=nobody", "manager", vec![]),
        (
            "state=assigned&collection=north-id",
            "manager",
            vec![13, 15, 16],
        ),
        ("state=assigned", token.as_str(), vec![13, 15, 16]),
        ("state=decided", token.as_str(), vec![14]),
    ] {
        let mut positions = Vec::new();
        let mut suffix = String::new();
        loop {
            let page = f
                .list(
                    &format!("{QUEUE}?limit=1&{filter}{suffix}"),
                    credential,
                    "lee",
                )
                .await;
            let rows = page["items"].as_array().unwrap();
            assert!(rows.len() <= 1);
            if let Some(row) = rows.first() {
                positions.push(items.iter().position(|i| i["id"] == row["id"]).unwrap());
            }
            let Some(cursor) = page["next_cursor"].as_str() else {
                break;
            };
            assert_eq!(rows.len(), 1);
            assert!(positions.len() < expected.len());
            suffix = format!("&cursor={cursor}");
        }
        eprintln!("mixed {filter} {positions:?}");
        assert_eq!(positions, expected, "{filter}");
    }
}

#[tokio::test]
async fn review_filtered_mixed_memory() {
    review_filtered_mixed(None).await
}
#[tokio::test]
async fn review_filtered_mixed_postgres() {
    if let Some(url) = review_database() {
        review_filtered_mixed(Some(url)).await
    }
}
