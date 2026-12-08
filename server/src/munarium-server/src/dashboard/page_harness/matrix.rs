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
    version["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(json!("journal-filters"));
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
        dashboard::tests::{proxy_request, proxy_test_state, PROXY_TEST_MAPPING},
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
            let (status, body) = proxy_page(&state, path, &bob).await;
            assert_eq!(status, 200, "owner of {path}");
            assert!(body.contains(owner_content), "owner of {path}");

            let start = stub.seen().len();
            let (status, body) = proxy_page(&state, path, &alice).await;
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
        let auth = AuthMode::Static(vec![(MGMT_TOKEN.into(), tenant, "mgmt".into())]);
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
            for &path in MATRIX_PAGES {
                let (status, body) = proxy_page(&state, path, &token).await;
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
            let count = stub.seen().len();
            for &path in MATRIX_PAGES {
                let (status, body) = proxy_page(&state, path, &token).await;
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
            let (status, body) = proxy_page(&state, path, &expired).await;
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

    async fn proxy_page(state: &Arc<AppState>, path: &str, token: &str) -> (u16, String) {
        let response = proxy_request(state, path, Some(token), None, None).await;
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
                "capabilities": ["author-seed", "conditional-decisions", "decision-id-correlation", "operator-identity"]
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
    let report = crate::console_audit::list_matching(
        &page.state,
        TENANT,
        &Default::default(),
        Some(id.parse().unwrap()),
    )
    .await
    .unwrap();
    assert_eq!(report.rows.len(), 1);
    assert_eq!(report.rows[0].product, "matrix");
    assert_eq!(report.rows[0].decision_id.as_deref(), Some("DEC/42"));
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
    let writes = stub
        .seen()
        .iter()
        .filter(|row| row.path == "/v1/assets" && row.method == "POST")
        .count();
    stub.set("GET", "/v1/whoami", Reply::Json(200, json!({
        "tenant": "another-tenant", "roles": ["rw"], "operator": false, "actor": "matrix-author",
        "via": "server-console-shared", "auth_disabled": false
    })));
    let (_, status, _) = author_post(
        &page.state,
        "/admin/matrix/author/apply",
        &apply,
        Role::Mgmt,
    )
    .await;
    assert_eq!(status, 403);
    assert_eq!(
        stub.seen()
            .iter()
            .filter(|row| row.path == "/v1/assets" && row.method == "POST")
            .count(),
        writes
    );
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
