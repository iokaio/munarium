// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::console_sessions::ProxySignIn;
use munarium_providers::outbound::OutboundPolicy;

pub(super) fn settings(
    mapping: &std::path::Path,
    issuer: &str,
    change: (&str, &str),
    sessions: &ConsoleSessionSettings,
) -> Result<ProxySignIn, String> {
    let values = [
        ("MUNARIUM_CONSOLE_AUTH", "oidc"),
        ("MUNARIUM_CONSOLE_PUBLIC_URL", "https://console.example"),
        ("MUNARIUM_CONSOLE_OIDC_ISSUER", issuer),
        ("MUNARIUM_CONSOLE_OIDC_AUDIENCE", "console-test"),
        (
            "MUNARIUM_CONSOLE_IDENTITY_MAP_FILE",
            mapping.to_str().unwrap(),
        ),
    ];
    crate::config::console_proxy_from_lookup(
        |key| {
            std::iter::once(&change)
                .chain(values.iter())
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        },
        sessions,
        &OutboundPolicy::plaintext_allowed(),
    )?
    .ok_or_else(|| "expected an identity provider".into())
}

#[test]
fn direct_startup_and_emergency_access() {
    let dir = tempfile::tempdir().unwrap();
    let map = dir.path().join("operators.yaml");
    std::fs::write(&map, PROXY_TEST_MAPPING).unwrap();
    let enabled = ConsoleSessionSettings::enabled();
    let configure = |key, value| settings(&map, "https://issuer.example", (key, value), &enabled);
    assert!(!configure("", "").unwrap().token_sign_in);
    assert!(
        !configure("MUNARIUM_CONSOLE_TOKEN_SIGN_IN", "disabled")
            .unwrap()
            .token_sign_in
    );
    for target in [
        "https://other.example",
        "//other.example",
        "/admin/../elsewhere",
        "/elsewhere",
        "/admin/%2fother",
    ] {
        assert_eq!(states::local_console_page(target), "/admin");
    }
    assert!(
        configure("MUNARIUM_CONSOLE_TOKEN_SIGN_IN", "enabled")
            .unwrap()
            .token_sign_in
    );
    assert!(
        configure("MUNARIUM_CONSOLE_AUTH", "proxy")
            .unwrap()
            .token_sign_in
    );
    assert!(configure("MUNARIUM_CONSOLE_PUBLIC_URL", "http://127.0.0.1:9876").is_ok());
    assert!(settings(
        &map,
        "https://issuer.example",
        ("", ""),
        &ConsoleSessionSettings::default()
    )
    .unwrap_err()
    .contains("CONSOLE_SESSIONS"));
    for (key, value) in [
        ("MUNARIUM_CONSOLE_PUBLIC_URL", ""),
        ("MUNARIUM_CONSOLE_PUBLIC_URL", "http://console.example"),
        ("MUNARIUM_CONSOLE_OIDC_ISSUER", ""),
        ("MUNARIUM_CONSOLE_OIDC_AUDIENCE", ""),
        ("MUNARIUM_CONSOLE_IDENTITY_MAP_FILE", ""),
        ("MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER", "X-Id"),
        (
            "MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL",
            "https://issuer.example/logout",
        ),
        ("MUNARIUM_CONSOLE_BOOTSTRAP", "enabled"),
        (
            "MUNARIUM_CONSOLE_OIDC_CLIENT_SECRET_REF",
            "file:missing-direct-test-secret",
        ),
    ] {
        assert!(configure(key, value).unwrap_err().contains(key), "{key}");
    }
}

#[test]
fn oidc_mode_requires_enabled_sessions() {
    let read = |mode: Option<&str>| {
        crate::config::console_proxy_from_lookup(
            |key| {
                if key == "MUNARIUM_CONSOLE_AUTH" {
                    mode.map(str::to_owned)
                } else {
                    None
                }
            },
            &ConsoleSessionSettings::default(),
            &OutboundPolicy::plaintext_allowed(),
        )
    };
    assert!(read(None).unwrap().is_none());
    assert!(read(Some("token")).unwrap().is_none());
    assert_eq!(
        read(Some("proxy")).unwrap_err(),
        "proxy sign-on requires MUNARIUM_CONSOLE_SESSIONS=enabled"
    );
    let error = read(Some("oidc")).unwrap_err();
    assert!(error.contains("MUNARIUM_CONSOLE_SESSIONS"), "{error}");
}

