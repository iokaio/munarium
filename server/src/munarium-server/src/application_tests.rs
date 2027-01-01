// SPDX-License-Identifier: Apache-2.0
use crate::{
    config::{AuthMode, Config, StaticRole, StoreKind},
    state::AppState,
};
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use serde_json::{json, Value};
use std::sync::Arc;
use tower::ServiceExt;

pub(crate) fn configuration(tenant: &str) -> Option<Config> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!(
            "Application credential PostgreSQL test NOT RUN. MUNARIUM_TEST_DATABASE_URL is unset."
        );
        return None;
    };
    let _guard = crate::config::env_test_lock();
    let mut cfg = {
        let prev = std::env::var_os("MUNARIUM_AUTH_MODE");
        std::env::set_var("MUNARIUM_AUTH_MODE", "disabled");
        let cfg = Config::from_env();
        if let Some(v) = prev {
            std::env::set_var("MUNARIUM_AUTH_MODE", v)
        } else {
            std::env::remove_var("MUNARIUM_AUTH_MODE")
        }
        cfg.expect("test configuration")
    };
    cfg.auth = AuthMode::Static(vec![
        ("admin".into(), tenant.into(), StaticRole::Mgmt),
        ("other".into(), format!("{tenant}-other"), StaticRole::Mgmt),
        ("reader".into(), tenant.into(), StaticRole::Ro),
    ]);
    use base64::Engine;
    let der =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    cfg.token_keys=munarium_access::CapabilityKeys::parse(&json!({"signing":{"kid":"active","key":base64::engine::general_purpose::STANDARD.encode(der.as_ref())}}).to_string()).unwrap();
    cfg.token_revocation_check = false;
    cfg.token_secret = Some(vec![75; 32]);
    cfg.store = StoreKind::Postgres;
    cfg.database_url = Some(url);
    Some(cfg)
}

mod grants;
mod workloads;

const MANAGE: &str = "/v1/applications";
const EXCHANGE: &str = "/v1/application-tokens";
async fn post(
    state: &Arc<AppState>,
    path: &str,
    bearer: &str,
    body: &Value,
    expected: u16,
) -> Value {
    let (status, body) = post_result(state, path, bearer, body).await;
    assert_eq!(status, expected, "{path}");
    body
}

async fn post_result(
    state: &Arc<AppState>,
    path: &str,
    bearer: &str,
    body: &Value,
) -> (u16, Value) {
    let response = crate::rest::router(state.clone())
        .oneshot(
            Request::post(path)
                .header("authorization", format!("Bearer {bearer}"))
                .header("x-munarium-uid", "operator")
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = to_bytes(response.into_body(), 65536).await.unwrap();
    let body = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("{path} returned HTTP {status} without a JSON response"));
    (status, body)
}

fn future() -> i64 {
    chrono::Utc::now().timestamp() + 3600
}
pub(crate) fn registration() -> Value {
    json!({
      "action":"register","operation_id":"register1","registration":{
      "name":"reader","owner":"records team","scopes":["query"],"access_level":2,
      "compartments":["manuals"],"runbooks":["support"],"max_ttl_secs":300,"expires_at":future()
    }})
}

/// A real exchange for the audit fixture, with clearance for both the
/// collections and evidence, but only the query scope.
pub(crate) async fn query_application(tenant: &str) -> (Arc<AppState>, String) {
    query_application_at(tenant, None).await
}

pub(crate) async fn query_application_at(
    tenant: &str,
    url: Option<String>,
) -> (Arc<AppState>, String) {
    let mut config = configuration(tenant).expect("requires PostgreSQL");
    if let Some(url) = url {
        config.database_url = Some(url);
    }
    let state = AppState::new(config).await.unwrap();
    let mut request = registration();
    request["registration"]["access_level"] = json!(3);
    request["registration"]["compartments"] = json!(["green", "blue"]);
    request["registration"]["runbooks"] = json!(["guide"]);
    let created = post(&state, MANAGE, "admin", &request, 200).await;
    let app = created["application_id"].as_str().unwrap();
    let key_request = json!({"action":"issue_key","operation_id":"trace-key","application_id":app,"expires_at":future()-60});
    let issued = post(&state, MANAGE, "admin", &key_request, 200).await;
    let exchange = json!({"operation_id":"trace-token","tenant":tenant,"application_id":app,
        "scopes":["query"],"access_level":3,"compartments":["green","blue"],
        "runbooks":["guide"],"ttl_secs":120});
    let issued = post(
        &state,
        EXCHANGE,
        issued["key"].as_str().unwrap(),
        &exchange,
        200,
    )
    .await;
    let bearer = issued["token"].as_str().unwrap();
    let mut headers = axum::http::HeaderMap::new();
    headers.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    assert!(
        crate::rest::data_plane_access(&state, &headers, app, "query")
            .await
            .is_ok()
    );
    (state, bearer.to_owned())
}

