// SPDX-License-Identifier: Apache-2.0
use crate::{
    config::{AuthMode, SourceStoreConfig, StaticRole},
    state::AppState,
};
use axum::{
    body::{to_bytes, Body},
    http::Request,
    Json,
};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tower::ServiceExt;

const LIST: &str = "/v1/certified-answers";
const QUERY: &str = "/v1.2/query";
const TEXT: &str = "A supervisor approves purchase orders.";
const QUESTION: &str = "Who approves purchase orders?";
// SERIALIZABLE capture reads a tenant's population. Even a different tenant's
// write can conflict on the same page. Keep these tests off the library's
// database, and serialize fixtures here without serializing their requests.
// Only live tests own the scratch database. The last one drops its guard.
struct TestDatabase {
    url: String,
    _guard: Box<dyn Send + Sync>,
}

async fn test_database() -> Option<Arc<TestDatabase>> {
    use std::sync::Weak;
    static DATABASE: tokio::sync::Mutex<Weak<TestDatabase>> =
        tokio::sync::Mutex::const_new(Weak::new());
    let mut slot = DATABASE.lock().await;
    if let Some(db) = slot.upgrade() {
        return Some(db);
    }
    let (guard, url) = crate::quota_tests::isolated_database().await?;
    let db = Arc::new(TestDatabase {
        url,
        _guard: Box::new(guard),
    });
    *slot = Arc::downgrade(&db);
    Some(db)
}

macro_rules! database {
    ($url:ident) => {
        let Some(db) = test_database().await else {
            return;
        };
        let $url = db.url.clone();
    };
}

static FIXTURE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
struct Fixture {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    state: Arc<AppState>,
    router: axum::Router,
    tenant: String,
    collection: String,
    source: String,
    calls: Arc<AtomicUsize>,
    model_reply: Arc<tokio::sync::RwLock<()>>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort()
    }
}
impl Fixture {
    async fn new(url: String) -> Self {
        Self::configured(url, false).await
    }
    async fn configured(url: String, applications: bool) -> Self {
        Self::with_capacity(url, applications, None).await
    }
    async fn with_capacity(url: String, applications: bool, limit: Option<usize>) -> Self {
        let guard = FIXTURE.lock().await;
        let tenant = format!("certified-{}", uuid::Uuid::new_v4());
        // Identify connections from this fixture even on a shared test server.
        let mut url = reqwest::Url::parse(&url).unwrap();
        url.query_pairs_mut()
            .append_pair("application_name", &tenant);
        let mut config = crate::providers_api::usage_tests::test_config(
            Some(url.into()),
            AuthMode::Static(vec![
                ("owner".into(), tenant.clone(), StaticRole::Rw),
                ("reviewer".into(), tenant.clone(), StaticRole::Mgmt),
                ("reader".into(), tenant.clone(), StaticRole::Ro),
                (
                    "outside".into(),
                    format!("{tenant}-other"),
                    StaticRole::Mgmt,
                ),
            ]),
            false,
        );
        config.source_store = SourceStoreConfig::Pg;
        config.token_secret = Some(uuid::Uuid::new_v4().simple().to_string().into_bytes());
        if applications {
            use base64::Engine;
            let key =
                ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new())
                    .unwrap();
            config.token_keys=munarium_access::CapabilityKeys::parse(&json!({"signing":{"kid":"current","key":base64::engine::general_purpose::STANDARD.encode(key.as_ref())}}).to_string()).unwrap();
        }
        let mut state = AppState::new(config).await.unwrap();
        if let Some(limit) = limit {
            Arc::get_mut(&mut state)
                .unwrap()
                .curation
                .certified_max_records = limit;
        }
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let model_reply = Arc::new(tokio::sync::RwLock::new(()));
        let replies = model_reply.clone();
        let service=axum::Router::new().route("/api/chat",axum::routing::post(move |Json(body):Json<Value>|{
            seen.fetch_add(1,Ordering::SeqCst);
            let replies = replies.clone();
            async move {
                let _reply = replies.read().await;
                let reply=if body.get("format").is_some() {
                    json!({"status":"supported","answer":TEXT,"citations":[{"id":"p1","quote":TEXT}]}).to_string()
                }else{TEXT.to_string()};
                Json(json!({"model":body["model"],"done":true,"done_reason":"stop","message":{"role":"assistant","content":reply},"prompt_eval_count":10,"eval_count":5}))
            }
        }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, service).await.unwrap() });
        state.providers.apply(&state,&tenant,&format!("apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: fixture}}\nspec:\n  provider: ollama\n  endpoint: {endpoint}\n  models:\n    complete: [fixture-model]\n    fast: fixture-model\n")).await.unwrap();
        let retrieval = state.retrieval_for(&tenant).unwrap();
        let collection = retrieval
            .ensure_collection("manuals", "text@1", 1, &[], None)
            .await
            .unwrap()
            .id;
        let (source, _, _) = retrieval
            .put_source(
                "",
                "text/plain",
                "manuals/purchase.txt",
                None,
                TEXT.as_bytes(),
            )
            .await
            .unwrap();
        retrieval
            .bind_source(&collection, &source, None)
            .await
            .unwrap();
        retrieval
            .build_collection_index(&collection, 500, 1, true)
            .await
            .unwrap();
        let yaml = r#"
