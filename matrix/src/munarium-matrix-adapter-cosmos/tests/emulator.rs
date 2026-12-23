// SPDX-License-Identifier: Apache-2.0
mod support;

use std::process::Command;
use std::time::{Duration, Instant};

use munarium_matrix_adapter::{BoundParameters, ReadMode, SourceAdapter};
use munarium_matrix_adapter_cosmos::CosmosAdapter;
use munarium_matrix_core::checkpoint::SyncMode;
use reqwest::{Client, StatusCode};
use serde_json::{json, Value};
use support::{fictional_key, identity, limits, source, start, CONTAINER, DATABASE};

const MCR: &str = "mcr.microsoft.com/cosmosdb/linux/azure-cosmos-emulator";
const AMD64: &str = "sha256:56ceb8385f33c873fddecb36a2ed6a9b13b44b083c68f2cc5629c96934035cd6";
const ARM64: &str = "sha256:33e45798d0e7a6cfbeeb9585e63f91245f227f800b4edf725f811ff4ffa2d2ab";

struct Container(String);

fn docker_command() -> Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        let mut command = Command::new("docker");
        command.creation_flags(CREATE_NO_WINDOW);
        command
    }
    #[cfg(not(windows))]
    {
        Command::new("docker")
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        let _ = docker_command().args(["stop", &self.0]).output();
    }
}