use axum::{body::Body, http::Request, Form, Json};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

struct AuditOutput(Arc<std::sync::Mutex<Vec<u8>>>);
impl std::io::Write for AuditOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const CALLBACK: &str = "/admin/oidc/callback";
const BINDING: &str = "__munarium_oidc";

/// The stand-in signs only after the posted verifier matches the front-channel challenge.
struct Provider {
    url: String,
    expected: Arc<std::sync::Mutex<HashMap<String, String>>>,
    servers: Vec<tokio::task::JoinHandle<()>>,
    fetches: Arc<std::sync::atomic::AtomicUsize>,
    document: Arc<std::sync::Mutex<serde_json::Value>>,
}
impl Drop for Provider {
    fn drop(&mut self) {
        for server in &self.servers {
            server.abort();
        }
    }
}
impl Provider {
    async fn start() -> Self {
        Self::serve(false).await
    }
    async fn serve(split: bool) -> Self {
        let issuer = Arc::new(Issuer::start().await);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let mut listeners = vec![listener];
        let (token_host, key_host) = if split {
            let token = tokio::net::TcpListener::bind("127.0.0.2:0").await.unwrap();
            let key = tokio::net::TcpListener::bind("127.0.0.3:0").await.unwrap();
            let hosts = (
                format!("http://{}", token.local_addr().unwrap()),
                format!("http://{}", key.local_addr().unwrap()),
            );
            listeners.extend([token, key]);
            hosts
        } else {
            (url.clone(), url.clone())
        };
        let document = Arc::new(std::sync::Mutex::new(
            json!({"issuer":url,"jwks_uri":format!("{key_host}/keys"),
            "authorization_endpoint":format!("{url}/authorize"),"token_endpoint":format!("{token_host}/token"),
            "end_session_endpoint":format!("{url}/end")}),
        ));
        let discovery = document.clone();
        let fetches = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = fetches.clone();
        let expected = Arc::new(std::sync::Mutex::new(HashMap::<String, String>::new()));
        let challenges = expected.clone();
        let origin = url.clone();
        let keys = issuer.keys.clone();
        let expected_keys = key_host.trim_start_matches("http://").to_owned();
        let expected_token = token_host.trim_start_matches("http://").to_owned();
        let app = Router::new()
            .route(
                "/.well-known/openid-configuration",
                axum::routing::get(move || {
                   counted.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                   let doc=discovery.lock().unwrap().clone();
                   async move { Json(doc) }
                }),
            )
            .route(
                "/keys",
                axum::routing::get(move |headers:HeaderMap| async move {
                    assert_eq!(headers["host"],expected_keys);
                    Json(keys)
                }),
            )
            .route(
                "/token",
                post(
                    move |headers:HeaderMap,Form(fields): Form<HashMap<String, String>>| async move {
                        assert_eq!(headers["host"],expected_token);
                        let challenge = URL_SAFE_NO_PAD
                            .encode(Sha256::digest(fields["code_verifier"].as_bytes()));
                        let nonce = challenges.lock().unwrap().remove(&challenge).unwrap();
                        // For a bound fixture code, the provider also checks which
                        // authorization request issued it before signing anything.
                        if fields["code"].strip_prefix("bound-").is_some_and(|c| c!=challenge) {
                            return Json(json!({"error":"invalid_grant"}));
                        }
                        assert_eq!(
                            fields["redirect_uri"],
                            "https://console.example/admin/oidc/callback"
                        );
                        assert_eq!(fields["grant_type"], "authorization_code");
                        if fields["code"]=="confidential" {
                            use base64::engine::general_purpose::STANDARD;
                            let encoded = STANDARD.encode("console-test:s18secretmarker%3Aone+two");
                            let expected = format!("Basic {encoded}");
                            assert!(headers["authorization"]==expected);
                            assert!(!fields.contains_key("client_secret"));
                        }else{
                            assert!(!headers.contains_key("authorization"));
                            assert_eq!(fields["client_id"], "console-test");
                        }
                        let mut claims = issuer.claims("alice");
                        claims["iss"] = json!(origin);
                        claims["nonce"] = json!(nonce);
                        match fields["code"].as_str() {
                            "nonce" => claims["nonce"] = json!("different"),
                            "issuer" => claims["iss"] = json!("https://other.example"),
                            "audience" => claims["aud"] = json!("other-client"),
                            "old" => claims["iat"] = json!(chrono::Utc::now().timestamp() - 900),
                            "expired" => {
                                claims["exp"] = json!(chrono::Utc::now().timestamp() - 900)
                            }
                            "unmapped" => claims["sub"] = json!("nobody"),
                            "view" => {
                                claims["sub"] = json!("observer");
                                claims["oid"] = json!("staff-1");
                                claims["roles"] = json!(["desk"]);
                                claims["groups"] = json!(["audit"]);
                            }
                            "provider" => return Json(json!({"error":"s18secretmarker"})),
                            _ => {}
                        }
                        let mut token = issuer.sign(&claims, "issuer-key");
                        if fields["code"] == "algorithm" {
                            token = format!(
                                "{}.{}.{}",
                                URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#),
                                "e30",
                                "AA"
                            );
                        }
                        Json(json!({"id_token":token,"access_token":"s18secretmarker"}))
                    },
                ),
            );
        let servers = listeners
            .into_iter()
            .map(|listener| {
                let app = app.clone();
                tokio::spawn(async move { axum::serve(listener, app).await.unwrap() })
            })
            .collect();
        Self {
            url,
            expected,
            servers,
            fetches,
            document,
        }
    }
    async fn begin(&self, state: &Arc<AppState>) -> (String, String) {
        let (path, cookie, _) = self.authorization(state).await;
        (path, cookie)
    }
    async fn authorization(&self, state: &Arc<AppState>) -> (String, String, String) {
        let response = visit(state, "/admin/operators", "").await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let url = reqwest::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
        assert_eq!(url.path(), "/authorize");
        let q: HashMap<_, _> = url.query_pairs().collect();
        assert_eq!(
            q["redirect_uri"],
            "https://console.example/admin/oidc/callback"
        );
        assert_eq!(q["response_type"], "code");
        assert_eq!(q["client_id"], "console-test");
        assert_eq!(q["scope"], "openid");
        assert_eq!(q["code_challenge_method"], "S256");
        assert!(!q.contains_key("code_verifier"));
        let binding = cookie_set(&response, BINDING).unwrap();
        assert_ne!(binding, q["state"]);
        assert!(set_cookies(&response).iter().any(|c| c.starts_with(BINDING)
            && c.contains("HttpOnly")
            && c.contains("SameSite=Lax")));
        self.expected
            .lock()
            .unwrap()
            .insert(q["code_challenge"].to_string(), q["nonce"].to_string());
        (
            format!("{CALLBACK}?state={}", q["state"]),
            format!("{BINDING}={binding}"),
            q["code_challenge"].to_string(),
        )
    }
}

