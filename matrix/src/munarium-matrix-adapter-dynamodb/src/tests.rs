// SPDX-License-Identifier: Apache-2.0
use super::*;
use axum::{
    body::Bytes,
    extract::State,
    http::{HeaderMap, Method, StatusCode, Uri},
    response::{IntoResponse, Response},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use munarium_matrix_adapter::Limits;
use munarium_matrix_core::{checkpoint::WatermarkSpec, Column, ColumnType, Value};
use serde_json::{json, Value as JsonValue};
use std::{collections::VecDeque, sync::Mutex};

fn egress() -> EgressSpec {
    EgressSpec {
        allow_hosts: vec!["127.0.0.1".into()],
        allow_private_ranges: true,
    }
}

fn attr(name: &str, kind: AttributeKind, ty: ColumnType) -> Attribute {
    Attribute {
        kind,
        column: Column::new(name, name, ty),
    }
}

fn config() -> DynamoConfig {
    use AttributeKind::{N, S};
    DynamoConfig {
        source_id: "fictional".into(),
        table: "Inventory".into(),
        region: "us-east-1".into(),
        key: vec!["id".into()],
        projection: vec![
            attr("id", S, ColumnType::String),
            attr("modified.on", N, ColumnType::Int64),
        ],
        consistent_read: true,
        fips: false,
        emulator_endpoint: None,
        watermark_lookback_seconds: 300,
        allow_max_observed_watermark: true,
        segments: 1,
        egress: egress(),
        role: RoleRequirements {
            read_only: false,
            not_owner: false,
            subject_to_row_security: false,
        },
    }
}

fn identity() -> EffectiveIdentity {
    EffectiveIdentity {
        class: None,
        credential_ref: None,
        principal: "aws-environment".into(),
    }
}

#[test]
fn local_emulator_requires_an_explicit_allowlisted_loopback_origin() {
    let valid = DynamoConfig {
        emulator_endpoint: Some("http://127.0.0.1:8000/".into()),
        ..config()
    };
    let adapter = DynamoAdapter::new(valid.clone()).unwrap();
    assert_eq!(adapter.transport.principal(), "dynamodb-local");
    for endpoint in [
        "http://192.0.2.1:8000/",
        "http://localhost:8000/",
        "http://127.1:8000/",
        "https://127.0.0.1:8000/",
        "http://127.0.0.1:8000/path",
        "http://127.0.0.1:8000/?target=elsewhere",
        "http://127.0.0.1:8000/#fragment",
        "http://user@127.0.0.1:8000/",
        "http://127.0.0.1/",
    ] {
        let mut changed = valid.clone();
        changed.emulator_endpoint = Some(endpoint.into());
        assert!(DynamoAdapter::new(changed).is_err(), "{endpoint}");
    }
    let mut changed = valid.clone();
    changed.egress.allow_private_ranges = false;
    assert!(DynamoAdapter::new(changed).is_err());
    let mut changed = valid.clone();
    changed.egress.allow_hosts.clear();
    assert!(DynamoAdapter::new(changed).is_err());
    let mut changed = valid;
    changed.fips = true;
    assert!(DynamoAdapter::new(changed).is_err());
}

#[test]
fn fictional_query_document_source_wires_the_adapter() {
    let yaml = include_str!("../../../fixtures/dynamodb-query-document/source.yaml");
    let munarium_matrix_types::Asset::DataSource(source) =
        munarium_matrix_types::parse_asset(yaml).unwrap()
    else {
        panic!("data source");
    };
    let _: Connection =
        serde_json::from_value(serde_json::Value::Object(source.spec.connection.clone())).unwrap();
    DynamoConfig::from_data_source(&source).unwrap();
}

#[test]
fn class_query_configuration_requires_a_declared_unambiguous_credential() {
    let yaml = include_str!("../../../fixtures/dynamodb-query-document/source.yaml");
    let munarium_matrix_types::Asset::DataSource(mut source) =
        munarium_matrix_types::parse_asset(yaml).unwrap()
    else {
        panic!("data source");
    };
    source.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
    source.spec.authorization.classes[0].name = "low".into();
    source.spec.authorization.classes[0].credential_ref = Some("env:LOW_CLASS".into());
    let mut high = source.spec.authorization.classes[0].clone();
    high.name = "high".into();
    high.credential_ref = Some("env:HIGH_CLASS".into());
    source.spec.authorization.classes.push(high);
    assert!(DynamoConfig::from_data_source(&source).is_err());
    assert!(DynamoConfig::from_data_source_for_class(&source, "low", "env:LOW_CLASS").is_ok());
    assert!(DynamoConfig::from_data_source_for_class(&source, "high", "env:HIGH_CLASS").is_ok());
    for (class, reference) in [
        ("low", "env:HIGH_CLASS"),
        ("missing", "env:LOW_CLASS"),
        ("low", ""),
    ] {
        assert!(matches!(
            DynamoConfig::from_data_source_for_class(&source, class, reference),
            Err(refusal) if refusal.code == "policy_delegation_unavailable"
        ));
    }
    source.spec.authorization.classes[1].name = "low".into();
    assert!(DynamoConfig::from_data_source_for_class(&source, "low", "env:LOW_CLASS").is_err());
}

fn description() -> JsonValue {
    json!({"Table": {
        "TableName": "Inventory", "TableStatus": "ACTIVE", "TableId": "test-table", "CreationDateTime": 1730000000.0,
        "KeySchema": [{"AttributeName": "id", "KeyType": "HASH"}],
        "AttributeDefinitions": [{"AttributeName": "id", "AttributeType": "S"}]
    }})
}

fn request() -> JsonValue {
    json!({
        "TableName": "Inventory", "ConsistentRead": true, "Limit": 2,
        "ReturnConsumedCapacity": "TOTAL",
        "ProjectionExpression": "#p0, #p1",
        "ExpressionAttributeNames": {"#p0":"id","#p1":"modified.on"}
    })
}

fn page(items: &[(&str, i64)], scanned: u64, next: Option<&str>) -> JsonValue {
    let mut body = json!({
        "Items": items.iter().map(|(id, n)| json!({"id":{"S": id}, "modified.on":{"N": n.to_string()}})).collect::<Vec<_>>(),
        "Count": items.len(), "ScannedCount": scanned,
    });
    if let Some(next) = next {
        body["LastEvaluatedKey"] = json!({"id":{"S":next}});
    }
    body
}

struct Step {
    target: &'static str,
    request: JsonValue,
    response: Response,
}

fn response(target: &'static str, request: JsonValue, response: JsonValue) -> Step {
    Step {
        target,
        request,
        response: Json(response).into_response(),
    }
}

fn describe_step() -> Step {
    response(
        "DynamoDB_20120810.DescribeTable",
        json!({"TableName":"Inventory"}),
        description(),
    )
}

fn scan_step(request: JsonValue, body: JsonValue) -> Step {
    response("DynamoDB_20120810.Scan", request, body)
}

struct Fake {
    endpoint: String,
    steps: Arc<Mutex<VecDeque<Step>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Fake {
    async fn new(steps: Vec<Step>) -> Self {
        async fn handle(
            State(steps): State<Arc<Mutex<VecDeque<Step>>>>,
            method: Method,
            uri: Uri,
            headers: HeaderMap,
            body: Bytes,
        ) -> Response {
            // STS and metadata credential requests have their own fakes.
            let target = headers["x-amz-target"].to_str().unwrap();
            assert!(
                method == Method::POST
                    && uri
                        .path_and_query()
                        .is_some_and(|path| path.as_str() == "/")
                    && matches!(
                        target,
                        "DynamoDB_20120810.DescribeTable"
                            | "DynamoDB_20120810.Scan"
                            | "DynamoDB_20120810.ExecuteStatement"
                    ),
                "unexpected DynamoDB operation {method} {uri} {target}"
            );
            assert_eq!(headers["content-type"], "application/x-amz-json-1.0");
            assert!(valid_fake_signature(&headers, &body));
            let body: JsonValue = serde_json::from_slice(&body).unwrap();
            let step = {
                let mut steps = steps.lock().unwrap();
                let index = steps
                    .iter()
                    .position(|step| step.target == target && step.request == body)
                    .unwrap_or_else(|| panic!("unexpected DynamoDB request body {body}"));
                steps.remove(index).unwrap()
            };
            if let Some(delay) = step.response.extensions().get::<std::time::Duration>() {
                tokio::time::sleep(*delay).await;
            }
            step.response
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}/", listener.local_addr().unwrap());
        let steps = Arc::new(Mutex::new(steps.into()));
        let app = Router::new().fallback(handle).with_state(steps.clone());
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            endpoint,
            steps,
            task,
        }
    }

    fn adapter(&self, config: DynamoConfig) -> DynamoAdapter {
        let transport = Transport::local(&self.endpoint, &config.egress).unwrap();
        DynamoAdapter::with_transport(config, transport).unwrap()
    }

    fn complete(&self) {
        assert_eq!(self.steps.lock().unwrap().len(), 0, "unused fake steps");
    }

    fn push(&self, step: Step) {
        self.steps.lock().unwrap().push_back(step);
    }
}

#[tokio::test]
async fn partiql_execution_binds_values_and_decodes_declared_schema() {
    use munarium_matrix_core::{ResultSchema, RowIdRule};
    let sql = "SELECT \"id\" FROM \"Inventory\" WHERE \"id\" = ?";
    let value = "customer'; DELETE FROM Inventory";
    let fake = Fake::new(vec![
        describe_step(),
        response(
            "DynamoDB_20120810.ExecuteStatement",
            json!({
                "Statement": sql, "ConsistentRead": true, "Limit": 1,
                "Parameters": [{"S": value}]
            }),
            json!({"Items": [{"id": {"S": value}}]}),
        ),
    ])
    .await;
    let adapter = fake.adapter(config());
    let parameters = BoundParameters {
        positional: vec![Value::String(value.into())],
        index: [("id".into(), 0)].into_iter().collect(),
    };
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let result = adapter
        .execute_with_schema(
            sql,
            &parameters,
            &identity(),
            Limits {
                max_rows: 10,
                max_bytes: 10000,
                timeout_ms: 10000,
            },
            &schema,
        )
        .await
        .unwrap();
    assert_eq!(
        result.result.rows[0].cells,
        vec![Value::String(value.into())]
    );
    assert!(result.isolation.unwrap().contains("no snapshot isolation"));
    assert!(result.snapshot_marker.is_none());
    fake.complete();
}

#[tokio::test]
async fn partiql_execution_resumes_empty_pages_and_refuses_unresumable_keys() {
    use munarium_matrix_core::{ResultSchema, RowIdRule};
    let sql = "SELECT \"id\" FROM \"Inventory\" WHERE \"id\" = ?";
    let request = json!({"Statement": sql, "ConsistentRead": true, "Limit": 1, "Parameters": [{"S": "item"}]});
    let mut next = request.clone();
    next["NextToken"] = json!("next-page");
    let fake = Fake::new(vec![
        describe_step(),
        response(
            "DynamoDB_20120810.ExecuteStatement",
            request.clone(),
            json!({"Items": [], "NextToken": "next-page"}),
        ),
        response(
            "DynamoDB_20120810.ExecuteStatement",
            next,
            json!({"Items": [{"id": {"S": "item"}}]}),
        ),
        response(
            "DynamoDB_20120810.ExecuteStatement",
            request,
            json!({"Items": [], "LastEvaluatedKey": {"id": {"S": "item"}}}),
        ),
    ])
    .await;
    let adapter = fake.adapter(config());
    let parameters = BoundParameters {
        positional: vec![Value::String("item".into())],
        index: [("id".into(), 0)].into_iter().collect(),
    };
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let limits = Limits {
        max_rows: 10,
        max_bytes: 10000,
        timeout_ms: 10000,
    };
    let result = adapter
        .execute_with_schema(sql, &parameters, &identity(), limits, &schema)
        .await
        .unwrap();
    assert_eq!(result.result.rows.len(), 1);
    let refusal = adapter
        .execute_with_schema(sql, &parameters, &identity(), limits, &schema)
        .await
        .unwrap_err();
    assert_eq!(refusal.code, "partial_result");
    fake.complete();
}

#[tokio::test]
async fn partiql_execution_refuses_statements_outside_the_configured_scope() {
    use munarium_matrix_core::{ResultSchema, RowIdRule};
    let fake = Fake::new(vec![]).await;
    let adapter = fake.adapter(config());
    let params = BoundParameters {
        positional: vec![Value::String("item".into())],
        index: [("id".into(), 0)].into_iter().collect(),
    };
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let limits = Limits {
        max_rows: 10,
        max_bytes: 10000,
        timeout_ms: 10000,
    };
    for statement in [
        "DELETE FROM \"Inventory\" WHERE \"id\" = ?",
        "SELECT \"id\" FROM \"Other\" WHERE \"id\" = ?",
        "SELECT \"id\" FROM \"Inventory\" WHERE \"missing\" = ?",
        "SELECT \"id\" FROM \"Inventory\" WHERE \"id\" = ?; DELETE FROM \"Inventory\"",
    ] {
        assert!(
            adapter
                .execute_with_schema(statement, &params, &identity(), limits, &schema)
                .await
                .is_err(),
            "{statement}"
        );
    }
    fake.complete();
}

#[tokio::test]
async fn verified_partiql_question_runs_through_worker_and_seals_evidence() {
    use munarium_matrix_core::AuthorizationClass;
    use munarium_matrix_server_client::MockServer;
    use munarium_matrix_workers::{verify_with_fingerprint, ExecuteContext};

    let yaml = r#"
apiVersion: munarium.ioka.io/v1
kind: QueryContract
metadata: { name: customer-query, version: 1 }
spec:
  source: fictional
  parameters:
    customer: { type: string, required: true }
  statementByDialect:
    dynamodb-partiql:
      inline: 'SELECT id FROM Inventory WHERE id = :customer'
  reads:
    tables: [Inventory]
    columns: [id]
  result:
    columns:
      id: { type: string, key: true }
    columnOrder: [id]
  verifiedQuestions:
    - question: customer exists
      parameters: { customer: customer-1 }
      expect: { rows: 1 }
"#;
    let munarium_matrix_types::Asset::QueryContract(contract) =
        munarium_matrix_types::parse_asset(yaml).unwrap()
    else {
        panic!("contract fixture");
    };
    assert!(munarium_matrix_types::validate::is_valid(
        &munarium_matrix_types::validate::validate_query_contract(&contract)
    ));
    let sql = "SELECT \"id\" FROM \"Inventory\" WHERE \"id\" = ?";
    let fake = Fake::new(vec![
        describe_step(),
        response(
            "DynamoDB_20120810.ExecuteStatement",
            json!({
                "Statement":sql, "Parameters":[{"S":"customer-1"}], "ConsistentRead":true, "Limit":1
            }),
            json!({"Items":[{"id":{"S":"customer-1"}}]}),
        ),
    ])
    .await;
    let adapter = fake.adapter(config());
    let server = MockServer::new();
    let identity = identity();
    let domains = std::collections::BTreeMap::new();
    let ctx = ExecuteContext {
        source_id: "fictional",
        source_version: 1,
        dialect: "dynamodb-partiql",
        pinned_domains: &domains,
        identity: &identity,
        authorization_class: AuthorizationClass::default(),
        source_limits: Limits {
            max_rows: 10,
            max_bytes: 100_000,
            timeout_ms: 10_000,
        },
    };
    let (results, fingerprint) =
        verify_with_fingerprint(&adapter, &server, &contract, "fixture-tenant", &ctx)
            .await
            .unwrap();
    assert_eq!(fingerprint, adapter.fingerprint.fingerprint);
    assert_eq!(results.len(), 1);
    assert!(results[0].ok, "{:?}", results[0].failures);
    assert_eq!(results[0].rows, Some(1));
    assert!(results[0].logical_result_hash.is_some());
    assert_eq!(server.evidence_count(), 1);
    fake.complete();
}

#[tokio::test]
async fn dynamodb_declared_projection_changes_the_schema_fingerprint() {
    let fake = Fake::new(vec![]).await;
    let original = config();
    let baseline = fake
        .adapter(original.clone())
        .fingerprint
        .fingerprint
        .clone();
    let mut changed = original;
    changed.projection[1].column.nullable = true;
    let revised = fake.adapter(changed).fingerprint.fingerprint.clone();
    assert_ne!(baseline, revised);
    fake.complete();
}

// Verify the raw HTTP body and request headers independently of production's
// ring signer. The two signers share neither key derivation nor canonicalizer.
fn valid_fake_signature(headers: &HeaderMap, body: &[u8]) -> bool {
    valid_signature_for(headers, body, "FictionalLocalKey", "local-emulator-only")
}

fn valid_signature_for(headers: &HeaderMap, body: &[u8], access: &str, secret: &str) -> bool {
    fn mac(key: &[u8], message: &[u8]) -> [u8; 32] {
        let mut inner_pad = [0x36; 64];
        let mut outer_pad = [0x5c; 64];
        for (i, byte) in key.iter().enumerate() {
            inner_pad[i] ^= byte;
            outer_pad[i] ^= byte;
        }
        let inner = Sha256::new()
            .chain_update(inner_pad)
            .chain_update(message)
            .finalize();
        Sha256::new()
            .chain_update(outer_pad)
            .chain_update(inner)
            .finalize()
            .into()
    }
    let header = |name: &str| headers.get(name).unwrap().to_str().unwrap();
    let date = header("x-amz-date");
    let ordered = "content-type;host;x-amz-date;x-amz-target";
    let fields = ordered
        .split(';')
        .map(|name| format!("{name}:{}\n", header(name)))
        .collect::<String>();
    let canonical = format!(
        "POST\n/\n\n{fields}\n{ordered}\n{}",
        hex::encode(Sha256::digest(body))
    );
    let scope = format!("{}/us-east-1/dynamodb/aws4_request", &date[..8]);
    let text = format!(
        "AWS4-HMAC-SHA256\n{date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical))
    );
    let day = mac(format!("AWS4{secret}").as_bytes(), &date.as_bytes()[..8]);
    let region = mac(&day, b"us-east-1");
    let service = mac(&region, b"dynamodb");
    let signing = mac(&service, b"aws4_request");
    let expected = hex::encode(mac(&signing, text.as_bytes()));
    header("authorization") == format!("AWS4-HMAC-SHA256 Credential={access}/{scope}, SignedHeaders={ordered}, Signature={expected}")
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn start() -> Checkpoint {
    Checkpoint::start("fictional", "Inventory", "1")
}

#[tokio::test]
async fn table_arn_is_scoped_and_describe_checks_readable_status() {
    let arn = "arn:aws:dynamodb:us-east-1:000000000000:table/Inventory";
    let mut described = description();
    described["Table"]["TableArn"] = json!(arn);
    described["Table"]["TableStatus"] = json!("CREATING");
    let target = "DynamoDB_20120810.DescribeTable";
    let describe_arn = json!({"TableName":arn});
    let mut mismatch = described.clone();
    mismatch["Table"]["TableStatus"] = json!("ACTIVE");
    mismatch["Table"]["TableArn"] =
        json!("arn:aws:dynamodb:us-east-1:000000000001:table/Inventory");
    let unreadable_status = response(target, describe_arn.clone(), described.clone());
    described["Table"]["TableStatus"] = json!("UPDATING");
    let fake = Fake::new(vec![
        unreadable_status,
        response(target, describe_arn.clone(), mismatch),
        response(target, describe_arn.clone(), described),
    ])
    .await;
    let adapter = fake.adapter(DynamoConfig {
        table: arn.into(),
        ..config()
    });
    let error = adapter.introspect().await.unwrap_err();
    assert_eq!(error.code, "not_covered");
    assert!(error.message.contains(arn));
    assert_eq!(
        adapter.introspect().await.unwrap_err().code,
        "result_not_identifiable"
    );
    assert!(adapter.introspect().await.is_ok());
    let mut scan = request();
    scan["TableName"] = json!(arn);
    fake.push(scan_step(scan, page(&[("a", 1)], 1, None)));
    assert_eq!(
        read_limited(
            &adapter,
            &Checkpoint::start("fictional", arn, "1"),
            limits()
        )
        .await
        .unwrap()
        .records
        .len(),
        1
    );
    for invalid in [
        "arn:aws-cn:dynamodb:us-east-1:000000000000:table/Inventory",
        "arn:aws:dynamodb:us-east-2:000000000000:table/Inventory",
        "arn:aws:dynamodb:us-east-1:000000000000:table/Inventory/index/change",
    ] {
        assert!(DynamoAdapter::with_transport(
            DynamoConfig {
                table: invalid.into(),
                ..config()
            },
            Transport::local(&fake.endpoint, &egress()).unwrap()
        )
        .is_err());
    }
    fake.complete();
}

#[tokio::test]
async fn aliases_are_counted_toward_the_four_kib_projection_limit() {
    let fake = Fake::new(vec![]).await;
    let mut config = config();
    config.projection.extend(
        (0..700).map(|i| attr(&format!("extra-{i}"), AttributeKind::S, ColumnType::String)),
    );
    let error =
        DynamoAdapter::with_transport(config, Transport::local(&fake.endpoint, &egress()).unwrap())
            .err()
            .unwrap();
    assert_eq!(error.code, "not_covered");
    assert!(error.message.contains("ProjectionExpression"));
    fake.complete();
}

#[tokio::test]
async fn data_source_wiring_uses_the_declared_table_projection_and_ambient_identity() {
    use munarium_matrix_types::assets::{AuthorizationClassSpec, AuthorizationStrategy};
    let yaml = include_str!("../../../fixtures/assets/valid/dynamodb-datasource.yaml");
    let munarium_matrix_types::Asset::DataSource(mut doc) =
        munarium_matrix_types::parse_asset(yaml).unwrap()
    else {
        panic!("expected a DynamoDB DataSource");
    };
    let mut local_doc = doc.clone();
    local_doc
        .spec
        .connection
        .insert("emulatorEndpoint".into(), json!("http://127.0.0.1:8000/"));
    local_doc.spec.egress = egress();
    let local = DynamoConfig::from_data_source(&local_doc).unwrap();
    assert!(DynamoAdapter::new(local).is_ok());
    let wiring = DynamoConfig::from_data_source(&doc).unwrap();
    assert_eq!(wiring.source_id, "inventory");
    assert_eq!(wiring.table, "Inventory");
    assert_eq!(wiring.key, ["item"]);
    assert_eq!(wiring.projection[0].column.name, "item");
    assert!(wiring.consistent_read);
    assert_eq!(wiring.segments, 1);
    assert_eq!(
        wiring.egress.allow_hosts,
        ["dynamodb.us-east-1.amazonaws.com"]
    );
    let adapter = DynamoAdapter::new(wiring).unwrap();
    let no_schema = adapter
        .execute(
            "select *",
            &BoundParameters::default(),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(no_schema.code, "not_covered");
    assert!(no_schema.message.contains("declared result schema"));

    doc.spec.credential_ref = Some("env:FICTIONAL_AWS".into());
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.credential_ref = None;
    let class = AuthorizationClassSpec {
        name: "fictional-class".into(),
        compartments: vec![],
        access_level: 0,
        credential_ref: Some("env:FICTIONAL_AWS".into()),
    };
    doc.spec.authorization.classes.push(class);
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.authorization.classes[0].credential_ref = None;
    assert!(DynamoConfig::from_data_source(&doc).is_ok());
    assert!(!validate_data_source(&doc)
        .iter()
        .any(|finding| finding.code == "authorization.classes-ignored"));
    doc.spec.authorization.classes.push(AuthorizationClassSpec {
        name: "another".into(),
        compartments: vec![],
        access_level: 1,
        credential_ref: None,
    });
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.authorization.classes.pop();
    doc.spec.authorization.classes[0].credential_ref = Some("env:FICTIONAL_AWS".into());
    doc.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.authorization.classes.clear();
    doc.spec.authorization.strategy = AuthorizationStrategy::Refuse;
    assert!(
        matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "policy_delegation_unavailable")
    );
    doc.spec.authorization.strategy = AuthorizationStrategy::SourceNative;
    doc.spec.connection.get_mut("attributes").unwrap()[0]["column"]["name"] = json!("other");
    assert!(matches!(DynamoConfig::from_data_source(&doc), Err(r) if r.code == "not_covered"));
}

fn limits() -> Limits {
    Limits {
        max_rows: 2,
        max_bytes: 100_000,
        timeout_ms: 5_000,
    }
}

async fn read(
    adapter: &DynamoAdapter,
    checkpoint: &Checkpoint,
    mode: ReadMode<'_>,
) -> Result<RecordBatch> {
    adapter
        .read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            checkpoint,
            mode,
            &identity(),
            limits(),
        )
        .await
}

#[tokio::test]
async fn snapshot_replays_a_page_then_resumes_a_typed_key() {
    let mut next = request();
    next["ExclusiveStartKey"] = json!({"id":{"S":"item-1"}});
    let fake = Fake::new(vec![
        describe_step(),
        describe_step(),
        scan_step(request(), page(&[("item-1", 15)], 1, Some("item-1"))),
        scan_step(request(), page(&[("item-1", 15)], 1, Some("item-1"))),
        scan_step(next, page(&[("item-2", 4)], 1, None)),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    let initial = read(&adapter, &start(), mode).await.unwrap();
    let replay = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(initial, replay);
    assert_eq!(
        initial.records[0].cells,
        vec![Value::String("item-1".into()), Value::Int64(15)]
    );
    assert_eq!(initial.records[0].row_key, r#"["item-1"]"#);
    assert_eq!(
        initial.records[0].change_kind,
        munarium_matrix_types::contract::ChangeKind::Snapshot
    );
    assert_eq!(initial.snapshot_marker, None);
    let checkpoint = initial.next_checkpoint.unwrap();
    assert!(checkpoint.event_position.is_some());
    let checkpoint = serde_json::from_str(&serde_json::to_string(&checkpoint).unwrap()).unwrap();
    let restarted = fake.adapter(config());
    let resumed = read(&restarted, &checkpoint, mode).await.unwrap();
    assert_eq!(resumed.records[0].cells[0], Value::String("item-2".into()));
    assert_eq!(resumed.next_checkpoint.unwrap().event_position, None);
    fake.complete();
}

#[tokio::test]
async fn an_initial_scan_larger_than_max_rows_returns_budgeted_pages() {
    let mut table = description();
    table["Table"]["ItemCount"] = json!(5000);
    let mut first = request();
    first["Limit"] = json!(1);
    let mut second = first.clone();
    second["ExclusiveStartKey"] = json!({"id":{"S":"item-1"}});
    let fake = Fake::new(vec![
        response(
            "DynamoDB_20120810.DescribeTable",
            json!({"TableName":"Inventory"}),
            table,
        ),
        scan_step(first, page(&[("item-1", 1)], 1, Some("item-1"))),
        scan_step(second, page(&[("item-2", 2)], 1, Some("item-2"))),
    ])
    .await;
    let adapter = fake.adapter(config());
    let projection = ["id".into(), "modified.on".into()];
    let mode = ReadMode::of(SyncMode::Snapshot);
    let budget = Limits {
        max_rows: 1,
        ..limits()
    };
    let mut checkpoint = start();
    for expected in ["item-1", "item-2"] {
        let batch = adapter
            .read_batch(
                "Inventory",
                &projection,
                &checkpoint,
                mode,
                &identity(),
                budget,
            )
            .await
            .unwrap();
        assert_eq!(batch.records.len(), 1);
        assert_eq!(batch.records[0].cells[0], Value::String(expected.into()));
        checkpoint = batch.next_checkpoint.unwrap();
        assert!(checkpoint.event_position.is_some());
    }
    fake.complete();
}

#[tokio::test]
async fn invalid_read_scope_and_declarations_refuse_before_a_request() {
    let fake = Fake::new(vec![]).await;
    let adapter = fake.adapter(config());
    let snapshot = ReadMode::of(SyncMode::Snapshot);
    let wrong_projection = ["modified.on".into(), "id".into()];
    let projection = ["id".into(), "modified.on".into()];
    for (entity, fields, max_rows) in [
        ("OtherTable", &projection, 2),
        ("Inventory", &wrong_projection, 2),
        ("Inventory", &projection, 0),
    ] {
        let error = adapter
            .read_batch(
                entity,
                fields,
                &start(),
                snapshot,
                &identity(),
                Limits {
                    max_rows,
                    ..limits()
                },
            )
            .await
            .unwrap_err();
        assert_eq!(error.code, "not_covered");
    }
    let wrong_source = Checkpoint::start("other-source", "Inventory", "1");
    assert_eq!(
        read(&adapter, &wrong_source, snapshot)
            .await
            .unwrap_err()
            .code,
        "checkpoint_gap"
    );
    let wrong_table = Checkpoint::start("fictional", "OtherTable", "1");
    assert_eq!(
        read(&adapter, &wrong_table, snapshot)
            .await
            .unwrap_err()
            .code,
        "checkpoint_gap"
    );
    let boundary = WatermarkSpec {
        column: "modified.on".into(),
        inclusive: false,
        tie_break: None,
    };
    let same_tie = WatermarkSpec {
        tie_break: Some("modified.on".into()),
        ..boundary.clone()
    };
    let missing = WatermarkSpec {
        column: "unprojected".into(),
        inclusive: true,
        tie_break: None,
    };
    for mode in [
        ReadMode::of(SyncMode::Cdc),
        ReadMode::of(SyncMode::Watermark),
        ReadMode::new(SyncMode::Snapshot, Some(&boundary)),
        ReadMode::watermark(&boundary),
        ReadMode::watermark(&same_tie),
        ReadMode::watermark(&missing),
    ] {
        assert_eq!(
            read(&adapter, &start(), mode).await.unwrap_err().code,
            "not_covered"
        );
    }
    let incompatible = Checkpoint {
        watermark: Some("1".into()),
        ..start()
    };
    assert_eq!(
        read(&adapter, &incompatible, snapshot)
            .await
            .unwrap_err()
            .code,
        "checkpoint_gap"
    );
    fake.complete();
}

#[tokio::test]
async fn invalid_and_duplicate_keys_or_projection_attributes_are_refused() {
    let fake = Fake::new(vec![]).await;
    let check = |config: DynamoConfig, code| {
        let transport = Transport::local(&fake.endpoint, &config.egress).unwrap();
        assert!(
            matches!(DynamoAdapter::with_transport(config, transport), Err(r) if r.code == code)
        );
    };
    let mut invalid = config();
    invalid.projection[1].column.id = invalid.projection[0].column.id.clone();
    check(invalid, "not_covered");
    let mut invalid = config();
    invalid.projection[1].column.name = invalid.projection[0].column.name.clone();
    check(invalid, "not_covered");
    let mut invalid = config();
    invalid.projection[0].column.nullable = true;
    check(invalid, "result_not_identifiable");
    let mut invalid = config();
    invalid.key.push(invalid.key[0].clone());
    check(invalid, "result_not_identifiable");
    for invalid in [
        DynamoConfig {
            table: "wrong/table".into(),
            ..config()
        },
        DynamoConfig {
            segments: 0,
            ..config()
        },
        DynamoConfig {
            projection: vec![],
            ..config()
        },
        DynamoConfig {
            key: vec![],
            ..config()
        },
    ] {
        check(invalid, "not_covered");
    }
    fake.complete();
}

#[tokio::test]
async fn malformed_scan_pages_refuse_nulls_duplicates_and_stalled_cursors() {
    let mut null = page(&[("item-1", 1)], 1, None);
    null["Items"][0]["id"] = json!({"NULL":true});
    let mut missing = page(&[("item-1", 1)], 1, None);
    missing["Items"][0]
        .as_object_mut()
        .unwrap()
        .remove("modified.on");
    let mut next_req = request();
    next_req["ExclusiveStartKey"] = json!({"id":{"S":"item-1"}});
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(request(), null),
        scan_step(request(), missing),
        scan_step(request(), page(&[("item-1", 1), ("item-1", 2)], 2, None)),
        scan_step(request(), page(&[("item-1", 1)], 3, None)),
        scan_step(request(), page(&[("item-1", 1)], 1, Some("item-1"))),
        scan_step(next_req, page(&[], 0, Some("item-1"))),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    for (code, name) in [
        ("schema_drift", "id"),
        ("schema_drift", "modified.on"),
        ("partial_result", "row key"),
        ("partial_result", "counts"),
    ] {
        let error = read(&adapter, &start(), mode).await.unwrap_err();
        assert_eq!(error.code, code);
        assert!(error.message.contains(name), "{}", error.message);
    }
    let checkpoint = read(&adapter, &start(), mode)
        .await
        .unwrap()
        .next_checkpoint
        .unwrap();
    assert_eq!(
        read(&adapter, &checkpoint, mode).await.unwrap_err().code,
        "checkpoint_gap"
    );
    fake.complete();
}

#[tokio::test]
async fn scan_round_trips_an_opaque_cursor_and_accepts_omitted_response_fields() {
    let cursor = json!({"id":{"N":"12345678901234567890123456789012345678"}});
    let mut metadata = description();
    metadata["Table"]
        .as_object_mut()
        .unwrap()
        .remove("TableName");
    metadata["Table"]["AttributeDefinitions"][0]["AttributeType"] = json!("N");
    let mut initial = request();
    initial["FilterExpression"] = json!("(#p1 >= :wm) OR NOT attribute_type(#p1, :wm_type)");
    initial["ExpressionAttributeValues"] = json!({":wm":{"N":"10"}, ":wm_type":{"S":"N"}});
    let mut continuation = initial.clone();
    continuation["ExclusiveStartKey"] = cursor.clone();
    let fake = Fake::new(vec![
        response("DynamoDB_20120810.DescribeTable", json!({"TableName":"Inventory"}), metadata),
        scan_step(initial.clone(), json!({"LastEvaluatedKey":cursor})),
        scan_step(initial, json!({"ScannedCount":1, "LastEvaluatedKey":cursor})),
        scan_step(continuation, json!({"Items":[{"id":{"N":"1"}, "modified.on":{"N":"10"}}, {"id":{"N":"2"}, "modified.on":{"N":"11"}}], "ScannedCount":2})),
        scan_step(request(), json!({"Items":[{"id":{"N":"3"}, "modified.on":{"N":"12"}}]})),
    ]).await;
    let mut config = config();
    config.projection[0] = attr("id", AttributeKind::N, ColumnType::Int64);
    let adapter = fake.adapter(config);
    let mut checkpoint = start();
    checkpoint.watermark = Some("10".into());
    let watermark = WatermarkSpec {
        column: "modified.on".into(),
        tie_break: None,
        inclusive: true,
    };
    let mode = ReadMode::watermark(&watermark);
    assert_eq!(
        read(&adapter, &checkpoint, mode).await.unwrap_err().code,
        "partial_result"
    );
    let first = read(&adapter, &checkpoint, mode).await.unwrap();
    assert!(first.records.is_empty());
    assert_eq!(first.excluded, 1);
    let resumed = read(&adapter, &first.next_checkpoint.unwrap(), mode)
        .await
        .unwrap();
    assert_eq!(resumed.records.len(), 2);
    assert!(resumed.next_checkpoint.unwrap().event_position.is_none());
    let unfiltered = read(&adapter, &start(), ReadMode::of(SyncMode::Snapshot))
        .await
        .unwrap();
    assert_eq!(unfiltered.records.len(), 1);
    assert_eq!(unfiltered.excluded, 0);
    fake.complete();
}

#[tokio::test]
async fn parallel_scan_keeps_its_segment_cursor_and_skips_completed_segments() {
    let mut left = request();
    left["Limit"] = json!(1);
    left["Segment"] = json!(0);
    left["TotalSegments"] = json!(2);
    let mut right = left.clone();
    right["Segment"] = json!(1);
    let mut remaining = right.clone();
    remaining["Limit"] = json!(2);
    remaining["ExclusiveStartKey"] = json!({"id":{"S":"item-2"}});
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(left, page(&[("item-1", 1)], 1, None)),
        scan_step(right, page(&[("item-2", 2)], 1, Some("item-2"))),
        scan_step(remaining, page(&[("item-3", 3)], 1, None)),
    ])
    .await;
    let adapter = fake.adapter(DynamoConfig {
        segments: 2,
        ..config()
    });
    let mode = ReadMode::of(SyncMode::Snapshot);
    let first = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(
        first
            .records
            .iter()
            .map(|r| r.row_key.as_str())
            .collect::<Vec<_>>(),
        [r#"["item-1"]"#, r#"["item-2"]"#]
    );
    let last = read(&adapter, &first.next_checkpoint.unwrap(), mode)
        .await
        .unwrap();
    assert_eq!(last.records[0].row_key, r#"["item-3"]"#);
    assert_eq!(last.next_checkpoint.unwrap().event_position, None);
    fake.complete();
}

#[tokio::test]
async fn sixteen_maximum_binary_keys_exceed_the_cursor_limit() {
    let mut metadata = description();
    metadata["Table"]["KeySchema"] = json!([
        {"AttributeName":"id", "KeyType":"HASH"},
        {"AttributeName":"sort", "KeyType":"RANGE"},
    ]);
    metadata["Table"]["AttributeDefinitions"] = json!([
        {"AttributeName":"id", "AttributeType":"B"},
        {"AttributeName":"sort", "AttributeType":"B"},
    ]);
    let mut steps = vec![response(
        "DynamoDB_20120810.DescribeTable",
        json!({"TableName":"Inventory"}),
        metadata,
    )];
    let projection = ["id".into(), "sort".into()];
    for segment in 0..16u8 {
        let key = json!({
            "id": {"B": STANDARD.encode([segment; 2048])},
            "sort": {"B": STANDARD.encode([segment; 1024])},
        });
        let mut expected = request();
        expected["ExpressionAttributeNames"]["#p1"] = json!("sort");
        expected["Limit"] = json!(1);
        expected["Segment"] = json!(segment);
        expected["TotalSegments"] = json!(16);
        steps.push(scan_step(
            expected,
            json!({"Items":[key.clone()], "Count":1, "ScannedCount":1, "LastEvaluatedKey":key}),
        ));
    }
    let fake = Fake::new(steps).await;
    let adapter = fake.adapter(DynamoConfig {
        key: projection.to_vec(),
        projection: projection
            .iter()
            .map(|name| attr(name, AttributeKind::B, ColumnType::Bytes))
            .collect(),
        segments: 16,
        ..config()
    });
    let result = adapter
        .read_batch(
            "Inventory",
            &projection,
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            Limits {
                max_rows: 16,
                max_bytes: 256 * 1024,
                ..limits()
            },
        )
        .await;
    fake.complete();
    let Err(refusal) = result else {
        panic!("a cursor larger than 64 KiB was accepted");
    };
    assert_eq!(refusal.code, "checkpoint_gap");
}

#[tokio::test]
async fn watermark_keeps_the_lower_bound_across_unsorted_and_empty_pages() {
    let mut filtered = request();
    filtered["FilterExpression"] = json!(
        "((#p1 > :wm OR (#p1 = :wm AND #p0 > :tie)) OR NOT attribute_type(#p0, :tie_type)) OR NOT attribute_type(#p1, :wm_type)"
    );
    filtered["ExpressionAttributeValues"] = json!({
        ":wm":{"N":"4"},":tie":{"S":"item-0"},":wm_type":{"S":"N"},":tie_type":{"S":"S"}
    });
    let mut second = filtered.clone();
    second["ExclusiveStartKey"] = json!({"id":{"S":"item-hi"}});
    let mut third = filtered.clone();
    third["ExclusiveStartKey"] = json!({"id":{"S":"item-filtered"}});
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(filtered, page(&[("item-hi", 17)], 1, Some("item-hi"))),
        scan_step(second, page(&[], 1, Some("item-filtered"))),
        scan_step(third, page(&[("item-lo", 9), ("item-max", 17)], 2, None)),
    ])
    .await;
    let adapter = fake.adapter(config());
    let declaration = WatermarkSpec {
        column: "modified.on".into(),
        inclusive: false,
        tie_break: Some("id".into()),
    };
    let mode = ReadMode::watermark(&declaration);
    let initial = Checkpoint {
        watermark: Some("4".into()),
        tie_break: Some("item-0".into()),
        ..start()
    };
    let first = read(&adapter, &initial, mode)
        .await
        .unwrap()
        .next_checkpoint
        .unwrap();
    assert_eq!(first.watermark, initial.watermark);
    let empty = read(&adapter, &first, mode).await.unwrap();
    assert!(empty.records.is_empty());
    assert_eq!(empty.excluded, 1);
    let next = empty.next_checkpoint.unwrap();
    assert_eq!(next.watermark, initial.watermark);
    let last = read(&adapter, &next, mode).await.unwrap();
    assert_eq!(last.records.len(), 2);
    let final_checkpoint = last.next_checkpoint.unwrap();
    assert_eq!(final_checkpoint.watermark.as_deref(), Some("17"));
    assert_eq!(final_checkpoint.tie_break.as_deref(), Some("item-max"));
    assert_eq!(final_checkpoint.event_position, None);
    fake.complete();
}

#[tokio::test]
async fn timestamp_overlap_recovers_the_a_b_interleaving_and_upserts_by_key() {
    use crate::value::timestamp_text;
    use chrono::{TimeDelta, Utc};
    use munarium_matrix_core::render::{render_record, RenderSpec};
    let times = |a: &[(&str, &str)], key: Option<&str>| {
        let mut response = page(&[], a.len() as u64, key);
        response["Count"] = json!(a.len());
        response["Items"] = json!(a
            .iter()
            .map(|(id, time)| json!({"id":{"S":id},"modified.on":{"S":time}}))
            .collect::<Vec<_>>());
        response
    };
    let before_a = timestamp_text(Utc::now() - TimeDelta::seconds(600));
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(request(), times(&[("a", &before_a)], Some("a"))),
    ])
    .await;
    let mut config = config();
    config.projection[1] = attr("modified.on", AttributeKind::S, ColumnType::TimestampTz);
    config.allow_max_observed_watermark = false;
    config.watermark_lookback_seconds = 60;
    let adapter = fake.adapter(config);
    let spec = WatermarkSpec {
        column: "modified.on".into(),
        inclusive: true,
        tie_break: None,
    };
    let mode = ReadMode::watermark(&spec);

    let first = read(&adapter, &start(), mode).await.unwrap();
    let a_updated = Utc::now();
    let t1 = timestamp_text(a_updated);
    let t2 = timestamp_text(a_updated + TimeDelta::seconds(1));
    let mut second = request();
    second["ExclusiveStartKey"] = json!({"id":{"S":"a"}});
    fake.push(scan_step(second, times(&[("b", &t2)], None)));
    let second = read(&adapter, first.next_checkpoint.as_ref().unwrap(), mode)
        .await
        .unwrap();
    let checkpoint = second.next_checkpoint.as_ref().unwrap();
    let lower = checkpoint.watermark.as_deref().unwrap();
    assert!(
        lower < t1.as_str(),
        "promoting B's later watermark would permanently skip A"
    );
    assert!(lower > before_a.as_str());
    let stored: JsonValue = serde_json::from_str(
        first
            .next_checkpoint
            .unwrap()
            .event_position
            .as_deref()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(stored["pass_boundary"]["wm"], lower);
    let mut overlap = request();
    overlap["FilterExpression"] = json!("(#p1 >= :wm) OR NOT attribute_type(#p1, :wm_type)");
    overlap["ExpressionAttributeValues"] = json!({":wm":{"S":lower}, ":wm_type":{"S":"S"}});
    fake.push(scan_step(overlap, times(&[("a", &t1), ("b", &t2)], None)));
    let recovered = read(&adapter, checkpoint, mode).await.unwrap();
    assert_eq!(recovered.records[0].row_key, first.records[0].row_key);
    assert_eq!(
        recovered.records[0].cells[1].canonical_text().as_deref(),
        Some(t1.as_str())
    );

    let render = RenderSpec {
        entity: "Inventory",
        prefix: "fictional",
        columns: &first.columns,
        key_columns: &["id".into()],
        authorization_class: "source_native",
        snapshot_marker: None,
    };
    let mut documents = std::collections::BTreeMap::new();
    for row in first.records.iter().chain(&second.records) {
        let document = render_record(&render, &row.cells);
        documents.insert(document.path.clone(), document);
    }
    for row in &recovered.records {
        let document = render_record(&render, &row.cells);
        assert!(documents.insert(document.path.clone(), document).is_some());
    }
    assert_eq!(documents.len(), 2);
    assert!(documents["fictional/Inventory/a.md"].body.contains(&t1));
    assert!(documents["fictional/Inventory/b.md"].body.contains(&t2));
    fake.complete();
}

#[tokio::test]
async fn a_non_timestamp_watermark_requires_explicit_maximum_promotion_opt_in() {
    let fake = Fake::new(vec![]).await;
    let adapter = fake.adapter(DynamoConfig {
        allow_max_observed_watermark: false,
        ..config()
    });
    let declaration = WatermarkSpec {
        column: "modified.on".into(),
        inclusive: true,
        tie_break: None,
    };
    let error = read(&adapter, &start(), ReadMode::watermark(&declaration))
        .await
        .unwrap_err();
    assert_eq!(error.code, "not_covered");
    assert!(error.message.contains("allowMaxObservedWatermark"));
    fake.complete();
}

#[tokio::test]
async fn throttling_retries_both_wire_codes_and_stops_at_the_cap() {
    let throttle = |kind| Step {
        target: "DynamoDB_20120810.Scan",
        request: request(),
        response: (
            StatusCode::BAD_REQUEST,
            Json(json!({"__type":kind, "message":"fictional echo"})),
        )
            .into_response(),
    };
    let mut steps = vec![
        describe_step(),
        throttle("com.amazonaws.dynamodb.v20120810#ProvisionedThroughputExceededException"),
        throttle("ThrottlingException"),
        scan_step(request(), page(&[("item-1", 1)], 1, None)),
    ];
    steps.extend((0..4).map(|_| throttle("ThrottlingException")));
    let fake = Fake::new(steps).await;
    static STATS: munarium_matrix_adapter::source_metrics::SourceMetrics =
        munarium_matrix_adapter::source_metrics::SourceMetrics::new();
    let config = config();
    let mut transport = Transport::local(&fake.endpoint, &config.egress).unwrap();
    transport.metrics = &STATS;
    let adapter = DynamoAdapter::with_transport(config, transport).unwrap();
    let mode = ReadMode::of(SyncMode::Snapshot);
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap().records.len(),
        1
    );
    assert_eq!(STATS.throttles(), 2);
    assert_eq!(
        STATS.bytes(),
        Some(
            serde_json::to_vec(&page(&[("item-1", 1)], 1, None))
                .unwrap()
                .len() as u64
        )
    );
    let err = adapter
        .read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            &start(),
            mode,
            &identity(),
            Limits {
                timeout_ms: 20_000,
                ..limits()
            },
        )
        .await
        .unwrap_err();
    assert_eq!(err.code, "source_unavailable");
    assert!(!format!("{err:?} {err}").contains("fictional echo"));
    assert_eq!(STATS.throttles(), 6);
    fake.complete();
}

