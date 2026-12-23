// SPDX-License-Identifier: Apache-2.0
mod support;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use munarium_matrix_adapter::{BoundParameters, ReadMode, SourceAdapter};
use munarium_matrix_adapter_cosmos::CosmosAdapter;
use munarium_matrix_core::checkpoint::{DeleteSemantics, SyncMode};
use munarium_matrix_types::assets::{AuthorizationStrategy, SnapshotSpec};
use serde_json::{json, Value};
use support::{fictional_key, identity, limits, source, start, CONTAINER, DATABASE};

const ROW_HIGH: &str = r#"{"p0":"z","p1":"west","p2":200,"p3":9007199254740993,"p4":0.1234567890123456789012345678,"p5":null}"#;
const ROW_LOW: &str =
    r#"{"p0":"a","p1":"east","p2":100,"p3":-9007199254740993,"p4":1.2e-2,"p5":true}"#;
const ROW_FIRST: &str = r#"{"p0":"a","p1":"west","p2":100,"p3":5,"p4":1,"p5":null}"#;
const ROW_MIDDLE: &str = r#"{"p0":"m","p1":"west","p2":150,"p3":5,"p4":1,"p5":null}"#;
const PAGE_TOKEN: &str = r#"[{"token":"opaque-page","range":{"min":"","max":"FF"}}]"#;
const SESSION_TOKEN: &str = "0:-1#42";

struct Reply {
    status: StatusCode,
    body: String,
    continuation: Option<&'static str>,
    retry_after: Option<&'static str>,
}

impl Reply {
    fn page(rows: &[&str], continuation: Option<&'static str>) -> Self {
        Self {
            status: StatusCode::OK,
            body: format!(
                r#"{{"_rid":"fixture","Documents":[{}],"_count":{}}}"#,
                rows.join(","),
                rows.len()
            ),
            continuation,
            retry_after: None,
        }
    }

    fn throttled(delay: &'static str) -> Self {
        Self {
            status: StatusCode::TOO_MANY_REQUESTS,
            body: r#"{"code":"TooManyRequests"}"#.into(),
            continuation: None,
            retry_after: Some(delay),
        }
    }
}

#[derive(Clone)]
struct FixtureState {
    transcript: Arc<Mutex<(VecDeque<Reply>, Vec<Request>)>>,
    metadata_headers: Arc<Mutex<Vec<HeaderMap>>>,
    distribution_marker: Arc<AtomicU8>,
    metadata: Value,
    omit_session: Arc<AtomicBool>,
}

struct Request {
    body: Value,
    headers: HeaderMap,
    at: Instant,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|value| value.to_str().ok())
    }
}

async fn metadata(State(state): State<FixtureState>, headers: HeaderMap) -> impl IntoResponse {
    assert!(headers.contains_key("authorization"));
    assert_eq!(headers["x-ms-version"], "2018-12-31");
    assert!(!headers.contains_key("x-ms-documentdb-isquery"));
    state.metadata_headers.lock().unwrap().push(headers);
    Json(state.metadata)
}

async fn query(
    State(state): State<FixtureState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let mut log = state.transcript.lock().unwrap();
    assert_eq!(headers["content-type"], "application/query+json");
    assert_eq!(headers["x-ms-documentdb-isquery"], "true");
    assert!(headers.contains_key("x-ms-date"));
    let authorization = headers["authorization"].to_str().unwrap();
    assert!(authorization.starts_with("type%3Dmaster%26ver%3D1.0%26sig%3D"));
    log.1.push(Request {
        headers,
        body,
        at: Instant::now(),
    });
    let reply = log.0.pop_front().expect("an expected fixture request");
    let mut response = (
        reply.status,
        [("content-type", "application/json")],
        reply.body,
    )
        .into_response();
    let headers = response.headers_mut();
    match state.distribution_marker.load(Ordering::Relaxed) {
        1 => {
            headers.insert(
                "x-ms-cosmos-query-requiresdistribution",
                "true".parse().unwrap(),
            );
        }
        2 => {
            headers.insert(
                "x-ms-cosmos-query-requiresdistribution",
                "invalid".parse().unwrap(),
            );
        }
        _ => {}
    }
    if !state.omit_session.load(Ordering::Relaxed) {
        headers.insert("x-ms-session-token", SESSION_TOKEN.parse().unwrap());
    }
    if let Some(continuation) = reply.continuation {
        headers.insert("x-ms-continuation", continuation.parse().unwrap());
    }
    if let Some(delay) = reply.retry_after {
        headers.insert("x-ms-retry-after-ms", delay.parse().unwrap());
    }
    response
}

struct Fixture {
    state: FixtureState,
    origin: String,
    task: tokio::task::JoinHandle<()>,
}

impl Fixture {
    async fn open(replies: Vec<Reply>) -> Self {
        Self::with_metadata(
            replies,
            json!({"id":CONTAINER,"partitionKey":{"paths":["/region"],"kind":"Hash","version":2}}),
        )
        .await
    }

