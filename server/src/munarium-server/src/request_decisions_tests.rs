// SPDX-License-Identifier: Apache-2.0
//! The refusals of a search and their order, what it asks the index for, and
//! the number of commands it sends to PostgreSQL.
use crate::config::{AuthMode, StaticRole};
use crate::middleware::Uid;
use crate::state::{AppState, Principal};
use axum::{extract::State, response::IntoResponse, Extension};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use tower::ServiceExt;

const PHRASE: &str = "orchid warranty";

fn database() -> Option<String> {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").ok();
    if url.is_none() {
        eprintln!("UNAVAILABLE: isolated PostgreSQL required");
    }
    url
}

/// A state whose capability tokens are looked up, and a token for level 2.
async fn fixture(url: String) -> (Arc<AppState>, String, String) {
    let tenant = format!("decisions-{}", uuid::Uuid::new_v4().simple());
    let auth = AuthMode::Static(vec![("admin".into(), tenant.clone(), StaticRole::Mgmt)]);
    let mut config = crate::providers_api::usage_tests::test_config(Some(url), auth, false);
    config.token_secret = Some(vec![7; 32]);
    config.token_revocation_check = true;
    let state = AppState::new(config).await.unwrap();
    let (status, issued) = send(
        &state,
        "/v1/access-tokens",
        "admin",
        json!({"uid":"jo","access_level":2,"scopes":["query"]}),
    )
    .await;
    assert_eq!(status, 200, "{issued}");
    let token = issued["token"].as_str().unwrap().to_owned();
    (state, tenant, token)
}

