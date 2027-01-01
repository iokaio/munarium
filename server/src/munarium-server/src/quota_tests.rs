// SPDX-License-Identifier: Apache-2.0
use crate::{
    config::{AuthMode, StaticRole},
    providers_api::usage_tests::test_state_with_auth,
    state::AppState,
};
use axum::{
    body::{to_bytes, Body},
    http::{HeaderMap, Request, StatusCode},
};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

// Startup checks all tenants. Keep every policy write off the shared CI
// database, even while another test starts a server or this test unwinds.
// Bind the returned guard for the whole test, including any replica restarts.
pub(crate) async fn isolated_database() -> Option<(impl Drop, String)> {
    let (db, config) = crate::datastore_jobs::drain_tests::isolated_postgres().await?;
    Some((db, config.database_url.expect("PostgreSQL fixture")))
}

pub(crate) async fn request(
    router: &axum::Router,
    method: &str,
    path: &str,
    key: &str,
    body: Value,
) -> (StatusCode, HeaderMap, Value) {
    let req = Request::builder()
        .method(method)
        .uri(path)
        .header("authorization", format!("Bearer {key}"))
        .header("x-munarium-uid", "operator")
        .header("content-type", "application/json")
        .body(if body.is_null() {
            Body::empty()
        } else {
            Body::from(body.to_string())
        })
        .unwrap();
    let response = router.clone().oneshot(req).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1_000_000).await.unwrap();
    (
        parts.status,
        parts.headers,
        serde_json::from_slice(&bytes).unwrap_or_default(),
    )
}

#[tokio::test]
async fn minute_quota_refuses_the_request_above_the_value() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = format!("quota-{}", uuid::Uuid::new_v4());
    let auth = AuthMode::Static(vec![
        ("operator".into(), tenant.clone(), StaticRole::Mgmt),
        ("manager".into(), tenant.clone(), StaticRole::Mgmt),
        ("reader".into(), tenant.clone(), StaticRole::Ro),
        ("other".into(), format!("other-{tenant}"), StaticRole::Ro),
    ]);
    let state = test_state_with_auth(Some(url), auth).await;
    state
        .quotas
        .configure(&state.config.auth, &crate::state::request_hash(b"operator"))
        .unwrap();
    state.fleet.set_environment(&tenant);
    crate::replica_fleet::beat(&state).await.unwrap();
    let router = crate::rest::router(state.clone());
    fresh_window(&state, 4).await;
    let set = |n| json!({"quota":"requests_per_minute","value":n,"revision":0});
    let (status, _, reply) = request(&router, "PUT", "/v1/quotas", "operator", set(2)).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    for _ in 0..2 {
        let (code, _, report) = request(&router, "GET", "/v1/limits", "reader", Value::Null).await;
        assert_eq!(code, 200);
        let row = report["limits"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["name"] == "quota.requests_per_minute")
            .expect("the limits report includes quotas");
        assert_eq!(row["value"], 2);
        assert_eq!(row["used"], 2);
    }
    let (status, headers, problem) =
        request(&router, "GET", "/v1/limits", "reader", Value::Null).await;
    assert_eq!(status, 429);
    assert_eq!(problem["quota"], "requests_per_minute");
    assert_eq!(
        problem["type"],
        "https://munarium.ioka.io/problems/quota-exceeded"
    );
    let seconds = headers["retry-after"]
        .to_str()
        .unwrap()
        .parse::<u64>()
        .unwrap();
    assert!((1..=60).contains(&seconds));
    assert_eq!(
        request(&router, "PUT", "/v1/quotas", "manager", set(3))
            .await
            .0,
        403
    );
    assert_eq!(
        request(&router, "GET", "/v1/limits", "other", Value::Null)
            .await
            .0,
        200
    );
}

async fn fixture(replicas: usize) -> Option<(impl Drop, String, Vec<Arc<AppState>>)> {
    fixture_with(replicas, None).await
}

async fn fixture_with(
    replicas: usize,
    connections: Option<u32>,
) -> Option<(impl Drop, String, Vec<Arc<AppState>>)> {
    let (db, url) = isolated_database().await?;
    let tenant = format!("quota-{}", uuid::Uuid::new_v4());
    let mut states = Vec::new();
    for _ in 0..replicas {
        let auth = AuthMode::Static(vec![
            ("writer".into(), tenant.clone(), StaticRole::Rw),
            ("operator".into(), tenant.clone(), StaticRole::Mgmt),
            ("manager".into(), tenant.clone(), StaticRole::Mgmt),
        ]);
        let mut config =
            crate::providers_api::usage_tests::test_config(Some(url.clone()), auth, false);
        config.replica_count = replicas as _;
        config.db_max_conns = connections.unwrap_or(config.db_max_conns);
        config.source_store = crate::config::SourceStoreConfig::Pg;
        let state = AppState::new(config).await.unwrap();
        state
            .quotas
            .configure(&state.config.auth, &crate::state::request_hash(b"operator"))
            .unwrap();
        state.fleet.set_environment(&tenant);
        crate::replica_fleet::beat(&state).await.unwrap();
        states.push(state);
    }
    Some((db, tenant, states))
}

pub(crate) async fn fresh_window(state: &AppState, needed: i64) {
    let remaining: i64 =
        sqlx::query_scalar("SELECT 60-floor(extract(epoch FROM statement_timestamp()))::bigint%60")
            .fetch_one(state.pg_pool().unwrap())
            .await
            .unwrap();
    if remaining <= needed {
        tokio::time::sleep(std::time::Duration::from_secs((remaining + 1) as _)).await;
    }
}

pub(crate) fn minute(value: i64, revision: i64) -> Value {
    json!({"quota":"requests_per_minute","value":value,"revision":revision})
}

#[tokio::test]
async fn quotas_never_overissue_between_replicas() {
    for replicas in [1, 2, 3] {
        let Some((_db, tenant, states)) = fixture(replicas).await else {
            return;
        };
        let router = crate::rest::router(states[0].clone());
        fresh_window(&states[0], 10).await;
        let (code, _, reply) =
            request(&router, "PUT", "/v1/quotas", "operator", minute(240, 0)).await;
        assert_eq!(code, 200, "{reply}");
        let mut jobs = tokio::task::JoinSet::new();
        let start = std::time::Instant::now();
        for state in &states {
            let state = state.clone();
            let tenant = tenant.clone();
            jobs.spawn(async move {
                let mut count = 0;
                for _ in 0..(240 / replicas + 16) {
                    match state.quotas.charge(&state, &tenant, "").await {
                        Ok(()) => count += 1,
                        Err(e) => {
                            use axum::response::IntoResponse;
                            assert_eq!(e.into_response().status(), 429);
                        }
                    }
                }
                count
            });
        }
        let mut admitted = 0;
        while let Some(result) = jobs.join_next().await {
            admitted += result.unwrap()
        }
        let elapsed = start.elapsed();
        let (issued,grants):(i64,i64)=sqlx::query_as("SELECT issued,grants FROM quota_policies WHERE tenant_id=$1 AND application_id='' AND quota='requests_per_minute'")
            .bind(&tenant).fetch_one(states[0].pg_pool().unwrap()).await.unwrap();
        eprintln!("replicas={replicas}, admitted={admitted}, issued={issued}, grant updates={grants}, elapsed={elapsed:?}");
        assert_eq!((issued, grants), (240, 30));
        assert_eq!(admitted, 240);
    }
}