#[tokio::test]
async fn transient_scan_errors_follow_retry_after_and_permanent_errors_stop() {
    let mut overloaded = fail_scan(StatusCode::SERVICE_UNAVAILABLE, "temporarily unavailable");
    overloaded.response.headers_mut().insert(
        axum::http::HeaderName::from_bytes(b"rEtRy-AfTeR").unwrap(),
        "1".parse().unwrap(),
    );
    let mut defer = fail_scan(StatusCode::TOO_MANY_REQUESTS, "slow down");
    defer
        .response
        .headers_mut()
        .insert("retry-after", "120".parse().unwrap());
    let fake = Fake::new(vec![
        describe_step(),
        fail_scan(StatusCode::BAD_GATEWAY, "intermediary response"),
        overloaded,
        scan_step(request(), page(&[("item-1", 1)], 1, None)),
        defer,
        fail_scan(
            StatusCode::BAD_REQUEST,
            r#"{"__type":"ValidationException"}"#,
        ),
        scan_step(request(), page(&[("item-2", 2)], 1, None)),
    ])
    .await;
    static STATS: munarium_matrix_adapter::source_metrics::SourceMetrics =
        munarium_matrix_adapter::source_metrics::SourceMetrics::new();
    let config = config();
    let mut transport = Transport::local(&fake.endpoint, &config.egress).unwrap();
    transport.metrics = &STATS;
    let adapter = DynamoAdapter::with_transport(config, transport).unwrap();
    let mode = ReadMode::of(SyncMode::Snapshot);
    let begun = std::time::Instant::now();
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap().records.len(),
        1
    );
    assert_eq!(STATS.throttles(), 0);
    assert!(begun.elapsed() >= std::time::Duration::from_secs(1));
    assert_eq!(
        read(&adapter, &start(), mode)
            .await
            .unwrap_err()
            .retry_after_seconds,
        Some(120)
    );
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap_err().code,
        "source_unavailable"
    );
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap().records[0].row_key,
        r#"["item-2"]"#
    );
    assert_eq!(STATS.throttles(), 1);
    fake.complete();
}

