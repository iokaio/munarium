// SPDX-License-Identifier: Apache-2.0
//! Class selection against a real PostgreSQL source.
//!
//! Every class reads through its own counting TCP relay, so "nothing executed"
//! is a measurement here and not an inference: a refused selection must leave
//! every relay at zero connections, seal no evidence and record no
//! verification.

use crate::config::{AuthMode, Config, Role, StaticToken};
use crate::state::AppState;
use axum::{extract::State, http::StatusCode, routing::post, Json, Router};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use tower::ServiceExt;

const TOKEN: &str = "class-selection-fixture-token";

/// Forward TCP connections to `upstream`, counting each one accepted.
async fn counting_relay(upstream: String) -> (u16, Arc<AtomicUsize>, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    let task = tokio::spawn(async move {
        while let Ok((mut inbound, _)) = listener.accept().await {
            seen.fetch_add(1, Ordering::SeqCst);
            let upstream = upstream.clone();
            tokio::spawn(async move {
                if let Ok(mut outbound) = tokio::net::TcpStream::connect(&upstream).await {
                    let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                }
            });
        }
    });
    (port, count, task)
}

async fn post_json(state: &Arc<AppState>, path: &str, body: Option<Value>) -> (StatusCode, Value) {
    let request = axum::http::Request::post(path)
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json")
        .body(axum::body::Body::from(
            body.map(|b| b.to_string()).unwrap_or_default(),
        ))
        .unwrap();
    let response = crate::rest::router(state.clone())
        .oneshot(request)
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

fn assert_ambiguous(status: StatusCode, body: &Value) {
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["refusal"]["code"], "class_selection_ambiguous");
    assert_eq!(body["refusal"]["class"], "denied");
    assert!(
        body["type"]
            .as_str()
            .unwrap()
            .ends_with("/class-selection-ambiguous"),
        "{body}"
    );
    let message = body["refusal"]["message"].as_str().unwrap();
    for expected in [
        "'east'",
        "'west'",
        "level 2",
        "not available in this release",
    ] {
        assert!(message.contains(expected), "{message}");
    }
}

