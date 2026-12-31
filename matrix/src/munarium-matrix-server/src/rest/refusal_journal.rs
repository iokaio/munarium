// SPDX-License-Identifier: Apache-2.0
//! Refusals in the journal (1.6.0, M-02), on a real store.
//!
//! Before 1.6.0 an operation refused before its own journal call left no
//! row: a probe of a missing source, a sync of a source with no `sync:`
//! block, a 403 from a role check, an execute refused before the budget
//! step. A refused or failed job wrote its message into `run_id`, and a
//! reconcile pass was never journaled at all. Each test here fails on that
//! code.
//!
//! Gated on `MUNARIUM_MATRIX_TEST_DATABASE_URL` like the other store-backed
//! tests, and selected by `./test.ps1 -Postgres` with the `refusal_journal`
//! filter.

use crate::config::{AuthMode, Config, Role, StaticToken};
use crate::state::AppState;
use axum::http::{Request, StatusCode};
use munarium_matrix_store::journal::JournalQuery;
use munarium_matrix_store::queue::ClaimedJob;
use munarium_matrix_store::MatrixStore;
use munarium_matrix_types::dto::JournalEntry;
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

const RW: &str = "rj-rw";
const RO: &str = "rj-ro";
const MGMT: &str = "rj-mgmt";
const OTHER_MGMT: &str = "rj-other-mgmt";

async fn store() -> MatrixStore {
    let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL")
        .expect("MUNARIUM_MATRIX_TEST_DATABASE_URL");
    let store = MatrixStore::connect(&url, 3).await.unwrap();
    store.migrate().await.unwrap();
    store
}

fn tenant(name: &str) -> String {
    format!("rj-{name}-{}", uuid::Uuid::new_v4().simple())
}

/// A Matrix serving every role, with static tokens for `tenant` and one mgmt
/// token for `other`.
fn state(store: MatrixStore, tenant: &str, other: &str) -> Arc<AppState> {
    let t = |token: &str, tenant: &str, role: &str| StaticToken {
        token: token.into(),
        tenant: tenant.into(),
        role: role.into(),
    };
    let config = Config {
        role: Role::All,
        http_addr: "127.0.0.1:0".into(),
        ops_addr: "127.0.0.1:0".into(),
        grpc_addr: None,
        database_url: Some("postgres://unused".into()),
        db_max_conns: 3,
        auth: AuthMode::Static(vec![
            t(RW, tenant, "rw"),
            t(RO, tenant, "ro"),
            t(MGMT, tenant, "mgmt"),
            t(OTHER_MGMT, other, "mgmt"),
        ]),
        server_url: None,
        server_token_ref: None,
        server_inline_seal_bytes: Default::default(),
        target_server_version: "1.5.2".into(),
        max_concurrency: 8,
        egress_default_deny: true,
        log_format_json: false,
        instance_id: "test".into(),
        file_root: None,
        folder_root: None,
        static_token_file: None,
        promotion_min_identity_precision: 0.95,
        promotion_min_value_conformance: 0.99,
        operator: None,
        transport: crate::tls::Transport::plaintext(),
    };
    AppState::new(config, store)
}

async fn call(
    state: &Arc<AppState>,
    method: &str,
    path: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    body: &str,
) -> (StatusCode, Value) {
    call_with_expected_tenant(state, method, path, token, content_type, body, None).await
}

async fn call_with_expected_tenant(
    state: &Arc<AppState>,
    method: &str,
    path: &str,
    token: Option<&str>,
    content_type: Option<&str>,
    body: &str,
    expected: Option<&str>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if let Some(expected) = expected {
        req = req.header("x-munarium-expected-tenant", expected);
    }
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    if let Some(ct) = content_type {
        req = req.header("content-type", ct);
    }
    req = req.header("x-munarium-request-id", "rj-request");
    let resp = crate::rest::router(state.clone())
        .oneshot(req.body(axum::body::Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = resp.status();
    let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).into_owned())),
    )
}

async fn refusals(state: &Arc<AppState>, tenant: &str) -> Vec<JournalEntry> {
    state
        .store
        .list_journal(
            tenant,
            &JournalQuery {
                refusals_only: true,
                limit: 500,
                ..Default::default()
            },
        )
        .await
        .unwrap()
}