#[tokio::test]
#[ignore = "opt in with --ignored --nocapture to start the Microsoft Linux emulator"]
async fn official_emulator_snapshot_and_watermark() {
    let Ok(info) = docker_command()
        .args(["info", "--format", "{{.OSType}}/{{.Architecture}}"])
        .output()
    else {
        eprintln!("SKIP: Docker CLI unavailable");
        return;
    };
    if !info.status.success() {
        eprintln!("SKIP: Docker daemon unavailable");
        return;
    }
    let platform = String::from_utf8(info.stdout).unwrap();
    let digest = match platform.trim() {
        "linux/x86_64" | "linux/amd64" => AMD64,
        "linux/aarch64" | "linux/arm64" => ARM64,
        _ => {
            eprintln!(
                "SKIP: the pinned Cosmos emulator requires a Linux AMD64 or ARM64 Docker daemon"
            );
            return;
        }
    };
    let name = format!("cv-cosmos-nosql-{}", std::process::id());
    let image = format!("{MCR}@{digest}");
    let result = docker_command()
        .args([
            "run",
            "--rm",
            "-d",
            "--name",
            &name,
            "-p",
            "127.0.0.1::8081",
            &image,
        ])
        .output()
        .expect("Docker CLI is available");
    assert!(
        result.status.success(),
        "could not start the pinned Cosmos emulator container"
    );
    let container = Container(name);
    let port = docker_command()
        .args(["port", &container.0, "8081/tcp"])
        .output()
        .unwrap();
    assert!(
        port.status.success(),
        "could not discover the emulator loopback port"
    );
    let binding = String::from_utf8(port.stdout).unwrap();
    let port = binding
        .trim()
        .strip_prefix("127.0.0.1:")
        .unwrap()
        .parse::<u16>()
        .unwrap();
    let origin = format!("http://127.0.0.1:{port}");

    // Only the disposable test setup issues writes. vNext does not enforce
    // authorization. The adapter still sends its normal emulator HMAC header.
    let client = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap();
    let started = Instant::now();
    loop {
        let response = client
            .post(format!("{origin}/dbs"))
            .header("x-ms-version", "2018-12-31")
            .json(&json!({"id":DATABASE}))
            .send()
            .await;
        match response {
            Ok(response) if response.status() == StatusCode::CREATED => break,
            Ok(response) if response.status().is_client_error() => {
                panic!(
                    "emulator rejected database fixture with HTTP {}",
                    response.status()
                );
            }
            _ => assert!(
                started.elapsed() < Duration::from_secs(75),
                "emulator never became ready"
            ),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let container_url = format!("{origin}/dbs/{DATABASE}/colls");
    let response = client
        .post(&container_url)
        .header("x-ms-version", "2018-12-31")
        .header("x-ms-offer-throughput", "400")
        .json(&json!({
            "id":CONTAINER,
            "partitionKey":{"paths":["/region"],"kind":"Hash","version":2},
            "indexingPolicy":{
                "automatic":true,"indexingMode":"consistent",
                "includedPaths":[{"path":"/*"}],"excludedPaths":[],
                "compositeIndexes":[
                    [{"path":"/_ts","order":"ascending"},{"path":"/id","order":"ascending"}],
                    [{"path":"/units","order":"ascending"},{"path":"/sequence","order":"ascending"}]
                ]
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::CREATED,
        "emulator collection fixture"
    );
    let docs_url = format!("{container_url}/{CONTAINER}/docs");
    for (id, region) in [("a", "west"), ("b", "west"), ("a", "east")] {
        insert_fixture(&client, &docs_url, region,
            &json!({"id":id,"region":region,"units":5,"amount":0.125,"active":null,"undeclared":"ignored","event_date":chrono::Utc::now().date_naive().to_string()}),
        ).await;
    }

    let cross = source(&origin, false);
    let adapter = CosmosAdapter::from_source(&cross, |_| Ok::<_, ()>(fictional_key())).unwrap();
    assert!(adapter.probe().await.unwrap().reachable);
    let projection = &cross.spec.sync.as_ref().unwrap().projection;
    let all = adapter
        .read_batch(
            CONTAINER,
            projection,
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert_eq!(all.records.len(), 3);
    assert_eq!(all.excluded, 0);
    assert!(all.snapshot_marker.is_none());
    assert!(all.records.iter().any(|record| record.row_key == "a~east"));
    assert!(all.records.iter().any(|record| record.row_key == "a~west"));
    assert_eq!(all.records[0].cells.len(), 6);
    assert_eq!(
        all.records[0].cells[4].canonical_text().as_deref(),
        Some("0.1250000000000000000000000000")
    );

    let west = source(&origin, true);
    let adapter = CosmosAdapter::from_source(&west, |_| Ok::<_, ()>(fictional_key())).unwrap();
    let sync = west.spec.sync.unwrap();
    let read = ReadMode::watermark(sync.watermark.as_ref().unwrap());
    let mut budget = limits();
    budget.max_rows = 1;
    let batch = adapter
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
    assert_eq!(batch.records.len(), 1);
    assert_eq!(batch.records[0].row_key, "a");
    assert_eq!(batch.excluded, 1);
    let checkpoint = batch.next_checkpoint.unwrap();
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
    assert_eq!(second.records.len(), 1);
    assert_eq!(second.records[0].row_key, "b");
    assert_eq!(second.excluded, 0);
    let checkpoint = second.next_checkpoint.unwrap();
    let resumed = adapter
        .read_batch(
            CONTAINER,
            &sync.projection,
            &checkpoint,
            read,
            &identity(),
            limits(),
        )
        .await
        .unwrap();
    assert!(resumed.records.is_empty());
    assert!(resumed.next_checkpoint.is_none());

    check_undefined_composite_positions(&client, &origin, &docs_url).await;
    check_query_captures(&client, &origin, &docs_url).await;
}

async fn check_query_captures(client: &Client, origin: &str, docs_url: &str) {
    use munarium_matrix_core::{
        artifact_hash, logical_result_hash, AuthorizationClass, Column, ColumnType, ResultSchema,
        RowIdRule, Value as Cell,
    };
    use munarium_matrix_server_client::MockServer;
    use munarium_matrix_types::{contract::EvidenceBlock, Asset};
    use munarium_matrix_workers::{execute_with_result, verify, ExecuteContext};
    let adapter = support::query_client(&source(origin, true)).unwrap();
    let schema = ResultSchema {
        columns: vec![
            Column::new("id", "id", ColumnType::String).key(),
            Column::new("units", "units", ColumnType::Int64),
        ],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let parameters = BoundParameters {
        positional: vec![Cell::String("west".into())],
        index: [("region".into(), 0)].into_iter().collect(),
    };
    let statement = "SELECT c.id, c.units FROM orders c WHERE c.region = @region";
    // The emulator does not enforce RBAC. The protocol fake separately checks
    // each class's signature; this exercises both bound clients end to end.
    {
        use base64::{engine::general_purpose::STANDARD, Engine as _};
        use munarium_matrix_adapter::EffectiveIdentity;
        use munarium_matrix_types::assets::{AuthorizationClassSpec, AuthorizationStrategy};
        let mut declaration = source(origin, true);
        declaration.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
        declaration.spec.authorization.max_authorization_classes = 2;
        declaration.spec.authorization.classes =
            [("alpha", "fixture:alpha"), ("beta", "fixture:beta")]
                .into_iter()
                .map(|(name, reference)| AuthorizationClassSpec {
                    name: name.into(),
                    access_level: 0,
                    compartments: vec![],
                    credential_ref: Some(reference.into()),
                })
                .collect();
        let alpha =
            CosmosAdapter::from_source_for_class(&declaration, "alpha", "fixture:alpha", |_| {
                Ok::<_, ()>(fictional_key())
            })
            .unwrap();
        let beta =
            CosmosAdapter::from_source_for_class(&declaration, "beta", "fixture:beta", |_| {
                Ok::<_, ()>(STANDARD.encode([9; 32]))
            })
            .unwrap();
        let identity_for = |name: &str, reference: &str| EffectiveIdentity {
            class: Some(name.into()),
            credential_ref: Some(reference.into()),
            principal: name.into(),
        };
        let a = alpha
            .execute_with_schema(
                statement,
                &parameters,
                &identity_for("alpha", "fixture:alpha"),
                limits(),
                &schema,
            )
            .await
            .unwrap();
        let b = beta
            .execute_with_schema(
                statement,
                &parameters,
                &identity_for("beta", "fixture:beta"),
                limits(),
                &schema,
            )
            .await
            .unwrap();
        assert_eq!(
            logical_result_hash(&a.result),
            logical_result_hash(&b.result)
        );
        let mismatch = alpha
            .execute_with_schema(
                statement,
                &parameters,
                &identity_for("beta", "fixture:beta"),
                limits(),
                &schema,
            )
            .await
            .unwrap_err();
        assert_eq!(mismatch.code, "policy_delegation_unavailable");
    }
    let first = adapter
        .execute_with_schema(
            statement,
            &parameters,
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    assert_eq!(first.result.rows.len(), 2);
    let mut worker_source = source(origin, true);
    worker_source.spec.connection["columns"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"event_date","type":"string"}));
    worker_source
        .spec
        .sync
        .as_mut()
        .unwrap()
        .projection
        .push("event_date".into());
    let worker_adapter = support::query_client(&worker_source).unwrap();
    let asset = munarium_matrix_types::parse_asset(include_str!(
        "../../../fixtures/cosmos-query/contract.yaml"
    ))
    .unwrap();
    assert!(asset
        .validate()
        .iter()
        .all(|finding| !munarium_matrix_types::validate::is_error(finding)));
    let Asset::QueryContract(contract) = asset else {
        panic!("expected query contract")
    };
    let today = chrono::Utc::now().date_naive();
    let yesterday = today.pred_opt().unwrap();
    let document_yaml = format!(
        r#"apiVersion: munarium.ioka.io/v1
kind: QueryDocument
metadata: {{name: cosmos-capture-document, version: 1}}
spec:
  outputPrefix: reports/cosmos-capture
  authorizationClass: {{accessLevel: 2, compartments: [sales]}}
  slices: {{dates: ["{today}", "{yesterday}"]}}
  sections:
    - name: orders
      contract: cosmos-capture@1
      sourceClass: restricted
      parameters:
        region: {{type: string, value: west}}
        as_of: {{slice: true}}
"#
    );
    let Asset::QueryDocument(document) =
        munarium_matrix_types::parse_asset(&document_yaml).unwrap()
    else {
        panic!("expected query document")
    };
    let section = &document.spec.sections[0];
    let backfill = munarium_matrix_workers::query_document::prepare_section(
        &document, section, &contract, "fixture", yesterday, today,
    )
    .unwrap_err();
    assert_eq!(backfill.code, "query_document_history_required");
    let mut intent = munarium_matrix_workers::query_document::prepare_section(
        &document, section, &contract, "fixture", today, today,
    )
    .unwrap();
    let domains = std::collections::BTreeMap::new();
    let query_identity = support::query_identity();
    let ctx = ExecuteContext {
        source_id: "fictional-cosmos",
        source_version: 1,
        dialect: "cosmos",
        pinned_domains: &domains,
        identity: &query_identity,
        authorization_class: AuthorizationClass {
            name: Some(support::QUERY_CLASS.into()),
            access_level: 2,
            compartments: vec!["sales".into()],
        },
        source_limits: limits(),
    };
    let server = MockServer::new();
    let (first_block, first_sealed) =
        execute_with_result(&worker_adapter, &server, &contract, &intent, &ctx)
            .await
            .unwrap();
    let EvidenceBlock::CompleteTable {
        evidence_id,
        manifest: first_manifest,
        ..
    } = first_block
    else {
        panic!("expected sealed table")
    };
    assert_eq!(
        first_manifest.logical_result_hash,
        logical_result_hash(&first_sealed)
    );
    assert_eq!(
        first_manifest.artifact_hash,
        artifact_hash(&server.evidence_bytes(&evidence_id).unwrap())
    );
    let verified = verify(&worker_adapter, &server, &contract, "fixture", &ctx).await;
    assert_eq!(verified.len(), 1);
    assert!(verified[0].ok, "{:?}", verified[0].failures);
    assert_eq!(
        verified[0].logical_result_hash.as_deref(),
        Some(first_manifest.logical_result_hash.as_str())
    );
    let before_fingerprint = worker_adapter.introspect().await.unwrap().1.fingerprint;
    let mut changed_source = worker_source;
    changed_source.spec.connection["columns"][4]["scale"] = json!(6);
    let changed_adapter = support::query_client(&changed_source).unwrap();
    let after_fingerprint = changed_adapter.introspect().await.unwrap().1.fingerprint;
    assert_ne!(before_fingerprint, after_fingerprint);
    let reverified = verify(&changed_adapter, &server, &contract, "fixture", &ctx).await;
    assert!(reverified[0].ok, "{:?}", reverified[0].failures);
    assert_eq!(
        reverified[0].logical_result_hash.as_deref(),
        Some(first_manifest.logical_result_hash.as_str())
    );
    insert_fixture(
        client,
        docs_url,
        "west",
        &json!({"id":"capture-new","region":"west","units":7,"amount":0.125,"active":true,"event_date":chrono::Utc::now().date_naive().to_string()}),
    )
    .await;
    let second = adapter
        .execute_with_schema(
            statement,
            &parameters,
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    assert_eq!(second.result.rows.len(), 3);
    intent.parameters.get_mut("as_of").unwrap().value =
        json!(chrono::Utc::now().date_naive().to_string());
    let (second_block, second_sealed) =
        execute_with_result(&worker_adapter, &server, &contract, &intent, &ctx)
            .await
            .unwrap();
    let EvidenceBlock::CompleteTable {
        evidence_id: second_evidence_id,
        manifest: second_manifest,
        ..
    } = second_block
    else {
        panic!("expected sealed table")
    };
    assert_eq!(
        second_manifest.logical_result_hash,
        logical_result_hash(&second_sealed)
    );
    assert_eq!(
        second_manifest.artifact_hash,
        artifact_hash(&server.evidence_bytes(&second_evidence_id).unwrap())
    );
    assert!(!second_manifest.completeness.truncated);
    assert_ne!(
        first_manifest.logical_result_hash,
        second_manifest.logical_result_hash
    );
    assert_eq!(
        second_manifest.snapshot_vector[0].isolation.as_deref(),
        Some("session requested; session token carried across pages only; no cross-request read-your-writes; no snapshot isolation")
    );
    assert_ne!(
        munarium_matrix_core::logical_result_hash(&first.result),
        munarium_matrix_core::logical_result_hash(&second.result)
    );
    let ordered = adapter
        .execute_with_schema(
            "SELECT c.id, c.units FROM orders c WHERE c.region = @region ORDER BY c.units",
            &parameters,
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    let units: Vec<_> = ordered
        .result
        .rows
        .iter()
        .map(|row| &row.cells[1])
        .collect();
    assert!(units
        .windows(2)
        .all(|pair| matches!(pair, [Cell::Int64(a), Cell::Int64(b)] if a <= b)));
    assert_eq!(units.len(), 3);
    let mut tight = limits();
    tight.max_rows = 1;
    let error = adapter
        .execute_with_schema(
            statement,
            &parameters,
            &support::query_identity(),
            tight,
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, "result_too_large");

    let cross = support::query_client(&source(origin, false)).unwrap();
    let ordered_by_predicate = cross
        .execute_with_schema(
            "SELECT c.id, c.units FROM orders c WHERE c.region = @region ORDER BY c.units",
            &parameters,
            &support::query_identity(),
            limits(),
            &schema,
        )
        .await
        .unwrap();
    let predicate_units: Vec<_> = ordered_by_predicate
        .result
        .rows
        .iter()
        .map(|row| &row.cells[1])
        .collect();
    assert_eq!(predicate_units, units);
    let cross_schema = ResultSchema {
        columns: vec![
            Column::new("id", "id", ColumnType::String).key(),
            Column::new("region", "region", ColumnType::String).key(),
            Column::new("units", "units", ColumnType::Int64),
        ],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let all = cross
        .execute_with_schema(
            "SELECT c.id, c.region, c.units FROM orders c WHERE c.units >= 0",
            &BoundParameters::default(),
            &support::query_identity(),
            limits(),
            &cross_schema,
        )
        .await
        .unwrap();
    assert!(all.result.rows.len() >= 4);

    for units in 100..112 {
        insert_fixture(
            client,
            docs_url,
            "west",
            &json!({"id":format!("group-{units}"),"region":"west","units":units,"amount":0.125,"active":true}),
        )
        .await;
    }

    // A GROUP BY response cannot be assumed complete merely because the REST
    // gateway omitted a continuation. The request uses the direct-execution
    // flags used by the Cosmos SDK; observe the pinned emulator separately;
    // the adapter continues to refuse grouped queries until completeness is
    // established for the supported gateway path.
    let grouped = client.post(docs_url)
        .header("x-ms-version", "2018-12-31")
        .header("x-ms-documentdb-isquery", "true")
        .header("x-ms-documentdb-partitionkey", json!(["west"]).to_string())
        .header("x-ms-max-item-count", "1")
        .header("x-ms-documentdb-query-iscontinuationexpected", "false")
        .header("x-ms-cosmos-query-optimisticdirectexecute", "true")
        .header("content-type", "application/query+json")
        .json(&json!({"query":"SELECT c.units, COUNT(1) AS n FROM orders c WHERE c.region = @region GROUP BY c.units","parameters":[{"name":"@region","value":"west"}]}))
        .send().await.unwrap();
    let grouped_status = grouped.status();
    let continuation = grouped
        .headers()
        .get("x-ms-continuation")
        .is_some_and(|v| !v.is_empty());
    let body: Value = grouped.json().await.unwrap();
    let groups = body
        .get("Documents")
        .and_then(Value::as_array)
        .map(Vec::len);
    println!("GROUP BY gateway probe: status={grouped_status}, groups={groups:?}, continuation={continuation}");
    assert_eq!(grouped_status, StatusCode::OK);
    assert_eq!(groups, Some(14));
    let total: u64 = body["Documents"]
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["n"].as_u64().unwrap())
        .sum();
    assert_eq!(total, 15);
    assert!(!continuation);
    let aggregates = client.post(docs_url)
        .header("x-ms-version", "2018-12-31")
        .header("x-ms-documentdb-isquery", "true")
        .header("x-ms-documentdb-partitionkey", json!(["west"]).to_string())
        .header("content-type", "application/query+json")
        .json(&json!({"query":"SELECT COUNT(c.units) AS n, SUM(c.units) AS total, MIN(c.units) AS lowest, MAX(c.units) AS highest, AVG(c.units) AS average FROM orders c WHERE c.region = @region","parameters":[{"name":"@region","value":"west"}]}))
        .send().await.unwrap();
    assert_eq!(aggregates.status(), StatusCode::OK);
    assert!(!aggregates
        .headers()
        .get("x-ms-continuation")
        .is_some_and(|v| !v.is_empty()));
    let aggregate_body: Value = aggregates.json().await.unwrap();
    let aggregate_rows = aggregate_body["Documents"].as_array().unwrap();
    assert_eq!(aggregate_rows.len(), 1);
    assert_eq!(aggregate_rows[0]["n"], 15);
    assert_eq!(aggregate_rows[0]["total"], 1283);
    assert_eq!(aggregate_rows[0]["lowest"], 5);
    assert_eq!(aggregate_rows[0]["highest"], 111);
    assert!((aggregate_rows[0]["average"].as_f64().unwrap() - 1283.0 / 15.0).abs() < 1e-10);
    let grouped_schema = ResultSchema {
        columns: vec![
            Column::new("units", "units", ColumnType::Int64).key(),
            Column::new("n", "n", ColumnType::Int64),
        ],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let mut grouped_limits = limits();
    grouped_limits.max_rows = 20;
    let grouped_result = adapter
        .execute_with_schema(
            "SELECT c.units, COUNT(c.units) AS n FROM orders c WHERE c.region = @region GROUP BY c.units",
            &parameters,
            &support::query_identity(),
            grouped_limits,
            &grouped_schema,
        )
        .await
        .unwrap();
    assert_eq!(grouped_result.result.rows.len(), 14);
    let grouped_count: i64 = grouped_result
        .result
        .rows
        .iter()
        .map(|row| match row.cells[1] {
            Cell::Int64(n) => n,
            _ => panic!("expected integer count"),
        })
        .sum();
    assert_eq!(grouped_count, 15);
    let refusal = adapter
        .execute_with_schema(
            "SELECT c.units, COUNT(1) AS n FROM orders c GROUP BY c.units",
            &BoundParameters::default(),
            &support::query_identity(),
            limits(),
            &grouped_schema,
        )
        .await
        .unwrap_err();
    assert_eq!(refusal.code, "not_covered");

    // Probe a grouped response larger than the gateway's usual page size.
    for index in 0..125 {
        let bucket = format!("{index:03}{}", "x".repeat(36_000));
        insert_fixture(
            client,
            docs_url,
            "west",
            &json!({"id":format!("large-group-{index}"),"region":"west","bucket":bucket}),
        )
        .await;
    }
    let large = client
        .post(docs_url)
        .header("x-ms-version", "2018-12-31")
        .header("x-ms-documentdb-isquery", "true")
        .header("x-ms-documentdb-partitionkey", json!(["west"]).to_string())
        .header("x-ms-max-item-count", "1")
        .header("content-type", "application/query+json")
        .json(&json!({"query":"SELECT c.bucket, COUNT(1) AS n FROM orders c WHERE c.region = @region GROUP BY c.bucket","parameters":[{"name":"@region","value":"west"}]}))
        .send()
        .await
        .unwrap();
    let large_status = large.status();
    let large_continuation = large
        .headers()
        .get("x-ms-continuation")
        .is_some_and(|v| !v.is_empty());
    assert_eq!(large_status, StatusCode::OK);
    let large_body: Value = large.json().await.unwrap();
    let large_groups = large_body["Documents"].as_array().unwrap().len();
    println!(
        "Large GROUP BY gateway probe: groups={large_groups}, continuation={large_continuation}"
    );
    assert_eq!(large_groups, 126); // 125 buckets and the undefined bucket.
    assert!(!large_continuation);

    // More than the adapter's 1,000-item request cap forces continuation.
    for index in 0..1001 {
        let region = if index % 2 == 0 { "east" } else { "west" };
        insert_fixture(
            client,
            docs_url,
            region,
            &json!({"id":format!("page-{index}"),"region":region,"units":index + 2000}),
        )
        .await;
    }
    let mut page_budget = limits();
    page_budget.max_rows = 1100;
    page_budget.max_bytes = 1024 * 1024;
    page_budget.timeout_ms = 30_000;
    let paged = cross
        .execute_with_schema(
            "SELECT c.id, c.region, c.units FROM orders c WHERE c.units >= 2000",
            &BoundParameters::default(),
            &support::query_identity(),
            page_budget,
            &cross_schema,
        )
        .await
        .unwrap();
    assert_eq!(paged.result.rows.len(), 1001);
    assert!(!paged.result.truncated);
}

async fn insert_fixture(client: &Client, docs_url: &str, partition: &str, document: &Value) {
    let response = client
        .post(docs_url)
        .header("x-ms-version", "2018-12-31")
        .header(
            "x-ms-documentdb-partitionkey",
            json!([partition]).to_string(),
        )
        .json(document)
        .send()
        .await
        .unwrap();
    assert_eq!(
        response.status(),
        StatusCode::CREATED,
        "emulator document fixture"
    );
}

async fn check_undefined_composite_positions(client: &Client, origin: &str, docs_url: &str) {
    let mut unexpected = Vec::new();
    for (partition, missing) in [
        ("missing-watermark", "units"),
        ("missing-tie-break", "sequence"),
    ] {
        let complete = json!({"id":"complete","region":partition,"units":12,"sequence":2,"amount":1,"active":true});
        insert_fixture(client, docs_url, partition, &complete).await;
        let mut incomplete = complete;
        incomplete["id"] = json!("incomplete");
        incomplete.as_object_mut().unwrap().remove(missing);
        insert_fixture(client, docs_url, partition, &incomplete).await;

        let request = client.post(docs_url)
            .header("x-ms-version", "2018-12-31")
            .header("x-ms-documentdb-isquery", "true")
            .header("x-ms-documentdb-partitionkey", json!([partition]).to_string())
            .header("content-type", "application/query+json")
            .json(&json!({"query":r#"SELECT c["id"] AS id FROM c ORDER BY c["units"] ASC, c["sequence"] ASC"#,"parameters":[]}));
        let mut documents = Vec::new();
        let mut continuation = None;
        for _ in 0..8 {
            let mut page = request.try_clone().unwrap();
            if let Some(token) = continuation.take() {
                page = page.header("x-ms-continuation", token);
            }
            let response = page.send().await.unwrap().error_for_status().unwrap();
            continuation = response
                .headers()
                .get("x-ms-continuation")
                .filter(|token| !token.is_empty())
                .cloned();
            let response = response.json::<Value>().await.unwrap();
            documents.extend_from_slice(response["Documents"].as_array().unwrap());
            if continuation.is_none() {
                break;
            }
        }
        assert!(
            continuation.is_none(),
            "emulator fixture did not finish paging"
        );
        assert!(documents
            .iter()
            .any(|document| document["id"] == "complete"));
        let included = documents
            .iter()
            .any(|document| document["id"] == "incomplete");
        println!("Composite ORDER BY returned the document missing {missing}: {included}");
        if !included {
            unexpected.push(format!(
                "ordered query omitted the document missing {missing}"
            ));
        }

        let mut doc = source(origin, true);
        doc.spec
            .connection
            .insert("partitionKey".into(), json!([partition]));
        doc.spec.connection["columns"]
            .as_array_mut()
            .unwrap()
            .push(json!({"name":"sequence","type":"int64"}));
        let sync = doc.spec.sync.as_mut().unwrap();
        sync.projection.push("sequence".into());
        let spec = sync.watermark.as_mut().unwrap();
        spec.column = "units".into();
        spec.tie_break = Some("sequence".into());
        let adapter = CosmosAdapter::from_source(&doc, |_| Ok::<_, ()>(fictional_key())).unwrap();
        let sync = doc.spec.sync.unwrap();
        let read = ReadMode::watermark(sync.watermark.as_ref().unwrap());
        let mut checkpoint = start();
        checkpoint.watermark = Some("10".into());
        checkpoint.tie_break = Some("1".into());
        for (phase, checkpoint) in [("initial", start()), ("resumed", checkpoint)] {
            let result = adapter
                .read_batch(
                    CONTAINER,
                    &sync.projection,
                    &checkpoint,
                    read,
                    &identity(),
                    limits(),
                )
                .await;
            match result {
                Err(refusal)
                    if refusal.code == "not_covered"
                        && refusal
                            .message
                            .contains(&format!("attribute '{missing}' is missing")) => {}
                result => {
                    unexpected.push(format!("{phase} read with missing {missing}: {result:?}"))
                }
            }
        }
    }
    assert!(unexpected.is_empty(), "{}", unexpected.join("\n"));
}