#[tokio::test]
async fn applications_refuse_every_named_person_scope() {
    let tenant = format!("person-{}", uuid::Uuid::new_v4());
    let Some(config) = configuration(&tenant) else {
        return;
    };
    let state = AppState::new(config).await.unwrap();
    let created = post(&state, MANAGE, "admin", &registration(), 200).await;
    let app = created["application_id"].as_str().unwrap();
    let key_request = json!({"action":"issue_key","operation_id":"issue","application_id":app,"expires_at":future()-60});
    let issued = post(&state, MANAGE, "admin", &key_request, 200).await;
    let key = issued["key"].as_str().unwrap();
    assert!(munarium_access::NAMED_PERSON_SCOPES.contains(&munarium_access::SCOPE_AUDIT_READ));
    assert!(munarium_access::NAMED_PERSON_SCOPES.contains(&munarium_access::SCOPE_OPS_READ));
    assert!(munarium_access::NAMED_PERSON_SCOPES.contains(&munarium_access::SCOPE_REVIEW));
    for scope in munarium_access::NAMED_PERSON_SCOPES {
        assert!(munarium_access::KNOWN_SCOPES.contains(scope));
        let scopes = json!(["query", scope]);
        let mut request = registration();
        request["operation_id"] = json!(format!("register-{scope}"));
        request["registration"]["scopes"] = scopes.clone();
        let (register_status, _) = post_result(&state, MANAGE, "admin", &request).await;

        // A pre-existing registration must not grant a person-only scope,
        // even when the requested rights fit its stored ceiling.
        sqlx::query("UPDATE application_registrations SET registration=jsonb_set(registration,'{scopes}',$3)
                     WHERE tenant_id=$1 AND application_id=$2")
            .bind(&tenant).bind(app).bind(&scopes)
            .execute(state.pg_pool().unwrap()).await.unwrap();
        let exchange = json!({"operation_id":format!("exchange-{scope}"),"tenant":tenant,
            "application_id":app,"scopes":scopes,"access_level":2,
            "compartments":["manuals"],"runbooks":["support"],"ttl_secs":120});
        let (exchange_status, result) = post_result(&state, EXCHANGE, key, &exchange).await;
        assert_eq!((register_status, exchange_status), (400, 403), "{scope}");
        assert!(result.get("token").is_none());

        // An older registration can still exchange its ordinary rights.
        let mut ordinary = exchange;
        ordinary["operation_id"] = json!(format!("ordinary-{scope}"));
        ordinary["scopes"] = json!(["query"]);
        assert!(post(&state, EXCHANGE, key, &ordinary, 200).await["token"].is_string());
    }
}

#[tokio::test]
async fn application_lifecycle() {
    let tenant = format!("credential-{}", uuid::Uuid::new_v4());
    let Some(config) = configuration(&tenant) else {
        return;
    };
    let first = AppState::new(config.clone()).await.unwrap();
    let second = AppState::new(config).await.unwrap();
    let register = registration();
    let created = post(&first, MANAGE, "admin", &register, 200).await;
    let app = created["application_id"].as_str().unwrap();
    post(&first, MANAGE, "reader", &register, 403).await;
    let key_req = json!({"action":"issue_key","operation_id":"k1","application_id":app,"expires_at":future()-60});
    let issued = post(&first, MANAGE, "admin", &key_req, 200).await;
    post(&first, MANAGE, "other", &key_req, 404).await;
    let key = issued["key"].as_str().unwrap();
    let receipt = post(&second, MANAGE, "admin", &key_req, 200).await;
    assert!(receipt.get("key").is_none());
    assert_eq!(issued["key_id"], receipt["key_id"]);
    let request = json!({"operation_id":"first","tenant":tenant,"application_id":app,"scopes":["query"],
        "access_level":2,"compartments":["manuals"],"runbooks":["support"],"ttl_secs":120});
    for (field, value) in [
        ("scopes", json!(["query", "ingest"])),
        ("access_level", json!(3)),
        ("compartments", json!(["manuals", "private"])),
        ("runbooks", json!(["support", "finance"])),
        ("ttl_secs", json!(301)),
    ] {
        let mut wider = request.clone();
        wider[field] = value;
        wider["operation_id"] = json!(field);
        let refused = post(&first, EXCHANGE, key, &wider, 403).await;
        assert!(refused.get("token").is_none());
    }
    let token = post(&first, EXCHANGE, key, &request, 200).await;
    assert!(token["token"].is_string());

    let db = first.pg_pool().unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM access_tokens WHERE tenant_id=$1")
        .bind(&tenant)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(count, 1, "no narrowed grants");
    let bearer = token["token"].as_str().unwrap();
    let headers = |b: &str| {
        let mut h = axum::http::HeaderMap::new();
        h.insert("authorization", format!("Bearer {b}").parse().unwrap());
        h
    };
    let use_token = |b: &str| {
        let h = headers(b);
        let state = second.clone();
        async move { crate::rest::data_plane_access(&state, &h, app, "query").await }
    };
    assert!(use_token(bearer).await.is_ok());
    assert!(use_token("admin").await.is_err());
    post(&second, MANAGE, bearer, &register, 403).await;
    let replay = post(&second, EXCHANGE, key, &request, 200).await;
    assert!(replay.get("token").is_none());
    assert_eq!(replay["jti"], token["jti"]);
    let mut another = request.clone();
    another["access_level"] = json!(1);
    post(&second, EXCHANGE, key, &another, 422).await;
    another["tenant"] = json!("not-this-tenant");
    post(&second, EXCHANGE, key, &another, 401).await;
    another["tenant"] = json!(tenant);
    another["operation_id"] = json!("concurrent");
    another["runbooks"] = json!([]);
    let (a, b) = tokio::join!(
        post(&first, EXCHANGE, key, &another, 200),
        post(&second, EXCHANGE, key, &another, 200)
    );
    assert_eq!(a["jti"], b["jti"]);
    assert_ne!(a["token"].is_string(), b["token"].is_string());
    let narrow = a["token"].as_str().or(b["token"].as_str()).unwrap();
    let access = use_token(narrow).await.unwrap();
    assert!(!access.permits_runbook("support"));

    let session_id = format!("ses-{}", uuid::Uuid::new_v4());
    sqlx::query(
        "INSERT INTO sessions(tenant_id,id,uid,runbook_ref,token_jti,access_level,compartments)
        VALUES($1,$2,$3,'support@1',$4,2,ARRAY['manuals'])",
    )
    .bind(&tenant)
    .bind(&session_id)
    .bind(app)
    .bind(token["jti"].as_str().unwrap())
    .execute(db)
    .await
    .unwrap();
    let history = |credential: &str| {
        let req = Request::get(format!("/v1/sessions/{session_id}"))
            .header("authorization", format!("Bearer {credential}"))
            .body(Body::empty())
            .unwrap();
        let router = crate::rest::router(second.clone());
        async move { router.oneshot(req).await.unwrap().status().as_u16() }
    };
    assert_eq!(history(bearer).await, 200);
    assert_eq!(history(narrow).await, 403);
    let service = crate::grpc_platform::SessionSvc {
        state: second.clone(),
    };
    use munarium_proto::mmp::v1::{session_service_server::SessionService, GetSessionRequest};
    let mut req = tonic::Request::new(GetSessionRequest {
        session_id: session_id.clone(),
    });
    req.metadata_mut()
        .insert("authorization", format!("Bearer {narrow}").parse().unwrap());
    assert_eq!(
        service.get_session(req).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    let turn = serde_json::from_value(json!({"query":"manuals"})).unwrap();
    let decided = crate::request_decisions::turn(&second, &access, &session_id)
        .await
        .unwrap_or_else(|_| panic!("the token is valid"));
    assert!(matches!(
        crate::sessions_api::op_turn_covered(&second, &access, &session_id, decided, turn, None)
            .await,
        Err(crate::error::ApiError::Mesh(
            munarium_core::KernelError::Forbidden(_)
        ))
    ));
    let close = Request::post(format!("/v1/sessions/{session_id}/close"))
        .header("authorization", format!("Bearer {narrow}"))
        .body(Body::empty())
        .unwrap();
    assert_eq!(
        crate::rest::router(second.clone())
            .oneshot(close)
            .await
            .unwrap()
            .status(),
        403
    );
    let still_open: bool =
        sqlx::query_scalar("SELECT state='open' FROM sessions WHERE tenant_id=$1 AND id=$2")
            .bind(&tenant)
            .bind(&session_id)
            .fetch_one(db)
            .await
            .unwrap();
    assert!(
        still_open,
        "the application snapshot check precedes the close"
    );
    let last_used = |pool: sqlx::PgPool| {
        let id = issued["key_id"].as_str().unwrap().to_owned();
        async move {
            sqlx::query_scalar::<_, chrono::DateTime<chrono::Utc>>(
                "SELECT last_used_at FROM application_keys WHERE key_id=$1",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let last = last_used(db.clone()).await;
    let mut broad = request.clone();
    broad["operation_id"] = json!("before-change");
    let high = post(&first, EXCHANGE, key, &broad, 200).await;
    let high = high["token"].as_str().unwrap();
    let mut rotate = key_req.clone();
    rotate["operation_id"] = json!("rotate");
    let rotated = post(&second, MANAGE, "admin", &rotate, 200).await;
    let new_key = rotated["key"].as_str().unwrap();
    another["operation_id"] = json!("overlap");
    post(&first, EXCHANGE, key, &another, 200).await;
    post(&second, EXCHANGE, new_key, &another, 200).await;
    assert_eq!(last, last_used(db.clone()).await);
    rotate["operation_id"] = json!("third");
    post(&second, MANAGE, "admin", &rotate, 400).await;
    sqlx::query("UPDATE application_keys SET expires_at=now()-interval '1 minute' WHERE tenant_id=$1 AND key_id=$2")
        .bind(&tenant).bind(issued["key_id"].as_str().unwrap()).execute(db).await.unwrap();
    let expired = post(&second, EXCHANGE, key, &another, 401).await;
    assert!(expired["type"].as_str().unwrap().ends_with("token-expired"));
    let wrong = post(
        &second,
        EXCHANGE,
        &format!("{}.wrong", issued["key_id"].as_str().unwrap()),
        &another,
        401,
    )
    .await;
    assert!(wrong["type"].as_str().unwrap().ends_with("unauthenticated"));
    let public_id = format!("key-{}", uuid::Uuid::new_v4().simple());
    for prefix in [&public_id[..], "not-a-public-id"] {
        post(
            &second,
            EXCHANGE,
            &format!("{prefix}.never-record-this"),
            &another,
            401,
        )
        .await;
    }
    let unknowns: Vec<Option<String>> = sqlx::query_scalar(
        "SELECT key_id FROM application_audit WHERE tenant_id=$1 AND event='exchange_refused_unknown' ORDER BY key_id NULLS LAST"
    ).bind(&tenant).fetch_all(db).await.unwrap();
    // The first public handle is the sample. The malformed one can only
    // start a separate row if the two requests straddled a window boundary.
    assert_eq!(unknowns[0].as_deref(), Some(public_id.as_str()));
    assert!(unknowns[1..].iter().all(Option::is_none));
    assert!(use_token(bearer).await.is_ok());
    let revoke = json!({"action":"revoke_token","application_id":app,"operation_id":"r1","jti":token["jti"]});
    let r = post(&first, MANAGE, "admin", &revoke, 200).await;
    assert!(use_token(bearer).await.is_err());
    assert_eq!(r, post(&second, MANAGE, "admin", &revoke, 200).await);
    let change = |state: &str, revision: i64| json!({"action":"set_state","application_id":app,"state":state,"revision":revision,"operation_id":state});
    post(&first, MANAGE, "admin", &change("suspended", 1), 200).await;
    assert!(use_token(narrow).await.is_err());
    let blocked = post(&second, EXCHANGE, new_key, &request, 401).await;
    assert!(blocked["type"]
        .as_str()
        .unwrap()
        .ends_with("application-suspended"));
    post(&first, MANAGE, "admin", &change("active", 2), 200).await;
    let prior = post(&first, EXCHANGE, new_key, &broad, 200).await;
    let mut policy = register["registration"].clone();
    policy["access_level"] = json!(1);
    let replace = json!({"action":"replace","application_id":app,"revision":3,"operation_id":"narrow","registration":policy});
    post(&first, MANAGE, "admin", &replace, 200).await;
    assert!(use_token(narrow).await.is_ok());
    assert!(use_token(high).await.is_err());
    assert_eq!(history(narrow).await, 403);
    assert_eq!(history(high).await, 403);
    let turn = Request::post(format!("/v1/sessions/{session_id}/turns"))
        .header("authorization", format!("Bearer {high}"))
        .header("content-type", "application/json")
        .body(Body::from(json!({"query":"manuals"}).to_string()))
        .unwrap();
    let denied = crate::rest::router(second.clone())
        .oneshot(turn)
        .await
        .unwrap();
    assert_eq!(denied.status(), 403);
    let problem: Value =
        serde_json::from_slice(&to_bytes(denied.into_body(), 65536).await.unwrap()).unwrap();
    assert!(problem["type"].as_str().unwrap().ends_with("forbidden"));
    assert!(problem["detail"].as_str().unwrap().contains("registration"));
    let receipt = post(&second, EXCHANGE, new_key, &broad, 200).await;
    assert_eq!(receipt["jti"], prior["jti"]);
    assert!(receipt.get("token").is_none());
    post(&second, EXCHANGE, new_key, &request, 403).await;
    let revoke_key = json!({"action":"revoke_key","application_id":app,"key_id":rotated["key_id"],"operation_id":"end-key"});
    post(&first, MANAGE, "admin", &revoke_key, 200).await;
    let stopped = post(&second, EXCHANGE, new_key, &another, 401).await;
    assert!(stopped["type"].as_str().unwrap().ends_with("token-revoked"));
    post(&first, MANAGE, "admin", &change("revoked", 4), 200).await;
    assert!(use_token(narrow).await.is_err());
    let (legacy, _) = munarium_access::issue(
        &[75; 32],
        app,
        &tenant,
        0,
        vec![],
        vec!["query".into()],
        None,
        120,
        "tok-before".into(),
    )
    .unwrap();
    assert!(use_token(&legacy).await.is_ok());
    assert!(second.authenticate(Some("admin")).is_ok());
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT row_to_json(a)::text FROM application_audit a WHERE tenant_id=$1
       UNION ALL SELECT row_to_json(o)::text FROM application_operations o WHERE tenant_id=$1
       UNION ALL SELECT row_to_json(k)::text FROM application_keys k WHERE tenant_id=$1",
    )
    .bind(&tenant)
    .fetch_all(db)
    .await
    .unwrap();
    for event in [
        "exchange_refused_expired",
        "exchange_refused_revoked",
        "exchange_refused_suspended",
        "exchange_refused_rights",
        "token_refused_rights",
        "token_refused_suspended",
        "token_refused_revoked",
    ] {
        assert!(rows.iter().any(|r| r.contains(event)), "missing {event}");
    }
    for value in [
        key,
        new_key,
        bearer,
        narrow,
        high,
        "never-record-this",
        "not-a-public-id",
    ] {
        assert!(rows.iter().all(|r| !r.contains(value)))
    }
    second.pg_pool().unwrap().close().await;
    assert!(use_token(narrow).await.is_err());
}
async fn native(
    state: &Arc<AppState>,
    path: &str,
    bearer: &str,
    body: &Value,
    expected: u16,
) -> Value {
    use munarium_proto::mmp::v1::{server_api_service_server::ServerApiService, ServerApiRequest};
    let mut req = tonic::Request::new(ServerApiRequest {
        body: serde_json::to_vec(body).unwrap(),
        ..Default::default()
    });
    req.metadata_mut()
        .insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    if path == MANAGE {
        req.metadata_mut()
            .insert("munarium-uid", "operator".parse().unwrap());
    }
    let svc = crate::grpc_api::ServerApiSvc::new(state.clone());
    let result = if path == EXCHANGE {
        svc.exchange_application_key(req).await
    } else if path == "/v1/application-grants" {
        svc.manage_application_grants(req).await
    } else {
        svc.manage_application(req).await
    };
    match result {
        Ok(response) => {
            assert_eq!(expected, 200);
            serde_json::from_slice(&response.get_ref().body).unwrap()
        }
        Err(error) => {
            let code = match expected {
                400 | 422 => tonic::Code::InvalidArgument,
                401 => tonic::Code::Unauthenticated,
                403 => tonic::Code::PermissionDenied,
                404 => tonic::Code::NotFound,
                503 => tonic::Code::Unavailable,
                _ => panic!("unexpected refusal"),
            };
            assert_eq!(error.code(), code);
            Value::Null
        }
    }
}

#[tokio::test]
async fn application_lifecycle_native_parity() {
    let tenant = format!("transport-{}", uuid::Uuid::new_v4());
    let Some(config) = configuration(&tenant) else {
        return;
    };
    let first = AppState::new(config.clone()).await.unwrap();
    let second = AppState::new(config).await.unwrap();
    let register = registration();
    let created = native(&first, MANAGE, "admin", &register, 200).await;
    assert_eq!(
        post(&second, MANAGE, "admin", &register, 200).await,
        created
    );
    let app = created["application_id"].as_str().unwrap();
    native(&first, MANAGE, "reader", &register, 403).await;
    let key_req = json!({"action":"issue_key","operation_id":"k1","application_id":app,"expires_at":future()-60});
    let mut issued = native(&first, MANAGE, "admin", &key_req, 200).await;
    let key = issued["key"].take();
    issued.as_object_mut().unwrap().remove("key");
    let key = key.as_str().unwrap();
    native(&second, MANAGE, "other", &key_req, 404).await;
    for receipt in [
        native(&second, MANAGE, "admin", &key_req, 200).await,
        post(&first, MANAGE, "admin", &key_req, 200).await,
    ] {
        assert!(receipt.get("key").is_none());
        assert_eq!(issued, receipt);
    }
    let mut request = json!({"operation_id":"first","tenant":tenant,"application_id":app,"scopes":["query"],
        "access_level":2,"compartments":["manuals"],"runbooks":["support"],"ttl_secs":120});
    let mut disabled = first.config.clone();
    disabled.auth = AuthMode::Disabled;
    let disabled = AppState::new(disabled).await.unwrap();
    let refused = post(&disabled, EXCHANGE, key, &request, 401).await;
    assert!(refused.get("token").is_none());
    let mut issued = native(&first, EXCHANGE, key, &request, 200).await;
    let token = issued.as_object_mut().unwrap().remove("token").unwrap();
    let bearer = token.as_str().unwrap();
    assert!(second.authenticate_principal(Some(bearer)).is_ok());
    let replay = post(&second, EXCHANGE, key, &request, 200).await;
    assert!(replay.get("token").is_none());
    assert_eq!(issued, replay);
    request["scopes"] = json!(["query", "ingest"]);
    request["operation_id"] = json!("wider");
    native(&first, EXCHANGE, key, &request, 403).await;
    let revoke = json!({"action":"revoke_token","application_id":app,"operation_id":"r1","jti":issued["jti"]});
    let result = native(&first, MANAGE, "admin", &revoke, 200).await;
    assert_eq!(post(&second, MANAGE, "admin", &revoke, 200).await, result);
    let mut metadata = tonic::metadata::MetadataMap::new();
    metadata.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    let status = crate::grpc_platform::data_plane_access(&second, &metadata, "query")
        .await
        .unwrap_err();
    assert_eq!(status.code(), tonic::Code::Unauthenticated);
}

#[tokio::test]
async fn application_lifecycle_expiry_and_storage() {
    let tenant = format!("expiry-{}", uuid::Uuid::new_v4());
    let Some(config) = configuration(&tenant) else {
        return;
    };
    let first = AppState::new(config).await.unwrap();
    let db = first.pg_pool().unwrap();
    let created = post(&first, MANAGE, "admin", &registration(), 200).await;
    let app = created["application_id"].as_str().unwrap();
    let key_req = json!({"action":"issue_key","operation_id":"k1","application_id":app,"expires_at":future()-60});
    let issued = post(&first, MANAGE, "admin", &key_req, 200).await;
    let key = issued["key"].as_str().unwrap();
    let request = json!({"operation_id":"new","tenant":tenant,"application_id":app,"scopes":["query"],
        "access_level":1,"compartments":[],"runbooks":["support"],"ttl_secs":120});
    let token = post(&first, EXCHANGE, key, &request, 200).await;
    let bearer = token["token"].as_str().unwrap();
    let mut h = axum::http::HeaderMap::new();
    h.insert("authorization", format!("Bearer {bearer}").parse().unwrap());
    let check = || crate::rest::data_plane_access(&first, &h, app, "query");
    assert!(check().await.is_ok());
    let mut policy = registration()["registration"].clone();
    policy["expires_at"] = json!(chrono::Utc::now().timestamp() + 60);
    let replace = json!({"action":"replace","application_id":app,"revision":1,"operation_id":"deadline","registration":policy});
    post(&first, MANAGE, "admin", &replace, 200).await;
    let mut late = request.clone();
    late["operation_id"] = json!("late");
    let refused = post(&first, EXCHANGE, key, &late, 403).await;
    assert!(refused.get("token").is_none());
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM application_audit WHERE tenant_id=$1 AND operation_id='late' AND event='exchange_refused_rights'")
        .bind(&tenant).fetch_one(db).await.unwrap();
    assert_eq!(count, 1);
    sqlx::query("UPDATE application_registrations SET expires_at=now()-interval '1 minute' WHERE tenant_id=$1")
        .bind(&tenant).execute(db).await.unwrap();
    assert!(check().await.is_err());
    let expired = post(&first, EXCHANGE, key, &request, 401).await;
    assert!(expired["type"].as_str().unwrap().ends_with("token-expired"));
    sqlx::query("UPDATE application_registrations SET expires_at=now()+interval '1 hour' WHERE tenant_id=$1")
        .bind(&tenant).execute(db).await.unwrap();
    assert!(check().await.is_ok());
    db.close().await;
    assert!(check().await.is_err());
}

struct AuditFixture {
    tenant: String,
    app: String,
    key: String,
    request: Value,
    a: Arc<AppState>,
    b: Arc<AppState>,
}

impl AuditFixture {
    async fn new() -> Option<Self> {
        let tenant = format!("audit-{}", uuid::Uuid::new_v4());
        let cfg = configuration(&tenant)?;
        let a = AppState::new(cfg.clone()).await.unwrap();
        let b = AppState::new_with_mcp(
            cfg,
            crate::mcp::McpSettings {
                enabled: true,
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let mut register = registration();
        register["registration"]["scopes"] = json!(["query", "mcp"]);
        let app = post(&a, MANAGE, "admin", &register, 200).await["application_id"]
            .as_str()
            .unwrap()
            .to_owned();
        let key_req = json!({"action":"issue_key","operation_id":"key","application_id":app,"expires_at":future()-60});
        let key = post(&a, MANAGE, "admin", &key_req, 200).await["key"]
            .as_str()
            .unwrap()
            .to_owned();
        let request = json!({"operation_id":"issue","tenant":tenant,"application_id":app,"scopes":["query","mcp"],
            "access_level":1,"compartments":[],"runbooks":[],"ttl_secs":120});
        Some(Self {
            tenant,
            app,
            key,
            request,
            a,
            b,
        })
    }

    fn db(&self) -> &sqlx::PgPool {
        self.a.pg_pool().unwrap()
    }

    async fn lock(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut tx = self.db().begin().await.unwrap();
        sqlx::query("SELECT 1 FROM application_registrations WHERE tenant_id=$1 AND application_id=$2 FOR UPDATE")
            .bind(&self.tenant).bind(&self.app).execute(&mut *tx).await.unwrap();
        tx
    }

    // A run crossing a five-minute boundary can have two rows. Require
    // exactly one per window and reason for each token (or failed proof).
    async fn counted_refusals(&self, event: &str) -> Vec<i64> {
        sqlx::query_scalar(
            "SELECT sum(attempt_count)::bigint FROM application_audit
            WHERE tenant_id=$1 AND event=$2 GROUP BY jti
            HAVING count(*)=count(DISTINCT refusal_window)
              AND bool_and(refusal_window=date_bin('5 minutes',recorded_at,timestamptz 'epoch'))",
        )
        .bind(&self.tenant)
        .bind(event)
        .fetch_all(self.db())
        .await
        .unwrap()
    }

    async fn counts(&self, event: &str) -> Vec<i64> {
        sqlx::query_scalar(
            "SELECT attempt_count FROM application_audit
            WHERE tenant_id=$1 AND event=$2 AND refusal_window IS NULL",
        )
        .bind(&self.tenant)
        .bind(event)
        .fetch_all(self.db())
        .await
        .unwrap()
    }
}

#[tokio::test]
async fn application_wrong_key_does_not_wait_for_registration() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let lock = f.lock().await;
    for bad in [
        format!("{}.wrong", f.key.split_once('.').unwrap().0),
        format!("key-{}.wrong", uuid::Uuid::new_v4().simple()),
    ] {
        tokio::time::timeout(
            std::time::Duration::from_secs(3),
            post(&f.b, EXCHANGE, &bad, &f.request, 401),
        )
        .await
        .expect("invalid credential waited for registration lock");
    }
    lock.rollback().await.unwrap();
}

#[tokio::test]
async fn application_key_revoked_while_waiting_cannot_issue() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let mut lock = f.lock().await;
    // The exchange may open its connection after the first look at the
    // server's sessions. Use a replica that connects later, so that the order
    // does not depend on which connections the pool already has.
    sqlx::query("SELECT count(*) FROM pg_stat_activity")
        .execute(&mut *lock)
        .await
        .unwrap();
    let late = AppState::new_with_mcp(f.b.config.clone(), f.b.mcp.settings.clone())
        .await
        .unwrap();
    let credential = post(&late, EXCHANGE, &f.key, &f.request, 401);
    let revoke = async {
        wait_for_verified_key(&mut lock).await;
        sqlx::query("UPDATE application_keys SET revoked_at=clock_timestamp() WHERE tenant_id=$1 AND application_id=$2")
          .bind(&f.tenant).bind(&f.app).execute(&mut *lock).await.unwrap();
        lock.commit().await.unwrap();
    };
    let (problem, ()) = tokio::join!(credential, revoke);
    assert!(problem["type"].as_str().unwrap().ends_with("token-revoked"));
    assert!(problem.get("token").is_none());
    post(&f.a, EXCHANGE, &f.key, &f.request, 401).await;
    assert_eq!(f.counted_refusals("exchange_refused_revoked").await, [2]);
    assert!(f.counts("token_issued").await.is_empty());
}

#[tokio::test]
async fn application_exchange_refusals_are_counted_across_replicas() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let wrong = format!("{}.wrong", f.key.split_once('.').unwrap().0);
    let send = |state: Arc<AppState>| {
        let wrong = &wrong;
        let request = &f.request;
        async move {
            for _ in 0..100 {
                let id = format!("key-{}.wrong", uuid::Uuid::new_v4().simple());
                post(&state, EXCHANGE, &id, request, 401).await;
                post(&state, EXCHANGE, wrong, request, 401).await;
            }
        }
    };
    tokio::join!(send(f.a.clone()), send(f.b.clone()));
    let mut absent = f.request.clone();
    absent["application_id"] = json!("no-such-application");
    post(&f.b, EXCHANGE, &wrong, &absent, 401).await;
    let unknown = f.counted_refusals("exchange_refused_unknown").await;
    let invalid = f.counted_refusals("exchange_refused_invalid").await;
    assert_eq!((unknown.len(), invalid.len()), (1, 1));
    assert_eq!((unknown[0], invalid[0]), (200, 200));
}

#[tokio::test]
async fn application_token_refusals_are_counted_across_replicas() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let issue = post(&f.a, EXCHANGE, &f.key, &f.request, 200).await;
    let mut other = f.request.clone();
    other["operation_id"] = json!("other");
    let second = post(&f.a, EXCHANGE, &f.key, &other, 200).await;
    let deny = json!({"action":"set_state","application_id":f.app,"state":"suspended","revision":1,"operation_id":"hold"});
    post(&f.a, MANAGE, "admin", &deny, 200).await;
    let read = |state: Arc<AppState>, token: &Value| {
        let mut headers = axum::http::HeaderMap::new();
        headers.insert(
            "authorization",
            format!("Bearer {}", token["token"].as_str().unwrap())
                .parse()
                .unwrap(),
        );
        let app = &f.app;
        async move {
            assert!(
                crate::rest::data_plane_access(&state, &headers, app, "query")
                    .await
                    .is_err()
            );
        }
    };
    for _ in 0..30 {
        tokio::join!(read(f.a.clone(), &issue), read(f.b.clone(), &issue));
    }
    read(f.b.clone(), &second).await;
    let mut totals = f.counted_refusals("token_refused_suspended").await;
    totals.sort_unstable();
    assert_eq!(totals, [1, 60]);
}

#[tokio::test]
async fn application_unavailable_store_is_distinct_from_missing_issuance() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let token = post(&f.a, EXCHANGE, &f.key, &f.request, 200).await;
    let bearer = token["token"].as_str().unwrap();
    let auth = format!("Bearer {bearer}");
    let router = crate::rest::router(f.b.clone());
    let history = || {
        router.clone().oneshot(
            Request::get("/v1/sessions/fixture")
                .header("authorization", &auth)
                .body(Body::empty())
                .unwrap(),
        )
    };
    let mut metadata = tonic::metadata::MetadataMap::new();
    metadata.insert("authorization", auth.parse().unwrap());
    assert!(
        crate::grpc_platform::data_plane_access(&f.b, &metadata, "query")
            .await
            .is_ok()
    );
    f.b.pg_pool().unwrap().close().await;
    let rest = history().await.unwrap();
    let grpc = crate::grpc_platform::data_plane_access(&f.b, &metadata, "query")
        .await
        .unwrap_err();
    let mcp = router
        .clone()
        .oneshot(
            Request::post("/mcp")
                .header("authorization", &auth)
                .header("content-type", "application/json")
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-11-25")
                .body(Body::from(
                    json!({"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(
        (rest.status().as_u16(), grpc.code(), mcp.status().as_u16()),
        (503, tonic::Code::Internal, 500)
    );
    // The audited GET cannot confirm its result. The direct access check
    // and the MCP transport still report the underlying store failure.
    assert_eq!(rest.headers()["retry-after"], "1");
    for (reply, problem) in [(rest, "overloaded"), (mcp, "storage-error")] {
        assert!(!reply.headers().contains_key("www-authenticate"));
        let body: Value =
            serde_json::from_slice(&to_bytes(reply.into_body(), 65536).await.unwrap()).unwrap();
        assert_eq!(
            body["type"],
            format!("https://munarium.ioka.io/problems/{problem}")
        );
    }
    sqlx::query("DELETE FROM access_tokens WHERE tenant_id=$1 AND jti=$2")
        .bind(&f.tenant)
        .bind(token["jti"].as_str().unwrap())
        .execute(f.db())
        .await
        .unwrap();
    assert_eq!(
        crate::grpc_platform::data_plane_access(&f.a, &metadata, "query")
            .await
            .unwrap_err()
            .code(),
        tonic::Code::Unauthenticated
    );
}

#[tokio::test]
async fn suspended_application_cannot_read_history_send_feedback_or_download_an_original() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let issue = post(&f.a, EXCHANGE, &f.key, &f.request, 200).await;
    let auth = format!("Bearer {}", issue["token"].as_str().unwrap());
    let suspend = json!({
        "action":"set_state","application_id":f.app,"state":"suspended",
        "revision":1,"operation_id":"hold"
    });
    post(&f.a, MANAGE, "admin", &suspend, 200).await;

    // A different replica must reject the previously issued grant before
    // looking up the referenced resources or writing any feedback.
    let router = crate::rest::router(f.b.clone());
    let feedback = json!({"session_id":"fixture","ordinal":1,"category":"wrong","note":"review"});
    let original = format!(
        "/v1.2/collections/fixture/originals/source/{}?index_version=v1",
        "0".repeat(64)
    );
    for (request, body) in [
        (Request::get("/v1/sessions/fixture"), Body::empty()),
        (
            Request::post("/v1/answer-feedback")
                .header("idempotency-key", "suspended-feedback")
                .header("content-type", "application/json"),
            Body::from(feedback.to_string()),
        ),
        (Request::get(original), Body::empty()),
    ] {
        let request = request.header("authorization", &auth).body(body).unwrap();
        let path = request.uri().path().to_owned();
        let response = router.clone().oneshot(request).await.unwrap();
        assert_eq!(response.status(), 401, "{path}");
        let body = to_bytes(response.into_body(), 65536).await.unwrap();
        let problem: Value = serde_json::from_slice(&body).unwrap();
        assert!(
            problem["type"]
                .as_str()
                .unwrap()
                .ends_with("application-suspended"),
            "{path}"
        );
    }
}

#[tokio::test]
async fn application_matched_key_refusals_are_counted_across_replicas() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let mut totals = Vec::new();
    for (event, change, problem) in [
        (
            "exchange_refused_suspended",
            "UPDATE application_registrations SET state='suspended' WHERE tenant_id=$1",
            "application-suspended",
        ),
        (
            "exchange_refused_expired",
            "UPDATE application_keys SET expires_at=clock_timestamp()-interval '1 minute' WHERE tenant_id=$1",
            "token-expired",
        ),
        (
            "exchange_refused_revoked",
            "UPDATE application_keys SET revoked_at=clock_timestamp() WHERE tenant_id=$1",
            "token-revoked",
        ),
    ] {
        sqlx::query(change).bind(&f.tenant).execute(f.db()).await.unwrap();
        let mut other = f.request.clone();
        other["operation_id"] = json!("different-request");
        let (first, second) = tokio::join!(
            post(&f.a, EXCHANGE, &f.key, &f.request, 401),
            post(&f.b, EXCHANGE, &f.key, &other, 401),
        );
        for response in [first, second] {
            assert!(response["type"].as_str().unwrap().ends_with(problem));
            assert!(response.get("token").is_none());
        }
        totals.push((event, f.counted_refusals(event).await));
        let records:Vec<String>=sqlx::query_scalar("SELECT row_to_json(a)::text FROM application_audit a
            WHERE tenant_id=$1 AND event=$2 AND operation_id IS NULL")
            .bind(&f.tenant).bind(event).fetch_all(f.db()).await.unwrap();
        assert!(!records.is_empty() && records.iter().all(|r|!r.contains(&f.key) && !r.contains("different-request")));
        sqlx::query("UPDATE application_registrations SET state='active' WHERE tenant_id=$1")
            .bind(&f.tenant).execute(f.db()).await.unwrap();
        sqlx::query("UPDATE application_keys SET expires_at=clock_timestamp()+interval '10 minutes' WHERE tenant_id=$1")
            .bind(&f.tenant).execute(f.db()).await.unwrap();
    }
    assert_eq!(
        totals,
        [
            ("exchange_refused_suspended", vec![2]),
            ("exchange_refused_expired", vec![2]),
            ("exchange_refused_revoked", vec![2]),
        ]
    );
    assert!(f.counts("token_issued").await.is_empty());
}

async fn wait_for_verified_key(lock: &mut sqlx::PgConnection) {
    // Observe the exact waiter on this transaction, without a timing assumption.
    tokio::time::timeout(std::time::Duration::from_secs(8),async {
            loop {
                // PostgreSQL keeps the first session list it reads for the whole
                // transaction. Drop it, or a later connection is never seen.
                sqlx::query("SELECT pg_stat_clear_snapshot()")
                  .execute(&mut *lock).await.unwrap();
                let waiting:bool=sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pg_stat_activity WHERE pg_backend_pid()=ANY(pg_blocking_pids(pid)))")
                  .fetch_one(&mut *lock).await.unwrap();
                if waiting {break;}
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        }).await.expect("verified exchange did not wait for the registration");
}

#[tokio::test]
async fn application_changed_key_digest_while_waiting_leaves_no_event() {
    let Some(f) = AuditFixture::new().await else {
        return;
    };
    let mut lock = f.lock().await;
    let credential = post(&f.b, EXCHANGE, &f.key, &f.request, 401);
    let change = async {
        wait_for_verified_key(&mut lock).await;
        sqlx::query(
            "UPDATE application_keys SET digest='changed' WHERE tenant_id=$1 AND application_id=$2",
        )
        .bind(&f.tenant)
        .bind(&f.app)
        .execute(&mut *lock)
        .await
        .unwrap();
        lock.commit().await.unwrap();
    };
    let (result, ()) = tokio::join!(credential, change);
    assert!(result.get("token").is_none());
    let count:i64=sqlx::query_scalar("SELECT count(*) FROM application_audit WHERE tenant_id=$1 AND event NOT IN ('registered','key_issued')")
        .bind(&f.tenant).fetch_one(f.db()).await.unwrap();
    assert_eq!(count, 0);
}