/// Through the whole router, as a client sends it.
async fn send(state: &Arc<AppState>, path: &str, bearer: &str, body: Value) -> (u16, Value) {
    let request = axum::http::Request::post(path)
        .header("authorization", format!("Bearer {bearer}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(body.to_string()))
        .unwrap();
    let router = crate::rest::router(state.clone());
    answer(router.oneshot(request).await.unwrap()).await
}

/// The handler alone. The router looks the token up before it accepts a body
/// as well, and that look-up would hide the decision of the handler.
async fn ask(state: &Arc<AppState>, bearer: &str, body: Value) -> (u16, Value) {
    let Ok(Principal::Access(access)) = state.authenticate_principal(Some(bearer)) else {
        panic!("not a capability token");
    };
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    let response = crate::search_v12::search(
        State(state.clone()),
        headers,
        Some(Extension(Uid(access.uid))),
        crate::rest::ProblemJson(serde_json::from_value(body).unwrap()),
    )
    .await
    .into_response();
    answer(response).await
}

async fn answer(response: axum::response::Response) -> (u16, Value) {
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// A collection with one document and an active index. Returns both ids.
async fn collection(state: &AppState, tenant: &str, name: &str, level: i32) -> (String, String) {
    let retrieval = state.retrieval_for(tenant).unwrap();
    let info = retrieval
        .ensure_collection(name, "none@1", level, &[], None)
        .await
        .unwrap();
    let text = format!("{PHRASE} of {name}");
    let (source, _, _) = retrieval
        .put_source("", "text/plain", name, None, text.as_bytes())
        .await
        .unwrap();
    retrieval
        .bind_source(&info.id, &source, None)
        .await
        .unwrap();
    let index = retrieval
        .build_collection_index(&info.id, 800, 0, true)
        .await
        .unwrap();
    (info.id, index.id)
}

async fn execute(state: &AppState, sql: &str, tenant: &str) {
    let done = sqlx::query(sql)
        .bind(tenant)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
    assert!(done.rows_affected() > 0, "{sql}");
}

fn refusal((status, body): &(u16, Value)) -> (u16, &str, &str) {
    let slug = body["type"].as_str().unwrap_or_default();
    let detail = body["detail"].as_str().unwrap_or_default();
    (*status, slug.rsplit('/').next().unwrap(), detail)
}

#[tokio::test]
async fn a_search_keeps_its_refusals_and_their_order() {
    let Some(url) = database() else { return };
    let (state, tenant, token) = fixture(url).await;
    let (open, _) = collection(&state, &tenant, "open", 1).await;
    collection(&state, &tenant, "above", 3).await;
    let (held, _) = collection(&state, &tenant, "held", 1).await;
    // A reference that is an id and a name at once means the id.
    let (shadowed, _) = collection(&state, &tenant, "shadowed", 3).await;
    collection(&state, &tenant, &shadowed, 1).await;
    execute(
        &state,
        "INSERT INTO source_retention(tenant_id,source_id,path,denied)
         SELECT tenant_id,source_id,filename,true FROM sources
          WHERE tenant_id=$1 AND filename IN ('held','above')",
        &tenant,
    )
    .await;

    for name in ["open", &open] {
        let found = ask(&state, &token, json!({"collection":name,"query":PHRASE})).await;
        assert_eq!(found.0, 200, "{}", found.1);
        assert_eq!(found.1["hits"].as_array().unwrap().len(), 1);
    }
    let no_collection = |name: &str| (404, "not-found", format!("not found: collection {name}"));
    let no_index = |id: &str| (404, "not-found", format!("not found: index {id}"));
    let withheld = || {
        (
            410,
            "source-denied",
            "source content is unavailable under the tenant retention policy".to_owned(),
        )
    };
    let empty = (
        400,
        "invalid-input",
        "invalid input: query must be nonempty".to_owned(),
    );
    for (body, expected) in [
        // One reason.
        (json!({"collection":"none"}), no_collection("none")),
        (json!({"collection":"above"}), no_collection("above")),
        (json!({"collection":shadowed}), no_collection(&shadowed)),
        (json!({"collection":"held"}), withheld()),
        (
            json!({"collection":"open","index_version":"none"}),
            no_index(&open),
        ),
        (
            json!({"collection":"open","vocabulary_collection":"above"}),
            no_collection("above"),
        ),
        (
            json!({"collection":"open","vocabulary_collection":"held"}),
            withheld(),
        ),
        // Two reasons. The first one answers.
        (json!({"collection":"above","query":" "}), empty.clone()),
        (
            json!({"collection":"above","vocabulary_collection":"none"}),
            no_collection("above"),
        ),
        (
            json!({"collection":"above","index_version":"none"}),
            no_collection("above"),
        ),
        (
            json!({"collection":held,"index_version":"none"}),
            withheld(),
        ),
    ] {
        let mut request = json!({"query":PHRASE});
        request
            .as_object_mut()
            .unwrap()
            .extend(body.as_object().unwrap().clone());
        let refused = ask(&state, &token, request).await;
        let (status, slug, detail) = refusal(&refused);
        assert_eq!((status, slug, detail.to_owned()), expected, "{body}");
    }

    execute(
        &state,
        "UPDATE access_tokens SET revoked_at=now() WHERE tenant_id=$1",
        &tenant,
    )
    .await;
    for body in [
        json!({"collection":"open","query":PHRASE}),
        json!({"collection":"above","query":PHRASE}),
        json!({"collection":"open","query":" "}),
        json!({"collection":"a\u{0}b","query":PHRASE}),
    ] {
        let refused = ask(&state, &token, body).await;
        assert_eq!(
            refusal(&refused),
            (401, "token-revoked", "the access token has been revoked"),
        );
    }
}

#[tokio::test]
async fn a_supplied_or_restored_version_asks_for_the_exact_comparison() {
    let Some(url) = database() else { return };
    let (state, tenant, _) = fixture(url).await;
    let (id, index) = collection(&state, &tenant, "open", 1).await;
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let exact = |pin: Option<String>| {
        let (retrieval, id, index) = (retrieval.clone(), id.clone(), index.clone());
        async move {
            let question = munarium_retrieval::decisions::SearchQuestion {
                token: None,
                references: &[id.as_str()],
                pin: pin.as_deref(),
            };
            let read = retrieval.search_decisions(question).await.unwrap();
            let (version, _, exact) = read.collections[0][0].index.resolve().unwrap();
            assert_eq!(version, index);
            exact
        }
    };
    assert!(!exact(None).await);
    assert!(exact(Some(index.clone())).await);
    for (state_name, prior, expected) in [
        ("rolled_back", "another", false),
        ("enrolled", index.as_str(), false),
        ("rolled_back", index.as_str(), true),
    ] {
        sqlx::query(
            "INSERT INTO collection_inference_bindings
                 (tenant_id,collection_id,revision,state,provider_config,timeout_ms,prior_index_id,updated_by)
             VALUES ($1,$2,1,$3,'none',1000,$4,'test')
             ON CONFLICT (tenant_id,collection_id)
             DO UPDATE SET state=EXCLUDED.state, prior_index_id=EXCLUDED.prior_index_id",
        )
        .bind(&tenant)
        .bind(&id)
        .bind(state_name)
        .bind(prior)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
        assert_eq!(exact(None).await, expected, "{state_name} {prior}");
    }
}

#[tokio::test]
async fn the_record_of_an_application_decides_its_token() {
    if database().is_none() {
        return;
    }
    let tenant = format!("decisions-{}", uuid::Uuid::new_v4().simple());
    let (state, token) = crate::application_tests::query_application(&tenant).await;
    collection(&state, &tenant, "open", 1).await;
    let request = json!({"collection":"open","query":PHRASE});
    let found = ask(&state, &token, request.clone()).await;
    assert_eq!(found.0, 200, "{}", found.1);
    execute(
        &state,
        "UPDATE application_registrations SET state='suspended' WHERE tenant_id=$1",
        &tenant,
    )
    .await;
    let refused = ask(&state, &token, request).await;
    assert_eq!(
        refusal(&refused),
        (
            401,
            "application-suspended",
            "the application registration is suspended"
        ),
    );
}

/// Passes one client connection on and counts the commands in it: every simple
/// query and every execution of a prepared one, transaction control included.
async fn count_commands(client: tokio::net::TcpStream, host: String, commands: Arc<AtomicUsize>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let server = tokio::net::TcpStream::connect(host).await.unwrap();
    let (mut from_client, mut to_client) = client.into_split();
    let (mut from_server, mut to_server) = server.into_split();
    tokio::spawn(async move { tokio::io::copy(&mut from_server, &mut to_client).await });
    // The first message has no type byte.
    let mut started = false;
    loop {
        let mut head = Vec::new();
        if started {
            let Ok(kind) = from_client.read_u8().await else {
                return;
            };
            if matches!(kind, b'Q' | b'E') {
                commands.fetch_add(1, Ordering::SeqCst);
            }
            head.push(kind);
        }
        let Ok(length) = from_client.read_u32().await else {
            return;
        };
        head.extend(length.to_be_bytes());
        let mut body = vec![0; length as usize - 4];
        if from_client.read_exact(&mut body).await.is_err() {
            return;
        }
        head.extend(body);
        if to_server.write_all(&head).await.is_err() {
            return;
        }
        started = true;
    }
}

#[tokio::test]
async fn a_search_of_one_collection_sends_few_commands() {
    let Some(url) = database() else { return };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut counted = reqwest::Url::parse(&url).unwrap();
    let host = format!(
        "{}:{}",
        counted.host_str().unwrap(),
        counted.port().unwrap_or(5432)
    );
    counted.set_host(Some("127.0.0.1")).unwrap();
    counted.set_port(Some(address.port())).unwrap();
    counted.query_pairs_mut().append_pair("sslmode", "disable");
    let commands = Arc::new(AtomicUsize::new(0));
    let total = commands.clone();
    tokio::spawn(async move {
        while let Ok((client, _)) = listener.accept().await {
            tokio::spawn(count_commands(client, host.clone(), total.clone()));
        }
    });
    let (state, tenant, token) = fixture(counted.into()).await;
    collection(&state, &tenant, "open", 1).await;
    // The audit record of a request may be written after its answer.
    let settled = || async {
        let mut last = usize::MAX;
        while last != commands.load(Ordering::SeqCst) {
            last = commands.load(Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        last
    };
    for (path, request) in [
        ("/v1.2/search", json!({"collection":"open","query":PHRASE})),
        (
            "/v1/search",
            json!({"filter":{"collections":["open"]},"query":PHRASE}),
        ),
    ] {
        // A new connection asks for the vector type and for each plan once.
        for _ in 0..12 {
            assert_eq!(send(&state, path, &token, request.clone()).await.0, 200);
        }
        let mut fewest = usize::MAX;
        for _ in 0..4 {
            let before = settled().await;
            assert_eq!(send(&state, path, &token, request.clone()).await.0, 200);
            fewest = fewest.min(settled().await - before);
        }
        println!("{path}: {fewest} commands");
        // Two of them are the audit records of admission and of the answer.
        assert!(fewest <= 12, "{path} sends {fewest} commands");
    }
}