fn fail_scan(status: StatusCode, body: &'static str) -> Step {
    Step {
        target: "DynamoDB_20120810.Scan",
        request: request(),
        response: (status, body).into_response(),
    }
}

#[tokio::test]
async fn resource_not_found_invalidates_describe_and_rejects_a_recreated_tables_cursor() {
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(request(), page(&[("old-item", 1)], 1, Some("old-item"))),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    let checkpoint = read(&adapter, &start(), mode)
        .await
        .unwrap()
        .next_checkpoint
        .unwrap();
    fake.complete();

    let mut missing = fail_scan(
        StatusCode::BAD_REQUEST,
        r#"{"Code":"ResourceNotFoundException"}"#,
    );
    missing.request["ExclusiveStartKey"] = json!({"id":{"S":"old-item"}});
    fake.push(missing);
    let refusal = read(&adapter, &checkpoint, mode).await.unwrap_err();
    assert_eq!(refusal.code, "not_covered");
    assert!(refusal.message.contains("Inventory"));
    fake.complete();

    let mut metadata = description();
    metadata["Table"]["TableId"] = json!("recreated-table");
    fake.push(response(
        "DynamoDB_20120810.DescribeTable",
        json!({"TableName":"Inventory"}),
        metadata,
    ));
    assert_eq!(
        read(&adapter, &checkpoint, mode).await.unwrap_err().code,
        "checkpoint_gap"
    );
    fake.complete();

    fake.push(scan_step(request(), page(&[("new-item", 2)], 1, None)));
    let batch = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(batch.records[0].cells[0], Value::String("new-item".into()));
    fake.complete();
}