async fn visit(state: &Arc<AppState>, path: &str, cookie: &str) -> Response {
    let (scheme_header, scheme) = crate::test_support::FORWARDED_HTTP[0];
    send(
        state,
        Request::builder()
            .uri(path)
            .header("host", "incoming.invalid")
            .header("x-forwarded-host", "other.invalid")
            .header(scheme_header, scheme)
            .header("cookie", cookie)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

async fn refused(response: Response) {
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
    assert!(cookie_set(&response, SESSION_COOKIE).is_none());
    let id = response.headers()["x-request-id"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(uuid::Uuid::parse_str(&id).is_ok());
    assert_eq!(response.headers()["cache-control"], "no-store");
    assert_eq!(response.headers()["referrer-policy"], "no-referrer");
    let body = body_string(response).await;
    assert!(body.contains("Sign-in failed") && body.contains(&id));
    assert!(!body.contains("s18secretmarker") && !body.contains("nobody"));
    assert!(!body.contains("oauth2/") && !body.contains("token=1"));
    let issues =
        page_harness::page_failures(&page_harness::Case::page(CALLBACK).status(401), 401, &body);
    assert!(issues.is_empty(), "{issues:?}");
}

fn verifier(provider: &Provider) -> crate::console_oidc::Verifier {
    let mut v = crate::console_oidc::Verifier::new(
        provider.url.clone(),
        "console-test".into(),
        None,
        &OutboundPolicy::plaintext_allowed(),
    )
    .unwrap();
    v.enable_direct().unwrap();
    v
}

#[tokio::test]
async fn direct_split_discovery() {
    let p = Provider::serve(true).await;
    let v = verifier(&p);
    assert_eq!(
        v.end_session().await.unwrap().as_str(),
        format!("{}/end", p.url)
    );
}

#[tokio::test]
async fn direct_discovery_shared() {
    let p = Provider::start().await;
    let v = verifier(&p);
    let (a, b, c) = tokio::join!(v.end_session(), v.end_session(), v.end_session());
    assert!(a.is_some() && a == b && b == c);
    p.document.lock().unwrap()["end_session_endpoint"] = json!(format!("{}/new-end", p.url));
    assert_eq!(v.end_session().await, a);
    v.expire_discovery().await;
    assert_eq!(v.end_session().await.unwrap().path(), "/new-end");
    assert_eq!(p.fetches.load(std::sync::atomic::Ordering::Relaxed), 2);
}

#[tokio::test]
async fn direct_discovery_failure() {
    let p = Provider::start().await;
    let v = verifier(&p);
    p.document.lock().unwrap()["issuer"] = json!("https://other.example");
    assert!(v.end_session().await.is_none());
    p.document.lock().unwrap()["issuer"] = json!(p.url);
    assert!(v.end_session().await.is_none());
    assert_eq!(p.fetches.load(std::sync::atomic::Ordering::Relaxed), 1);
    v.expire_discovery().await;
    assert!(v.end_session().await.is_some());
    assert_eq!(p.fetches.load(std::sync::atomic::Ordering::Relaxed), 2);
    for field in [
        "authorization_endpoint",
        "token_endpoint",
        "jwks_uri",
        "end_session_endpoint",
    ] {
        let original = p.document.lock().unwrap()[field].clone();
        for disallowed in [
            "http://identity.internal/path",
            "ftp://identity.internal/path",
        ] {
            p.document.lock().unwrap()[field] = json!(disallowed);
            v.expire_discovery().await;
            assert!(v.end_session().await.is_none(), "{field}");
        }
        p.document.lock().unwrap()[field] = original;
    }
}

#[tokio::test]
async fn direct_console_postgres() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("Direct OIDC PostgreSQL check SKIPPED: MUNARIUM_TEST_DATABASE_URL unset");
        return;
    };
    let provider = Provider::serve(true).await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("operators.yaml");
    let tenant = test_fleet();
    let map = PROXY_TEST_MAPPING.replace("s06-a", &tenant);
    std::fs::write(&path, &map).unwrap();
    let mut cfg = test_config(static_auth());
    cfg.store = StoreKind::Postgres;
    cfg.database_url = Some(url);
    let replica = || {
        let sessions = ConsoleSessionSettings::enabled();
        let auth = settings(&path, &provider.url, ("", ""), &sessions).unwrap();
        AppState::new_with_console_proxy(cfg.clone(), sessions, auth)
    };
    // Keep the state alive to distinguish explicit rollback from dropping
    // the last sender on the error path. Check a disabled and an unreadable fleet.
    for unreadable in [false, true] {
        let failed = replica().await.unwrap();
        failed.fleet.set_environment(&tenant);
        if unreadable {
            failed.pg_pool().unwrap().close().await;
        }
        let error = failed.check_console_startup().await.unwrap_err();
        assert_eq!(
            error
                .to_string()
                .contains("console identity sign-on requires the enabled console fleet mode"),
            !unreadable
        );
        tokio::time::timeout(
            std::time::Duration::from_secs(2),
            failed.interactions_tx.closed(),
        )
        .await
        .expect("writer survived failed console startup");
    }
    let a = replica().await.unwrap();
    let b = replica().await.unwrap();
    for state in [&a, &b] {
        state.fleet.set_environment(&tenant);
    }
    let pool = a.pg_pool().unwrap();
    sqlx::query("INSERT INTO console_fleet_mode (environment_id,mode,epoch,changed_by) VALUES ($1,'enabled',0,'test')")
        .bind(&tenant).execute(pool).await.unwrap();
    a.check_console_startup().await.unwrap();
    assert!(!a.interactions_tx.is_closed());
    let output = Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    let writer = output.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(move || AuditOutput(writer.clone()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    {
        use crate::test_support::certs::RunPki;
        use crate::test_support::stubs::{Reply, Stub, Transport};
        let pki = RunPki::generate();
        let issuer = Stub::start(&pki, Transport::Tls).await;
        let http = Stub::start(&pki, Transport::Plaintext).await;
        let sessions = ConsoleSessionSettings::enabled();
        let mut auth = settings(&path, &issuer.url(), ("", ""), &sessions).unwrap();
        let trusted = OutboundPolicy::plaintext_allowed()
            .with_bundle_pem(pki.ca_pem().as_bytes())
            .unwrap();
        auth.verifier =
            crate::console_oidc::Verifier::new(issuer.url(), "console-test".into(), None, &trusted)
                .unwrap();
        auth.verifier.enable_direct().unwrap();
        let checked = AppState::new_with_console_proxy(cfg.clone(), sessions, auth)
            .await
            .unwrap();
        checked.fleet.set_environment(&tenant);
        for field in [
            "authorization_endpoint",
            "token_endpoint",
            "jwks_uri",
            "end_session_endpoint",
        ] {
            let mut doc = json!({"issuer":issuer.url(),"jwks_uri":"https://keys.example/keys",
                "authorization_endpoint":"https://login.example/authorize","token_endpoint":"https://token.example/token"});
            doc[field] = json!(http.url());
            issuer.set(
                "GET",
                "/.well-known/openid-configuration",
                Reply::Json(200, doc),
            );
            refused(visit(&checked, "/admin", "").await).await;
            checked
                .console
                .proxy
                .as_ref()
                .unwrap()
                .verifier
                .expire_discovery()
                .await;
        }
        assert_eq!(issuer.seen().len(), 4);
        assert!(http.seen().is_empty());
    }
    let disabled = visit(&a, "/admin/login?token=1", "").await;
    assert_eq!(disabled.status(), StatusCode::SEE_OTHER);
    let auth = a.console.proxy.as_ref().unwrap();
    for outside in ["//other.example", "/admin/../other"] {
        let start =
            crate::dashboard::direct::begin(&a, auth, auth.direct.as_ref().unwrap(), outside).await;
        let location = reqwest::Url::parse(start.headers()["location"].to_str().unwrap()).unwrap();
        let q: HashMap<_, _> = location.query_pairs().collect();
        let stored: String =
            sqlx::query_scalar("SELECT page FROM console_oidc_attempts WHERE state_hash=$1")
                .bind(URL_SAFE_NO_PAD.encode(Sha256::digest(q["state"].as_bytes())))
                .fetch_one(pool)
                .await
                .unwrap();
        assert_eq!(stored, "/admin");
    }
    let (expiry, binding) = provider.begin(&a).await;
    let state = expiry.split_once("state=").unwrap().1;
    let digest = URL_SAFE_NO_PAD.encode(Sha256::digest(state.as_bytes()));
    let ttl: f64 = sqlx::query_scalar(
        "SELECT EXTRACT(epoch FROM expires_at-now())::float8
           FROM console_oidc_attempts WHERE state_hash=$1",
    )
    .bind(&digest)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(ttl > 60. && ttl <= 300.);
    sqlx::query("UPDATE console_oidc_attempts SET expires_at=now() WHERE state_hash=$1")
        .bind(&digest)
        .execute(pool)
        .await
        .unwrap();
    refused(visit(&b, &format!("{expiry}&code=expired"), &binding).await).await;
    for path in [
        CALLBACK,
        "/admin/oidc/callback?state=unknown&code=s18secretmarker",
    ] {
        refused(visit(&a, path, "").await).await;
    }
    let (path_a, cookie, first_challenge) = provider.authorization(&a).await;
    let (second, second_binding) = provider.begin(&b).await;
    refused(
        visit(
            &a,
            &format!("{second}&code=bound-{first_challenge}"),
            &second_binding,
        )
        .await,
    )
    .await;
    refused(visit(&b, &format!("{path_a}&code=valid"), "__munarium_oidc=other").await).await;
    refused(visit(&a, &format!("{path_a}&error=s18secretmarker"), &cookie).await).await;
    for code in [
        "nonce",
        "issuer",
        "audience",
        "algorithm",
        "expired",
        "old",
        "unmapped",
        "provider",
    ] {
        let (callback, binding) = provider.begin(&a).await;
        refused(visit(&b, &format!("{callback}&code={code}"), &binding).await).await;
    }
    let (callback, binding, challenge) = provider.authorization(&a).await;
    let cleaned: bool = sqlx::query_scalar(
        "SELECT NOT EXISTS(SELECT FROM console_oidc_attempts WHERE state_hash=$1)",
    )
    .bind(&digest)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(cleaned);
    let path_ok = format!("{callback}&code=bound-{challenge}");
    let prior = crate::console_sessions::random_hex64();
    let binding = format!("{binding}; {}", session_cookie(&prior));
    let (left, right) = tokio::join!(visit(&a, &path_ok, &binding), visit(&b, &path_ok, &binding));
    let (accepted, other) = if left.status() == StatusCode::OK {
        (left, right)
    } else {
        (right, left)
    };
    refused(other).await;
    assert_eq!(accepted.status(), StatusCode::OK);
    let handle = cookie_set(&accepted, SESSION_COOKIE).unwrap();
    assert_ne!(handle, prior);
    assert_eq!(
        visit(&b, "/admin", &session_cookie(&prior)).await.status(),
        StatusCode::SEE_OTHER
    );
    let body = body_string(accepted).await;
    assert!(body.contains("href=\"/admin/operators\""));
    let issues = page_harness::page_failures(&page_harness::Case::page(CALLBACK), 200, &body);
    assert!(issues.is_empty(), "{issues:?}");
    let cookie = session_cookie(&handle);
    assert_eq!(
        visit(&b, "/admin/operators", &cookie).await.status(),
        StatusCode::OK
    );
    let settings_page = body_string(visit(&b, "/admin/settings", &cookie).await).await;
    for (name, value) in [
        ("CONSOLE_AUTH", "oidc"),
        ("CONSOLE_TOKEN_SIGN_IN", "disabled"),
    ] {
        assert!(settings_page.contains(&format!(
            r#"MUNARIUM_{name}</code></td><td data-label="Effective value">{value}</td>"#
        )));
    }
    std::fs::write(&path, "version: 1\noperators: []\n").unwrap();
    refused(visit(&a, "/admin/operators", &cookie).await).await;
    std::fs::write(&path, &map).unwrap();
    let direct_signins: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM console_actions a JOIN console_oidc_actions d USING (tenant_id,id)
         WHERE a.tenant_id=$1 AND a.action='sign-in' AND a.outcome='ok'",
    )
    .bind(&tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(direct_signins, 1);
    let rows = crate::console_sessions::list(&a, &tenant).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].auth_kind, "oidc");
    assert!(
        crate::console_sessions::revoke_if_unrevoked(&b, &tenant, &rows[0].session_id)
            .await
            .unwrap()
    );
    assert_ne!(visit(&a, "/admin", &cookie).await.status(), StatusCode::OK);
    let (callback, binding) = provider.begin(&b).await;
    let accepted = visit(&a, &format!("{callback}&code=view"), &binding).await;
    let new_handle = cookie_set(&accepted, SESSION_COOKIE).unwrap();
    assert_ne!(handle, new_handle);
    let cookie = session_cookie(&new_handle);
    let page = body_string(visit(&b, "/admin/operators", &cookie).await).await;
    assert!(page.contains("observer"));
    assert!(page.contains("view-only"));
    let write = post_with_cookie(&b, "/admin/tokens/issue", &cookie, "").await;
    assert_eq!(write.status(), StatusCode::FORBIDDEN);
    assert!(body_string(write).await.contains("read-only"));
    // Direct sign-in retains the verified identity inputs. The map is live
    // on both replicas even when the browser keeps the original handle.
    let custom = selector_grants(&tenant);
    std::fs::write(&path, &custom).unwrap();
    assert_eq!(
        visit(&b, "/admin/operators", &cookie).await.status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        visit(&a, "/admin/audit", &cookie).await.status(),
        StatusCode::OK
    );
    assert_eq!(
        post_with_cookie(&b, "/admin/tokens/issue", &cookie, "")
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    for url in ["/admin/tokens", "/admin/traffic", "/admin/sessions"] {
        assert_eq!(
            visit(&a, url, &cookie).await.status(),
            StatusCode::OK,
            "{url}"
        );
    }
    // A group outside the sign-in snapshot cannot grant a new page.
    assert_eq!(
        visit(&b, "/admin/settings", &cookie).await.status(),
        StatusCode::FORBIDDEN
    );
    for (role, can_write) in [("mgmt", true), ("view", false)] {
        std::fs::write(
            &path,
            map.replace("server: view", &format!("server: {role}")),
        )
        .unwrap();
        let response = visit(&a, "/admin/operators", &cookie).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            body_string(response).await.contains("view-only"),
            !can_write
        );
        let sessions = crate::console_sessions::list(&b, &tenant).await.unwrap();
        let active = sessions
            .iter()
            .find(|s| s.subject.as_deref() == Some("observer"))
            .unwrap();
        assert_eq!(active.role, role);
    }
    std::fs::write(&path, &map).unwrap();
    let csrf = page
        .split_once("name=\"_csrf\" value=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let secret = dir.path().join("secret");
    std::fs::write(&secret, "s18secretmarker:one two").unwrap();
    let sessions = ConsoleSessionSettings::enabled();
    let auth = settings(
        &path,
        &provider.url,
        (
            "MUNARIUM_CONSOLE_OIDC_CLIENT_SECRET_REF",
            &format!("file:{}", secret.display()),
        ),
        &sessions,
    )
    .unwrap();
    let confidential = AppState::new_with_console_proxy(cfg.clone(), sessions, auth)
        .await
        .unwrap();
    confidential.fleet.set_environment(&tenant);
    let (extra, extra_binding) = provider.begin(&confidential).await;
    let extra = visit(
        &confidential,
        &format!("{extra}&code=confidential"),
        &extra_binding,
    )
    .await;
    let extra_cookie = session_cookie(&cookie_set(&extra, SESSION_COOKIE).unwrap());
    let extra_page = body_string(visit(&a, "/admin/operators", &extra_cookie).await).await;
    let extra_csrf = extra_page
        .split_once("name=\"_csrf\" value=\"")
        .unwrap()
        .1
        .split('"')
        .next()
        .unwrap();
    let end = post_with_cookie(
        &a,
        "/admin/logout",
        &extra_cookie,
        &format!("_csrf={extra_csrf}"),
    )
    .await;
    assert_eq!(end.headers()["location"], format!("{}/end", provider.url));
    assert_ne!(
        visit(&b, "/admin", &extra_cookie).await.status(),
        StatusCode::OK
    );
    let sessions = ConsoleSessionSettings::enabled();
    let auth = settings(
        &path,
        &provider.url,
        ("MUNARIUM_CONSOLE_TOKEN_SIGN_IN", "enabled"),
        &sessions,
    )
    .unwrap();
    let emergency = AppState::new_with_console_proxy(cfg.clone(), sessions, auth)
        .await
        .unwrap();
    emergency.fleet.set_environment(&tenant);
    let form = visit(&emergency, "/admin/login?token=1", "").await;
    assert_eq!(form.status(), StatusCode::OK);
    assert!(body_string(form)
        .await
        .contains("break-glass token sign-in"));
    let result = proxy_request(
        &emergency,
        "/admin/login?token=1",
        None,
        None,
        Some("token=m"),
    )
    .await;
    assert!(cookie_set(&result, SESSION_COOKIE).is_some());

    full_table(&a, &b, &tenant).await;
    assert_eq!(
        provider.fetches.load(std::sync::atomic::Ordering::Relaxed),
        3
    );
    // The independent emergency replica has no cached discovery document.
    // Its local session must still end when the provider is down.
    drop(provider);
    let out = post_with_cookie(
        &emergency,
        "/admin/logout",
        &cookie,
        &format!("_csrf={csrf}"),
    )
    .await;
    assert_eq!(out.status(), StatusCode::SEE_OTHER);
    assert_eq!(cookie_set(&out, SESSION_COOKIE).as_deref(), Some(""));
    assert_eq!(out.headers()["location"], "/");
    assert_eq!(
        visit(&a, "/admin", &cookie).await.status(),
        StatusCode::SEE_OTHER
    );
    refused(visit(&emergency, "/admin", &cookie).await).await;
    let signed_out = visit(&b, "/", "").await;
    let html = body_string(signed_out).await;
    assert!(html.contains("Sign in again"));
    let issues = page_harness::page_failures(&page_harness::Case::page("/"), 200, &html);
    assert!(issues.is_empty(), "{issues:?}");
    let logs = String::from_utf8(output.lock().unwrap().clone()).unwrap();
    for reason in [
        "invalid_state",
        "wrong_browser",
        "attempt_reused",
        "attempt_expired",
        "provider_error",
        "wrong_nonce",
        "wrong_issuer",
        "wrong_audience",
        "wrong_algorithm",
        "token_expired",
        "token_age",
        "operator_not_mapped",
        "provider_unavailable",
    ] {
        assert!(
            logs.lines()
                .any(|line| line.contains(reason) && line.contains("request_id")),
            "missing diagnostic {reason}"
        );
    }
    emergency.pg_pool().unwrap().close().await;
    let unavailable = visit(&emergency, "/admin", &cookie).await;
    assert_eq!(unavailable.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(body_string(unavailable)
        .await
        .contains("The console session could not be checked"));
    for marker in [
        "s18secretmarker",
        "nobody",
        state,
        &handle,
        &new_handle,
        &challenge,
        &first_challenge,
    ] {
        assert!(!logs.contains(marker));
        let persisted:bool=sqlx::query_scalar("SELECT EXISTS(SELECT FROM console_actions a WHERE tenant_id=$1 AND strpos(to_jsonb(a)::text,$2)>0)")
            .bind(&tenant).bind(marker).fetch_one(pool).await.unwrap();
        assert!(!persisted);
    }
}

// Use only the disposable test database. Earlier attempts retain their
// normal lifetime. Give the known rows earlier, distinct expiry times.
async fn full_table(a: &Arc<AppState>, b: &Arc<AppState>, tenant: &str) {
    let pool = a.pg_pool().unwrap();
    sqlx::query(
        "INSERT INTO console_oidc_attempts(state_hash,browser_hash,registration,page,expires_at,nonce,verifier)
         SELECT $1 || n, 'fixture', $1, '/admin', now() + interval '90 seconds' + n * interval '1 millisecond', 'n','v'
         FROM generate_series(1, 20000 - (SELECT count(*) FROM console_oidc_attempts)) AS n",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .unwrap();
    let start = std::time::Instant::now();
    let single = visit(a, "/admin", "").await;
    let elapsed = start.elapsed();
    let mut hashes = Vec::new();
    let state_digest = |response: &Response| {
        let url = reqwest::Url::parse(response.headers()["location"].to_str().unwrap()).unwrap();
        let state = url.query_pairs().find(|(k, _)| k == "state").unwrap().1;
        URL_SAFE_NO_PAD.encode(Sha256::digest(state.as_bytes()))
    };
    assert_eq!(single.status(), StatusCode::SEE_OTHER);
    hashes.push(state_digest(&single));
    let after_one: (i64, bool, bool) = sqlx::query_as(
        "SELECT count(*), bool_or(state_hash = $1), bool_or(state_hash = $2)
           FROM console_oidc_attempts",
    )
    .bind(&hashes[0])
    .bind(format!("{tenant}1"))
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(after_one, (20_000, true, false));
    let mut jobs = tokio::task::JoinSet::new();
    let gate = Arc::new(tokio::sync::Barrier::new(21));
    for i in 0..20 {
        let replica = if i % 2 == 0 { a.clone() } else { b.clone() };
        let wait = gate.clone();
        jobs.spawn(async move {
            wait.wait().await;
            visit(&replica, "/admin", "").await
        });
    }
    let start = std::time::Instant::now();
    gate.wait().await;
    let mut admitted = 0;
    while let Some(done) = jobs.join_next().await {
        let response = done.unwrap();
        if response.status() == StatusCode::SEE_OTHER {
            hashes.push(state_digest(&response));
            admitted += 1;
        }
    }
    eprintln!(
        "Full table, one start {elapsed:?}, twenty concurrent starts {:?}, admitted {admitted}/20",
        start.elapsed()
    );
    let total: i64 = sqlx::query_scalar("SELECT count(*) FROM console_oidc_attempts")
        .fetch_one(pool)
        .await
        .unwrap();
    let saved: i64 =
        sqlx::query_scalar("SELECT count(*) FROM console_oidc_attempts WHERE state_hash=ANY($1)")
            .bind(&hashes)
            .fetch_one(pool)
            .await
            .unwrap();
    assert_eq!(saved, 21);
    let survivors:Vec<String>=sqlx::query_scalar(
        "SELECT state_hash FROM console_oidc_attempts WHERE registration=$1 ORDER BY expires_at LIMIT 1")
        .bind(tenant).fetch_all(pool).await.unwrap();
    sqlx::query("DELETE FROM console_oidc_attempts WHERE registration=$1")
        .bind(tenant)
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(admitted, 20);
    assert_eq!(total, 20000);
    assert_eq!(survivors, vec![format!("{tenant}22")]);
}