    async fn with_metadata(replies: Vec<Reply>, metadata_response: Value) -> Self {
        let state = FixtureState {
            transcript: Arc::new(Mutex::new((replies.into(), vec![]))),
            metadata_headers: Arc::new(Mutex::new(vec![])),
            distribution_marker: Arc::new(AtomicU8::new(0)),
            metadata: metadata_response,
            omit_session: Arc::new(AtomicBool::new(false)),
        };
        let path = format!("/dbs/{DATABASE}/colls/{CONTAINER}");
        let app = Router::new()
            .route(&path, get(metadata))
            .route(&format!("{path}/docs"), post(query))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            state,
            origin,
            task,
        }
    }

    fn requests(&self) -> Vec<Request> {
        let mut log = self.state.transcript.lock().unwrap();
        assert!(log.0.is_empty(), "all expected responses were served");
        std::mem::take(&mut log.1)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[tokio::test]
async fn cosmos_contract_runs_through_worker_sealing_and_verified_questions() {
    use munarium_matrix_core::{artifact_hash, logical_result_hash, AuthorizationClass};
    use munarium_matrix_server_client::MockServer;
    use munarium_matrix_types::{
        contract::{EvidenceBlock, QueryIntent},
        Asset,
    };
    use munarium_matrix_workers::{execute_with_result, verify, ExecuteContext};

    let row = r#"{"id":"a","amount":0.125}"#;
    let fixture = Fixture::open(vec![
        Reply::page(&[row], None),
        Reply::page(&[row], None),
        Reply::page(&[row], None),
        Reply::page(&[row], None),
    ])
    .await;
    let mut classified_source = source(&fixture.origin, true);
    classified_source.spec.connection["columns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"event_date","type":"string"}));
    classified_source
        .spec
        .sync
        .as_mut()
        .unwrap()
        .projection
        .push("event_date".into());
    classified_source.spec.authorization.classes.push(
        munarium_matrix_types::assets::AuthorizationClassSpec {
            name: "restricted".into(),
            access_level: 2,
            compartments: vec!["sales".into()],
            credential_ref: None,
        },
    );
    let adapter = support::query_client(&classified_source).unwrap();
    let contract = r#"
apiVersion: munarium.ioka.io/v1
kind: QueryContract
metadata: {name: orders-by-region, version: 1}
spec:
  source: fictional-cosmos
  parameters:
    region: {type: string, required: true}
    as_of: {type: date, required: true}
  statementByDialect:
    cosmos: {inline: "SELECT c.id, c.amount FROM orders c WHERE c.region = :region AND c.event_date <= :as_of"}
  reads:
    tables: [orders]
    columns: [id, amount, region, event_date]
  result:
    columns:
      id: {type: string, key: true}
      amount: {type: decimal, scale: 3}
    columnOrder: [id, amount]
  verifiedQuestions:
    - question: Orders in west
      parameters: {region: west, as_of: "2026-12-06"}
      expect: {rows: 1}
"#;
    let asset = munarium_matrix_types::parse_asset(contract).unwrap();
    assert!(asset
        .validate()
        .iter()
        .all(|finding| !munarium_matrix_types::validate::is_error(finding)));
    let Asset::QueryContract(contract) = asset else {
        panic!("expected contract")
    };
    let intent: QueryIntent = serde_json::from_value(json!({
        "kind":"structured_query", "contract":"orders-by-region@1",
        "parameters":{"region":{"type":"string","value":"west"},"as_of":{"type":"date","value":"2026-12-06"}},
        "authorization":{"tenant":"fixture","access_level":2,"compartments":["sales"]},
        "limits":{"max_rows":10,"max_bytes":16384}
    }))
    .unwrap();
    let domains = std::collections::BTreeMap::new();
    let identity = support::query_identity();
    let ctx = ExecuteContext {
        source_id: "fictional-cosmos",
        source_version: 1,
        dialect: "cosmos",
        pinned_domains: &domains,
        identity: &identity,
        authorization_class: AuthorizationClass {
            name: Some("restricted".into()),
            access_level: 2,
            compartments: vec!["sales".into()],
        },
        source_limits: limits(),
    };
    let server = MockServer::new();
    let (block, result) = execute_with_result(&adapter, &server, &contract, &intent, &ctx)
        .await
        .unwrap();
    let EvidenceBlock::CompleteTable {
        evidence_id,
        manifest,
        ..
    } = block
    else {
        panic!("expected table")
    };
    assert_eq!(manifest.logical_result_hash, logical_result_hash(&result));
    let (repeat, repeated_result) =
        execute_with_result(&adapter, &server, &contract, &intent, &ctx)
            .await
            .unwrap();
    let EvidenceBlock::CompleteTable {
        manifest: repeat_manifest,
        ..
    } = repeat
    else {
        panic!("expected repeated table")
    };
    assert_eq!(
        manifest.logical_result_hash,
        repeat_manifest.logical_result_hash
    );
    assert_eq!(
        logical_result_hash(&result),
        logical_result_hash(&repeated_result)
    );
    assert_eq!(
        manifest.artifact_hash,
        artifact_hash(&server.evidence_bytes(&evidence_id).unwrap())
    );
    assert_eq!(
        manifest.snapshot_vector[0].isolation.as_deref(),
        Some("session requested; session token carried across pages only; no cross-request read-your-writes; no snapshot isolation")
    );
    assert!(!manifest.completeness.truncated);
    assert_eq!(
        manifest.authorization_class.name.as_deref(),
        Some("restricted")
    );
    assert_eq!(manifest.authorization_class.access_level, 2);
    assert_eq!(manifest.authorization_class.compartments, ["sales"]);
    let outcomes = verify(&adapter, &server, &contract, "fixture", &ctx).await;
    assert_eq!(outcomes.len(), 1);
    assert!(outcomes[0].ok, "{:?}", outcomes[0].failures);
    assert_eq!(
        outcomes[0].logical_result_hash.as_deref(),
        Some(manifest.logical_result_hash.as_str())
    );
    let before = adapter.introspect().await.unwrap().1.fingerprint;
    let mut changed_source = classified_source;
    changed_source.spec.connection["columns"][4]["scale"] = json!(6);
    let changed = support::query_client(&changed_source).unwrap();
    let after = changed.introspect().await.unwrap().1.fingerprint;
    assert_ne!(before, after);
    let reverified = verify(&changed, &server, &contract, "fixture", &ctx).await;
    assert!(reverified[0].ok, "{:?}", reverified[0].failures);
    assert_eq!(
        reverified[0].logical_result_hash.as_deref(),
        Some(manifest.logical_result_hash.as_str())
    );
    // The mock deduplicates the same logical result in the same policy class.
    assert_eq!(server.evidence_count(), 1);
    fixture.requests();
}

#[tokio::test]
async fn schema_aware_queries_bind_values_and_read_every_page() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule, Value as Cell};
    let fixture = Fixture::open(vec![
        Reply::page(&[r#"{"id":"a","amount":0.125}"#], Some(PAGE_TOKEN)),
        Reply::page(&[r#"{"id":"b","amount":0.5}"#], None),
    ])
    .await;
    let adapter = support::query_client(&source(&fixture.origin, true)).unwrap();
    let schema = ResultSchema {
        columns: vec![
            Column::new("id", "id", ColumnType::String).key(),
            Column::new("amount", "amount", ColumnType::Decimal).scale(3),
        ],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let hostile = "' OR true; DELETE FROM c --";
    let parameters = BoundParameters {
        positional: vec![Cell::String(hostile.into())],
        index: [("region".into(), 0)].into_iter().collect(),
    };
    let result = adapter
        .execute_with_schema(
            "SELECT c.id, c.amount FROM orders c WHERE c.region = @region",
            &parameters,
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    assert_eq!(result.result.rows.len(), 2);
    assert_eq!(
        result.result.rows[0].cells[1].canonical_text().as_deref(),
        Some("0.125")
    );
    assert!(!result.result.truncated);
    assert_eq!(
        result.isolation.as_deref(),
        Some("session requested; session token carried across pages only; no cross-request read-your-writes; no snapshot isolation")
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].header("x-ms-consistency-level"),
        Some("Session")
    );
    assert_eq!(
        requests[1].header("x-ms-session-token"),
        Some(SESSION_TOKEN)
    );
    assert_eq!(requests[0].body["parameters"][0]["value"], hostile);
    assert!(!requests[0].body["query"]
        .as_str()
        .unwrap()
        .contains(hostile));
}

#[tokio::test]
async fn query_as_of_date_is_bound_as_a_parameter() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule, Value as Cell};
    let fixture = Fixture::open(vec![Reply::page(&[r#"{"id":"a"}"#], None)]).await;
    let adapter = support::query_client(&source(&fixture.origin, true)).unwrap();
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let parameters = BoundParameters {
        positional: vec![Cell::Date(
            chrono::NaiveDate::from_ymd_opt(2026, 12, 6).unwrap(),
        )],
        index: [("as_of".into(), 0)].into_iter().collect(),
    };
    adapter
        .execute_with_schema(
            "SELECT c.id FROM orders c WHERE c.region <= @as_of",
            &parameters,
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    let requests = fixture.requests();
    assert_eq!(
        requests[0].body["query"],
        "SELECT c.id FROM orders c WHERE c.region <= @as_of"
    );
    assert_eq!(requests[0].body["parameters"][0]["name"], "@as_of");
    assert_eq!(requests[0].body["parameters"][0]["value"], "2026-12-06");
}

#[tokio::test]
async fn schema_aware_queries_refuse_partial_or_ambiguous_results() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule};
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    for (replies, expected) in [
        (
            vec![
                Reply::page(&[r#"{"id":"a"}"#], Some(PAGE_TOKEN)),
                Reply::page(&[r#"{"id":"b"}"#], None),
            ],
            "result_too_large",
        ),
        (
            vec![Reply::page(&[r#"{"id":"a","id":"b"}"#], None)],
            "source_unavailable",
        ),
    ] {
        let fixture = Fixture::open(replies).await;
        let adapter = support::query_client(&source(&fixture.origin, true)).unwrap();
        let mut budget = limits();
        budget.max_rows = 1;
        let error = adapter
            .execute_with_schema(
                "SELECT c.id FROM orders c",
                &BoundParameters::default(),
                &support::query_identity(),
                budget,
                &schema,
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, expected);
        fixture.requests();
    }
}

#[tokio::test]
async fn query_deadlines_byte_limits_and_repeated_continuations_refuse() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule};
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    for (replies, max_bytes, timeout_ms, code) in [
        (
            vec![Reply::throttled("4000")],
            16_384,
            1000,
            "deadline_exceeded",
        ),
        (
            vec![Reply::page(&[r#"{"id":"a"}"#], None)],
            1,
            8_000,
            "result_too_large",
        ),
        (
            vec![
                Reply::page(&[], Some(PAGE_TOKEN)),
                Reply::page(&[], Some(PAGE_TOKEN)),
            ],
            16_384,
            8_000,
            "partial_result",
        ),
    ] {
        let fixture = Fixture::open(replies).await;
        let adapter = support::query_client(&source(&fixture.origin, true)).unwrap();
        let mut budget = limits();
        budget.max_bytes = max_bytes;
        budget.timeout_ms = timeout_ms;
        let error = adapter
            .execute_with_schema(
                "SELECT c.id FROM orders c",
                &BoundParameters::default(),
                &support::query_identity(),
                budget,
                &schema,
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, code);
        fixture.requests();
    }
}

#[tokio::test]
async fn aggregate_queries_check_the_actual_partition_definition() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule};
    let fixture = Fixture::open(vec![]).await;
    let adapter = support::query_client(&source(&fixture.origin, false)).unwrap();
    let schema = ResultSchema {
        columns: vec![Column::new("total", "total", ColumnType::Int64).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let refusal = adapter
        .execute_with_schema(
            "SELECT COUNT(c.units) AS total FROM orders c WHERE c.units = 1",
            &BoundParameters::default(),
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(refusal.code, "not_covered");
    assert!(refusal
        .message
        .contains("cross-partition aggregation is not supported"));
    assert!(fixture.requests().is_empty());
}

#[tokio::test]
async fn partition_grouping_refuses_continuation_and_distribution() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule, Value as Cell};
    let schema = ResultSchema {
        columns: vec![
            Column::new("units", "units", ColumnType::Int64).key(),
            Column::new("n", "n", ColumnType::Int64),
        ],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let statement = "SELECT c.units, COUNT(c.units) AS n FROM orders c WHERE c.region = @region GROUP BY c.units";
    let parameters = BoundParameters {
        positional: vec![Cell::String("west".into())],
        index: [("region".into(), 0)].into_iter().collect(),
    };
    for (continuation, marker, expected) in [
        (None, 0, None),
        (Some(PAGE_TOKEN), 0, Some("result_truncated")),
        (None, 1, Some("result_truncated")),
        (None, 2, Some("partial_result")),
    ] {
        let fixture =
            Fixture::open(vec![Reply::page(&[r#"{"units":5,"n":2}"#], continuation)]).await;
        fixture
            .state
            .distribution_marker
            .store(marker, Ordering::Relaxed);
        let adapter = support::query_client(&source(&fixture.origin, true)).unwrap();
        let result = adapter
            .execute_with_schema(
                statement,
                &parameters,
                &support::query_identity(),
                limits(),
                &schema,
            )
            .await;
        match expected {
            Some(code) => assert_eq!(result.unwrap_err().code, code),
            None => assert_eq!(result.unwrap().result.rows.len(), 1),
        }
        let requests = fixture.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].body["query"], statement);
        assert_eq!(
            requests[0].header("x-ms-cosmos-query-optimisticdirectexecute"),
            Some("true")
        );
        assert_eq!(
            requests[0].header("x-ms-documentdb-query-iscontinuationexpected"),
            Some("false")
        );
    }
}

#[tokio::test]
async fn partition_scalar_aggregate_uses_reviewed_statement_directly() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule, Value as Cell};
    let fixture = Fixture::open(vec![Reply::page(&[r#"{"n":2}"#], None)]).await;
    let adapter = support::query_client(&source(&fixture.origin, true)).unwrap();
    let schema = ResultSchema {
        columns: vec![Column::new("n", "n", ColumnType::Int64).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let parameters = BoundParameters {
        positional: vec![Cell::String("west".into())],
        index: [("region".into(), 0)].into_iter().collect(),
    };
    let statement = "SELECT COUNT(c.units) AS n FROM orders c WHERE c.region = @region";
    let result = adapter
        .execute_with_schema(
            statement,
            &parameters,
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    assert_eq!(result.result.rows[0].cells, [Cell::Int64(2)]);
    let requests = fixture.requests();
    assert_eq!(requests[0].body["query"], statement);
    assert_eq!(
        requests[0].header("x-ms-cosmos-query-optimisticdirectexecute"),
        Some("true")
    );
}

#[tokio::test]
async fn partition_grouping_is_sealed_by_the_query_worker() {
    use munarium_matrix_core::{artifact_hash, logical_result_hash, AuthorizationClass};
    use munarium_matrix_server_client::MockServer;
    use munarium_matrix_types::{
        contract::{EvidenceBlock, QueryIntent},
        Asset,
    };
    use munarium_matrix_workers::{execute_with_result, ExecuteContext};
    let fixture = Fixture::open(vec![Reply::page(&[r#"{"units":5,"n":2}"#], None)]).await;
    let adapter = support::query_client(&source(&fixture.origin, true)).unwrap();
    let asset = munarium_matrix_types::parse_asset(r#"
apiVersion: munarium.ioka.io/v1
kind: QueryContract
metadata: {name: grouped-orders, version: 1}
spec:
  source: fictional-cosmos
  parameters:
    region: {type: string, required: true}
  statementByDialect:
    cosmos: {inline: "SELECT c.units, COUNT(c.units) AS n FROM orders c WHERE c.region = :region GROUP BY c.units"}
  reads: {tables: [orders], columns: [units, region]}
  result:
    columns:
      units: {type: int64, key: true}
      n: {type: int64}
    columnOrder: [units, n]
"#).unwrap();
    let Asset::QueryContract(contract) = asset else {
        panic!("expected contract")
    };
    let intent: QueryIntent = serde_json::from_value(json!({
        "kind":"structured_query", "contract":"grouped-orders@1",
        "parameters":{"region":{"type":"string","value":"west"}},
        "authorization":{"tenant":"fixture","access_level":2,"compartments":["sales"]},
        "limits":{"max_rows":10,"max_bytes":16384}
    }))
    .unwrap();
    let domains = std::collections::BTreeMap::new();
    let identity = support::query_identity();
    let ctx = ExecuteContext {
        source_id: "fictional-cosmos",
        source_version: 1,
        dialect: "cosmos",
        pinned_domains: &domains,
        identity: &identity,
        authorization_class: AuthorizationClass {
            name: Some(support::QUERY_CLASS.into()),
            access_level: 2,
            compartments: vec!["sales".into()],
        },
        source_limits: limits(),
    };
    let server = MockServer::new();
    let (block, result) = execute_with_result(&adapter, &server, &contract, &intent, &ctx)
        .await
        .unwrap();
    let EvidenceBlock::CompleteTable {
        evidence_id,
        manifest,
        ..
    } = block
    else {
        panic!("expected table")
    };
    assert_eq!(manifest.logical_result_hash, logical_result_hash(&result));
    assert_eq!(
        manifest.artifact_hash,
        artifact_hash(&server.evidence_bytes(&evidence_id).unwrap())
    );
    assert!(!manifest.completeness.truncated);
    fixture.requests();
}

#[tokio::test]
async fn query_classes_use_distinct_credentials_and_fail_closed() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use munarium_matrix_adapter::EffectiveIdentity;
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule};
    use munarium_matrix_types::assets::{AuthorizationClassSpec, AuthorizationStrategy};

    let fixture = Fixture::open(vec![
        Reply::page(&[r#"{"id":"a"}"#], None),
        Reply::page(&[r#"{"id":"b"}"#], None),
    ])
    .await;
    let mut declaration = source(&fixture.origin, true);
    declaration.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
    declaration.spec.authorization.max_authorization_classes = 2;
    declaration.spec.authorization.classes = [("alpha", "fixture:alpha"), ("beta", "fixture:beta")]
        .into_iter()
        .map(|(name, reference)| AuthorizationClassSpec {
            name: name.into(),
            access_level: 0,
            compartments: vec![],
            credential_ref: Some(reference.into()),
        })
        .collect();
    let make = |name: &str, reference: &str, key: u8| {
        CosmosAdapter::from_source_for_class(&declaration, name, reference, |selected| {
            assert_eq!(selected, reference);
            Ok::<_, ()>(STANDARD.encode([key; 32]))
        })
        .unwrap()
    };
    let alpha = make("alpha", "fixture:alpha", 11);
    let beta = make("beta", "fixture:beta", 22);
    let ident = |name: &str, reference: &str| EffectiveIdentity {
        class: Some(name.into()),
        credential_ref: Some(reference.into()),
        principal: name.into(),
    };
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let statement = "SELECT c.id FROM orders c";
    let wrong = alpha
        .execute_with_schema(
            statement,
            &BoundParameters::default(),
            &ident("beta", "fixture:beta"),
            limits(),
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(wrong.code, "policy_delegation_unavailable");
    let missing_reference = EffectiveIdentity {
        class: Some("alpha".into()),
        credential_ref: None,
        principal: "alpha".into(),
    };
    let refused = alpha
        .execute_with_schema(
            statement,
            &BoundParameters::default(),
            &missing_reference,
            limits(),
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "policy_delegation_unavailable");
    let unbound = CosmosAdapter::from_source(&source(&fixture.origin, true), |_| {
        Ok::<_, ()>(fictional_key())
    })
    .unwrap();
    let refused = unbound
        .execute_with_schema(
            statement,
            &BoundParameters::default(),
            &identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "policy_delegation_unavailable");
    let undeclared = CosmosAdapter::from_source_for_class(
        &declaration,
        "alpha",
        "fixture:beta",
        |_| -> Result<String, ()> { panic!("mismatched credential must not be resolved") },
    )
    .unwrap_err();
    assert_eq!(undeclared.code, "policy_delegation_unavailable");
    for (adapter, identity) in [
        (&alpha, ident("alpha", "fixture:alpha")),
        (&beta, ident("beta", "fixture:beta")),
    ] {
        adapter
            .execute_with_schema(
                statement,
                &BoundParameters::default(),
                &identity,
                limits(),
                &schema,
            )
            .await
            .unwrap();
    }
    let unresolved = CosmosAdapter::from_source_for_class(
        &declaration,
        "alpha",
        "fixture:alpha",
        |_| -> Result<String, ()> { Err(()) },
    )
    .unwrap_err();
    assert_eq!(unresolved.code, "credential_unresolved");
    let requests = fixture.requests();
    assert_eq!(requests.len(), 2);
    let metadata_headers = fixture.state.metadata_headers.lock().unwrap().clone();
    assert_eq!(metadata_headers.len(), 2);
    for (headers, key) in metadata_headers.iter().zip([11_u8, 22]) {
        let header = headers["authorization"].to_str().unwrap();
        let url = reqwest::Url::parse(&format!("http://localhost/?auth={header}")).unwrap();
        let decoded = url.query_pairs().next().unwrap().1;
        let signature = STANDARD
            .decode(decoded.strip_prefix("type=master&ver=1.0&sig=").unwrap())
            .unwrap();
        let date = headers["x-ms-date"].to_str().unwrap().to_ascii_lowercase();
        let payload = format!("get\ncolls\ndbs/{DATABASE}/colls/{CONTAINER}\n{date}\n\n");
        let expected = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &[key; 32]);
        assert!(ring::hmac::verify(&expected, payload.as_bytes(), &signature).is_ok());
    }
    for (request, key) in requests.iter().zip([11_u8, 22]) {
        let header = request.header("authorization").unwrap();
        let url = reqwest::Url::parse(&format!("http://localhost/?auth={header}")).unwrap();
        let decoded = url.query_pairs().next().unwrap().1;
        let signature = STANDARD
            .decode(decoded.strip_prefix("type=master&ver=1.0&sig=").unwrap())
            .unwrap();
        let date = request.header("x-ms-date").unwrap().to_ascii_lowercase();
        let payload = format!("post\ndocs\ndbs/{DATABASE}/colls/{CONTAINER}\n{date}\n\n");
        let expected = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &[key; 32]);
        assert!(ring::hmac::verify(&expected, payload.as_bytes(), &signature).is_ok());
        let other = ring::hmac::Key::new(
            ring::hmac::HMAC_SHA256,
            &[if key == 11 { 22 } else { 11 }; 32],
        );
        assert!(ring::hmac::verify(&other, payload.as_bytes(), &signature).is_err());
    }
}

#[tokio::test]
async fn sequential_class_clients_resolve_rotated_credentials_for_each_query() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule};

    let fixture = Fixture::open(vec![
        Reply::page(&[r#"{"id":"a"}"#], None),
        Reply::page(&[r#"{"id":"a"}"#], None),
    ])
    .await;
    let declaration = support::query_source(source(&fixture.origin, true));
    let resolutions = AtomicU8::new(0);
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    for _ in 0..2 {
        let adapter = CosmosAdapter::from_source_for_class(
            &declaration,
            support::QUERY_CLASS,
            support::QUERY_CREDENTIAL,
            |_| Ok::<_, ()>(STANDARD.encode([resolutions.fetch_add(1, Ordering::SeqCst) + 11; 32])),
        )
        .unwrap();
        adapter
            .execute_with_schema(
                "SELECT c.id FROM orders c",
                &BoundParameters::default(),
                &support::query_identity(),
                limits(),
                &schema,
            )
            .await
            .unwrap();
    }
    assert_eq!(resolutions.load(Ordering::SeqCst), 2);
    for (request, key) in fixture.requests().iter().zip([11_u8, 12]) {
        let header = request.header("authorization").unwrap();
        let url = reqwest::Url::parse(&format!("http://localhost/?auth={header}")).unwrap();
        let decoded = url.query_pairs().next().unwrap().1;
        let signature = STANDARD
            .decode(decoded.strip_prefix("type=master&ver=1.0&sig=").unwrap())
            .unwrap();
        let date = request.header("x-ms-date").unwrap().to_ascii_lowercase();
        let payload = format!("post\ndocs\ndbs/{DATABASE}/colls/{CONTAINER}\n{date}\n\n");
        let signing_key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &[key; 32]);
        assert!(ring::hmac::verify(&signing_key, payload.as_bytes(), &signature).is_ok());
    }
}

#[test]
fn azure_class_client_uses_resolved_access_token_without_ambient_identity() {
    let mut declaration = support::query_source(source("http://127.0.0.1:1234", true));
    declaration.spec.connection.remove("emulatorEndpoint");
    declaration
        .spec
        .connection
        .insert("account".into(), json!("fictional-cosmos"));
    declaration
        .spec
        .connection
        .insert("auth".into(), json!("managed_identity"));
    declaration.spec.egress.allow_hosts = vec!["fictional-cosmos.documents.azure.com".into()];
    declaration.spec.egress.allow_private_ranges = false;
    let adapter = CosmosAdapter::from_source_for_class(
        &declaration,
        support::QUERY_CLASS,
        support::QUERY_CREDENTIAL,
        |_| Ok::<_, ()>("fictional-access-token".to_string()),
    )
    .unwrap();
    assert!(!format!("{adapter:?}").contains("fictional-access-token"));
}

#[tokio::test]
async fn cross_partition_ordering_is_refused_before_querying_documents() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule};
    let fixture = Fixture::open(vec![]).await;
    let adapter = support::query_client(&source(&fixture.origin, false)).unwrap();
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let refusal = adapter
        .execute_with_schema(
            "SELECT c.id FROM orders c ORDER BY c.id",
            &BoundParameters::default(),
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(refusal.code, "not_covered");
    assert!(refusal.message.contains("cross-partition ORDER BY"));
    assert!(fixture.requests().is_empty());
}

#[tokio::test]
async fn cross_partition_queries_read_every_page_and_require_session_tokens() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule};
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let unpartitioned = Fixture::open(vec![
        Reply::page(&[r#"{"id":"a"}"#], Some(PAGE_TOKEN)),
        Reply::page(&[r#"{"id":"b"}"#], None),
    ])
    .await;
    let adapter = support::query_client(&source(&unpartitioned.origin, false)).unwrap();
    let result = adapter
        .execute_with_schema(
            "SELECT c.id FROM orders c",
            &BoundParameters::default(),
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    assert_eq!(result.result.rows.len(), 2);
    let requests = unpartitioned.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        requests[0].header("x-ms-documentdb-query-enablecrosspartition"),
        Some("true")
    );
    assert_eq!(requests[1].header("x-ms-continuation"), Some(PAGE_TOKEN));

    let fixture = Fixture::open(vec![Reply::page(&[r#"{"id":"a"}"#], None)]).await;
    fixture.state.omit_session.store(true, Ordering::Relaxed);
    let adapter = support::query_client(&source(&fixture.origin, true)).unwrap();
    let refusal = adapter
        .execute_with_schema(
            "SELECT c.id FROM orders c",
            &BoundParameters::default(),
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(refusal.code, "partial_result");
    fixture.requests();
}

#[tokio::test]
async fn schema_aware_queries_report_configured_strong_consistency() {
    use munarium_matrix_core::{Column, ColumnType, ResultSchema, RowIdRule};
    let fixture = Fixture::open(vec![Reply::page(&[r#"{"id":"a"}"#], None)]).await;
    fixture.state.omit_session.store(true, Ordering::Relaxed);
    let mut declaration = source(&fixture.origin, true);
    declaration
        .spec
        .connection
        .insert("queryConsistency".into(), json!("strong"));
    let adapter = support::query_client(&declaration).unwrap();
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let result = adapter
        .execute_with_schema(
            "SELECT c.id FROM orders c",
            &BoundParameters::default(),
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    assert_eq!(
        result.isolation.as_deref(),
        Some("strong consistency requested; no snapshot isolation")
    );
    let requests = fixture.requests();
    assert_eq!(requests[0].header("x-ms-consistency-level"), Some("Strong"));
    declaration
        .spec
        .connection
        .insert("queryConsistency".into(), json!("eventual"));
    assert!(support::query_client(&declaration).is_err());
}

#[tokio::test]
async fn rejects_policy_delegation_and_discloses_unsupported_sync_declarations() {
    let fixture = Fixture::open(vec![]).await;
    let valid = source(&fixture.origin, true);
    let mut classified = valid.clone();
    classified.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
    let refused = CosmosAdapter::from_source(&classified, |_| -> Result<String, ()> {
        panic!("a refused policy must not resolve credentials")
    })
    .unwrap_err();
    assert_eq!(refused.code, "policy_delegation_unavailable");

    let mut multiple = valid.clone();
    let class = munarium_matrix_types::assets::AuthorizationClassSpec {
        name: "restricted".into(),
        access_level: 2,
        compartments: vec!["sales".into()],
        credential_ref: None,
    };
    multiple.spec.authorization.classes = vec![class.clone(), class.clone()];
    assert_eq!(
        CosmosAdapter::from_source(&multiple, |_| Ok::<_, ()>(fictional_key()))
            .unwrap_err()
            .code,
        "policy_delegation_unavailable"
    );
    multiple.spec.authorization.classes = vec![class];
    multiple.spec.authorization.classes[0].credential_ref = Some("env:CLASS_IDENTITY".into());
    assert_eq!(
        CosmosAdapter::from_source(&multiple, |_| Ok::<_, ()>(fictional_key()))
            .unwrap_err()
            .code,
        "policy_delegation_unavailable"
    );

    let mut row_policy = valid.clone();
    row_policy.spec.role.must_be.subject_to_row_security = true;
    let refused =
        CosmosAdapter::from_source(&row_policy, |_| Ok::<_, ()>(fictional_key())).unwrap_err();
    assert_eq!(refused.code, "policy_delegation_unavailable");

    let mut snapshot = valid.clone();
    snapshot.spec.snapshot = Some(SnapshotSpec {
        kind: "source_snapshot".into(),
        replay_level: "source_time_travel".into(),
    });
    let refused =
        CosmosAdapter::from_source(&snapshot, |_| Ok::<_, ()>(fictional_key())).unwrap_err();
    assert_eq!(refused.code, "not_covered");
    assert!(refused.message.contains("snapshot marker"));

    let mut duplicate_key = valid.clone();
    duplicate_key
        .spec
        .sync
        .as_mut()
        .unwrap()
        .entity
        .key
        .push("id".into());
    let refused =
        CosmosAdapter::from_source(&duplicate_key, |_| Ok::<_, ()>(fictional_key())).unwrap_err();
    assert_eq!(refused.code, "not_covered");
    assert!(refused
        .message
        .contains("must occur once in the entity key"));

    for deletes in [
        DeleteSemantics::Hard,
        DeleteSemantics::Soft {
            column: "removed".into(),
        },
    ] {
        let mut deletion = valid.clone();
        deletion.spec.sync.as_mut().unwrap().deletes = Some(deletes);
        let refused =
            CosmosAdapter::from_source(&deletion, |_| Ok::<_, ()>(fictional_key())).unwrap_err();
        assert_eq!(refused.code, "not_covered");
        assert!(refused.message.contains("cannot detect deletions"));
    }

    let adapter = CosmosAdapter::from_source(&valid, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = valid.spec.sync.unwrap();
    let mut delegated = identity();
    delegated.credential_ref = Some("env:FIXTURE_OTHER_PRINCIPAL".into());
    let refused = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &delegated,
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "policy_delegation_unavailable");
    assert!(fixture.requests().is_empty());
}

#[tokio::test]
async fn refuses_container_and_partition_scope_mismatches_before_querying_documents() {
    let cases = [
        (
            true,
            "elsewhere",
            vec!["/region"],
            "container or partition definition",
        ),
        (
            true,
            CONTAINER,
            vec!["/region", "/tenant"],
            "every component",
        ),
        (false, CONTAINER, vec!["/tenant"], "in sync.entity.key"),
    ];
    for (partition, id, paths, reason) in cases {
        let fixture =
            Fixture::with_metadata(vec![], json!({"id":id,"partitionKey":{"paths":paths}})).await;
        let source = source(&fixture.origin, partition);
        let adapter =
            CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
        let sync = source.spec.sync.unwrap();
        let refused = adapter
            .read_batch(
                CONTAINER,
                &sync.projection,
                &start(),
                ReadMode::of(SyncMode::Snapshot),
                &identity(),
                limits(),
            )
            .await
            .unwrap_err();
        assert_eq!(refused.code, "not_covered");
        assert!(refused.message.contains(reason), "{refused}");
        assert!(fixture.requests().is_empty());
    }
}

#[tokio::test]
async fn custom_watermark_without_tie_break_sees_missing_fields_and_keeps_ties_together() {
    let fixture = Fixture::open(vec![
        Reply::page(
            &[r#"{"p0":"missing","p1":"west","p2":100,"p4":1,"p5":null}"#],
            None,
        ),
        Reply::page(&[ROW_FIRST], Some(PAGE_TOKEN)),
        Reply::page(&[ROW_MIDDLE], None),
        Reply::page(
            &[
                r#"{"p0":"z","p1":"west","p2":200,"p3":7,"p4":1,"p5":null}"#,
                ROW_FIRST,
            ],
            None,
        ),
    ])
    .await;
    let mut source = source(&fixture.origin, true);
    let spec = source
        .spec
        .sync
        .as_mut()
        .unwrap()
        .watermark
        .as_mut()
        .unwrap();
    spec.column = "units".into();
    spec.inclusive = true;
    spec.tie_break = None;
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let read = ReadMode::watermark(sync.watermark.as_ref().unwrap());
    let mut anchor = start();
    anchor.watermark = Some("5".into());
    let refused = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &anchor,
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "not_covered");
    assert!(refused.message.contains("attribute 'units' is missing"));
    let mut tiny = limits();
    tiny.max_rows = 1;
    let refused = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &anchor,
            read,
            &identity(),
            tiny,
        )
        .await
        .unwrap_err();
    assert_eq!(refused.code, "result_too_large");
    let batch = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &anchor,
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert_eq!(batch.records.len(), 2);
    let checkpoint = batch.next_checkpoint.unwrap();
    assert_eq!(checkpoint.watermark.as_deref(), Some("7"));
    assert!(checkpoint.tie_break.is_none());
    let requests = fixture.requests();
    let query = requests[0].body["query"].as_str().unwrap();
    assert!(query.contains(r#"NOT IS_NUMBER(c["units"])"#));
    assert!(!query.contains("ORDER BY"));
}

#[tokio::test]
async fn ordered_read_returns_max_rows_and_resumes_from_the_last_kept_pair() {
    let fixture = Fixture::open(vec![
        Reply::page(&[ROW_FIRST, ROW_MIDDLE], Some(PAGE_TOKEN)),
        Reply::page(&[ROW_HIGH], None),
        Reply::page(&[ROW_HIGH], None),
        Reply::page(&[ROW_MIDDLE], Some(PAGE_TOKEN)),
        Reply::page(&[ROW_HIGH], None),
    ])
    .await;
    let source = source(&fixture.origin, true);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let read = ReadMode::watermark(sync.watermark.as_ref().unwrap());
    let mut budget = limits();
    budget.max_rows = 2;
    let first = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            budget,
        )
        .await
        .unwrap();
    assert_eq!(
        first
            .records
            .iter()
            .map(|record| record.row_key.as_str())
            .collect::<Vec<_>>(),
        ["a", "m"]
    );
    assert_eq!(first.excluded, 1);
    let checkpoint = first.next_checkpoint.unwrap();
    assert_eq!(checkpoint.watermark.as_deref(), Some("150"));
    assert_eq!(checkpoint.tie_break.as_deref(), Some("m"));
    let second = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &checkpoint,
            read,
            &identity(),
            budget,
        )
        .await
        .unwrap();
    assert_eq!(second.records[0].row_key, "z");
    assert_eq!(second.excluded, 0);
    let mut inclusive = sync.watermark.unwrap();
    inclusive.inclusive = true;
    budget.max_rows = 1;
    let stalled = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &checkpoint,
            ReadMode::watermark(&inclusive),
            &identity(),
            budget,
        )
        .await
        .unwrap_err();
    assert_eq!(stalled.code, "result_too_large");
    assert!(stalled
        .message
        .contains("inclusive boundary and a new position"));
    let requests = fixture.requests();
    assert_eq!(requests[0].header("x-ms-max-item-count"), Some("2"));
    assert_eq!(requests[1].header("x-ms-max-item-count"), Some("1"));
    assert_eq!(requests[1].header("x-ms-continuation"), Some(PAGE_TOKEN));
    assert!(requests[2].header("x-ms-continuation").is_none());
    assert_eq!(
        requests[2].body["parameters"],
        json!([{"name":"@tieBreak","value":"m"},{"name":"@watermark","value":150}])
    );
}

#[tokio::test]
async fn refuses_duplicate_record_keys_and_duplicate_watermark_pairs_at_the_cutoff() {
    let fixture = Fixture::open(vec![
        Reply::page(&[ROW_FIRST, ROW_FIRST], None),
        Reply::page(&[ROW_FIRST], Some(PAGE_TOKEN)),
        Reply::page(
            &[r#"{"p0":"b","p1":"west","p2":100,"p3":5,"p4":1,"p5":null}"#],
            None,
        ),
    ])
    .await;
    let mut source = source(&fixture.origin, true);
    source
        .spec
        .sync
        .as_mut()
        .unwrap()
        .watermark
        .as_mut()
        .unwrap()
        .tie_break = Some("region".into());
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let duplicate = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(duplicate.code, "partial_result");
    assert!(duplicate.message.contains("repeated record identity"));

    let mut budget = limits();
    budget.max_rows = 1;
    let tied = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            ReadMode::watermark(sync.watermark.as_ref().unwrap()),
            &identity(),
            budget,
        )
        .await
        .unwrap_err();
    assert_eq!(tied.code, "not_covered");
    assert!(tied.message.contains("repeated watermark pair"));
    assert_eq!(fixture.requests().len(), 3);
}

#[tokio::test]
async fn cross_partition_watermark_drains_empty_pages_and_retries_without_advancing_early() {
    let fixture = Fixture::open(vec![
        Reply::page(&[], Some(PAGE_TOKEN)),
        Reply::throttled("30"),
        Reply::page(&[ROW_HIGH, ROW_LOW], None),
        Reply::page(&[], None),
    ])
    .await;
    let source = source(&fixture.origin, false);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let wm = ReadMode::watermark(sync.watermark.as_ref().unwrap());
    let batch = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            wm,
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert_eq!(batch.records.len(), 2);
    assert_eq!(batch.excluded, 0);
    assert_eq!(batch.snapshot_marker, None);
    assert_eq!(batch.records[0].row_key, "z~west");
    assert_eq!(
        batch.records[0].cells[3].canonical_text().as_deref(),
        Some("9007199254740993")
    );
    assert_eq!(
        batch.records[1].cells[3].canonical_text().as_deref(),
        Some("-9007199254740993")
    );
    assert_eq!(
        batch.records[0].cells[4].canonical_text().as_deref(),
        Some("0.1234567890123456789012345678")
    );
    assert_eq!(
        batch.records[1].cells[4].canonical_text().as_deref(),
        Some("0.0120000000000000000000000000")
    );
    assert!(batch.records[0].cells[5].is_null());
    let next = batch.next_checkpoint.unwrap();
    assert_eq!(next.watermark.as_deref(), Some("200"));
    assert_eq!(next.tie_break.as_deref(), Some("z"));
    assert!(next.event_position.is_none());
    let exhausted = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &next,
            wm,
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert!(exhausted.records.is_empty() && exhausted.next_checkpoint.is_none());

    let requests = fixture.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(
        requests[0].body["query"],
        r#"SELECT c["id"] AS p0, c["region"] AS p1, c["_ts"] AS p2, c["units"] AS p3, c["amount"] AS p4, c["active"] AS p5 FROM c"#
    );
    assert_eq!(requests[0].body["parameters"], json!([]));
    for request in &requests {
        assert_eq!(
            request.header("x-ms-documentdb-query-enablecrosspartition"),
            Some("true")
        );
        assert!(request.header("x-ms-documentdb-partitionkey").is_none());
    }
    assert_eq!(requests[1].header("x-ms-continuation"), Some(PAGE_TOKEN));
    assert_eq!(requests[2].header("x-ms-continuation"), Some(PAGE_TOKEN));
    assert_eq!(
        requests[2].header("x-ms-session-token"),
        Some(SESSION_TOKEN)
    );
    assert_eq!(requests[1].body, requests[2].body);
    assert!(requests[2].at.duration_since(requests[1].at) >= Duration::from_millis(30));
    assert_eq!(
        requests[3].body["parameters"],
        json!([{"name":"@tieBreak","value":"z"},{"name":"@watermark","value":200}])
    );
    assert!(requests[3].body["query"]
        .as_str()
        .unwrap()
        .contains(r#"c["_ts"] > @watermark"#));
}

#[tokio::test]
async fn partition_read_uses_declared_order_and_binds_hostile_checkpoint_text() {
    let fixture = Fixture::open(vec![Reply::page(&[ROW_HIGH], None)]).await;
    let mut source = source(&fixture.origin, true);
    let sync = source.spec.sync.as_mut().unwrap();
    let spec = sync.watermark.as_mut().unwrap();
    spec.column = "region".into();
    spec.inclusive = true;
    let mut checkpoint = start();
    let position = r#"" OR true --"#;
    checkpoint.watermark = Some(position.into());
    checkpoint.tie_break = Some("a".into());
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let batch = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &checkpoint,
            ReadMode::watermark(sync.watermark.as_ref().unwrap()),
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert_eq!(
        batch.next_checkpoint.unwrap().watermark.as_deref(),
        Some("west")
    );
    let requests = fixture.requests();
    let request = &requests[0];
    assert_eq!(
        request.header("x-ms-documentdb-partitionkey"),
        Some(r#"["west"]"#)
    );
    assert!(request
        .header("x-ms-documentdb-query-enablecrosspartition")
        .is_none());
    let query = request.body["query"].as_str().unwrap();
    assert!(query.ends_with(r#"ORDER BY c["region"] ASC, c["id"] ASC"#));
    assert!(query.contains(r#"c["id"] >= @tieBreak"#));
    assert!(!query.contains(position));
    assert_eq!(request.body["parameters"][1]["value"], position);
}

#[tokio::test]
async fn missing_composite_index_is_a_typed_refusal_with_the_declared_index_paths() {
    let bad_request = |message: &str| Reply {
        status: StatusCode::BAD_REQUEST,
        body: json!({"code":"BadRequest","message":message}).to_string(),
        continuation: None,
        retry_after: None,
    };
    let missing = "The order by query does not have a corresponding composite index that it can be served from. Fixture upstream details.";
    let fixture = Fixture::open(vec![
        bad_request(missing),
        bad_request("Invalid query syntax"),
        bad_request(missing),
    ])
    .await;
    let mut doc = source(&fixture.origin, true);
    doc.spec
        .sync
        .as_mut()
        .unwrap()
        .watermark
        .as_mut()
        .unwrap()
        .column = "units".into();
    let adapter = CosmosAdapter::from_source(&doc, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = doc.spec.sync.unwrap();
    let watermark = ReadMode::watermark(sync.watermark.as_ref().unwrap());
    let refusal = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            watermark,
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(refusal.code, "not_covered");
    assert!(refusal
        .message
        .contains("composite index (/units ASC, /id ASC)"));
    assert!(!format!("{refusal:?}").contains("upstream details"));

    for read in [watermark, ReadMode::of(SyncMode::Snapshot)] {
        let refusal = adapter
            .read_batch(
                CONTAINER,
                &sync.projection,
                &start(),
                read,
                &identity(),
                limits(),
            )
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "source_unavailable");
        assert!(refusal.message.contains("HTTP 400"));
    }
    let requests = fixture.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[0].body.as_object().unwrap().len(), 2);
}

#[tokio::test]
async fn names_missing_and_mismatched_attributes_and_refuses_mode_b() {
    let fixture = Fixture::open(vec![
        Reply::page(
            &[r#"{"p0":"z","p1":"west","p2":200,"p3":1,"p4":0.1}"#],
            None,
        ),
        Reply::page(
            &[r#"{"p0":"z","p1":"west","p2":200,"p3":{"amount":1},"p4":0.1,"p5":null}"#],
            None,
        ),
        Reply::page(
            &[r#"{"p0":"z","p1":"west","p2":200,"p3":null,"p4":0.1,"p5":null}"#],
            None,
        ),
    ])
    .await;
    let source = source(&fixture.origin, true);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    for attribute in ["active", "units", "units"] {
        let refusal = adapter
            .read_batch(
                CONTAINER,
                &sync.projection,
                &start(),
                ReadMode::of(SyncMode::Snapshot),
                &identity(),
                limits(),
            )
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "not_covered");
        assert!(refusal.message.contains(attribute));
    }
    assert!(adapter.capabilities().query_contracts);
    assert!(adapter.capabilities().snapshot_marker.is_none());
    assert_eq!(
        adapter
            .execute(
                "SELECT * FROM c",
                &BoundParameters::default(),
                &identity(),
                limits()
            )
            .await
            .unwrap_err()
            .code,
        "not_covered"
    );
    let absent = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            ReadMode::of(SyncMode::Watermark),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert!(absent.message.contains("watermark"));
    fixture.requests();
}

#[tokio::test]
async fn refuses_incomplete_windows_and_bounds_throttling() {
    let fixture = Fixture::open(vec![
        Reply::page(&[ROW_HIGH], Some(PAGE_TOKEN)),
        Reply::page(&[ROW_LOW], None),
        Reply::throttled("0"),
        Reply::throttled("0"),
        Reply::throttled("0"),
        Reply::throttled("0"),
        Reply::throttled("9000"),
        Reply::page(&[], Some(PAGE_TOKEN)),
        Reply::page(&[], Some(PAGE_TOKEN)),
    ])
    .await;
    let source = source(&fixture.origin, false);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = source.spec.sync.unwrap();
    let mut limit = limits();
    limit.max_rows = 1;
    let read = ReadMode::of(SyncMode::Snapshot);
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            limit,
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "result_too_large");
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.retry_after_seconds, Some(0));
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.retry_after_seconds, Some(9));
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "partial_result");
    assert_eq!(fixture.requests().len(), 9);
}

#[tokio::test]
async fn schema_fingerprint_covers_scale_and_nullability() {
    let fixture = Fixture::open(vec![]).await;
    let mut source = source(&fixture.origin, true);
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let (posture, original) = adapter.introspect().await.unwrap();
    assert_eq!(posture.checks.len(), 1);
    assert_eq!(original.tables[0].columns.len(), 6);
    source.spec.connection["columns"][4]["scale"] = json!(20);
    let modified = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key()))
        .unwrap()
        .introspect()
        .await
        .unwrap()
        .1;
    assert_ne!(original.fingerprint, modified.fingerprint);
    source.spec.connection["columns"][5]["nullable"] = json!(false);
    let modified_null = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key()))
        .unwrap()
        .introspect()
        .await
        .unwrap()
        .1;
    assert_ne!(modified.fingerprint, modified_null.fingerprint);
}

#[tokio::test]
async fn rejects_egress_before_resolution_and_redacts_failures() {
    let fixture = Fixture::open(vec![Reply {
        status: StatusCode::UNAUTHORIZED,
        body: "fixture credential from upstream".into(),
        continuation: None,
        retry_after: None,
    }])
    .await;
    let mut source = source(&fixture.origin, true);
    source.spec.egress.allow_hosts = vec!["example.com".into()];
    let err = CosmosAdapter::from_source(&source, |_| -> Result<String, ()> {
        panic!("secret resolver must not run")
    })
    .unwrap_err();
    assert_eq!(err.code, "egress_denied");
    source.spec.egress.allow_hosts = vec!["127.0.0.1".into()];
    let err = CosmosAdapter::from_source(&source, |_| {
        Err::<String, _>("fixture sensitive resolver error")
    })
    .unwrap_err();
    assert_eq!(err.code, "credential_unresolved");
    assert!(!format!("{err:?} {err}").contains("sensitive"));
    let err = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>("not base64 (fixture)".into()))
        .unwrap_err();
    assert!(!format!("{err:?} {err}").contains("(fixture)"));
    let adapter = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap();
    assert!(!format!("{adapter:?}").contains(&fictional_key()));
    let sync = source.spec.sync.unwrap();
    let err = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "policy_denied");
    assert!(!format!("{err:?} {err}").contains("from upstream"));
    fixture.requests();
}

#[test]
fn refuses_unmodelled_types_by_declared_name_and_remote_emulator_keys() {
    let mut source = source("http://127.0.0.1:8081", true);
    source.spec.connection["columns"][4]["type"] = json!("array");
    let err = CosmosAdapter::from_source(&source, |_| Ok::<_, ()>(fictional_key())).unwrap_err();
    assert!(err.message.contains("amount"));
    source.spec.connection["emulatorEndpoint"] = json!("https://example.com");
    source.spec.egress.allow_hosts = vec!["example.com".into()];
    let err = CosmosAdapter::from_source(&source, |_| -> Result<String, ()> {
        panic!("forbidden endpoint gets no key")
    })
    .unwrap_err();
    assert!(err.message.contains("loopback"));
}