#[tokio::test]
async fn table_errors_and_refreshable_credential_errors_are_distinct() {
    let mut access = fail_scan(StatusCode::FORBIDDEN, "fictional body");
    access.response.headers_mut().insert(
        "x-amzn-errortype",
        "com.amazonaws.dynamodb.v20120810#AccessDeniedException:detail#suffix"
            .parse()
            .unwrap(),
    );
    let mut bare_denial = fail_scan(StatusCode::UNAUTHORIZED, "fictional body");
    bare_denial
        .response
        .headers_mut()
        .insert("x-amzn-errortype", "".parse().unwrap());
    let fake = Fake::new(vec![
        describe_step(),
        fail_scan(
            StatusCode::BAD_REQUEST,
            r#"{"__type":"ExpiredTokenException"}"#,
        ),
        scan_step(request(), page(&[("item-1", 1)], 1, None)),
        fail_scan(
            StatusCode::BAD_REQUEST,
            r#"{"__type":"UnrecognizedClientException"}"#,
        ),
        fail_scan(
            StatusCode::FORBIDDEN,
            r#"{"__type":"InvalidSignatureException"}"#,
        ),
        access,
        bare_denial,
        scan_step(request(), page(&[("item-2", 2)], 1, None)),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap_err().code,
        "credential_unresolved"
    );
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap().records[0].row_key,
        r#"["item-1"]"#
    );
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap_err().code,
        "credential_unresolved"
    );
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap_err().code,
        "credential_unresolved"
    );
    let denied = read(&adapter, &start(), mode).await.unwrap_err();
    assert_eq!(denied.code, "policy_denied");
    assert!(denied.message.contains("Inventory") && !denied.message.contains("fictional"));
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap_err().code,
        "policy_denied"
    );
    assert_eq!(
        read(&adapter, &start(), mode).await.unwrap().records[0].row_key,
        r#"["item-2"]"#
    );
    fake.complete();
}

