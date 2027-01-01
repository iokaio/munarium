// SPDX-License-Identifier: Apache-2.0
//! The management reads at the assembled router: role, tenant, role gating,
//! discovery, parameter refusals and the absence of secrets. The job list
//! and the reports against a store are database-gated at the end.

use super::*;
use crate::config::{AuthMode, Config, Role, StaticToken};
use axum::http::{Request, StatusCode};
use munarium_matrix_store::MatrixStore;
use serde_json::Value;
use tower::ServiceExt;

const RO: &str = "tok-ro-acme";
const RW: &str = "tok-rw-acme";
const MGMT: &str = "tok-mgmt-acme";
const MGMT_GLOBEX: &str = "tok-mgmt-globex";

/// Every management route, as a client calls it.
const ROUTES: &[&str] = &[
    "/v1/reports/queues",
    "/v1/reports/activity?hours=24",
    "/v1/reports/refusals?hours=24",
    "/v1/reports/budgets",
    "/v1/reports/sync-runs?source=crm",
    "/v1/reports/checkpoints?source=crm",
    "/v1/reports/verifications",
    "/v1/reports/drift",
    "/v1/jobs?queue=sync&state=queued",
    "/v1/jobs/sjb-0001",
    "/v1/config/effective",
];

fn tokens(tenant: &str) -> AuthMode {
    let t = |token: &str, tenant: &str, role: &str| StaticToken {
        token: token.into(),
        tenant: tenant.into(),
        role: role.into(),
    };
    AuthMode::Static(vec![
        t(RO, tenant, "ro"),
        t(RW, tenant, "rw"),
        t(MGMT, tenant, "mgmt"),
        t(MGMT_GLOBEX, "globex", "mgmt"),
    ])
}

fn config(role: Role, auth: AuthMode) -> Config {
    Config {
        role,
        http_addr: "127.0.0.1:0".into(),
        ops_addr: "127.0.0.1:0".into(),
        grpc_addr: None,
        database_url: Some("postgres://unused".into()),
        db_max_conns: 3,
        auth,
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
    }
}

fn state(role: Role) -> Arc<AppState> {
    AppState::new(
        config(role, tokens("acme")),
        MatrixStore::disconnected_for_tests(),
    )
}

async fn get(state: Arc<AppState>, path: &str, token: Option<&str>) -> (StatusCode, Value) {
    let mut req = Request::get(path);
    if let Some(t) = token {
        req = req.header("authorization", format!("Bearer {t}"));
    }
    let resp = crate::rest::router(state)
        .oneshot(req.body(axum::body::Body::empty()).unwrap())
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

#[tokio::test]
async fn every_route_needs_a_token_and_the_mgmt_role() {
    for path in ROUTES {
        let (status, _) = get(state(Role::All), path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} without a token");
        let (status, _) = get(state(Role::All), path, Some("not-a-token")).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path} with a bad token");
        for token in [RO, RW] {
            let (status, body) = get(state(Role::All), path, Some(token)).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path} with {token}: {body}");
        }
        // Past the role check, every route but the configuration reads the
        // store, which these tests do not have: a storage error, not a 401
        // or 403, shows the mgmt token was admitted.
        let (status, body) = get(state(Role::All), path, Some(MGMT)).await;
        assert!(
            status != StatusCode::UNAUTHORIZED && status != StatusCode::FORBIDDEN,
            "{path} with mgmt: {status} {body}"
        );
    }
}