apiVersion: munarium.ioka.io/v1
kind: Runbook
metadata: { name: buy, version: 1 }
spec:
  collections: [{ name: manuals, shape: text@1 }]
  models:
    tasks:
      completion: { provider: fixture, tier: fast }
  completion: { promptTemplate: "{query}\n{context}", maxTokens: 64 }
  steps: [{ buildIndex: {} }]
"#;
        sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) VALUES($1,'buy@1',$2)")
            .bind(&tenant)
            .bind(yaml)
            .execute(state.pg_pool().unwrap())
            .await
            .unwrap();
        let f = Self {
            _guard: guard,
            router: crate::rest::router(state.clone()),
            state,
            tenant,
            collection,
            source,
            calls,
            model_reply,
            task,
        };
        let path = "/v1.2/vocabulary-settings";
        let mut defaults = f.call("GET", path, "owner", "pat", Value::Null, 200).await;
        defaults["provider"] = json!("fixture");
        f.call("PUT", path, "owner", "pat", defaults, 200).await;
        f
    }
    async fn call(
        &self,
        method: &str,
        path: &str,
        token: &str,
        uid: &str,
        body: Value,
        expected: u16,
    ) -> Value {
        let req = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("x-munarium-uid", uid)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(req).await.unwrap();
        let status = response.status().as_u16();
        let bytes = to_bytes(response.into_body(), 4_000_000).await.unwrap();
        let value: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
        assert_eq!(status, expected, "{method} {path} {value}");
        value
    }
    async fn ordinary_bytes(&self) -> Vec<u8> {
        let body = json!({"question":QUESTION,"collections":["manuals"]});
        let req = Request::builder()
            .method("POST")
            .uri(QUERY)
            .header("authorization", "Bearer reader")
            .header("x-munarium-uid", "pat")
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let response = self.router.clone().oneshot(req).await.unwrap();
        assert_eq!(response.status(), 200);
        to_bytes(response.into_body(), 4_000_000)
            .await
            .unwrap()
            .to_vec()
    }
    fn count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
    async fn query(&self, question: &str) -> Value {
        self.call(
            "POST",
            QUERY,
            "reader",
            "pat",
            json!({"question":question,"collections":["manuals"]}),
            200,
        )
        .await
    }
    async fn enable(&self) {
        self.call(
            "PUT",
            &format!("/v1.2/collections/{}/certified-answers", self.collection),
            "owner",
            "author",
            json!({"enabled":true}),
            200,
        )
        .await;
    }
    async fn list(&self) -> Value {
        self.call("GET", LIST, "reviewer", "lee", Value::Null, 200)
            .await
    }
    async fn certify(&self, id: &Value, uid: &str, status: u16) -> Value {
        self.call(
            "POST",
            LIST,
            "reviewer",
            uid,
            json!({"id":id,"reason":"Compared with manual."}),
            status,
        )
        .await
    }
}