#[tokio::test]
async fn scan_decodes_and_traces_reported_capacity() {
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);
    impl std::io::Write for Capture {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut steps = vec![describe_step()];
    for (segment, key, units) in [(0, "a", 0.5), (1, "b", 1.5), (2, "c", 2.5)] {
        let mut request = request();
        request["Limit"] = json!(1);
        request["Segment"] = json!(segment);
        request["TotalSegments"] = json!(3);
        let mut body = payload_page(&[(key, 120)], None);
        body["ConsumedCapacity"] = json!({"TableName":"Inventory","CapacityUnits":units});
        steps.push(scan_step(request, body));
    }
    let fake = Fake::new(steps).await;
    let adapter = fake.adapter(DynamoConfig {
        segments: 3,
        ..string_config()
    });
    let capture = Capture::default();
    let writer = capture.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_max_level(tracing::Level::DEBUG)
        .with_writer(move || writer.clone())
        .finish();
    let _subscriber = tracing::subscriber::set_default(subscriber);
    let budget = Limits {
        max_rows: 3,
        max_bytes: 270,
        ..limits()
    };
    let batch = read_limited(&adapter, &start(), budget).await.unwrap();
    assert_eq!(batch.records.len(), 1);
    assert!(batch.next_checkpoint.unwrap().event_position.is_some());
    let trace = capture.0.lock().unwrap();
    let trace = std::str::from_utf8(&trace).unwrap();
    for (segment, units) in [(0, 0.5), (1, 1.5), (2, 2.5)] {
        assert!(
            trace
                .lines()
                .any(|line| line.contains("DynamoDB Scan consumed capacity")
                    && line.contains(&format!("segment={segment}"))
                    && line.contains(&format!("capacity_units={units}"))),
            "{trace}"
        );
    }
    fake.complete();
}