#[tokio::test]
#[ignore = "needs a disposable PostgreSQL fixture"]
async fn classes_tied_at_the_highest_level_are_refused_before_the_source_is_reached() {
    let store_url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
    let tail = store_url.split_once('@').unwrap().1;
    let (host_port, database) = tail.split_once('/').unwrap();
    let admin = sqlx::PgPool::connect(&format!("postgres://matrix:matrix-dev@{tail}"))
        .await
        .unwrap();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let short = &id[..12];
    let table = format!("class_selection_{short}");
    // A schema of its own: the adapter's posture check requires row security
    // on every table in the schema a source reads.
    let schema = format!("class_sel_{short}");

    // One role per class, each able to see only its own segment, so the rows
    // an answer carries say which class it was read under.
    let mut sql = format!(
        "CREATE SCHEMA {schema}; \
         CREATE TABLE {schema}.{table} (id bigint PRIMARY KEY, segment text NOT NULL); \
         INSERT INTO {schema}.{table} VALUES (1,'east'), (2,'west'), (3,'open'); \
         ALTER TABLE {schema}.{table} ENABLE ROW LEVEL SECURITY;"
    );
    let mut roles = Vec::new();
    let mut counts = std::collections::BTreeMap::new();
    let mut relays = Vec::new();
    for (class, visible) in [
        ("open", "segment = 'open'"),
        ("east", "segment = 'east'"),
        ("west", "segment = 'west'"),
        ("both", "true"),
    ] {
        let role = format!("class_sel_{class}_{short}");
        sql.push_str(&format!(
            "CREATE ROLE {role} LOGIN PASSWORD 'fixture'; \
             CREATE POLICY only_{class} ON {schema}.{table} FOR SELECT TO {role} USING ({visible}); \
             GRANT USAGE ON SCHEMA {schema} TO {role}; GRANT SELECT ON {schema}.{table} TO {role};"
        ));
        let (port, count, relay) = counting_relay(host_port.to_string()).await;
        std::env::set_var(
            format!("MX_SEL_{}_{short}", class.to_uppercase()),
            format!("postgres://{role}:fixture@127.0.0.1:{port}/{database}"),
        );
        roles.push(role);
        counts.insert(class, count);
        relays.push(relay);
    }
    sqlx::raw_sql(&sql).execute(&admin).await.unwrap();
    let connections = |class: &str| counts[class].load(Ordering::SeqCst);
    let credential = |class: &str| format!("env:MX_SEL_{}_{short}", class.to_uppercase());

    let store = munarium_matrix_store::MatrixStore::connect(&store_url, 4)
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let tenant = format!("class-selection-{short}");

    // `tied`: two classes share the highest level in different compartments.
    // `ranked`: the same two classes tie BELOW a single highest class.
    let source = |name: &str, classes: &[(&str, i32, &str)]| {
        let declared: String = classes
            .iter()
            .map(|(class, level, compartments)| {
                format!(
                    "      - {{ name: {class}, accessLevel: {level}, compartments: {compartments}, credentialRef: '{}' }}\n",
                    credential(class)
                )
            })
            .collect();
        format!(
            "apiVersion: munarium.ioka.io/v1\nkind: DataSource\nmetadata: {{ name: {name}, version: 1 }}\nspec:\n  adapter: postgres\n  connection: {{ host: fixture, schema: {schema}, ledgerVersionId: ledger }}\n  credentialRef: '{}'\n  egress: {{ allowHosts: [fixture] }}\n  authorization:\n    strategy: per_class_principals\n    classes:\n{declared}",
            credential(classes[0].0)
        )
    };
    let contract = |source: &str| {
        format!("apiVersion: munarium.ioka.io/v1\nkind: QueryContract\nmetadata: {{ name: {source}-query, version: 1 }}\nspec:\n  source: {source}\n  statementByDialect:\n    postgres: {{ inline: 'SELECT id, segment FROM {table} ORDER BY id' }}\n  reads: {{ tables: [{table}], columns: [id, segment] }}\n  result:\n    columns:\n      id: {{ type: int64, key: true }}\n      segment: {{ type: string }}\n    columnOrder: [id, segment]\n    orderBy: [id]\n  policy: {{ authorization: source_native }}\n")
    };
    let view = |source: &str| {
        format!("apiVersion: munarium.ioka.io/v1\nkind: DataView\nmetadata: {{ name: {source}-view, version: 1 }}\nspec:\n  source: {source}\n  table: {table}\n  description: Rows by segment.\n  measures:\n    row_count: {{ op: count, type: int64, additivity: additive }}\n  dimensions:\n    segment: {{ type: string }}\n  filters:\n    allowedDimensions: [segment]\n  maxDimensions: 1\n  limits: {{ maxRows: 100, maxBytes: 100000, timeoutMs: 6000 }}\n  evidence: {{ retentionDays: 30, replayLevel: sealed_result }}\n  verifiedQuestions:\n    - question: Rows by segment\n      intent: {{ measures: [row_count], dimensions: [segment] }}\n      expect: {{ rows: 3 }}\n")
    };
    let tied = source(
        "tied",
        &[
            ("open", 0, "[]"),
            ("east", 2, "[east]"),
            ("west", 2, "[west]"),
        ],
    );
    let ranked = source(
        "ranked",
        &[
            ("east", 1, "[east]"),
            ("west", 1, "[west]"),
            ("both", 3, "[east, west]"),
        ],
    );
    for yaml in [
        tied,
        ranked,
        contract("tied"),
        contract("ranked"),
        view("tied"),
        view("ranked"),
    ] {
        let asset = munarium_matrix_types::parse_asset(&yaml).unwrap();
        let findings = asset.validate();
        assert!(
            munarium_matrix_types::validate::is_valid(&findings),
            "{findings:?}
{yaml}"
        );
        store.apply_asset(&tenant, &asset, &yaml).await.unwrap();
    }

    // A stand-in for Munarium Server that counts what is sealed into it.
    let sealed = Arc::new(Mutex::new(Vec::<Value>::new()));
    let app = Router::new()
        .route(
            "/v1/evidence",
            post(
                |State(sealed): State<Arc<Mutex<Vec<Value>>>>, Json(body): Json<Value>| async move {
                    let mut sealed = sealed.lock().unwrap();
                    sealed.push(body["manifest"].clone());
                    Json(json!({"evidence_id": format!("ev-fixture-{}", sealed.len())}))
                },
            ),
        )
        .with_state(sealed.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server_url = format!("http://{}", listener.local_addr().unwrap());
    let fake = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let config = Config {
        role: Role::All,
        http_addr: "127.0.0.1:0".into(),
        ops_addr: "127.0.0.1:0".into(),
        grpc_addr: None,
        database_url: None,
        db_max_conns: 4,
        auth: AuthMode::Static(vec![StaticToken {
            token: TOKEN.into(),
            tenant: tenant.clone(),
            role: "rw".into(),
        }]),
        server_url: Some(server_url),
        server_token_ref: None,
        server_inline_seal_bytes: Default::default(),
        target_server_version: "1.5.2".into(),
        max_concurrency: 4,
        egress_default_deny: true,
        log_format_json: false,
        instance_id: "fixture".into(),
        file_root: None,
        folder_root: None,
        static_token_file: None,
        promotion_min_identity_precision: 0.95,
        promotion_min_value_conformance: 0.99,
        operator: None,
        transport: crate::tls::Transport::plaintext(),
    };
    let state = AppState::new(config, store.clone());
    let intent = |contract: &str, level: i32, compartments: &[&str]| json!({"contract_version":"0.1.0", "kind":"structured_query", "contract":contract, "parameters":{}, "authorization":{"tenant":tenant,"access_level":level,"compartments":compartments}, "limits":{"max_rows":100,"max_bytes":100000}});
    let semantic_intent = |view: &str, level: i32, compartments: &[&str]| json!({"contract_version":"0.1.0", "kind":"semantic", "semantic":{"provider":view,"measures":["row_count"],"dimensions":["segment"]}, "authorization":{"tenant":tenant,"access_level":level,"compartments":compartments}, "limits":{"max_rows":100,"max_bytes":100000}});
    let verifications = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM matrix.metric_view_verifications WHERE tenant_id=$1",
        )
        .bind(&tenant)
        .fetch_one(store.pool())
        .await
        .unwrap()
    };

    // --- A tie at the highest level: all three paths refuse, and nothing
    // reaches the source, the Server or the verification record.
    let (status, body) = post_json(
        &state,
        "/v1/contracts/tied-query/execute",
        Some(intent("tied-query", 2, &["east", "west"])),
    )
    .await;
    assert_ambiguous(status, &body);
    let (status, body) = post_json(&state, "/v1/contracts/tied-query/verify", None).await;
    assert_ambiguous(status, &body);
    let (status, body) = post_json(&state, "/v1/dataviews/tied-view/verify", None).await;
    assert_ambiguous(status, &body);
    // A semantic intent takes the other execute path (`execute_metric_intent`),
    // which chooses its class the same way.
    let (status, body) = post_json(
        &state,
        "/v1/dataviews/tied-view/execute",
        Some(semantic_intent("tied-view", 2, &["east", "west"])),
    )
    .await;
    assert_ambiguous(status, &body);
    // The gRPC plane executes through the same function and gets the same refusal.
    let typed: munarium_matrix_types::contract::QueryIntent =
        serde_json::from_value(intent("tied-query", 2, &["east", "west"])).unwrap();
    let caller = state.authenticate(Some(TOKEN)).unwrap();
    let refusal =
        crate::execute::execute_intent(&state, &caller, "tied-query", &typed, None, "grpc", |_| {})
            .await
            .unwrap_err();
    assert_eq!(refusal.code, "class_selection_ambiguous");
    for class in ["open", "east", "west", "both"] {
        assert_eq!(
            connections(class),
            0,
            "a refused selection opened a connection as class '{class}'"
        );
    }
    assert!(sealed.lock().unwrap().is_empty(), "evidence was sealed");
    assert_eq!(verifications().await, 0, "a verification was recorded");

    // --- The same source, a session holding one compartment: exactly one
    // permitted class is highest, so it is chosen and the query executes.
    let (status, body) = post_json(
        &state,
        "/v1/contracts/tied-query/execute",
        Some(intent("tied-query", 2, &["east"])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["manifest"]["authorization_class"]["name"], "east");
    assert_eq!(body["rows"].as_array().unwrap().len(), 1, "{body}");
    assert_eq!(body["rows"][0]["cells"][0], "1");
    assert!(connections("east") > 0);
    assert_eq!(connections("west"), 0);
    assert_eq!(connections("open"), 0);

    // --- A tie only below the highest level does not matter: the single
    // highest class is chosen for the query and for both verifications.
    let east_before = connections("east");
    let (status, body) = post_json(
        &state,
        "/v1/contracts/ranked-query/execute",
        Some(intent("ranked-query", 3, &["east", "west"])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["manifest"]["authorization_class"]["name"], "both");
    assert_eq!(body["rows"].as_array().unwrap().len(), 3, "{body}");
    let (status, body) = post_json(&state, "/v1/contracts/ranked-query/verify", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["failed"], 0, "{body}");
    let (status, body) = post_json(&state, "/v1/dataviews/ranked-view/verify", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["passed"], 1, "{body}");
    assert_eq!(body["failed"], 0, "{body}");
    // The verified view then executes under that same single highest class.
    let (status, body) = post_json(
        &state,
        "/v1/dataviews/ranked-view/execute",
        Some(semantic_intent("ranked-view", 3, &["east", "west"])),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["manifest"]["authorization_class"]["name"], "both");
    assert_eq!(body["rows"].as_array().unwrap().len(), 3, "{body}");
    assert!(connections("both") > 0);
    assert_eq!(connections("east"), east_before);
    assert_eq!(connections("west"), 0);
    assert_eq!(verifications().await, 2, "one record per verified asset");
    {
        let sealed = sealed.lock().unwrap();
        assert!(!sealed.is_empty());
        assert!(sealed
            .iter()
            .all(|manifest| manifest["authorization_class"]["name"] != "west"));
    }

    fake.abort();
    for relay in relays {
        relay.abort();
    }
    drop(state);
    drop(store);
    let mut cleanup = format!("DROP SCHEMA {schema} CASCADE;");
    for role in roles {
        cleanup.push_str(&format!(" DROP OWNED BY {role}; DROP ROLE {role};"));
    }
    sqlx::raw_sql(&cleanup).execute(&admin).await.unwrap();
}
