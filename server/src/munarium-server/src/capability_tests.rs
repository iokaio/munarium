// SPDX-License-Identifier: Apache-2.0
use crate::{
    config::{AuthMode, Config, StaticRole},
    providers_api::usage_tests::test_config,
    rest,
    state::AppState,
};
use axum::{body::Body, http::Request};
use serde_json::Value;
use std::sync::Arc;
use tower::ServiceExt;

const REPORT: &str = "/v1/capabilities";
const SCOPE: &str = "capabilities_read";

fn config(url: Option<String>) -> Config {
    let auth = AuthMode::Static(vec![
        ("writer".into(), "north".into(), StaticRole::Rw),
        ("reader".into(), "north".into(), StaticRole::Ro),
        ("manager".into(), "north".into(), StaticRole::Mgmt),
    ]);
    let mut cfg = test_config(url, auth, false);
    cfg.require_uid = true;
    cfg.token_secret = Some(uuid::Uuid::new_v4().simple().to_string().into_bytes());
    cfg
}

fn issue(state: &AppState, tenant: &str, scopes: &[&str]) -> String {
    munarium_access::issue(
        state.config.token_secret.as_deref().unwrap(),
        "app-user",
        tenant,
        0,
        vec![],
        scopes.iter().map(|s| s.to_string()).collect(),
        None,
        300,
        uuid::Uuid::new_v4().to_string(),
    )
    .unwrap()
    .0
}