#[tokio::test]
async fn the_routes_live_on_the_control_plane_only() {
    for role in [Role::Query, Role::Sync, Role::Reconcile] {
        for path in ROUTES {
            let (status, _) = get(state(role), path, Some(MGMT)).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{role:?} {path}");
        }
    }
    let (status, _) = get(state(Role::Control), "/v1/config/effective", Some(MGMT)).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn version_lists_capabilities_by_role_and_whether_a_server_is_configured() {
    let (_, body) = get(state(Role::All), "/version", None).await;
    assert_eq!(
        body["capabilities"],
        serde_json::json!([
            "author-seed",
            "conditional-decisions",
            "config-effective",
            "decision-id-correlation",
            "expected-tenant",
            "jobs",
            "journal-filters",
            "journal-refusals",
            "operator-identity",
            "query-document-runs",
            "reports"
        ])
    );
    assert_eq!(body["server_configured"], false);

    for role in [Role::Control, Role::Query, Role::Sync, Role::Reconcile] {
        let (_, body) = get(state(role), "/version", None).await;
        let caps = body["capabilities"].as_array().unwrap();
        for feature in [
            "journal-filters",
            "conditional-decisions",
            "query-document-runs",
        ] {
            assert_eq!(
                caps.iter().any(|cap| cap == feature),
                role.serves_control(),
                "{role:?}: {feature}"
            );
        }
        assert!(caps.iter().any(|cap| cap == "expected-tenant"), "{role:?}");
        assert_eq!(
            caps.iter().any(|cap| cap == "decision-id-correlation"),
            role.serves_control() || role.serves_query(),
            "{role:?}"
        );
    }

    // A query container serves whoami and none of the management reads.
    let (_, body) = get(state(Role::Query), "/version", None).await;
    assert_eq!(
        body["capabilities"],
        serde_json::json!([
            "decision-id-correlation",
            "expected-tenant",
            "operator-identity"
        ])
    );

    let mut cfg = config(Role::Control, tokens("acme"));
    cfg.server_url = Some("https://server.test".into());
    let configured = AppState::new(cfg, MatrixStore::disconnected_for_tests());
    let (_, body) = get(configured, "/version", None).await;
    assert_eq!(body["server_configured"], true);
    assert_eq!(body["server_compatibility"], "unknown");
}

#[tokio::test]
async fn journal_rejects_invalid_filters_after_authentication() {
    for query in [
        "from=2026-12-07",
        "to=bad",
        "from=2026-12-07T00:00:00.0000001Z",
        "from=2026-12-08T00:00:00Z&to=2026-12-07T00:00:00Z",
        "asset=bad%00ref",
        "request_id=bad%0Aid",
        "kind=bad%00kind",
        "source=%00",
        "refusals=yes",
        "limit=0",
        "limit=501",
        "limit=bad",
        "cursor=garbage",
        "cursor=1.sjb-123",
        "cursor=9223372036854775807.jrn-00000000000000000000000000000001",
        "request_id=one&request_id=two",
    ] {
        let path = format!("/v1/journal?{query}");
        let (status, body) = get(state(Role::Control), &path, Some(MGMT)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(body["refusal"]["code"], "management_parameter_invalid");
    }
    for name in ["kind", "source", "asset", "request_id"] {
        let path = format!("/v1/journal?{name}={}", "x".repeat(201));
        let (status, body) = get(state(Role::Control), &path, Some(MGMT)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(body["refusal"]["code"], "management_parameter_invalid");
    }
    let path = "/v1/journal?cursor=garbage";
    for (token, expected) in [
        (None, StatusCode::UNAUTHORIZED),
        (Some(RO), StatusCode::FORBIDDEN),
        (Some(RW), StatusCode::FORBIDDEN),
    ] {
        let (status, _) = get(state(Role::Control), path, token).await;
        assert_eq!(status, expected);
    }
    let (status, _) = get(state(Role::Query), path, Some(MGMT)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn malformed_parameters_are_typed_refusals_before_any_read() {
    for path in [
        "/v1/reports/activity?hours=0",
        "/v1/reports/refusals?hours=721",
        "/v1/reports/activity?hours=day",
        "/v1/reports/sync-runs?limit=500",
        "/v1/reports/sync-runs?source=a%20b",
        "/v1/jobs?queue=mapping",
        "/v1/jobs?kind=reconcile",
        "/v1/jobs?state=lost",
        "/v1/jobs?cursor=garbage",
        "/v1/jobs?cursor=12.a%27b",
        "/v1/jobs?limit=0",
    ] {
        let (status, body) = get(state(Role::All), path, Some(MGMT)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {body}");
        assert_eq!(
            body["refusal"]["code"], "management_parameter_invalid",
            "{path}: {body}"
        );
    }
    // A cleared form field is not a malformed one.
    let (status, _) = get(
        state(Role::All),
        "/v1/jobs?queue=&state=&cursor=",
        Some(MGMT),
    )
    .await;
    assert_ne!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn a_malformed_job_id_is_the_same_404_as_a_missing_one() {
    let (status, body) = get(state(Role::All), "/v1/jobs/..%2Fetc", Some(MGMT)).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

/// A file in the system temporary directory, removed when dropped.
struct TempFile(std::path::PathBuf);

impl TempFile {
    fn new(contents: &str) -> Self {
        let path = std::env::temp_dir().join(format!("m04-{}", uuid::Uuid::new_v4().simple()));
        std::fs::write(&path, contents).unwrap();
        TempFile(path)
    }
    fn path(&self) -> String {
        self.0.to_string_lossy().into_owned()
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[tokio::test]
async fn the_effective_configuration_contains_no_secret_value() {
    let token_file = TempFile::new("MARKER-FILE-TOKEN");
    let mut cfg = config(
        Role::All,
        AuthMode::Static(vec![
            StaticToken {
                token: "MARKER-STATIC-TOKEN".into(),
                tenant: "acme".into(),
                role: "mgmt".into(),
            },
            StaticToken {
                token: "MARKER-OTHER-TOKEN".into(),
                tenant: "MARKER-OTHER-TENANT".into(),
                role: "rw".into(),
            },
        ]),
    );
    cfg.database_url = Some("postgres://matrix:MARKER-DB-PASSWORD@db.test/matrix".into());
    cfg.server_url =
        Some("https://svc:MARKER-URL-PASSWORD@server.test:8443/base?key=MARKER-QUERY".into());
    cfg.server_token_ref = Some(format!("file:{}", token_file.path()));
    let state = AppState::new(cfg, MatrixStore::disconnected_for_tests());

    let (status, body) = get(state, "/v1/config/effective", Some("MARKER-STATIC-TOKEN")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let text = body.to_string();
    assert!(
        !text.contains("MARKER"),
        "a secret, or another tenant, reached the response: {text}"
    );

    let setting = |name: &str| {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .unwrap_or_else(|| panic!("no {name} in {text}"))
            .clone()
    };
    assert_eq!(setting("DATABASE_URL")["value"], "present");
    assert_eq!(setting("DATABASE_URL")["class"], "secret");
    assert_eq!(setting("STATIC_TOKENS")["detail"], "this tenant: mgmt 1");
    assert_eq!(
        setting("SERVER_URL")["value"],
        "https://server.test:8443/base"
    );
    let token_ref = setting("SERVER_TOKEN_REF");
    assert_eq!(token_ref["value"], "present");
    let detail = token_ref["detail"].as_str().unwrap();
    assert!(detail.ends_with("; resolves"), "{detail}");
    assert!(detail.contains(&token_file.path()), "{detail}");
    assert_eq!(setting("ROLE")["value"], "all");
    assert_eq!(setting("OPERATOR_AUTH")["value"], "disabled");
    // Without a store the settings are still complete and say what is not.
    assert!(body["secret_references_unavailable"].is_string());
    assert!(body["ambient_credentials"]
        .as_array()
        .unwrap()
        .iter()
        .all(|a| a["present"].is_boolean() && a.get("value").is_none()));
}

fn config_from_settings(settings: &[(&str, &str)]) -> Config {
    Config::from_lookup(&|name| {
        settings
            .iter()
            .find(|(key, _)| *key == name)
            .map(|(_, value)| (*value).into())
            .or_else(|| (name == "DATABASE_URL").then(|| "postgres://unused".into()))
    })
    .unwrap()
}

async fn effective_settings(cfg: Config, token: &str) -> Value {
    let state = AppState::new(cfg, MatrixStore::disconnected_for_tests());
    let (status, body) = get(state, "/v1/config/effective", Some(token)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    body
}

fn effective_setting<'a>(body: &'a Value, name: &str) -> &'a Value {
    body["settings"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == name)
        .unwrap_or_else(|| panic!("no {name} in {body}"))
}

fn assert_file_setting(body: &Value, name: &str, path: Option<&str>, expected_detail: &str) {
    let row = effective_setting(body, name);
    assert_eq!(row["class"], "file");
    assert_eq!(row.get("value").and_then(Value::as_str), path);
    assert_eq!(row["detail"], expected_detail);
    assert_eq!(
        row.as_object().unwrap().len(),
        4 + usize::from(path.is_some())
    );
}

#[tokio::test]
async fn effective_auth_files_keep_the_readability_observed_during_config_load() {
    let tokens = TempFile::new("MARKER-STARTUP-TOKEN:acme:mgmt");
    let map = TempFile::new(
        "# MARKER-MAP-CONTENTS\nversion: 1\noperators:\n  - match: { subject: operator }\n    tenant: acme\n    matrix: [mgmt]\n",
    );
    let token_path = tokens.path();
    let map_path = map.path();
    let cfg = config_from_settings(&[
        ("TLS", "disabled"),
        ("STATIC_TOKEN_FILE", &token_path),
        ("OPERATOR_AUTH", "oidc"),
        ("OPERATOR_ISSUER", "https://issuer.test"),
        ("OPERATOR_AUDIENCE", "matrix"),
        ("OPERATOR_MAP_FILE", &map_path),
    ]);
    // Remove both files before AppState is constructed, as an init wrapper could.
    std::fs::remove_file(&tokens.0).unwrap();
    std::fs::remove_file(&map.0).unwrap();
    let body = effective_settings(cfg, "MARKER-STARTUP-TOKEN").await;
    assert_file_setting(&body, "STATIC_TOKEN_FILE", Some(&token_path), "present");
    assert_file_setting(&body, "OPERATOR_MAP_FILE", Some(&map_path), "present");
    assert!(!body.to_string().contains("MARKER"));

    let missing = config_with_unused_token_file(&token_path);
    std::fs::write(&tokens.0, "MARKER-STARTUP-TOKEN:acme:mgmt").unwrap();
    let body = effective_settings(missing, MGMT).await;
    assert_file_setting(&body, "STATIC_TOKEN_FILE", Some(&token_path), "absent");
    assert!(!body.to_string().contains("MARKER"));

    let readable = config_with_unused_token_file(&token_path);
    std::fs::remove_file(&tokens.0).unwrap();
    let body = effective_settings(readable, MGMT).await;
    assert_file_setting(&body, "STATIC_TOKEN_FILE", Some(&token_path), "present");
}

fn config_with_unused_token_file(path: &str) -> Config {
    config_from_settings(&[
        ("TLS", "disabled"),
        ("STATIC_TOKENS", "tok-mgmt-acme:acme:mgmt"),
        ("STATIC_TOKEN_FILE", path),
    ])
}

#[tokio::test]
async fn effective_directory_mounts_are_deploy_settings() {
    let directory = std::env::temp_dir().to_string_lossy().into_owned();
    let cfg = config_from_settings(&[
        ("TLS", "disabled"),
        ("STATIC_TOKENS", "tok-mgmt-acme:acme:mgmt"),
        ("STATIC_TOKEN_FILE", &directory),
        ("FILE_ROOT", &directory),
        ("FOLDER_ROOT", &directory),
    ]);
    let body = effective_settings(cfg, MGMT).await;
    assert_file_setting(&body, "STATIC_TOKEN_FILE", Some(&directory), "absent");
    for name in ["FILE_ROOT", "FOLDER_ROOT"] {
        let row = effective_setting(&body, name);
        assert_eq!(row["class"], "deploy");
        assert_eq!(row["value"], directory);
        assert!(row.get("detail").is_none());
    }
}

#[cfg(any(unix, windows))]
#[tokio::test]
async fn effective_file_settings_report_an_unreadable_file_as_absent() {
    let file = TempFile::new("MARKER-FILE-CONTENTS");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&file.0, std::fs::Permissions::from_mode(0o000)).unwrap();
        if std::fs::File::open(&file.0).is_ok() {
            eprintln!("Skipping permission denial assertion: process can read a mode-000 file");
            return;
        }
    }
    #[cfg(windows)]
    let _exclusive_handle = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&file.0)
            .unwrap()
    };

    assert!(file.0.is_file());
    assert!(std::fs::File::open(&file.0).is_err());
    let path = file.path();
    let cfg = config_with_unused_token_file(&path);
    let body = effective_settings(cfg, MGMT).await;
    assert_file_setting(&body, "STATIC_TOKEN_FILE", Some(&path), "absent");
}

#[tokio::test]
async fn effective_tls_files_keep_startup_presence() {
    let generated = rcgen::generate_simple_self_signed(vec!["localhost".into()]).unwrap();
    let cert = TempFile::new(&generated.cert.pem());
    let key = TempFile::new(&generated.key_pair.serialize_pem());
    let bundle = TempFile::new(&generated.cert.pem());
    let (cert_path, key_path, bundle_path) = (cert.path(), key.path(), bundle.path());
    let paths = [
        ("TLS_CERT_FILE", cert_path.as_str()),
        ("TLS_KEY_FILE", key_path.as_str()),
        ("CA_BUNDLE_FILE", bundle_path.as_str()),
    ];
    let mut settings = paths.to_vec();
    settings.push(("STATIC_TOKENS", "tok-mgmt-acme:acme:mgmt"));
    let cfg = config_from_settings(&settings);
    drop((cert, key, bundle));

    let body = effective_settings(cfg, MGMT).await;
    for (name, path) in paths {
        assert_file_setting(&body, name, Some(path), "present");
    }
    assert!(!body.to_string().contains("-----BEGIN "));
}

/// The transport settings appear with their opt-outs as warnings. The test
/// config is the plaintext transport: both opt-outs in force.
#[tokio::test]
async fn the_effective_configuration_reports_transport_and_its_opt_outs() {
    let (status, body) = get(state(Role::Control), "/v1/config/effective", Some(MGMT)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let value = |name: &str| {
        body["settings"]
            .as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name)
            .unwrap_or_else(|| panic!("no {name} in {body}"))["value"]
            .clone()
    };
    assert_eq!(value("TLS"), "disabled");
    assert_eq!(value("OUTBOUND_TLS"), "optional");
    for name in [
        "STATIC_TOKEN_FILE",
        "OPERATOR_MAP_FILE",
        "TLS_CERT_FILE",
        "TLS_KEY_FILE",
        "CA_BUNDLE_FILE",
    ] {
        assert_file_setting(&body, name, None, "absent");
    }
    let warnings = body["warnings"].to_string();
    assert!(
        warnings.contains("MUNARIUM_MATRIX_TLS=disabled")
            && warnings.contains("MUNARIUM_MATRIX_OUTBOUND_TLS=optional"),
        "{warnings}"
    );
}

#[test]
fn credentials_and_query_strings_never_survive_a_url() {
    assert_eq!(
        url_without_credentials("https://u:p@h.test:1/x?k=v#f"),
        Some(("https://h.test:1/x".into(), true))
    );
    assert_eq!(
        url_without_credentials("https://h.test"),
        Some(("https://h.test".into(), false))
    );
    assert_eq!(
        url_without_credentials("https://a@b@h.test/p"),
        Some(("https://h.test/p".into(), true))
    );
    assert_eq!(url_without_credentials("not a url"), None);
    assert_eq!(url_without_credentials("https://"), None);
}

#[test]
fn a_reference_is_shown_only_in_a_reference_form() {
    assert_eq!(shown_reference("matrix-crm").as_deref(), Some("matrix-crm"));
    assert_eq!(shown_reference("env:CRM_RO").as_deref(), Some("env:CRM_RO"));
    assert_eq!(
        shown_reference("file:/run/secrets/crm").as_deref(),
        Some("file:/run/secrets/crm")
    );
    for secret in [
        "eyJhbGciOiJSUzI1NiJ9",
        "sk-abc",
        "dapi0123",
        "xoxb-1",
        "a-very-long-opaque-token-value-0123456789abcdef",
        "postgres://u:p@h/db",
        "file:/x?password=y",
        "env:",
        "",
    ] {
        assert_eq!(shown_reference(secret), None, "{secret}");
    }
    // A bare configuration value is shown only when it names something.
    assert_eq!(shown_config_reference("Short1Token", false), None);
    assert_eq!(
        shown_config_reference("SERVER_TOKEN", true).as_deref(),
        Some("SERVER_TOKEN")
    );
    assert_eq!(
        shown_config_reference("env:SERVER_TOKEN", false).as_deref(),
        Some("env:SERVER_TOKEN")
    );
}

#[test]
fn a_cursor_round_trips_and_nothing_else_decodes() {
    let c = encode_cursor(1_733_580_000_123_456, "sjb-0193abc");
    assert_eq!(
        decode_cursor(&Some(c)).ok().flatten(),
        Some((1_733_580_000_123_456, "sjb-0193abc".to_string()))
    );
    for bad in ["", "1", "x.sjb", "1.", "1.a b", "1.a;drop"] {
        let decoded = decode_cursor(&Some(bad.to_string()));
        if bad.is_empty() {
            assert!(matches!(decoded, Ok(None)));
        } else {
            assert!(decoded.is_err(), "{bad}");
        }
    }
}

// ---------------------------------------------------------------------------
// database-gated
// ---------------------------------------------------------------------------

async fn store() -> MatrixStore {
    let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL")
        .expect("MUNARIUM_MATRIX_TEST_DATABASE_URL names a disposable PostgreSQL");
    let store = MatrixStore::connect(&url, 3).await.unwrap();
    store.migrate().await.unwrap();
    store
}

async fn remove(store: &MatrixStore, tenants: &[&str]) {
    for table in ["sync_jobs", "mapping_jobs", "journal", "assets"] {
        for tenant in tenants {
            sqlx::query(&format!("DELETE FROM matrix.{table} WHERE tenant_id = $1"))
                .bind(tenant)
                .execute(store.pool())
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn landing_class_credential_is_refused_before_enqueue() {
    let store = store().await;
    let tenant = format!("landing-{}", uuid::Uuid::new_v4().simple());
    let state = AppState::new(config(Role::All, tokens(&tenant)), store.clone());
    let yaml = include_str!("../../../fixtures/clearview/landing/public.source.yaml");
    let asset = munarium_matrix_types::parse_asset(yaml).unwrap();
    store.apply_asset(&tenant, &asset, yaml).await.unwrap();

    let req = Request::post("/v1/datasources/allotments-public/sync")
        .header("authorization", format!("Bearer {RW}"))
        .body(axum::body::Body::empty())
        .unwrap();
    let response = crate::rest::router(state.clone())
        .oneshot(req)
        .await
        .unwrap();
    let (status, jobs) = get(state, "/v1/jobs", Some(MGMT)).await;
    remove(&store, &[&tenant]).await;

    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["refusal"]["code"], "policy_delegation_unavailable");
    assert!(body["detail"].as_str().unwrap().contains("landing"));
    assert_eq!(status, StatusCode::OK);
    assert_eq!(jobs["jobs"], serde_json::json!([]));
}

/// The jobs list and the reports, for one tenant, with another tenant's rows
/// in the same tables. Rows are removed whether the body passes or panics:
/// a queued job left behind would be claimed by another test's worker.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn jobs_and_reports_answer_for_the_callers_tenant_only() {
    let store = store().await;
    let tenant = format!("m04-{}", uuid::Uuid::new_v4().simple());
    let other = format!("{tenant}-other");
    let outcome = tokio::spawn(jobs_and_reports(
        store.clone(),
        tenant.clone(),
        other.clone(),
    ))
    .await;
    remove(&store, &[&tenant, &other]).await;
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

/// At the largest page size a full page still says whether another follows:
/// the look-ahead row must survive the store's clamp.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn a_full_page_at_the_largest_limit_still_has_a_next_cursor() {
    let store = store().await;
    let tenant = format!("m04-{}", uuid::Uuid::new_v4().simple());
    let outcome = tokio::spawn(largest_page(store.clone(), tenant.clone())).await;
    remove(&store, &[&tenant]).await;
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

/// A `403` on any management read leaves one journal row under the caller's
/// tenant, with the read's own kind and the code `forbidden`; a `401` leaves
/// none, and a read that succeeds leaves none.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn a_refused_management_read_is_journaled_under_its_kind() {
    let store = store().await;
    let tenant = format!("m04-{}", uuid::Uuid::new_v4().simple());
    let outcome = tokio::spawn(refused_reads(store.clone(), tenant.clone())).await;
    remove(&store, &[&tenant]).await;
    if let Err(error) = outcome {
        std::panic::resume_unwind(error.into_panic());
    }
}

async fn refused_reads(store: MatrixStore, tenant: String) {
    use munarium_matrix_store::journal::JournalQuery;
    let state = AppState::new(config(Role::All, tokens(&tenant)), store.clone());
    let rows = |refusals_only: bool| {
        let store = store.clone();
        let tenant = tenant.clone();
        async move {
            store
                .list_journal(
                    &tenant,
                    &JournalQuery {
                        refusals_only,
                        limit: 100,
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
        }
    };

    for path in ROUTES {
        let (status, _) = get(state.clone(), path, Some(MGMT)).await;
        assert_ne!(status, StatusCode::FORBIDDEN, "{path}");
        let (status, _) = get(state.clone(), path, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{path}");
    }
    assert!(
        rows(false).await.is_empty(),
        "an allowed read or a 401 was journaled"
    );

    for path in ROUTES {
        let (status, _) = get(state.clone(), path, Some(RO)).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
    }
    let refused = rows(true).await;
    let mut kinds: Vec<&str> = refused.iter().map(|r| r.kind.as_str()).collect();
    kinds.sort_unstable();
    assert_eq!(
        kinds,
        [
            "read_effective_config",
            "read_job",
            "read_jobs",
            "read_report_activity",
            "read_report_budgets",
            "read_report_checkpoints",
            "read_report_drift",
            "read_report_queues",
            "read_report_refusals",
            "read_report_sync_runs",
            "read_report_verifications",
        ],
        "one row per refused route"
    );
    assert!(
        refused
            .iter()
            .all(|r| r.refusal_code.as_deref() == Some("forbidden")
                && r.via.as_deref() == Some("api")),
        "{refused:?}"
    );
}

async fn largest_page(store: MatrixStore, tenant: String) {
    let max = munarium_matrix_store::reports::JOB_PAGE_MAX;
    for i in 0..=max {
        store
            .enqueue_sync(&tenant, "crm", &format!("entity-{i}"))
            .await
            .unwrap();
    }
    // Retire them so no worker sharing the database claims them.
    sqlx::query("UPDATE matrix.sync_jobs SET state = 'done' WHERE tenant_id = $1")
        .bind(&tenant)
        .execute(store.pool())
        .await
        .unwrap();
    let state = AppState::new(config(Role::All, tokens(&tenant)), store);

    let (status, first) = get(state.clone(), &format!("/v1/jobs?limit={max}"), Some(MGMT)).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["jobs"].as_array().unwrap().len(), max as usize);
    let cursor = first["next_cursor"]
        .as_str()
        .expect("a full page of the largest size names the next page")
        .to_string();

    let (status, second) = get(
        state.clone(),
        &format!("/v1/jobs?limit={max}&cursor={cursor}"),
        Some(MGMT),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    assert_eq!(second["jobs"].as_array().unwrap().len(), 1);
    assert!(second.get("next_cursor").is_none(), "{second}");

    // One past the largest page is refused, not clamped.
    let (status, body) = get(state, &format!("/v1/jobs?limit={}", max + 1), Some(MGMT)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

async fn jobs_and_reports(store: MatrixStore, tenant: String, other: String) {
    let sync = store
        .enqueue_sync(&tenant, "crm", "accounts")
        .await
        .unwrap();
    let doc = store
        .enqueue_document_sync(&tenant, "share@2")
        .await
        .unwrap();
    let qd = store
        .enqueue_query_document(
            &tenant,
            "pipeline@1",
            chrono::NaiveDate::from_ymd_opt(2026, 9, 30).unwrap(),
        )
        .await
        .unwrap();
    let mapping = store
        .enqueue_mapping(&tenant, "crm-accounts", "default")
        .await
        .unwrap();
    let foreign = store.enqueue_sync(&other, "crm", "accounts").await.unwrap();
    // Retire the jobs at once so no worker sharing the database claims them.
    for table in ["sync_jobs", "mapping_jobs"] {
        sqlx::query(&format!(
            "UPDATE matrix.{table} SET state = 'done' WHERE tenant_id = ANY($1)"
        ))
        .bind(vec![tenant.clone(), other.clone()])
        .execute(store.pool())
        .await
        .unwrap();
    }
    sqlx::query("UPDATE matrix.sync_jobs SET state = 'failed' WHERE id = $1")
        .bind(&sync)
        .execute(store.pool())
        .await
        .unwrap();
    // Job errors as M-02's workers record them (migration 0018), on both
    // tables; and a query-document job written before those columns, whose
    // refusal is only in `refusal_json`.
    let set_error = |table: &'static str, id: String, code: &'static str, message: &'static str| {
        let store = store.clone();
        async move {
            sqlx::query(&format!(
                "UPDATE matrix.{table} SET error_code = $2, error_message = $3 WHERE id = $1"
            ))
            .bind(id)
            .bind(code)
            .bind(message)
            .execute(store.pool())
            .await
            .unwrap();
        }
    };
    set_error(
        "sync_jobs",
        sync.clone(),
        "source_unreachable",
        "connection refused",
    )
    .await;
    set_error(
        "mapping_jobs",
        mapping.clone(),
        "mapping_invalid",
        "no such class",
    )
    .await;
    sqlx::query("UPDATE matrix.sync_jobs SET refusal_json = $2 WHERE id = $1")
        .bind(&qd)
        .bind(serde_json::json!({ "code": "slice_not_ready", "message": "not yet" }))
        .execute(store.pool())
        .await
        .unwrap();

    let mut cfg = config(Role::All, tokens(&tenant));
    cfg.auth = {
        let AuthMode::Static(mut t) = tokens(&tenant) else {
            unreachable!()
        };
        t.push(StaticToken {
            token: "tok-mgmt-other".into(),
            tenant: other.clone(),
            role: "mgmt".into(),
        });
        AuthMode::Static(t)
    };
    let state = AppState::new(cfg, store.clone());
    let call = |path: String, token: &'static str| {
        let state = state.clone();
        async move { get(state, &path, Some(token)).await }
    };

    // The whole list, then one page at a time.
    let (status, body) = call("/v1/jobs".into(), MGMT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let ids: Vec<&str> = body["jobs"]
        .as_array()
        .unwrap()
        .iter()
        .map(|j| j["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids.len(),
        4,
        "four jobs, none of the other tenant's: {body}"
    );
    assert!(!ids.contains(&foreign.as_str()));
    assert!(body.get("next_cursor").is_none());

    let mut paged = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let path = match &cursor {
            Some(c) => format!("/v1/jobs?limit=1&cursor={c}"),
            None => "/v1/jobs?limit=1".into(),
        };
        let (status, page) = call(path, MGMT).await;
        assert_eq!(status, StatusCode::OK, "{page}");
        paged.extend(
            page["jobs"]
                .as_array()
                .unwrap()
                .iter()
                .map(|j| j["id"].as_str().unwrap().to_string()),
        );
        match page["next_cursor"].as_str() {
            Some(c) => cursor = Some(c.to_string()),
            None => break,
        }
        assert!(paged.len() <= 4, "the cursor does not terminate");
    }
    assert_eq!(paged, ids, "paging returns the same jobs in the same order");

    // Each kind, and the filters.
    let kinds = |body: &Value| -> Vec<(String, String)> {
        body["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|j| {
                (
                    j["id"].as_str().unwrap().to_string(),
                    format!(
                        "{}/{}",
                        j["queue"].as_str().unwrap(),
                        j["kind"].as_str().unwrap()
                    ),
                )
            })
            .collect()
    };
    let all = kinds(&body);
    for (id, expected) in [
        (&sync, "sync/sync"),
        (&doc, "sync/document"),
        (&qd, "sync/query-document"),
        (&mapping, "reconcile/mapping"),
    ] {
        assert!(
            all.contains(&(id.clone(), expected.to_string())),
            "{id} as {expected}: {all:?}"
        );
    }
    let (_, body) = call("/v1/jobs?queue=reconcile".into(), MGMT).await;
    assert_eq!(
        kinds(&body),
        [(mapping.clone(), "reconcile/mapping".into())]
    );
    let (_, body) = call("/v1/jobs?kind=document".into(), MGMT).await;
    assert_eq!(kinds(&body), [(doc.clone(), "sync/document".into())]);
    let (_, body) = call("/v1/jobs?state=failed".into(), MGMT).await;
    assert_eq!(kinds(&body), [(sync.clone(), "sync/sync".into())]);
    // A source filter matches a document source's name without its version.
    let (_, body) = call("/v1/jobs?source=share".into(), MGMT).await;
    assert_eq!(kinds(&body), [(doc.clone(), "sync/document".into())]);
    let (_, body) = call("/v1/jobs?source=crm-accounts".into(), MGMT).await;
    assert_eq!(
        kinds(&body),
        [(mapping.clone(), "reconcile/mapping".into())]
    );

    // One job: its own tenant sees it; another tenant gets the 404 a
    // missing job gets.
    let (status, job) = call(format!("/v1/jobs/{sync}"), MGMT).await;
    assert_eq!(status, StatusCode::OK, "{job}");
    assert_eq!(job["state"], "failed");
    assert_eq!(job["target"], "crm");
    assert_eq!(job["entity"], "accounts");
    for (id, code, message) in [
        (&sync, "source_unreachable", "connection refused"),
        (&mapping, "mapping_invalid", "no such class"),
        (&qd, "slice_not_ready", "not yet"),
    ] {
        let (status, job) = call(format!("/v1/jobs/{id}"), MGMT).await;
        assert_eq!(status, StatusCode::OK, "{job}");
        assert_eq!(
            (&job["error_code"], &job["error_message"]),
            (&Value::from(code), &Value::from(message)),
            "{job}"
        );
    }
    let (_, job) = call(format!("/v1/jobs/{doc}"), MGMT).await;
    assert!(
        job["error_code"].is_null() && job["error_message"].is_null(),
        "{job}"
    );
    let (status, _) = call(format!("/v1/jobs/{foreign}"), MGMT).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(format!("/v1/jobs/{sync}"), "tok-mgmt-other").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (_, body) = call("/v1/jobs".into(), "tok-mgmt-other").await;
    assert_eq!(kinds(&body), [(foreign.clone(), "sync/sync".into())]);

    // The queue report counts this tenant's jobs only.
    let (status, body) = call("/v1/reports/queues".into(), MGMT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let total: i64 = body["queues"]
        .as_array()
        .unwrap()
        .iter()
        .map(|q| q["count"].as_i64().unwrap())
        .sum();
    assert_eq!(total, 4, "{body}");

    // Journal-backed reports: a refusal, an apply in place, then the
    // other tenant's activity, which must not appear.
    use munarium_matrix_store::journal::JournalRecord;
    let mut refused = JournalRecord::new("execute", "refused");
    refused.refusal_class = Some("exhausted".into());
    refused.refusal_code = Some("budget_exceeded".into());
    store.journal(&tenant, refused.clone()).await.unwrap();
    store
        .journal(
            &tenant,
            JournalRecord::new("apply", "ok")
                .asset("DataSource", "crm@1")
                .via("server-console")
                .request(Some("decision-7".into())),
        )
        .await
        .unwrap();
    store.journal(&other, refused).await.unwrap();

    let (_, body) = call("/v1/reports/refusals?hours=1".into(), MGMT).await;
    assert_eq!(body["hours"], 1);
    assert_eq!(
        body["refusals"],
        serde_json::json!([{ "code": "budget_exceeded", "kind": "execute", "count": 1 }])
    );
    let (_, body) = call("/v1/reports/activity".into(), MGMT).await;
    assert_eq!(body["hours"], 24);
    let execute = body["kinds"]
        .as_array()
        .unwrap()
        .iter()
        .find(|k| k["kind"] == "execute")
        .cloned()
        .unwrap();
    assert_eq!(
        (execute["total"].as_i64(), execute["refused"].as_i64()),
        (Some(1), Some(1))
    );
    // An earlier installation recorded the reference without an asset kind.
    store
        .journal(
            &tenant,
            JournalRecord::new("apply", "ok")
                .untyped_ref("legacy@1")
                .via("admin-ui"),
        )
        .await
        .unwrap();
    let (status, body) = call("/v1/reports/drift".into(), MGMT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let assets = body["assets"].as_array().unwrap();
    assert_eq!(assets.len(), 2, "{body}");
    let legacy = assets
        .iter()
        .find(|a| a["asset_ref"] == "legacy@1")
        .unwrap();
    assert_eq!(legacy.get("kind"), Some(&serde_json::Value::Null));
    let crm = assets.iter().find(|a| a["asset_ref"] == "crm@1").unwrap();
    assert_eq!(crm["kind"], "DataSource");
    assert_eq!(crm["request_id"], "decision-7");

    let (status, body) = call("/v1/journal?asset=crm@1".into(), MGMT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["entries"][0]["asset_ref"], "crm@1");
    assert_eq!(body["entries"][0]["asset_kind"], "DataSource");
    assert_eq!(body["entries"][0]["kind"], "apply");
    let (_, body) = call("/v1/journal?asset=legacy@1".into(), MGMT).await;
    assert_eq!(body["entries"][0]["asset_ref"], "legacy@1");
    assert_eq!(body["entries"][0]["via"], "admin-ui");
    assert!(body["entries"][0].get("asset_kind").is_none());

    for (reference, outcome) in [
        ("legacy@2", "ok"),
        ("legacy@1", "refused"),
        ("legacy@1", "ok"),
    ] {
        store
            .journal(
                &tenant,
                JournalRecord::new("apply", outcome)
                    .asset("QueryDocument", reference)
                    .via("api"),
            )
            .await
            .unwrap();
        let (_, body) = call("/v1/reports/drift".into(), MGMT).await;
        let assets = body["assets"].as_array().unwrap();
        assert_eq!(
            assets.len(),
            if reference == "legacy@1" && outcome == "ok" {
                1
            } else {
                2
            },
            "{body}"
        );
        assert!(assets.iter().any(|row| row["asset_ref"] == "crm@1"));
    }
    let (_, body) = call("/v1/reports/drift".into(), "tok-mgmt-other").await;
    assert_eq!(body["assets"], serde_json::json!([]));

    for path in [
        "/v1/reports/budgets",
        "/v1/reports/sync-runs",
        "/v1/reports/checkpoints",
        "/v1/reports/verifications",
    ] {
        let (status, body) = call(path.into(), MGMT).await;
        assert_eq!(status, StatusCode::OK, "{path}: {body}");
    }

    // Secret references come from this tenant's applied assets: shown as
    // written, with whether they resolve, and never with their value.
    let secret = TempFile::new("MARKER-ASSET-SECRET");
    let yaml = include_str!("../../../fixtures/assets/valid/datasource.crm.yaml").replace(
        "credentialRef: matrix-crm",
        &format!("credentialRef: file:{}", secret.path()),
    );
    store
        .apply_asset(
            &tenant,
            &munarium_matrix_types::parse_asset(&yaml).unwrap(),
            &yaml,
        )
        .await
        .unwrap();
    let (status, body) = call("/v1/config/effective".into(), MGMT).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(!body.to_string().contains("MARKER"), "{body}");
    assert_eq!(
        body["secret_references"],
        serde_json::json!([{
            "reference": format!("file:{}", secret.path()),
            "assets": ["DataSource/crm@1"],
            "resolves": true
        }])
    );
    let (_, body) = call("/v1/config/effective".into(), "tok-mgmt-other").await;
    assert_eq!(body["secret_references"], serde_json::json!([]));
}