fn row<'a>(rows: &'a [JournalEntry], kind: &str) -> &'a JournalEntry {
    rows.iter()
        .find(|r| r.kind == kind)
        .unwrap_or_else(|| panic!("no refused `{kind}` row in {rows:#?}"))
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_filters_and_pages_correlated_rows_for_the_caller_only() {
    let t = tenant("filters");
    let other = tenant("filters-other");
    let state = state(store().await, &t, &other);
    let intent = include_str!("../../../../contract/examples/query-intent.structured.json");
    for (path, body) in [
        ("/v1/contracts/missing/verify", ""),
        ("/v1/contracts/missing/execute", intent),
        ("/v1/contracts/missing/verify", ""),
    ] {
        let (status, problem) = call(
            &state,
            "POST",
            path,
            Some(RO),
            Some("application/json"),
            body,
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}: {problem}");
    }
    // Same request id and asset, under a different tenant.
    let (status, _) = call(
        &state,
        "POST",
        "/v1/contracts/missing/verify",
        Some(OTHER_MGMT),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    // Also exclude a refusal with the same asset but a different request id.
    state
        .store
        .journal(
            &t,
            munarium_matrix_store::journal::JournalRecord::new("verify", "refused")
                .asset("QueryContract", "missing")
                .request(Some("unrelated".into()))
                .refused_as("invalid", "asset_invalid"),
        )
        .await
        .unwrap();
    let path = "/v1/journal?request_id=%20rj-request&asset=missing%20&kind=%20verify&source=&refusals=true&from=2000-01-01T00:00:00Z&to=2099-01-01T00:00:00Z&limit=1";
    let (status, first) = call(&state, "GET", path, Some(MGMT), None, "").await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let cursor = first["next_before"]
        .as_str()
        .expect("a second matching row");
    let page_path = format!("{path}&cursor={cursor}");
    let (status, second) = call(&state, "GET", &page_path, Some(MGMT), None, "").await;
    assert_eq!(status, StatusCode::OK, "{second}");
    for page in [&first, &second] {
        let entries = page["entries"].as_array().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0]["tenant"], t);
        assert_eq!(entries[0]["request_id"], "rj-request");
        assert_eq!(entries[0]["refusal_code"], "forbidden");
    }
    assert_ne!(first["entries"][0]["id"], second["entries"][0]["id"]);
    assert!(second.get("next_before").is_none());
    let (status, their_page) = call(&state, "GET", path, Some(OTHER_MGMT), None, "").await;
    assert_eq!(status, StatusCode::OK, "{their_page}");
    assert_eq!(their_page["entries"].as_array().unwrap().len(), 1);
    assert_eq!(their_page["entries"][0]["tenant"], other);
    assert!(their_page.get("next_before").is_none());

    // A cursor copied from another tenant can restrict ordering only.
    let (status, their_continuation) =
        call(&state, "GET", &page_path, Some(OTHER_MGMT), None, "").await;
    assert_eq!(status, StatusCode::OK, "{their_continuation}");
    assert!(their_continuation["entries"].as_array().unwrap().is_empty());
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_blank_filters_are_equivalent_to_omitted_filters() {
    let t = tenant("blank-filters");
    let state = state(store().await, &t, &tenant("other"));
    let id = state
        .store
        .journal(
            &t,
            munarium_matrix_store::journal::JournalRecord::new("verify", "ok").source("crm"),
        )
        .await
        .unwrap();
    for path in [
        "/v1/journal?kind=&source=%20&asset=&request_id=%20&refusals=&from=&to=&cursor=&limit=",
        "/v1/journal?source=%20crm%20&refusals=%20false%20",
    ] {
        let (status, page) = call(&state, "GET", path, Some(MGMT), None, "").await;
        assert_eq!(status, StatusCode::OK, "{path}: {page}");
        let rows = page["entries"].as_array().unwrap();
        assert_eq!(rows.len(), 1, "{path}: {page}");
        assert_eq!(rows[0]["id"], id);
    }
}