/// Requests with units left do not wait for each other's database read, and
/// the limit stays exact when many arrive together.
#[tokio::test]
async fn quota_reads_of_one_tenant_run_side_by_side() {
    use std::time::{Duration, Instant};
    let Some((_db, tenant, states)) = fixture_with(1, Some(16)).await else {
        return;
    };
    let state = &states[0];
    let pool = state.pg_pool().unwrap();
    let router = crate::rest::router(state.clone());
    fresh_window(state, 20).await;
    assert_eq!(
        request(&router, "PUT", "/v1/quotas", "operator", minute(128, 0))
            .await
            .0,
        200
    );
    let charge = |n: usize| {
        let mut jobs = tokio::task::JoinSet::new();
        for _ in 0..n {
            let (state, tenant) = (state.clone(), tenant.clone());
            jobs.spawn(async move { state.quotas.charge(&state, &tenant, "").await.is_ok() });
        }
        async { jobs.join_all().await.into_iter().filter(|ok| *ok).count() }
    };
    // The first request draws a block of eight.
    assert_eq!(charge(1).await, 1);
    // Every read of the policies now takes half a second.
    let pause = Duration::from_millis(500);
    for statement in [
        "ALTER TABLE quota_policies RENAME TO quota_policies_kept",
        "CREATE VIEW quota_policies AS
         SELECT p.* FROM quota_policies_kept p CROSS JOIN pg_sleep(0.5)",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
    // Connections are ready, so that only the reads count.
    let n = 7;
    let mut ready = Vec::new();
    for _ in 0..n {
        ready.push(pool.acquire().await.unwrap());
    }
    drop(ready);
    let start = Instant::now();
    assert_eq!(charge(n).await, n);
    let elapsed = start.elapsed();
    assert!(elapsed >= pause, "{elapsed:?}");
    assert!(elapsed < 2 * pause, "one after the other: {elapsed:?}");

    for statement in [
        "DROP VIEW quota_policies",
        "ALTER TABLE quota_policies_kept RENAME TO quota_policies",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
    assert_eq!(charge(200).await, 128 - 1 - n);
    let issued: i64 = sqlx::query_scalar(
        "SELECT issued FROM quota_policies WHERE tenant_id=$1 AND application_id=''",
    )
    .bind(&tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(issued, 128);
}

/// A limit that is used up stays so until the next minute or the next change.
#[tokio::test]
async fn quota_refusals_of_one_minute_send_one_refill() {
    let Some((_db, tenant, states)) = fixture_with(1, Some(8)).await else {
        return;
    };
    let state = &states[0];
    let pool = state.pg_pool().unwrap();
    let router = crate::rest::router(state.clone());
    sqlx::raw_sql(
        "CREATE SEQUENCE refills;
         ALTER FUNCTION quota_draw RENAME TO quota_draw_kept;
         CREATE FUNCTION quota_draw(text,text,bigint,bigint,bigint,bigint,bigint,bigint)
         RETURNS TABLE (application_id text, revision bigint, ceiling bigint,
             minute bigint, seconds bigint, granted bigint, refused boolean)
         LANGUAGE sql VOLATILE AS
         $$SELECT nextval('refills'); SELECT * FROM quota_draw_kept($1,$2,$3,$4,$5,$6,$7,$8)$$",
    )
    .execute(pool)
    .await
    .unwrap();
    fresh_window(state, 10).await;
    let set = request(&router, "PUT", "/v1/quotas", "operator", minute(4, 0)).await;
    assert_eq!(set.0, 200);
    let charge = |n: usize| {
        let mut jobs = tokio::task::JoinSet::new();
        for _ in 0..n {
            let (state, tenant) = (state.clone(), tenant.clone());
            jobs.spawn(async move { state.quotas.charge(&state, &tenant, "").await });
        }
        jobs.join_all()
    };
    let admitted = charge(30).await.iter().filter(|r| r.is_ok()).count();
    assert_eq!(admitted, 4);
    for refused in charge(30).await {
        let Err(crate::quotas::Refusal::Limit(crate::quotas::MINUTE, wait)) = refused else {
            panic!("the limit is used up");
        };
        assert!((1..=60).contains(&wait));
    }
    let refills: i64 = sqlx::query_scalar("SELECT last_value FROM refills")
        .fetch_one(pool)
        .await
        .unwrap();
    // Two blocks of two, and one refusal for the other 56 requests.
    assert_eq!(refills, 3);

    let set = request(&router, "PUT", "/v1/quotas", "operator", minute(6, 1)).await;
    assert_eq!(set.0, 200);
    let admitted = charge(30).await.iter().filter(|r| r.is_ok()).count();
    assert_eq!(admitted, 2);
}

/// The check of an application token names the application, so the quota
/// reads the token once. Nothing of it is kept for the next request.
#[tokio::test]
async fn quota_of_an_application_request_reads_its_token_once() {
    use std::sync::atomic::Ordering::SeqCst;
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let (url, commands) = crate::request_decisions_tests::counted(&url).await;
    let tenant = format!("app-reads-{}", uuid::Uuid::new_v4());
    let (state, token) = crate::application_tests::query_application_at(&tenant, Some(url)).await;
    state
        .quotas
        .configure(&state.config.auth, &crate::state::request_hash(b"admin"))
        .unwrap();
    state.fleet.set_environment(&tenant);
    crate::replica_fleet::beat(&state).await.unwrap();
    let router = crate::rest::router(state.clone());
    let set = request(&router, "PUT", "/v1/quotas", "admin", minute(1000, 0)).await;
    assert_eq!(set.0, 200);
    let mut headers = HeaderMap::new();
    headers.insert("authorization", format!("Bearer {token}").parse().unwrap());
    let mut fewest = usize::MAX;
    for _ in 0..12 {
        let before = commands.load(SeqCst);
        crate::quotas::principal(&state, &headers).await.unwrap();
        fewest = fewest.min(commands.load(SeqCst) - before);
    }
    // The token with its application and grant, and the policies.
    assert_eq!(fewest, 2);

    sqlx::query("UPDATE access_tokens SET revoked_at=now() WHERE tenant_id=$1")
        .bind(&tenant)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
    assert!(crate::quotas::principal(&state, &headers).await.is_err());
}

#[tokio::test]
async fn quota_changes_preserve_issued_grants_and_require_current_authority() {
    let Some((_db, tenant, states)) = fixture(1).await else {
        return;
    };
    let state = &states[0];
    let router = crate::rest::router(state.clone());
    let pool = state.pg_pool().unwrap();
    fresh_window(state, 4).await;
    let set = |body| request(&router, "PUT", "/v1/quotas", "operator", body);
    let (code, _, reply) = set(minute(0, 0)).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(
        request(&router, "GET", "/v1/quotas", "operator", Value::Null)
            .await
            .0,
        429
    );
    assert_eq!(
        request(&router, "GET", "/healthz", "operator", Value::Null)
            .await
            .0,
        200
    );
    assert!(!set(minute(99, 0)).await.0.is_success());
    assert_eq!(set(minute(2, 1)).await.0, 200);
    assert_eq!(
        request(&router, "GET", "/v1/quotas", "operator", Value::Null)
            .await
            .2["used"],
        2
    );
    let clear = json!({"quota":"requests_per_minute","clear":true,"revision":2});
    assert_eq!(set(clear).await.0, 200);
    assert_eq!(
        request(&router, "GET", "/v1/quotas", "manager", Value::Null)
            .await
            .0,
        200
    );
    assert_eq!(set(minute(2, 3)).await.0, 200);
    assert_eq!(
        request(&router, "GET", "/v1/quotas", "manager", Value::Null)
            .await
            .0,
        429
    );
    let changes:Vec<(String,i64,Option<i64>,Option<i64>)>=sqlx::query_as("SELECT actor,revision,previous_ceiling,ceiling FROM quota_changes WHERE tenant_id=$1 ORDER BY revision")
        .bind(&tenant).fetch_all(pool).await.unwrap();
    assert_eq!(changes.len(), 4);
    assert_eq!(changes[1], ("operator".into(), 2, Some(0), Some(2)));
    // As if the next minute had begun. The revision ends the refusal that the
    // Server remembers for the present one.
    sqlx::query(
        "UPDATE quota_policies SET window_id=window_id-1,revision=revision+1 WHERE tenant_id=$1",
    )
    .bind(&tenant)
    .execute(pool)
    .await
    .unwrap();
    state.quotas.charge(state, &tenant, "").await.unwrap();
    pool.close().await;
    let e = state.quotas.charge(state, &tenant, "").await.unwrap_err();
    use axum::response::IntoResponse;
    assert!(e.into_response().status().is_server_error());
}

// Compare the published inventory to the routes registered by Axum, the
// complete descriptor set (including the bridge) and the MCP tool catalog.
#[tokio::test]
async fn every_registered_operation_has_one_quota_decision() {
    use std::collections::BTreeMap;
    let mut inventory = BTreeMap::new();
    let owned = |(a, b, c): (&str, &str, &str)| (a.to_owned(), b.to_owned(), c.to_owned());
    for line in include_str!("../../../docs/ops/quota-routes.tsv")
        .lines()
        .skip(1)
    {
        let fields = line.split('\t').collect::<Vec<_>>();
        assert_eq!(fields.len(), 5, "{line}");
        let key = (fields[0], fields[1], fields[2]);
        assert!(!fields[4].is_empty());
        assert!(
            inventory.insert(owned(key), fields[3]).is_none(),
            "duplicate {key:?}"
        );
    }
    let state = test_state_with_auth(None, AuthMode::Disabled).await;
    let routes = crate::rest::native_routes();
    let router: axum::Router = routes.router.with_state(state.clone());
    for path in routes.paths {
        let uri = path
            .split('/')
            .map(|part| if part.starts_with('{') { "x" } else { part })
            .collect::<Vec<_>>()
            .join("/");
        let req = Request::builder()
            .uri(uri)
            .method("OPTIONS")
            .body(Body::empty())
            .unwrap();
        let response = router.clone().oneshot(req).await.unwrap();
        let allow = response.headers()["allow"].to_str().unwrap();
        for method in allow.split(',').map(str::trim).filter(|m| *m != "HEAD") {
            let key = ("REST", method, path);
            let charge = inventory
                .remove(&owned(key))
                .unwrap_or_else(|| panic!("missing {key:?}"));
            assert_eq!(
                charge.starts_with("minute"),
                crate::quotas::counted(method, path)
                    || matches!(path, "/v1/application-tokens" | "/v1/application-grants"),
                "{key:?}"
            );
            assert_eq!(
                charge.ends_with("+bytes"),
                crate::quotas::bytes::route(method, path),
                "{key:?}"
            );
        }
    }
    for path in crate::admission_tests::served_rpcs() {
        let method = path.rsplit('/').next().unwrap();
        if let Some((verb, template)) = crate::grpc_api::route(&path) {
            let name = format!("{verb} {template}");
            let key = ("bridge", method, name.as_str());
            let charge = inventory
                .remove(&owned(key))
                .unwrap_or_else(|| panic!("missing {key:?}"));
            assert_eq!(
                charge.starts_with("minute"),
                crate::quotas::counted(verb, template)
                    || matches!(
                        template,
                        "/v1/application-tokens" | "/v1/application-grants"
                    ),
                "{key:?}"
            );
            assert_eq!(
                charge.ends_with("+bytes"),
                crate::quotas::bytes::route(verb, template),
                "{key:?}"
            );
        } else {
            let key = ("typed", method, path.as_str());
            assert_eq!(
                inventory[&owned(key)].ends_with("+bytes"),
                matches!(method, "PutSource" | "IngestFiles"),
                "{key:?}"
            );
            let charge = inventory
                .remove(&owned(key))
                .unwrap_or_else(|| panic!("missing {key:?}"));
            assert_eq!(
                charge.starts_with("minute"),
                !matches!(
                    method,
                    "ProviderHealth" | "CreateTenant" | "ListTenants" | "Usage"
                ),
                "{key:?}"
            );
        }
    }
    #[cfg(not(feature = "code-mode"))]
    {
        assert!(crate::mcp_tools::find("compute_evidence").is_none());
        assert_eq!(
            inventory.remove(&owned(("MCP tool", "compute_evidence", "tools/call"))),
            Some("included")
        );
    }
    for tool in crate::mcp_tools::CATALOG {
        assert_eq!(
            inventory.remove(&owned(("MCP tool", tool.name, "tools/call"))),
            Some("included"),
            "{}",
            tool.name
        );
    }
    for path in ["/mcp", "/mcp/{set}"] {
        for method in [
            "initialize",
            "notifications/initialized",
            "notifications/*",
            "ping",
            "server/discover",
            "tools/list",
            "tools/call",
            "(other)",
        ] {
            assert_eq!(
                inventory.remove(&owned(("MCP", &format!("POST {method}"), path))),
                Some("minute")
            );
        }
    }
    // Axum exposes methods through Allow but has no public enumeration
    // API. Count the route declarations too, so a new path cannot go missing.
    let console: axum::Router = crate::dashboard::routes(state.clone()).with_state(state);
    let declarations = [
        include_str!("dashboard/mod.rs"),
        include_str!("dashboard/mcp_tool_sets.rs"),
        include_str!("dashboard/attention.rs"),
        include_str!("dashboard/approvals.rs"),
        include_str!("dashboard/reviews.rs"),
        include_str!("dashboard/matrix/mod.rs"),
        include_str!("dashboard/matrix/author.rs"),
        include_str!("dashboard/inference.rs"),
        include_str!("dashboard/console_actions.rs"),
        include_str!("dashboard/operators.rs"),
        include_str!("dashboard/settings.rs"),
    ]
    .iter()
    .map(|module| {
        module
            .split_once("fn routes(")
            .unwrap()
            .1
            .split_once("\n}")
            .unwrap()
            .0
            .matches(".route(")
            .count()
    })
    .sum::<usize>();
    let paths = inventory
        .keys()
        .filter(|r| r.0 == "console")
        .map(|r| r.2.clone())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(
        paths.len(),
        declarations,
        "update quota-routes.tsv for console routes"
    );
    for path in paths {
        if matches!(path.as_str(), "/" | "/admin/oidc/callback") {
            assert_eq!(
                inventory.remove(&owned(("console", "GET", &path))),
                Some("none")
            );
            continue;
        }
        let uri = path
            .split('/')
            .map(|p| if p.starts_with('{') { "x" } else { p })
            .collect::<Vec<_>>()
            .join("/");
        let req = Request::builder()
            .uri(uri)
            .method("OPTIONS")
            .body(Body::empty())
            .unwrap();
        let reply = console.clone().oneshot(req).await.unwrap();
        let methods = reply
            .headers()
            .get("allow")
            .unwrap_or_else(|| panic!("missing console route {path}"))
            .to_str()
            .unwrap();
        for method in methods.split(',').map(str::trim).filter(|m| *m != "HEAD") {
            let expected = if matches!(
                path.as_str(),
                "/admin/login" | "/admin/logout" | "/admin/health"
            ) {
                "none"
            } else {
                "minute"
            };
            assert_eq!(
                inventory.remove(&owned(("console", method, &path))),
                Some(expected),
                "{method} {path}"
            );
        }
    }
    for path in ["/mcp", "/mcp/{set}"] {
        assert_eq!(
            inventory.remove(&owned(("MCP", "other HTTP", path))),
            Some("none")
        );
    }
    for path in ["/healthz", "/readyz", "/metrics"] {
        assert_eq!(inventory.remove(&owned(("ops", "GET", path))), Some("none"));
    }
    for (method, path) in [
        ("Check", "/grpc.health.v1.Health/Check"),
        ("Watch", "/grpc.health.v1.Health/Watch"),
        (
            "ServerReflectionInfo",
            "/grpc.reflection.v1.ServerReflection/ServerReflectionInfo",
        ),
    ] {
        assert_eq!(
            inventory.remove(&owned(("gRPC", method, path))),
            Some("none")
        );
    }
    assert!(inventory.is_empty(), "stale rows {inventory:?}");
}

#[tokio::test]
async fn quota_application_grants_follow_a_proved_key_and_issued_token() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = format!("app-quota-{}", uuid::Uuid::new_v4());
    let mut cfg = crate::application_tests::configuration(&tenant).unwrap();
    cfg.database_url = Some(url);
    let AuthMode::Static(entries) = &mut cfg.auth else {
        unreachable!()
    };
    entries.push(("manager".into(), tenant.clone(), StaticRole::Mgmt));
    let state = AppState::new(cfg).await.unwrap();
    state
        .quotas
        .configure(&state.config.auth, &crate::state::request_hash(b"admin"))
        .unwrap();
    state.fleet.set_environment(&tenant);
    crate::replica_fleet::beat(&state).await.unwrap();
    let router = crate::rest::router(state.clone());
    let mut apps = Vec::new();
    for name in ["first", "second"] {
        let mut r = crate::application_tests::registration();
        r["operation_id"] = json!(name);
        r["registration"]["name"] = json!(name);
        r["registration"]["scopes"] = json!(["query", "ingest"]);
        let (status, _, reply) = request(&router, "POST", "/v1/applications", "admin", r).await;
        assert_eq!(status, 200);
        let app = reply["application_id"].as_str().unwrap();
        let key_request = json!({"action":"issue_key","operation_id":format!("key-{name}"),"application_id":app,"expires_at":chrono::Utc::now().timestamp()+1800});
        let (status, _, reply) =
            request(&router, "POST", "/v1/applications", "admin", key_request).await;
        assert_eq!(status, 200);
        let key = reply["key"].as_str().unwrap().to_string();
        let body = json!({"operation_id":"first","tenant":tenant,"application_id":app,"scopes":["query","ingest"],
            "access_level":2,"compartments":["manuals"],"runbooks":["support"],"ttl_secs":120});
        apps.push((app.to_string(), key, body));
    }
    fresh_window(&state, 5).await;
    let (id, key, body) = &apps[0];
    let set = |who, body| request(&router, "PUT", "/v1/quotas", who, body);
    let child =
        |n| json!({"quota":"requests_per_minute","value":n,"revision":0,"application_id":id});
    assert_eq!(set("admin", minute(4, 0)).await.0, 200);
    assert_eq!(set("manager", child(5)).await.0, 403);
    assert_eq!(set("manager", child(2)).await.0, 200);
    assert_eq!(
        set(
            "manager",
            json!({"quota":"requests_per_minute","application_id":id,"revision":1,"clear":true})
        )
        .await
        .0,
        403
    );
    assert_eq!(
        set(
            "manager",
            json!({"quota":"requests_per_minute","application_id":id,"revision":1,"value":3})
        )
        .await
        .0,
        403
    );
    let exchange = |key, body| request(&router, "POST", "/v1/application-tokens", key, body);
    let wrong = format!("{key}x");
    for bad in ["key-unknown.test", &wrong] {
        assert_eq!(exchange(bad, body.clone()).await.0, 401);
    }
    assert_eq!(
        crate::quotas::usage(&state, &tenant, None, crate::quotas::MINUTE)
            .await
            .unwrap()
            .used,
        0
    );
    let (code, _, token) = exchange(key, body.clone()).await;
    assert_eq!(code, 200);
    assert!(token["token"].is_string());
    let (code, _, replay) = exchange(key, body.clone()).await;
    assert_eq!(code, 200);
    assert!(replay.get("token").is_none());
    assert_eq!(exchange(key, body.clone()).await.0, 429);
    let mut headers = HeaderMap::new();
    headers.insert(
        "authorization",
        format!("Bearer {}", token["token"].as_str().unwrap())
            .parse()
            .unwrap(),
    );
    use axum::response::IntoResponse;
    assert_eq!(
        crate::quotas::principal(&state, &headers)
            .await
            .unwrap_err()
            .into_response()
            .status(),
        429
    );
    let (_, key2, body2) = &apps[1];
    for _ in 0..2 {
        assert_eq!(exchange(key2, body2.clone()).await.0, 200);
    }
    assert_eq!(exchange(key2, body2.clone()).await.0, 429);
    assert_eq!(
        crate::quotas::usage(&state, &tenant, Some(id), crate::quotas::MINUTE)
            .await
            .unwrap()
            .used,
        2
    );
    assert_eq!(
        crate::quotas::usage(&state, &tenant, None, crate::quotas::MINUTE)
            .await
            .unwrap()
            .used,
        4
    );

    // Keep the actual application token and let the byte quota decide.
    for subject in [Some(id), None] {
        assert_eq!(set("admin",json!({"quota":"requests_per_minute","application_id":subject,"clear":true,"revision":1})).await.0,200);
    }
    let name = crate::quotas::STORED;
    let body=json!({"filename":"guide.txt","media_type":"text/plain","content_base64":"YWJjZA==","collections":[]}).to_string();
    let cap = body.len();
    assert_eq!(
        set("admin", json!({"quota":name,"revision":0,"value":cap*4}))
            .await
            .0,
        200
    );
    assert_eq!(
        set(
            "manager",
            json!({"quota":name,"application_id":id,"revision":0,"value":cap})
        )
        .await
        .0,
        200
    );
    for expected in [200, 429] {
        let req = Request::post("/v1/ingest")
            .header("authorization", headers["authorization"].clone())
            .header("x-munarium-uid", id)
            .header("content-type", "application/json")
            .header("content-length", cap)
            .body(Body::from(body.clone()))
            .unwrap();
        let reply = router.clone().oneshot(req).await.unwrap();
        assert_eq!(reply.status(), expected);
    }
    for subject in [None, Some(id.as_str())] {
        assert_eq!(
            crate::quotas::usage(&state, &tenant, subject, name)
                .await
                .unwrap()
                .used,
            4
        );
    }
}

#[tokio::test]
async fn quota_bridge_counts_the_outer_call_only_and_typed_rpc_returns_retry_info() {
    use http_body_util::BodyExt;
    use munarium_proto::mmp::v1 as pb;
    use prost::Message;
    use tower::Layer;
    let Some((_db, _, states)) = fixture(1).await else {
        return;
    };
    let state = &states[0];
    let router = crate::rest::router(state.clone());
    fresh_window(state, 4).await;
    assert_eq!(
        request(&router, "PUT", "/v1/quotas", "operator", minute(1, 0))
            .await
            .0,
        200
    );
    let layer = crate::middleware::GrpcCaptureLayer {
        state: state.clone(),
    };
    let service = pb::server_api_service_server::ServerApiServiceServer::new(
        crate::grpc_api::ServerApiSvc::new(state.clone()),
    );
    let call = |path: &'static str| {
        Request::post(path)
            .header("authorization", "Bearer operator")
            .header("munarium-uid", "quota-bridge")
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(tonic::body::BoxBody::new(
                http_body_util::Full::new(bytes::Bytes::from_static(&[0; 5]))
                    .map_err(|never| match never {}),
            ))
            .unwrap()
    };
    let reply = layer
        .layer(service.clone())
        .oneshot(call("/mmp.v1.ServerApiService/GetLimits"))
        .await
        .unwrap();
    assert!(
        reply.headers().get("grpc-status").is_none(),
        "{:?}",
        reply.headers()
    );
    let data = reply.into_body().collect().await.unwrap().to_bytes();
    let result = pb::ServerApiResponse::decode(&data[5..]).unwrap();
    assert_eq!(result.status, 200);
    for path in [
        "/mmp.v1.ServerApiService/GetLimits",
        "/mmp.v1.QueryService/GetHead",
    ] {
        let reply = layer
            .layer(service.clone())
            .oneshot(call(path))
            .await
            .unwrap();
        let status =
            tonic::Status::from_header_map(reply.headers()).expect("pre-body quota refusal");
        assert_eq!(status.code(), tonic::Code::ResourceExhausted);
        use tonic_types::StatusExt;
        let details = status.get_error_details();
        let info = details.error_info().unwrap();
        assert_eq!(info.reason, "quota-exceeded");
        assert_eq!(info.metadata["quota"], "requests_per_minute");
        assert!(details.retry_info().is_some());
    }
}

#[tokio::test]
async fn quota_activation_requires_all_replicas_and_a_new_process_cannot_ignore_active_values() {
    let Some((_db, tenant, states)) = fixture(2).await else {
        return;
    };
    let state = &states[0];
    let pool = state.pg_pool().unwrap();
    let router = crate::rest::router(state.clone());
    sqlx::query("UPDATE server_replica_heartbeats SET capabilities=ARRAY[]::text[] WHERE environment_id=$1 AND replica_id=$2")
        .bind(&tenant).bind(&states[1].fleet.replica_id).execute(pool).await.unwrap();
    let set = || request(&router, "PUT", "/v1/quotas", "operator", minute(1, 0));
    assert!(!set().await.0.is_success());
    crate::replica_fleet::beat(&states[1]).await.unwrap();
    assert_eq!(set().await.0, 200);
    let restarted =
        test_state_with_auth(state.config.database_url.clone(), state.config.auth.clone()).await;
    assert!(crate::quotas::initialize(&restarted, "").await.is_err());

    // A different server can still start on the shared CI database while
    // this test's policy is active, even before the fixture is dropped.
    let shared = test_state_with_auth(
        Some(std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap()),
        state.config.auth.clone(),
    )
    .await;
    crate::quotas::initialize(&shared, "").await.unwrap();
}

#[tokio::test]
async fn quota_latency_and_policy_read_on_a_quiet_tenant() {
    let Some((_db, tenant, states)) = fixture(1).await else {
        return;
    };
    let state = &states[0];
    let unconfigured =
        test_state_with_auth(state.config.database_url.clone(), state.config.auth.clone()).await;
    for (name, server) in [("off", &unconfigured), ("unset", state), ("active", state)] {
        if name == "active" {
            let router = crate::rest::router(state.clone());
            assert_eq!(
                request(&router, "PUT", "/v1/quotas", "operator", minute(2048, 0))
                    .await
                    .0,
                200
            );
        }
        let mut times = Vec::new();
        for i in 0..410 {
            let now = std::time::Instant::now();
            server.quotas.charge(server, &tenant, "").await.unwrap();
            if i >= 10 {
                times.push(now.elapsed().as_nanos());
            }
        }
        times.sort_unstable();
        eprintln!(
            "quota decision {name}, n=400, median={} ns, p95={} ns",
            times[199], times[379]
        );
    }
    let other = format!("{tenant}-unset");
    let off = crate::quotas::Quotas::default();
    off.configure(
        &AuthMode::Static(vec![("manager".into(), other.clone(), StaticRole::Mgmt)]),
        &crate::state::request_hash(b"manager"),
    )
    .unwrap();
    off.charge(state, &other, "").await.unwrap();
    state.pg_pool().unwrap().close().await;
    assert!(off.charge(state, &other, "").await.is_err());
    assert!(
        state.quotas.charge(state, &other, "").await.is_err(),
        "enabled process skipped an unconfigured tenant"
    );
    assert!(
        crate::quotas::usage(state, &other, None, crate::quotas::MINUTE)
            .await
            .is_err()
    );
    unconfigured
        .quotas
        .charge(state, &tenant, "")
        .await
        .unwrap();
}

#[tokio::test]
async fn quota_byte_limits_can_be_set_and_audited() {
    let Some((_db, _, states)) = fixture(1).await else {
        return;
    };
    let router = crate::rest::router(states[0].clone());
    for name in ["ingested_bytes_per_day", "stored_bytes"] {
        let (code, _, reply) = request(
            &router,
            "PUT",
            "/v1/quotas",
            "operator",
            json!({"quota":name,"revision":0,"value":16}),
        )
        .await;
        assert_eq!(code, 200, "{name} {reply}");
        assert_eq!(reply["quota"], name);
        assert_eq!(reply["value"], 16);
        assert_eq!(reply["used"], 0);
    }
}

pub(crate) async fn set_bytes(router: &axum::Router, name: &str, value: i64, revision: i64) {
    let (code, _, reply) = request(
        router,
        "PUT",
        "/v1/quotas",
        "operator",
        json!({"quota":name,"value":value,"revision":revision}),
    )
    .await;
    assert_eq!(code, 200, "{reply}");
}

pub(crate) async fn put_source(
    router: &axum::Router,
    path: &str,
    declared: Option<usize>,
    chunks: &[&'static str],
) -> (StatusCode, Value) {
    let mut builder = Request::put("/v1/sources")
        .header("authorization", "Bearer writer")
        .header("x-munarium-uid", "writer")
        .header("content-type", "text/plain")
        .header("x-filename", path);
    if let Some(n) = declared {
        builder = builder.header("content-length", n);
    }
    let stream = tokio_stream::iter(
        chunks
            .iter()
            .copied()
            .map(Ok::<_, std::io::Error>)
            .collect::<Vec<_>>(),
    );
    let req = builder.body(Body::from_stream(stream)).unwrap();
    let response = router.clone().oneshot(req).await.unwrap();
    let code = response.status();
    let body = to_bytes(response.into_body(), 1_000_000).await.unwrap();
    (code, serde_json::from_slice(&body).unwrap_or_default())
}

#[tokio::test]
async fn quota_byte_holds_cover_mismatches_duplicates_replacements_and_cleanup() {
    use crate::quotas::{DAY, STORED};
    let Some((_db, tenant, states)) = fixture(1).await else {
        return;
    };
    let state = &states[0];
    let router = crate::rest::router(state.clone());
    let pool = state.pg_pool().unwrap();
    let used = |name| crate::quotas::usage(state, &tenant, None, name);
    set_bytes(&router, DAY, 12, 0).await;
    set_bytes(&router, STORED, 8, 0).await;
    for declared in [Some(2), Some(5)] {
        assert_eq!(
            put_source(&router, "x.txt", declared, &["abcd"]).await.0,
            400
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM quota_holds WHERE tenant_id=$1")
                .bind(&tenant)
                .fetch_one(pool)
                .await
                .unwrap(),
            0,
            "incorrect length retained capacity"
        );
        assert_eq!(used(DAY).await.unwrap().used, 0);
        assert_eq!(used(STORED).await.unwrap().used, 0);
    }
    for declared in [Some(9), None] {
        let (code, problem) = put_source(&router, "x.txt", declared, &["ab", "cdef", "ghi"]).await;
        assert_eq!(code, 429);
        assert_eq!(problem["quota"], STORED);
        assert_eq!(problem["retryable"], false);
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM quota_holds WHERE tenant_id=$1")
                .bind(&tenant)
                .fetch_one(pool)
                .await
                .unwrap(),
            0
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sources WHERE tenant_id=$1")
                .bind(&tenant)
                .fetch_one(pool)
                .await
                .unwrap(),
            0
        );
    }
    for declared in [None, Some(4)] {
        let (code, reply) = put_source(&router, "x.txt", declared, &["a", "b", "cd"]).await;
        assert_eq!(code, 200, "{reply}");
        assert_eq!(used(DAY).await.unwrap().used, 4);
        assert_eq!(used(STORED).await.unwrap().used, 4);
    }
    let (code, reply) = put_source(&router, "x.txt", None, &["d", "ef"]).await;
    assert_eq!(code, 200, "{reply}");
    let source = reply["source_id"].as_str().unwrap();
    assert_eq!(used(STORED).await.unwrap().used, 3);
    assert_eq!(used(DAY).await.unwrap().used, 7);
    let (code, reply) = put_source(&router, "y.txt", None, &["ab", "cde"]).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(used(STORED).await.unwrap().used, 8);
    sqlx::query("INSERT INTO source_retention(tenant_id,source_id,path,denied,cleanup_state) VALUES($1,$2,'x.txt',true,'pending')")
        .bind(&tenant).bind(source).execute(pool).await.unwrap();
    assert!(
        munarium_store_pg::source_retention::cleanup_one(pool, &tenant, source)
            .await
            .unwrap()
    );
    assert_eq!(used(STORED).await.unwrap().used, 5);
    assert_eq!(used(DAY).await.unwrap().used, 12);
    let (code, problem) = put_source(&router, "z.txt", Some(1), &["a"]).await;
    assert_eq!(code, 429);
    assert_eq!(problem["quota"], DAY);
}

#[tokio::test]
async fn quota_byte_first_activation_preserves_existing_content() {
    let Some((_db, tenant, states)) = fixture(1).await else {
        return;
    };
    let state = &states[0];
    let pool = state.pg_pool().unwrap();
    let router = crate::rest::router(state.clone());
    sqlx::query("INSERT INTO sources(tenant_id,source_id,filename,content_hash,media_type,blob_uri,storage_backend,bytes_len)
        SELECT $1,i::text,i::text,i::text,'text/plain','test','pg',11 FROM generate_series(1,10000) i")
        .bind(&tenant).execute(pool).await.unwrap();
    let started = std::time::Instant::now();
    set_bytes(&router, crate::quotas::STORED, 100, 0).await;
    eprintln!(
        "quota baseline for 10000 source rows took {:?}",
        started.elapsed()
    );
    let usage = crate::quotas::usage(state, &tenant, None, crate::quotas::STORED)
        .await
        .unwrap();
    assert_eq!(usage.used, 110_000);
    assert_eq!(
        put_source(&router, "extra.txt", Some(1), &["a"]).await.0,
        429
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM sources WHERE tenant_id=$1")
            .bind(&tenant)
            .fetch_one(pool)
            .await
            .unwrap(),
        10000
    );
}

#[tokio::test]
async fn quota_byte_lost_lease_is_fenced_and_a_new_day_keeps_its_allowance() {
    use crate::quotas::{bytes::Upload, DAY, STORED};
    let Some((_db, tenant, states)) = fixture(2).await else {
        return;
    };
    let state = &states[0];
    let router = crate::rest::router(state.clone());
    let pool = state.pg_pool().unwrap();
    set_bytes(&router, DAY, 5, 0).await;
    set_bytes(&router, STORED, 10, 0).await;
    let mut headers = HeaderMap::new();
    headers.insert("authorization", "Bearer writer".parse().unwrap());
    let first = Upload::open(state, &headers, Some(5)).await.unwrap();
    assert!(Upload::open(&states[1], &headers, Some(1)).await.is_err());
    // Simulate restart while one process holds capacity, then a late writer.
    sqlx::query("UPDATE quota_holds SET expires_at=clock_timestamp()-interval '1 second' WHERE tenant_id=$1")
        .bind(&tenant).execute(pool).await.unwrap();
    let second = Upload::open(&states[1], &headers, Some(5)).await.unwrap();
    let retrieval = state.retrieval_for(&tenant).unwrap();
    let late = first
        .run(retrieval.put_source("", "text/plain", "late.txt", None, b"old"))
        .await;
    assert!(late.is_err());
    let blobs: i64 = sqlx::query_scalar("SELECT count(*) FROM source_blobs WHERE tenant_id=$1")
        .bind(&tenant)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(blobs, 0, "expired writer left a blob");
    sqlx::query("UPDATE quota_holds SET day_id=day_id-1 WHERE tenant_id=$1")
        .bind(&tenant)
        .execute(pool)
        .await
        .unwrap();
    second
        .run(retrieval.put_source("", "text/plain", "old.txt", None, b"12345"))
        .await
        .unwrap();
    assert_eq!(
        crate::quotas::usage(state, &tenant, None, DAY)
            .await
            .unwrap()
            .used,
        0
    );
    assert_eq!(
        crate::quotas::usage(state, &tenant, None, STORED)
            .await
            .unwrap()
            .used,
        5
    );
    let hold = Upload::open(state, &headers, Some(5)).await.unwrap();
    drop(hold);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let count: i64 =
                sqlx::query_scalar("SELECT count(*) FROM quota_holds WHERE tenant_id=$1")
                    .bind(&tenant)
                    .fetch_one(pool)
                    .await
                    .unwrap();
            if count == 0 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        put_source(&router, "today.txt", None, &["abc", "de"])
            .await
            .0,
        200
    );
}

#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "requires MUNARIUM_TEST_DATABASE_URL"
)]
async fn evidence_deadlines_release_the_quota_and_preserve_the_grant() {
    use crate::evidence_api::upload::TEST_SECOND;
    use crate::evidence_routes::tests::{manifest, CSV};
    use crate::quotas::STORED;
    use std::{sync::atomic::Ordering::Relaxed, time::Duration};
    use tokio::time::{sleep, timeout};

    for (chunk, limit) in [
        ("", "evidence.upload_idle_seconds limit 60 seconds"),
        ("x", "evidence.upload_seconds limit 540 seconds"),
    ] {
        let (_db, tenant, states) = fixture(1).await.expect("disposable PostgreSQL");
        let state = &states[0];
        let router = crate::rest::router(state.clone());
        set_bytes(&router, STORED, 8192, 0).await;
        let mut m = manifest(2, &[]);
        m["tenant"] = json!(tenant);
        let (code, _, reply) = request(
            &router,
            "POST",
            "/v1/evidence",
            "writer",
            json!({"manifest":m}),
        )
        .await;
        assert!(code.is_success(), "{reply}");
        let id = reply["evidence_id"].as_str().unwrap();
        let grant = reply["grant"]["grant_id"].as_str().unwrap();
        let put = |body| {
            router.clone().oneshot(
                Request::put(format!("/v1/evidence/{id}/bytes?grant={grant}"))
                    .header("authorization", "Bearer writer")
                    .header("x-munarium-uid", "operator")
                    .body(body)
                    .unwrap(),
            )
        };
        // Exactly one document fits. A competing request must see the hold
        // even though the first upload has no Content-Length.
        set_bytes(&router, STORED, CSV.len() as i64, 1).await;
        let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<&'static str>>(1);
        let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
        let sender = async {
            tx.send(Ok(chunk)).await.unwrap();
            drop(tx.reserve().await.unwrap());
            assert_eq!(state.download_disk.current.load(Relaxed), CSV.len() as u64);
            assert_eq!(put(Body::from(CSV)).await.unwrap().status(), 429);
            // An inconsistent declaration must fail even with no quota left.
            assert_eq!(put(Body::from("short")).await.unwrap().status(), 409);
            // Twenty simulated seconds between frames. Empty frames cannot
            // extend the idle limit. Data cannot extend the overall limit.
            loop {
                sleep(Duration::from_millis(400)).await;
                if tx.send(Ok(chunk)).await.is_err() {
                    break;
                }
            }
        };
        let (resp, ()) = timeout(Duration::from_secs(18), async {
            tokio::join!(
                TEST_SECOND.scope(Duration::from_millis(20), put(body)),
                sender
            )
        })
        .await
        .unwrap();
        let resp = resp.unwrap();
        assert_eq!(resp.status(), 400);
        let problem: Value =
            serde_json::from_slice(&to_bytes(resp.into_body(), 8192).await.unwrap()).unwrap();
        assert!(
            problem["detail"].as_str().unwrap().contains(limit),
            "{problem}"
        );
        assert_eq!(state.download_disk.current.load(Relaxed), 0);
        assert_eq!(put(Body::from(CSV)).await.unwrap().status(), 204);
        assert_eq!(
            crate::quotas::usage(state, &tenant, None, STORED)
                .await
                .unwrap()
                .used,
            CSV.len() as i64
        );
    }
}

