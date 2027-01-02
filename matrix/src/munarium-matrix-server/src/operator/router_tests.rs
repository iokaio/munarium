// SPDX-License-Identifier: Apache-2.0
//! Operator identity at the assembled router: the record's verification list
//! on the API, the negative header cases, and the journal actor.

use super::test_issuer::*;
use crate::config::{AuthMode, Config, Role, StaticToken};
use crate::state::AppState;
use axum::http::{Request, StatusCode};
use munarium_matrix_store::MatrixStore;
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

const SVC_RO: &str = "svc-ro-acme";
const SVC_RW: &str = "svc-rw-acme";
const SVC_MGMT: &str = "svc-mgmt-acme";
const SVC_GLOBEX: &str = "svc-ro-globex";

fn static_tokens(tenant: &str) -> AuthMode {
    let t = |token: &str, tenant: &str, role: &str| StaticToken {
        token: token.into(),
        tenant: tenant.into(),
        role: role.into(),
    };
    AuthMode::Static(vec![
        t(SVC_RO, tenant, "ro"),
        t(SVC_RW, tenant, "rw"),
        t(SVC_MGMT, tenant, "mgmt"),
        t(SVC_GLOBEX, "globex", "ro"),
    ])
}

fn config(auth: AuthMode, operator: Option<super::OperatorSettings>) -> Config {
    Config {
        role: Role::All,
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
        operator,
        transport: crate::tls::Transport::plaintext(),
    }
}

/// A Matrix with operator auth on, its keys from a locally generated issuer.
fn operator_state(issuer: &TestIssuer, store: MatrixStore) -> Arc<AppState> {
    let mut state = AppState::new(config(static_tokens("acme"), Some(settings())), store);
    Arc::get_mut(&mut state).expect("unshared").operator = Some(verifier(issuer));
    state
}

/// A Matrix with operator auth off: the 1.5 behaviour.
fn plain_state() -> Arc<AppState> {
    AppState::new(
        config(static_tokens("acme"), None),
        MatrixStore::disconnected_for_tests(),
    )
}