/// Each write refused before its own journal call leaves a refused row with
/// a code, and `GET /v1/journal?refusals=true` returns those rows and not the
/// operations that succeeded.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_every_refused_write_leaves_a_row_with_a_code() {
    let t = tenant("writes");
    let state = state(store().await, &t, &tenant("other"));
    let json = Some("application/json");

    for (path, body) in [
        ("/v1/datasources/missing/probe", ""),
        ("/v1/datasources/missing/introspect", ""),
        ("/v1/datasources/missing/sync", ""),
        ("/v1/contracts/missing/verify", ""),
        ("/v1/mappings/missing/run", ""),
        ("/v1/mappings/missing/promote", r#"{"decision_id":"d-1"}"#),
        ("/v1/mappings/missing/demote", r#"{"decision_id":"d-1"}"#),
    ] {
        let (status, body) = call(&state, "POST", path, Some(RW), json, body).await;
        assert!(status.is_client_error(), "{path}: {status} {body}");
    }

    // An apply that fails validation, and one that succeeds.
    let (status, _) = call(&state, "POST", "/v1/assets", Some(RW), None, "kind: [").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let yaml = include_str!("../../../../fixtures/assets/valid/datasource.crm.yaml");
    let (status, body) = call(&state, "POST", "/v1/assets", Some(RW), None, yaml).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Two early execute refusals: a tenant the token does not hold, and a
    // contract that does not exist. Both stop before the budget step.
    let intent = include_str!("../../../../contract/examples/query-intent.structured.json");
    let (status, _) = call(
        &state,
        "POST",
        "/v1/contracts/missing/execute",
        Some(RW),
        json,
        intent,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let mut own: Value = serde_json::from_str(intent).unwrap();
    own["authorization"]["tenant"] = Value::String(t.clone());
    let (status, _) = call(
        &state,
        "POST",
        "/v1/contracts/missing/execute",
        Some(RW),
        json,
        &own.to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);

    let rows = refusals(&state, &t).await;
    for (kind, code) in [
        ("probe", "not_covered"),
        ("introspect", "not_covered"),
        ("schedule_sync", "not_covered"),
        ("verify", "not_covered"),
        ("schedule_reconcile", "not_covered"),
        ("promote", "not_covered"),
        ("demote", "not_covered"),
        ("apply", "asset_invalid"),
    ] {
        let r = row(&rows, kind);
        assert_eq!(r.outcome, "refused", "{kind}");
        assert_eq!(r.refusal_code.as_deref(), Some(code), "{kind}");
        assert_eq!(r.request_id.as_deref(), Some("rj-request"), "{kind}");
        assert_eq!(r.via.as_deref(), Some("api"), "{kind}");
        assert_eq!(
            r.actor.as_deref(),
            Some(format!("{t}:rw").as_str()),
            "{kind}"
        );
    }
    assert_eq!(row(&rows, "probe").source.as_deref(), Some("missing"));
    let executes: Vec<_> = rows.iter().filter(|r| r.kind == "execute").collect();
    let mut codes: Vec<_> = executes
        .iter()
        .map(|r| r.refusal_code.clone().unwrap())
        .collect();
    codes.sort();
    assert_eq!(codes, ["not_covered", "policy_denied"], "{executes:#?}");
    assert!(executes
        .iter()
        .all(|r| r.asset_ref.as_deref() == Some("missing")));

    // Over the API, the refusals filter returns them and leaves out the
    // apply that succeeded.
    let (status, body) = call(
        &state,
        "GET",
        "/v1/journal?refusals=true&limit=500",
        Some(MGMT),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entries = body["entries"].as_array().unwrap();
    assert_eq!(entries.len(), rows.len());
    assert!(entries
        .iter()
        .all(|e| e["outcome"] == "refused" && e["refusal_code"].is_string()));
    let (_, all) = call(
        &state,
        "GET",
        "/v1/journal?kind=apply",
        Some(MGMT),
        None,
        "",
    )
    .await;
    assert!(all["entries"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["outcome"] == "ok"));
}

/// A 403 from a role check is journaled under the caller's tenant, never
/// another's. A 401 has no tenant: it writes no row and is counted.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_a_role_refusal_is_journaled_and_a_401_is_counted() {
    let t = tenant("roles");
    let other = tenant("roles-other");
    let state = state(store().await, &t, &other);

    let (status, _) = call(
        &state,
        "POST",
        "/v1/datasources/crm/probe",
        Some(RO),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &state,
        "POST",
        "/v1/datasources/crm/sync",
        Some(MGMT),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "mgmt cannot write");
    let (status, _) = call(&state, "GET", "/v1/journal", Some(RO), None, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let rows = refusals(&state, &t).await;
    let probe = row(&rows, "probe");
    assert_eq!(probe.refusal_code.as_deref(), Some("forbidden"));
    assert_eq!(probe.actor.as_deref(), Some(format!("{t}:ro").as_str()));
    assert_eq!(probe.source.as_deref(), Some("crm"));
    assert_eq!(
        row(&rows, "schedule_sync").actor.as_deref(),
        Some(format!("{t}:mgmt").as_str())
    );
    assert_eq!(
        row(&rows, "read_journal").refusal_code.as_deref(),
        Some("forbidden")
    );
    assert_eq!(rows.len(), 3, "{rows:#?}");

    // Tenant isolation: the other tenant's journal holds none of them.
    let (status, body) = call(
        &state,
        "GET",
        "/v1/journal?refusals=true",
        Some(OTHER_MGMT),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["entries"].as_array().unwrap().is_empty(), "{body}");

    // A 401 writes nothing and is counted by status.
    let before = refusals(&state, &t).await.len();
    let (status, _) = call(
        &state,
        "POST",
        "/v1/datasources/crm/probe",
        Some("wrong"),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = call(&state, "POST", "/v1/datasources/crm/probe", None, None, "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(refusals(&state, &t).await.len(), before);
    let metrics = state.metrics.render("all", "test");
    assert!(
        metrics
            .lines()
            .any(|l| l.starts_with("munarium_matrix_auth_refused_total")
                && l.contains("status=\"401\"")
                && l.trim_end().ends_with(" 2")),
        "{metrics}"
    );
}

fn claimed(id: &str, tenant: &str, target: &str, entity: &str) -> ClaimedJob {
    ClaimedJob {
        id: id.into(),
        tenant_id: tenant.into(),
        target: target.into(),
        entity: entity.into(),
        attempts: 1,
        is_document: false,
        is_query_document: false,
    }
}

async fn job_row(
    store: &MatrixStore,
    table: &str,
    id: &str,
) -> (String, Option<String>, Option<String>, Option<String>) {
    sqlx::query_as(&format!(
        "SELECT state, run_id, error_code, error_message FROM matrix.{table} WHERE id = $1"
    ))
    .bind(id)
    .fetch_one(store.pool())
    .await
    .unwrap()
}

/// A refused sync, document sync and reconcile job each keep the refusal's
/// code and message in their own columns, leave `run_id` empty because no
/// run opened, and are journaled.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_a_refused_job_records_its_error_and_is_journaled() {
    let t = tenant("jobs");
    let state = state(store().await, &t, &tenant("jobs-other"));
    let store = state.store.clone();

    let sync = store
        .enqueue_sync(&t, "missing", "source-native")
        .await
        .unwrap();
    crate::roles::handle_sync_job(&state, claimed(&sync, &t, "missing", "source-native")).await;
    let (st, run_id, code, message) = job_row(&store, "sync_jobs", &sync).await;
    assert_eq!(st, "failed");
    assert_eq!(run_id, None, "run_id holds only run ids");
    assert_eq!(code.as_deref(), Some("not_covered"));
    assert!(message.unwrap().contains("missing"));

    let doc = store.enqueue_document_sync(&t, "missing@1").await.unwrap();
    let mut doc_job = claimed(&doc, &t, "missing@1", "");
    doc_job.is_document = true;
    crate::roles::handle_sync_job(&state, doc_job).await;
    let (st, run_id, code, _) = job_row(&store, "sync_jobs", &doc).await;
    assert_eq!((st.as_str(), run_id), ("failed", None));
    assert_eq!(code.as_deref(), Some("source_unavailable"));

    let mapping = store
        .enqueue_mapping(&t, "missing", "source-native")
        .await
        .unwrap();
    crate::roles::handle_mapping_job(&state, claimed(&mapping, &t, "missing", "source-native"))
        .await;
    let (st, run_id, code, message) = job_row(&store, "mapping_jobs", &mapping).await;
    assert_eq!((st.as_str(), run_id), ("failed", None));
    assert_eq!(code.as_deref(), Some("not_covered"));
    assert!(message.is_some());

    let rows = refusals(&state, &t).await;
    let sync_row = row(&rows, "sync");
    assert_eq!(sync_row.source.as_deref(), Some("missing"));
    assert_eq!(sync_row.via.as_deref(), Some("scheduler"));
    assert_eq!(
        row(&rows, "document_sync").refusal_code.as_deref(),
        Some("source_unavailable")
    );
    let reconcile = row(&rows, "reconcile");
    assert_eq!(reconcile.asset_ref.as_deref(), Some("missing"));
    assert_eq!(reconcile.refusal_code.as_deref(), Some("not_covered"));
    assert_eq!(rows.len(), 3, "each job is journaled once: {rows:#?}");
}

/// Migration 0018 moves the messages 1.5 stored as run ids into
/// `error_message`, and leaves real run ids alone.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_the_migration_moves_legacy_messages_out_of_run_id() {
    let store = store().await;
    let t = tenant("legacy");
    let real_run = munarium_matrix_store::new_id("srn");
    for (id, state, run_id) in [
        (format!("{t}-msg"), "failed", "schema drift: column added"),
        (format!("{t}-run"), "failed", real_run.as_str()),
        (format!("{t}-done"), "done", "unexpected"),
    ] {
        sqlx::query(
            "INSERT INTO matrix.sync_jobs (id, tenant_id, source_name, entity, state, run_id)
             VALUES ($1, $2, 'crm', 'open', $3, $4)",
        )
        .bind(&id)
        .bind(&t)
        .bind(state)
        .bind(run_id)
        .execute(store.pool())
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO matrix.mapping_jobs (id, tenant_id, mapping_name, state, run_id)
         VALUES ($1, $2, 'm', 'failed', 'no ledger version')",
    )
    .bind(format!("{t}-map"))
    .bind(&t)
    .execute(store.pool())
    .await
    .unwrap();

    // Run the migration's data statements again, as an upgrade from 1.5
    // would run them once.
    let sql = include_str!("../../../munarium-matrix-store/migrations/0018_job_errors.sql");
    let data = &sql[sql.find("UPDATE").expect("the migration moves data")..];
    for statement in data.split(';').filter(|s| !s.trim().is_empty()) {
        sqlx::query(statement).execute(store.pool()).await.unwrap();
    }

    let (_, run_id, code, message) = job_row(&store, "sync_jobs", &format!("{t}-msg")).await;
    assert_eq!(run_id, None);
    assert_eq!(code, None, "1.5 never recorded the code");
    assert_eq!(message.as_deref(), Some("schema drift: column added"));
    let (_, run_id, _, message) = job_row(&store, "sync_jobs", &format!("{t}-run")).await;
    assert_eq!(run_id.as_deref(), Some(real_run.as_str()));
    assert_eq!(message, None);
    let (_, run_id, _, _) = job_row(&store, "sync_jobs", &format!("{t}-done")).await;
    assert_eq!(
        run_id.as_deref(),
        Some("unexpected"),
        "only failed jobs move"
    );
    let (_, run_id, _, message) = job_row(&store, "mapping_jobs", &format!("{t}-map")).await;
    assert_eq!(run_id, None);
    assert_eq!(message.as_deref(), Some("no ledger version"));

    for table in ["sync_jobs", "mapping_jobs"] {
        sqlx::query(&format!("DELETE FROM matrix.{table} WHERE tenant_id = $1"))
            .bind(&t)
            .execute(store.pool())
            .await
            .unwrap();
    }
}

async fn all_rows(state: &Arc<AppState>, tenant: &str) -> Vec<JournalEntry> {
    state
        .store
        .list_journal(
            tenant,
            &JournalQuery {
                limit: 500,
                ..Default::default()
            },
        )
        .await
        .unwrap()
}

/// The console matches its own action to Matrix's journal row by the
/// request id it sends. Every journaled document-source, denial,
/// query-document and MCP route keeps `x-munarium-request-id` on its row,
/// refused or ok, and a denial acknowledgement names the denial in
/// `asset_ref` rather than passing it off as a request id.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_every_journaled_route_keeps_the_request_id() {
    let t = tenant("request-id");
    let state = state(store().await, &t, &tenant("other"));
    let json = Some("application/json");

    // Document sources: two refused writes, three refused management reads.
    for (method, path, token) in [
        ("POST", "/v1/document-sources/missing/sync", RW),
        ("POST", "/v1/document-sources/missing/reset-pass", MGMT),
        ("GET", "/v1/document-sources/missing/status?itemId=x", RW),
        ("GET", "/v1/document-sources/missing/skips", RW),
        ("GET", "/v1/document-denials", RW),
    ] {
        let (status, body) = call(&state, method, path, Some(token), None, "").await;
        assert!(status.is_client_error(), "{path}: {status} {body}");
    }

    // Denials: one that is absent (refused) and one that is acknowledged.
    let absent = format!("ddn-{}", uuid::Uuid::new_v4());
    let (status, _) = call(
        &state,
        "POST",
        &format!("/v1/document-denials/{absent}/acknowledge"),
        Some(MGMT),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let denial = format!("ddn-{}", uuid::Uuid::new_v4());
    sqlx::query(
        "INSERT INTO matrix.document_source_cursors (tenant_id, asset_ref) VALUES ($1, 'docs@1')",
    )
    .bind(&t)
    .execute(state.store.pool())
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO matrix.document_source_denials (id, tenant_id, asset_ref, item_id, reason)
         VALUES ($1, $2, 'docs@1', 'item-1', 'deleted')",
    )
    .bind(&denial)
    .bind(&t)
    .execute(state.store.pool())
    .await
    .unwrap();
    let (status, body) = call(
        &state,
        "POST",
        &format!("/v1/document-denials/{denial}/acknowledge"),
        Some(MGMT),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Query documents over REST: a malformed slice and a missing document.
    for slice in ["not-a-date", "2026-01-01"] {
        let (status, body) = call(
            &state,
            "POST",
            "/v1/query-documents/missing/runs",
            Some(RW),
            json,
            &serde_json::json!({ "slice": slice }).to_string(),
        )
        .await;
        assert!(status.is_client_error(), "{slice}: {status} {body}");
    }

    // MCP: a tool that is not declared is refused before execution.
    let (status, body) = call(
        &state,
        "POST",
        "/mcp",
        Some(RW),
        json,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"contract.missing"}}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body.get("error").is_some(), "{body}");

    let rows = all_rows(&state, &t).await;
    let find = |kind: &str, outcome: &str, via: &str| {
        rows.iter()
            .filter(|r| r.kind == kind && r.outcome == outcome && r.via.as_deref() == Some(via))
            .collect::<Vec<_>>()
    };
    for (kind, outcome, via, count) in [
        ("enqueue_document_sync", "refused", "api", 1),
        ("reset_document_pass", "refused", "api", 1),
        ("read_document_status", "refused", "api", 1),
        ("read_document_skips", "refused", "api", 1),
        ("read_document_denials", "refused", "api", 1),
        ("ack_document_denial", "refused", "api", 1),
        ("ack_document_denial", "ok", "api", 1),
        ("enqueue_query_document", "refused", "api", 2),
        ("execute", "refused", "mcp", 1),
    ] {
        let found = find(kind, outcome, via);
        assert_eq!(found.len(), count, "{kind} {outcome} via {via}: {rows:#?}");
        for r in found {
            assert_eq!(
                r.request_id.as_deref(),
                Some("rj-request"),
                "{kind} {outcome}: {r:#?}"
            );
        }
    }
    assert_eq!(
        find("ack_document_denial", "refused", "api")[0]
            .asset_ref
            .as_deref(),
        Some(absent.as_str())
    );
    assert_eq!(
        find("ack_document_denial", "ok", "api")[0]
            .asset_ref
            .as_deref(),
        Some(denial.as_str())
    );
    let mcp = find("execute", "refused", "mcp")[0];
    assert_eq!(mcp.refusal_code.as_deref(), Some("contract_not_found"));
    assert_eq!(mcp.asset_ref.as_deref(), Some("contract.missing"));
}

const DECISION_MAPPING: &str = "evaluation-allotment-amount";
const DECISION_STATUS: &str = "/v1/mappings/evaluation-allotment-amount/promotion";
const DECISION_PROMOTE: &str = "/v1/mappings/evaluation-allotment-amount/promote";
const DECISION_DEMOTE: &str = "/v1/mappings/evaluation-allotment-amount/demote";
const DECISION_ROLLBACK: &str = "/v1/mappings/evaluation-allotment-amount/rollback";

async fn decision_fixture(label: &str) -> (String, Arc<AppState>, String) {
    let tenant_id = tenant(label);
    let mut state = state(store().await, &tenant_id, &tenant("decision-other"));
    Arc::get_mut(&mut state).unwrap().config.server_url = Some("http://127.0.0.1:1".into());
    let yaml = include_str!("../../../../fixtures/clearview/mode-c-authoritative-mapping.yaml");
    let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
    state
        .store
        .apply_asset(&tenant_id, &asset, yaml)
        .await
        .unwrap();
    let run_id = format!("{tenant_id}-run");
    sqlx::query(
        "INSERT INTO matrix.mapping_runs
                 (id, tenant_id, mapping_name, state, observations, ended_at)
                 VALUES ($1,$2,$3,'ok',10,now())",
    )
    .bind(&run_id)
    .bind(&tenant_id)
    .bind(DECISION_MAPPING)
    .execute(state.store.pool())
    .await
    .unwrap();
    (tenant_id, state, run_id)
}

async fn decision(
    state: &Arc<AppState>,
    path: &str,
    body: Value,
    expected_tenant: Option<&str>,
) -> (StatusCode, Value) {
    call_with_expected_tenant(
        state,
        "POST",
        path,
        Some(RW),
        Some("application/json"),
        &body.to_string(),
        expected_tenant,
    )
    .await
}

fn expected_promotion(status: &Value) -> Value {
    serde_json::json!({
        "mapping_version": status["promoted_version"],
        "promoted_at": status["promoted_at"],
    })
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_conditional_decisions_pin_the_review_and_record_reason() {
    use serde_json::json;

    let (t, state, run_id) = decision_fixture("conditional").await;
    let promotion =
        |id| json!({"decision_id":"PROMOTE", "expected_run":{"mapping_version":2,"run_id":id}});
    let (status, stale) = decision(&state, DECISION_PROMOTE, promotion("older"), Some(&t)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["refusal"]["code"], "stale_review");

    let (status, promoted) = decision(&state, DECISION_PROMOTE, promotion(&run_id), Some(&t)).await;
    assert_eq!(status, StatusCode::OK, "{promoted}");
    let (_, whoami) = call(&state, "GET", "/v1/whoami", Some(RW), None, "").await;
    assert_eq!(promoted["principal"], whoami);
    let reviewed = expected_promotion(&promoted);
    let stale_request = json!({"decision_id":"STALE", "reason":"not recorded",
        "expected_promotion":{"mapping_version":2, "promoted_at":"an older row"}});
    for route in [DECISION_DEMOTE, DECISION_ROLLBACK] {
        let (status, body) = decision(&state, route, stale_request.clone(), Some(&t)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(body["refusal"]["code"], "stale_review");
        assert_eq!(
            state
                .store
                .active_promotion(&t, DECISION_MAPPING)
                .await
                .unwrap()
                .unwrap()
                .promoted_at,
            reviewed["promoted_at"].as_str().unwrap()
        );
    }

    let (status, rollback) = decision(
        &state,
        DECISION_ROLLBACK,
        json!({
            "decision_id":"UNDO", "reason":"Restore prior claims", "expected_promotion":reviewed,
        }),
        Some(&t),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rollback}");
    assert_eq!(rollback["principal"], whoami);

    let demote = |id| {
        json!({"decision_id":id, "reason":"Retire the mapping",
        "expected_promotion":reviewed})
    };
    let (a, b) = tokio::join!(
        decision(&state, DECISION_DEMOTE, demote("CLOSE-A"), Some(&t)),
        decision(&state, DECISION_DEMOTE, demote("CLOSE-B"), Some(&t)),
    );
    let (winner, loser, winner_id) = if a.0 == StatusCode::OK {
        (a, b, "CLOSE-A")
    } else {
        (b, a, "CLOSE-B")
    };
    assert_eq!(winner.0, StatusCode::OK, "{}", winner.1);
    assert_eq!(winner.1["principal"], whoami);
    assert_eq!(loser.0, StatusCode::CONFLICT, "{}", loser.1);
    assert_eq!(loser.1["refusal"]["code"], "stale_review");
    assert!(state
        .store
        .active_promotion(&t, DECISION_MAPPING)
        .await
        .unwrap()
        .is_none());

    let (status, journal) = call(&state, "GET", "/v1/journal", Some(MGMT), None, "").await;
    assert_eq!(status, StatusCode::OK, "{journal}");
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(
        entries
            .iter()
            .filter(|row| row["kind"] == "demote" && row["outcome"] == "ok")
            .count(),
        1
    );
    for (decision_id, reason) in [
        (winner_id, "Retire the mapping"),
        ("UNDO", "Restore prior claims"),
    ] {
        let row = entries
            .iter()
            .find(|row| row["decision_id"] == decision_id)
            .unwrap();
        assert_eq!(row["reason"], reason);
        assert_eq!(row["request_id"], "rj-request");
    }

    // Reusing the ticket for a new promotion cannot make an old review current.
    let (status, body) = decision(&state, DECISION_PROMOTE, promotion(&run_id), Some(&t)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = decision(&state, DECISION_DEMOTE, demote("REPLAY"), Some(&t)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_expected_tenant_rejects_reads_and_writes_before_effects() {
    use munarium_matrix_proto::v1::matrix_query_server::MatrixQuery;
    use munarium_matrix_proto::v1::{ListQueryDocumentSlicesRequest, RunQueryDocumentRequest};
    use serde_json::json;

    let (t, state, _) = decision_fixture("expected-tenant").await;
    let (status, body) = decision(
        &state,
        DECISION_PROMOTE,
        json!({"decision_id":"LEGACY"}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = decision(
        &state,
        DECISION_DEMOTE,
        json!({"decision_id":"WRONG-TENANT"}),
        Some("another-tenant"),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["refusal"]["code"], "tenant_mismatch");
    for (method, path, body) in [
        ("GET", DECISION_STATUS, ""),
        ("GET", "/healthdata", ""),
        (
            "POST",
            "/mcp",
            r#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#,
        ),
    ] {
        let (status, body) = call_with_expected_tenant(
            &state,
            method,
            path,
            Some(RW),
            Some("application/json"),
            body,
            Some("another-tenant"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["refusal"]["code"], "tenant_mismatch");
    }
    assert_eq!(
        state
            .store
            .active_promotion(&t, DECISION_MAPPING)
            .await
            .unwrap()
            .unwrap()
            .decision_id,
        "LEGACY"
    );

    let grpc = crate::grpc::MatrixQuerySvc::new(state.clone());
    let read = grpc
        .list_query_document_slices(grpc_mismatched_tenant::<ListQueryDocumentSlicesRequest>())
        .await
        .unwrap_err();
    let write = grpc
        .run_query_document(grpc_mismatched_tenant::<RunQueryDocumentRequest>())
        .await
        .unwrap_err();
    for refused in [read, write] {
        assert_eq!(refused.code(), tonic::Code::PermissionDenied);
        assert_eq!(refused.message(), "tenant_mismatch");
    }

    let (status, body) = call(&state, "GET", DECISION_STATUS, Some(RW), None, "").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["promoted"], true);
    let (status, body) = decision(
        &state,
        DECISION_DEMOTE,
        json!({"decision_id":"LEGACY-DEMOTE"}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["promoted"], false);
    assert_eq!(body["principal"]["tenant"], t);
    assert_eq!(body["principal"]["roles"], json!(["rw"]));
    assert!(body["principal"].get("subject").is_none());
    let (status, body) = decision(
        &state,
        DECISION_DEMOTE,
        json!({"decision_id":"LEGACY-NONE"}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
}

fn grpc_mismatched_tenant<T: Default>() -> tonic::Request<T> {
    let mut request = tonic::Request::new(T::default());
    request
        .metadata_mut()
        .insert("authorization", format!("Bearer {RW}").parse().unwrap());
    request.metadata_mut().insert(
        "x-munarium-expected-tenant",
        "another-tenant".parse().unwrap(),
    );
    request
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_reset_pass_preserves_a_replacement_enumeration() {
    let t = tenant("reset-review");
    let state = state(store().await, &t, &tenant("reset-other"));
    let yaml = include_str!("../../../../fixtures/assets/valid/document-source.folder.yaml");
    let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
    let name = &asset.metadata().name;
    let asset_ref = asset.metadata().asset_ref();
    state.store.apply_asset(&t, &asset, yaml).await.unwrap();
    let key = munarium_matrix_store::document_sources::DocumentSourceKey {
        tenant: t.clone(),
        asset_ref: asset_ref.clone(),
    };
    let set_pass = |id| {
        sqlx::query(
            "INSERT INTO matrix.document_source_cursors AS checkpoint
                (tenant_id, asset_ref, scope_id, enumeration_id, enumeration_epoch)
             VALUES ($1, $2, 'review-fixture', $3, 1)
             ON CONFLICT (tenant_id, asset_ref) DO UPDATE
                 SET enumeration_id = EXCLUDED.enumeration_id,
                     enumeration_epoch = checkpoint.enumeration_epoch + 1",
        )
        .bind(&t)
        .bind(&asset_ref)
        .bind(id)
        .execute(state.store.pool())
    };
    set_pass("original").await.unwrap();
    let pass_path = format!("/v1/document-sources/{name}/pass");
    let (status, pass) = call(&state, "GET", &pass_path, Some(MGMT), None, "").await;
    assert_eq!(status, StatusCode::OK, "{pass}");
    assert_eq!(pass["assetRef"], asset_ref);
    assert_eq!(pass["enumerationId"], "original");

    set_pass("replacement").await.unwrap();
    let reset_path = |id: &str| {
        format!(
        "/v1/document-sources/{name}/reset-pass?expectedAssetRef={asset_ref}&expectedEnumerationId={id}"
    )
    };
    let (status, stale) = call(
        &state,
        "POST",
        &reset_path("original"),
        Some(MGMT),
        None,
        "",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["refusal"]["code"], "stale_review");
    assert_eq!(
        state.store.document_pass_id(&key).await.unwrap().as_deref(),
        Some("replacement")
    );
    let replacement = reset_path("replacement");
    let winner = assert_one_review_winner(tokio::join!(
        call(&state, "POST", &replacement, Some(MGMT), None, ""),
        call(&state, "POST", &replacement, Some(MGMT), None, ""),
    ));
    assert_eq!(winner["reset"], true);
    assert_eq!(winner["principal"]["tenant"], t);
    assert!(state.store.document_pass_id(&key).await.unwrap().is_none());
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_apply_refuses_when_another_apply_created_the_reviewed_asset() {
    let t = tenant("apply-review");
    let state = state(store().await, &t, &tenant("apply-other"));
    let yaml = include_str!("../../../../fixtures/clearview/mode-c-authoritative-mapping.yaml");
    let app = crate::rest::router(state.clone());
    let req = || {
        Request::post("/v1/assets")
            .header("authorization", format!("Bearer {RW}"))
            .header("x-munarium-expected-asset-version", "0")
            .body(axum::body::Body::from(yaml))
            .unwrap()
    };
    let (first, second) = tokio::join!(app.clone().oneshot(req()), app.oneshot(req()));
    let (first, second) = (first.unwrap(), second.unwrap());
    let (ok, stale) = if first.status() == StatusCode::OK {
        (first, second)
    } else {
        (second, first)
    };
    assert_eq!(ok.status(), StatusCode::OK);
    assert_eq!(stale.status(), StatusCode::CONFLICT);
    let body = axum::body::to_bytes(stale.into_body(), usize::MAX)
        .await
        .unwrap();
    let problem: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(problem["refusal"]["code"], "stale_review");
    let (_, journal) = call(&state, "GET", "/v1/journal", Some(MGMT), None, "").await;
    assert_eq!(
        journal["entries"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|row| row["kind"] == "apply" && row["outcome"] == "ok")
            .count(),
        1
    );
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_expected_tenant_requires_authentication() {
    use munarium_matrix_proto::v1::{matrix_query_server::MatrixQuery, RunQueryDocumentRequest};

    let tenant_id = "tenant-default";
    let mut state = state(store().await, tenant_id, &tenant("unverified-other"));
    Arc::get_mut(&mut state).unwrap().config.auth = AuthMode::Disabled;
    let name = tenant("unverified");
    let yaml = include_str!("../../../../fixtures/assets/valid/datasource.crm.yaml")
        .replace("name: crm", &format!("name: {name}"));
    let (status, body) = call_with_expected_tenant(
        &state,
        "POST",
        "/v1/assets",
        None,
        None,
        &yaml,
        Some(tenant_id),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(body["refusal"]["code"], "tenant_unverified");
    assert!(matches!(
        state.store.get_asset(tenant_id, "DataSource", &name).await,
        Err(munarium_matrix_store::StoreError::NotFound { .. })
    ));

    for (method, path, body) in [
        ("GET", "/v1/whoami", ""),
        (
            "POST",
            "/mcp",
            r#"{"jsonrpc":"2.0","method":"tools/list","id":1}"#,
        ),
    ] {
        let (status, body) = call_with_expected_tenant(
            &state,
            method,
            path,
            None,
            Some("application/json"),
            body,
            Some(tenant_id),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["refusal"]["code"], "tenant_unverified");
    }

    let grpc = crate::grpc::MatrixQuerySvc::new(state.clone());
    let mut run = tonic::Request::new(RunQueryDocumentRequest::default());
    run.metadata_mut().insert(
        crate::operator::EXPECTED_TENANT_HEADER,
        tonic::metadata::MetadataValue::from_static(tenant_id),
    );
    let refused = grpc.run_query_document(run).await.unwrap_err();
    assert_eq!(refused.code(), tonic::Code::PermissionDenied);
    assert_eq!(refused.message(), "tenant_unverified");

    let (status, body) = call(&state, "POST", "/v1/assets", None, None, &yaml).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["principal"]["auth_disabled"], true);
}

fn assert_one_review_winner((a, b): ((StatusCode, Value), (StatusCode, Value))) -> Value {
    let (winner, loser) = if a.0 == StatusCode::OK {
        (a, b)
    } else {
        (b, a)
    };
    assert_eq!(winner.0, StatusCode::OK, "{}", winner.1);
    assert_eq!(loser.0, StatusCode::CONFLICT, "{}", loser.1);
    assert_eq!(loser.1["refusal"]["code"], "stale_review");
    winner.1
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_concurrent_mapping_promotions_share_the_review() {
    use serde_json::json;

    let (tenant, state, run) = decision_fixture("promote-race").await;
    let promote = |id| {
        json!({
            "decision_id": id,
            "expected_run": {"mapping_version":2,"run_id":run}
        })
    };
    let winner = assert_one_review_winner(tokio::join!(
        decision(&state, DECISION_PROMOTE, promote("FIRST"), Some(&tenant)),
        decision(&state, DECISION_PROMOTE, promote("SECOND"), Some(&tenant)),
    ));
    let (_, journal) = call(&state, "GET", "/v1/journal", Some(MGMT), None, "").await;
    let successes: Vec<_> = journal["entries"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["kind"] == "promote" && row["outcome"] == "ok")
        .collect();
    assert_eq!(successes.len(), 1);
    assert_eq!(successes[0]["decision_id"], winner["decision_id"]);
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_promote_and_apply_serialize_the_review() {
    use serde_json::json;

    let (tenant, state, run) = decision_fixture("apply-promote-race").await;
    let yaml = include_str!("../../../../fixtures/clearview/mode-c-authoritative-mapping.yaml")
        .replacen("  version: 2", "  version: 3", 1);
    let app = crate::rest::router(state.clone());
    let apply = async {
        let resp = app
            .oneshot(
                Request::post("/v1/assets")
                    .header("authorization", format!("Bearer {RW}"))
                    .header("x-munarium-expected-asset-version", "2")
                    .header("x-munarium-decision-reason", "Apply the reviewed mapping")
                    .body(axum::body::Body::from(yaml))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status();
        let body = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    };
    assert_one_review_winner(tokio::join!(
        decision(
            &state,
            DECISION_PROMOTE,
            json!({
                "decision_id": "PROMOTE",
                "expected_run": {"mapping_version":2,"run_id":run}
            }),
            Some(&tenant)
        ),
        apply,
    ));
    let (_, journal) = call(&state, "GET", "/v1/journal", Some(MGMT), None, "").await;
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(
        entries
            .iter()
            .filter(|row| row["outcome"] == "ok" && row["kind"] != "whoami")
            .count(),
        1,
        "{journal}"
    );
    let apply = entries.iter().find(|row| row["kind"] == "apply").unwrap();
    assert_eq!(apply["reason"], "Apply the reviewed mapping");
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn refusal_journal_reviewed_rollback_retries_partial_work_and_rejects_duplicates() {
    use axum::{extract::State, http::HeaderMap, routing::post, Json, Router};
    use munarium_matrix_store::ProposalRow;
    use serde_json::json;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Claims {
        attempts: Vec<String>,
        accepted: HashMap<String, Value>,
    }
    #[derive(Default)]
    struct Stub {
        claims: tokio::sync::Mutex<Claims>,
        first_request: tokio::sync::Notify,
        release_first: tokio::sync::Notify,
    }
    async fn propose(
        State(stub): State<Arc<Stub>>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let key = headers["idempotency-key"].to_str().unwrap().to_owned();
        let attempt = {
            let mut claims = stub.claims.lock().await;
            claims.attempts.push(key.clone());
            claims.attempts.len()
        };
        if attempt == 1 {
            stub.first_request.notify_one();
            stub.release_first.notified().await;
        }
        if attempt == 2 {
            return (StatusCode::SERVICE_UNAVAILABLE, Json(json!({})));
        }
        let mut claims = stub.claims.lock().await;
        if let Some(original) = claims.accepted.get(&key) {
            assert_eq!(original, &body, "the replay must send the original body");
        } else {
            claims.accepted.insert(key.clone(), body);
        }
        (
            StatusCode::OK,
            Json(json!({"claim":{"id":format!("restored-{key}"),"status":"accepted"}})),
        )
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let stub = Arc::new(Stub::default());
    let router = Router::new()
        .route("/v1/versions/{id}/claims", post(propose))
        .with_state(stub.clone());
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let (tenant, mut state, run) = decision_fixture("rollback-retry").await;
    Arc::get_mut(&mut state).unwrap().config.server_url = Some(format!("http://{address}"));
    let (_, promoted) = decision(
        &state,
        DECISION_PROMOTE,
        json!({
            "decision_id":"PROMOTE", "expected_run":{"mapping_version":2,"run_id":run}
        }),
        Some(&tenant),
    )
    .await;
    let reviewed = expected_promotion(&promoted);
    let make_proposal = |key: &str| ProposalRow {
        idempotency_key: key.into(),
        mapping_ref: format!("{DECISION_MAPPING}@2"),
        version_id: "fixture-version".into(),
        subject: key.into(),
        property: "amount".into(),
        value: "42".into(),
        claim_type: "proposal".into(),
        supersedes_id: None,
        prior_value: Some("41".into()),
        claim_id: format!("claim-{key}"),
        status: "accepted".into(),
        row_key: key.into(),
        evidence_id: None,
        rolled_back_by: None,
    };
    for key in ["first", "second"] {
        state
            .store
            .record_proposal(&tenant, &make_proposal(key))
            .await
            .unwrap();
    }
    let rollback = |id| {
        json!({
            "decision_id":id, "expected_promotion":reviewed, "reason":"Restore prior claims"
        })
    };
    let first_attempt = decision(&state, DECISION_ROLLBACK, rollback("UNDO"), Some(&tenant));
    let while_pending = async {
        tokio::time::timeout(
            std::time::Duration::from_secs(10),
            stub.first_request.notified(),
        )
        .await
        .unwrap();
        sqlx::query(
            "SELECT 1 FROM matrix.mapping_promotions WHERE tenant_id = $1 FOR UPDATE NOWAIT",
        )
        .bind(&tenant)
        .fetch_one(state.store.pool())
        .await
        .expect("rollback must release the promotion row before making HTTP calls");
        let (status, duplicate) =
            decision(&state, DECISION_ROLLBACK, rollback("UNDO"), Some(&tenant)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{duplicate}");
        assert_eq!(duplicate["refusal"]["code"], "stale_review");
        stub.release_first.notify_one();
    };
    let ((status, _), ()) = tokio::join!(first_attempt, while_pending);
    assert!(status.is_server_error());
    assert_eq!(stub.claims.lock().await.accepted.len(), 1);

    let (status, different) =
        decision(&state, DECISION_ROLLBACK, rollback("OTHER"), Some(&tenant)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{different}");
    assert_eq!(different["refusal"]["code"], "stale_review");
    state
        .store
        .record_proposal(&tenant, &make_proposal("late"))
        .await
        .unwrap();
    let (status, body) = decision(
        &state,
        DECISION_DEMOTE,
        json!({
            "decision_id":"DEMOTE", "expected_promotion":reviewed
        }),
        Some(&tenant),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, first) =
        decision(&state, DECISION_ROLLBACK, rollback("UNDO"), Some(&tenant)).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["superseded"], 2);
    let (status, second) =
        decision(&state, DECISION_ROLLBACK, rollback("UNDO"), Some(&tenant)).await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(first, second);
    let (status, different) =
        decision(&state, DECISION_ROLLBACK, rollback("OTHER"), Some(&tenant)).await;
    assert_eq!(status, StatusCode::CONFLICT, "{different}");
    assert_eq!(different["refusal"]["code"], "stale_review");
    let claims = stub.claims.lock().await;
    assert_eq!(claims.attempts.len(), 4);
    assert_eq!(claims.attempts[0], claims.attempts[2]);
    assert_eq!(claims.attempts[1], claims.attempts[3]);
    assert_eq!(claims.accepted.len(), 2);
    assert_eq!(
        claims
            .accepted
            .values()
            .filter(|body| body["value"] == "41")
            .count(),
        2
    );
    let (_, journal) = call(&state, "GET", "/v1/journal", Some(MGMT), None, "").await;
    let entries = journal["entries"].as_array().unwrap();
    assert_eq!(
        entries
            .iter()
            .filter(|row| row["kind"] == "rollback" && row["outcome"] == "ok")
            .count(),
        1
    );
    task.abort();
}