#[tokio::test]
async fn quota_grant_commit_and_inline_replay_charge_each_artifact_once() {
    use crate::evidence_routes::tests::{manifest, CSV};
    use crate::quotas::{DAY, STORED};
    use base64::Engine;
    for inline in [true, false] {
        let Some((_db, tenant, states)) = fixture(1).await else {
            return;
        };
        let state = &states[0];
        let router = crate::rest::router(state.clone());
        let used = |name| crate::quotas::usage(state, &tenant, None, name);
        set_bytes(&router, DAY, 8192, 0).await;
        set_bytes(&router, STORED, 8192, 0).await;
        let mut m = manifest(2, &[]);
        m["tenant"] = json!(tenant);
        let mut body = json!({"manifest":m});
        let n = CSV.len() as i64;
        if inline {
            body["bytes_base64"] = json!(base64::engine::general_purpose::STANDARD.encode(CSV));
        }
        let seal = || request(&router, "POST", "/v1/evidence", "writer", body.clone());
        let (code, _, response) = seal().await;
        assert!(code.is_success(), "{code} {response}");
        let id = response["evidence_id"].as_str().unwrap();
        if !inline {
            assert_eq!(used(DAY).await.unwrap().used, 0);
            let grant = response["grant"]["grant_id"].as_str().unwrap();
            let put = |data| {
                router.clone().oneshot(
                    Request::put(format!("/v1/evidence/{id}/bytes?grant={grant}"))
                        .header("authorization", "Bearer writer")
                        .header("x-munarium-uid", "operator")
                        .body(Body::from(data))
                        .unwrap(),
                )
            };
            set_bytes(&router, STORED, n - 1, 1).await;
            assert_eq!(put(CSV).await.unwrap().status(), 429);
            assert_eq!(used(STORED).await.unwrap().used, 0);
            set_bytes(&router, STORED, 8192, 2).await;
            assert!(!put("wrong").await.unwrap().status().is_success());
            assert!(put(CSV).await.unwrap().status().is_success());
            assert_eq!(used(STORED).await.unwrap().used, n);
            assert!(!put(CSV).await.unwrap().status().is_success());
            let (code, _, response) = request(
                &router,
                "POST",
                &format!("/v1/evidence/{id}/commit"),
                "writer",
                Value::Null,
            )
            .await;
            assert!(code.is_success(), "{code} {response}");
        }
        let (code, _, replay) = seal().await;
        assert!(code.is_success(), "{code} {replay}");
        assert_eq!(replay["evidence_id"], id);
        assert_eq!(replay["created"], false);
        assert_eq!(used(DAY).await.unwrap().used, n);
        assert_eq!(used(STORED).await.unwrap().used, n);
        assert!(crate::evidence_api::op_purge(state, &tenant, id)
            .await
            .unwrap());
        assert_eq!(used(DAY).await.unwrap().used, n);
        assert_eq!(used(STORED).await.unwrap().used, 0);
    }
}

