// SPDX-License-Identifier: Apache-2.0
//! HTTP fixtures and end-to-end assertions for the Matrix operations pages.

use super::*;
use serde_json::{json, Value};

pub(super) fn configure(
    config: &mut crate::config::Config,
    pki: &RunPki,
    stub: &Stub,
) -> Result<tempfile::NamedTempFile, String> {
    if stub.transport() == Transport::Plaintext {
        config.outbound = munarium_providers::outbound::OutboundPolicy::plaintext_allowed();
    }
    config.outbound = config
        .outbound
        .clone()
        .with_bundle_pem(pki.ca_pem().as_bytes())?;
    config.matrix_base_url = Some(stub.url());
    let mut token = tempfile::NamedTempFile::new().map_err(|e| e.to_string())?;
    token
        .write_all(MATRIX_TOKEN.as_bytes())
        .map_err(|e| e.to_string())?;
    config.matrix_management =
        crate::matrix_mgmt::Settings::from_lookup(&config.outbound, |key| {
            (key == crate::matrix_mgmt::TOKEN_REF)
                .then(|| format!("file:{}", token.path().display()))
        })?;
    Ok(token)
}

const ACTION_TOKEN: &str = "s11secretmarker-typed-action";

fn action_post(path: &str, role: Role, fields: &[(&str, &str)]) -> Request<Body> {
    let form = fields
        .iter()
        .map(|(name, value)| format!("{name}={}", crate::dashboard::path_segment(value)))
        .collect::<Vec<_>>()
        .join("&");
    let mut request = Request::post(path)
        .header("authorization", format!("Bearer {MGMT_TOKEN}"))
        .header("content-type", "application/x-www-form-urlencoded");
    if role == Role::View {
        request = request.header(VIEW_ONLY_HEADER, "1");
    }
    request.body(Body::from(form)).unwrap()
}

fn input_value<'a>(html: &'a str, name: &str) -> &'a str {
    html.split_once(&format!(r#"name="{name}" value=""#))
        .unwrap_or_else(|| panic!("missing {name} on review"))
        .1
        .split_once('"')
        .unwrap()
        .0
}

async fn action_csrf(state: &AppState) -> String {
    let path = "/admin/matrix";
    let req = request(path, Role::Mgmt);
    match crate::dashboard::admin_auth(state, req.headers()).await {
        Ok(admin) => admin.csrf,
        Err(response) => panic!("action fixture sign-in returned {}", response.status()),
    }
}

#[tokio::test]
#[ignore = "requires the disposable HTTPS Matrix S-11 fixtures"]
async fn s11_live_query_document_principal_and_tenant_guard() {
    use crate::matrix_mgmt::{Error, JournalFilters};
    use munarium_providers::outbound::OutboundPolicy;

    let url = std::env::var("S11_MATRIX_LIVE_URL").unwrap();
    let disabled = std::env::var("S11_MATRIX_LIVE_DISABLED_URL").unwrap();
    for address in [&url, &disabled] {
        let parsed = reqwest::Url::parse(address).unwrap();
        assert_eq!(parsed.scheme(), "https");
        assert_eq!(parsed.host_str(), Some("127.0.0.1"));
    }
    let settings =
        |key: &str| (key == crate::matrix_mgmt::TOKEN_REF).then(|| "S11_MATRIX_MGMT".into());
    let mut config = crate::providers_api::usage_tests::test_config(None, auth(), false);
    config.outbound = OutboundPolicy::from_env().unwrap();
    config.matrix_management =
        crate::matrix_mgmt::Settings::from_lookup(&config.outbound, settings).unwrap();
    config.matrix_base_url = Some(url);
    let mut disabled_config = config.clone();
    disabled_config.matrix_base_url = Some(disabled);
    let disabled_client = crate::matrix_mgmt::Client::from_config(
        &disabled_config,
        crate::body_budget::Budget::new(None, None).unwrap(),
    )
    .unwrap()
    .unwrap();
    let state = AppState::new(config).await.unwrap();
    let path = "/admin/matrix/actions/query-document-run/fictional-pipeline";
    let day = "2026-09-30";
    let (_, list) = fetch(&state, "/admin/matrix/document-sources", Role::Mgmt).await;
    assert!(list.contains(path), "{list}");
    let (status, review) = fetch(&state, &format!("{path}?slice={day}"), Role::Mgmt).await;
    assert_eq!(status, 200, "{review}");
    let csrf = input_value(&review, "_csrf");
    let plan = input_value(&review, "plan");
    let post = |token| {
        action_post(
            path,
            Role::Mgmt,
            &[
                ("_csrf", csrf),
                ("plan", plan),
                ("slice", day),
                ("matrix_token", token),
            ],
        )
    };
    let other = crate::config::resolve_secret("S11_MATRIX_OTHER_RW").unwrap();
    let (status, refused) = render_request(&state, post(&other)).await;
    assert_eq!(status, 403, "{refused}");
    assert!(refused.contains("tenant_mismatch"));
    let mgmt = crate::config::resolve_secret("S11_MATRIX_MGMT").unwrap();
    assert_eq!(render_request(&state, post(&mgmt)).await.0, 403);
    let rw = crate::config::resolve_secret("S11_MATRIX_RW").unwrap();
    let (status, result) = render_request(&state, post(&rw)).await;
    assert_eq!(status, 200, "{result}");
    assert!(result.contains("shared:t:rw") && result.contains("/admin/matrix/jobs/"));
    assert!(result.contains("query_document=fictional-pipeline"));
    assert!(!result.contains(&rw));

    let (_, audit) = render_request(
        &state,
        request("/v1/reports/console-actions?product=matrix", Role::Mgmt),
    )
    .await;
    let audit: Value = serde_json::from_str(&audit).unwrap();
    let action_id = audit["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["action"] == "matrix.querydoc.run" && row["outcome"] == "ok")
        .unwrap()["id"]
        .as_str()
        .unwrap();
    let auth = request("/admin/matrix", Role::Mgmt);
    let admin = crate::dashboard::admin_auth(&state, auth.headers())
        .await
        .unwrap();
    let client = state.matrix.management.as_ref().unwrap();
    let journal = client
        .journal(
            &admin,
            action_id,
            &JournalFilters {
                request_id: Some(action_id),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    assert!(journal
        .entries
        .iter()
        .any(|entry| entry.request_id.as_deref() == Some(action_id)
            && entry.actor.as_deref() == Some("shared:t:rw")
            && entry.outcome == "ok"));

    client.conditional_decisions(action_id).await.unwrap();
    client.decision_id_correlation(action_id).await.unwrap();
    let stale = crate::matrix_mgmt::dto::DecisionRequest {
        decision_id: "s11-live-stale-review".into(),
        reason: None,
        expected_promotion: Some(crate::matrix_mgmt::dto::ExpectedPromotion {
            mapping_version: 1,
            promoted_at: "2026-09-30 00:00:00+00".into(),
        }),
    };
    let typed = crate::dashboard::Secret::new(rw);
    let error = client
        .demote(
            &admin,
            &uuid::Uuid::new_v4().to_string(),
            "s11-unregistered",
            &stale,
            Some(&typed),
        )
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Refused { code, from_matrix: true, .. } if code == "stale_review")
    );

    let mut default_tenant = admin;
    default_tenant.tenant.tenant_id = "tenant-default".into();
    let error = disabled_client
        .sync(&default_tenant, action_id, "unregistered", Some(&typed))
        .await
        .unwrap_err();
    assert!(
        matches!(error, Error::Refused { code, from_matrix: true, .. } if code == "tenant_unverified")
    );
}

#[tokio::test]
async fn s11_query_document_run_reviews_and_submits_a_slice() {
    let pki = RunPki::generate();
    let rendered = run_case(
        &Case::page("/admin/matrix/document-sources").matrix(Transport::Tls, Condition::Healthy),
        &pki,
    )
    .await
    .unwrap();
    let state = &rendered.state;
    let stub = rendered.matrix.as_ref().unwrap();
    let day = "2026-12-08";
    let path = "/admin/matrix/actions/query-document-run/sample";
    let upstream = "/v1/query-documents/sample/runs";
    let listing = Reply::Json(
        200,
        json!({
            "assets":[{"name":"sample","asset_ref":"sample@2","kind":"QueryDocument",
                        "version":2,"created_at":MATRIX_TIME}]
        }),
    );
    stub.set("GET", "/v1/query-documents", listing.clone());
    stub.set(
        "GET",
        "/v1/query-documents/sample",
        Reply::Yaml("metadata: {name: sample, version: 2}\n".into()),
    );
    let (_, catalogue) = fetch(state, "/admin/matrix/document-sources", Role::Mgmt).await;
    assert!(catalogue.contains(path));
    assert_eq!(input_value(&catalogue, "slice").len(), 10);
    let before = chrono::Utc::now().date_naive().to_string();
    let (_, default_review) = fetch(state, path, Role::Mgmt).await;
    let default = input_value(&default_review, "slice");
    assert!(default == before || default == chrono::Utc::now().date_naive().to_string());
    let (status, review) = fetch(state, &format!("{path}?slice={day}"), Role::Mgmt).await;
    assert_eq!(status, 200);
    assert!(review.contains("sample@2, slice 2026-12-08"));
    let csrf = input_value(&review, "_csrf");
    let plan = input_value(&review, "plan");
    let post = |slice| {
        action_post(
            path,
            Role::Mgmt,
            &[
                ("_csrf", csrf),
                ("plan", plan),
                ("slice", slice),
                ("matrix_token", ACTION_TOKEN),
            ],
        )
    };
    for (slice, expected) in [("2026-02-30", 422), ("2026-12-09", 409)] {
        assert_eq!(render_request(state, post(slice)).await.0, expected);
    }
    assert!(stub.seen().iter().all(|request| request.method != "POST"));
    for (reply, status, marker) in [
        (
            Reply::MatchJson {
                request: json!({"slice":day}),
                status: 200,
                response: json!({"accepted":1,"jobs":["slice-job"],"detail":"queued"}),
            },
            200,
            "/admin/matrix/jobs/slice-job",
        ),
        (
            Reply::Json(
                403,
                json!({"type":"https://munarium.ioka.io/problems/matrix/forbidden",
            "detail":"Matrix rw is required."}),
            ),
            403,
            "Matrix rw is required.",
        ),
        (
            Reply::Json(
                403,
                json!({"type":"https://munarium.ioka.io/problems/matrix/tenant_unverified",
                       "detail":"Matrix authentication is disabled."}),
            ),
            403,
            "tenant_unverified",
        ),
        (Reply::Json(503, json!({})), 502, "outcome unknown"),
    ] {
        stub.set("POST", upstream, reply);
        let (actual, body) = render_request(state, post(day)).await;
        assert_eq!(actual, status, "{body}");
        assert!(body.contains(marker), "{body}");
        if status == 200 {
            assert!(body.contains("/admin/matrix/document-sources?query_document=sample"));
        }
        assert!(!body.contains(ACTION_TOKEN));
    }
    let seen = stub.seen();
    let writes: Vec<_> = seen
        .iter()
        .filter(|request| request.method == "POST")
        .collect();
    assert_eq!(writes.len(), 4);
    assert!(writes.iter().all(|request| {
        request.path == upstream
            && request.headers.iter().any(|(name, value)| {
                name == "authorization" && value == &format!("Bearer {ACTION_TOKEN}")
            })
    }));
    assert_eq!(
        seen.iter()
            .filter(|request| request
                .headers
                .iter()
                .any(|(_, value)| value.contains(ACTION_TOKEN)))
            .count(),
        writes.len()
    );
    let (_, audit) = render_request(
        state,
        request("/v1/reports/console-actions?product=matrix", Role::Mgmt),
    )
    .await;
    assert!(audit.contains("matrix.querydoc.run"));
    assert!(audit.contains("sample/2026-12-08"));
    let request_id = &writes[0]
        .headers
        .iter()
        .find(|(name, _)| name == "x-munarium-request-id")
        .unwrap()
        .1;
    assert!(audit.contains(request_id));
    assert!(audit.contains("invalid-slice-date"));
    assert!(audit.contains("tenant_unverified"));
    assert!(!audit.contains(ACTION_TOKEN));

    let stub = stubs::matrix(&pki, Transport::Tls, Condition::Healthy).await;
    let mut config = crate::providers_api::usage_tests::test_config(None, auth(), false);
    let _token_file = configure(&mut config, &pki, &stub).unwrap();
    replies(&stub, Condition::Healthy, false, true, None);
    let version: Value = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/matrix-management/version.json"
    ))
    .unwrap();
    assert!(!version["capabilities"]
        .as_array()
        .unwrap()
        .contains(&json!(crate::matrix_mgmt::QUERY_DOCUMENT_RUNS)));
    stub.set("GET", "/version", Reply::Json(200, version));
    stub.set("GET", "/v1/query-documents", listing);
    let unsupported = AppState::new(config).await.unwrap();
    let (_, catalogue) = fetch(&unsupported, "/admin/matrix/document-sources", Role::Mgmt).await;
    assert!(catalogue.contains("sample"));
    assert!(!catalogue.contains(path));
    assert!(catalogue.contains(crate::matrix_mgmt::QUERY_DOCUMENT_RUNS));
    assert!(stub.seen().iter().all(|request| request.method != "POST"));
}

