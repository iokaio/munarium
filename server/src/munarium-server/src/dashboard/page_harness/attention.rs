// SPDX-License-Identifier: Apache-2.0
//! Overview and needs-attention page regressions.

use super::*;

#[tokio::test]
async fn s17_attention_transport_opt_outs_link_to_settings() {
    let pki = RunPki::generate();
    let path = "/admin/attention";
    let labels = [
        "Server listener serves plain HTTP (TLS terminated upstream)",
        "Server accepts plain HTTP targets (MUNARIUM_OUTBOUND_TLS=optional). Targets in use: Matrix data plane, Matrix control plane",
        "Matrix listener serves plain HTTP",
        "Matrix accepts plain HTTP targets",
    ];
    let plaintext = run_case(
        &Case::page(path)
            .listener(Listener::PlaintextBehindHttps)
            .matrix(Transport::Plaintext, Condition::Healthy),
        &pki,
    )
    .await
    .unwrap()
    .body;
    for (index, label) in labels.iter().enumerate() {
        let href = if index < 2 {
            "/admin/settings"
        } else {
            "/admin/settings?product=matrix"
        };
        assert!(
            plaintext.contains(&format!(r#"<a href="{href}">{label}</a>"#)),
            "{label}"
        );
    }
    let tls = run_case(
        &Case::page(path).matrix(Transport::Tls, Condition::Healthy),
        &pki,
    )
    .await
    .unwrap()
    .body;
    for label in labels {
        assert!(!tls.contains(label), "{label}");
    }
}

#[tokio::test]
async fn s17_attention_links_matrix_reports_and_bounds_the_overview() {
    use serde_json::json;
    let pki = RunPki::generate();
    let path = "/admin/attention";
    let rendered = run_case(
        &Case::page(path).matrix(Transport::Tls, Condition::Healthy),
        &pki,
    )
    .await
    .unwrap();
    let stub = rendered.matrix.as_ref().unwrap();
    stub.set(
        "GET",
        "/v1/reports/queues",
        Reply::Json(
            200,
            json!({"queues": [
                {"queue":"sync","state":"queued","count":2,"oldest_age_seconds":901},
                {"queue":"reconcile","state":"queued","count":1,"oldest_age_seconds":900}
            ]}),
        ),
    );
    stub.set(
        "GET",
        "/v1/reports/drift",
        Reply::Json(
            200,
            json!({"assets": [
                {"asset_ref":"same@1","kind":"QueryDocument","applied_at":MATRIX_TIME},
                {"asset_ref":"same@1","kind":"DocumentSource","applied_at":MATRIX_TIME},
                {"asset_ref":"unknown@1","applied_at":MATRIX_TIME}
            ]}),
        ),
    );
    for state in ["failed", "refused"] {
        let now = chrono::Utc::now();
        let job = |id, updated_at: chrono::DateTime<chrono::Utc>| {
            json!({
                "id":id,"queue":"sync","kind":"sync","target":"test","entity":"",
                "state":state,"attempts":1,"created_at":MATRIX_TIME,"scheduled_at":MATRIX_TIME,
                "updated_at":updated_at.format("%Y-%m-%d %H:%M:%S%.f+00").to_string(),
                "age_seconds":1
            })
        };
        stub.set_query(
            "GET",
            "/v1/jobs",
            &format!("state={state}&limit=200"),
            Reply::Json(
                200,
                json!({"jobs": [
                    job("recent", now - chrono::Duration::hours(1)),
                    job("clock-skew", now + chrono::Duration::seconds(30)),
                    job("old", now - chrono::Duration::hours(25))
                ]}),
            ),
        );
    }
    let (_, body) = fetch(&rendered.state, path, Role::Mgmt).await;
    for (href, label) in [
        (
            "/admin/matrix/jobs?state=queued",
            "Matrix queues with a queued job older than 15 minutes",
        ),
        (
            "/admin/matrix/jobs?state=failed",
            "Matrix jobs failed in the last 24 hours",
        ),
        (
            "/admin/matrix/jobs?state=refused",
            "Matrix jobs refused in the last 24 hours",
        ),
        (
            "/admin/matrix/document-sources",
            "Unacknowledged Matrix document denials",
        ),
        (
            "/admin/matrix/registry/query-documents/same%401",
            "Matrix QueryDocument same@1 drifted from git",
        ),
        (
            "/admin/matrix/registry/document-sources/same%401",
            "Matrix DocumentSource same@1 drifted from git",
        ),
        (
            "/admin/matrix/registry",
            "Matrix asset unknown@1 drifted from git. Matrix did not report the kind",
        ),
    ] {
        let count = if href.ends_with("state=failed") || href.ends_with("state=refused") {
            2
        } else {
            1
        };
        assert!(
            body.contains(&format!(r#">{count}</span> <a href="{href}">{label}</a>"#)),
            "{label}"
        );
    }
    let (_, overview) = fetch(&rendered.state, "/admin", Role::Mgmt).await;
    let preview = overview
        .split(r#"<section class="attention""#)
        .nth(1)
        .unwrap()
        .split("</section>")
        .next()
        .unwrap();
    assert_eq!(preview.matches("<li>").count(), 5);
    assert!(preview.contains(r#"<a href="/admin/attention">All attention items ("#));
    assert!(overview.contains("queued 3 · failed 2 · refusals 1"));
}

#[tokio::test]
async fn s17_attention_bounds_slow_matrix_and_distinguishes_unavailable_from_clear() {
    let pki = RunPki::generate();
    let start = std::time::Instant::now();
    let rendered = run_case(
        &Case::page("/admin").matrix(Transport::Tls, Condition::Hanging),
        &pki,
    )
    .await
    .unwrap();
    assert!(start.elapsed() < std::time::Duration::from_millis(2500));
    assert!(rendered
        .body
        .contains("Matrix unreachable or its circuit breaker is open"));
    let (_, body) = fetch(&rendered.state, "/admin/attention", Role::Mgmt).await;
    assert!(body.contains("The read did not finish within 2 s."));
    assert!(!body.contains(r#"class="badge good">clear"#));
}

#[tokio::test]
async fn s17_attention_uses_the_evidence_contract_major() {
    let expected = munarium_core::matrix_pin::CONTRACT_VERSION;
    let major = expected.split('.').next().unwrap().parse::<u32>().unwrap();
    let pki = RunPki::generate();
    for (contract_version, differs) in [
        (format!("{major}.99.0"), false),
        (format!("{}.0.0", major + 1), true),
    ] {
        let stub = stubs::matrix(&pki, Transport::Tls, Condition::Healthy).await;
        let mut config = crate::providers_api::usage_tests::test_config(None, auth(), false);
        let _service_file = super::matrix::configure(&mut config, &pki, &stub).unwrap();
        super::matrix::replies(&stub, Condition::Healthy, false, true, None);
        let mut version: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../tests/fixtures/matrix-management/version.json"
        ))
        .unwrap();
        version["contract_version"] = serde_json::json!(contract_version);
        version["server_configured"] = serde_json::json!(true);
        version["server_compatibility"] = serde_json::json!("exact");
        stub.set("GET", "/version", Reply::Json(200, version));
        let state = AppState::new(config).await.unwrap();
        let (_, body) = fetch(&state, "/admin/attention", Role::Mgmt).await;
        assert_eq!(
            body.contains("Matrix contract major version differs. Server refuses Matrix evidence."),
            differs
        );
        assert!(!body.contains("Matrix version or contract mismatch"));
    }
}

#[tokio::test]
async fn s17_attention_matrix_version_transport_and_tenant_failures() {
    use serde_json::json;
    let pki = RunPki::generate();
    let path = "/admin/attention";
    let old = run_case(
        &Case::page(path).matrix(Transport::Tls, Condition::OldVersion),
        &pki,
    )
    .await
    .unwrap()
    .body;
    assert!(old.contains(r#"<a href="/admin/matrix">Matrix version or contract mismatch</a>"#));
    for transport in [
        Transport::UntrustedCertificate,
        Transport::NameMismatch,
        Transport::Expired,
    ] {
        let page = run_case(
            &Case::page(path).matrix(transport, Condition::Healthy),
            &pki,
        )
        .await
        .unwrap();
        let reason = transport.reason(true).unwrap();
        assert!(page
            .body
            .contains(&format!("Matrix TLS handshake failed ({reason})")));
        assert!(
            page.matrix.unwrap().seen().is_empty(),
            "HTTP crossed a failed handshake"
        );
    }

    let rendered = run_case(
        &Case::page(path).matrix(Transport::Tls, Condition::Healthy),
        &pki,
    )
    .await
    .unwrap();
    let stub = rendered.matrix.as_ref().unwrap();
    for (reply, expected) in [
        (
            Reply::Json(
                400,
                json!({
                    "type":"https://munarium.ioka.io/problems/matrix/operator-auth-not-configured",
                    "detail":"Matrix does not verify operator tokens",
                    "refusal": {
                        "class":"invalid",
                        "code":"operator_auth_not_configured",
                        "message":"Matrix does not verify operator tokens",
                    },
                }),
            ),
            "Matrix operator authentication is not configured",
        ),
        (
            Reply::Json(
                200,
                json!({
                    "tenant": TENANT, "roles": ["ro"], "operator": false,
                    "actor": "fixture", "via": "server-console-shared", "auth_disabled": false,
                }),
            ),
            "Matrix credential does not grant the mgmt role",
        ),
    ] {
        stub.set("GET", "/v1/whoami", reply);
        let (_, body) = fetch(&rendered.state, path, Role::Mgmt).await;
        assert!(body.contains(&format!(r#"<a href="/admin/operators">{expected}</a>"#)));
    }
    let before = stub.seen().len();
    stub.set(
        "GET",
        "/v1/whoami",
        Reply::Json(
            200,
            json!({
                "tenant": "foreign-tenant", "roles": ["mgmt"], "operator": false,
                "actor": "foreign-actor", "via": "server-console-shared", "auth_disabled": false
            }),
        ),
    );
    let (_, body) = fetch(&rendered.state, path, Role::Mgmt).await;
    assert!(body.contains(
        r#"<a href="/admin/operators">Operator mapping differs between Server and Matrix</a>"#
    ));
    assert!(!body.contains("foreign-tenant") && !body.contains("foreign-actor"));
    assert!(stub.seen()[before..]
        .iter()
        .all(|request| request.path == "/v1/whoami"));
}

#[tokio::test]
#[ignore = "requires isolated PostgreSQL via MUNARIUM_TEST_DATABASE_URL"]
async fn s17_attention_postgres_reads_only_the_signed_in_tenant() {
    use serde_json::json;
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("test database URL");
    let tenant = format!("s17-{}", uuid::Uuid::new_v4());
    let foreign = format!("{tenant}-foreign");
    let pki = RunPki::generate();
    let tls = stubs::inference(&pki, Transport::Tls, Condition::Healthy).await;
    let refusal = stubs::inference(&pki, Transport::Tls, Condition::Refusing).await;
    let bad_tls = stubs::inference(&pki, Transport::NameMismatch, Condition::Healthy).await;
    let plaintext = stubs::inference(&pki, Transport::Plaintext, Condition::Healthy).await;
    let not_offered = stubs::inference(&pki, Transport::Tls, Condition::OldVersion).await;
    let private = stubs::inference(&pki, Transport::Tls, Condition::Healthy).await;
    for stub in [&tls, &plaintext] {
        stub.set(
            "GET",
            "/readyz",
            Reply::Json(200, stubs::ready_report("stub-version")),
        );
    }
    refusal.set(
        "GET",
        "/readyz",
        Reply::Json(401, json!({"code": "service_auth_required"})),
    );
    tls.set("GET", "/v1/models", Reply::Json(200, json!({
        "data":[{"id":"stub-embed","stage":"embedding","retrieval_model":true,"dimensions":384}]
    })));
    not_offered.set("GET", "/v1/models", Reply::Json(200, json!({
        "data":[{"id":"stub-embed","stage":"embedding","retrieval_model":true,"dimensions":768}]
    })));
    let mut config = crate::providers_api::usage_tests::test_config(
        Some(url),
        AuthMode::Static(vec![(
            MGMT_TOKEN.into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]),
        false,
    );
    config.outbound = munarium_providers::outbound::OutboundPolicy::default()
        .with_bundle_pem(pki.ca_pem().as_bytes())
        .unwrap();
    config.token_revocation_check = false;
    let strict = AppState::new(config.clone()).await.unwrap();
    let pool = strict.pg_pool().unwrap();
    for (owner, name, stub) in [
        (&tenant, "tested-model", &tls),
        (&tenant, "no-readiness-route", &not_offered),
        (&tenant, "refused-credential", &refusal),
        (&tenant, "wrong-certificate", &bad_tls),
        (&tenant, "stored-plaintext", &plaintext),
        (&foreign, "private-endpoint", &private),
    ] {
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{name: {name}}}\nspec:\n  provider: openai-compatible\n  endpoint: {}\n  models:\n    embed: [stub-embed]\n  inference: {{embedDimensions: 768, allowTestBackend: true}}\n  budgets: {{dailyTotalTokens: 5000}}\n",
            stub.url()
        );
        sqlx::query("INSERT INTO provider_configs (tenant_id, name, yaml) VALUES ($1,$2,$3)")
            .bind(owner)
            .bind(name)
            .bind(yaml)
            .execute(pool)
            .await
            .unwrap();
    }
    for query in [
        "INSERT INTO collections (tenant_id,id,name,shape_ref) VALUES ($1,'col-s17','Fixture','example@1')",
        "INSERT INTO collection_inference_bindings (tenant_id,collection_id,revision,state,provider_config,embedding,timeout_ms,updated_by)
         VALUES ($1,'col-s17',1,'enrolled','tested-model','{\"model\":\"stub-embed\"}',1000,'s17')",
        "INSERT INTO inference_stage_events (tenant_id,event_id,collection_id,stage,policy,policy_revision,outcome,state,reason,caller,recorded_at)
         VALUES ($1,'fallback-1','col-s17','embedding','prefer',1,'fallback','not_ready','probe_failed','s17',now() + interval '30 seconds')",
        "INSERT INTO inference_attempts (tenant_id,attempt_id,purpose,stage,provider_config,model,caller,estimate_units,outcome,started_at)
         VALUES ($1,'attempt-1','serving','embedding','tested-model','stub-embed','s17',1,'failed',now() + interval '30 seconds')",
        "INSERT INTO interactions (tenant_id,id,uid,plane,method,status)
         VALUES ($1,'s17-ok','s17-user','rest','GET /fixture-ok',200), ($1,'s17-err','s17-user','rest','GET /fixture-failure',500)",
    ] {
        sqlx::query(query).bind(&tenant).execute(pool).await.unwrap();
    }
    let (status, body) = fetch(&strict, "/admin/attention", Role::Mgmt).await;
    assert_eq!(status, 200);
    for (href, label) in [
        (
            "/admin/tokens",
            "Token revocations are recorded but enforcement is disabled",
        ),
        (
            "/admin/collections",
            "Collections with no active index version",
        ),
        (
            "/admin/inference/tested-model",
            "Inference model or dimension mismatch: tested-model",
        ),
        (
            "/admin/inference/tested-model",
            "Enrolled collections with a missing or invalid inference probe: tested-model",
        ),
        (
            "/admin/inference/refused-credential",
            "Inference endpoint refused: refused-credential",
        ),
        (
            "/admin/inference/wrong-certificate",
            "Inference TLS handshake failed (tls_name_mismatch): wrong-certificate",
        ),
        (
            "/admin/inference/stored-plaintext",
            "Stored inference endpoint refused because it uses plain HTTP: stored-plaintext",
        ),
        ("/admin/inference", "Inference fallbacks in the last hour"),
    ] {
        assert!(
            body.contains(&format!(r#"<a href="{href}">{label}</a>"#)),
            "{label}"
        );
    }
    assert!(!body.contains("private-endpoint"));
    assert!(!body.contains("no-readiness-route"));
    let (_, endpoint) = fetch(&strict, "/admin/inference/no-readiness-route", Role::Mgmt).await;
    assert!(endpoint.contains("not offered"));
    assert!(private.seen().is_empty() && plaintext.seen().is_empty() && bad_tls.seen().is_empty());
    let (_, body) = fetch(&strict, "/admin", Role::Mgmt).await;
    assert!(body.contains("attempts 1 · failures 1"));
    assert!(body.contains(r#"href="/admin/audit?errors=1""#));
    let (_, body) = fetch(&strict, "/admin/audit?errors=1", Role::Mgmt).await;
    assert!(body.contains("GET /fixture-failure") && !body.contains("GET /fixture-ok"));

    config.outbound = munarium_providers::outbound::OutboundPolicy::plaintext_allowed()
        .with_bundle_pem(pki.ca_pem().as_bytes())
        .unwrap();
    let optional = AppState::new(config).await.unwrap();
    let (_, body) = fetch(&optional, "/admin/attention", Role::Mgmt).await;
    assert!(body.contains(r#"<a href="/admin/inference/stored-plaintext">Plain HTTP inference endpoint: stored-plaintext</a>"#));
    assert!(body.contains("Targets in use: inference endpoint stored-plaintext"));
    assert!(!plaintext.seen().is_empty());
}