#[tokio::test]
async fn quota_native_grpc_stream_refuses_before_retaining_excess_and_releases_capacity() {
    use crate::quotas::{DAY, STORED};
    use http_body_util::BodyExt;
    use munarium_proto::mmp::v1::{self as pb, put_source_request::Msg};
    use prost::Message;
    use tonic_types::StatusExt;
    use tower::Layer;
    let Some((_db, tenant, states)) = fixture(1).await else {
        return;
    };
    let state = &states[0];
    let router = crate::rest::router(state.clone());
    set_bytes(&router, DAY, 5, 0).await;
    set_bytes(&router, STORED, 5, 0).await;
    let layer = crate::middleware::GrpcCaptureLayer {
        state: state.clone(),
    };
    for n in [6, 5] {
        let svc =
            pb::ingest_service_server::IngestServiceServer::new(crate::grpc_data::IngestSvc {
                state: state.clone(),
            });
        let messages = std::iter::once(Msg::Header(pb::SourceHeader {
            filename: "test.txt".into(),
            ..Default::default()
        }))
        .chain((0..n).map(|_| Msg::Chunk(vec![1])));
        let frames = messages.map(|msg| {
            let data = pb::PutSourceRequest { msg: Some(msg) }.encode_to_vec();
            let mut buf = vec![0];
            buf.extend((data.len() as u32).to_be_bytes());
            buf.extend(data);
            Ok::<_, tonic::Status>(http_body::Frame::data(bytes::Bytes::from(buf)))
        });
        let req = Request::post("/mmp.v1.IngestService/PutSource")
            .header("authorization", "Bearer writer")
            .header("munarium-uid", "writer")
            .header("content-type", "application/grpc")
            .header("te", "trailers")
            .body(tonic::body::BoxBody::new(http_body_util::StreamBody::new(
                tokio_stream::iter(frames),
            )))
            .unwrap();
        let reply = layer.layer(svc).oneshot(req).await.unwrap();
        let (parts, body) = reply.into_parts();
        let body = body.collect().await.unwrap();
        if n == 6 {
            let status = tonic::Status::from_header_map(&parts.headers)
                .or_else(|| body.trailers().and_then(tonic::Status::from_header_map))
                .unwrap();
            assert_eq!(status.code(), tonic::Code::ResourceExhausted);
            let details = status.get_error_details();
            assert_eq!(details.error_info().unwrap().metadata["quota"], DAY);
            assert_eq!(
                crate::quotas::usage(state, &tenant, None, DAY)
                    .await
                    .unwrap()
                    .used,
                0
            );
        } else {
            assert!(
                parts.headers.get("grpc-status").is_none(),
                "{:?}",
                parts.headers
            );
            assert_eq!(
                pb::PutSourceResponse::decode(&body.to_bytes()[5..])
                    .unwrap()
                    .bytes_len,
                5
            );
            assert_eq!(
                crate::quotas::usage(state, &tenant, None, STORED)
                    .await
                    .unwrap()
                    .used,
                5
            );
        }
    }
}