async fn read_limited(
    adapter: &DynamoAdapter,
    checkpoint: &Checkpoint,
    limits: Limits,
) -> Result<RecordBatch> {
    adapter
        .read_batch(
            &adapter.config.table,
            &["id".into(), "modified.on".into()],
            checkpoint,
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            limits,
        )
        .await
}

#[tokio::test]
async fn zero_byte_and_time_budgets_refuse_and_deadline_interrupts_a_slow_scan() {
    let mut slow = scan_step(request(), page(&[("a", 1)], 1, None));
    slow.response
        .extensions_mut()
        .insert(std::time::Duration::from_secs(2));
    let fake = Fake::new(vec![describe_step(), slow]).await;
    let adapter = fake.adapter(config());
    for budget in [
        Limits {
            max_bytes: 0,
            ..limits()
        },
        Limits {
            timeout_ms: 0,
            ..limits()
        },
    ] {
        assert_eq!(
            read_limited(&adapter, &start(), budget)
                .await
                .unwrap_err()
                .code,
            "not_covered"
        );
    }
    adapter.introspect().await.unwrap();
    let error = read_limited(
        &adapter,
        &start(),
        Limits {
            timeout_ms: 250,
            ..limits()
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "deadline_exceeded");
    fake.complete();
}

fn string_config() -> DynamoConfig {
    let mut config = config();
    config.projection[1] = attr("modified.on", AttributeKind::S, ColumnType::String);
    config
}

fn payload_page(rows: &[(&str, usize)], next: Option<&str>) -> JsonValue {
    let mut response = page(&[], rows.len() as u64, next);
    response["Count"] = json!(rows.len());
    response["Items"] = json!(rows
        .iter()
        .map(|(id, bytes)| json!({"id":{"S":id},"modified.on":{"S":"x".repeat(*bytes)}}))
        .collect::<Vec<_>>());
    response
}

#[tokio::test]
async fn byte_budget_shrinks_the_same_page_and_names_a_single_item_that_cannot_fit() {
    let mut small = request();
    small["Limit"] = json!(1);
    let mut resumed = request();
    resumed["ExclusiveStartKey"] = json!({"id":{"S":"a"}});
    let mut final_single = resumed.clone();
    final_single["Limit"] = json!(1);
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(request(), payload_page(&[("a", 120), ("b", 160)], None)),
        scan_step(small, payload_page(&[("a", 120)], Some("a"))),
        scan_step(resumed, payload_page(&[("b", 160)], None)),
        scan_step(final_single, payload_page(&[("b", 160)], None)),
    ])
    .await;
    let adapter = fake.adapter(string_config());
    let budget = Limits {
        max_bytes: 240,
        ..limits()
    };
    let first = read_limited(&adapter, &start(), budget).await.unwrap();
    assert_eq!(first.records.len(), 1);
    let error = read_limited(
        &adapter,
        &first.next_checkpoint.unwrap(),
        Limits {
            max_bytes: 120,
            ..budget
        },
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "result_too_large");
    assert!(error.message.contains("Inventory") && error.message.contains("single-item"));
    fake.complete();
}