#[tokio::test]
async fn certified_query_lifecycle() {
    database!(url);
    let f = Fixture::new(url).await;
    let raw = f.ordinary_bytes().await;
    assert_eq!(raw, f.ordinary_bytes().await);
    let base: Value = serde_json::from_slice(&raw).unwrap();
    eprintln!(
        "Two ordinary responses are byte-identical ({} bytes)",
        raw.len()
    );
    assert_eq!(base["content"]["answer"], TEXT);
    assert_eq!(f.count(), 2);
    assert!(base.get("certification").is_none());
    assert_eq!(f.list().await["items"], json!([]));
    f.enable().await;
    assert_eq!(raw, f.ordinary_bytes().await);
    let list = f.list().await;
    let id = &list["items"][0]["id"];
    assert!(id.is_i64(), "{list}");
    f.certify(id, "pat", 403).await;
    let (a, b) = tokio::join!(f.certify_status(id, "lee"), f.certify_status(id, "em"));
    assert!(matches!((a, b), (200, 409) | (409, 200)), "{a} and {b}");
    let hit = f.query("  WHO  approves purchase orders. ").await;
    assert_eq!(hit["certification"]["id"], *id);
    assert!(hit["certification"]["reviewed_at"].is_string());
    assert_eq!(hit["content"], base["content"]);
    assert_eq!(hit["input_tokens"], 0);
    assert_eq!(hit["output_tokens"], 0);
    assert_eq!(f.count(), 3);
    let declined = f
        .call(
            "POST",
            QUERY,
            "reader",
            "pat",
            json!({"question":QUESTION,"collections":["manuals"],"decline_certified":true}),
            200,
        )
        .await;
    assert_eq!(base, declined);
    assert_eq!(f.count(), 4);
    let changed = f.query("Who approves 2 purchase orders?").await;
    assert!(changed.get("certification").is_none());
    assert_eq!(f.count(), 5);
    sqlx::query(
        "UPDATE sources SET content_hash='replacement' WHERE tenant_id=$1 AND source_id=$2",
    )
    .bind(&f.tenant)
    .bind(&f.source)
    .execute(f.state.pg_pool().unwrap())
    .await
    .unwrap();
    let miss = f.query(QUESTION).await;
    assert!(miss.get("certification").is_none());
    assert_eq!(f.count(), 6);
    let queue = f
        .call(
            "GET",
            "/v1/reviews?kind=certification",
            "reviewer",
            "lee",
            Value::Null,
            200,
        )
        .await;
    assert_eq!(queue["items"].as_array().unwrap().len(), 1);
    let item = format!("certification-{id}");
    assert_eq!(queue["items"][0]["id"], item);
    let reviewer = f.token("mira", 1, false, true).await;
    let detail = f
        .call(
            "GET",
            &format!("/v1/reviews/{item}"),
            &reviewer,
            "mira",
            Value::Null,
            200,
        )
        .await;
    assert_eq!(detail["subject"], json!({"id":id}));
    assert!(!detail.to_string().contains(TEXT));
}
impl Fixture {
    async fn certify_status(&self, id: &Value, uid: &str) -> u16 {
        let body = json!({"id":id,"reason":"Reviewed."});
        let req = Request::builder()
            .method("POST")
            .uri(LIST)
            .header("authorization", "Bearer reviewer")
            .header("x-munarium-uid", uid)
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        self.router
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
            .as_u16()
    }
}

impl Fixture {
    async fn session(&self, user: &str) -> String {
        let access = munarium_access::AccessCtx::unrestricted(user, &self.tenant);
        crate::sessions_api::op_create_session(&self.state, &access, "buy")
            .await
            .unwrap()
            .session_id
    }
    async fn turn(&self, id: &str, user: &str, question: &str) -> Value {
        self.call(
            "POST",
            &format!("/v1/sessions/{id}/turns"),
            "reader",
            user,
            json!({"query":question,"complete":true}),
            200,
        )
        .await
    }
}
#[tokio::test]
async fn certified_first_turn_and_withdrawal() {
    database!(url);
    let f = Fixture::new(url).await;
    f.enable().await;
    let original = f.session("pat").await;
    let first = f.turn(&original, "pat", QUESTION).await;
    assert_eq!(first["completion"]["text"], TEXT);
    assert!(first["completion"].get("certification").is_none());
    let list = f.list().await;
    let id = &list["items"][0]["id"];
    assert!(id.is_i64(), "{list}");
    f.certify(id, "lee", 200).await;
    let later = f.turn(&original, "pat", QUESTION).await;
    assert_eq!(later["ordinal"], 2);
    assert!(later["completion"].get("certification").is_none());
    let next = f.session("other").await;
    let hit = f
        .turn(&next, "other", "WHO approves purchase orders.")
        .await;
    assert_eq!(hit["completion"]["text"], TEXT);
    assert_eq!(hit["completion"]["certification"]["id"], *id);
    assert_eq!(hit["completion"]["input_tokens"], 0);
    assert_eq!(hit["completion"]["output_tokens"], 0);
    assert_eq!(f.count(), 2);
    let history = f
        .call(
            "GET",
            &format!("/v1/sessions/{next}"),
            "reader",
            "other",
            Value::Null,
            200,
        )
        .await;
    assert_eq!(
        history["turns"][0]["completion"]["certification"],
        hit["completion"]["certification"]
    );
    let path = format!("{LIST}/{id}");
    f.call("GET", &path, "outside", "lee", Value::Null, 404)
        .await;
    f.call(
        "POST",
        &format!("{path}/withdraw"),
        "reader",
        "lee",
        json!({"reason":"Recheck"}),
        403,
    )
    .await;
    f.call(
        "POST",
        &format!("{path}/withdraw"),
        "reviewer",
        "lee",
        json!({"reason":"Recheck"}),
        200,
    )
    .await;
    let withdrawn = f
        .call("GET", &path, "reviewer", "lee", Value::Null, 200)
        .await;
    assert_eq!(withdrawn["state"], "withdrawn");
    let ordinary = f.turn(&f.session("pat").await, "pat", QUESTION).await;
    assert!(ordinary["completion"].get("certification").is_none());
    assert_eq!(f.count(), 3);
}

#[path = "certified_cases.rs"]
mod cases;
#[path = "certified_limit_tests.rs"]
mod limits;