#[tokio::test]
async fn quota_stream_retains_admission_when_both_windows_change() {
    use crate::quotas::{DAY, MINUTE, STORED};
    let Some((_db, tenant, states)) = fixture(2).await else {
        return;
    };
    let state = &states[0];
    let router = crate::rest::router(state.clone());
    let pool = state.pg_pool().unwrap();
    fresh_window(state, 5).await;
    set_bytes(&router, DAY, 4, 0).await;
    set_bytes(&router, STORED, 4, 0).await;
    let (code, _, _) = request(&router, "PUT", "/v1/quotas", "operator", minute(1, 0)).await;
    assert_eq!(code, 200);
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<&'static str, std::io::Error>>(1);
    let source = |body| {
        Request::put("/v1/sources")
            .header("authorization", "Bearer writer")
            .header("x-munarium-uid", "writer")
            .header("x-filename", "window.txt")
            .header("content-length", 4)
            .body(body)
            .unwrap()
    };
    let upload = tokio::spawn(router.clone().oneshot(source(Body::from_stream(
        tokio_stream::wrappers::ReceiverStream::new(rx),
    ))));
    tokio::time::timeout(std::time::Duration::from_secs(4), async {
        loop {
            if sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS(SELECT 1 FROM quota_holds WHERE tenant_id=$1 AND remaining=4)",
            )
            .bind(&tenant)
            .fetch_one(pool)
            .await
            .unwrap()
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    // A second replica must fail without polling its body.
    let waiting = source(Body::from_stream(tokio_stream::pending::<
        Result<&'static str, std::io::Error>,
    >()));
    let second = crate::rest::router(states[1].clone()).oneshot(waiting);
    assert_eq!(
        tokio::time::timeout(std::time::Duration::from_secs(3), second)
            .await
            .unwrap()
            .unwrap()
            .status(),
        429
    );
    for name in [DAY, STORED] {
        assert_eq!(
            crate::quotas::usage(state, &tenant, None, name)
                .await
                .unwrap()
                .used,
            0,
            "outstanding reservations are not committed use"
        );
    }
    // Simulate moving both windows without changing the machine clock. The
    // revision ends the refusal that the second replica remembers.
    sqlx::query(
        "UPDATE quota_policies SET window_id=window_id-1,revision=revision+1
         WHERE tenant_id=$1 AND quota=$2",
    )
    .bind(&tenant)
    .bind(MINUTE)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("UPDATE quota_holds SET day_id=day_id-1 WHERE tenant_id=$1")
        .bind(&tenant)
        .execute(pool)
        .await
        .unwrap();
    tx.send(Ok("data")).await.unwrap();
    drop(tx);
    assert_eq!(upload.await.unwrap().unwrap().status(), 200);
    for (name, expected) in [(MINUTE, 0), (DAY, 0), (STORED, 4)] {
        assert_eq!(
            crate::quotas::usage(state, &tenant, None, name)
                .await
                .unwrap()
                .used,
            expected
        );
    }
    states[1]
        .quotas
        .charge(&states[1], &tenant, "")
        .await
        .unwrap();
    assert!(state.quotas.charge(state, &tenant, "").await.is_err());
}

#[tokio::test]
async fn quota_baseline_timeout_rolls_back_without_activating() {
    let Some((_db, tenant, states)) = fixture(1).await else {
        return;
    };
    let pool = states[0].pg_pool().unwrap();
    // A stale entry is removed by the initial scan. Lock just this row to
    // simulate a slow catalog without disturbing any other test tenant.
    sqlx::query(
        "INSERT INTO quota_content(tenant_id,kind,content_id,digest,application_id,bytes_len)
        VALUES ($1,'source','stale','old','',1)",
    )
    .bind(&tenant)
    .execute(pool)
    .await
    .unwrap();
    let mut blocker = pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM quota_content WHERE tenant_id=$1 FOR UPDATE")
        .bind(&tenant)
        .execute(&mut *blocker)
        .await
        .unwrap();
    let router = crate::rest::router(states[0].clone());
    let call = request(
        &router,
        "PUT",
        "/v1/quotas",
        "operator",
        json!({"quota":"stored_bytes","revision":0,"value":500}),
    );
    let started = std::time::Instant::now();
    let (code, _, _) = tokio::time::timeout(std::time::Duration::from_secs(9), call)
        .await
        .expect("baseline must time out");
    assert!(code.is_server_error(), "{code}");
    assert!(started.elapsed() >= std::time::Duration::from_secs(4));
    blocker.rollback().await.unwrap();
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM quota_policies WHERE tenant_id=$1")
        .bind(&tenant)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(rows, 0);
    set_bytes(&router, crate::quotas::STORED, 500, 0).await;
}