#[tokio::test]
async fn aggregate_byte_budget_defers_the_second_segment_until_the_next_batch() {
    let mut left = request();
    left["Limit"] = json!(1);
    left["Segment"] = json!(0);
    left["TotalSegments"] = json!(2);
    let mut right = left.clone();
    right["Segment"] = json!(1);
    let mut deferred = right.clone();
    deferred["Limit"] = json!(2);
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(left, payload_page(&[("a", 120)], None)),
        scan_step(right, payload_page(&[("b", 120)], None)),
        scan_step(deferred, payload_page(&[("b", 120)], None)),
    ])
    .await;
    let adapter = fake.adapter(DynamoConfig {
        segments: 2,
        ..string_config()
    });
    let budget = Limits {
        max_bytes: 240,
        ..limits()
    };
    let first = read_limited(&adapter, &start(), budget).await.unwrap();
    assert_eq!(first.records[0].row_key, r#"["a"]"#);
    assert_eq!(first.records.len(), 1);
    let next = read_limited(&adapter, &first.next_checkpoint.unwrap(), budget)
        .await
        .unwrap();
    assert_eq!(next.records[0].row_key, r#"["b"]"#);
    assert!(next.next_checkpoint.unwrap().event_position.is_none());
    fake.complete();
}

#[tokio::test]
async fn service_data_limit_can_end_a_page_before_the_requested_limit() {
    let mut initial = request();
    initial["Limit"] = json!(3);
    let mut continuation = initial.clone();
    continuation["ExclusiveStartKey"] = json!({"id":{"S":"b"}});
    let raw_item_bytes = 360_000;
    assert!(2 * raw_item_bytes < 1_048_576 && 3 * raw_item_bytes > 1_048_576);
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(
            initial,
            payload_page(&[("a", raw_item_bytes), ("b", raw_item_bytes)], Some("b")),
        ),
        scan_step(continuation, payload_page(&[("c", raw_item_bytes)], None)),
    ])
    .await;
    let adapter = fake.adapter(string_config());
    let budget = Limits {
        max_rows: 3,
        max_bytes: 2_000_000,
        ..limits()
    };
    let first = read_limited(&adapter, &start(), budget).await.unwrap();
    assert_eq!(first.records.len(), 2);
    let next = read_limited(&adapter, &first.next_checkpoint.unwrap(), budget)
        .await
        .unwrap();
    assert_eq!(next.records[0].row_key, r#"["c"]"#);
    fake.complete();
}

#[tokio::test]
async fn mode_b_egress_identity_and_posture_refuse_before_remote_reads() {
    let fake = Fake::new(vec![]).await;
    let denied = EgressSpec {
        allow_hosts: vec!["example.com".into()],
        ..egress()
    };
    assert!(
        matches!(Transport::local(&fake.endpoint, &denied), Err(r) if r.code == "policy_denied")
    );
    let denied = EgressSpec {
        allow_private_ranges: false,
        ..egress()
    };
    assert!(
        matches!(Transport::local(&fake.endpoint, &denied), Err(r) if r.code == "policy_denied")
    );
    let adapter = fake.adapter(config());
    let denied = adapter
        .execute(
            "select *",
            &BoundParameters::default(),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code, "not_covered");
    assert!(denied.message.contains("PartiQL"));
    let mut identity = identity();
    identity.credential_ref = Some("env:FICTIONAL".into());
    let denied = adapter
        .read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity,
            limits(),
        )
        .await
        .unwrap_err();
    assert_eq!(denied.code, "policy_delegation_unavailable");
    for role in [
        RoleRequirements {
            read_only: true,
            ..config().role
        },
        RoleRequirements {
            not_owner: true,
            ..config().role
        },
        RoleRequirements {
            subject_to_row_security: true,
            ..config().role
        },
    ] {
        let adapter = fake.adapter(DynamoConfig { role, ..config() });
        assert_eq!(adapter.probe().await.unwrap_err().code, "policy_denied");
    }
    fake.complete();
}

#[tokio::test]
async fn mode_b_class_credentials_never_fall_back_to_the_ambient_client() {
    use munarium_matrix_core::result::{ResultSchema, RowIdRule};

    // No fake requests are installed: either class must be refused before
    // DescribeTable or ExecuteStatement can reach the ambient transport.
    let fake = Fake::new(vec![]).await;
    let adapter = fake.adapter(config());
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let parameters = BoundParameters {
        positional: vec![Value::String("customer-1".into())],
        index: [("customer".into(), 0)].into_iter().collect(),
    };
    for (class, reference) in [
        ("low", "env:FICTIONAL_LOW_READER"),
        ("high", "env:FICTIONAL_HIGH_READER"),
    ] {
        let principal = EffectiveIdentity {
            class: Some(class.into()),
            credential_ref: Some(reference.into()),
            principal: class.into(),
        };
        let refusal = adapter
            .execute_with_schema(
                "SELECT \"id\" FROM \"Inventory\" WHERE \"id\" = ?",
                &parameters,
                &principal,
                limits(),
                &schema,
            )
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "policy_delegation_unavailable");
    }
    fake.complete();
}

#[tokio::test]
async fn mode_b_class_bound_clients_use_only_their_own_credentials() {
    use munarium_matrix_core::result::{ResultSchema, RowIdRule};

    async fn handle(
        State(seen): State<Arc<Mutex<Vec<String>>>>,
        headers: HeaderMap,
        body: Bytes,
    ) -> Response {
        let authorization = headers["authorization"].to_str().unwrap();
        let (class, access, secret) = if authorization.contains("FixtureLowKey/") {
            ("low", "FixtureLowKey", "local-only-low")
        } else if authorization.contains("FixtureHighKey/") {
            ("high", "FixtureHighKey", "local-only-high")
        } else {
            panic!("unexpected credential identity");
        };
        assert!(valid_signature_for(&headers, &body, access, secret));
        let target = headers["x-amz-target"].to_str().unwrap();
        seen.lock().unwrap().push(format!("{class}:{target}"));
        match target {
            "DynamoDB_20120810.DescribeTable" => Json(description()).into_response(),
            "DynamoDB_20120810.ExecuteStatement" => {
                let request: JsonValue = serde_json::from_slice(&body).unwrap();
                if request["Parameters"][0]["S"] == "expired" {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({"__type": "ExpiredTokenException"})),
                    )
                        .into_response();
                }
                Json(json!({"Items": [{"id": {"S": class}}]})).into_response()
            }
            _ => panic!("unexpected operation"),
        }
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let app = Router::new().fallback(handle).with_state(seen.clone());
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let source = DynamoConfig {
        emulator_endpoint: Some(endpoint),
        ..config()
    };
    let low_secret =
        json!({"accessKeyId":"FixtureLowKey", "secretAccessKey":"local-only-low"}).to_string();
    let high_secret =
        json!({"accessKeyId":"FixtureHighKey", "secretAccessKey":"local-only-high"}).to_string();
    let low =
        DynamoAdapter::new_for_class(source.clone(), "low", "env:LOW_CLASS", &low_secret).unwrap();
    let high = DynamoAdapter::new_for_class(source.clone(), "high", "env:HIGH_CLASS", &high_secret)
        .unwrap();
    assert!(!Arc::ptr_eq(&low.transport, &high.transport));
    let identity_for = |class: &str, reference: &str| EffectiveIdentity {
        class: Some(class.into()),
        credential_ref: Some(reference.into()),
        principal: class.into(),
    };
    let low_identity = identity_for("low", "env:LOW_CLASS");
    let high_identity = identity_for("high", "env:HIGH_CLASS");
    let schema = ResultSchema {
        columns: vec![Column::new("id", "id", ColumnType::String).key()],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let parameters = BoundParameters {
        positional: vec![Value::String("customer-1".into())],
        index: [("customer".into(), 0)].into_iter().collect(),
    };
    let statement = "SELECT \"id\" FROM \"Inventory\" WHERE \"id\" = ?";
    for (adapter, identity, expected) in [
        (&low, &low_identity, "low"),
        (&high, &high_identity, "high"),
    ] {
        let result = adapter
            .execute_with_schema(statement, &parameters, identity, limits(), &schema)
            .await
            .unwrap();
        assert_eq!(
            result.result.rows[0].cells[0],
            Value::String(expected.into())
        );
    }
    assert_eq!(seen.lock().unwrap().len(), 4);
    for wrong in [&high_identity, &identity()] {
        assert_eq!(
            low.execute_with_schema(statement, &parameters, wrong, limits(), &schema)
                .await
                .unwrap_err()
                .code,
            "policy_delegation_unavailable"
        );
    }
    assert_eq!(seen.lock().unwrap().len(), 4);
    assert_eq!(
        low.read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            limits(),
        )
        .await
        .unwrap_err()
        .code,
        "policy_delegation_unavailable"
    );
    assert_eq!(seen.lock().unwrap().len(), 4);
    let expired = BoundParameters {
        positional: vec![Value::String("expired".into())],
        ..parameters.clone()
    };
    assert_eq!(
        low.execute_with_schema(statement, &expired, &low_identity, limits(), &schema)
            .await
            .unwrap_err()
            .code,
        "credential_unresolved"
    );
    // Rejected static class credentials do not refresh from the ambient chain.
    assert_eq!(seen.lock().unwrap().len(), 5);
    for invalid in ["not-json", "{}", r#"{"accessKeyId":"FixtureLowKey"}"#] {
        let refusal =
            match DynamoAdapter::new_for_class(source.clone(), "low", "env:LOW_CLASS", invalid) {
                Ok(_) => panic!("invalid class secret was accepted"),
                Err(refusal) => refusal,
            };
        assert_eq!(refusal.code, "credential_unresolved");
        assert!(!refusal.message.contains(invalid));
    }
    task.abort();
}

#[tokio::test]
async fn describe_table_must_match_the_declared_table_and_key_shape() {
    let mut other_table = description();
    other_table["Table"]["TableName"] = json!("OtherTable");
    let mut other_key = description();
    other_key["Table"]["KeySchema"][0]["AttributeName"] = json!("different");
    let mut other_type = description();
    other_type["Table"]["AttributeDefinitions"][0]["AttributeType"] = json!("N");
    let fake = Fake::new(
        [other_table, other_key, other_type]
            .into_iter()
            .map(|doc| {
                response(
                    "DynamoDB_20120810.DescribeTable",
                    json!({"TableName":"Inventory"}),
                    doc,
                )
            })
            .collect(),
    )
    .await;
    for code in [
        "result_not_identifiable",
        "result_not_identifiable",
        "schema_drift",
    ] {
        let adapter = fake.adapter(config());
        assert_eq!(adapter.probe().await.unwrap_err().code, code);
    }
    fake.complete();
}

