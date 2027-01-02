// SPDX-License-Identifier: Apache-2.0
//! The refusals of a search and of a session turn and their order, what a
//! search asks the index for, and the number of commands each sends to
//! PostgreSQL.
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
    config.source_store = crate::config::SourceStoreConfig::Pg;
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

async fn fetch(state: &Arc<AppState>, path: &str, bearer: &str) -> (u16, Value) {
    let request = axum::http::Request::get(path)
        .header("authorization", format!("Bearer {bearer}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let router = crate::rest::router(state.clone());
    answer(router.oneshot(request).await.unwrap()).await
}

/// The caller's identity for a handler that runs alone. The router looks the
/// token up before it accepts a body as well, and that look-up would hide the
/// decision of the handler.
fn caller(state: &AppState, bearer: &str) -> (axum::http::HeaderMap, Option<Extension<Uid>>) {
    let Ok(Principal::Access(access)) = state.authenticate_principal(Some(bearer)) else {
        panic!("not a capability token");
    };
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    (headers, Some(Extension(Uid(access.uid))))
}

async fn ask(state: &Arc<AppState>, bearer: &str, body: Value) -> (u16, Value) {
    let (headers, uid) = caller(state, bearer);
    let response = crate::search_v12::search(
        State(state.clone()),
        headers,
        uid,
        crate::rest::ProblemJson(serde_json::from_value(body).unwrap()),
    )
    .await
    .into_response();
    answer(response).await
}

async fn turn(state: &Arc<AppState>, bearer: &str, session: &str, query: &str) -> (u16, Value) {
    let (headers, uid) = caller(state, bearer);
    let response = crate::sessions_api::turn(
        State(state.clone()),
        axum::extract::Path(session.to_owned()),
        headers,
        uid,
        crate::rest::ProblemJson(serde_json::from_value(json!({"query":query})).unwrap()),
    )
    .await
    .into_response();
    answer(response).await
}

/// Store a runbook over these collections and open a session of it.
async fn session(
    state: &Arc<AppState>,
    tenant: &str,
    bearer: &str,
    name: &str,
    collections: &[&str],
) -> String {
    let collections: Vec<Value> = collections
        .iter()
        .map(|name| json!({"name":name,"shape":"none@1"}))
        .collect();
    let book = json!({"apiVersion":"munarium.ioka.io/v1","kind":"Runbook",
        "metadata":{"name":name,"version":1},
        "spec":{"collections":collections,"steps":[{"buildIndex":{}}]}});
    sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) VALUES($1,$2,$3)")
        .bind(tenant)
        .bind(format!("{name}@1"))
        .bind(book.to_string())
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
    let path = format!("/v1/runbooks/{name}/sessions");
    let (status, opened) = send(state, &path, bearer, json!({})).await;
    assert_eq!(status, 200, "{opened}");
    opened["session_id"].as_str().unwrap().to_owned()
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
async fn a_turn_keeps_its_refusals_and_their_order() {
    let Some(url) = database() else { return };
    let (state, tenant, token) = fixture(url).await;
    for (name, level) in [("open", 1), ("second", 2), ("held", 1), ("raised", 1)] {
        collection(&state, &tenant, name, level).await;
    }
    let plain = session(
        &state,
        &tenant,
        &token,
        "plain",
        &["second", "open", "none"],
    )
    .await;
    let closed = session(&state, &tenant, &token, "closed", &["open"]).await;
    let removed = session(&state, &tenant, &token, "removed", &["held"]).await;
    let held = session(&state, &tenant, &token, "held", &["open", "held"]).await;
    let raised = session(&state, &tenant, &token, "raised", &["raised"]).await;
    let other = session(&state, &tenant, &token, "other", &["open"]).await;
    let earlier = session(&state, &tenant, &token, "earlier", &["open"]).await;

    let answered = turn(&state, &token, &plain, PHRASE).await;
    assert_eq!(answered.0, 200, "{}", answered.1);
    assert_eq!(
        answered.1["collections_searched"],
        json!(["second", "open"])
    );
    assert_eq!(answered.1["hits"].as_array().unwrap().len(), 2);
    for sql in [
        "INSERT INTO source_retention(tenant_id,source_id,path,denied)
         SELECT tenant_id,source_id,filename,true FROM sources
          WHERE tenant_id=$1 AND filename IN ('held','raised')",
        "UPDATE collections SET access_level=3 WHERE tenant_id=$1 AND name='raised'",
        "UPDATE runbooks SET status='removed' WHERE tenant_id=$1
            AND runbook_ref IN ('removed@1','closed@1')",
        "UPDATE sessions SET state='closed' WHERE tenant_id=$1 AND runbook_ref='closed@1'",
        "UPDATE sessions SET uid='kim' WHERE tenant_id=$1 AND runbook_ref='other@1'",
        "INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope)
         SELECT s.tenant_id,s.id,1,'jo','q','{}',jsonb_build_array(jsonb_build_object('source_id',r.source_id)),'[]'
           FROM sessions s JOIN source_retention r USING (tenant_id)
          WHERE s.tenant_id=$1 AND s.runbook_ref='earlier@1' AND r.path='held'",
    ] {
        execute(&state, sql, &tenant).await;
    }
    let withheld = (410, "source-denied");
    for (reference, query, expected) in [
        ("none", PHRASE, (404, "not-found")),
        (&other, PHRASE, (403, "forbidden")),
        // Closed, and its runbook is removed.
        (&closed, PHRASE, (409, "session-not-open")),
        // Nothing was asked, and the runbook is removed.
        (&removed, " ", (400, "invalid-input")),
        // Removed, and its collection is withheld.
        (&removed, PHRASE, (410, "runbook-removed")),
        (&held, PHRASE, withheld),
        (&earlier, PHRASE, withheld),
        // Nothing is refused here. The collection is above the session's
        // level, so that it is withheld does not matter.
        (&raised, PHRASE, (200, "")),
    ] {
        let refused = turn(&state, &token, reference, query).await;
        let (status, slug, _) = refusal(&refused);
        assert_eq!((status, slug), expected, "{}", refused.1);
    }

    execute(
        &state,
        "UPDATE access_tokens SET revoked_at=now() WHERE tenant_id=$1",
        &tenant,
    )
    .await;
    for reference in ["none", "a\u{0}b", &plain, &closed] {
        let refused = turn(&state, &token, reference, PHRASE).await;
        assert_eq!(refusal(&refused).1, "token-revoked");
    }
}

/// A retention decision made while a model expands the question applies to the
/// search that follows.
#[tokio::test]
async fn a_turn_reads_its_decisions_again_after_a_model() {
    let Some(url) = database() else { return };
    let (state, tenant, token) = fixture(url).await;
    collection(&state, &tenant, "open", 1).await;
    let session = session(&state, &tenant, &token, "expanded", &["open"]).await;
    let pool = state.pg_pool().unwrap().clone();
    let owner = tenant.clone();
    let model = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(move || async move {
            sqlx::query(
                "INSERT INTO source_retention(tenant_id,source_id,path,denied)
                 SELECT tenant_id,source_id,filename,true FROM sources WHERE tenant_id=$1",
            )
            .bind(owner)
            .execute(&pool)
            .await
            .unwrap();
            axum::Json(json!({"model":"m","done":true,"done_reason":"stop",
                "message":{"role":"assistant","content":"[\"journey\"]"},
                "prompt_eval_count":1,"eval_count":1}))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let served = tokio::spawn(async move { axum::serve(listener, model).await.unwrap() });
    let provider = format!(
        "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: local}}\nspec: {{provider: ollama, endpoint: '{endpoint}', models: {{complete: [m], fast: m, capable: m}}}}\n"
    );
    state.providers.apply(&tenant, &provider).await.unwrap();
    execute(
        &state,
        "UPDATE runbooks SET yaml=jsonb_set(jsonb_set(yaml::jsonb,
            '{spec,retrieval}','{\"modelQueryExpansion\":{\"maxTerms\":4,\"maxTokens\":64,\"required\":true}}'),
            '{spec,models}','{\"tasks\":{\"query_expansion\":{\"provider\":\"local\",\"tier\":\"fast\"}}}')::text
          WHERE tenant_id=$1",
        &tenant,
    )
    .await;
    let refused = turn(&state, &token, &session, PHRASE).await;
    served.abort();
    assert_eq!(refusal(&refused).1, "source-denied", "{}", refused.1);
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

/// A token passes only on a row of the statement that decided it.
#[tokio::test]
async fn a_statement_without_a_row_lets_no_token_pass() {
    let Some(url) = database() else { return };
    let (state, tenant, _) = fixture(url).await;
    let question = |token| munarium_retrieval::decisions::SearchQuestion {
        token,
        references: &[],
        pin: None,
    };
    let retrieval = state.retrieval_for(&tenant).unwrap();
    assert!(retrieval
        .search_decisions(question(Some("any")))
        .await
        .is_err());
    let none = retrieval.search_decisions(question(None)).await.unwrap();
    assert!(none.collections.is_empty());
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
    client.set_nodelay(true).unwrap();
    server.set_nodelay(true).unwrap();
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

/// The address of a database whose commands are counted.
pub(crate) async fn counted(url: &str) -> (String, Arc<AtomicUsize>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let mut counted = reqwest::Url::parse(url).unwrap();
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
    (counted.into(), commands)
}

#[tokio::test]
async fn a_search_and_a_turn_send_few_commands() {
    let Some(url) = database() else { return };
    let (url, commands) = counted(&url).await;
    let (state, tenant, token) = fixture(url).await;
    collection(&state, &tenant, "open", 1).await;
    collection(&state, &tenant, "second", 1).await;
    let session = session(&state, &tenant, &token, "plain", &["open", "second"]).await;
    // The audit record of a request may be written after its answer.
    let settled = || async {
        let mut last = usize::MAX;
        while last != commands.load(Ordering::SeqCst) {
            last = commands.load(Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        }
        last
    };
    // Two of the commands of each request are the audit records of admission
    // and of the answer.
    let mut over = Vec::new();
    for (path, request, most) in [
        (
            "/v1.2/search".to_owned(),
            json!({"collection":"open","query":PHRASE}),
            12,
        ),
        (
            "/v1/search".to_owned(),
            json!({"filter":{"collections":["open"]},"query":PHRASE}),
            12,
        ),
        // Two collections, each with eight commands for its data.
        (
            format!("/v1/sessions/{session}/turns"),
            json!({"query":PHRASE}),
            24,
        ),
    ] {
        // A new connection asks for the vector type and for each plan once.
        for _ in 0..12 {
            assert_eq!(send(&state, &path, &token, request.clone()).await.0, 200);
        }
        let mut fewest = usize::MAX;
        for _ in 0..4 {
            let before = settled().await;
            assert_eq!(send(&state, &path, &token, request.clone()).await.0, 200);
            fewest = fewest.min(settled().await - before);
        }
        println!("{path}: {fewest} commands");
        if fewest > most {
            over.push((path, fewest, most));
        }
    }
    let store = state.store_for(&tenant).await.unwrap();
    let version = store.create_version(None, None).await.unwrap();
    for value in ["Oslo", "Rome"] {
        let claim = munarium_core::storage::NewClaim::fact("hero", "home", value);
        store.append_claim(&version, claim, None).await.unwrap();
    }
    for (path, most) in [
        (format!("/v1/versions/{version}/head"), 3),
        (format!("/v1/versions/{version}/facts?limit=1"), 4),
        (format!("/v1/versions/{version}/facts?as_of_seq=1"), 4),
        (format!("/v1/versions/{version}/context"), 10),
        (format!("/v1/versions/{version}/context?as_of_seq=1"), 9),
        ("/v1/collections".to_owned(), 3),
        ("/v1/collections/open".to_owned(), 3),
        ("/v1/runbooks".to_owned(), 4),
    ] {
        let mut fewest = usize::MAX;
        for _ in 0..4 {
            let before = settled().await;
            let read = fetch(&state, &path, "admin").await;
            assert_eq!(read.0, 200, "{path} {}", read.1);
            fewest = fewest.min(settled().await - before);
        }
        println!("{path}: {fewest} commands");
        if fewest > most {
            over.push((path, fewest, most));
        }
    }
    assert!(over.is_empty(), "path, commands, limit: {over:?}");
}

/// Turns at the same time in one session get one number each, without a gap. A
/// session from before its row kept the number goes on after its last turn.
#[tokio::test]
async fn turns_at_once_get_one_number_each() {
    let Some(url) = database() else { return };
    let (state, tenant, token) = fixture(url).await;
    collection(&state, &tenant, "open", 1).await;
    let session = session(&state, &tenant, &token, "plain", &["open"]).await;
    let first = turn(&state, &token, &session, PHRASE).await;
    assert_eq!(
        (first.0, &first.1["ordinal"]),
        (200, &json!(1)),
        "{first:?}"
    );
    execute(
        &state,
        "UPDATE sessions SET last_ordinal=NULL, last_turn_at=NULL WHERE tenant_id=$1",
        &tenant,
    )
    .await;
    let mut turns = tokio::task::JoinSet::new();
    for _ in 0..8 {
        let (state, token, session) = (state.clone(), token.clone(), session.clone());
        turns.spawn(async move { turn(&state, &token, &session, PHRASE).await });
    }
    let mut numbers = Vec::new();
    while let Some(done) = turns.join_next().await {
        let (status, body) = done.unwrap();
        assert_eq!(status, 200, "{body}");
        numbers.push(body["ordinal"].as_u64().unwrap());
    }
    numbers.sort_unstable();
    assert_eq!(numbers, (2..=9).collect::<Vec<u64>>());
    let kept: (i32, bool) = sqlx::query_as(
        "SELECT last_ordinal, last_turn_at IS NOT NULL FROM sessions WHERE tenant_id=$1",
    )
    .bind(&tenant)
    .fetch_one(state.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(kept, (9, true));
}

/// A token withdrawn while the whole document is read gets no part of it.
#[tokio::test]
async fn a_download_decides_again_after_the_document_is_read() {
    let Some(url) = database() else { return };
    let (state, tenant, token) = fixture(url).await;
    let (id, index) = collection(&state, &tenant, "open", 1).await;
    let pool = state.pg_pool().unwrap();
    let (source, hash): (String, String) =
        sqlx::query_as("SELECT source_id, content_hash FROM sources WHERE tenant_id=$1")
            .bind(&tenant)
            .fetch_one(pool)
            .await
            .unwrap();
    let path = format!("/v1.2/collections/{id}/originals/{source}/{hash}?index_version={index}");
    let download = || {
        let request = axum::http::Request::get(&path)
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap();
        crate::rest::router(state.clone()).oneshot(request)
    };
    assert_eq!(download().await.unwrap().status(), 200);

    assert_eq!(state.source_store().backend_id(), "pg");
    let mut held = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE source_blobs IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();
    let waiting = tokio::spawn(download());
    loop {
        let reads: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
                            WHERE datname=current_database()
                              AND cardinality(pg_blocking_pids(pid)) > 0
                              AND query LIKE 'SELECT src.total%')",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if reads {
            break;
        }
        assert!(!waiting.is_finished());
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    execute(
        &state,
        "UPDATE access_tokens SET revoked_at=now() WHERE tenant_id=$1",
        &tenant,
    )
    .await;
    held.commit().await.unwrap();
    assert_eq!(waiting.await.unwrap().unwrap().status(), 401);
}

/// The pages of a session hold the same turns as the whole, over REST and gRPC.
#[tokio::test]
async fn a_session_is_read_in_pages() {
    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    let Some(url) = database() else { return };
    let (state, tenant, token) = fixture(url).await;
    collection(&state, &tenant, "open", 1).await;
    let session = session(&state, &tenant, &token, "plain", &["open"]).await;
    for _ in 0..3 {
        assert_eq!(turn(&state, &token, &session, PHRASE).await.0, 200);
    }
    let path = format!("/v1/sessions/{session}");
    let (status, whole) = fetch(&state, &path, &token).await;
    assert_eq!((status, whole["turns"].as_array().unwrap().len()), (200, 3));
    let service = crate::grpc_api::ServerApiSvc::new(state.clone());
    for (after_ordinal, limit, numbers) in [
        (None, Some(2), vec![1, 2]),
        (Some(2), Some(2), vec![3]),
        (Some(1), None, vec![2, 3]),
        (Some(3), None, vec![]),
    ] {
        let given: Vec<(&str, u32)> = [("after_ordinal", after_ordinal), ("limit", limit)]
            .into_iter()
            .filter_map(|(name, value)| Some((name, value?)))
            .collect();
        let query: Vec<String> = given.iter().map(|(k, v)| format!("{k}={v}")).collect();
        let (status, page) = fetch(&state, &format!("{path}?{}", query.join("&")), &token).await;
        assert_eq!(status, 200, "{page}");
        let mut expected = whole.clone();
        expected["turns"] = numbers
            .iter()
            .map(|n: &usize| whole["turns"][n - 1].clone())
            .collect();
        assert_eq!(page, expected);
        let mut request = tonic::Request::new(pb::ServerApiRequest {
            path_parameters: [("id".to_owned(), session.clone())].into(),
            query_parameters: given
                .iter()
                .map(|(name, value)| pb::ServerApiParameter {
                    name: name.to_string(),
                    value: value.to_string(),
                })
                .collect(),
            ..Default::default()
        });
        let bearer = format!("Bearer {token}").parse().unwrap();
        request.metadata_mut().insert("authorization", bearer);
        let reply = service.get_session(request).await.unwrap().into_inner();
        assert_eq!(serde_json::from_slice::<Value>(&reply.body).unwrap(), page);
    }
    let refused = fetch(&state, &format!("{path}?limit=0"), &token).await;
    assert_eq!(refusal(&refused).0, 400);
    let listed = crate::sessions_api::op_sessions_page(&state, &tenant, None, None, 10)
        .await
        .unwrap();
    assert_eq!(listed.rows[0].turns, 3);
}

/// A list shows of each collection what its own read shows, and a reference
/// that is an id and a name at once means the id.
#[tokio::test]
async fn a_list_shows_each_collection_as_its_own_read_does() {
    let Some(url) = database() else { return };
    let (state, tenant, _) = fixture(url).await;
    let (open, index) = collection(&state, &tenant, "open", 1).await;
    let retrieval = state.retrieval_for(&tenant).unwrap();
    for name in ["empty", &open] {
        retrieval
            .ensure_collection(name, "none@1", 0, &[], None)
            .await
            .unwrap();
    }
    let (status, listed) = fetch(&state, "/v1/collections", "admin").await;
    assert_eq!(status, 200, "{listed}");
    let listed = listed["collections"].as_array().unwrap();
    assert_eq!(listed.len(), 3);
    for shown in listed {
        let path = format!("/v1/collections/{}", shown["id"].as_str().unwrap());
        assert_eq!(&fetch(&state, &path, "admin").await, &(200, shown.clone()));
        let expected = if shown["name"] == "open" {
            (json!(1), json!(index))
        } else {
            (json!(0), Value::Null)
        };
        assert_eq!(
            (&shown["source_count"], &shown["active_index"]),
            (&expected.0, &expected.1)
        );
    }
    let (_, named) = fetch(&state, &format!("/v1/collections/{open}"), "admin").await;
    assert_eq!(named["name"], "open");
    let missing = fetch(&state, "/v1/collections/none", "admin").await;
    assert_eq!(
        refusal(&missing),
        (404, "not-found", "not found: collection none")
    );

    let book = json!({"apiVersion":"munarium.ioka.io/v1","kind":"Runbook",
        "metadata":{"name":"both","version":1},
        "spec":{"collections":[{"name":"open","shape":"none@1"},
            {"name":"planned","shape":"later@1","accessLevel":2}],"steps":[{"buildIndex":{}}]}});
    for (reference, yaml) in [("both@1", book.to_string()), ("broken@1", "{".to_owned())] {
        sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) VALUES($1,$2,$3)")
            .bind(&tenant)
            .bind(reference)
            .bind(yaml)
            .execute(state.pg_pool().unwrap())
            .await
            .unwrap();
    }
    let (status, books) = fetch(&state, "/v1/runbooks", "admin").await;
    assert_eq!(status, 200, "{books}");
    let books = books["runbooks"].as_array().unwrap();
    assert_eq!(books[1]["status"], "active (unparsable)");
    let shown: Vec<_> = books[0]["collections"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                &c["name"],
                &c["collection_id"],
                &c["active_index"],
                &c["access_level"],
            )
        })
        .collect();
    assert_eq!(
        json!(shown),
        json!([["open", open, index, 1], ["planned", null, null, 2]])
    );
}