async fn get(state: &Arc<AppState>, token: Option<&str>, path: &str) -> (u16, Value) {
    let mut request = Request::get(path).header("x-munarium-uid", "app-user");
    if let Some(token) = token {
        request = request.header("authorization", format!("Bearer {token}"));
    }
    let res = rest::router(state.clone())
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = res.status().as_u16();
    let bytes = axum::body::to_bytes(res.into_body(), 64 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn missing_credentials_are_refused() {
    let state = AppState::new(config(None)).await.unwrap();
    assert_eq!(get(&state, None, REPORT).await.0, 401);
}

#[tokio::test]
async fn every_other_permission_still_lacks_report_access() {
    let state = AppState::new(config(None)).await.unwrap();
    let others: Vec<_> = munarium_access::KNOWN_SCOPES
        .iter()
        .copied()
        .filter(|scope| *scope != SCOPE)
        .collect();
    let token = issue(&state, "north", &others);
    for bearer in [token.as_str(), "writer", "reader", "manager"] {
        let (status, body) = get(&state, Some(bearer), REPORT).await;
        assert_eq!(status, 403);
        assert_eq!(
            rpc(&state, Some(bearer), "app-user").await,
            Err(tonic::Code::PermissionDenied)
        );
        assert!(body.get("installation_id").is_none());
        if bearer != "manager" {
            assert!(body.to_string().contains("scope-missing"));
        }
    }
    let mut cfg = config(None);
    cfg.auth = AuthMode::Disabled;
    let disabled = AppState::new(cfg).await.unwrap();
    assert_eq!(get(&disabled, None, REPORT).await.0, 403);
    assert!(!munarium_access::AccessCtx::unrestricted("app-user", "north").has_scope(SCOPE));
}

#[tokio::test]
async fn dedicated_grant_reads_only_the_callers_report() {
    let state = AppState::new(config(None)).await.unwrap();
    for tenant in ["north", "south"] {
        let token = issue(&state, tenant, &[SCOPE]);
        let (status, body) = get(&state, Some(&token), REPORT).await;
        assert_eq!(status, 200);
        assert_eq!(body["tenant_id"], tenant);
        for path in ["/v1/evidence/ev-sample", "/v1/max-tokens"] {
            assert_eq!(get(&state, Some(&token), path).await.0, 403);
        }
    }
}

async fn report(state: &Arc<AppState>, tenant: &str) -> Value {
    let (status, body) = get(state, Some(&issue(state, tenant, &[SCOPE])), REPORT).await;
    assert_eq!(status, 200);
    body
}

fn observation<'a>(body: &'a Value, id: &str) -> &'a Value {
    body["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["id"] == id)
        .unwrap()
}

#[tokio::test]
async fn memory_identity_is_per_start_and_coverage_is_local() {
    let state = AppState::new(config(None)).await.unwrap();
    let a = report(&state, "north").await;
    let b = report(&state, "south").await;
    let restart = AppState::new(config(None)).await.unwrap();
    let c = report(&restart, "north").await;
    assert_eq!(a["installation_id"], b["installation_id"]);
    assert_ne!(a["installation_id"], c["installation_id"]);
    assert_eq!(a["continuity"], "ephemeral");
    assert_eq!(a.get("recovery_epoch"), Some(&Value::Null));
    assert_eq!(a["coverage"], "answering_replica");
    assert_eq!(a["report_version"], 1);
    assert_eq!(a["catalogue_version"], 4);
    assert_eq!(
        observation(&a, "server.certified.answers.1")["status"],
        "unavailable"
    );
    assert_eq!(
        observation(&a, "server.audit.export.1")["status"],
        "disabled"
    );
    assert_eq!(observation(&a, "server.review.1")["status"], "enabled");
    assert_eq!(a["component_versions"]["server"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        a["component_versions"]["matrix_contract"],
        munarium_core::matrix_pin::CONTRACT_VERSION
    );
    assert_eq!(a["configuration_revision"], c["configuration_revision"]);
    for row in a["capabilities"].as_array().unwrap() {
        assert_eq!(row["version"], 1);
        assert_eq!(row["observed_at"], a["observed_at"]);
        assert!(row["reason"].is_string());
        assert_eq!(row["stale"], false);
    }
}

#[tokio::test]
async fn local_statuses_exclude_private_settings_and_make_no_matrix_request() {
    use crate::test_support::{
        certs::RunPki,
        stubs::{Stub, Transport},
    };
    let stub = Stub::start(&RunPki::generate(), Transport::Plaintext).await;
    let baseline = AppState::new(config(None)).await.unwrap();
    let a = report(&baseline, "north").await;
    let mut cfg = config(None);
    cfg.instance_id = "hidden-machine".into();
    cfg.matrix_base_url = Some(stub.url());
    let enabled = AppState::new(cfg.clone()).await.unwrap();
    let b = report(&enabled, "north").await;
    assert_eq!(observation(&a, "matrix.contract.1")["status"], "disabled");
    assert_eq!(observation(&b, "matrix.contract.1")["status"], "unverified");
    assert_eq!(observation(&b, "server.mcp.1")["status"], "disabled");
    let mounted = AppState::new_with_mcp(
        cfg.clone(),
        crate::mcp::McpSettings {
            enabled: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let with_mcp = report(&mounted, "north").await;
    assert_eq!(observation(&with_mcp, "server.mcp.1")["status"], "enabled");
    assert_ne!(
        with_mcp["configuration_revision"],
        b["configuration_revision"]
    );
    let mut cfg2 = config(None);
    cfg2.matrix_base_url = Some("https://different.invalid".into());
    let changed = report(&AppState::new(cfg2).await.unwrap(), "north").await;
    assert_eq!(
        changed["configuration_revision"],
        b["configuration_revision"]
    );
    cfg.token_revocation_check = true;
    let other = AppState::new(cfg).await.unwrap();
    let c = report(&other, "north").await;
    assert_ne!(b["configuration_revision"], c["configuration_revision"]);
    assert_eq!(observation(&a, "server.report.1")["status"], "enabled");
    assert_eq!(
        observation(&a, "server.token.revocation.1")["status"],
        "disabled"
    );
    assert_eq!(
        observation(&c, "server.token.revocation.1")["status"],
        "unavailable"
    );
    for body in [&a, &b, &c] {
        for id in [
            "server.replica.coverage.1",
            "server.active.checks.1",
            "server.target.comparison.1",
        ] {
            assert_eq!(observation(body, id)["status"], "unverified");
        }
        for private in [
            "hidden-machine",
            "app-user",
            "south",
            "127.0.0.1",
            "writer",
            "manager",
        ] {
            assert!(!body.to_string().contains(private));
        }
    }
    assert_eq!(stub.connections(), 0);
}

async fn rpc(state: &Arc<AppState>, token: Option<&str>, uid: &str) -> Result<Value, tonic::Code> {
    use munarium_proto::mmp::v1::{server_api_service_server::ServerApiService, ServerApiRequest};
    let mut req = tonic::Request::new(ServerApiRequest::default());
    req.metadata_mut()
        .insert("munarium-uid", uid.parse().unwrap());
    if let Some(token) = token {
        req.metadata_mut()
            .insert("authorization", format!("Bearer {token}").parse().unwrap());
    }
    match crate::grpc_api::ServerApiSvc::new(state.clone())
        .get_capabilities(req)
        .await
    {
        Ok(resp) => {
            assert_eq!(resp.get_ref().status, 200);
            Ok(serde_json::from_slice(&resp.get_ref().body).unwrap())
        }
        Err(status) => Err(status.code()),
    }
}

#[tokio::test]
async fn grpc_matches_rest_and_old_readers_ignore_extensions() {
    let state = AppState::new(config(None)).await.unwrap();
    let token = issue(&state, "north", &[SCOPE]);
    let (_, mut http) = get(&state, Some(&token), REPORT).await;
    let mut grpc = rpc(&state, Some(&token), "app-user").await.unwrap();
    for body in [&mut http, &mut grpc] {
        let time = body.as_object_mut().unwrap().remove("observed_at").unwrap();
        chrono::DateTime::parse_from_rfc3339(time.as_str().unwrap()).unwrap();
        for item in body["capabilities"].as_array_mut().unwrap() {
            assert_eq!(
                item.as_object_mut().unwrap().remove("observed_at").unwrap(),
                time
            );
        }
    }
    assert_eq!(http, grpc);
    assert_eq!(
        rpc(&state, None, "app-user").await,
        Err(tonic::Code::Unauthenticated)
    );
    for other in [
        "reader",
        "manager",
        "writer",
        &issue(&state, "north", &["query"]),
    ] {
        assert_eq!(
            rpc(&state, Some(other), "app-user").await,
            Err(tonic::Code::PermissionDenied)
        );
    }
    assert_eq!(
        rpc(&state, Some(&token), "another").await,
        Err(tonic::Code::PermissionDenied)
    );

    #[derive(serde::Deserialize)]
    struct OldReport {
        report_version: u32,
        capabilities: Vec<OldEntry>,
    }
    #[derive(serde::Deserialize)]
    struct OldEntry {
        id: String,
        status: String,
    }
    let mut future = report(&state, "north").await;
    future["added"] = true.into();
    future["capabilities"]
        .as_array_mut()
        .unwrap()
        .push(serde_json::json!({
            "id":"future.component.1","version":1,"status":"unverified","extra":42
        }));
    let old: OldReport = serde_json::from_value(future).unwrap();
    assert_eq!(old.report_version, 1);
    let known = old
        .capabilities
        .iter()
        .find(|entry| entry.id == "server.report.1")
        .unwrap();
    assert_eq!(known.status, "enabled");
}

#[tokio::test]
async fn a_report_token_grants_neither_writes_nor_issuance() {
    let state = AppState::new(config(None)).await.unwrap();
    let token = issue(&state, "north", &[SCOPE]);
    for (path, body) in [
        (
            "/v1/access-tokens",
            serde_json::json!({"uid":"other","access_level":0,"scopes":["query"]}),
        ),
        ("/v1/versions", serde_json::json!({})),
        ("/v1/runbooks/sample/sessions", serde_json::json!({})),
    ] {
        let request = Request::post(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        let res = rest::router(state.clone()).oneshot(request).await.unwrap();
        assert_eq!(res.status(), 403, "{path}");
    }
    assert_eq!(
        get(&state, Some(&token), "/v1/ingest/bulk/sample").await.0,
        403
    );
    let request = Request::get(REPORT)
        .header("authorization", format!("Bearer {token}"))
        .header("x-munarium-uid", "another")
        .body(Body::empty())
        .unwrap();
    let res = rest::router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(res.status(), 403);
    let bytes = axum::body::to_bytes(res.into_body(), 8192).await.unwrap();
    assert!(String::from_utf8_lossy(&bytes).contains("uid-mismatch"));
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "requires PostgreSQL")]
async fn postgres_replica_history_and_tenant_observations() {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap();
    let mut cfg = config(Some(url));
    cfg.token_revocation_check = true;
    cfg.source_store = crate::config::SourceStoreConfig::Pg;
    let (a, b) = tokio::join!(AppState::new(cfg.clone()), AppState::new(cfg.clone()));
    let (a, b) = (a.unwrap(), b.unwrap());
    assert_ne!(a.fleet.replica_id, b.fleet.replica_id);
    let env = uuid::Uuid::new_v4().to_string();
    a.fleet.set_environment(&env);
    b.fleet.set_environment(&env);
    let pool = a.pg_pool().unwrap();
    let rows: Vec<(uuid::Uuid, i64)> =
        sqlx::query_as("SELECT installation_id,recovery_epoch FROM server_installation")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(rows.len(), 1);
    let (id, epoch) = rows[0];
    let north = format!("north-{env}");
    let south = format!("south-{env}");
    let t = report(&a, &north).await;
    assert_eq!(t["installation_id"], id.to_string());
    assert_eq!(
        report(&b, &south).await["installation_id"],
        t["installation_id"]
    );
    let restart = AppState::new(cfg).await.unwrap();
    assert_eq!(
        report(&restart, &south).await["installation_id"],
        t["installation_id"]
    );
    assert_eq!(
        observation(&t, "server.token.revocation.1")["status"],
        "enabled"
    );

    crate::replica_fleet::beat(&b).await.unwrap();
    let same = report(&a, &north).await;
    assert_eq!(
        observation(&same, "server.peer.version.1")["status"],
        "unverified"
    );
    sqlx::query(
        "UPDATE server_replica_heartbeats SET version='other-build' WHERE environment_id=$1",
    )
    .bind(&env)
    .execute(pool)
    .await
    .unwrap();
    let mixed = report(&a, &north).await;
    assert_eq!(
        observation(&mixed, "server.peer.version.1")["status"],
        "incompatible"
    );
    assert_eq!(
        observation(&mixed, "server.replica.coverage.1")["status"],
        "unverified"
    );
    assert!(!mixed.to_string().contains("other-build"));
    let past:chrono::DateTime<chrono::Utc>=sqlx::query_scalar(
        "UPDATE server_replica_heartbeats SET last_seen_at=now()-interval '1 hour',expires_at=now()-interval '59 minutes'
         WHERE environment_id=$1 RETURNING last_seen_at").bind(&env).fetch_one(pool).await.unwrap();
    let stale = report(&a, &north).await;
    let peer = observation(&stale, "server.peer.version.1");
    assert_eq!(peer["status"], "unverified");
    assert_eq!(peer["stale"], true);
    assert_eq!(peer["observed_at"], serde_json::json!(past));

    // An expired disagreement cannot outweigh a fresh matching heartbeat.
    crate::replica_fleet::beat(&a).await.unwrap();
    let fresh = report(&a, &north).await;
    let peer = observation(&fresh, "server.peer.version.1");
    assert_eq!(peer["status"], "unverified");
    assert_eq!(peer["reason"], "partial_coverage");
    assert_eq!(peer["stale"], false);

    sqlx::query("INSERT INTO provider_configs(tenant_id,name,yaml) VALUES ($1,'private-provider','private-config')")
        .bind(&south).execute(pool).await.unwrap();
    let issued = a
        .tokens
        .issue(
            "operator",
            &north,
            serde_json::from_value(
                serde_json::json!({"uid":"app-user","access_level":0,"scopes":[SCOPE]}),
            )
            .unwrap(),
        )
        .await
        .unwrap();
    let counts = "SELECT (SELECT count(*) FROM ledger_events WHERE tenant_id=$1),
                (SELECT count(*) FROM access_tokens WHERE tenant_id=$1),
                (SELECT count(*) FROM provider_configs WHERE tenant_id IN ($1,$2)),
                (SELECT count(*) FROM evidence_artifacts WHERE tenant_id=$1)";
    let read = || {
        sqlx::query_as::<_, (i64, i64, i64, i64)>(counts)
            .bind(&north)
            .bind(&south)
            .fetch_one(pool)
    };
    let before = read().await.unwrap();
    assert_eq!(before, (0, 1, 1, 0));
    let (status, body) = get(&a, Some(&issued.token), REPORT).await;
    assert_eq!(status, 200);
    assert_eq!(body["tenant_id"], north);
    assert_eq!(
        body["configuration_revision"],
        stale["configuration_revision"]
    );
    for private in [
        &south[..],
        "private-provider",
        "private-config",
        &issued.jti,
    ] {
        assert!(!body.to_string().contains(private));
    }
    let grpc = rpc(&a, Some(&issued.token), "app-user").await.unwrap();
    assert_eq!(grpc["tenant_id"], north);
    assert_eq!(read().await.unwrap(), before);
    assert_eq!(
        sqlx::query_as::<_, (uuid::Uuid, i64)>(
            "SELECT installation_id,recovery_epoch FROM server_installation"
        )
        .fetch_one(pool)
        .await
        .unwrap(),
        (id, epoch)
    );
    // This token made exactly one REST request and one RPC through the same router.
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let (rows, bodies): (i64, i64) = sqlx::query_as(
                "SELECT count(*), count(response) FROM interactions
                 WHERE tenant_id=$1 AND token_jti=$2 AND status=200
                   AND route_template='GET /v1/capabilities'",
            )
            .bind(&north)
            .bind(&issued.jti)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(bodies, 0);
            if rows == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
    })
    .await
    .unwrap();
    sqlx::query("UPDATE access_tokens SET revoked_at=now() WHERE tenant_id=$1 AND jti=$2")
        .bind(&north)
        .bind(&issued.jti)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(get(&a, Some(&issued.token), REPORT).await.0, 401);
    assert_eq!(
        rpc(&a, Some(&issued.token), "app-user").await,
        Err(tonic::Code::Unauthenticated)
    );
}