#[tokio::test]
async fn drift_refuses_changed_projection_and_a_cursor_reused_with_different_consistency() {
    let fake = Fake::new(vec![
        describe_step(),
        describe_step(),
        scan_step(request(), page(&[("item-1", 5)], 1, Some("item-1"))),
    ])
    .await;
    let adapter = fake.adapter(config());
    let mode = ReadMode::of(SyncMode::Snapshot);
    let first = read(&adapter, &start(), mode)
        .await
        .unwrap()
        .next_checkpoint
        .unwrap();
    let mut changed = config();
    changed.projection[1].column.id = "other-id".into();
    let drifted = fake.adapter(changed);
    assert_eq!(
        read(&drifted, &first, mode).await.unwrap_err().code,
        "schema_drift"
    );
    let drifted = fake.adapter(DynamoConfig {
        consistent_read: false,
        ..config()
    });
    assert_eq!(
        read(&drifted, &first, mode).await.unwrap_err().code,
        "checkpoint_gap"
    );
    fake.complete();
}

#[tokio::test]
async fn fake_returns_exact_decimals_and_rejects_lossy_or_wrong_values_by_name() {
    use munarium_matrix_core::{
        canon::{artifact_hash, logical_result_hash},
        derivation::{compute, Derivation, DerivationOp},
        result::{ResultSchema, Row, RowIdRule},
        TypedResult,
    };
    let mut price = attr("modified.on", AttributeKind::N, ColumnType::Decimal);
    price.column.scale = Some(2);
    price.column.nullable = true;
    let mut config = config();
    config.projection[1] = price;
    let result = |value| json!({"Count":1,"ScannedCount":1,"Items":[{"id":{"S":"item-1"},"modified.on":value}]});
    let fake = Fake::new(vec![
        describe_step(),
        scan_step(request(), result(json!({"N":"90000075e-2"}))),
        scan_step(request(), result(json!({"N":"900000.750"}))),
        scan_step(
            request(),
            result(json!({"N":"12345678901234567890123456789012345678"})),
        ),
        scan_step(request(), result(json!({"N":"0.001"}))),
        scan_step(request(), result(json!({"S":"900000.75"}))),
        scan_step(
            request(),
            json!({"Items":[{"id":{"S":"a"},"modified.on":{"N":"7"}},{"id":{"S":"b"}}]}),
        ),
    ])
    .await;
    let adapter = fake.adapter(config);
    let mode = ReadMode::of(SyncMode::Snapshot);
    let first = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(
        first.records[0].cells[1].canonical_text().as_deref(),
        Some("900000.75")
    );
    let typed = |batch: RecordBatch| TypedResult {
        schema: ResultSchema {
            columns: batch.columns,
            row_id_rule: RowIdRule::Keys,
            order_by: vec![],
        },
        rows: batch
            .records
            .into_iter()
            .map(|record| Row::new(record.cells))
            .collect(),
        truncated: false,
        denied_columns: vec![],
        authorization_class: Default::default(),
    };
    let first = typed(first);
    let equivalent = typed(read(&adapter, &start(), mode).await.unwrap());
    first.validate().unwrap();
    assert_eq!(
        logical_result_hash(&first),
        logical_result_hash(&equivalent)
    );
    assert_ne!(
        artifact_hash(result(json!({"N":"90000075e-2"})).to_string().as_bytes()),
        artifact_hash(result(json!({"N":"900000.750"})).to_string().as_bytes()),
    );
    let sum = Derivation {
        name: "total".into(),
        op: DerivationOp::Sum,
        over: Some("modified.on".into()),
        numerator: None,
        denominator: None,
        scale: Some(2),
    };
    assert_eq!(
        compute(&sum, &first).unwrap().value.as_deref(),
        Some("900000.75")
    );
    for _ in 0..3 {
        let error = read(&adapter, &start(), mode).await.unwrap_err();
        assert_eq!(error.code, "schema_drift");
        assert!(error.message.contains("modified.on"));
    }
    let sparse = read(&adapter, &start(), mode).await.unwrap();
    assert_eq!(sparse.records.len(), 2);
    assert_eq!(sparse.records[1].cells[1], Value::Null);
    fake.complete();
}

#[test]
fn all_attribute_kinds_preserve_values_and_normalize_sets() {
    use AttributeKind::*;
    use ColumnType::{Array, Bool, Bytes, Decimal, Int64, Json as JsonType, String as StringType};
    for (tag, ty, wire, expected) in [
        (
            S,
            StringType,
            json!({"S":"abc"}),
            Value::String("abc".into()),
        ),
        (B, Bytes, json!({"B":"AP8="}), Value::Bytes(vec![0, 255])),
        (BOOL, Bool, json!({"BOOL":false}), Value::Bool(false)),
        (
            M,
            JsonType,
            json!({"M":{"n":{"N":"42e-1"},"b":{"B":"AP8="}}}),
            Value::Json(json!({"n":{"N":"4.2"},"b":{"B":"AP8="}})),
        ),
        (
            L,
            JsonType,
            json!({"L":[{"NULL":true},{"SS":["z","a"]}]}),
            Value::Json(json!([{"NULL":true},{"SS":["a","z"]}])),
        ),
    ] {
        let attr = attr("x", tag, ty);
        assert!(attr.valid());
        assert_eq!(
            attr.decode(&value::Item::from([("x".into(), wire)]))
                .unwrap(),
            expected
        );
    }
    for (kind, ty, scale, left, right) in [
        (
            SS,
            StringType,
            None,
            json!({"SS":["z","a"]}),
            json!({"SS":["a","z"]}),
        ),
        (
            NS,
            Int64,
            None,
            json!({"NS":["2","1"]}),
            json!({"NS":["1.0","2e0"]}),
        ),
        (
            NS,
            Decimal,
            Some(2),
            json!({"NS":["2.05","1"]}),
            json!({"NS":["1.00","2.050"]}),
        ),
        (
            BS,
            Bytes,
            None,
            json!({"BS":["eg==","YQ=="]}),
            json!({"BS":["YQ==","eg=="]}),
        ),
    ] {
        let mut attr = attr("x", kind, Array);
        attr.column.element_type = Some(ty);
        attr.column.scale = scale;
        assert!(attr.valid());
        let decode = |raw| {
            attr.decode(&value::Item::from([("x".into(), raw)]))
                .unwrap()
        };
        assert_eq!(decode(left), decode(right));
    }
    let mut number_set = attr("x", NS, Array);
    number_set.column.element_type = Some(Int64);
    for invalid in [json!({"NS":["1","1.0"]}), json!({"NS":[]})] {
        let error = number_set
            .decode(&value::Item::from([("x".into(), invalid)]))
            .unwrap_err();
        assert_eq!(error.code, "schema_drift");
        assert!(error.message.contains("'x'"));
    }
    let mut attr = attr("x", NULL, StringType);
    attr.column.nullable = true;
    assert_eq!(
        attr.decode(&value::Item::from([("x".into(), json!({"NULL":true}))]))
            .unwrap(),
        Value::Null
    );
    assert_eq!(attr.decode(&value::Item::new()).unwrap(), Value::Null);
    assert!(attr
        .decode(&value::Item::from([("x".into(), json!({"NULL":false}))]))
        .is_err());
}

#[test]
fn nested_numbers_keep_dynamodb_precision_and_exponent_range() {
    let attribute = attr("payload", AttributeKind::M, ColumnType::Json);
    let digits = "12345678901234567890123456789012345678";
    let item = value::Item::from([(
        "payload".into(),
        json!({"M":{
            "minimum":{"N":"1E-130"}, "maximum":{"N":"9.99E+125"},
            "negative":{"N":"-1E-130"}, "zero":{"N":"-0.0"},
            "nested":{"L":[{"N":digits},{"NS":["1.0E+1", "20"]}]}
        }}),
    )]);
    let Value::Json(result) = attribute.decode(&item).unwrap() else {
        panic!("expected JSON")
    };
    assert_eq!(result["minimum"]["N"], format!("0.{}1", "0".repeat(129)));
    assert_eq!(result["maximum"]["N"], format!("999{}", "0".repeat(123)));
    assert_eq!(result["negative"]["N"], format!("-0.{}1", "0".repeat(129)));
    assert_eq!(result["zero"]["N"], "0");
    assert_eq!(result["nested"]["L"][0]["N"], digits);
    assert_eq!(result["nested"]["L"][1]["NS"], json!(["10", "20"]));
    for invalid in [
        "1E-131",
        "1E+126",
        "123456789012345678901234567890123456789",
    ] {
        let item = value::Item::from([(
            "payload".into(),
            json!({"M":{"nested":{"L":[{"N":invalid}]}}}),
        )]);
        let error = attribute.decode(&item).unwrap_err();
        assert_eq!(error.code, "schema_drift");
        assert!(error.message.contains("payload"));
    }
}

#[test]
fn decimal_normalization_is_bounded_and_exact() {
    for (wire, exact) in [
        ("1.00e-28", "0.0000000000000000000000000001"),
        (
            "+79228162514264337593543950335.0",
            "79228162514264337593543950335",
        ),
        ("-0.000", "0"),
        ("0.01000e2", "1"),
    ] {
        assert_eq!(value::decimal(wire).unwrap().to_string(), exact);
    }
    for invalid in [
        "1e-29",
        "79228162514264337593543950336",
        "1_000",
        "1e999999999",
        "0.99999999999999999999999999999999999999",
        ".",
        "NaN",
    ] {
        assert!(value::decimal(invalid).is_none(), "{invalid}");
    }
}

mod emulator;
