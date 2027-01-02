// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::config::{AuthMode, Config, Role};
use crate::state::Caller;
use axum::{
    extract::State,
    routing::{get, post},
    Json, Router,
};
use munarium_matrix_types::contract::{EvidenceBlock, QueryIntent};
use serde_json::{json, Value};
use std::sync::{Arc, Mutex};

#[derive(Default)]
struct Captures {
    manifests: Vec<Value>,
    uploads: Vec<Value>,
}

#[tokio::test]
#[ignore = "needs a disposable PostgreSQL fixture"]
async fn two_classes_use_their_own_rows_and_evidence() {
    let store_url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
    let tail = store_url.split_once('@').unwrap().1;
    let admin = sqlx::PgPool::connect(&format!("postgres://matrix:matrix-dev@{tail}"))
        .await
        .unwrap();
    let id = uuid::Uuid::new_v4().simple().to_string();
    let short = &id[..12];
    let table = format!("class_fixture_{short}");
    let role_a = format!("class_a_{short}");
    let role_b = format!("class_b_{short}");
    let sql = format!("CREATE ROLE {role_a} LOGIN PASSWORD 'fixture'; CREATE ROLE {role_b} LOGIN PASSWORD 'fixture'; CREATE TABLE crm.{table} (id bigint PRIMARY KEY, segment text NOT NULL, effective_on date NOT NULL, updated_at timestamptz NOT NULL); INSERT INTO crm.{table} VALUES (1,'a','2026-01-01','2026-06-01T00:00:00Z'), (2,'b','2026-01-01','2026-05-01T00:00:00Z'); ALTER TABLE crm.{table} ENABLE ROW LEVEL SECURITY; CREATE POLICY a ON crm.{table} FOR SELECT TO {role_a} USING (segment='a'); CREATE POLICY b ON crm.{table} FOR SELECT TO {role_b} USING (segment='b'); GRANT USAGE ON SCHEMA crm TO {role_a}, {role_b}; GRANT SELECT ON crm.{table} TO {role_a}, {role_b};");
    sqlx::raw_sql(&sql).execute(&admin).await.unwrap();
    let env_a = format!("MATRIX_CLASS_A_{id}");
    let env_b = format!("MATRIX_CLASS_B_{id}");
    std::env::set_var(&env_a, format!("postgres://{role_a}:fixture@{tail}"));
    std::env::set_var(&env_b, format!("postgres://{role_b}:fixture@{tail}"));
    let store = munarium_matrix_store::MatrixStore::connect(&store_url, 4)
        .await
        .unwrap();
    store.migrate().await.unwrap();
    let tenant = format!("class-fixture-{short}");
    let source = format!("apiVersion: munarium.ioka.io/v1\nkind: DataSource\nmetadata: {{ name: fixture, version: 1 }}\nspec:\n  adapter: postgres\n  connection: {{ host: fixture, schema: crm, ledgerVersionId: ledger }}\n  credentialRef: env:{env_a}\n  egress: {{ allowHosts: [fixture] }}\n  authorization:\n    strategy: per_class_principals\n    classes:\n      - {{ name: a, accessLevel: 0, credentialRef: 'env:{env_a}' }}\n      - {{ name: b, accessLevel: 1, credentialRef: 'env:{env_b}' }}\n  sync:\n    mode: watermark\n    watermark: {{ column: updated_at, inclusive: false, tieBreak: id }}\n    entity: {{ table: {table}, key: [id] }}\n    projection: [id, segment, effective_on, updated_at]\n");
    let contract = format!("apiVersion: munarium.ioka.io/v1\nkind: QueryContract\nmetadata: {{ name: class-query, version: 1 }}\nspec:\n  source: fixture\n  statementByDialect:\n    postgres: {{ inline: 'SELECT id, segment FROM {table} ORDER BY id' }}\n  reads: {{ tables: [{table}], columns: [id, segment] }}\n  result:\n    columns:\n      id: {{ type: int64, key: true }}\n      segment: {{ type: string }}\n    columnOrder: [id, segment]\n    orderBy: [id]\n  policy: {{ authorization: source_native }}\n");
    let mapping = format!("apiVersion: munarium.ioka.io/v1\nkind: ClaimMapping\nmetadata: {{ name: class-mapping, version: 1 }}\nspec:\n  source: fixture\n  mode: shadow\n  entity: {{ table: {table}, key: [id], subjectTemplate: 'item.{{id}}' }}\n  properties:\n    segment: {{ column: segment, type: string }}\n  temporal:\n    validTime: {{ column: effective_on }}\n");
    for yaml in [&source, &contract, &mapping] {
        let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
        store.apply_asset(&tenant, &asset, yaml).await.unwrap();
    }
    let all_classes = format!("      - {{ name: a, accessLevel: 0, credentialRef: 'env:{env_a}' }}\n      - {{ name: b, accessLevel: 1, credentialRef: 'env:{env_b}' }}\n");
    for (class, level, reference) in [("a", 0, &env_a), ("b", 1, &env_b)] {
        let one_class = format!(
            "      - {{ name: {class}, accessLevel: {level}, credentialRef: 'env:{reference}' }}\n"
        );
        let single = source
            .replace(
                "name: fixture, version: 1",
                &format!("name: fixture-{class}, version: 1"),
            )
            .replace(&all_classes, &one_class);
        assert_ne!(single, source);
        let asset = munarium_matrix_types::parse_asset(&single).unwrap();
        let munarium_matrix_types::Asset::DataSource(single_source) = &asset else {
            panic!("data source")
        };
        assert_eq!(single_source.spec.authorization.classes.len(), 1);
        store.apply_asset(&tenant, &asset, &single).await.unwrap();
        let single_mapping = mapping
            .replace(
                "name: class-mapping, version: 1",
                &format!("name: class-mapping-{class}, version: 1"),
            )
            .replace("source: fixture", &format!("source: fixture-{class}"));
        let asset = munarium_matrix_types::parse_asset(&single_mapping).unwrap();
        store
            .apply_asset(&tenant, &asset, &single_mapping)
            .await
            .unwrap();
    }
    let captures = Arc::new(Mutex::new(Captures::default()));
    let app = Router::new()
        .route(
            "/v1/evidence",
            post(
                |State(c): State<Arc<Mutex<Captures>>>, Json(body): Json<Value>| async move {
                    let mut c = c.lock().unwrap();
                    c.manifests.push(body["manifest"].clone());
                    Json(json!({"evidence_id": format!("ev-fixture-{}", c.manifests.len())}))
                },
            ),
        )
        .route(
            "/v1/ingest/bulk",
            post(|Json(body): Json<Value>| async move {
                let names: Vec<_> = body["files"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|f| f["filename"].clone())
                    .collect();
                Json(json!({"bulk_id":"fixture", "needed":names}))
            }),
        )
        .route(
            "/v1/ingest/bulk/fixture/chunk",
            post(
                |State(c): State<Arc<Mutex<Captures>>>, Json(body): Json<Value>| async move {
                    c.lock()
                        .unwrap()
                        .uploads
                        .extend(body["files"].as_array().unwrap().iter().cloned());
                    Json(json!({"stored":1,"skipped_existing":0,"failed":0}))
                },
            ),
        )
        .route(
            "/v1/ingest/bulk/fixture/complete",
            post(|| async { Json(json!({"status":"completed","stored":1,"skipped_existing":0})) }),
        )
        .route(
            "/v1/versions/ledger/head",
            get(|| async { Json(json!({"head_seq":0})) }),
        )
        .route(
            "/v1/versions/ledger/facts",
            get(|| async { Json(json!({"facts":[]})) }),
        )
        .route(
            "/v1/versions/ledger/findings",
            post(|| async { Json(json!({"seq":1,"recorded":1})) }),
        )
        .with_state(captures.clone());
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
        auth: AuthMode::Disabled,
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
    let caller = Caller::new(tenant.clone(), "rw");
    for refusal in [
        crate::rest::op_probe(&state, &caller, "fixture", None, "test")
            .await
            .unwrap_err(),
        crate::rest::op_introspect(&state, &caller, "fixture", None, "test")
            .await
            .unwrap_err(),
    ] {
        assert_eq!(
            refusal.0.refusal.unwrap()["code"],
            "policy_delegation_unavailable"
        );
    }
    let mapping_job = ClaimedJob {
        id: "reconcile-multi".into(),
        tenant_id: tenant.clone(),
        target: "class-mapping".into(),
        entity: "a".into(),
        attempts: 1,
        is_document: false,
        is_query_document: false,
    };
    assert_eq!(
        run_one_reconcile(&state, &mapping_job, &mut JobTrace::default())
            .await
            .unwrap_err()
            .code,
        "sync_destination_not_isolated"
    );
    let one_class =
        format!("      - {{ name: a, accessLevel: 0, credentialRef: 'env:{env_a}' }}\n");
    let cdc_source = source
        .replace("name: fixture, version: 1", "name: fixture-cdc, version: 1")
        .replace(&all_classes, &one_class)
        .replace("mode: watermark", "mode: cdc");
    let cdc_mapping = mapping
        .replace(
            "name: class-mapping, version: 1",
            "name: class-cdc, version: 1",
        )
        .replace("source: fixture", "source: fixture-cdc");
    for yaml in [&cdc_source, &cdc_mapping] {
        let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
        store.apply_asset(&tenant, &asset, yaml).await.unwrap();
    }
    let cdc_job = ClaimedJob {
        target: "class-cdc".into(),
        ..mapping_job
    };
    assert_eq!(
        run_one_reconcile(&state, &cdc_job, &mut JobTrace::default())
            .await
            .unwrap_err()
            .code,
        "cdc_class_credentials_not_supported"
    );
    let refusal = crate::rest::op_enqueue_sync(&state, &caller, "fixture", None, "test")
        .await
        .unwrap_err();
    assert_eq!(
        refusal.0.refusal.unwrap()["code"],
        "sync_destination_not_isolated"
    );
    let queued_count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM matrix.sync_jobs WHERE tenant_id=$1")
            .bind(&tenant)
            .fetch_one(store.pool())
            .await
            .unwrap();
    assert_eq!(queued_count, 0);
    for (class, level, expected_id) in [("a", 0, 1), ("b", 1, 2)] {
        let intent: QueryIntent = serde_json::from_value(json!({"contract_version":"0.1.0", "kind":"structured_query", "contract":"class-query", "parameters":{}, "authorization":{"tenant":tenant,"access_level":level,"compartments":[]}, "limits":{"max_rows":100,"max_bytes":100000}})).unwrap();
        let (block, _) = crate::execute::execute_intent_timed(
            &state,
            &caller,
            "class-query",
            &intent,
            None,
            "test",
            |_| {},
        )
        .await
        .unwrap();
        let EvidenceBlock::CompleteTable { manifest, rows, .. } = block else {
            panic!("expected table")
        };
        assert_eq!(manifest.authorization_class.name.as_deref(), Some(class));
        assert_eq!(rows.len(), 1);
        assert_eq!(
            rows[0].cells[0].as_deref(),
            Some(expected_id.to_string().as_str())
        );
        let job = ClaimedJob {
            id: format!("sync-{class}"),
            tenant_id: tenant.clone(),
            target: "fixture".into(),
            entity: class.into(),
            attempts: 1,
            is_document: false,
            is_query_document: false,
        };
        let refusal = run_one_sync(&state, &job, &mut JobTrace::default())
            .await
            .unwrap_err();
        assert_eq!(refusal.code, "sync_destination_not_isolated");
        let single_job = ClaimedJob {
            target: format!("fixture-{class}"),
            ..job
        };
        run_one_sync(&state, &single_job, &mut JobTrace::default())
            .await
            .unwrap();
        let queued = store
            .enqueue_mapping(&tenant, &format!("class-mapping-{class}"), class)
            .await
            .unwrap();
        let mapping_job = store
            .claim_mapping_job("fixture", 300)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(mapping_job.id, queued);
        assert_eq!(mapping_job.entity, class);
        let mut trace = JobTrace::default();
        run_one_reconcile(&state, &mapping_job, &mut trace)
            .await
            .unwrap();
        // The pass is journaled (1.6.0), and the trace names the run it
        // opened so the job row can carry it.
        assert!(trace.journaled);
        assert!(trace
            .run_id
            .as_deref()
            .is_some_and(|r| r.starts_with("mrn-")));
        let reconciles = store
            .list_journal(
                &tenant,
                &munarium_matrix_store::journal::JournalQuery {
                    kind: Some("reconcile".into()),
                    limit: 10,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        assert!(reconciles.iter().any(|r| r.outcome == "ok"
            && r.asset_ref.as_deref() == Some(format!("class-mapping-{class}").as_str())
            && r.via.as_deref() == Some("scheduler")));
        store
            .finish_mapping_job(&queued, "done", trace.run_id.as_deref(), None)
            .await
            .unwrap();
    }
    {
        let captures = captures.lock().unwrap();
        assert_eq!(captures.uploads.len(), 2);
        for (class, id) in [("a", 1), ("b", 2)] {
            let upload = captures
                .uploads
                .iter()
                .find(|upload| upload["metadata"]["class"] == class)
                .unwrap();
            assert_eq!(
                upload["filename"].as_str().unwrap(),
                format!("fixture-{class}/{table}/{id}.md")
            );
            let class_manifests: Vec<_> = captures
                .manifests
                .iter()
                .filter(|m| m["authorization_class"]["name"] == class)
                .collect();
            assert_eq!(class_manifests.len(), 3, "query, sync and reconcile");
            assert!(class_manifests
                .iter()
                .all(|manifest| manifest["completeness"]["rows_covered"] == 1));
        }
    }
    fake.abort();
    drop(state);
    drop(store);
    sqlx::raw_sql(&format!("DROP TABLE crm.{table}; DROP OWNED BY {role_a}; DROP OWNED BY {role_b}; DROP ROLE {role_a}; DROP ROLE {role_b};")).execute(&admin).await.unwrap();
}