#[tokio::test]
async fn s11_mapping_decisions_require_both_advertised_capabilities() {
    let pki = RunPki::generate();
    for (present, missing) in [
        ("conditional-decisions", "decision-id-correlation"),
        ("decision-id-correlation", "conditional-decisions"),
    ] {
        let stub = stubs::matrix(&pki, Transport::Tls, Condition::Healthy).await;
        let mut config = crate::providers_api::usage_tests::test_config(None, auth(), false);
        let _token_file = configure(&mut config, &pki, &stub).unwrap();
        replies(&stub, Condition::Healthy, false, true, None);
        let mut version: Value = serde_json::from_str(include_str!(
            "../../../../../tests/fixtures/matrix-management/version.json"
        ))
        .unwrap();
        version["capabilities"]
            .as_array_mut()
            .unwrap()
            .extend([json!("expected-tenant"), json!(present)]);
        stub.set("GET", "/version", Reply::Json(200, version));
        stub.set(
            "GET",
            "/v1/mappings/sample",
            Reply::Yaml("metadata: {name: sample, version: 2}\n".into()),
        );
        let state = AppState::new(config).await.unwrap();
        let (status, page) = fetch(&state, "/admin/matrix/mappings/sample", Role::Mgmt).await;
        assert_eq!(status, 200);
        assert!(page.contains("/admin/matrix/actions/mapping-run/sample"));
        assert!(page.contains(missing));
        let csrf = action_csrf(&state).await;
        for action in ["promote", "demote", "rollback"] {
            let path = format!("/admin/matrix/actions/{action}/sample");
            assert!(!page.contains(&path));
            let (status, review) = fetch(&state, &path, Role::Mgmt).await;
            assert_eq!(status, 200);
            assert!(review.contains(missing));
            assert!(!review.contains(r#"name="plan""#));
            let (status, result) = render_request(
                &state,
                action_post(
                    &path,
                    Role::Mgmt,
                    &[
                        ("_csrf", &csrf),
                        ("plan", "previous-review"),
                        ("confirm", "sample"),
                        ("decision_id", "ticket"),
                        ("matrix_token", ACTION_TOKEN),
                    ],
                ),
            )
            .await;
            assert_eq!(status, 409, "{action} without {missing}");
            assert!(result.contains(missing));
        }
        assert!(stub.seen().iter().all(|request| request.method != "POST"));
    }
}

#[tokio::test]
async fn s11_matrix_actions_follow_the_catalogue_and_audit_the_submitted_request() {
    let pki = RunPki::generate();
    let rendered = run_case(
        &Case::page("/admin/matrix")
            .matrix(Transport::Plaintext, Condition::Healthy)
            .matrix_registry_data(),
        &pki,
    )
    .await
    .unwrap();
    let state = &rendered.state;
    let stub = rendered.matrix.as_ref().unwrap();
    let old = run_case(
        &Case::page("/admin/matrix").matrix(Transport::Tls, Condition::OldVersion),
        &pki,
    )
    .await
    .unwrap();
    let old_csrf = action_csrf(&old.state).await;
    for kind in [
        "datasources",
        "document-sources",
        "contracts",
        "metricviews",
        "dataviews",
        "mappings",
    ] {
        stub.set(
            "GET",
            &format!("/v1/{kind}/sample"),
            Reply::Yaml("metadata: {name: sample, version: 2}\n".into()),
        );
    }
    stub.set(
        "GET",
        "/v1/document-sources/sample/pass",
        Reply::Json(
            200,
            json!({"assetRef":"sample@2", "enumerationId":"pass-1"}),
        ),
    );
    let promoted_at = "2026-12-08 12:00:00.123456+00";
    stub.set(
        "GET",
        "/v1/mappings/sample/promotion",
        Reply::Json(
            200,
            json!({
                "mapping":"sample@2", "mode":"authoritative", "promoted":true,
                "promoted_version":2, "promoted_at":promoted_at, "authority_scopes":1,
                "latest_run":{"run_id":"reconcile-1","state":"ok","observations":2,
                              "discrepancies":0,"ambiguous":0,"findings_filed":0,"proposals":0},
                "gates":{"identity_precision":1.0,"value_conformance":1.0,
                         "min_identity_precision":0.9,"min_value_conformance":0.9,
                         "observations":2,"run_id":"reconcile-1"}
            }),
        ),
    );
    let principal = json!({
        "tenant":TENANT, "roles":["rw"], "operator":false,
        "actor":"shared-fixture", "via":"server-console-shared", "auth_disabled":false
    });
    let accepted =
        json!({"accepted":1,"jobs":["job-1"],"detail":ACTION_TOKEN,"principal":principal});
    let mut cases = vec![
        (
            "probe",
            "datasources/sample/probe",
            'A',
            json!({"source":"sample","reachable":true,"breaker":"closed","principal":principal}),
        ),
        (
            "introspect",
            "datasources/sample/introspect",
            'A',
            json!({"source":"sample","posture":{"ok":true,"principal":"database-reader"},"principal":principal}),
        ),
        ("sync", "datasources/sample/sync", 'B', accepted.clone()),
        (
            "document-sync",
            "document-sources/sample/sync",
            'B',
            accepted.clone(),
        ),
        ("mapping-run", "mappings/sample/run", 'B', accepted),
        (
            "reset-pass",
            "document-sources/sample/reset-pass",
            'C',
            json!({"assetRef":"sample@2","reset":true,"principal":principal}),
        ),
        (
            "acknowledge",
            "document-denials/ddn-00000000-0000-0000-0000-000000000001/acknowledge",
            'C',
            json!({"id":"ddn-00000000-0000-0000-0000-000000000001","acknowledged":true,"principal":principal}),
        ),
        (
            "promote",
            "mappings/sample/promote",
            'C',
            json!({"mapping":"sample@2","mode":"authoritative","promoted":true,"authority_scopes":1,"principal":principal}),
        ),
        (
            "demote",
            "mappings/sample/demote",
            'C',
            json!({"mapping":"sample@2","mode":"authoritative","promoted":false,"authority_scopes":1,"principal":principal}),
        ),
        (
            "rollback",
            "mappings/sample/rollback",
            'C',
            json!({"mapping":"sample@2","decision_id":"ticket","superseded":1,"skipped_no_prior":0,
                   "already_rolled_back":0,"disputed":0,"principal":principal}),
        ),
    ];
    for (slug, upstream) in [
        ("verify-contract", "contracts/sample/verify"),
        ("verify-metric-view", "metricviews/sample/verify"),
        ("verify-data-view", "dataviews/sample/verify"),
    ] {
        cases.push((
            slug,
            upstream,
            'B',
            json!({"contract":"sample","passed":2,"failed":0,"principal":principal}),
        ));
    }
    let (_, source) = fetch(state, "/admin/matrix/sources/sample", Role::Mgmt).await;
    let csrf = input_value(&source, "_csrf");
    let mut last_request_id = String::new();
    for (slug, upstream, tier, success) in cases {
        let upstream = format!("/v1/{upstream}");
        let target = if slug == "acknowledge" {
            "ddn-00000000-0000-0000-0000-000000000001"
        } else {
            "sample"
        };
        let path = format!("/admin/matrix/actions/{slug}/{target}");
        let (status, review) = fetch(state, &path, Role::Mgmt).await;
        let plan = if tier == 'A' {
            assert_eq!(status, 405, "{slug}");
            ""
        } else {
            assert_eq!(status, 200, "{slug}");
            assert!(review.contains(&upstream), "{slug}");
            assert!(review.contains("when you submit"), "{slug}");
            let role = if matches!(slug, "reset-pass" | "acknowledge") {
                "mgmt"
            } else {
                "rw"
            };
            assert!(review.contains(&format!("Matrix {role} token")), "{slug}");
            assert!(review.contains("without TLS.</p>"), "{slug}");
            assert!(!review.contains(ACTION_TOKEN), "{slug}");
            assert_eq!(review.contains(r#"name="confirm""#), tier == 'C', "{slug}");
            input_value(&review, "plan")
        };
        let fields = |csrf, plan, confirmation| {
            [
                ("_csrf", csrf),
                ("plan", plan),
                ("confirm", confirmation),
                ("decision_id", "ticket"),
                ("reason", "reviewed"),
                ("matrix_token", ACTION_TOKEN),
            ]
        };
        let (status, unavailable) = render_request(
            &old.state,
            action_post(
                &path,
                Role::Mgmt,
                &fields(&old_csrf, "previous-review", target),
            ),
        )
        .await;
        assert_eq!(status, 409, "{slug}");
        assert!(unavailable.contains("upgrade Matrix"), "{slug}");
        let count = stub
            .seen()
            .iter()
            .filter(|req| req.method == "POST")
            .count();
        for (role, form, expected) in [
            (Role::Mgmt, fields("", plan, target), 403),
            (Role::Mgmt, fields(&old_csrf, plan, target), 403),
            (Role::View, fields(csrf, plan, target), 403),
        ] {
            let (status, _) = render_request(state, action_post(&path, role, &form)).await;
            assert_eq!(status, expected, "{slug}");
        }
        if tier != 'A' {
            let (status, _) = render_request(
                state,
                action_post(&path, Role::Mgmt, &fields(csrf, "stale", target)),
            )
            .await;
            assert_eq!(status, 409, "{slug}");
        }
        if tier == 'C' {
            let (status, _) = render_request(
                state,
                action_post(&path, Role::Mgmt, &fields(csrf, plan, "wrong")),
            )
            .await;
            assert_eq!(status, 422, "{slug}");
        }
        assert_eq!(
            stub.seen()
                .iter()
                .filter(|req| req.method == "POST")
                .count(),
            count,
            "{slug}"
        );
        let expected_request = match slug {
            "promote" => Some(json!({
                "decision_id":"ticket", "reason":"reviewed",
                "expected_run":{"mapping_version":2,"run_id":"reconcile-1"},
            })),
            "demote" | "rollback" => Some(json!({
                "decision_id":"ticket", "reason":"reviewed",
                "expected_promotion":{"mapping_version":2,"promoted_at":promoted_at},
            })),
            _ => None,
        };
        let success = match expected_request {
            Some(request) => Reply::MatchJson {
                request,
                status: 200,
                response: success,
            },
            None => Reply::Json(200, success),
        };
        for (reply, expected, marker) in [
            (success, 200, "shared-fixture"),
            (
                Reply::Json(
                    403,
                    json!({"type":"https://munarium.ioka.io/problems/matrix/tenant_mismatch",
                "detail":"The credential belongs to a different tenant."}),
                ),
                403,
                "tenant_mismatch",
            ),
            (Reply::Json(503, json!({})), 502, "outcome unknown"),
            (Reply::Json(500, json!({})), 502, "outcome unknown"),
        ] {
            stub.set("POST", &upstream, reply);
            let (status, body) = render_request(
                state,
                action_post(&path, Role::Mgmt, &fields(csrf, plan, target)),
            )
            .await;
            assert_eq!(status, expected, "{slug} {body}");
            assert!(body.contains(marker), "{slug} {marker}");
            assert!(body.contains(&upstream), "{slug}");
            assert!(!body.contains(ACTION_TOKEN), "{slug}");
            let requests = stub.seen();
            let matches = requests
                .iter()
                .rev()
                .find(|req| req.method == "POST")
                .unwrap();
            assert_eq!(matches.path, upstream, "{slug}");
            if slug == "reset-pass" {
                let query = matches.query.as_deref().unwrap();
                assert!(query.contains("expectedAssetRef=sample%402"), "{query}");
                assert!(query.contains("expectedEnumerationId=pass-1"), "{query}");
            }
            let header = |name| {
                matches
                    .headers
                    .iter()
                    .find(|(key, _)| key == name)
                    .map(|(_, value)| value.as_str())
                    .unwrap()
            };
            assert_eq!(header("x-munarium-expected-tenant"), TENANT);
            assert!(body.contains(header("x-munarium-request-id")), "{slug}");
            last_request_id = header("x-munarium-request-id").into();
            let report = state
                .console_audit
                .list_matching(
                    TENANT,
                    &Default::default(),
                    Some(last_request_id.parse().unwrap()),
                )
                .await
                .unwrap();
            let row = &report.rows[0];
            assert_eq!(
                row.outcome,
                match expected {
                    200 => "ok",
                    403 => "refused",
                    _ => "unknown",
                },
                "{slug}"
            );
            if matches!(slug, "promote" | "demote" | "rollback") {
                assert_eq!(row.decision_id.as_deref(), Some("ticket"), "{slug}");
                assert_eq!(row.reason.as_deref(), Some("reviewed"), "{slug}");
            }
        }
        let mut sent = 4;
        if tier == 'C' {
            stub.set(
                "POST",
                &upstream,
                Reply::Json(
                    409,
                    json!({
                        "type":"https://munarium.ioka.io/problems/matrix/stale_review",
                        "detail":"The reviewed revision changed.",
                        "refusal":{
                            "class":"invalid",
                            "code":"stale_review",
                            "message":"The reviewed revision changed."
                        }
                    }),
                ),
            );
            let (status, body) = render_request(
                state,
                action_post(&path, Role::Mgmt, &fields(csrf, plan, target)),
            )
            .await;
            assert_eq!(status, 409, "{slug}");
            assert!(body.contains("stale_review"), "{slug}");
            sent += 1;
        }
        assert_eq!(
            stub.seen()
                .iter()
                .filter(|req| req.method == "POST")
                .count(),
            count + sent
        );
    }
    assert!(stub.seen().iter().all(|req| req.method == "POST"
        || !req
            .headers
            .iter()
            .any(|(_, value)| value.contains(ACTION_TOKEN))));
    assert!(old
        .matrix
        .as_ref()
        .unwrap()
        .seen()
        .iter()
        .all(|req| req.method != "POST"));
    let (status, audit) = render_request(
        state,
        request(
            "/v1/reports/console-actions?product=matrix&limit=200",
            Role::Mgmt,
        ),
    )
    .await;
    assert_eq!(status, 200);
    assert!(audit.contains("matrix.mapping.rollback"));
    assert!(audit.contains("tenant_mismatch"));
    assert!(audit.contains(&last_request_id));
    assert!(!audit.contains(ACTION_TOKEN));
}

#[tokio::test]
async fn s11_s12_tls_failure_before_send_is_unreachable() {
    let pki = RunPki::generate();
    for path in ["/admin/matrix/actions/probe/sample", AUTHOR] {
        let page = run_case(
            &Case::page(AUTHOR).matrix(Transport::UntrustedCertificate, Condition::Healthy),
            &pki,
        )
        .await
        .unwrap();
        let csrf = action_csrf(&page.state).await;
        let fields = [("_csrf", csrf.as_str()), ("matrix_token", ACTION_TOKEN)];
        let (status, body) = if path == AUTHOR {
            let form = [
                ("_csrf", csrf.as_str()),
                ("step", "validate"),
                ("yaml", AUTHOR_DRAFT),
            ];
            let (_, status, body) = author_post(&page.state, path, &form, Role::Mgmt).await;
            (status, String::from_utf8(body).unwrap())
        } else {
            render_request(&page.state, action_post(path, Role::Mgmt, &fields)).await
        };
        assert_eq!(status, 502, "{path} {body}");
        assert!(body.contains("certificate not trusted"), "{path} {body}");
        assert!(page.matrix.as_ref().unwrap().seen().is_empty());
        let report = page
            .state
            .console_audit
            .list_matching(TENANT, &Default::default(), None)
            .await
            .unwrap();
        assert_eq!(report.rows[0].outcome, "unreachable", "{path}");
    }
}

#[tokio::test]
async fn s11_postgres_keeps_the_matrix_action_request_and_outcome() {
    let Ok(database_url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("S-11 PostgreSQL case requires MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let pki = RunPki::generate();
    let stub = stubs::matrix(&pki, Transport::Tls, Condition::Healthy).await;
    let mut config =
        crate::providers_api::usage_tests::test_config(Some(database_url), auth(), false);
    let _service_file = configure(&mut config, &pki, &stub).unwrap();
    replies(&stub, Condition::Healthy, false, true, None);
    let path = "/admin/matrix/actions/probe/pg-fixture";
    stub.set(
        "POST",
        "/v1/datasources/pg-fixture/probe",
        Reply::Json(
            200,
            json!({
                "source":"pg-fixture", "reachable":true, "breaker":"closed"
            }),
        ),
    );
    let state = AppState::new(config).await.unwrap();
    let csrf = action_csrf(&state).await;
    let (status, body) = render_request(
        &state,
        action_post(
            path,
            Role::Mgmt,
            &[("_csrf", &csrf), ("matrix_token", ACTION_TOKEN)],
        ),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    let id = stub
        .seen()
        .into_iter()
        .find(|req| req.method == "POST")
        .and_then(|req| {
            req.headers
                .into_iter()
                .find(|(name, _)| name == "x-munarium-request-id")
        })
        .unwrap()
        .1;
    let row: (String, String, String, String) = sqlx::query_as(
        "SELECT product, action, target, outcome FROM console_actions WHERE tenant_id = $1 AND id = $2",
    )
    .bind(TENANT)
    .bind(uuid::Uuid::parse_str(&id).unwrap())
    .fetch_one(state.pg_pool().unwrap()).await.unwrap();
    assert_eq!(
        row,
        (
            "matrix".into(),
            "matrix.source.probe".into(),
            "pg-fixture".into(),
            "ok".into()
        )
    );
    assert!(body.contains(&id));
    assert!(!body.contains(ACTION_TOKEN));
}

pub(super) fn replies(
    stub: &Stub,
    condition: Condition,
    empty: bool,
    operations: bool,
    operator: Option<(&str, &str)>,
) {
    let set = |path: &str, value| stub.set("GET", path, Reply::Json(200, value));
    let mut version: Value = serde_json::from_str(include_str!(
        "../../../../../tests/fixtures/matrix-management/version.json"
    ))
    .unwrap();
    version["capabilities"].as_array_mut().unwrap().extend([
        json!("journal-filters"),
        json!("expected-tenant"),
        json!("conditional-decisions"),
        json!("decision-id-correlation"),
        json!(crate::matrix_mgmt::QUERY_DOCUMENT_RUNS),
    ]);
    version["server_configured"] = json!(false);
    version["server_compatibility"] = json!("unknown");
    match condition {
        Condition::Unavailable | Condition::Hanging => return,
        Condition::OldVersion => {
            version["version"] = json!("1.5.3");
            version.as_object_mut().unwrap().remove("capabilities");
            set("/version", version);
            return;
        }
        _ => set("/version", version),
    }
    match condition {
        Condition::Refusing => {
            let reply = Reply::Json(
                403,
                json!({
                    "type": "https://munarium.ioka.io/problems/matrix/forbidden",
                    "detail": "Matrix refused the harness credential."
                }),
            );
            stub.set("GET", "/v1/whoami", reply.clone());
            stub.set("GET", "/readyz", reply);
            return;
        }
        Condition::Faulting => {
            stub.set("GET", "/readyz", Reply::Json(500, json!({})));
            return;
        }
        _ => {}
    }
    let mut identity = json!({
        "tenant": TENANT, "roles": ["mgmt"], "operator": false,
        "actor": "matrix-harness-operator", "via": "server-console-shared", "auth_disabled": false
    });
    if let Some((issuer, tenant)) = operator {
        identity["tenant"] = json!(tenant);
        identity["operator"] = json!(true);
        identity["issuer"] = json!(issuer);
        identity["subject"] = json!("alice");
        identity["via"] = json!("server-console");
    }
    set("/v1/whoami", identity);
    if !operations {
        return;
    }
    operation_rows(
        |path, reply| stub.set("GET", path, reply),
        empty,
        operator.map_or(TENANT, |(_, tenant)| tenant),
    );
}

fn operation_rows(reply_on: impl Fn(&str, Reply), empty: bool, tenant: &str) {
    let set = |path: &str, value| reply_on(path, Reply::Json(200, value));
    let put_row = |path: &str, field: &str, row, mut data: Value| {
        data[field] = json!(if empty { vec![] } else { vec![row] });
        set(path, data);
    };
    let observed = "2026-12-07T12:00:00Z";
    set("/readyz", json!({"ok":true}));
    put_row(
        "/v1/reports/queues",
        "queues",
        json!({"queue":"sync","state":"queued","count":1,"oldest_age_seconds":12}),
        json!({}),
    );
    put_row(
        "/v1/reports/activity",
        "kinds",
        json!({"kind":"probe","total":2,"refused":1}),
        json!({"hours":24}),
    );
    put_row(
        "/v1/reports/refusals",
        "refusals",
        json!({"kind":"probe","code":"fixture_refusal","count":1}),
        json!({"hours":24}),
    );
    put_row(
        "/v1/reports/budgets",
        "sources",
        json!({"source":"orders","held":1,"settled":2,"released":3}),
        json!({}),
    );
    put_row(
        "/v1/reports/sync-runs",
        "runs",
        json!({
            "id":"run-example","source":"orders","entity":"orders","state":"done","mode":"full",
            "records_read":2,"records_rendered":2,"records_excluded":0,"documents_uploaded":2,
            "documents_skipped":0,"started_at":observed
        }),
        json!({}),
    );
    put_row(
        "/v1/reports/checkpoints",
        "checkpoints",
        json!({
            "source":"orders","entity":"orders","version":"1","watermark":"7","updated_at":observed
        }),
        json!({}),
    );
    put_row(
        "/v1/reports/drift",
        "assets",
        json!({"asset_ref":"orders@1","kind":"DataSource","applied_at":observed}),
        json!({}),
    );
    put_row(
        "/v1/journal",
        "entries",
        json!({
            "id":"probe-1","kind":"probe","tenant":tenant,"source":"orders","outcome":"ok","created_at":observed
        }),
        json!({}),
    );
    for (resource, name, kind) in [
        ("datasources", "orders", "DataSource"),
        ("document-sources", "invoices", "DocumentSource"),
        ("query-documents", "summary", "QueryDocument"),
    ] {
        put_row(
            &format!("/v1/{resource}"),
            "assets",
            json!({
                "asset_ref":format!("{name}@1"),"name":name,"version":1,"kind":kind,"created_at":observed
            }),
            json!({}),
        );
        reply_on(
            &format!("/v1/{resource}/{name}"),
            Reply::Yaml(format!(
                "kind: {kind}\nmetadata:\n  name: {name}\n  version: 1\n# <escaped>"
            )),
        );
    }
    let queued = json!({
        "id":"job-queued","queue":"sync","kind":"sync","target":"orders","entity":"rows",
        "state":"queued","attempts":0,"created_at":observed,"updated_at":observed,
        "scheduled_at":observed,"age_seconds":12
    });
    let mut refused = queued.clone();
    refused["id"] = json!("job-refused");
    refused["state"] = json!("refused");
    refused["error_code"] = json!("fixture_refusal");
    refused["error_message"] = json!("Fixture disallowed this work <escaped>.");
    set(
        "/v1/jobs",
        if empty {
            json!({"jobs":[]})
        } else {
            json!({"jobs":[queued, refused],"next_cursor":"123.job-refused"})
        },
    );
    set("/v1/jobs/job-queued", queued);
    set("/v1/jobs/job-refused", refused);
    put_row(
        "/v1/document-denials",
        "events",
        json!({
            "id":"denial-1","assetRef":"invoices@1","itemId":"sample-1","reason":"unmapped",
            "observedAt":observed
        }),
        json!({"next":"denial-1"}),
    );
    put_row(
        "/v1/document-sources/invoices/skips",
        "items",
        json!({
            "itemId":"skipped-1","reason":"unchanged","observedAt":observed
        }),
        json!({"next":"sample-1"}),
    );
    set(
        "/v1/document-sources/invoices/status",
        json!({
            "assetRef":"invoices@1","itemId":"sample-1","serverPath":"docs/sample-1"
        }),
    );
    put_row(
        "/v1/query-documents/summary/slices",
        "slices",
        json!({
            "slice":"2026-12-07","state":"queued","published":false,"job_id":"job-queued"
        }),
        json!({}),
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        console_oidc::tests::Issuer,
        dashboard::tests::{
            cookie_set, proxy_memory_sign_in, proxy_request, proxy_test_state, PROXY_TEST_MAPPING,
        },
    };

    #[tokio::test]
    async fn operations_show_lockstep_history_failures_and_safe_links() {
        let pki = RunPki::generate();
        let healthy = |path| Case::page(path).matrix(Transport::Tls, Condition::Healthy);

        let status = run_case(&healthy("/admin/matrix"), &pki).await.unwrap();
        assert!(status.body.contains("Signed in with a shared token. Matrix records these actions against a credential, not a person. Configure proxy sign-on for per-person audit."));
        assert!(status.body.contains("Matrix has no Server configured"));
        assert!(!status.body.contains("drifted"));
        assert!(status.body.contains("last answered <time"));
        assert!(status.body.contains("12 s"));

        let jobs = run_case(
            &healthy("/admin/matrix/jobs?queue=sync&source=orders"),
            &pki,
        )
        .await
        .unwrap();
        for text in [
            "job-queued",
            "job-refused",
            "fixture_refusal",
            "&lt;escaped&gt;",
            "queue=sync&amp;source=orders&amp;cursor=123.job-refused",
        ] {
            assert!(jobs.body.contains(text), "missing {text}");
        }
        assert!(jobs
            .matrix
            .as_ref()
            .unwrap()
            .seen()
            .iter()
            .any(|request| request.path == "/v1/jobs"
                && request.query.as_deref() == Some("queue=sync&source=orders")));
        let (code, refreshed) = fetch(
            &jobs.state,
            "/admin/matrix/jobs/job-refused?refresh=1",
            Role::Mgmt,
        )
        .await;
        assert_eq!(code, 200);
        assert!(refreshed.contains("10;url=/admin/matrix/jobs/job-refused?refresh=1"));
        assert!(refreshed.contains("fixture_refusal"));

        let source = run_case(&healthy("/admin/matrix/sources/orders"), &pki)
            .await
            .unwrap();
        assert!(source.body.contains("Drifted: applied in place."));
        assert!(source.body.contains("run-example"));
        assert!(source.body.contains("fixture_refusal"));
        assert!(source.body.contains("# &lt;escaped&gt;"));

        let documents = run_case(
            &healthy("/admin/matrix/document-sources?query_document=summary"),
            &pki,
        )
        .await
        .unwrap();
        assert!(documents.body.contains("Query document slices"));
        assert!(documents.body.contains("denial-1"));
        assert!(documents.body.contains("mxctl query-documents run"));
        let item = run_case(
            &healthy("/admin/matrix/document-sources/invoices?item=sample-1"),
            &pki,
        )
        .await
        .unwrap();
        assert!(item.body.contains("docs/sample-1"));
        assert!(item.body.contains("after=sample-1&amp;item=sample-1"));
        assert!(item
            .matrix
            .as_ref()
            .unwrap()
            .seen()
            .iter()
            .any(
                |request| request.path == "/v1/document-sources/invoices/status"
                    && request.query.as_deref() == Some("itemId=sample-1")
            ));

        let stub = status.matrix.unwrap();
        stub.set(
            "GET",
            "/v1/reports/queues",
            Reply::Json(500, json!({"detail":"private store error"})),
        );
        let (_, partial) = fetch(&status.state, "/admin/matrix", Role::Mgmt).await;
        assert!(partial.contains("Matrix reported an error"));
        assert!(partial.contains("matrix-harness-operator"));
        assert!(!partial.contains("private store error"));

        let legacy = run_case(
            &Case::page("/admin/matrix/sources").matrix(Transport::Tls, Condition::OldVersion),
            &pki,
        )
        .await
        .unwrap();
        assert!(legacy.body.contains("Use mxctl"));
        assert!(!legacy.body.contains("matrix pages"));
        let legacy_requests = legacy.matrix.unwrap().seen();
        assert!(legacy_requests.iter().all(|r| r.path == "/version"));
    }

    #[tokio::test]
    async fn an_operator_gets_not_found_for_another_tenants_matrix_details() {
        let issuer = Issuer::start().await;
        let mapping = mapping_file();
        let alice = issuer.sign(&issuer.claims("alice"), "issuer-key");
        let mut bob_claims = issuer.claims("bob");
        bob_claims["oid"] = json!("other-oid");
        let bob = issuer.sign(&bob_claims, "issuer-key");
        let pki = RunPki::generate();
        let stub = stubs::matrix(&pki, Transport::Tls, Condition::Healthy).await;
        let mut config = crate::providers_api::usage_tests::test_config(None, auth(), false);
        let _token_file = configure(&mut config, &pki, &stub).unwrap();
        replies(
            &stub,
            Condition::Healthy,
            false,
            false,
            Some((&issuer.url, "s06-a")),
        );
        stub.set_for_operator(
            &bob,
            "GET",
            "/v1/whoami",
            Reply::Json(
                200,
                json!({
                    "tenant":"s06-b", "roles":["mgmt"], "operator":true, "issuer":issuer.url,
                    "subject":"bob", "actor":"bob", "via":"server-console"
                }),
            ),
        );
        operation_rows(
            |path, reply| stub.set_for_operator(&bob, "GET", path, reply),
            false,
            "s06-b",
        );
        let state = proxy_test_state(&issuer, config, mapping.path(), false).await;
        let alice_session = proxy_handle(&state, &issuer, issuer.claims("alice")).await;
        let bob_session = proxy_handle(&state, &issuer, bob_claims).await;

        for (path, upstream, owner_content) in [
            (
                "/admin/matrix/sources/orders",
                "/v1/datasources/orders",
                "kind: DataSource",
            ),
            (
                "/admin/matrix/document-sources/invoices?item=sample-1",
                "/v1/document-sources/invoices",
                "docs/sample-1",
            ),
            (
                "/admin/matrix/jobs/job-queued",
                "/v1/jobs/job-queued",
                "Failure or refusal",
            ),
        ] {
            stub.set(
                "GET",
                upstream,
                Reply::Json(
                    404,
                    json!({
                        "type":"https://munarium.ioka.io/problems/matrix/not-found",
                        "detail":"fixture not found"
                    }),
                ),
            );
            let (status, body) = proxy_page(&state, path, &bob, Some(&bob_session)).await;
            assert_eq!(status, 200, "owner of {path}");
            assert!(body.contains(owner_content), "owner of {path}");

            let start = stub.seen().len();
            let (status, body) = proxy_page(&state, path, &alice, Some(&alice_session)).await;
            assert_eq!(status, 404, "other tenant requesting {path}");
            assert_eq!(
                state_markers(&body),
                BTreeSet::from(["error".into()]),
                "{path}"
            );
            assert!(body.contains("Matrix resource not found."), "{path}");
            assert!(!body.contains(owner_content), "{path}");
            let requests = stub.seen();
            assert!(requests[start..]
                .iter()
                .any(|request| request.path == upstream));
            assert!(
                requests[start..].iter().all(|request| matches!(
                    request.path.as_str(),
                    "/version" | "/v1/whoami"
                ) || request.path == upstream),
                "secondary reads for {path}"
            );
        }
    }

    #[tokio::test]
    async fn source_drift_uses_the_applied_assets_kind_and_version() {
        let pki = RunPki::generate();
        let path = "/admin/matrix/sources/orders";
        let case = Case::page(path).matrix(Transport::Tls, Condition::Healthy);
        let rendered = run_case(&case, &pki).await.unwrap();
        let stub = rendered.matrix.unwrap();

        stub.set("GET", "/v1/reports/drift", Reply::Json(200, json!({"assets":[
            {"asset_ref":"orders@1","kind":"DocumentSource","applied_at":"2026-12-07T12:00:00Z"},
            {"asset_ref":"orders@2","kind":"DataSource","applied_at":"2026-12-07T12:00:00Z"}
        ]})));
        let (_, body) = fetch(&rendered.state, path, Role::Mgmt).await;
        assert!(body.contains("No in-place drift recorded."));
        assert!(!body.contains("Matrix did not report the kind"));
        assert!(!body.contains("Drifted: applied in place."));

        stub.set(
            "GET",
            "/v1/reports/drift",
            Reply::Json(
                200,
                json!({"assets":[
                    {"asset_ref":"orders@1","applied_at":"2026-12-07T12:00:00Z"}
                ]}),
            ),
        );
        let (_, body) = fetch(&rendered.state, path, Role::Mgmt).await;
        assert!(body.contains("drift reported for orders@1; Matrix did not report the kind"));

        stub.set(
            "GET",
            "/v1/datasources/orders",
            Reply::Json(
                403,
                json!({
                    "type":"https://munarium.ioka.io/problems/matrix/forbidden",
                    "detail":"fixture source read refused"
                }),
            ),
        );
        let (_, body) = fetch(&rendered.state, path, Role::Mgmt).await;
        assert_eq!(state_markers(&body), BTreeSet::from(["refused".into()]));
        assert!(body.contains("fixture source read refused"));
        assert!(!body.contains("Matrix did not supply the applied source version"));
    }

    #[tokio::test]
    async fn matrix_status_loads_server_reports_on_postgres() {
        let Ok(database_url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("S-09 PostgreSQL case requires MUNARIUM_TEST_DATABASE_URL");
            return;
        };
        let pki = RunPki::generate();
        let stub = stubs::matrix(&pki, Transport::Tls, Condition::Unavailable).await;
        let tenant = format!("s09-{}", uuid::Uuid::new_v4().simple());
        let auth = AuthMode::Static(vec![(
            MGMT_TOKEN.into(),
            tenant,
            crate::config::StaticRole::Mgmt,
        )]);
        let mut config =
            crate::providers_api::usage_tests::test_config(Some(database_url), auth, false);
        let _token_file = configure(&mut config, &pki, &stub).unwrap();
        let state = AppState::new(config).await.unwrap();
        assert!(state.pg_pool().is_some());
        let (status, body) = fetch(&state, "/admin/matrix", Role::Mgmt).await;
        assert_eq!(status, 200);
        assert!(body.contains("Matrix did not answer."));
        assert!(body.contains("Active runbook data views appear here."));
        assert!(body.contains("0 hierarchy turns"));
        assert!(!body.contains("Server could not read this report"));
    }

    #[tokio::test]
    async fn all_operations_pages_show_the_transport_reason() {
        let pki = RunPki::generate();
        for &path in MATRIX_PAGES {
            let case = Case::page(path).matrix(Transport::UntrustedCertificate, Condition::Healthy);
            let rendered = run_case(&case, &pki).await.unwrap();
            assert!(
                rendered
                    .body
                    .contains("Matrix is unreachable: certificate not trusted"),
                "{path}"
            );
            assert!(!rendered.matrix.unwrap().saw_value(MATRIX_TOKEN), "{path}");
        }
    }

    #[tokio::test]
    async fn s11_proxy_review_uses_the_matrix_grant_and_never_prompts_for_a_token() {
        let issuer = Issuer::start().await;
        let mapping = mapping_file();
        let token = issuer.sign(&issuer.claims("alice"), "issuer-key");
        let pki = RunPki::generate();
        let stub = stubs::matrix(&pki, Transport::Plaintext, Condition::Healthy).await;
        let mut config = crate::providers_api::usage_tests::test_config(None, auth(), false);
        let _token_file = configure(&mut config, &pki, &stub).unwrap();
        let path = "/admin/matrix/actions/sync/sample";
        stub.set(
            "GET",
            "/v1/datasources/sample",
            Reply::Yaml("metadata: {name: sample, version: 2}\n".into()),
        );
        for roles in [json!(["mgmt"]), json!(["mgmt", "rw"])] {
            replies(
                &stub,
                Condition::Healthy,
                false,
                true,
                Some((&issuer.url, "s06-a")),
            );
            stub.set("GET", "/v1/whoami", Reply::Json(200, json!({
                "tenant":"s06-a", "roles":roles, "operator":true, "issuer":issuer.url,
                "subject":"alice", "actor":"alice", "via":"server-console", "auth_disabled":false
            })));
            let state = proxy_test_state(&issuer, config.clone(), mapping.path(), false).await;
            let session = proxy_handle(&state, &issuer, issuer.claims("alice")).await;
            let (status, body) = proxy_page(&state, path, &token, Some(&session)).await;
            assert_eq!(status, 200, "{body}");
            assert!(!body.contains(r#"type="password""#), "{body}");
            assert!(!body.contains(&token), "{body}");
            if roles.as_array().unwrap().len() == 1 {
                assert!(body.contains("Your Matrix role does not include rw."));
                assert!(!body.contains(r#"name="plan""#));
            } else {
                let warning = body
                    .rfind("Your sign-in token is forwarded to Matrix without TLS.")
                    .unwrap();
                let button = body
                    .find(r#"<button type="submit">Sync now</button>"#)
                    .unwrap();
                assert!(warning < button);
                assert!(body.contains(r#"name="plan""#));
            }
        }
        assert!(stub.seen().iter().all(|request| request.method != "POST"));
    }

    #[tokio::test]
    async fn proxy_matrix_pages_use_the_control_scheme_and_refuse_tenant_mismatch() {
        let issuer = Issuer::start().await;
        let mapping = mapping_file();
        let token = issuer.sign(&issuer.claims("alice"), "issuer-key");
        let pki = RunPki::generate();
        for transport in [Transport::Tls, Transport::Plaintext] {
            let stub = stubs::matrix(&pki, transport, Condition::Healthy).await;
            let mut config = crate::providers_api::usage_tests::test_config(None, auth(), false);
            let _token_file = configure(&mut config, &pki, &stub).unwrap();
            replies(
                &stub,
                Condition::Healthy,
                false,
                true,
                Some((&issuer.url, "s06-a")),
            );
            let state = proxy_test_state(&issuer, config, mapping.path(), false).await;
            let session = proxy_handle(&state, &issuer, issuer.claims("alice")).await;
            for &path in MATRIX_PAGES {
                let (status, body) = proxy_page(&state, path, &token, Some(&session)).await;
                assert_eq!(status, 200, "{path}");
                assert_eq!(
                    body.contains("Your sign-in token is forwarded to Matrix without TLS."),
                    transport == Transport::Plaintext,
                    "{path}"
                );
                assert!(!body.contains(&token), "{path}");
                assert!(!body.contains("Signed in with a shared token."), "{path}");
            }
            assert!(stub.saw_value(&token));

            replies(
                &stub,
                Condition::Healthy,
                false,
                true,
                Some((&issuer.url, "s06-b")),
            );
            // The old console session already cached Matrix's original grant.
            let session = proxy_handle(&state, &issuer, issuer.claims("alice")).await;
            let count = stub.seen().len();
            for &path in MATRIX_PAGES {
                let (status, body) = proxy_page(&state, path, &token, Some(&session)).await;
                assert_eq!(status, 200, "{path}");
                assert!(body.contains("operator_tenant_mismatch"), "{path}");
                assert!(!body.contains("job-queued</a>"), "{path}");
            }
            assert!(stub.seen()[count..]
                .iter()
                .all(|seen| matches!(seen.path.as_str(), "/v1/whoami" | "/version" | "/readyz")));
        }
    }

    #[tokio::test]
    async fn expired_proxy_sign_in_returns_to_each_matrix_page() {
        let issuer = Issuer::start().await;
        let mapping = mapping_file();
        let config = crate::providers_api::usage_tests::test_config(None, auth(), false);
        let state = proxy_test_state(&issuer, config, mapping.path(), false).await;
        let mut claims = issuer.claims("alice");
        claims["exp"] = json!(chrono::Utc::now().timestamp() - 300);
        let expired = issuer.sign(&claims, "issuer-key");
        let mut failures = Vec::new();
        for path in MATRIX_PAGES
            .iter()
            .copied()
            .chain([super::AUTHOR, "/admin/matrix/author/apply"])
        {
            let (status, body) = proxy_page(&state, path, &expired, None).await;
            let expected = super::super::super::states::stale_sign_in_href(path);
            if status != 401
                || !body.contains("data-state=\"stale-sign-in\"")
                || !body.contains("class=\"badge warn\">stale sign-in")
                || !local_links(&body).contains(&expected)
            {
                failures.push(format!("{path} returned {status} without the shared amber stale sign-in state and its return link"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    fn mapping_file() -> tempfile::NamedTempFile {
        let mut file = tempfile::NamedTempFile::new().unwrap();
        file.write_all(PROXY_TEST_MAPPING.as_bytes()).unwrap();
        file
    }

    async fn proxy_handle(
        state: &Arc<AppState>,
        issuer: &Issuer,
        claims: serde_json::Value,
    ) -> String {
        let response = proxy_memory_sign_in(state, issuer, "/admin/operators", claims).await;
        cookie_set(&response, crate::console_sessions::SESSION_COOKIE).unwrap()
    }

    async fn proxy_page(
        state: &Arc<AppState>,
        path: &str,
        token: &str,
        handle: Option<&str>,
    ) -> (u16, String) {
        let response = proxy_request(state, path, Some(token), handle, None).await;
        let status = response.status().as_u16();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        (status, String::from_utf8(body.to_vec()).unwrap())
    }
}

const AUTHOR: &str = "/admin/matrix/author";
const AUTHOR_DRAFT: &str = "kind: QueryContract\r\nmetadata: { name: sample, version: 2 }\r\n";
const AUTHOR_OLD: &str = "kind: QueryContract\nmetadata: { name: sample, version: 1 }\n";

pub(super) fn author_fixtures(stub: &Stub, empty: bool) {
    stub.set(
        "GET",
        "/version",
        Reply::Json(
            200,
            json!({
                "version": "1.6.0", "contract_version": "1.0.0", "role": "all", "target_server_version": "1.6.0",
                "capabilities": [
                    "author-seed", "conditional-decisions", "decision-id-correlation", "expected-tenant", "operator-identity"
                ]
            }),
        ),
    );
    stub.set("GET", "/v1/whoami", Reply::Json(200, json!({
        "tenant": TENANT, "roles": ["mgmt", "rw"], "operator": false, "actor": "matrix-author", "via": "server-console-shared", "auth_disabled": false
    })));
    let sources = if empty {
        vec![]
    } else {
        vec![
            json!({"asset_ref":"orders@1", "name":"orders", "version":1, "kind":"DataSource", "created_at":MATRIX_TIME}),
        ]
    };
    stub.set(
        "GET",
        "/v1/datasources",
        Reply::Json(200, json!({"assets": sources})),
    );
    stub.set("GET", "/v1/contracts", Reply::Json(200, json!({
        "assets": [{"asset_ref":"sample@1", "name":"sample", "version":1, "kind":"QueryContract", "created_at":MATRIX_TIME}]
    })));
    stub.set(
        "GET",
        "/v1/contracts/sample@1",
        Reply::Yaml(AUTHOR_OLD.to_owned()),
    );
    stub.set(
        "POST",
        "/v1/assets/validate",
        Reply::Json(200, json!({"valid": true, "findings": []})),
    );
    stub.set(
        "POST",
        "/v1/assets",
        Reply::Json(
            200,
            json!({
                "asset_ref": "sample@2", "kind": "QueryContract", "unchanged": false
            }),
        ),
    );
}

fn author_input(html: &str, name: &str) -> String {
    html.split_once(&format!(r#"name="{name}" value=""#))
        .unwrap_or_else(|| panic!("missing input {name}: {html}"))
        .1
        .split('"')
        .next()
        .unwrap()
        .to_owned()
}

async fn author_post(
    state: &Arc<AppState>,
    path: &str,
    fields: &[(&str, &str)],
    role: Role,
) -> (axum::http::HeaderMap, u16, Vec<u8>) {
    let form = fields
        .iter()
        .map(|(key, value)| format!("{key}={}", crate::dashboard::inventory::urlencode(value)))
        .collect::<Vec<_>>()
        .join("&");
    let mut request = Request::post(path)
        .header("authorization", format!("Bearer {MGMT_TOKEN}"))
        .header("content-type", "application/x-www-form-urlencoded");
    if role == Role::View {
        request = request.header(VIEW_ONLY_HEADER, "1");
    }
    let response = crate::rest::router(state.clone())
        .oneshot(request.body(Body::from(form)).unwrap())
        .await
        .unwrap();
    let headers = response.headers().clone();
    let status = response.status().as_u16();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (headers, status, bytes.to_vec())
}

#[tokio::test]
async fn author_validate_export_download_and_apply_review() {
    use sha2::{Digest, Sha256};

    let pki = RunPki::generate();
    let case = Case::page(AUTHOR).matrix(Transport::Tls, Condition::Healthy);
    let page = run_case(&case, &pki).await.unwrap();
    assert_eq!(page.status, 200);
    assert!(page.body.contains("Seed contract"));
    let (status, loaded) = fetch(
        &page.state,
        "/admin/matrix/author?kind=QueryContract&name=sample%401",
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 200, "{loaded}");
    assert!(loaded.contains("name: sample, version: 1"));
    let csrf = author_input(&page.body, "_csrf");
    let fields = [
        ("_csrf", csrf.as_str()),
        ("step", "validate"),
        ("yaml", AUTHOR_DRAFT),
    ];
    let (_, status, bytes) = author_post(&page.state, AUTHOR, &fields, Role::Mgmt).await;
    let validation = String::from_utf8(bytes).unwrap();
    assert_eq!(status, 200, "{validation}");
    for expected in [
        "Draft is valid",
        "Applied version 1",
        "Export for git",
        "Apply in place",
        "@@",
    ] {
        assert!(validation.contains(expected), "{expected}: {validation}");
    }
    assert!(!validation.contains("<script"));

    let reads_before_export = page.matrix.as_ref().unwrap().seen().len();
    let draft = author_input(&validation, "draft");
    let plan = author_input(&validation, "plan");
    let export = [
        ("_csrf", csrf.as_str()),
        ("draft", draft.as_str()),
        ("plan", plan.as_str()),
    ];
    let (_, status, bytes) = author_post(
        &page.state,
        "/admin/matrix/author/export",
        &export,
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 200);
    assert!(String::from_utf8(bytes).unwrap().contains("sample@2.yaml"));
    let download = |format| [export[0], export[1], export[2], ("download", format)];
    let (headers, status, yaml) = author_post(
        &page.state,
        "/admin/matrix/author/export",
        &download("yaml"),
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=\"sample@2.yaml\""
    );
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(yaml, AUTHOR_DRAFT.as_bytes());
    let (headers, status, manifest) = author_post(
        &page.state,
        "/admin/matrix/author/export",
        &download("manifest"),
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 200);
    assert_eq!(
        headers["content-disposition"],
        "attachment; filename=\"sample@2.yaml.sha256\""
    );
    assert_eq!(
        manifest,
        format!("{:x}  sample@2.yaml\n", Sha256::digest(&yaml)).as_bytes()
    );

    assert_eq!(
        page.matrix.as_ref().unwrap().seen().len(),
        reads_before_export
    );
    let (_, fresh) = fetch(&page.state, AUTHOR, Role::Mgmt).await;
    assert!(!fresh.contains("name: sample, version: 2"));
    let review = validation
        .split_once("<summary>Review apply in place</summary>")
        .unwrap()
        .1;
    let apply_plan = author_input(review, "plan");
    let latest = author_input(review, "latest");
    let mut apply = [
        ("_csrf", csrf.as_str()),
        ("draft", draft.as_str()),
        ("plan", apply_plan.as_str()),
        ("latest", latest.as_str()),
        ("typed", "wrong"),
        ("decision_id", " DEC/42 "),
        ("reason", "Approved test apply"),
        ("token", "disposable-author-rw"),
    ];
    let stub = page.matrix.as_ref().unwrap();
    let count = stub.seen().len();
    let (_, status, _) = author_post(
        &page.state,
        "/admin/matrix/author/apply",
        &apply,
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 422);
    apply[4].1 = "sample@2";
    apply[3].1 = "2";
    let (_, status, _) = author_post(
        &page.state,
        "/admin/matrix/author/apply",
        &apply,
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(count, stub.seen().len());
    apply[3].1 = latest.as_str();

    let (headers, status, bytes) = author_post(
        &page.state,
        "/admin/matrix/author/apply",
        &apply,
        Role::Mgmt,
    )
    .await;
    let result = String::from_utf8(bytes).unwrap();
    assert_eq!(status, 200, "{result}");
    let id = headers["x-request-id"].to_str().unwrap();
    assert!(result.contains(id) && result.contains("DEC/42"));
    assert!(!result.contains("disposable-author-rw"));
    let sent = stub
        .seen()
        .into_iter()
        .find(|row| row.method == "POST" && row.path == "/v1/assets")
        .unwrap();
    assert!(sent
        .headers
        .iter()
        .any(|(key, value)| key == "x-munarium-request-id" && value == id));
    assert!(sent
        .headers
        .iter()
        .any(|(key, value)| key == "x-munarium-decision-id" && value == "DEC/42"));
    assert!(sent
        .headers
        .iter()
        .any(|(key, value)| key == "x-munarium-expected-asset-version" && value == "1"));
    let report = page
        .state
        .console_audit
        .list_matching(TENANT, &Default::default(), Some(id.parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(report.rows.len(), 1);
    assert_eq!(report.rows[0].product, "matrix");
    assert_eq!(report.rows[0].decision_id.as_deref(), Some("DEC/42"));
    assert_eq!(
        report.rows[0].reason.as_deref(),
        Some("Approved test apply")
    );
    assert!(sent.headers.iter().any(|(key, value)| {
        key == "x-munarium-decision-reason" && value == "Approved test apply"
    }));
    stub.set("POST", "/v1/assets", Reply::Json(500, json!({})));
    let (headers, status, body) = author_post(
        &page.state,
        "/admin/matrix/author/apply",
        &apply,
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 502);
    assert!(String::from_utf8(body).unwrap().contains("outcome unknown"));
    let id = headers["x-request-id"].to_str().unwrap().parse().unwrap();
    let report = page
        .state
        .console_audit
        .list_matching(TENANT, &Default::default(), Some(id))
        .await
        .unwrap();
    assert_eq!(report.rows[0].outcome, "unknown");
    stub.set("POST", "/v1/assets", Reply::Json(409, json!({
        "type": "https://munarium.ioka.io/problems/matrix/stale_review", "detail": "Registry changed"
    })));
    let (_, status, bytes) = author_post(
        &page.state,
        "/admin/matrix/author/apply",
        &apply,
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 409);
    assert!(String::from_utf8(bytes).unwrap().contains("stale_review"));
    let before = stub.seen().len();
    stub.set(
        "POST",
        "/v1/assets",
        Reply::Json(
            403,
            json!({
                "type": "https://munarium.ioka.io/problems/matrix/tenant_mismatch",
                "detail": "The credential belongs to a different tenant."
            }),
        ),
    );
    let (_, status, bytes) = author_post(
        &page.state,
        "/admin/matrix/author/apply",
        &apply,
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 403);
    assert!(String::from_utf8(bytes)
        .unwrap()
        .contains("tenant_mismatch"));
    let seen = stub.seen();
    let requests = &seen[before..];
    let writes: Vec<_> = requests.iter().filter(|row| row.method == "POST").collect();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].path, "/v1/assets");
    assert!(writes[0]
        .headers
        .iter()
        .any(|(key, value)| key == "x-munarium-expected-tenant" && value == TENANT));
    assert!(requests.iter().all(|row| row.path != "/v1/whoami"));
}

#[tokio::test]
async fn author_refuses_without_matrix_calls_for_oversize_csrf_and_view() {
    let pki = RunPki::generate();
    let case = Case::page(AUTHOR).matrix(Transport::Tls, Condition::Healthy);
    let page = run_case(&case, &pki).await.unwrap();
    let csrf = author_input(&page.body, "_csrf");
    let stub = page.matrix.as_ref().unwrap();
    let count = stub.seen().len();
    let oversized = "x".repeat(256 * 1024 + 1);
    for (role, csrf, yaml, expected) in [
        (Role::Mgmt, csrf.as_str(), oversized.as_str(), 413),
        (Role::Mgmt, "invalid", AUTHOR_DRAFT, 403),
        (Role::View, csrf.as_str(), AUTHOR_DRAFT, 403),
    ] {
        let (_, status, _) = author_post(
            &page.state,
            AUTHOR,
            &[("_csrf", csrf), ("step", "validate"), ("yaml", yaml)],
            role,
        )
        .await;
        assert_eq!(status, expected);
    }
    assert_eq!(count, stub.seen().len());
    let (_, body) = fetch(&page.state, AUTHOR, Role::View).await;
    assert!(!body.contains("name=\"yaml\""));
}

#[tokio::test]
async fn author_seed_success_and_refusal_keep_the_editor_usable() {
    let pki = RunPki::generate();
    let case = Case::page(AUTHOR).matrix(Transport::Tls, Condition::Healthy);
    let page = run_case(&case, &pki).await.unwrap();
    let csrf = author_input(&page.body, "_csrf");
    let stub = page.matrix.as_ref().unwrap();
    stub.set("POST", "/v1/datasources/orders/introspect", Reply::Json(403, json!({
        "type": "https://munarium.ioka.io/problems/matrix/forbidden", "detail": "Source unavailable"
    })));
    let seed = [
        ("_csrf", csrf.as_str()),
        ("step", "seed"),
        ("source", "orders"),
        ("token", "disposable-author-rw"),
    ];
    let (_, status, bytes) = author_post(&page.state, AUTHOR, &seed, Role::Mgmt).await;
    let html = String::from_utf8(bytes).unwrap();
    assert_eq!(status, 403);
    assert!(html.contains("Source unavailable"));
    assert!(html.contains("></textarea>"));
    assert!(!html.contains("disposable-author-rw"));
    stub.set(
        "POST",
        "/v1/datasources/orders/introspect",
        Reply::Json(
            200,
            json!({
                "source": "orders",
                "posture": {"ok":true,"principal":"fixture"},
                "draft_contract_yaml": AUTHOR_DRAFT
            }),
        ),
    );
    let (_, status, bytes) = author_post(&page.state, AUTHOR, &seed, Role::Mgmt).await;
    let html = String::from_utf8(bytes).unwrap();
    assert_eq!(status, 200, "{html}");
    assert!(html.contains("Contract draft seeded."));
    assert!(html.contains("name: sample, version: 2"));
    assert!(stub
        .seen()
        .iter()
        .any(|row| row.path == "/v1/datasources/orders/introspect"
            && row.query.as_deref() == Some("draft=contract")));
}
