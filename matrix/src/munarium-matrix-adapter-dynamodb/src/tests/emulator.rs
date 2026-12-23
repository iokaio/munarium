// SPDX-License-Identifier: Apache-2.0
use super::*;
use std::process::{Command, Stdio};

const AMD64: &str =
    "amazon/dynamodb-local@sha256:bc216b4351fab2299ed73511118405721ecc6e26d9a231344b08dc3e8bdddcaf";
const ARM64: &str =
    "amazon/dynamodb-local@sha256:446231fef0b932e294c58f308f83ba8a582eb87837c3d4a45b25a7994c623c93";

fn docker(args: &[&str]) -> Option<String> {
    let mut command = Command::new("docker");
    command.args(args).stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().into())
}

struct Container(String);

impl Container {
    async fn assert_removed(self) {
        let filter = format!("id={}", self.0);
        drop(self);

        // Docker can return from stop before the daemon finishes --rm.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            let matches = docker(&["ps", "--all", "--quiet", "--filter", &filter])
                .expect("could not list containers to verify DynamoDB Local cleanup");
            if matches.is_empty() {
                return;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "emulator container should be removed ({filter})"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
}

impl Drop for Container {
    fn drop(&mut self) {
        // --rm removes the container on stop, including on test failure.
        if docker(&["stop", "--time", "0", &self.0]).is_none() {
            eprintln!("DynamoDB Local: verify cleanup of {}", self.0);
        }
    }
}

#[tokio::test]
#[ignore = "opt-in Docker tier, run with --ignored --nocapture"]
async fn dynamodb_local_describes_and_pages_a_filtered_consistent_scan() {
    let Some(arch) = docker(&["info", "--format", "{{.Architecture}}"]) else {
        eprintln!("DynamoDB Local skipped: Docker daemon or CLI is unavailable");
        return;
    };
    let image = match arch.as_str() {
        "aarch64" | "arm64" => ARM64,
        "x86_64" | "amd64" => AMD64,
        _ => {
            eprintln!("DynamoDB Local skipped: no pinned image for Docker architecture {arch}");
            return;
        }
    };
    let name = format!("cv-dynamo-local-{}", std::process::id());
    let container = Container(
        docker(&[
            "run",
            "--detach",
            "--rm",
            "--name",
            &name,
            "-p",
            "127.0.0.1::8000",
            image,
            "-jar",
            "DynamoDBLocal.jar",
            "-inMemory",
            "-sharedDb",
        ])
        .expect("could not start the pinned DynamoDB Local image"),
    );
    let endpoint = format!(
        "http://{}/",
        docker(&["port", &container.0, "8000/tcp"])
            .expect("DynamoDB Local must have a loopback port")
    );
    let create = json!({
        "TableName": "Inventory", "BillingMode": "PAY_PER_REQUEST",
        "AttributeDefinitions": [{"AttributeName":"id","AttributeType":"S"}],
        "KeySchema": [{"AttributeName":"id","KeyType":"HASH"}],
    });
    let mut created = false;
    for _ in 0..40 {
        if transport::seed_local(&endpoint, "DynamoDB_20120810.CreateTable", create.clone()).await {
            created = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert!(
        created,
        "DynamoDB Local did not create its in-memory fixture"
    );
    for (id, n) in [("item-1", "1"), ("item-2", "2"), ("item-3", "3")] {
        assert!(
            transport::seed_local(
                &endpoint,
                "DynamoDB_20120810.PutItem",
                json!({
                    "TableName":"Inventory", "Item":{"id":{"S":id},"modified.on":{"N":n}}
                })
            )
            .await
        );
    }
    let adapter =
        DynamoAdapter::with_transport(config(), Transport::local(&endpoint, &egress()).unwrap())
            .unwrap();
    assert!(adapter.probe().await.unwrap().reachable);
    let initial = adapter
        .read_batch(
            "Inventory",
            &["id".into(), "modified.on".into()],
            &start(),
            ReadMode::of(SyncMode::Snapshot),
            &identity(),
            Limits {
                max_rows: 1,
                ..limits()
            },
        )
        .await
        .unwrap();
    assert_eq!(initial.records.len(), 1);
    assert!(initial.next_checkpoint.unwrap().event_position.is_some());
    let declaration = WatermarkSpec {
        column: "modified.on".into(),
        inclusive: false,
        tie_break: Some("id".into()),
    };
    let mode = ReadMode::watermark(&declaration);
    let mut cursor = Checkpoint {
        watermark: Some("1".into()),
        tie_break: Some("item-1".into()),
        ..start()
    };
    let mut seen = BTreeSet::new();
    let mut excluded = 0;
    let mut completed = false;
    for _ in 0..8 {
        let batch = adapter
            .read_batch(
                "Inventory",
                &["id".into(), "modified.on".into()],
                &cursor,
                mode,
                &identity(),
                Limits {
                    max_rows: 1,
                    ..limits()
                },
            )
            .await
            .unwrap();
        excluded += batch.excluded;
        for record in batch.records {
            assert!(seen.insert(record.row_key));
        }
        cursor = batch.next_checkpoint.unwrap();
        if cursor.event_position.is_none() {
            completed = true;
            break;
        }
    }
    assert!(completed);
    assert_eq!(
        seen,
        [r#"["item-2"]"#, r#"["item-3"]"#].map(str::to_owned).into()
    );
    assert_eq!(excluded, 1);
    assert_eq!(cursor.watermark.as_deref(), Some("3"));
    container.assert_removed().await;
    eprintln!("DynamoDB Local passed with {image}");
}

#[tokio::test]
#[ignore = "opt-in Docker tier, run with --ignored --nocapture"]
async fn dynamodb_local_executes_paginated_partiql_with_typed_results() {
    use munarium_matrix_core::{logical_result_hash, ResultSchema, RowIdRule};

    let arch = docker(&["info", "--format", "{{.Architecture}}"])
        .expect("DynamoDB Local requires a running Docker daemon");
    let image = match arch.as_str() {
        "aarch64" | "arm64" => ARM64,
        "x86_64" | "amd64" => AMD64,
        _ => panic!("no pinned DynamoDB Local image for this architecture"),
    };
    let name = format!("mx-partiql-local-{}", std::process::id());
    let container = Container(
        docker(&[
            "run",
            "--detach",
            "--rm",
            "--name",
            &name,
            "-p",
            "127.0.0.1::8000",
            image,
            "-jar",
            "DynamoDBLocal.jar",
            "-inMemory",
            "-sharedDb",
        ])
        .expect("could not start pinned DynamoDB Local"),
    );
    let endpoint = format!(
        "http://{}/",
        docker(&["port", &container.0, "8000/tcp"]).unwrap()
    );
    let mut seed = Command::new(if cfg!(windows) { "py" } else { "python3" });
    seed.arg(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../fixtures/dynamodb-query-document/seed.py"
    ))
    .args(["--endpoint", &endpoint])
    .stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        seed.creation_flags(0x08000000);
    }
    let seeded = seed
        .output()
        .expect("Python is required for the fictional fixture");
    assert!(
        seeded.status.success(),
        "fixture setup failed: {}",
        String::from_utf8_lossy(&seeded.stderr)
    );
    let repeated = seed
        .output()
        .expect("Python is required for the fictional fixture");
    assert!(
        !repeated.status.success(),
        "the fixture must not overwrite an existing table"
    );
    let source_yaml = include_str!("../../../../fixtures/dynamodb-query-document/source.yaml");
    let munarium_matrix_types::Asset::DataSource(mut source) =
        munarium_matrix_types::parse_asset(source_yaml).unwrap()
    else {
        panic!("expected a data source");
    };
    source
        .spec
        .connection
        .insert("emulatorEndpoint".into(), json!(endpoint));
    let config = DynamoConfig::from_data_source(&source).unwrap();
    let adapter = DynamoAdapter::new(config).unwrap();
    let schema = ResultSchema {
        columns: vec![
            Column::new("id", "id", ColumnType::String).key(),
            Column::new("version", "version", ColumnType::Int64).key(),
            Column::new("amount", "amount", ColumnType::Int64),
        ],
        row_id_rule: RowIdRule::Keys,
        order_by: vec![],
    };
    let params = BoundParameters {
        positional: vec![
            Value::String("customer-1".into()),
            Value::Date(chrono::NaiveDate::from_ymd_opt(2026, 1, 31).unwrap()),
        ],
        index: [("customer".into(), 0), ("as_of".into(), 1)]
            .into_iter()
            .collect(),
    };
    let query_limits = Limits {
        max_rows: 10,
        timeout_ms: 30_000,
        ..limits()
    };
    let sql = "SELECT \"id\", \"version\", \"amount\" FROM \"Inventory\" WHERE \"id\" = ? AND \"effective_at\" <= ?";
    let first = adapter
        .execute_with_schema(sql, &params, &identity(), query_limits, &schema)
        .await
        .expect("complete paginated read");
    assert_eq!(first.result.rows.len(), 2);
    assert!(!first.result.truncated);
    let mut class_source = source.clone();
    class_source.spec.authorization.strategy = AuthorizationStrategy::PerClassPrincipals;
    class_source.spec.authorization.classes[0].name = "low".into();
    class_source.spec.authorization.classes[0].credential_ref = Some("env:LOW_CLASS".into());
    let mut high_class = class_source.spec.authorization.classes[0].clone();
    high_class.name = "high".into();
    high_class.credential_ref = Some("env:HIGH_CLASS".into());
    class_source.spec.authorization.classes.push(high_class);
    let mut clients = Vec::new();
    for (class, reference, access, secret) in [
        ("low", "env:LOW_CLASS", "FixtureLowKey", "local-only-low"),
        (
            "high",
            "env:HIGH_CLASS",
            "FixtureHighKey",
            "local-only-high",
        ),
    ] {
        let class_config =
            DynamoConfig::from_data_source_for_class(&class_source, class, reference).unwrap();
        let credentials = json!({"accessKeyId": access, "secretAccessKey": secret}).to_string();
        let client =
            DynamoAdapter::new_for_class(class_config, class, reference, &credentials).unwrap();
        let class_identity = EffectiveIdentity {
            class: Some(class.into()),
            credential_ref: Some(reference.into()),
            principal: class.into(),
        };
        let result = client
            .execute_with_schema(sql, &params, &class_identity, query_limits, &schema)
            .await
            .expect("class-bound DynamoDB Local query");
        assert_eq!(result.result.rows.len(), 2);
        clients.push(client);
    }
    assert!(!Arc::ptr_eq(&clients[0].transport, &clients[1].transport));
    let scan = "SELECT \"id\", \"version\", \"amount\" FROM \"Inventory\"";
    assert_eq!(
        adapter
            .execute_with_schema(
                scan,
                &BoundParameters::default(),
                &identity(),
                query_limits,
                &schema
            )
            .await
            .unwrap_err()
            .code,
        "not_covered"
    );
    let declared_scan = format!(
        "{}{scan}",
        munarium_matrix_core::partiql::ALLOW_SCAN_ANNOTATION
    );
    let scan_result = adapter
        .execute_with_schema(
            &declared_scan,
            &BoundParameters::default(),
            &identity(),
            query_limits,
            &schema,
        )
        .await
        .expect("declared scan completes across pages");
    assert_eq!(scan_result.result.rows.len(), 2);
    assert_eq!(
        adapter
            .execute_with_schema(
                &declared_scan,
                &BoundParameters::default(),
                &identity(),
                Limits {
                    max_rows: 1,
                    ..query_limits
                },
                &schema,
            )
            .await
            .unwrap_err()
            .code,
        "budget_exceeded"
    );
    assert!(first
        .isolation
        .as_deref()
        .unwrap()
        .contains("no snapshot isolation"));
    let yaml =
        include_str!("../../../../fixtures/assets/valid/contract.dynamodb-customer-balance.yaml");
    let munarium_matrix_types::Asset::QueryContract(contract) =
        munarium_matrix_types::parse_asset(yaml).unwrap()
    else {
        panic!("expected a query contract");
    };
    let server = munarium_matrix_server_client::MockServer::new();
    let domains = std::collections::BTreeMap::new();
    let principal = identity();
    let context = munarium_matrix_workers::ExecuteContext {
        source_id: "inventory",
        source_version: 1,
        dialect: "dynamodb-partiql",
        pinned_domains: &domains,
        identity: &principal,
        authorization_class: munarium_matrix_core::AuthorizationClass::default(),
        source_limits: query_limits,
    };
    let (verified, fingerprint) = munarium_matrix_workers::verify_with_fingerprint(
        &adapter,
        &server,
        &contract,
        "fixture-tenant",
        &context,
    )
    .await
    .unwrap();
    assert_eq!(fingerprint, adapter.fingerprint.fingerprint);
    assert_eq!(verified.len(), 1);
    assert!(verified[0].ok, "{:?}", verified[0].failures);
    assert_eq!(server.evidence_count(), 1);
    assert!(verified[0].logical_result_hash.is_some());
    let mut scan_contract = contract.clone();
    scan_contract
        .spec
        .statement_by_dialect
        .get_mut("dynamodb-partiql")
        .unwrap()
        .inline = Some(format!(
        "{}SELECT id, version, amount FROM Inventory",
        munarium_matrix_core::partiql::ALLOW_SCAN_ANNOTATION
    ));
    let (scan_verified, _) = munarium_matrix_workers::verify_with_fingerprint(
        &adapter,
        &server,
        &scan_contract,
        "fixture-tenant",
        &context,
    )
    .await
    .expect("declared scan is compiled and sealed");
    assert!(scan_verified[0].ok, "{:?}", scan_verified[0].failures);
    // Both statements returned the same cells; the mock deduplicates evidence.
    assert_eq!(server.evidence_count(), 1);
    let limited = adapter
        .execute_with_schema(
            sql,
            &params,
            &identity(),
            Limits {
                max_rows: 1,
                ..query_limits
            },
            &schema,
        )
        .await
        .unwrap_err();
    assert_eq!(limited.code, "budget_exceeded");
    assert!(transport::seed_local(&endpoint, "DynamoDB_20120810.PutItem", json!({
        "TableName":"Inventory", "Item":{"id":{"S":"customer-1"}, "version":{"N":"2"}, "amount":{"N":"250"}, "effective_at":{"S":"2026-01-15"}}
    })).await);
    let second = adapter
        .execute_with_schema(sql, &params, &identity(), query_limits, &schema)
        .await
        .expect("second capture");
    assert_ne!(
        logical_result_hash(&first.result),
        logical_result_hash(&second.result)
    );
    container.assert_removed().await;
    eprintln!("DynamoDB Local PartiQL passed with {image}");
}