async fn call(
    state: Arc<AppState>,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    for (k, v) in headers {
        req = req.header(*k, *v);
    }
    let resp = crate::rest::router(state)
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

fn bearer(t: &str) -> String {
    format!("Bearer {t}")
}

fn code(body: &Value) -> &str {
    body["refusal"]["code"].as_str().unwrap_or_default()
}

#[tokio::test]
async fn an_operator_with_a_service_token_is_the_operator() {
    let issuer = TestIssuer::new("k1");
    let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
    let token = issuer.token("op-admin", json!({}));
    let auth = bearer(SVC_RO);
    let (status, body) = call(
        state,
        "GET",
        "/v1/whoami",
        &[
            ("authorization", &auth),
            ("x-munarium-operator-token", &token),
        ],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tenant"], "acme");
    assert_eq!(body["roles"], json!(["mgmt", "rw"]));
    assert_eq!(body["operator"], true);
    assert_eq!(body["subject"], "op-admin");
    assert_eq!(body["issuer"], ISSUER);
    assert_eq!(body["display_name"], "Test Operator");
    assert_eq!(body["actor"], format!("{ISSUER}#op-admin"));
    assert_eq!(body["via"], "server-console");
}

#[tokio::test]
async fn an_operator_token_without_a_valid_service_token_is_401() {
    let issuer = TestIssuer::new("k1");
    let token = issuer.token("op-admin", json!({}));
    for auth in [
        None,
        Some(bearer("not-a-service-token")),
        Some(bearer(&token)),
    ] {
        let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
        let mut headers = vec![("x-munarium-operator-token", token.as_str())];
        if let Some(a) = &auth {
            headers.push(("authorization", a));
        }
        let (status, body) = call(state, "GET", "/v1/whoami", &headers, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{auth:?}: {body}");
    }
}

/// An ID token on its own is not a Matrix credential, even when it is
/// presented as the bearer.
#[tokio::test]
async fn an_id_token_as_the_bearer_is_401() {
    let issuer = TestIssuer::new("k1");
    let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
    let auth = bearer(&issuer.token("op-admin", json!({})));
    let (status, _) = call(state, "GET", "/v1/whoami", &[("authorization", &auth)], "").await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

/// The record's verification list, on the API. Each bad token is refused
/// with `operator_token_invalid` beside an rw service token, and the write
/// is never served under the service token's role instead.
#[tokio::test]
async fn an_invalid_operator_token_never_falls_back_to_the_service_role() {
    let issuer = TestIssuer::new("k1");
    let impostor = TestIssuer::new("k1");
    let bad = vec![
        (
            "wrong issuer",
            issuer.sign(&claims(
                "op-admin",
                json!({ "iss": "https://other.test/v2.0" }),
            )),
        ),
        (
            "wrong audience",
            issuer.sign(&claims("op-admin", json!({ "aud": "other" }))),
        ),
        (
            "expired",
            issuer.sign(&claims(
                "op-admin",
                json!({ "exp": now() - 600, "nbf": now() - 900 }),
            )),
        ),
        (
            "not yet valid",
            issuer.sign(&claims("op-admin", json!({ "nbf": now() + 600 }))),
        ),
        ("bad signature", impostor.token("op-admin", json!({}))),
        (
            "unknown key id",
            issuer.sign_with_kid(&claims("op-admin", json!({})), Some("k9")),
        ),
        ("garbage", "x.y.z".to_string()),
        ("empty", String::new()),
    ];
    let auth = bearer(SVC_RW);
    for (name, token) in bad {
        let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
        let (status, body) = call(
            state,
            "POST",
            "/v1/assets",
            &[
                ("authorization", &auth),
                ("x-munarium-operator-token", &token),
            ],
            "not: [valid",
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{name}: {body}");
        assert_eq!(code(&body), "operator_token_invalid", "{name}");
        assert!(
            token.is_empty() || !body.to_string().contains(&token),
            "{name}: the token must not be echoed"
        );
    }
}

#[tokio::test]
async fn a_key_fetch_failure_is_refused_not_admitted() {
    struct Down;
    #[async_trait::async_trait]
    impl super::KeySource for Down {
        async fn fetch(&self) -> Result<jsonwebtoken::jwk::JwkSet, String> {
            Err("issuer keys: connect".into())
        }
    }
    let issuer = TestIssuer::new("k1");
    let mut state = AppState::new(
        config(static_tokens("acme"), Some(settings())),
        MatrixStore::disconnected_for_tests(),
    );
    Arc::get_mut(&mut state).unwrap().operator = Some(Arc::new(super::OperatorVerifier::new(
        settings(),
        Arc::new(Down),
    )));
    let token = issuer.token("op-admin", json!({}));
    let auth = bearer(SVC_RW);
    let (status, body) = call(
        state,
        "GET",
        "/v1/whoami",
        &[
            ("authorization", &auth),
            ("x-munarium-operator-token", &token),
        ],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(code(&body), "operator_token_invalid");
    assert!(body["detail"]
        .as_str()
        .unwrap()
        .contains("issuer keys unavailable"));
}

#[tokio::test]
async fn unmapped_overage_and_ambiguous_identities_get_content_free_403s() {
    let issuer = TestIssuer::new("k1");
    let auth = bearer(SVC_RW);
    for (token, want) in [
        (issuer.token("stranger", json!({})), "operator_not_mapped"),
        (
            issuer.token("stranger", json!({ "_claim_names": { "groups": "src1" } })),
            "operator_groups_overage",
        ),
        (
            issuer.token("op-admin", json!({ "groups": ["grp-other"] })),
            "operator_mapping_ambiguous",
        ),
    ] {
        let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
        let (status, body) = call(
            state,
            "GET",
            "/v1/whoami",
            &[
                ("authorization", &auth),
                ("x-munarium-operator-token", &token),
            ],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{want}: {body}");
        assert_eq!(code(&body), want);
        for leak in ["stranger", "op-admin", "acme", "globex", "grp-other"] {
            assert!(!body.to_string().contains(leak), "{want} leaks {leak}");
        }
    }
}

#[tokio::test]
async fn a_mapped_tenant_that_differs_from_the_service_tokens_is_403() {
    let issuer = TestIssuer::new("k1");
    // grp-other maps to globex; the service token is acme's.
    let token = issuer.token("someone", json!({ "groups": ["grp-other"] }));
    let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
    let auth = bearer(SVC_RW);
    let (status, body) = call(
        state,
        "GET",
        "/v1/whoami",
        &[
            ("authorization", &auth),
            ("x-munarium-operator-token", &token),
        ],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert_eq!(code(&body), "operator_tenant_mismatch");

    // The same operator beside globex's own service token is admitted.
    let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
    let auth = bearer(SVC_GLOBEX);
    let (status, body) = call(
        state,
        "GET",
        "/v1/whoami",
        &[
            ("authorization", &auth),
            ("x-munarium-operator-token", &token),
        ],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["tenant"], "globex");
}

/// `mgmt` alone cannot write, and an rw service token does not lend the
/// operator its role.
#[tokio::test]
async fn mgmt_alone_cannot_write_and_the_service_role_grants_nothing() {
    let issuer = TestIssuer::new("k1");
    let viewer = issuer.token("op-viewer", json!({}));
    let auth = bearer(SVC_RW);
    let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
    let (status, body) = call(
        state,
        "POST",
        "/v1/assets",
        &[
            ("authorization", &auth),
            ("x-munarium-operator-token", &viewer),
        ],
        "not: [valid",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    assert!(body["detail"].as_str().unwrap().contains("rw required"));

    // An rw operator beside an ro service token passes the role check (and
    // then fails on the body, before any store work).
    let admin = issuer.token("op-admin", json!({}));
    let auth = bearer(SVC_RO);
    let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
    let (status, body) = call(
        state,
        "POST",
        "/v1/assets",
        &[
            ("authorization", &auth),
            ("x-munarium-operator-token", &admin),
        ],
        "not: [valid",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // And an ro service token on its own still cannot write or read the journal.
    for (method, path) in [("POST", "/v1/assets"), ("GET", "/v1/journal")] {
        let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
        let (status, _) = call(state, method, path, &[("authorization", &auth)], "x: 1").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
    }
}

/// Plain identity headers, alone or beside a service token, grant nothing.
/// `X-Forwarded-Access-Token` carries a token that WOULD verify, to show the
/// header name decides nothing.
#[tokio::test]
async fn plain_forwarded_identity_headers_grant_nothing() {
    let issuer = TestIssuer::new("k1");
    let valid = issuer.token("op-admin", json!({}));
    let spoof: Vec<(&str, &str)> = vec![
        ("x-forwarded-user", "op-admin"),
        ("x-forwarded-email", "admin@example.test"),
        ("x-forwarded-preferred-username", "op-admin"),
        ("x-forwarded-groups", "grp-admins"),
        ("x-forwarded-access-token", &valid),
        ("x-auth-request-user", "op-admin"),
        ("x-auth-request-email", "admin@example.test"),
        ("x-auth-request-groups", "grp-admins"),
        ("x-remote-user", "op-admin"),
        ("remote-user", "op-admin"),
    ];
    for state in [
        operator_state(&issuer, MatrixStore::disconnected_for_tests()),
        plain_state(),
    ] {
        // Alone: unauthenticated.
        let (status, _) = call(state.clone(), "GET", "/v1/whoami", &spoof, "").await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);

        // Beside an ro service token: still the ro service token, no subject,
        // and no write.
        let auth = bearer(SVC_RO);
        let mut headers = spoof.clone();
        headers.push(("authorization", &auth));
        let (status, body) = call(state.clone(), "GET", "/v1/whoami", &headers, "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["operator"], false);
        assert_eq!(body["roles"], json!(["ro"]));
        assert!(body.get("subject").is_none());
        assert_eq!(body["via"], "api");
        let (status, _) = call(state, "POST", "/v1/assets", &headers, "x: 1").await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
}

#[tokio::test]
async fn an_operator_header_without_operator_auth_is_400_and_never_ignored() {
    let issuer = TestIssuer::new("k1");
    let token = issuer.token("op-admin", json!({}));
    let auth = bearer(SVC_RW);
    let (status, body) = call(
        plain_state(),
        "POST",
        "/v1/assets",
        &[
            ("authorization", &auth),
            ("x-munarium-operator-token", &token),
        ],
        "not: [valid",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(code(&body), "operator_auth_not_configured");

    // Without a service token it is 401 first: no unauthenticated probing.
    let (status, _) = call(
        plain_state(),
        "GET",
        "/v1/whoami",
        &[("x-munarium-operator-token", &token)],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn two_operator_headers_are_refused() {
    let issuer = TestIssuer::new("k1");
    let a = issuer.token("op-admin", json!({}));
    let b = issuer.token("op-viewer", json!({}));
    let auth = bearer(SVC_RO);
    let state = operator_state(&issuer, MatrixStore::disconnected_for_tests());
    let (status, body) = call(
        state,
        "GET",
        "/v1/whoami",
        &[
            ("authorization", &auth),
            ("x-munarium-operator-token", &a),
            ("x-munarium-operator-token", &b),
        ],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(code(&body), "operator_token_invalid");
}

/// Shared-credential mode: the console session header labels the call, and
/// grants nothing beyond the bearer's own role.
#[tokio::test]
async fn a_console_session_is_labelled_shared_and_grants_nothing() {
    for state in [
        plain_state(),
        operator_state(
            &TestIssuer::new("k1"),
            MatrixStore::disconnected_for_tests(),
        ),
    ] {
        let auth = bearer(SVC_RO);
        let headers = [
            ("authorization", auth.as_str()),
            ("x-munarium-console-session", "mcs1_abc123"),
        ];
        let (status, body) = call(state.clone(), "GET", "/v1/whoami", &headers, "").await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(body["via"], "server-console-shared");
        assert_eq!(body["actor"], "shared:acme:ro");
        assert_eq!(body["operator"], false);
        let (status, _) = call(state.clone(), "POST", "/v1/assets", &headers, "x: 1").await;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let (status, body) = call(
            state,
            "GET",
            "/v1/whoami",
            &[
                ("authorization", auth.as_str()),
                ("x-munarium-console-session", "<script>alert(1)</script>"),
            ],
            "",
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(code(&body), "console_session_invalid");
    }
}

/// `X-Munarium-Console-Session` is labelling only. For every credential
/// (each role, another tenant's, a wrong one, none) and every kind of route
/// (meta, read, mgmt read, write, promote), with operator auth off and on,
/// the answer with a valid session header is the answer without it: same
/// status, same refusal code, same tenant and roles. Only the journal label
/// differs.
#[tokio::test]
async fn a_console_session_never_changes_an_authorization_decision() {
    let issuer = TestIssuer::new("k1");
    let routes: [(&str, &str, &str); 8] = [
        ("GET", "/v1/whoami", ""),
        ("GET", "/v1/datasources", ""),
        ("GET", "/v1/journal", ""),
        ("POST", "/v1/assets/validate", "not: [valid"),
        ("POST", "/v1/assets", "not: [valid"),
        ("POST", "/v1/datasources/crm/sync", ""),
        (
            "POST",
            "/v1/mappings/m/promote",
            r#"{"decision_id":"d-1","actor":"somebody-else"}"#,
        ),
        ("GET", "/v1/document-sources", ""),
    ];
    let credentials: [Option<String>; 6] = [
        Some(bearer(SVC_RO)),
        Some(bearer(SVC_RW)),
        Some(bearer(SVC_MGMT)),
        Some(bearer(SVC_GLOBEX)),
        Some(bearer("not-a-token")),
        None,
    ];
    let mut compared = 0;
    for operator_auth in [false, true] {
        for credential in &credentials {
            for (method, path, body) in routes {
                for session in ["legacy", "mcs1_0123abcd"] {
                    let state = || {
                        if operator_auth {
                            operator_state(&issuer, MatrixStore::disconnected_for_tests())
                        } else {
                            plain_state()
                        }
                    };
                    let mut bare: Vec<(&str, &str)> = Vec::new();
                    if let Some(c) = credential {
                        bare.push(("authorization", c));
                    }
                    let mut labelled = bare.clone();
                    labelled.push(("x-munarium-console-session", session));
                    let (s1, b1) = call(state(), method, path, &bare, body).await;
                    let (s2, b2) = call(state(), method, path, &labelled, body).await;
                    let what = format!(
                        "{method} {path} credential={credential:?} operator_auth={operator_auth}"
                    );
                    assert_eq!(s1, s2, "{what}: {b1} vs {b2}");
                    assert_eq!(code(&b1), code(&b2), "{what}");
                    if path == "/v1/whoami" && s1 == StatusCode::OK {
                        assert_eq!(b1["tenant"], b2["tenant"], "{what}");
                        assert_eq!(b1["roles"], b2["roles"], "{what}");
                        assert_eq!(b2["operator"], false, "{what}");
                        assert_eq!(b2["via"], "server-console-shared", "{what}");
                    }
                    compared += 1;
                }
            }
        }
    }
    assert_eq!(compared, 2 * 6 * 8 * 2);
}

/// Operator-identity messages read as sentences: a string literal broken
/// across source lines without `\` keeps the indentation as a run of spaces
/// in the log or the startup error.
#[test]
fn operator_messages_have_no_runs_of_spaces() {
    let sources = [
        ("lib.rs", include_str!("../lib.rs")),
        ("config.rs", include_str!("../config.rs")),
        ("operator.rs", include_str!("../operator.rs")),
    ];
    let mut checked = 0;
    for (file, src) in sources {
        for (n, line) in src.lines().enumerate() {
            if !line.to_lowercase().contains("operator") || line.contains("\\n") {
                continue;
            }
            for literal in line.split('"').skip(1).step_by(2) {
                checked += 1;
                assert!(
                    !literal.trim().contains("   "),
                    "{file}:{}: a message with a run of spaces: {literal:?}",
                    n + 1
                );
            }
        }
    }
    assert!(checked > 20, "the scan found only {checked} literals");
}

/// With operator auth off, a static caller is what it was in 1.5, and its
/// actor is now recorded rather than left empty.
#[tokio::test]
async fn a_static_caller_is_unchanged_and_named_by_its_credential() {
    let auth = bearer(SVC_MGMT);
    let (status, body) = call(
        plain_state(),
        "GET",
        "/v1/whoami",
        &[("authorization", &auth)],
        "",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["roles"], json!(["mgmt"]));
    assert_eq!(body["actor"], "acme:mgmt");
    assert_eq!(body["via"], "api");
    assert_eq!(body["operator"], false);
}

/// Every journal write made for a caller goes through `Caller::stamp`, so a
/// row written under an operator always names them. Read from the source,
/// like the route-drift check, because a missed call site is exactly the
/// defect (1.5.3 left `actor` empty on every row but promote's).
#[test]
fn every_journal_write_for_a_caller_is_stamped() {
    let sources = [
        ("rest.rs", include_str!("../rest.rs")),
        (
            "document_sources.rs",
            include_str!("../document_sources.rs"),
        ),
        ("query_documents.rs", include_str!("../query_documents.rs")),
        ("execute.rs", include_str!("../execute.rs")),
        ("mcp.rs", include_str!("../mcp.rs")),
    ];
    let mut checked = 0;
    for (file, src) in sources {
        for (i, _) in src.match_indices(".journal(") {
            let call: String = src[i + ".journal(".len()..]
                .chars()
                .take(160)
                .filter(|c| !c.is_whitespace())
                .collect();
            if !call.starts_with("&caller.tenant,") {
                continue;
            }
            checked += 1;
            assert!(
                call.starts_with("&caller.tenant,caller.stamp("),
                "{file}: a journal write for a caller does not go through caller.stamp: {call}"
            );
        }
    }
    assert!(
        checked >= 6,
        "found only {checked} caller journal writes; the scan has drifted from the source"
    );
}

/// The journal under an operator, on a real store: actor, display name and
/// `via`, and the drift flag both console values raise and an API apply
/// clears.
#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn operator_writes_are_journaled_as_the_operator() {
    let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL")
        .expect("MUNARIUM_MATRIX_TEST_DATABASE_URL");
    let store = MatrixStore::connect(&url, 3).await.unwrap();
    store.migrate().await.unwrap();

    let tenant = format!("opj-{}", uuid::Uuid::new_v4().simple());
    let map = format!(
        "version: 1\noperators:\n  - match: {{ subject: op-admin }}\n    tenant: {tenant}\n    matrix: [mgmt, rw]\n"
    );
    let settings = super::OperatorSettings::new(ISSUER, AUDIENCE, None, "m", &map).unwrap();
    let issuer = TestIssuer::new("k1");
    let mut state = AppState::new(
        config(static_tokens(&tenant), Some(settings.clone())),
        store,
    );
    Arc::get_mut(&mut state).unwrap().operator = Some(Arc::new(super::OperatorVerifier::new(
        settings,
        Arc::new(super::StaticKeySource(issuer.key_set())),
    )));

    let yaml = include_str!("../../../../fixtures/assets/valid/datasource.crm.yaml");
    let op = issuer.token("op-admin", json!({ "name": "Ada Operator" }));
    let svc_ro = bearer(SVC_RO);
    let svc_rw = bearer(SVC_RW);
    let apply = |headers: Vec<(&'static str, String)>| {
        let state = state.clone();
        async move {
            let h: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
            call(state, "POST", "/v1/assets", &h, yaml).await
        }
    };

    // 1. An operator applies in place.
    let (status, body) = apply(vec![
        ("authorization", svc_ro.clone()),
        ("x-munarium-operator-token", op.clone()),
        ("x-munarium-request-id", "request-1".into()),
        ("x-munarium-decision-id", "decision-1".into()),
        ("x-munarium-expected-tenant", tenant.clone()),
    ])
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["principal"]["tenant"], tenant);
    assert_eq!(body["principal"]["roles"], json!(["mgmt", "rw"]));
    assert_eq!(body["principal"]["subject"], "op-admin");
    let asset_ref = body["asset_ref"].as_str().unwrap().to_string();
    let journal = |state: Arc<AppState>, tenant: String| async move {
        state
            .store
            .list_journal(
                &tenant,
                &munarium_matrix_store::journal::JournalQuery {
                    kind: Some("apply".into()),
                    limit: 10,
                    ..Default::default()
                },
            )
            .await
            .unwrap()
    };
    let rows = journal(state.clone(), tenant.clone()).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(
        rows[0].actor.as_deref(),
        Some(format!("{ISSUER}#op-admin").as_str())
    );
    assert_eq!(rows[0].actor_display.as_deref(), Some("Ada Operator"));
    assert_eq!(rows[0].via.as_deref(), Some("server-console"));
    assert_eq!(rows[0].request_id.as_deref(), Some("request-1"));
    assert_eq!(rows[0].decision_id.as_deref(), Some("decision-1"));
    assert_eq!(rows[0].asset_kind.as_deref(), Some("DataSource"));
    let drifted = state.store.drifted_assets(&tenant).await.unwrap();
    assert_eq!(
        drifted.len(),
        1,
        "a server-console apply raises the drift flag"
    );
    assert_eq!(drifted[0].asset_ref, asset_ref);
    assert_eq!(drifted[0].kind.as_deref(), Some("DataSource"));

    // A git/CLI apply of another registry kind with the same reference leaves
    // the console's DataSource apply drifted.
    let query_document = include_str!("../../../../fixtures/assets/valid/query-document.yaml")
        .replace("name: pipeline, version: 1", "name: crm, version: 1");
    let (status, body) = call(
        state.clone(),
        "POST",
        "/v1/assets",
        &[("authorization", svc_rw.as_str())],
        &query_document,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["asset_ref"], asset_ref);
    assert_eq!(body["kind"], "QueryDocument");
    assert_eq!(state.store.drifted_assets(&tenant).await.unwrap(), drifted);

    // 2. A plain API apply of the same bytes clears it, and names its credential.
    let (status, body) = apply(vec![("authorization", svc_rw.clone())]).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["unchanged"], true);
    let rows = journal(state.clone(), tenant.clone()).await;
    assert_eq!(rows[0].via.as_deref(), Some("api"));
    assert_eq!(
        rows[0].actor.as_deref(),
        Some(format!("{tenant}:rw").as_str())
    );
    assert!(rows[0].actor_display.is_none());
    assert!(state
        .store
        .drifted_assets(&tenant)
        .await
        .unwrap()
        .is_empty());

    // 3. A shared-credential console apply raises it again, labelled shared,
    //    and keeps the row redacted although the session id is recorded.
    let (status, _) = apply(vec![
        ("authorization", svc_rw.clone()),
        ("x-munarium-console-session", "mcs1_shared".into()),
    ])
    .await;
    assert_eq!(status, StatusCode::OK);
    let rows = journal(state.clone(), tenant.clone()).await;
    assert_eq!(rows[0].via.as_deref(), Some("server-console-shared"));
    assert_eq!(
        rows[0].actor.as_deref(),
        Some(format!("shared:{tenant}:rw").as_str())
    );
    assert!(rows[0].redacted, "a session reference is not request data");
    assert_eq!(state.store.drifted_assets(&tenant).await.unwrap().len(), 1);
}
