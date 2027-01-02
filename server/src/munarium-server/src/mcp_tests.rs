// SPDX-License-Identifier: Apache-2.0
//! ClearView MCP qualification tests (`docs/design/mcp-analysis.md` §8).
//!
//! The memory-store tests run everywhere: default-off routing (MCP-RULE-6),
//! settings validation, entry authority (A1-T1), protocol fixtures for both
//! revisions (A3-T1), the compiled table (§6), the memory-only A6 refusal and
//! the candidate's token lifetime parsing and issuance (A7-T1).
//! The PostgreSQL tests need `MUNARIUM_TEST_DATABASE_URL` and skip loudly
//! without it: the six-tool suite with native parity (A5-T1/A5-T4), session
//! authority, durable admission under injected faults (A6-T1/A6-T2),
//! generation opt-in with a recording provider (A2-T1), allowances under
//! retries and concurrency (A8/A9), interrupted-call recovery across two
//! `AppState`s over one database (A5-T5), the default-off rollback (A5-T3)
//! and broker renewal and reconnection across instances (A7-T1). Every
//! fixture is fictional.
use super::*;
use crate::config::{AuthMode, Config, DocIntelConfig, SourceStoreConfig, StoreKind};
use axum::body::to_bytes;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use tower::ServiceExt;

const SECRET: &[u8] = b"mcp-test-secret-0123456789abcdef";
const RW: &str = "mcp-test-rw";

#[path = "transcript_access_tests.rs"]
mod transcript_access;
#[path = "turn_access_tests.rs"]
mod turn_access;

#[cfg(feature = "code-mode")]
#[path = "mcp_compute_tests.rs"]
mod compute_tests;

fn config(database_url: Option<String>, tenant: &str, instance: &str) -> Config {
    Config {
        http_addr: "127.0.0.1:0".into(),
        grpc_addr: None,
        ops_addr: "127.0.0.1:0".into(),
        store: if database_url.is_some() {
            StoreKind::Postgres
        } else {
            StoreKind::Memory
        },
        source_store: SourceStoreConfig::Mem,
        database_url,
        platform: None,
        auth: AuthMode::Static(vec![(
            RW.into(),
            tenant.into(),
            crate::config::StaticRole::Rw,
        )]),
        shutdown_grace_secs: 1,
        token_keys: Default::default(),
        token_secret: Some(SECRET.to_vec()),
        token_ttl_secs: 3600,
        require_uid: false,
        interaction_body_max: 32768,
        token_revocation_check: true,
        matrix_base_url: None,
        matrix_management: Default::default(),
        matrix_admin_url: None,
        outbound: munarium_providers::outbound::OutboundPolicy::plaintext_allowed(),
        max_concurrency: 16,
        db_max_conns: 6,
        idempotency_ttl_secs: 86400,
        replica_count: 1,
        registry_ttl_secs: 15,
        session_idle_ttl_secs: 0,
        evidence_purge_interval_secs: 0,
        managed_provider_diagnostics: false,
        max_tokens: munarium_api_types::MaxTokensBudgets::default(),
        instance_id: instance.into(),
        doc_intel: DocIntelConfig::None,
    }
}

fn enabled() -> McpSettings {
    McpSettings {
        enabled: true,
        ..Default::default()
    }
}

fn token(tenant: &str, uid: &str, level: i32, scopes: &[&str], rb: Option<&[&str]>) -> String {
    munarium_access::issue(
        SECRET,
        uid,
        tenant,
        level,
        Vec::new(),
        scopes.iter().map(|s| s.to_string()).collect(),
        rb.map(|r| r.iter().map(|s| s.to_string()).collect()),
        3600,
        format!("tok-{}", uuid::Uuid::new_v4().simple()),
    )
    .unwrap()
    .0
}

fn expired(tenant: &str, uid: &str) -> String {
    let now = chrono::Utc::now().timestamp();
    munarium_access::mint(
        SECRET,
        &munarium_access::AccessClaims {
            sub: uid.into(),
            ten: tenant.into(),
            lvl: 0,
            cmp: vec![],
            scopes: vec!["mcp".into(), "query".into()],
            rb: None,
            mcp_sets: None,
            jti: "tok-expired".into(),
            iat: now - 7200,
            exp: now - 3600,
        },
    )
    .unwrap()
}

/// A modern (2026-07-28) request body.
fn modern(method: &str, params: Value) -> Value {
    let mut params = if params.is_object() {
        params
    } else {
        json!({})
    };
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion": MODERN,
        "io.modelcontextprotocol/clientCapabilities": {},
        "io.modelcontextprotocol/clientInfo": {"name": "mcp-test-client", "version": "0"},
    });
    json!({"jsonrpc": "2.0", "id": 7, "method": method, "params": params})
}

struct Reply {
    bytes: axum::body::Bytes,
    status: u16,
    headers: axum::http::HeaderMap,
    body: Value,
}

fn is_html(headers: &axum::http::HeaderMap) -> bool {
    headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("text/html"))
}

impl Reply {
    fn html_bytes(&self) -> &[u8] {
        assert!(is_html(&self.headers), "expected an HTML console page");
        &self.bytes
    }
}

async fn send_raw(
    router: &axum::Router,
    method: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Reply {
    send_at(router, "/mcp", method, token, headers, body).await
}

async fn send_at(
    router: &axum::Router,
    path: &str,
    method: &str,
    token: Option<&str>,
    headers: &[(&str, &str)],
    body: Vec<u8>,
) -> Reply {
    let mut b = axum::http::Request::builder().method(method).uri(path);
    if let Some(t) = token {
        b = b.header("authorization", format!("Bearer {t}"));
    }
    for (k, v) in headers {
        b = b.header(*k, *v);
    }
    let resp = router
        .clone()
        .oneshot(b.body(axum::body::Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 64 * 1024 * 1024).await.unwrap();
    // The console tests read the HTML pages as bytes.
    let body = if bytes.is_empty() || is_html(&headers) {
        Value::Null
    } else {
        // A literal object key can look like serde_json's private number marker.
        serde_json::from_slice::<munarium_api_types::json::LiteralValue>(&bytes)
            .unwrap_or_else(|e| {
                panic!(
                    "invalid MCP JSON (HTTP {status}, content type {:?}) at line {}, column {}",
                    headers.get("content-type"),
                    e.line(),
                    e.column()
                )
            })
            .0
    };
    Reply {
        status,
        headers,
        body,
        bytes,
    }
}

const JSON_HEADERS: &[(&str, &str)] = &[
    ("content-type", "application/json"),
    ("accept", "application/json, text/event-stream"),
];

/// A modern request with matching headers.
async fn rpc(router: &axum::Router, token: &str, method: &str, params: Value) -> Reply {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut headers: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    headers.push(("mcp-protocol-version", MODERN));
    headers.push(("mcp-method", method));
    if method == "tools/call" {
        headers.push(("mcp-name", &name));
    }
    send_raw(
        router,
        "POST",
        Some(token),
        &headers,
        serde_json::to_vec(&modern(method, params)).unwrap(),
    )
    .await
}

/// A legacy (2025-11-25) request after the handshake.
async fn legacy(router: &axum::Router, token: &str, method: &str, params: Value) -> Reply {
    let mut headers: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    headers.push(("mcp-protocol-version", LEGACY));
    send_raw(
        router,
        "POST",
        Some(token),
        &headers,
        serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": "l-1", "method": method, "params": params}),
        )
        .unwrap(),
    )
    .await
}

/// `tools/call` -> the tool result object.
async fn tool(router: &axum::Router, token: &str, name: &str, args: Value) -> Value {
    let r = rpc(
        router,
        token,
        "tools/call",
        json!({"name": name, "arguments": args}),
    )
    .await;
    assert_eq!(r.status, 200, "{name}: {}", r.body);
    r.body["result"].clone()
}

fn tool_names(list: &Reply) -> Vec<String> {
    list.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap().to_string())
        .collect()
}

fn problem_slug(result: &Value) -> String {
    assert_eq!(result["isError"], true, "expected a tool error: {result}");
    result["_meta"][crate::mcp_tools::PROBLEM_SLUG]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

fn key(id: &str, secs: i64) -> Value {
    json!({
        "id": id,
        "expires_at": (chrono::Utc::now() + chrono::Duration::seconds(secs))
            .to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    })
}

fn fresh_key() -> Value {
    key(&format!("k{}", uuid::Uuid::new_v4().simple()), 3600)
}

fn counter(state: &AppState, name: &str, needle: &str) -> u64 {
    state.metrics.counter_sum(name, needle)
}

// ===========================================================================
// memory store: routing, settings, entry, protocol, catalog
// ===========================================================================

async fn mem_state(settings: McpSettings) -> Arc<AppState> {
    AppState::new_with_mcp(config(None, "tenant-m", "mcp-mem"), settings)
        .await
        .unwrap()
}

/// MCP-RULE-6 / COMPAT-T4: installation alone never enables MCP. With the
/// switch unset there is no `/mcp` route on any method, and the native
/// surface answers exactly as before.
#[tokio::test]
async fn default_off_registers_no_route() {
    let state = mem_state(McpSettings::default()).await;
    let router = crate::rest::router(state.clone());
    let t = token("tenant-m", "u", 0, &["mcp", "query"], None);
    for method in ["POST", "GET", "DELETE"] {
        let r = send_raw(&router, method, Some(&t), JSON_HEADERS, b"{}".to_vec()).await;
        assert_eq!(r.status, 404, "{method} /mcp must not exist when disabled");
    }
    let health = router
        .clone()
        .oneshot(
            axum::http::Request::get("/healthz")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health.status(), 200);
    assert_eq!(counter(&state, "munarium_mcp_requests_total", ""), 0);
}

#[tokio::test]
async fn larger_mcp_body_is_authenticated_and_charged_at_the_configured_limit() {
    let token = token("tenant-m", "u", 0, &["mcp", "query"], None);
    for (settings, cap) in [
        (enabled(), 4_194_304usize),
        (
            McpSettings {
                input_max_bytes: 1_048_576,
                ..enabled()
            },
            1_048_576,
        ),
    ] {
        let state = mem_state(settings).await;
        let router = crate::rest::router(state.clone());
        let mut headers = JSON_HEADERS.to_vec();
        headers.extend([
            ("mcp-protocol-version", MODERN),
            ("mcp-method", "server/discover"),
        ]);
        let mut body = serde_json::to_vec(&modern("server/discover", json!({}))).unwrap();
        body.resize(cap, b' ');
        let exactly = send_raw(&router, "POST", Some(&token), &headers, body.clone()).await;
        assert_eq!(exactly.status, 200, "{}", exactly.body);
        if cap > crate::body_budget::SMALL {
            let peak = state.memory.peak.load(std::sync::atomic::Ordering::Relaxed);
            assert!(
                peak >= (2 * cap) as u64,
                "charged {peak} for input and parse of {cap}"
            );
        }
        body.push(b' ');
        let too_big = send_raw(&router, "POST", Some(&token), &headers, body).await;
        assert_eq!(too_big.status, 413);
        let message = too_big.body.to_string();
        assert!(
            message.contains("mcp.input_bytes") && message.contains(&cap.to_string()),
            "{message}"
        );
        let _held = state.memory.reserve(state.memory.limit as usize).unwrap();
        for (auth, status) in [(false, 401), (true, 503)] {
            if auth && cap <= 2_097_152 {
                continue;
            }
            let mut req = axum::http::Request::post("/mcp").header("content-length", cap);
            for &(name, value) in &headers {
                req = req.header(name, value);
            }
            if auth {
                req = req.header("authorization", format!("Bearer {token}"));
            }
            let unread = axum::body::Body::from_stream(tokio_stream::iter(std::iter::from_fn(
                || -> Option<Result<bytes::Bytes, std::io::Error>> {
                    panic!("MCP read a refused body")
                },
            )));
            assert_eq!(
                router
                    .clone()
                    .oneshot(req.body(unread).unwrap())
                    .await
                    .unwrap()
                    .status(),
                status
            );
        }
    }
}

#[test]
fn settings_default_off_and_validate() {
    let none = McpSettings::from_lookup(|_| None).unwrap();
    assert!(!none.enabled && !none.paid_tools);
    assert_eq!(none.execution, Execution::Enabled);
    assert_eq!(none.result_max_bytes, 262_144);
    assert_eq!(none.input_max_bytes, 4_194_304);
    for n in [1024, 1_048_576, 2_097_152, 4_194_304] {
        let settings = McpSettings::from_lookup(|k| {
            (k == "MUNARIUM_MCP_INPUT_MAX_BYTES").then(|| n.to_string())
        })
        .unwrap();
        assert_eq!(settings.input_max_bytes, n);
    }
    for n in [1023, 4_194_305] {
        let message = McpSettings::from_lookup(|k| {
            (k == "MUNARIUM_MCP_INPUT_MAX_BYTES").then(|| n.to_string())
        })
        .err()
        .unwrap();
        assert!(message.contains("MUNARIUM_MCP_INPUT_MAX_BYTES"));
    }
    assert!(none.generation.is_empty());
    let bad = |k: &'static str, v: &'static str| {
        McpSettings::from_lookup(move |key| (key == k).then(|| v.to_string())).is_err()
    };
    assert!(bad("MUNARIUM_MCP", "on"));
    assert!(bad("MUNARIUM_MCP_PAID_TOOLS", "yes"));
    assert!(bad("MUNARIUM_MCP_EXECUTION", "paused"));
    assert!(bad("MUNARIUM_MCP_RESULT_MAX_BYTES", "12"));
    assert!(bad("MUNARIUM_MCP_ALLOWED_ORIGINS", "https://a.example/"));
    assert!(bad("MUNARIUM_MCP_ALLOWED_ORIGINS", "a.example"));
    assert!(bad(
        "MUNARIUM_MCP_GENERATION_POLICY",
        "/nonexistent/policy.json"
    ));
    assert!(bad("MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS", "60"));
    for value in ["0", "301", "-1", "15s"] {
        assert!(bad("MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS", value));
    }
    let on = McpSettings::from_lookup(|k| match k {
        "MUNARIUM_MCP" => Some("enabled".into()),
        "MUNARIUM_MCP_EXECUTION" => Some("recovery-only".into()),
        "MUNARIUM_MCP_ALLOWED_ORIGINS" => Some("https://a.example, http://b.example:8080".into()),
        _ => None,
    })
    .unwrap();
    assert!(on.enabled);
    assert_eq!(on.execution, Execution::RecoveryOnly);
    assert_eq!(on.allowed_origins.len(), 2);

    // An enabled endpoint refuses incompatible configurations at startup.
    let mut c = config(None, "t", "i");
    assert!(on.check_compatible(&c).is_ok());
    c.token_secret = None;
    assert!(on
        .check_compatible(&c)
        .unwrap_err()
        .contains("MUNARIUM_TOKEN_SECRET"));
    c.auth = AuthMode::Disabled;
    assert!(on.check_compatible(&c).is_err());
    assert!(McpSettings::default().check_compatible(&c).is_ok());
}

/// Startup reads the policy file through this function. An allowance that the store
/// cannot hold stops it, and the message names the variable and the setting.
#[test]
fn a_policy_allowance_above_the_signed_limit_stops_startup() {
    let dir = tempfile::tempdir().unwrap();
    let load = |daily: &str| {
        let path = dir.path().join("policy.json");
        std::fs::write(
            &path,
            format!(
                r#"{{"version":1,"collections":[{{"tenant":"acme","collection":"legal",
                "budget_owner":"shared","request_tokens":2000,"daily_tokens":{daily}}}]}}"#
            ),
        )
        .unwrap();
        McpSettings::from_lookup(|k| {
            (k == "MUNARIUM_MCP_GENERATION_POLICY").then(|| path.to_string_lossy().into_owned())
        })
    };
    assert_eq!(load("9223372036854775807").unwrap().generation.len(), 1);
    let error = load("9223372036854775808").unwrap_err();
    for part in ["MUNARIUM_MCP_GENERATION_POLICY", "daily_tokens", "'legal'"] {
        assert!(error.contains(part), "{error}");
    }
}

/// D20-4: the spend of an affected invocation is readable, exactly, by the caller
/// entitled to it. Everyone else still gets the response for an absent key.
#[tokio::test]
async fn a_receipt_reads_spend_above_the_signed_limit_for_its_caller_only() {
    let Some(url) = database() else { return };
    let f = fixture(url, enabled()).await;
    let (_, r) = replica(
        &f,
        McpSettings {
            generation: policy(&f.tenant, Some("o"), Some(100_000), Some(1_000_000)),
            ..paid()
        },
        "mcp-limit",
    )
    .await;
    let uid = "limit-user";
    let tok = f.reader(uid);
    let key = fresh_key();
    let asked = tool(&r, &tok, "ask", json!({"operation_key": key.clone(), "question": "What is described?", "collections": ["alpha"]})).await;
    assert_eq!(asked["isError"], false, "{asked}");
    let recover = |token: String| {
        let (r, key) = (r.clone(), key.clone());
        async move { tool(&r, &token, "ask", json!({"operation_key": key})).await }
    };
    let ordinary = recover(tok.clone()).await["structuredContent"].clone();
    let spend = &ordinary["spend"];
    let base = spend["settled_tokens"].as_u64().unwrap();
    assert!(
        spend.get("settled_tokens_exact").is_none(),
        "an ordinary receipt is unchanged: {spend}"
    );

    // Two more attempts of the same invocation settle at the largest stored value.
    let pool = f.a.pg_pool().unwrap();
    let c = ctx(
        &f.tenant,
        ordinary["invocation_id"].as_str().unwrap(),
        shared(1_000_000, &[("collection", &f.alpha, 1_000_000)]),
    );
    let mut attempts = Vec::new();
    for _ in 0..2 {
        attempts.push(
            crate::mcp_generation::admit_attempt(Some(pool), &c, "fixture", "m", 100)
                .await
                .unwrap(),
        );
    }
    for attempt in &attempts {
        crate::mcp_generation::settle(Some(pool), attempt, Some(i64::MAX as u64))
            .await
            .unwrap();
    }
    let exact = (2 * u128::from(i64::MAX as u64) + u128::from(base)).to_string();
    let entitled = recover(f.reader(uid)).await["structuredContent"].clone();
    assert_eq!(entitled["status"], "completed", "{entitled}");
    assert_eq!(
        entitled["spend"],
        json!({
            "attempts": spend["attempts"].as_i64().unwrap() + 2,
            "settled_tokens": i64::MAX,
            "settled_tokens_exact": exact,
            "outstanding_reserved_tokens": 0,
        })
    );

    // Another user, another tenant, and the same user without the collection's scope.
    let foreign = token("another-tenant", uid, 0, &["mcp", "query"], None);
    for (who, token) in [("user", f.reader("limit-other")), ("tenant", foreign)] {
        let other = recover(token).await;
        assert_eq!(
            other["structuredContent"],
            json!({"kind": "operation_receipt", "tool": "ask",
                   "operation_key": entitled["operation_key"], "status": "not_found"}),
            "{who}"
        );
        assert!(!other.to_string().contains(&exact), "{who}");
        assert!(!other.to_string().contains("settled_tokens"), "{who}");
    }
}

#[test]
fn tool_sets_settings_and_file_validate_even_when_mcp_is_off() {
    let dir = tempfile::tempdir().unwrap();
    let write_file = |name: &str, body: &str| {
        let path = dir.path().join(name);
        std::fs::write(&path, body).unwrap();
        path.to_string_lossy().into_owned()
    };

    // Valid switch values and valid files parse cleanly.
    for val in ["disabled", "enabled"] {
        assert!(McpSettings::from_lookup(|k| {
            (k == "MUNARIUM_MCP_TOOL_SETS").then(|| val.to_string())
        })
        .is_ok());
    }
    let valid_empty = write_file("empty.json", r#"{"version":1}"#);
    assert!(McpSettings::from_lookup(|k| {
        (k == "MUNARIUM_MCP_TOOL_SETS_FILE").then(|| valid_empty.clone())
    })
    .is_ok());
    let valid_sets = write_file(
        "valid.json",
        r#"{
            "version": 1,
            "sets": [
                {"tenant": "north-library", "name": "research", "enabled": false},
                {"tenant": "north-library", "name": "support-desk", "version": 3, "enabled": true,
                 "tools": ["search", "ask", "get_evidence"]},
                {"tenant": "south-archive", "name": "support-desk", "version": 1, "enabled": true,
                 "tools": ["list"]}
            ]
        }"#,
    );
    let settings = McpSettings::from_lookup(|k| {
        (k == "MUNARIUM_MCP_TOOL_SETS_FILE").then(|| valid_sets.clone())
    })
    .unwrap();
    assert!(!settings.enabled && !settings.tool_sets_enabled);
    let file = settings.tool_sets_file.unwrap();
    use crate::mcp_tool_sets::FileSet;
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(&valid_sets).unwrap();
    assert_eq!(file.digest(), hex::encode(Sha256::digest(bytes)));
    assert!(matches!(
        file.get("north-library", "research"),
        Some(FileSet::Builtin { enabled: false })
    ));
    assert!(matches!(
        file.get("north-library", "support-desk"),
        Some(FileSet::Operator { enabled: true, version: 3, tools })
            if tools == &["search", "ask", "get_evidence"]
    ));
    assert!(matches!(
        file.get("south-archive", "support-desk"),
        Some(FileSet::Operator { enabled: true, version: 1, tools })
            if tools == &["list"]
    ));
    assert!(file.get("unknown-tenant", "support-desk").is_none());

    let mut unmet = Vec::new();
    for bad_switch in ["on", "true"] {
        if McpSettings::from_lookup(|k| {
            (k == "MUNARIUM_MCP_TOOL_SETS").then(|| bad_switch.to_string())
        })
        .is_ok()
        {
            unmet.push(format!("switch '{bad_switch}': expected Err, got Ok"));
        }
    }

    let missing_path = dir
        .path()
        .join("absent.json")
        .to_string_lossy()
        .into_owned();
    if McpSettings::from_lookup(|k| {
        (k == "MUNARIUM_MCP_TOOL_SETS_FILE").then(|| missing_path.clone())
    })
    .is_ok()
    {
        unmet.push("missing file: expected Err, got Ok".into());
    }

    let invalid_files: &[(&str, &str)] = &[
        ("format version 2", r#"{"version":2,"sets":[]}"#),
        (
            "unknown top-level member",
            r#"{"version":1,"extra":true,"sets":[]}"#,
        ),
        (
            "unknown entry member",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"research","enabled":false,"extra":1}]}"#,
        ),
        #[cfg(not(feature = "code-mode"))]
        (
            "unshipped built-in evidence",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"evidence","enabled":true}]}"#,
        ),
        (
            "built-in research with tools and version",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"research","version":1,"enabled":true,"tools":["search"]}]}"#,
        ),
        (
            "operator set missing tools and version",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"support-desk","enabled":true}]}"#,
        ),
        (
            "operator set version 0",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"support-desk","version":0,"enabled":true,"tools":["search"]}]}"#,
        ),
        (
            "reserved munarium- prefix",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"munarium-custom","version":1,"enabled":true,"tools":["search"]}]}"#,
        ),
        (
            "malformed set name",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"Support_Desk","version":1,"enabled":true,"tools":["search"]}]}"#,
        ),
        (
            "empty tools list",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"support-desk","version":1,"enabled":true,"tools":[]}]}"#,
        ),
        (
            "eight tools",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"support-desk","version":1,"enabled":true,"tools":["list","search","ask","get_session","close_session","get_evidence","extra_one","extra_two"]}]}"#,
        ),
        (
            "duplicate tool",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"support-desk","version":1,"enabled":true,"tools":["search","search"]}]}"#,
        ),
        (
            "unknown tool",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"support-desk","version":1,"enabled":true,"tools":["invented_tool"]}]}"#,
        ),
        (
            "duplicate tenant and name",
            r#"{"version":1,"sets":[{"tenant":"north-library","name":"support-desk","version":1,"enabled":true,"tools":["search"]},{"tenant":"north-library","name":"support-desk","version":2,"enabled":true,"tools":["list"]}]}"#,
        ),
    ];

    for (idx, (label, body)) in invalid_files.iter().enumerate() {
        let path = write_file(&format!("bad-{idx}.json"), body);
        if McpSettings::from_lookup(|k| (k == "MUNARIUM_MCP_TOOL_SETS_FILE").then(|| path.clone()))
            .is_ok()
        {
            unmet.push(format!("{label}: expected Err, got Ok"));
        }
    }

    assert!(unmet.is_empty(), "{}", unmet.join("\n"));
}

#[tokio::test]
async fn tool_sets_routes_check_the_grant_before_availability_and_body() {
    let tenant = "tenant-m";
    let implicit = token(tenant, "reader", 0, &["mcp", "query"], None);
    let granted = munarium_access::issue_with_mcp_sets(
        SECRET,
        "reader",
        tenant,
        0,
        vec![],
        vec!["mcp".into(), "query".into()],
        None,
        Some(vec![
            "support-desk".into(),
            "closed-desk".into(),
            "missing-desk".into(),
        ]),
        3600,
        "fictional-named-sets".into(),
    )
    .unwrap()
    .0;
    let mut invalid_claim = munarium_access::verify(SECRET, &granted).unwrap();
    invalid_claim.mcp_sets = Some(vec!["Support-desk".into()]);
    let invalid_name_token = munarium_access::mint(SECRET, &invalid_claim).unwrap();
    let no_scope = token(tenant, "reader", 0, &["query"], None);

    let off = crate::rest::router(mem_state(enabled()).await);
    async fn request(router: &axum::Router, path: &str, bearer: &str) -> Reply {
        send_at(router, path, "POST", Some(bearer), &[], Vec::new()).await
    }
    let off_named = request(&off, "/mcp/support-desk", &granted).await;
    let off_unknown = request(&off, "/other-unknown-path", &granted).await;
    assert_eq!(off_named.status, 404);
    assert_eq!(off_named.bytes, off_unknown.bytes);

    let settings = McpSettings {
        tool_sets_enabled: true,
        tool_sets_file: Some(std::sync::Arc::new(
            crate::mcp_tool_sets::ToolSetsFile::parse(
                br#"{"version":1,"sets":[
                    {"tenant":"tenant-m","name":"research","enabled":false},
                    {"tenant":"tenant-m","name":"support-desk","enabled":true,"version":1,"tools":["search"]},
                    {"tenant":"tenant-m","name":"closed-desk","enabled":false,"version":1,"tools":["search"]}
                ]}"#,
            )
            .unwrap(),
        )),
        ..enabled()
    };
    let on = crate::rest::router(mem_state(settings).await);

    let mut unmet = Vec::new();
    for (router, path, bearer, status, slug) in [
        (
            &off,
            "/mcp",
            granted.as_str(),
            403,
            Some("mcp-set-not-granted"),
        ),
        (
            &on,
            "/mcp/support-desk",
            no_scope.as_str(),
            403,
            Some("scope-missing"),
        ),
        (&on, "/mcp/support-desk", "invalid-token", 401, None),
        (
            &on,
            "/mcp/support-desk",
            implicit.as_str(),
            403,
            Some("mcp-set-not-granted"),
        ),
        (
            &on,
            "/mcp/closed-desk",
            implicit.as_str(),
            403,
            Some("mcp-set-not-granted"),
        ),
        (
            &on,
            "/mcp/missing-desk",
            implicit.as_str(),
            403,
            Some("mcp-set-not-granted"),
        ),
        (
            &on,
            "/mcp/Support-desk",
            invalid_name_token.as_str(),
            403,
            Some("mcp-set-not-granted"),
        ),
        (
            &on,
            "/mcp/support%2Fdesk",
            granted.as_str(),
            403,
            Some("mcp-set-not-granted"),
        ),
        (
            &on,
            "/mcp/%FF",
            granted.as_str(),
            403,
            Some("mcp-set-not-granted"),
        ),
        (
            &on,
            "/mcp/closed-desk",
            granted.as_str(),
            404,
            Some("mcp-set-unavailable"),
        ),
        (
            &on,
            "/mcp/missing-desk",
            granted.as_str(),
            404,
            Some("mcp-set-unavailable"),
        ),
        (
            &on,
            "/mcp",
            implicit.as_str(),
            404,
            Some("mcp-set-unavailable"),
        ),
        (
            &on,
            "/mcp/research",
            implicit.as_str(),
            404,
            Some("mcp-set-unavailable"),
        ),
        (
            &on,
            "/mcp/research",
            granted.as_str(),
            403,
            Some("mcp-set-not-granted"),
        ),
        (&on, "/mcp/support-desk", granted.as_str(), 415, None),
        (&on, "/mcp/%73upport-desk", granted.as_str(), 415, None),
    ] {
        let reply = request(router, path, bearer).await;
        let actual_slug = reply.body["type"]
            .as_str()
            .and_then(|problem| problem.rsplit('/').next());
        if reply.status != status || slug.is_some_and(|expected| actual_slug != Some(expected)) {
            unmet.push(format!(
                "{path}: expected {status} {slug:?}, got {} {actual_slug:?}",
                reply.status
            ));
        }
    }

    for (bearer, first_path, second_path) in [
        (implicit.as_str(), "/mcp/support-desk", "/mcp/missing-desk"),
        (implicit.as_str(), "/mcp/support-desk", "/mcp/closed-desk"),
        (granted.as_str(), "/mcp/missing-desk", "/mcp/closed-desk"),
    ] {
        let first = request(&on, first_path, bearer).await;
        let second = request(&on, second_path, bearer).await;
        if first.bytes != second.bytes {
            unmet.push(format!(
                "{first_path} and {second_path}: expected the same problem body"
            ));
        }
    }
    assert!(unmet.is_empty(), "{}", unmet.join("\n"));
}

#[test]
fn tool_sets_require_each_scope_in_declared_order() {
    use munarium_access::{AccessCtx, SCOPE_EVIDENCE_READ, SCOPE_QUERY};
    let spec = crate::mcp_tools::ToolSpec {
        scopes: &[SCOPE_EVIDENCE_READ, SCOPE_QUERY],
        ..*crate::mcp_tools::find("search").unwrap()
    };
    let mut caller = AccessCtx::unrestricted("reader", "tenant-m");
    caller.scopes.clear();
    assert_eq!(spec.missing_scope(&caller), Some(SCOPE_EVIDENCE_READ));
    caller.scopes.push(SCOPE_EVIDENCE_READ.into());
    assert_eq!(spec.missing_scope(&caller), Some(SCOPE_QUERY));
    caller.scopes.push(SCOPE_QUERY.into());
    assert_eq!(spec.missing_scope(&caller), None);
}

#[test]
fn tool_sets_count_raw_tools_before_dropping_unknown_catalog_names() {
    use crate::mcp_tool_sets::{resolve_tool_list, UnavailableReason};
    let mut raw = vec!["search".into()];
    raw.extend((1..7).map(|i| format!("future-tool-{i}")));
    assert_eq!(resolve_tool_list(&raw), Ok(vec!["search"]));
    raw.push("future-tool-7".into());
    assert_eq!(
        resolve_tool_list(&raw),
        Err(UnavailableReason::TooManyTools)
    );
    assert_eq!(resolve_tool_list(&[]), Err(UnavailableReason::Empty));
}

#[tokio::test]
async fn tool_sets_project_catalog_in_order_and_reject_tools_outside_the_set() {
    let tenant = "tenant-m";
    let settings = McpSettings {
        tool_sets_enabled: true,
        tool_sets_file: Some(std::sync::Arc::new(
            crate::mcp_tool_sets::ToolSetsFile::parse(
                br#"{"version":1,"sets":[
                    {"tenant":"tenant-m","name":"support-desk","enabled":true,"version":3,
                     "tools":["get_evidence","ask","search"]},
                    {"tenant":"tenant-m","name":"evidence-only","enabled":true,"version":1,
                     "tools":["get_evidence"]}
                ]}"#,
            )
            .unwrap(),
        )),
        ..enabled()
    };
    let router = crate::rest::router(mem_state(settings).await);
    let mint = |scopes: &[&str], sets: &[&str]| {
        munarium_access::issue_with_mcp_sets(
            SECRET,
            "reader",
            tenant,
            0,
            vec![],
            scopes.iter().map(|s| (*s).into()).collect(),
            None,
            Some(sets.iter().map(|s| (*s).into()).collect()),
            3600,
            "fictional-proj".into(),
        )
        .unwrap()
        .0
    };
    async fn rpc_at(
        router: &axum::Router,
        path: &str,
        bearer: &str,
        method: &str,
        params: Value,
    ) -> Reply {
        let name = params
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut headers: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
        headers.push(("mcp-protocol-version", MODERN));
        headers.push(("mcp-method", method));
        if method == "tools/call" {
            headers.push(("mcp-name", &name));
        }
        send_at(
            router,
            path,
            "POST",
            Some(bearer),
            &headers,
            serde_json::to_vec(&modern(method, params)).unwrap(),
        )
        .await
    }
    async fn legacy_at(
        router: &axum::Router,
        path: &str,
        bearer: &str,
        method: &str,
        params: Value,
    ) -> Reply {
        let mut headers = JSON_HEADERS.to_vec();
        headers.push(("mcp-protocol-version", LEGACY));
        send_at(
            router,
            path,
            "POST",
            Some(bearer),
            &headers,
            serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": "l-2",
                "method": method,
                "params": params,
            }))
            .unwrap(),
        )
        .await
    }

    let both = mint(
        &["mcp", "query", "evidence_read"],
        &["research", "support-desk", "evidence-only"],
    );
    let query_only = mint(&["mcp", "query"], &["support-desk"]);
    let mcp_only = mint(&["mcp"], &["support-desk"]);
    let evidence_code_only = mint(&["mcp", "evidence_code"], &["support-desk"]);

    // Point 15: evidence_code alone lists no tools and is refused on native evidence routes.
    let code_list = rpc_at(
        &router,
        "/mcp/support-desk",
        &evidence_code_only,
        "tools/list",
        json!({}),
    )
    .await;
    assert_eq!(code_list.status, 200);
    assert!(tool_names(&code_list).is_empty());
    for native_path in [
        "/v1/evidence/ev-fictional",
        "/v1/evidence/ev-fictional/rows",
    ] {
        let native = send_at(
            &router,
            native_path,
            "GET",
            Some(&evidence_code_only),
            &[],
            Vec::new(),
        )
        .await;
        assert_eq!(native.status, 403, "{native_path}");
        assert!(native.body["type"]
            .as_str()
            .is_some_and(|slug| slug.ends_with("/scope-missing")));
    }

    // Point 10: get_evidence entry is identical across /mcp and /mcp/evidence-only.
    let research_ev = rpc_at(
        &router,
        "/mcp",
        &mint(&["mcp", "evidence_read"], &["research"]),
        "tools/list",
        json!({}),
    )
    .await;
    let dedicated_ev = rpc_at(
        &router,
        "/mcp/evidence-only",
        &mint(&["mcp", "evidence_read"], &["evidence-only"]),
        "tools/list",
        json!({}),
    )
    .await;
    assert_eq!(research_ev.status, 200);
    assert_eq!(dedicated_ev.status, 200);
    assert_eq!(
        research_ev.body["result"]["tools"],
        dedicated_ev.body["result"]["tools"]
    );

    let mut unmet = Vec::new();

    // Point 7 & 10: tools/list projects the set in catalog order, not saved order.
    let full_list = rpc_at(&router, "/mcp/support-desk", &both, "tools/list", json!({})).await;
    let full_names = tool_names(&full_list);
    if full_names != ["search", "ask", "get_evidence"] {
        unmet.push(format!(
            "support-desk full list: expected [search, ask, get_evidence], got {full_names:?}"
        ));
    }

    let q_list = rpc_at(
        &router,
        "/mcp/support-desk",
        &query_only,
        "tools/list",
        json!({}),
    )
    .await;
    let q_names = tool_names(&q_list);
    if q_names != ["search", "ask"] {
        unmet.push(format!(
            "support-desk query list: expected [search, ask], got {q_names:?}"
        ));
    }

    // Point 6 step 6 & Point 9: calling a catalog tool outside the set returns
    // JSON-RPC -32602 Unknown tool BEFORE checking arguments is an object or scope.
    let invented = rpc_at(
        &router,
        "/mcp/support-desk",
        &both,
        "tools/call",
        json!({"name": "no_such_tool", "arguments": "not-an-object"}),
    )
    .await;
    assert_eq!(invented.status, 400);
    assert_eq!(invented.body["error"]["code"], INVALID_PARAMS);
    assert_eq!(
        invented.body["error"]["message"],
        "Unknown tool: no_such_tool"
    );

    for (label, bearer) in [
        ("query caller", &query_only),
        ("mcp-only caller", &mcp_only),
    ] {
        let outside = rpc_at(
            &router,
            "/mcp/support-desk",
            bearer,
            "tools/call",
            json!({"name": "list", "arguments": "not-an-object"}),
        )
        .await;
        if outside.status != 400
            || outside.body["error"]["code"] != INVALID_PARAMS
            || outside.body["error"]["message"] != "Unknown tool: list"
        {
            unmet.push(format!(
                "modern outside-set call ({label}): expected 400 -32602 Unknown tool: list, got {} {}",
                outside.status, outside.body
            ));
        }
    }

    let legacy_outside = legacy_at(
        &router,
        "/mcp/support-desk",
        &query_only,
        "tools/call",
        json!({"name": "list", "arguments": {"kind": "collections"}}),
    )
    .await;
    if legacy_outside.status != 200
        || legacy_outside.body["error"]["code"] != INVALID_PARAMS
        || legacy_outside.body["error"]["message"] != "Unknown tool: list"
    {
        unmet.push(format!(
            "legacy outside-set call: expected 200 -32602 Unknown tool: list, got {} {}",
            legacy_outside.status, legacy_outside.body
        ));
    }

    assert!(unmet.is_empty(), "{}", unmet.join("\n"));
}

#[tokio::test]
async fn tool_sets_scale_report_exposes_file_sha256_and_mismatch_flag() {
    let raw_file = br#"{"version":1,"sets":[{"tenant":"tenant-m","name":"support-desk","enabled":true,"version":2,"tools":["search"]}]}"#;
    let parsed = std::sync::Arc::new(crate::mcp_tool_sets::ToolSetsFile::parse(raw_file).unwrap());
    let expected_digest = parsed.digest().to_string();

    let with_file = mem_state(McpSettings {
        tool_sets_enabled: true,
        tool_sets_file: Some(parsed),
        ..enabled()
    })
    .await;
    let report_with = serde_json::to_value(
        crate::scale_diagnostics::op_scale_report(&with_file, "tenant-m").await,
    )
    .unwrap();

    let without_file = mem_state(enabled()).await;
    let report_without = serde_json::to_value(
        crate::scale_diagnostics::op_scale_report(&without_file, "tenant-m").await,
    )
    .unwrap();

    let mut unmet = Vec::new();
    let replica_digest = report_with["replica_membership"]["replicas"][0]
        .get("mcp_tool_sets_file_sha256")
        .and_then(Value::as_str);
    if replica_digest != Some(expected_digest.as_str()) {
        unmet.push(format!(
            "with file: expected replica mcp_tool_sets_file_sha256={expected_digest}, got {replica_digest:?}"
        ));
    }
    if report_with["replica_membership"].get("mcp_tool_sets_file_mismatch") != Some(&json!(false)) {
        unmet.push(format!(
            "with file: expected mcp_tool_sets_file_mismatch=false, got {:?}",
            report_with["replica_membership"].get("mcp_tool_sets_file_mismatch")
        ));
    }
    if report_without["replica_membership"]["replicas"][0]
        .get("mcp_tool_sets_file_sha256")
        .is_some()
    {
        unmet.push("without a configured file: expected the replica digest to be omitted".into());
    }
    if report_without["replica_membership"]
        .get("mcp_tool_sets_file_mismatch")
        .is_some()
    {
        unmet.push("without a configured file: expected the mismatch flag to be omitted".into());
    }
    assert!(unmet.is_empty(), "{}", unmet.join("\n"));
}

#[tokio::test]
async fn an_incompatible_enabled_configuration_fails_startup() {
    let mut c = config(None, "t", "i");
    c.auth = AuthMode::Disabled;
    assert!(AppState::new_with_mcp(c, enabled()).await.is_err());
}

/// §7.4 / A6-T3: an MCP request takes one ordinary REST slot (R7) and an
/// MCP slot before its body is read; with either exhausted it is shed with
/// 503 `overloaded` and `Retry-After`, while health keeps answering.
#[tokio::test]
async fn r7_mcp_admission_sheds_inside_the_rest_ceiling() {
    let mut settings = enabled();
    settings.max_concurrency = 1;
    let state = AppState::new_with_mcp_admission(
        config(None, "tenant-m", "mcp-r7"),
        crate::admission::AdmissionConfig::new(16, 2, 4).unwrap(),
        settings,
    )
    .await
    .unwrap();
    assert_eq!(state.mcp.slot_capacity, 1);
    let router = crate::rest::router(state.clone());
    let t = token("tenant-m", "u", 0, &["mcp", "query"], None);
    let held = state.mcp.slots.clone().try_acquire_owned().unwrap();
    let r = rpc(&router, &t, "server/discover", json!({})).await;
    assert_eq!(r.status, 503);
    assert_eq!(r.headers["retry-after"], "1");
    assert!(r.body["type"].as_str().unwrap().ends_with("/overloaded"));
    drop(held);
    let ordinary: Vec<_> = (0..14)
        .map(|_| {
            state
                .admission
                .rest
                .ordinary
                .clone()
                .try_acquire_owned()
                .unwrap()
        })
        .collect();
    let r = rpc(&router, &t, "server/discover", json!({})).await;
    assert_eq!(r.status, 503, "MCP never takes the control reserve");
    let health = router
        .clone()
        .oneshot(
            axum::http::Request::get("/healthz")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(health.status(), 200);
    drop(ordinary);
    assert_eq!(
        rpc(&router, &t, "server/discover", json!({})).await.status,
        200
    );
    assert!(counter(&state, "munarium_admission_shed_total", "plane=\"rest\"") >= 1);
}

/// A1-T1 (entry rows of the authority table) and the credential refusals.
#[tokio::test]
async fn a1_entry_scope_and_credential_refusals() {
    let state = mem_state(enabled()).await;
    let router = crate::rest::router(state.clone());
    let t = "tenant-m";

    // `query` only: entry refused with 403 scope-missing.
    let r = rpc(
        &router,
        &token(t, "u", 0, &["query"], None),
        "server/discover",
        json!({}),
    )
    .await;
    assert_eq!(r.status, 403);
    assert!(r.body["type"].as_str().unwrap().ends_with("/scope-missing"));

    // `mcp` only: discovery succeeds, the list is empty.
    let mcp_only = token(t, "u", 0, &["mcp"], None);
    let d = rpc(&router, &mcp_only, "server/discover", json!({})).await;
    assert_eq!(d.status, 200, "{}", d.body);
    assert_eq!(
        tool_names(&rpc(&router, &mcp_only, "tools/list", json!({})).await).len(),
        0
    );
    // Direct calls need the same operation scope as listing.
    let res = tool(&router, &mcp_only, "list", json!({"kind": "collections"})).await;
    assert_eq!(problem_slug(&res), "scope-missing");
    let query = token(t, "u", 0, &["mcp", "query"], None);
    let readers = token(t, "u", 0, &["mcp", "evidence_read"], None);
    let both = token(t, "u", 0, &["mcp", "query", "evidence_read"], None);
    let query_tools = ["list", "search", "ask", "get_session", "close_session"];
    assert_eq!(
        tool_names(&rpc(&router, &query, "tools/list", json!({})).await),
        query_tools
    );
    assert_eq!(
        tool_names(&rpc(&router, &readers, "tools/list", json!({})).await),
        ["get_evidence"]
    );
    let listed = rpc(&router, &both, "tools/list", json!({})).await;
    assert_eq!(
        tool_names(&listed),
        [
            "list",
            "search",
            "ask",
            "get_session",
            "close_session",
            "get_evidence"
        ]
    );
    for tool in listed.body["result"]["tools"].as_array().unwrap() {
        let read_only = matches!(
            tool["name"].as_str().unwrap(),
            "list" | "search" | "get_session" | "get_evidence"
        );
        assert_eq!(tool["annotations"]["readOnlyHint"], read_only, "{tool}");
        assert_eq!(
            tool["annotations"]["destructiveHint"],
            tool["name"] == "close_session",
            "{tool}"
        );
        assert_eq!(tool["annotations"]["idempotentHint"], true, "{tool}");
        assert_eq!(tool["annotations"]["openWorldHint"], false, "{tool}");
    }
    let res = tool(
        &router,
        &query,
        "get_evidence",
        json!({"evidence_id": "ev-x", "rows": {}}),
    )
    .await;
    assert_eq!(problem_slug(&res), "scope-missing", "{res}");

    let sealer = token(t, "u", 0, &["mcp", "evidence"], None);
    assert!(tool_names(&rpc(&router, &sealer, "tools/list", json!({})).await).is_empty());

    // No bearer / invalid / expired: 401 with a Bearer challenge.
    let r = send_raw(&router, "POST", None, JSON_HEADERS, b"{}".to_vec()).await;
    assert_eq!(r.status, 401);
    assert!(r.headers["www-authenticate"]
        .to_str()
        .unwrap()
        .starts_with("Bearer"));
    let r = rpc(&router, "not-a-token", "server/discover", json!({})).await;
    assert_eq!(r.status, 401);
    let r = rpc(&router, &expired(t, "u"), "server/discover", json!({})).await;
    assert_eq!(r.status, 401);
    assert!(r.body["type"].as_str().unwrap().ends_with("/token-expired"));
    assert!(r.headers.contains_key("www-authenticate"));

    // Static role credentials are refused even with every native authority.
    let r = rpc(&router, RW, "server/discover", json!({})).await;
    assert_eq!(r.status, 403);

    // An asserted uid must equal the verified subject.
    let mut headers: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    headers.extend([
        ("mcp-protocol-version", MODERN),
        ("mcp-method", "server/discover"),
        ("x-munarium-uid", "someone-else"),
    ]);
    let r = send_raw(
        &router,
        "POST",
        Some(&both),
        &headers,
        serde_json::to_vec(&modern("server/discover", json!({}))).unwrap(),
    )
    .await;
    assert_eq!(r.status, 403);
    assert!(r.body["type"].as_str().unwrap().ends_with("/uid-mismatch"));

    // The `mcp` scope grants nothing on a native route.
    let native = router
        .clone()
        .oneshot(
            axum::http::Request::post("/v1.2/search")
                .header("authorization", format!("Bearer {mcp_only}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"query": "x", "collection": "c"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(native.status(), 403);
}

/// A3-T1: modern discovery, headers, errors and unsupported features; the
/// legacy handshake; transport refusals.
#[tokio::test]
async fn a3_protocol_fixtures_for_both_revisions() {
    let mut settings = enabled();
    settings.allowed_origins = vec!["https://agent.example".into()];
    let state = mem_state(settings).await;
    let router = crate::rest::router(state.clone());
    let t = token("tenant-m", "u", 0, &["mcp", "query"], None);

    let d = rpc(&router, &t, "server/discover", json!({})).await;
    assert_eq!(d.status, 200);
    assert_eq!(d.headers["cache-control"], "private, no-store");
    let res = &d.body["result"];
    assert_eq!(res["resultType"], "complete");
    assert_eq!(res["ttlMs"], 0);
    assert_eq!(res["cacheScope"], "private");
    assert_eq!(res["supportedVersions"], json!([MODERN, LEGACY]));
    assert_eq!(res["capabilities"], json!({"tools": {}}));
    assert_eq!(
        res["_meta"]["io.modelcontextprotocol/serverInfo"]["name"],
        "munarium-server"
    );
    assert_eq!(d.body["id"], 7);

    // A client may start directly with a tool request (no handshake).
    let l = rpc(&router, &t, "tools/list", json!({})).await;
    assert_eq!(l.body["result"]["resultType"], "complete");
    assert_eq!(l.body["result"]["ttlMs"], 0);
    assert_eq!(l.body["result"]["cacheScope"], "private");
    for tool in l.body["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["additionalProperties"], false, "{tool}");
        assert_eq!(tool["inputSchema"]["type"], "object");
    }

    let body = |m: &str, p: Value| serde_json::to_vec(&modern(m, p)).unwrap();
    let mut h: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    // Header version differs from the body: -32020.
    h.extend([
        ("mcp-protocol-version", LEGACY),
        ("mcp-method", "tools/list"),
    ]);
    let r = send_raw(&router, "POST", Some(&t), &h, body("tools/list", json!({}))).await;
    assert_eq!(
        (r.status, r.body["error"]["code"].as_i64()),
        (400, Some(-32020))
    );
    // Mcp-Method differs from the method: -32020.
    let mut h: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    h.extend([
        ("mcp-protocol-version", MODERN),
        ("mcp-method", "tools/call"),
    ]);
    let r = send_raw(&router, "POST", Some(&t), &h, body("tools/list", json!({}))).await;
    assert_eq!(r.body["error"]["code"], -32020);
    // Mcp-Name differs, or is missing: -32020. A base64-encoded name decodes.
    for name in [None, Some("get_session")] {
        let mut h: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
        h.extend([
            ("mcp-protocol-version", MODERN),
            ("mcp-method", "tools/call"),
        ]);
        if let Some(n) = name {
            h.push(("mcp-name", n));
        }
        let r = send_raw(
            &router,
            "POST",
            Some(&t),
            &h,
            body("tools/call", json!({"name": "list"})),
        )
        .await;
        assert_eq!(r.body["error"]["code"], -32020, "{name:?}");
    }
    assert_eq!(
        decode_header_value("=?base64?bGlzdA==?=").as_deref(),
        Some("list")
    );
    // Unsupported modern version: -32022 with the supported list.
    let mut v = modern("tools/list", json!({}));
    v["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"] = json!("2027-01-01");
    let mut h: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    h.extend([
        ("mcp-protocol-version", "2027-01-01"),
        ("mcp-method", "tools/list"),
    ]);
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        &h,
        serde_json::to_vec(&v).unwrap(),
    )
    .await;
    assert_eq!(r.status, 400);
    assert_eq!(r.body["error"]["code"], -32022);
    assert_eq!(
        r.body["error"]["data"]["supported"],
        json!([MODERN, LEGACY])
    );
    // A modern header without modern metadata never falls back to legacy.
    let mut h: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    h.extend([
        ("mcp-protocol-version", MODERN),
        ("mcp-method", "tools/list"),
    ]);
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        &h,
        serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap(),
    )
    .await;
    assert_eq!(
        (r.status, r.body["error"]["code"].as_i64()),
        (400, Some(-32602))
    );
    // No version anywhere: unsupported.
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        JSON_HEADERS,
        serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"})).unwrap(),
    )
    .await;
    assert_eq!(r.body["error"]["code"], -32022);
    // Unknown method and an unsupported optional feature: 404 / -32601.
    for m in ["resources/list", "subscriptions/listen", "tasks/get"] {
        let r = rpc(&router, &t, m, json!({})).await;
        assert_eq!(
            (r.status, r.body["error"]["code"].as_i64()),
            (404, Some(-32601)),
            "{m}"
        );
    }
    // Unknown tool name inside a valid call: -32602.
    let r = rpc(&router, &t, "tools/call", json!({"name": "complete"})).await;
    assert_eq!(r.body["error"]["code"], -32602);
    // Notifications: 202, empty body.
    let mut n = modern("notifications/cancelled", json!({}));
    n.as_object_mut().unwrap().remove("id");
    let mut h: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    h.extend([
        ("mcp-protocol-version", MODERN),
        ("mcp-method", "notifications/cancelled"),
    ]);
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        &h,
        serde_json::to_vec(&n).unwrap(),
    )
    .await;
    assert_eq!((r.status, r.body.clone()), (202, Value::Null));
    // Batches, wrong media types, oversized input, GET/DELETE, origin.
    let r = send_raw(&router, "POST", Some(&t), JSON_HEADERS, b"[{}]".to_vec()).await;
    assert_eq!(
        (r.status, r.body["error"]["code"].as_i64()),
        (400, Some(-32600))
    );
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        &[
            ("content-type", "text/plain"),
            ("accept", "application/json"),
        ],
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(r.status, 415);
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        &[
            ("content-type", "application/json"),
            ("accept", "text/html"),
        ],
        b"{}".to_vec(),
    )
    .await;
    assert_eq!(r.status, 406);
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        JSON_HEADERS,
        vec![b' '; DEFAULT_INPUT_MAX_BYTES + 1],
    )
    .await;
    assert_eq!(r.status, 413);
    for m in ["GET", "DELETE"] {
        let r = send_raw(&router, m, Some(&t), &[], vec![]).await;
        assert_eq!(r.status, 405, "{m}");
        assert_eq!(r.headers["allow"], "POST");
    }
    let mut h: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    h.extend([
        ("origin", "https://evil.example"),
        ("mcp-protocol-version", MODERN),
        ("mcp-method", "server/discover"),
    ]);
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        &h,
        body("server/discover", json!({})),
    )
    .await;
    assert_eq!(r.status, 403);
    h[2] = ("origin", "https://agent.example");
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        &h,
        body("server/discover", json!({})),
    )
    .await;
    assert_eq!(r.status, 200);
    // An unreadable Origin is present, not absent; and every Origin header
    // is checked, not only the first.
    let with_origins = |origins: Vec<axum::http::HeaderValue>| {
        let mut b = axum::http::Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("authorization", format!("Bearer {t}"))
            .header("mcp-protocol-version", MODERN)
            .header("mcp-method", "server/discover");
        for (k, v) in JSON_HEADERS {
            b = b.header(*k, *v);
        }
        for o in origins {
            b = b.header("origin", o);
        }
        b.body(axum::body::Body::from(body("server/discover", json!({}))))
            .unwrap()
    };
    let allowed = axum::http::HeaderValue::from_static("https://agent.example");
    for (origins, expected) in [
        (
            vec![axum::http::HeaderValue::from_bytes(b"https://\xe9vil.example").unwrap()],
            403,
        ),
        (
            vec![
                allowed.clone(),
                axum::http::HeaderValue::from_static("https://evil.example"),
            ],
            403,
        ),
        (
            vec![
                allowed.clone(),
                axum::http::HeaderValue::from_bytes(b"https://agent.example\xff").unwrap(),
            ],
            403,
        ),
        (vec![allowed.clone(), allowed.clone()], 200),
    ] {
        let label = format!("{origins:?}");
        let r = router.clone().oneshot(with_origins(origins)).await.unwrap();
        assert_eq!(r.status().as_u16(), expected, "{label}");
    }

    // Legacy: initialize, initialized, ping, list under the legacy header.
    let init = send_raw(
        &router,
        "POST",
        Some(&t),
        JSON_HEADERS,
        serde_json::to_vec(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": LEGACY, "capabilities": {},
                       "clientInfo": {"name": "legacy-test", "version": "0"}}}))
        .unwrap(),
    )
    .await;
    assert_eq!(init.status, 200, "{}", init.body);
    assert_eq!(init.body["result"]["protocolVersion"], LEGACY);
    assert_eq!(init.body["result"]["capabilities"], json!({"tools": {}}));
    assert!(init.body["result"].get("resultType").is_none());
    assert!(
        init.headers.get("mcp-session-id").is_none(),
        "no MCP session id"
    );
    let mut h: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    h.push(("mcp-protocol-version", LEGACY));
    let r = send_raw(
        &router,
        "POST",
        Some(&t),
        &h,
        serde_json::to_vec(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .unwrap(),
    )
    .await;
    assert_eq!(r.status, 202);
    assert_eq!(
        legacy(&router, &t, "ping", json!({})).await.body["result"],
        json!({})
    );
    let l = legacy(&router, &t, "tools/list", json!({})).await;
    assert_eq!(
        tool_names(&l),
        ["list", "search", "ask", "get_session", "close_session"]
    );
    assert!(l.body["result"].get("resultType").is_none());
    assert!(l.body["result"].get("ttlMs").is_none());
    assert!(l.body["result"].get("cacheScope").is_none());
}

#[tokio::test]
async fn legacy_initialize_negotiates_only_the_handshake() {
    let router = crate::rest::router(mem_state(enabled()).await);
    let t = token("tenant-m", "u", 0, &["mcp", "query"], None);
    let request = |params: Value| {
        serde_json::to_vec(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params}),
        )
        .unwrap()
    };
    let offer = |v: &str| request(json!({"protocolVersion": v, "capabilities": {}}));
    let init = send_raw(&router, "POST", Some(&t), JSON_HEADERS, offer(LEGACY)).await;
    assert_eq!(init.status, 200);
    assert_eq!(init.body["result"]["protocolVersion"], LEGACY);
    for v in [
        "2024-11-05",
        "2025-03-26",
        "2025-06-18",
        "2099-01-01",
        MODERN,
    ] {
        let r = send_raw(&router, "POST", Some(&t), JSON_HEADERS, offer(v)).await;
        assert_eq!(r.status, 200, "{v}: {}", r.body);
        assert_eq!(r.body, init.body, "{v}");
    }

    // The negotiated version is required on subsequent requests.
    let listed = legacy(&router, &t, "tools/list", json!({})).await;
    assert_eq!(listed.status, 200);
    assert!(!tool_names(&listed).is_empty());
    for version in [None, Some("2025-06-18")] {
        let mut headers = JSON_HEADERS.to_vec();
        if let Some(v) = version {
            headers.push(("mcp-protocol-version", v));
        }
        let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"});
        let r = send_raw(
            &router,
            "POST",
            Some(&t),
            &headers,
            serde_json::to_vec(&list).unwrap(),
        )
        .await;
        assert_eq!(r.status, 400);
        assert_eq!(r.body["error"]["code"], -32022);
    }

    for params in [
        json!({}),
        json!({"protocolVersion": 5}),
        json!({"protocolVersion": null}),
    ] {
        let r = send_raw(&router, "POST", Some(&t), JSON_HEADERS, request(params)).await;
        assert_eq!(r.status, 400);
        assert_eq!(r.body["error"]["code"], -32602);
        assert_eq!(
            r.body["error"]["data"]["supported"],
            json!([MODERN, LEGACY])
        );
    }

    // Modern metadata never selects the legacy handshake.
    let mut headers = JSON_HEADERS.to_vec();
    headers.extend([
        ("mcp-method", "initialize"),
        ("mcp-protocol-version", "2025-06-18"),
    ]);
    let body = request(json!({"protocolVersion": LEGACY, "_meta": {
        "io.modelcontextprotocol/protocolVersion": "2025-06-18",
        "io.modelcontextprotocol/clientCapabilities": {}
    }}));
    let r = send_raw(&router, "POST", Some(&t), &headers, body).await;
    assert_eq!(r.status, 400);
    assert_eq!(r.body["error"]["code"], -32022);
    let r = rpc(
        &router,
        &t,
        "initialize",
        json!({"protocolVersion": LEGACY}),
    )
    .await;
    assert_eq!(r.status, 404);
    assert_eq!(r.body["error"]["code"], -32601);
    for meta in [
        json!({"io.modelcontextprotocol/protocolVersion": null}),
        json!({"io.modelcontextprotocol/protocolVersion": 5}),
    ] {
        let body = request(json!({"protocolVersion": "2025-06-18", "_meta": meta}));
        let r = send_raw(&router, "POST", Some(&t), JSON_HEADERS, body).await;
        assert_eq!(r.status, 400);
        assert_eq!(r.body["error"]["code"], -32602);
    }

    // Capabilities alone do not name a modern revision.
    for v in [LEGACY, "2025-06-18"] {
        let body = request(json!({"protocolVersion": v, "_meta": {
            "io.modelcontextprotocol/clientCapabilities": {}
        }}));
        let r = send_raw(&router, "POST", Some(&t), JSON_HEADERS, body).await;
        assert_eq!(r.status, 200);
        assert_eq!(r.body, init.body);
    }

    let body = offer("2025-06-18");
    let r = send_raw(&router, "POST", None, JSON_HEADERS, body.clone()).await;
    assert_eq!(r.status, 401);
    let named = crate::rest::router(mem_state(McpSettings {
        tool_sets_enabled: true,
        tool_sets_file: Some(std::sync::Arc::new(
            crate::mcp_tool_sets::ToolSetsFile::parse(
                br#"{"version":1,"sets":[{"tenant":"tenant-m","name":"support-desk","enabled":true,"version":1,"tools":["search"]}]}"#,
            ).unwrap(),
        )),
        ..enabled()
    }).await);
    let r = send_at(
        &named,
        "/mcp/support-desk",
        "POST",
        Some(&t),
        JSON_HEADERS,
        body,
    )
    .await;
    assert_eq!(r.status, 403);
    assert!(r.body["type"]
        .as_str()
        .unwrap()
        .ends_with("/mcp-set-not-granted"));
}

#[tokio::test]
async fn consolidated_tool_arguments_are_validated_before_admission() {
    let mut settings = enabled();
    settings.paid_tools = true;
    let state = mem_state(settings).await;
    let router = crate::rest::router(state.clone());
    let tok = token(
        "tenant-args",
        "reader",
        0,
        &["mcp", "query", "evidence_read"],
        None,
    );
    for removed in [
        "list_collections",
        "list_runbooks",
        "search_collection",
        "ask_collections",
        "open_session",
        "ask_session",
        "authorize_publication",
        "read_evidence_rows",
    ] {
        let reply = rpc(&router, &tok, "tools/call", json!({"name": removed})).await;
        assert_eq!(reply.body["error"]["code"], -32602);
        assert_eq!(
            reply.body["error"]["message"],
            format!("Unknown tool: {removed}")
        );
    }
    for (name, args) in [
        (
            "ask",
            json!({"operation_key": fresh_key(), "collections": ["alpha"],
                        "question": "q", "runbook": "handbook", "query": "q"}),
        ),
        (
            "ask",
            json!({"operation_key": fresh_key(), "question": "q"}),
        ),
        (
            "ask",
            json!({"operation_key": fresh_key(), "session_id": "ses-x", "query": "q"}),
        ),
        (
            "ask",
            json!({"operation_key": fresh_key(), "collections": ["alpha"],
                        "question": "q", "session_id": "ses-x"}),
        ),
        ("list", json!({"kind": "sessions"})),
        ("list", json!({})),
        (
            "get_evidence",
            json!({"evidence_id": "ev", "rows": {"limit": 10_001}}),
        ),
        (
            "get_evidence",
            json!({"evidence_id": "ev", "rows": {"cursor": -1}}),
        ),
    ] {
        let result = tool(&router, &tok, name, args).await;
        assert_eq!(problem_slug(&result), "invalid-input", "{name}: {result}");
    }
    assert_eq!(counter(&state, "munarium_mcp_audit_refusals_total", ""), 0);
}

/// A6-T1 (memory-only): with no durable audit store every tool call is
/// refused, content-free, and nothing is dispatched. Discovery and listing
/// are protocol operations and still work.
#[tokio::test]
async fn a6_a_memory_only_deployment_refuses_every_tool() {
    let state = mem_state(enabled()).await;
    let router = crate::rest::router(state.clone());
    let t = token("tenant-m", "u", 0, &["mcp", "query", "evidence_read"], None);
    for (name, args) in [
        ("list", json!({"kind": "collections"})),
        ("list", json!({"kind": "runbooks"})),
        (
            "search",
            json!({"operation_key": fresh_key(), "query": "q", "collection": "c"}),
        ),
        ("ask", json!({"operation_key": fresh_key()})),
        ("get_session", json!({"session_id": "ses-x"})),
        (
            "close_session",
            json!({"operation_key": fresh_key(), "session_id": "ses-x"}),
        ),
        ("get_evidence", json!({"evidence_id": "ev"})),
        ("get_evidence", json!({"evidence_id": "ev", "rows": {}})),
    ] {
        let res = tool(&router, &t, name, args).await;
        assert_eq!(problem_slug(&res), "mcp-audit-unavailable", "{name}: {res}");
        assert_eq!(res["structuredContent"]["executed"], false);
    }
    assert_eq!(counter(&state, "munarium_mcp_dispatches_total", ""), 0);
    assert_eq!(
        counter(
            &state,
            "munarium_mcp_audit_refusals_total",
            "no-durable-store"
        ),
        8
    );
    // With paid tools off, ask offers only recovery. A direct execution is
    // refused before admission.
    let list = rpc(&router, &t, "tools/list", json!({})).await;
    let ask = list.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "ask")
        .unwrap()
        .clone();
    assert_eq!(
        ask["inputSchema"]["properties"].as_object().unwrap().len(),
        1,
        "recovery form only: {ask}"
    );
    let res = tool(
        &router,
        &t,
        "ask",
        json!({"operation_key": fresh_key(), "runbook": "r", "session_id": "s", "query": "q"}),
    )
    .await;
    assert_eq!(problem_slug(&res), "mcp-tool-unavailable");
    // Invalid arguments are a tool error before admission.
    let res = tool(&router, &t, "search", json!({"operation_key": fresh_key(), "query": "q", "collection": "c", "route": "/v1/providers"})).await;
    assert_eq!(problem_slug(&res), "invalid-input");
    let res = tool(
        &router,
        &t,
        "search",
        json!({"query": "q", "collection": "c"}),
    )
    .await;
    assert_eq!(
        problem_slug(&res),
        "invalid-input",
        "a keyed tool needs its key"
    );
}

#[cfg(feature = "code-mode")]
#[tokio::test]
async fn code_mode_evidence_set_is_opt_in_and_scope_filtered() {
    check_evidence_set(None).await;
}

#[cfg(feature = "code-mode")]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "requires isolated PostgreSQL")]
async fn code_mode_evidence_set_with_queue_exposes_the_scoped_schema() {
    check_evidence_set(Some(&required_database())).await;
}

// Run the same access checks with and without a configured worker. Only the
// PostgreSQL fixture can start the queue and show the tool to a scoped caller.
#[cfg(feature = "code-mode")]
async fn file_set_state(url: Option<&str>, mut settings: McpSettings) -> Arc<AppState> {
    let Some(url) = url else {
        return mem_state(settings).await;
    };
    settings.compute = Some(crate::mcp_compute::test_config());
    let instance = format!("file-{}", uuid::Uuid::new_v4().simple());
    tool_sets_pg_app(url, "tenant-m", &instance, settings)
        .await
        .0
}

#[cfg(feature = "code-mode")]
async fn check_evidence_set(url: Option<&str>) {
    use crate::mcp_tool_sets::{builtin, ToolSetsFile};
    let set = builtin("evidence").expect("compiled evidence set");
    assert_eq!(set.tools, ["get_evidence", "compute_evidence"]);
    assert_eq!(set.version, 1);
    let tenant = "tenant-m";
    let all = ["mcp", "evidence_read", "evidence_code"];
    let reader = token_with_sets(tenant, "reader", &all, Some(&["evidence", "research"]));
    let path = "/mcp/evidence";
    let state = mem_state(McpSettings {
        tool_sets_enabled: true,
        ..enabled()
    })
    .await;
    let router = crate::rest::router(state);
    assert_eq!(
        rpc_on(&router, path, &reader, "tools/list", json!({}))
            .await
            .status,
        404
    );
    let dir = tempfile::tempdir().unwrap();
    let path_name = dir.path().join("evidence.json");
    let bytes=br#"{"version":1,"sets":[{"tenant":"tenant-m","name":"evidence","enabled":true}],
        "compute_evidence":[{"tenant":"tenant-m","enabled":true,"changed_by":"ops","decision_id":"decision-1"}]}"#;
    std::fs::write(&path_name, bytes).unwrap();
    let mut file = ToolSetsFile::parse(bytes).unwrap();
    file.path = Some(path_name);
    let router = crate::rest::router(
        file_set_state(
            url,
            McpSettings {
                tool_sets_enabled: true,
                tool_sets_file: Some(Arc::new(file)),
                ..enabled()
            },
        )
        .await,
    );
    let args =
        json!({"name":"compute_evidence","arguments":{"mode":"describe","evidence_id":"ev-1"}});
    let mcp_only = token_with_sets(tenant, "reader", &["mcp"], Some(&["evidence"]));
    for params in [
        args.clone(),
        json!({"name":"compute_evidence"}),
        json!({"name":"compute_evidence","arguments":null}),
    ] {
        let call = rpc_on(&router, path, &mcp_only, "tools/call", params).await;
        assert_eq!(problem_slug(&call.body["result"]), "scope-missing");
        assert!(call.body["result"]["structuredContent"]["detail"]
            .as_str()
            .unwrap()
            .contains("evidence_read"));
    }
    for missing in ["evidence_code", "evidence_read"] {
        let scopes = all
            .into_iter()
            .filter(|s| *s != missing)
            .collect::<Vec<_>>();
        let tok = token_with_sets(tenant, "reader", &scopes, Some(&["evidence"]));
        let list = rpc_on(&router, path, &tok, "tools/list", json!({})).await;
        assert!(!tool_names(&list).iter().any(|n| n == "compute_evidence"));
        let call = rpc_on(&router, path, &tok, "tools/call", args.clone()).await;
        assert_eq!(problem_slug(&call.body["result"]), "scope-missing");
    }
    for invalid in [Value::Null, json!(42), json!([])] {
        let call = rpc_on(
            &router,
            path,
            &reader,
            "tools/call",
            json!({"name":"compute_evidence","arguments":invalid}),
        )
        .await;
        assert_eq!(problem_slug(&call.body["result"]), "invalid-input");
    }
    let old = token_with_sets(tenant, "reader", &all, None);
    for method in ["tools/list", "tools/call"] {
        let params = if method == "tools/list" {
            json!({})
        } else {
            args.clone()
        };
        assert_eq!(
            rpc_on(&router, path, &old, method, params).await.status,
            403
        );
    }
    assert_eq!(
        rpc_on(&router, "/mcp", &reader, "tools/call", args.clone())
            .await
            .body["error"]["code"],
        -32602
    );
    let list = rpc_on(&router, path, &reader, "tools/list", json!({})).await;
    if url.is_none() {
        assert_eq!(tool_names(&list), ["get_evidence"]);
        return;
    }
    assert_eq!(tool_names(&list), ["get_evidence", "compute_evidence"]);
    let entry = &list.body["result"]["tools"][1];
    assert_eq!(
        entry["description"],
        r#"Compute over one sealed evidence table. If a required fact, period or weight is missing, say the table cannot answer. Never substitute a similar column or assume zero. Call with mode "describe" to get the table's hash, declarations and limits. Then call with mode "run" and a JavaScript arrow function `(rows) => result`. The function runs once, synchronously, with no imports, network, clock or randomness. Return a JSON value. Program errors include a line number when it is known. If describe returns next_column_offset, call describe again with column_offset set to that value and the same artifact_hash. Work depends on the cells you read. Get column names once from the first row. Use `Object.values(r)` for whole rows. Copying rows with `{...r}`, `Object.entries` or `JSON.stringify` costs several times more."#
    );
    assert_eq!(
        entry["annotations"],
        json!({"title":"Compute over sealed evidence","readOnlyHint":true,"destructiveHint":false,"idempotentHint":true,"openWorldHint":false})
    );
    let schema = &entry["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert_eq!(schema["required"], json!(["mode", "evidence_id"]));
    assert_eq!(schema["properties"]["program"]["maxLength"], 8192);
    assert_eq!(schema["properties"]["column_offset"]["minimum"], 0);
    assert_eq!(schema["properties"]["column_offset"]["type"], "integer");
    assert_eq!(schema.as_object().unwrap().len(), 4);
    assert_eq!(schema["type"], "object");
    assert_eq!(
        schema["properties"]["mode"]["enum"],
        json!(["describe", "run"])
    );
    for (field, words) in [
        ("mode", &["describe", "run", "artifact_hash", "program"][..]),
        (
            "column_offset",
            &["describe", "artifact_hash", "next_column_offset"][..],
        ),
        ("artifact_hash", &["column_offset", "program", "run"][..]),
        ("program", &["run only"][..]),
    ] {
        let detail = schema["properties"][field]["description"].as_str().unwrap();
        for word in words {
            assert!(detail.contains(word), "{field}: {word}");
        }
    }
    assert_eq!(
        entry["outputSchema"]["oneOf"][0]["properties"]["total_columns"]["minimum"],
        0
    );
    assert_eq!(
        entry["outputSchema"]["oneOf"][0]["properties"]["next_column_offset"]["minimum"],
        1
    );
    assert!(entry["outputSchema"].is_object());
}

#[cfg(feature = "code-mode")]
#[tokio::test]
async fn code_mode_evidence_enablement_is_tenant_scoped_and_reviewed() {
    use crate::mcp_tool_sets::*;
    let state = mem_state(McpSettings {
        tool_sets_enabled: true,
        ..enabled()
    })
    .await;
    state
        .mcp
        .tool_sets_test_backend
        .get_or_init(Default::default);
    let tenant = "tenant-m";
    let change = ReviewedToolSetChange {
        name: EVIDENCE.into(),
        tools: vec![],
        action: ReviewedToolSetAction::Enable,
        expected: ExpectedToolSetState::Builtin { enabled: false },
    };
    for name in [tenant, "other"] {
        assert!(
            !load_tenant_snapshot(&state, name)
                .await
                .unwrap()
                .evidence_enabled
        );
        assert!(resolve_for_request(&state, name, EVIDENCE, true)
            .await
            .is_err());
    }
    apply_reviewed_change(&state, tenant, &change, "ops", "enable-1")
        .await
        .unwrap();
    assert!(matches!(
        apply_reviewed_change(&state, tenant, &change, "ops", "enable-2").await,
        Err(ApplyToolSetError::Stale(_))
    ));
    assert!(resolve_for_request(&state, tenant, EVIDENCE, true)
        .await
        .is_ok());
    assert!(resolve_for_request(&state, "other", EVIDENCE, true)
        .await
        .is_err());
    apply_reviewed_change(
        &state,
        tenant,
        &ReviewedToolSetChange {
            action: ReviewedToolSetAction::Disable,
            expected: ExpectedToolSetState::Builtin { enabled: true },
            ..change
        },
        "ops",
        "disable-1",
    )
    .await
    .unwrap();
    assert!(resolve_for_request(&state, tenant, EVIDENCE, true)
        .await
        .is_err());
    assert!(ToolSetsFile::parse(br#"{"version":1,"sets":[{"tenant":"tenant-m","name":"research","enabled":true,"version":1,"tools":["compute_evidence"]}]}"#).is_err());
    assert!(ToolSetsFile::parse(br#"{"version":1,"sets":[{"tenant":"tenant-m","name":"science","enabled":true,"version":1,"tools":["compute_evidence"]}]}"#).is_ok());
    let mut seven = RESEARCH_TOOLS
        .iter()
        .map(|s| s.to_string())
        .collect::<Vec<_>>();
    seven.push("compute_evidence".into());
    assert!(validate_tools(&seven).is_ok());
    seven.push("status".into());
    assert!(validate_tools(&seven).is_err());
}

#[cfg(not(feature = "code-mode"))]
#[test]
fn previous_catalog_omits_compute_from_saved_sets() {
    assert!(crate::mcp_tool_sets::ToolSetsFile::parse(
        br#"{"version":1,"sets":[],"compute_evidence":[]}"#
    )
    .is_err());
    use crate::mcp_tool_sets::*;
    assert!(builtin("evidence").is_none());
    assert_eq!(
        resolve_tool_list(&["get_evidence".into(), "compute_evidence".into()]),
        Ok(vec!["get_evidence"])
    );
    assert!(ToolSetsFile::parse(br#"{"version":1,"sets":[{"tenant":"tenant-m","name":"science","enabled":true,"version":1,"tools":["compute_evidence"]}]}"#).is_err());
}

#[cfg(feature = "code-mode")]
#[tokio::test]
async fn code_mode_switch_requires_a_worker_and_an_operator_decision() {
    check_file_switch(None).await;
}

#[cfg(feature = "code-mode")]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "requires isolated PostgreSQL")]
async fn code_mode_switch_with_queue_rechecks_the_operator_decision() {
    check_file_switch(Some(&required_database())).await;
}

#[cfg(feature = "code-mode")]
async fn check_file_switch(url: Option<&str>) {
    let tenant = "tenant-m";
    let reader = token_with_sets(
        tenant,
        "reader",
        &["mcp", "evidence_read", "evidence_code"],
        Some(&["evidence", "lab"]),
    );
    let path = "/mcp/evidence";
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("sets.json");
    let settings = || {
        McpSettings::from_lookup(|k| match k {
            "MUNARIUM_MCP" | "MUNARIUM_MCP_TOOL_SETS" => Some("enabled".into()),
            "MUNARIUM_MCP_TOOL_SETS_FILE" => Some(file.to_string_lossy().into_owned()),
            _ => None,
        })
        .unwrap()
    };
    let mut doc = json!({"version":1,"sets":[{"tenant":tenant,"name":"evidence","enabled":true},
        {"tenant":tenant,"name":"lab","version":1,"enabled":true,"tools":["compute_evidence","get_evidence"]}]});
    let write = |doc: &Value| std::fs::write(&file, doc.to_string()).unwrap();
    write(&doc);
    let initial = mem_state(settings()).await;
    assert!(!crate::mcp_compute_switch::enabled(&initial, tenant).await);
    let router = crate::rest::router(initial);
    assert_eq!(
        tool_names(&rpc_on(&router, path, &reader, "tools/list", json!({})).await),
        ["get_evidence"]
    );
    doc["compute_evidence"] =
        json!([{"tenant":tenant,"enabled":true,"changed_by":"ops","decision_id":"dec-1"}]);
    write(&doc);
    let without_worker = crate::rest::router(mem_state(settings()).await);
    let check_off = |router: axum::Router| {
        let reader = reader.clone();
        async move {
            for path in ["/mcp/evidence", "/mcp/lab"] {
                assert_eq!(
                    tool_names(&rpc_on(&router, path, &reader, "tools/list", json!({})).await),
                    ["get_evidence"]
                );
                for arguments in [
                    json!({"mode":"describe","evidence_id":"ev-1"}),
                    json!({"mode":"run","evidence_id":"ev-1","program":"rows => rows.length","artifact_hash":format!("sha256:{}","a".repeat(64))}),
                ] {
                    let call = rpc_on(
                        &router,
                        path,
                        &reader,
                        "tools/call",
                        json!({"name":"compute_evidence","arguments":arguments}),
                    )
                    .await;
                    assert_eq!(problem_slug(&call.body["result"]), "mcp-tool-unavailable");
                }
            }
        }
    };
    check_off(without_worker).await;
    let mcp_off = crate::rest::router(
        mem_state(McpSettings {
            enabled: false,
            compute: Some(crate::mcp_compute::test_config()),
            ..settings()
        })
        .await,
    );
    doc["sets"][0]["enabled"] = json!(false);
    write(&doc);
    let set_off = crate::rest::router(file_set_state(url, settings()).await);
    for method in ["tools/list", "tools/call"] {
        let params = if method == "tools/list" {
            json!({})
        } else {
            json!({"name":"compute_evidence","arguments":{"mode":"describe","evidence_id":"ev-1"}})
        };
        for blocked in [&mcp_off, &set_off] {
            assert_eq!(
                rpc_on(blocked, path, &reader, method, params.clone())
                    .await
                    .status,
                404
            );
        }
    }
    doc["sets"][0]["enabled"] = json!(true);
    write(&doc);
    let state = file_set_state(url, settings()).await;
    let router = crate::rest::router(state.clone());
    let no_mcp = token_with_sets(
        tenant,
        "reader",
        &["evidence_read", "evidence_code"],
        Some(&["evidence"]),
    );
    for method in ["tools/list", "tools/call"] {
        let params = if method == "tools/list" {
            json!({})
        } else {
            json!({"name":"compute_evidence","arguments":{"mode":"describe","evidence_id":"ev-1"}})
        };
        assert_eq!(
            rpc_on(&router, path, &no_mcp, method, params).await.status,
            403
        );
    }
    for path in ["/mcp/evidence", "/mcp/lab"] {
        let list = rpc_on(&router, path, &reader, "tools/list", json!({})).await;
        if url.is_some() {
            assert_eq!(tool_names(&list), ["get_evidence", "compute_evidence"]);
        } else {
            assert_eq!(tool_names(&list), ["get_evidence"]);
        }
        let mut headers = JSON_HEADERS.to_vec();
        headers.push(("mcp-protocol-version", LEGACY));
        let legacy = send_at(
            &router,
            path,
            "POST",
            Some(&reader),
            &headers,
            serde_json::to_vec(&json!({"jsonrpc":"2.0","id":7,"method":"tools/list","params":{}}))
                .unwrap(),
        )
        .await;
        assert_eq!(legacy.body["result"]["tools"], list.body["result"]["tools"]);
        assert!(list.body["result"]["_meta"].is_object());
        assert!(legacy.body["result"].get("_meta").is_none());
    }
    assert!(crate::mcp_compute_switch::enabled(&state, tenant).await);
    assert!(!crate::mcp_compute_switch::enabled(&state, "another").await);
    doc["compute_evidence"][0]["enabled"] = json!(false);
    write(&doc);
    assert!(!crate::mcp_compute_switch::enabled(&state, tenant).await);
    check_off(router.clone()).await;
    doc["compute_evidence"][0]["enabled"] = json!(true);
    write(&doc);
    assert!(crate::mcp_compute_switch::enabled(&state, tenant).await);
    doc["sets"]
        .as_array_mut()
        .unwrap()
        .push(json!({"tenant":"another","name":"audit","enabled":false}));
    write(&doc);
    assert!(crate::mcp_compute_switch::enabled(&state, tenant).await);
    doc["sets"][0]["enabled"] = json!(false);
    write(&doc);
    assert!(crate::mcp_compute_switch::read(&state, tenant)
        .await
        .is_err());
    check_off(router.clone()).await;
    doc["sets"][0]["enabled"] = json!(true);
    doc.as_object_mut().unwrap().remove("compute_evidence");
    write(&doc);
    assert!(
        !crate::mcp_compute_switch::read(&state, tenant)
            .await
            .unwrap()
            .enabled
    );
    check_off(router.clone()).await;
    std::fs::write(&file, b"{").unwrap();
    assert!(crate::mcp_compute_switch::read(&state, tenant)
        .await
        .is_err());
    check_off(router.clone()).await;
    std::fs::remove_file(file).unwrap();
    assert!(crate::mcp_compute_switch::read(&state, tenant)
        .await
        .is_err());
    check_off(router).await;
    for changes in [
        json!([{"tenant":tenant,"enabled":true}]),
        json!([
        {"tenant":tenant,"enabled":true,"changed_by":"ops","decision_id":"one"},
        {"tenant":tenant,"enabled":false,"changed_by":"ops","decision_id":"two"}]),
    ] {
        let raw = json!({"version":1,"compute_evidence":changes});
        assert!(crate::mcp_tool_sets::ToolSetsFile::parse(raw.to_string().as_bytes()).is_err());
    }
}

#[cfg(feature = "code-mode")]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "requires isolated PostgreSQL")]
async fn code_mode_switch_postgres_change_reaches_the_next_call() {
    use crate::mcp_compute_switch::{enabled as switch_on, KEY};
    use crate::mcp_tool_sets::*;
    let url = required_database();
    let tenant = format!("compute-{}", uuid::Uuid::new_v4().simple());
    let settings = McpSettings {
        tool_sets_enabled: true,
        compute: Some(crate::mcp_compute::test_config()),
        ..enabled()
    };
    let (a, _) = tool_sets_pg_app(&url, &tenant, "compute-a", settings.clone()).await;
    let change = |name: &str, on: bool| ReviewedToolSetChange {
        name: name.into(),
        tools: Vec::new(),
        action: if on {
            ReviewedToolSetAction::Enable
        } else {
            ReviewedToolSetAction::Disable
        },
        expected: if name == KEY {
            ExpectedToolSetState::Compute { enabled: !on }
        } else {
            ExpectedToolSetState::Builtin { enabled: !on }
        },
    };
    assert!(!switch_on(&a, &tenant).await);
    let mut empty = a.pg_pool().unwrap().begin().await.unwrap();
    assert!(!crate::mcp_compute_switch::enabled_on(&a, &mut empty, &tenant).await);
    empty.commit().await.unwrap();
    assert!(
        !load_tenant_snapshot(&a, &tenant)
            .await
            .unwrap()
            .evidence_enabled
    );
    assert!(resolve_for_request(&a, &tenant, EVIDENCE, true)
        .await
        .is_err());
    let open = change(EVIDENCE, true);
    apply_reviewed_change(&a, &tenant, &open, "ops", "open")
        .await
        .unwrap();
    assert!(matches!(
        apply_reviewed_change(&a, &tenant, &open, "ops", "again").await,
        Err(ApplyToolSetError::Stale(_))
    ));
    let on = change(KEY, true);
    let (x, y) = tokio::join!(
        apply_reviewed_change(&a, &tenant, &on, "ops", "first"),
        apply_reviewed_change(&a, &tenant, &on, "ops", "second")
    );
    assert!(matches!(
        (x, y),
        (Ok(_), Err(ApplyToolSetError::Stale(_))) | (Err(ApplyToolSetError::Stale(_)), Ok(_))
    ));
    assert!(switch_on(&a, &tenant).await);
    assert!(!switch_on(&a, &format!("{tenant}-other")).await);
    let tools = ["get_evidence".to_string(), "compute_evidence".to_string()];
    assert!(
        save_operator_set(&a, &tenant, "research", &tools, true, "ops", Some("bad"))
            .await
            .is_err()
    );
    save_operator_set(&a, &tenant, "lab", &tools, true, "ops", Some("new"))
        .await
        .unwrap();
    let (b, router) = tool_sets_pg_app(&url, &tenant, "compute-b", settings).await;
    assert!(switch_on(&b, &tenant).await);
    let mut failed = b.pg_pool().unwrap().begin().await.unwrap();
    sqlx::query("SELECT 1/0")
        .execute(&mut *failed)
        .await
        .unwrap_err();
    assert!(!crate::mcp_compute_switch::enabled_on(&b, &mut failed, &tenant).await);
    failed.rollback().await.unwrap();
    let mut tx = b.pg_pool().unwrap().begin().await.unwrap();
    assert!(crate::mcp_compute_switch::enabled_on(&b, &mut tx, &tenant).await);
    // A turn-off needs the row until the new state and its action commit.
    // PostgreSQL must refuse an immediate exclusive lock during release.
    let busy=sqlx::query("SELECT enabled FROM mcp_builtin_tool_set_states WHERE tenant_id=$1 AND name=$2 FOR UPDATE NOWAIT")
        .bind(&tenant).bind(KEY).fetch_one(a.pg_pool().unwrap()).await.unwrap_err();
    assert_eq!(
        busy.as_database_error().unwrap().code().as_deref(),
        Some("55P03")
    );
    tx.commit().await.unwrap();
    let history = load_set_history(&b, &tenant, KEY, 10).await.unwrap();
    assert_eq!(history.actions.len(), 1);
    assert_eq!(history.actions[0].actor_uid, "ops");
    assert!(matches!(
        history.actions[0].decision_id.as_deref(),
        Some("first" | "second")
    ));
    let reader = token_with_sets(
        &tenant,
        "reader",
        &["mcp", "evidence_read", "evidence_code"],
        Some(&["evidence", "lab"]),
    );
    assert!(!munarium_access::is_valid_mcp_set_name(KEY));
    assert!(munarium_access::issue_with_mcp_sets(
        SECRET,
        "reader",
        &tenant,
        0,
        vec![],
        vec!["mcp".into()],
        None,
        Some(vec![KEY.into()]),
        3600,
        "tok-invalid".into()
    )
    .is_err());
    assert!(resolve_for_request(&a, &tenant, KEY, true).await.is_err());
    assert!(!load_tenant_snapshot(&b, &tenant)
        .await
        .unwrap()
        .operator_sets
        .iter()
        .any(|s| s.name == KEY));
    for path in ["/mcp/evidence", "/mcp/lab"] {
        assert_eq!(
            tool_names(&rpc_on(&router, path, &reader, "tools/list", json!({})).await),
            tools
        );
    }
    // Admission saw the switch on. The completion transaction on replica B
    // must see a change committed by A before it takes the release lock.
    assert!(switch_on(&b, &tenant).await);
    let mut release = b.pg_pool().unwrap().begin().await.unwrap();
    apply_reviewed_change(&a, &tenant, &change(KEY, false), "ops", "stop")
        .await
        .unwrap();
    for path in ["/mcp/evidence", "/mcp/lab"] {
        let call = rpc_on(
            &router,
            path,
            &reader,
            "tools/call",
            json!({"name":"compute_evidence","arguments":{"mode":"describe","evidence_id":"ev-1"}}),
        )
        .await;
        assert_eq!(problem_slug(&call.body["result"]), "mcp-tool-unavailable");
        assert_eq!(
            tool_names(&rpc_on(&router, path, &reader, "tools/list", json!({})).await),
            ["get_evidence"]
        );
    }
    assert!(!switch_on(&b, &tenant).await);
    assert!(!crate::mcp_compute_switch::enabled_on(&b, &mut release, &tenant).await);
    release.commit().await.unwrap();

    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("switch.json");
    let write = |on| {
        let bytes = serde_json::to_vec(&json!({
            "version":1,
            "sets":[{"tenant":tenant,"name":"evidence","enabled":true}],
            "compute_evidence":[{"tenant":tenant,"enabled":on,"changed_by":"ops","decision_id":"test"}]
        })).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        bytes
    };
    let mut document = ToolSetsFile::parse(&write(true)).unwrap();
    document.path = Some(path.clone());
    let file_state = mem_state(McpSettings {
        tool_sets_enabled: true,
        tool_sets_file: Some(Arc::new(document)),
        ..enabled()
    })
    .await;
    let mut release = b.pg_pool().unwrap().begin().await.unwrap();
    assert!(crate::mcp_compute_switch::enabled_on(&file_state, &mut release, &tenant).await);
    write(false);
    assert!(!crate::mcp_compute_switch::enabled_on(&file_state, &mut release, &tenant).await);
    release.commit().await.unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_invocations WHERE tenant_id=$1")
        .bind(&tenant)
        .fetch_one(b.pg_pool().unwrap())
        .await
        .unwrap();
    assert_eq!(count, 0);
}

#[cfg(not(feature = "code-mode"))]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "requires isolated PostgreSQL")]
async fn code_mode_switch_postgres_previous_catalog_reads_newer_settings() {
    // Rows from a newer replica in a database shared during rolling upgrade.
    let url = required_database();
    let tenant = format!("previous-{}", uuid::Uuid::new_v4().simple());
    let (state, router) = tool_sets_pg_app(
        &url,
        &tenant,
        "previous",
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
    )
    .await;
    let mut tx = state.pg_pool().unwrap().begin().await.unwrap();
    for statement in [
        "INSERT INTO mcp_builtin_tool_set_states(tenant_id,name,enabled,updated_at,updated_by)
         VALUES ($1,'evidence',true,now(),'ops'),($1,'munarium-compute_evidence',true,now(),'ops')",
        "INSERT INTO mcp_tool_sets(tenant_id,name,current_version,enabled,retired,updated_by)
         VALUES ($1,'lab',1,true,false,'ops')",
        "INSERT INTO mcp_tool_set_versions(tenant_id,name,version,tools,created_by)
         VALUES ($1,'lab',1,ARRAY['get_evidence','compute_evidence'],'ops')",
    ] {
        sqlx::query(statement)
            .bind(&tenant)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let reader = token_with_sets(
        &tenant,
        "reader",
        &["mcp", "evidence_read", "evidence_code"],
        Some(&["lab", "evidence"]),
    );
    assert_eq!(
        tool_names(&rpc_on(&router, "/mcp/lab", &reader, "tools/list", json!({})).await),
        ["get_evidence"]
    );
    assert_eq!(
        rpc_on(&router, "/mcp/evidence", &reader, "tools/list", json!({}))
            .await
            .status,
        404
    );
    let call = rpc_on(
        &router,
        "/mcp/lab",
        &reader,
        "tools/call",
        json!({"name":"compute_evidence","arguments":{"mode":"describe","evidence_id":"ev-1"}}),
    )
    .await;
    assert_eq!(call.body["error"]["code"], -32602);
}

/// §6: the table is closed. Every routed form targets an allowlisted native
/// route that exists, no excluded plane is reachable by any tool, and the
/// listing is deterministic and tenant-data free.
#[test]
fn the_compiled_table_is_closed() {
    use crate::mcp_tools::{CATALOG, ROUTE_ALLOWLIST};
    assert_eq!(
        crate::mcp_tool_sets::RESEARCH_TOOLS,
        [
            "list",
            "search",
            "ask",
            "get_session",
            "close_session",
            "get_evidence"
        ]
    );
    for name in crate::mcp_tool_sets::RESEARCH_TOOLS {
        assert!(crate::mcp_tools::find(name).is_some(), "{name}");
    }
    let contract = crate::openapi::doc();
    for t in CATALOG {
        assert!(
            !t.scopes.is_empty()
                && t.scopes
                    .iter()
                    .all(|scope| munarium_access::KNOWN_SCOPES.contains(scope)),
            "{}",
            t.name
        );
    }
    let routes = crate::mcp_tools::tested_routes();
    assert_eq!(routes, ROUTE_ALLOWLIST.iter().copied().collect());
    for (_, template) in ROUTE_ALLOWLIST {
        assert!(contract.paths.paths.contains_key(*template), "{template}");
        for excluded in [
            "/v1/indexes",
            "/v1/index-",
            "/v1/collections",
            "/v1/shapes",
            "/v1/runs",
            "/v1/authoring",
            "/v1/chronology-rules",
            "/v1/sources",
            "/v1/ingest",
            "/v1/versions",
            "/v1/claims",
            "/v1/providers",
            "/v1/max-tokens",
            "/v1/monetary",
            "/v1/access-tokens",
            "/v1/reports",
            "/admin",
            "/v1/command-recovery",
            "/v1/session-holds",
            "/v1/source-retention",
            "/v1/platform",
            "/v1/retrieval-rollout",
            "/v1.2/vocabulary",
        ] {
            assert!(
                !template.starts_with(excluded),
                "{template} is excluded (§6)"
            );
        }
        assert!(
            !template.ends_with("/governance") && !template.contains("/vocabulary"),
            "{template}"
        );
    }
    // Evidence writes are never reachable: only the two GET readers.
    assert!(ROUTE_ALLOWLIST
        .iter()
        .filter(|(_, t)| t.starts_with("/v1/evidence"))
        .all(|(m, _)| *m == "GET"));
}

// ===========================================================================
// PostgreSQL
// ===========================================================================

struct Abort(tokio::task::JoinHandle<()>);
impl Drop for Abort {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A recording ollama-compatible provider: counts physical arrivals and
/// reports `input`/`output` usage per call.
struct Recorder {
    last_prompt: Arc<std::sync::Mutex<String>>,
    arrivals: Arc<AtomicUsize>,
    endpoint: String,
    _server: Abort,
}

async fn recorder(input: u64, output: u64) -> Recorder {
    let arrivals = Arc::new(AtomicUsize::new(0));
    let seen = arrivals.clone();
    let last_prompt = Arc::new(std::sync::Mutex::new(String::new()));
    let recorded = last_prompt.clone();
    let app = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(move |axum::Json(body): axum::Json<Value>| {
            let seen = seen.clone();
            *recorded.lock().unwrap() = body["messages"].to_string();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                // A structured (schema-constrained) answer for /v1.2/query,
                // plain text for session turns and expansion.
                let content = if body.get("format").is_some() {
                    json!({"status": "supported", "answer": "The alpha archive is described.",
                        "citations": [{"id": "p1", "quote": "Fictional orchid archive evidence from alpha."}]})
                    .to_string()
                } else {
                    "The fictional orchid archive is described [alpha].".to_string()
                };
                axum::Json(json!({"done": true, "done_reason": "stop",
                    "message": {"role": "assistant", "content": content},
                    "prompt_eval_count": input, "eval_count": output}))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let server = Abort(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap()
    }));
    Recorder {
        last_prompt,
        arrivals,
        endpoint,
        _server: server,
    }
}

async fn indexed(state: &AppState, tenant: &str, name: &str, level: i32, text: &[u8]) -> String {
    let retrieval = state.retrieval_for(tenant).unwrap();
    let collection = retrieval
        .ensure_collection(name, "article@1", level, &[], None)
        .await
        .unwrap();
    let (source, _, _) = retrieval
        .put_source(
            "",
            "text/plain",
            &format!("{name}.txt"),
            Some("article@1"),
            text,
        )
        .await
        .unwrap();
    retrieval
        .bind_source(&collection.id, &source, None)
        .await
        .unwrap();
    retrieval
        .build_collection_index(&collection.id, 400, 1, true)
        .await
        .unwrap();
    collection.id
}

struct Fixture {
    url: String,
    tenant: String,
    a: Arc<AppState>,
    ra: axum::Router,
    rec: Recorder,
    alpha: String,
    beta: String,
}

fn policy(
    tenant: &str,
    owner: Option<&str>,
    request: Option<u64>,
    daily: Option<u64>,
) -> crate::mcp_generation::GenerationPolicy {
    let mut entries = Vec::new();
    for c in ["alpha", "beta"] {
        let mut e = json!({"tenant": tenant, "collection": c});
        if let Some(o) = owner {
            e["budget_owner"] = json!(o);
        }
        if let Some(r) = request {
            e["request_tokens"] = json!(r);
        }
        if let Some(d) = daily {
            e["daily_tokens"] = json!(d);
        }
        entries.push(e);
    }
    crate::mcp_generation::GenerationPolicy::parse(
        &json!({"version": 1, "collections": entries}).to_string(),
    )
    .unwrap()
}

/// A second replica over the same database with its own settings.
async fn replica(
    f: &Fixture,
    settings: McpSettings,
    instance: &str,
) -> (Arc<AppState>, axum::Router) {
    let state = AppState::new_with_mcp(config(Some(f.url.clone()), &f.tenant, instance), settings)
        .await
        .unwrap();
    state.fleet.set_environment(&state.fleet.replica_id);
    crate::replica_fleet::beat(&state).await.unwrap();
    apply_provider(&state, &f.tenant, &f.rec.endpoint).await;
    let router = crate::rest::router(state.clone());
    (state, router)
}

async fn apply_provider(state: &AppState, tenant: &str, endpoint: &str) {
    apply_named(state, tenant, "fixture", endpoint).await;
}

async fn apply_named(state: &AppState, tenant: &str, name: &str, endpoint: &str) {
    {
        state
            .providers
            .apply(tenant, &format!(
                "apiVersion: munarium.ioka.io/v1\nkind: ProviderConfig\nmetadata: {{ name: {name} }}\nspec:\n  provider: ollama\n  endpoint: {endpoint}\n  models: {{ complete: [fixture], fast: fixture, capable: fixture }}\n"
            ))
            .await
            .unwrap();
    }
}

async fn fixture(url: String, settings: McpSettings) -> Fixture {
    let tenant = format!("mcp-{}", uuid::Uuid::new_v4().simple());
    let a = AppState::new_with_mcp(config(Some(url.clone()), &tenant, "mcp-a"), settings)
        .await
        .unwrap();
    let rec = recorder(30, 10).await;
    apply_provider(&a, &tenant, &rec.endpoint).await;
    let alpha = indexed(
        &a,
        &tenant,
        "alpha",
        0,
        b"Fictional orchid archive evidence from alpha.",
    )
    .await;
    let beta = indexed(
        &a,
        &tenant,
        "beta",
        0,
        b"Fictional orchid archive notes from beta.",
    )
    .await;
    indexed(
        &a,
        &tenant,
        "hidden",
        5,
        b"Fictional orchid archive ledger, restricted.",
    )
    .await;
    for (name, collections, expansion, provider) in [
        ("handbook", "alpha, beta", false, "fixture"),
        ("expander", "alpha", true, "fixture"),
        ("secret", "hidden", false, "fixture"),
    ] {
        let retrieval = if expansion {
            "  retrieval:\n    modelQueryExpansion: { maxTerms: 4, maxTokens: 64, required: false }\n"
        } else {
            ""
        };
        let expansion_task = if expansion {
            format!("      query_expansion: {{ provider: {provider}, tier: fast }}\n")
        } else {
            String::new()
        };
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: {{ name: {name}, version: 1 }}\nspec:\n  collections: [{}]\n{retrieval}  models:\n    tasks:\n{expansion_task}      completion: {{ provider: {provider}, tier: fast }}\n  completion: {{ promptTemplate: \"{{query}}\\n{{context}}\", maxTokens: 64 }}\n  steps: [{{ buildIndex: {{}} }}]\n",
            collections
                .split(", ")
                .map(|c| format!("{{ name: {c}, shape: article@1 }}"))
                .collect::<Vec<_>>()
                .join(", ")
        );
        sqlx::query("INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, $2, $3)")
            .bind(&tenant)
            .bind(format!("{name}@1"))
            .bind(yaml)
            .execute(a.pg_pool().unwrap())
            .await
            .unwrap();
    }
    let ra = crate::rest::router(a.clone());
    // A stateless `ask` (POST /v1.2/query) without a governance policy uses
    // the tenant's vocabulary model routing: point it at the recorder, with
    // background vocabulary generation off.
    let get = ra
        .clone()
        .oneshot(
            axum::http::Request::get("/v1.2/vocabulary-settings")
                .header("authorization", format!("Bearer {RW}"))
                .header("x-munarium-uid", "operator")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let mut settings: Value =
        serde_json::from_slice(&to_bytes(get.into_body(), 1 << 20).await.unwrap()).unwrap();
    settings["provider"] = json!("fixture");
    settings["auto_generate"] = json!(false);
    let put = ra
        .clone()
        .oneshot(
            axum::http::Request::put("/v1.2/vocabulary-settings")
                .header("authorization", format!("Bearer {RW}"))
                .header("x-munarium-uid", "operator")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(settings.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(put.status(), 200);
    Fixture {
        url,
        tenant,
        a,
        ra,
        rec,
        alpha,
        beta,
    }
}

impl Fixture {
    fn tok(&self, uid: &str, level: i32, scopes: &[&str]) -> String {
        token(&self.tenant, uid, level, scopes, None)
    }

    fn reader(&self, uid: &str) -> String {
        self.tok(uid, 0, &["mcp", "query", "evidence_read"])
    }

    async fn native(
        &self,
        method: &str,
        path: &str,
        tok: &str,
        uid: &str,
        body: Option<Value>,
    ) -> (u16, Vec<u8>) {
        let mut b = axum::http::Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {tok}"))
            .header("x-munarium-uid", uid)
            .header("content-type", "application/json");
        if method == "GET" {
            b = b.header("accept", "application/json");
        }
        let resp = self
            .ra
            .clone()
            .oneshot(
                b.body(match body {
                    Some(v) => axum::body::Body::from(v.to_string()),
                    None => axum::body::Body::empty(),
                })
                .unwrap(),
            )
            .await
            .unwrap();
        let status = resp.status().as_u16();
        (
            status,
            to_bytes(resp.into_body(), 64 << 20).await.unwrap().to_vec(),
        )
    }

    async fn sessions_of(&self, uid: &str) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM sessions WHERE tenant_id = $1 AND uid = $2")
            .bind(&self.tenant)
            .bind(uid)
            .fetch_one(self.a.pg_pool().unwrap())
            .await
            .unwrap()
    }

    async fn invocations(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM mcp_invocations WHERE tenant_id = $1")
            .bind(&self.tenant)
            .fetch_one(self.a.pg_pool().unwrap())
            .await
            .unwrap()
    }

    async fn attempts(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM mcp_token_attempts WHERE tenant_id = $1 AND state <> 'released'",
        )
        .bind(&self.tenant)
        .fetch_one(self.a.pg_pool().unwrap())
        .await
        .unwrap()
    }
}

fn database() -> Option<String> {
    match std::env::var("MUNARIUM_TEST_DATABASE_URL") {
        Ok(u) => Some(u),
        Err(_) => {
            eprintln!("ClearView MCP PostgreSQL tests NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            None
        }
    }
}

/// The database of a test that is ignored when it is built without one. Built
/// with one and run without it, the test fails: it checked nothing.
fn required_database() -> String {
    database().expect("MUNARIUM_TEST_DATABASE_URL must be set to run this test")
}

fn session_of(result: &Value) -> String {
    result["structuredContent"]["session_id"]
        .as_str()
        .unwrap_or_else(|| panic!("no session id: {result}"))
        .to_string()
}

async fn native_session(f: &Fixture, bearer: &str, uid: &str, runbook: &str) -> String {
    let (status, body) = f
        .native(
            "POST",
            &format!("/v1/runbooks/{runbook}/sessions"),
            bearer,
            uid,
            None,
        )
        .await;
    assert_eq!(status, 200);
    serde_json::from_slice::<munarium_api_types::CreateSessionResponse>(&body)
        .unwrap()
        .session_id
}

fn paid() -> McpSettings {
    McpSettings {
        enabled: true,
        paid_tools: true,
        ..Default::default()
    }
}

#[tokio::test]
async fn a2_live_policy_mismatch_refuses_generation_until_fleet_converges() {
    let Some(url) = database() else { return };
    let f = fixture(url, enabled()).await;
    let policy_a = McpSettings {
        generation: policy(&f.tenant, Some("library"), Some(100_000), Some(1_000_000)),
        ..paid()
    };
    let policy_b = McpSettings {
        generation: policy(&f.tenant, Some("library"), Some(90_000), Some(1_000_000)),
        ..paid()
    };
    let (a, ra) = replica(&f, policy_a.clone(), "policy-a").await;
    let (b, rb) = replica(&f, policy_b, "policy-b").await;
    b.fleet.set_environment(&a.fleet.environment());
    crate::replica_fleet::beat(&b).await.unwrap();
    let tok = f.reader("fleet-reader");
    let question = || {
        json!({
            "operation_key": fresh_key(), "question": "What is in the orchid archive?",
            "collections": ["alpha"]
        })
    };
    for router in [&ra, &rb] {
        let result = tool(router, &tok, "ask", question()).await;
        assert_eq!(
            problem_slug(&result),
            "mcp-generation-not-authorized",
            "{result}"
        );
    }
    assert_eq!(f.rec.arrivals.load(Ordering::SeqCst), 0);
    assert_eq!(f.attempts().await, 0);
    let report = crate::scale_diagnostics::op_scale_report(&a, &f.tenant).await;
    assert_eq!(
        report.replica_membership.mcp_generation_policy_mismatch,
        Some(true)
    );
    assert!(crate::scale_diagnostics::health_section(&report)
        .contains("live replicas disagree on the MCP generation policy"));

    // Replace the differing replica; a heartbeat from a separate environment
    // above and the expired heartbeat in this environment do not count.
    let (replacement, _) = replica(&f, policy_a, "policy-b-restarted").await;
    replacement.fleet.set_environment(&a.fleet.environment());
    crate::replica_fleet::beat(&replacement).await.unwrap();
    sqlx::query(
        "UPDATE server_replica_heartbeats SET expires_at = now()
          WHERE environment_id = $1 AND replica_id = $2",
    )
    .bind(a.fleet.environment())
    .bind(&b.fleet.replica_id)
    .execute(a.pg_pool().unwrap())
    .await
    .unwrap();
    let result = tool(&ra, &tok, "ask", question()).await;
    assert_eq!(result["isError"], false, "{result}");
    assert!(f.rec.arrivals.load(Ordering::SeqCst) > 0);
    let report = crate::scale_diagnostics::op_scale_report(&a, &f.tenant).await;
    assert_eq!(
        report.replica_membership.mcp_generation_policy_mismatch,
        Some(false)
    );
}

#[tokio::test]
async fn multi_collection_history_level() {
    check_comparison_history(4, vec![], "beta").await;
}

#[tokio::test]
async fn multi_collection_history_compartment() {
    check_comparison_history(0, vec!["internal"], "beta").await;
}

#[tokio::test]
async fn multi_collection_history_missing_name() {
    check_comparison_history(0, vec![], "renamed").await;
}

async fn check_comparison_history(level: i32, compartments: Vec<&str>, name: &str) {
    use munarium_proto::mmp::v1::{session_service_server::SessionService, GetSessionRequest};
    use prost::Message;
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let pool = f.a.pg_pool().unwrap();
    let uid = "history-reader";
    let reader = f.reader(uid);
    let yaml: String = sqlx::query_scalar(
        "SELECT yaml FROM runbooks WHERE tenant_id=$1 AND runbook_ref='handbook@1'",
    )
    .bind(&f.tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    let yaml = yaml
        .replace("name: handbook,", "name: comparison,")
        .replace("promptTemplate:", "multiCollection: true, promptTemplate:");
    sqlx::query(
        "INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, 'comparison@1', $2)",
    )
    .bind(&f.tenant)
    .bind(yaml)
    .execute(pool)
    .await
    .unwrap();
    let id = native_session(&f, &reader, uid, "comparison").await;
    let legacy = native_session(&f, &reader, uid, "handbook").await;
    let path = format!("/v1/sessions/{id}");
    let old = format!("/v1/sessions/{legacy}");
    for session in [&path, &old] {
        let (status, _) = f
            .native(
                "POST",
                &format!("{session}/turns"),
                &reader,
                uid,
                Some(json!({"query":"orchid","complete":true})),
            )
            .await;
        assert_eq!(status, 200);
    }
    let (status, original) = f.native("GET", &path, &reader, uid, None).await;
    assert_eq!(status, 200);
    let transcript: Value = serde_json::from_slice(&original).unwrap();
    let report = &transcript["turns"][0]["completion"]["multi_collection"];
    assert_eq!(report["compared"], json!(["alpha", "beta"]));
    assert_eq!(report["conflicts"], json!([]));
    let service = crate::grpc_platform::SessionSvc { state: f.a.clone() };
    let request = || {
        let mut r = tonic::Request::new(GetSessionRequest {
            session_id: id.clone(),
        });
        r.metadata_mut()
            .insert("authorization", format!("Bearer {reader}").parse().unwrap());
        r.metadata_mut()
            .insert("munarium-uid", uid.parse().unwrap());
        r
    };
    let original_grpc = service
        .get_session(request())
        .await
        .unwrap()
        .into_inner()
        .encode_to_vec();
    {
        sqlx::query("UPDATE collections SET access_level=$3,compartments=$4,name=$5 WHERE tenant_id=$1 AND id=$2")
            .bind(&f.tenant).bind(&f.beta).bind(level).bind(compartments).bind(name).execute(pool).await.unwrap();
        for (method, route) in [("GET", path.clone()), ("POST", format!("{path}/close"))] {
            let (status, problem) = f.native(method, &route, &reader, uid, None).await;
            assert_eq!(status, 403, "{method}");
            let error = String::from_utf8(problem).unwrap();
            assert!(error.contains("session access required") && !error.contains("beta"));
        }
        for problem in [
            service.get_session(request()).await.unwrap_err(),
            service
                .close_session(
                    request().map(|r| munarium_proto::mmp::v1::CloseSessionRequest {
                        session_id: r.session_id,
                    }),
                )
                .await
                .unwrap_err(),
        ] {
            assert_eq!(problem.code(), tonic::Code::PermissionDenied);
            assert!(!problem.message().contains("beta"));
        }
        let projection = tool(
            &f.ra,
            &reader,
            "get_session",
            json!({"session_id":id,"ordinal":1}),
        )
        .await;
        assert_eq!(problem_slug(&projection), "forbidden", "{projection}");
        assert!(!projection.to_string().contains("beta"));
        assert_eq!(f.native("GET", &old, &reader, uid, None).await.0, 403);
        // Close now succeeds before disclosure is refused. Only state
        // changes in the subsequent static and restored reads.
        let mut expected: munarium_api_types::SessionResponse =
            serde_json::from_slice(&original).unwrap();
        expected.state = "closed".into();
        let original = serde_json::to_vec(&expected).unwrap();
        let mut expected_rpc =
            munarium_proto::mmp::v1::GetSessionResponse::decode(original_grpc.as_slice()).unwrap();
        expected_rpc.state = "closed".into();
        let original_grpc = expected_rpc.encode_to_vec();
        assert_eq!(f.native("GET", &path, RW, uid, None).await.1, original);
        if level > 0 {
            let manager = AppState::new_with_mcp(
                broker_config(Some(f.url.clone()), &f.tenant, "history-manager", 3600),
                paid(),
            )
            .await
            .unwrap();
            let mut r = request();
            r.metadata_mut()
                .insert("authorization", format!("Bearer {MGMT}").parse().unwrap());
            let service = crate::grpc_platform::SessionSvc { state: manager };
            assert_eq!(
                service
                    .get_session(r)
                    .await
                    .unwrap()
                    .into_inner()
                    .encode_to_vec(),
                original_grpc
            );
        }
        sqlx::query("UPDATE collections SET access_level=0,compartments='{}',name='beta' WHERE tenant_id=$1 AND id=$2")
            .bind(&f.tenant).bind(&f.beta).execute(pool).await.unwrap();
        assert_eq!(f.native("GET", &path, &reader, uid, None).await.1, original);
        assert_eq!(
            service
                .get_session(request())
                .await
                .unwrap()
                .into_inner()
                .encode_to_vec(),
            original_grpc
        );
    }
    if level > 0 {
        sqlx::query("UPDATE collections SET status='removed' WHERE tenant_id=$1 AND id=$2")
            .bind(&f.tenant)
            .bind(&f.beta)
            .execute(pool)
            .await
            .unwrap();
        assert_eq!(f.native("GET", &path, &reader, uid, None).await.0, 403);
        sqlx::query("UPDATE collections SET status='active' WHERE tenant_id=$1 AND id=$2")
            .bind(&f.tenant)
            .bind(&f.beta)
            .execute(pool)
            .await
            .unwrap();
        munarium_store_pg::source_retention::change(pool, &f.tenant, "alpha.txt", "deny")
            .await
            .unwrap();
        let (status, problem) = f.native("GET", &path, &reader, uid, None).await;
        assert_eq!(status, 410);
        assert!(!String::from_utf8(problem)
            .unwrap()
            .contains("multi_collection"));
    }
}

#[tokio::test]
async fn multi_collection_mcp_turn() {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let mut settings = paid();
    settings.generation = policy(&f.tenant, Some("library"), Some(100_000), Some(1_000_000));
    let (_, router) = replica(&f, settings, "mcp-comparison").await;
    let token = f.reader("comparison-reader");
    let pool = f.a.pg_pool().unwrap();
    let template: String = sqlx::query_scalar(
        "SELECT yaml FROM runbooks WHERE tenant_id = $1 AND runbook_ref = 'handbook@1'",
    )
    .bind(&f.tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    let mut previous = None;
    for (name, option) in [
        ("original", ""),
        ("disabled", "multiCollection: false, "),
        ("enabled", "multiCollection: true, "),
    ] {
        let yaml = template
            .replace("name: handbook,", &format!("name: {name},"))
            .replace("promptTemplate:", &format!("{option}promptTemplate:"));
        sqlx::query("INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, $2, $3)")
            .bind(&f.tenant)
            .bind(format!("{name}@1"))
            .bind(yaml)
            .execute(pool)
            .await
            .unwrap();
        let wire = rpc(
            &router,
            &token,
            "tools/call",
            json!({"name":"ask","arguments":{
                "operation_key":fresh_key(),"runbook":name,"query":"orchid","complete":true
            }}),
        )
        .await;
        assert_eq!(wire.status, 200);
        let res = wire.body["result"].clone();
        assert_eq!(res["isError"], false, "{res}");
        let turn = &res["structuredContent"];
        if name != "enabled" {
            assert!(turn["completion"].get("multi_collection").is_none());
            let bytes = std::str::from_utf8(&wire.bytes)
                .unwrap()
                .replace(&session_of(&res), "session");
            if let Some(first) = previous {
                assert_eq!(bytes, first);
            }
            previous = Some(bytes);
            continue;
        }
        let report = &turn["completion"]["multi_collection"];
        assert_eq!(report["exhaustive"], false, "{turn}");
        let page = tool(
            &router,
            &token,
            "get_session",
            json!({"session_id":session_of(&res),"ordinal":turn["ordinal"]}),
        )
        .await;
        assert_eq!(
            page["structuredContent"]["turns"][0]["completion"]["multi_collection"],
            *report
        );
    }
}

/// A5-T1 / A5-T4: all six tools through `/mcp`, each compared with its
/// actual native result where one exists; the filtered listings and their
/// page boundaries; the session projection's native field values.
#[tokio::test]
async fn statement_support_in_mcp_ask_and_stored_turn() {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let mut settings = paid();
    settings.generation = policy(&f.tenant, Some("library"), Some(100_000), Some(1_000_000));
    let (_, router) = replica(&f, settings, "mcp-support").await;
    let token = f.reader("support-reader");
    let pool = f.a.pg_pool().unwrap();
    let template: String = sqlx::query_scalar(
        "SELECT yaml FROM runbooks WHERE tenant_id = $1 AND runbook_ref = 'handbook@1'",
    )
    .bind(&f.tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    for mode in ["disclose", "refuse"] {
        let name = format!("receipt-{mode}");
        let yaml = template
            .replace("name: handbook,", &format!("name: {name},"))
            .replace(
                "promptTemplate:",
                &format!("statementSupport: {mode}, promptTemplate:"),
            );
        sqlx::query("INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, $2, $3)")
            .bind(&f.tenant)
            .bind(format!("{name}@1"))
            .bind(yaml)
            .execute(pool)
            .await
            .unwrap();
        let res = tool(
            &router,
            &token,
            "ask",
            json!({
                "operation_key":fresh_key(),"runbook":name,"query":"orchid","complete":true
            }),
        )
        .await;
        if mode == "refuse" {
            assert_eq!(problem_slug(&res), "statement-support-refused", "{res}");
            assert!(!res
                .to_string()
                .contains("The fictional orchid archive is described"));
        } else {
            assert_eq!(res["isError"], false, "{res}");
            let receipt = &res["structuredContent"]["completion"]["statement_support"];
            assert_eq!(receipt["unsupported"], 1, "{res}");
            let projection = tool(
                &router,
                &token,
                "get_session",
                json!({
                    "session_id":session_of(&res),"ordinal":res["structuredContent"]["ordinal"]
                }),
            )
            .await;
            assert_eq!(
                &projection["structuredContent"]["turns"][0]["completion"]["statement_support"],
                receipt
            );
        }
    }
}

#[tokio::test]
async fn a5_the_six_tools_with_native_parity() {
    let Some(url) = database() else { return };
    let mut settings = paid();
    let t = format!("mcp-{}", uuid::Uuid::new_v4().simple());
    let _ = t;
    settings.generation = crate::mcp_generation::GenerationPolicy::default();
    let mut f = fixture(url, settings).await;
    // The generation policy names this fixture's tenant.
    let mut s = paid();
    s.generation = policy(&f.tenant, Some("library"), Some(100_000), Some(1_000_000));
    let (a, ra) = replica(&f, s, "mcp-a2").await;
    f.a = a;
    f.ra = ra;
    let uid = "parity-user";
    let tok = f.reader(uid);
    let r = &f.ra;

    // Filtering by clearance and compartment precedes counts and cursors.
    f.a.retrieval_for(&f.tenant)
        .unwrap()
        .ensure_collection("aardvark", "article@1", 0, &["restricted".into()], None)
        .await
        .unwrap();
    let page1 = tool(r, &tok, "list", json!({"kind": "collections", "limit": 1})).await;
    assert_eq!(page1["_meta"][crate::mcp_tools::RESULT_KIND], "projection");
    let p = &page1["structuredContent"];
    assert_eq!(p["total"], 2, "{page1}");
    assert_eq!(p["collections"][0]["name"], "alpha");
    let cursor = p["next_cursor"].as_str().unwrap().to_string();
    let page2 = tool(
        r,
        &tok,
        "list",
        json!({"kind": "collections", "limit": 1, "cursor": cursor}),
    )
    .await;
    assert_eq!(page2["structuredContent"]["collections"][0]["name"], "beta");
    assert!(page2["structuredContent"]["next_cursor"].is_null());
    let text: Value = serde_json::from_str(page2["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(
        text, page2["structuredContent"],
        "text and structured agree"
    );
    // A cursor bound to another caller's authority is refused, not reused.
    let other = f.tok(uid, 5, &["mcp", "query"]);
    let res = tool(
        r,
        &other,
        "list",
        json!({"kind": "collections", "cursor": cursor}),
    )
    .await;
    assert_eq!(problem_slug(&res), "invalid-input");
    let wrong_kind = tool(
        r,
        &tok,
        "list",
        json!({"kind": "runbooks", "cursor": cursor}),
    )
    .await;
    assert_eq!(problem_slug(&wrong_kind), "invalid-input");
    let mut compartment_claims = munarium_access::verify(SECRET, &tok).unwrap();
    compartment_claims.cmp = vec!["restricted".into()];
    let compartment_reader = munarium_access::mint(SECRET, &compartment_claims).unwrap();
    let compartment_page = tool(
        r,
        &compartment_reader,
        "list",
        json!({"kind": "collections", "limit": 1}),
    )
    .await;
    assert_eq!(compartment_page["structuredContent"]["total"], 3);
    assert_eq!(
        compartment_page["structuredContent"]["collections"][0]["name"],
        "aardvark"
    );
    let compartment_cursor = tool(
        r,
        &compartment_reader,
        "list",
        json!({"kind": "collections", "cursor": cursor}),
    )
    .await;
    assert_eq!(problem_slug(&compartment_cursor), "invalid-input");
    // A cleared caller sees `hidden` too, beyond the first page.
    let cleared = tool(
        r,
        &other,
        "list",
        json!({"kind": "collections", "limit": 2}),
    )
    .await;
    assert_eq!(cleared["structuredContent"]["total"], 3);

    // List runbooks. `secret` (only hidden collections) is not listed, and
    // the projection carries no YAML.
    let rb = tool(r, &tok, "list", json!({"kind": "runbooks"})).await;
    let names: Vec<&str> = rb["structuredContent"]["runbooks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|x| x["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, vec!["expander", "handbook"]);
    assert!(!rb.to_string().contains("apiVersion"));

    // Compare search with the native response.
    let args = json!({"query": "orchid archive", "collection": "alpha", "top_k": 3});
    let mut call = args.clone();
    call["operation_key"] = fresh_key();
    let mcp = tool(r, &tok, "search", call).await;
    assert_eq!(mcp["_meta"][crate::mcp_tools::RESULT_KIND], "native");
    let (status, native) = f
        .native("POST", "/v1.2/search", &tok, uid, Some(args))
        .await;
    assert_eq!(status, 200);
    assert_eq!(
        mcp["structuredContent"],
        serde_json::from_slice::<Value>(&native).unwrap()
    );
    assert_eq!(
        serde_json::from_str::<Value>(mcp["content"][0]["text"].as_str().unwrap()).unwrap(),
        mcp["structuredContent"]
    );
    let filter = json!({"source_path_prefixes":["beta"]});
    let restricted = tool(
        r,
        &tok,
        "search",
        json!({
            "operation_key": fresh_key(), "query":"orchid", "collection":"alpha", "filter":filter
        }),
    )
    .await;
    assert_eq!(restricted["structuredContent"]["hits"], json!([]));
    assert_eq!(restricted["structuredContent"]["filter"], filter);
    // A hidden collection is refused exactly as natively (no disclosure).
    let hidden = tool(
        r,
        &tok,
        "search",
        json!({"operation_key": fresh_key(), "query": "orchid", "collection": "hidden"}),
    )
    .await;
    assert_eq!(problem_slug(&hidden), "not-found");
    let hidden_match = tool(
        r,
        &tok,
        "search",
        json!({
            "operation_key": fresh_key(), "query":"orchid", "collection":"hidden",
            "filter":{"source_path_prefixes":["hidden"]}
        }),
    )
    .await;
    assert_eq!(problem_slug(&hidden_match), "not-found");
    assert!(!hidden_match.to_string().contains("restricted."));
    let (status, native) = f
        .native(
            "POST",
            "/v1.2/search",
            &tok,
            uid,
            Some(json!({"query": "orchid", "collection": "hidden"})),
        )
        .await;
    assert_eq!(status, 404);
    assert_eq!(
        hidden["structuredContent"],
        serde_json::from_slice::<Value>(&native).unwrap()
    );

    // Compare a stateless ask using a budgeted synthetic provider with the native shape.
    let before = f.rec.arrivals.load(Ordering::SeqCst);
    let ask = tool(
        r,
        &tok,
        "ask",
        json!({"operation_key": fresh_key(), "question": "What is described?", "collections": ["alpha"]}),
    )
    .await;
    assert_eq!(ask["isError"], false, "{ask}");
    let (status, native) = f
        .native(
            "POST",
            "/v1.2/query",
            &tok,
            uid,
            Some(json!({"question": "What is described?", "collections": ["alpha"]})),
        )
        .await;
    assert_eq!(status, 200);
    let native: Value = serde_json::from_slice(&native).unwrap();
    let keys = |v: &Value| v.as_object().unwrap().keys().cloned().collect::<Vec<_>>();
    assert_eq!(keys(&ask["structuredContent"]), keys(&native));
    let arrivals = f.rec.arrivals.load(Ordering::SeqCst) - before;
    assert!(arrivals >= 1);

    // Open and ask, then continue the same session.
    let opened = tool(
        r,
        &tok,
        "ask",
        json!({"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    assert_eq!(opened["isError"], false, "{opened}");
    let session = session_of(&opened);
    assert_eq!(opened["structuredContent"]["coverage"]["policy"], "require");
    let turn = tool(
        r,
        &tok,
        "ask",
        json!({"operation_key": fresh_key(), "runbook": "handbook", "session_id": session, "query": "orchid archive", "complete": true}),
    )
    .await;
    assert_eq!(turn["isError"], false, "{turn}");
    assert_eq!(turn["structuredContent"]["coverage"]["policy"], "require");
    let ordinal = turn["structuredContent"]["ordinal"].as_u64().unwrap();
    let projection = tool(
        r,
        &tok,
        "get_session",
        json!({"session_id": session, "ordinal": ordinal}),
    )
    .await;
    assert_eq!(
        projection["_meta"][crate::mcp_tools::RESULT_KIND],
        "projection"
    );
    let (status, native) = f
        .native("GET", &format!("/v1/sessions/{session}"), &tok, uid, None)
        .await;
    assert_eq!(status, 200);
    let native: Value = serde_json::from_slice(&native).unwrap();
    let native_turn = native["turns"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["ordinal"].as_u64() == Some(ordinal))
        .unwrap();
    assert_eq!(&projection["structuredContent"]["turns"][0], native_turn);
    let turn: munarium_api_types::SessionTurnDto =
        serde_json::from_value(projection["structuredContent"]["turns"][0].clone()).unwrap();
    assert_eq!(turn.hits, native_turn["hits"]);
    assert_eq!(turn.envelope, native_turn["envelope"]);
    for k in [
        "uid",
        "runbook_ref",
        "access_level",
        "compartments",
        "state",
        "created_at",
    ] {
        assert_eq!(projection["structuredContent"][k], native[k], "{k}");
    }
    let page = tool(
        r,
        &tok,
        "get_session",
        json!({"session_id": session, "limit": 1}),
    )
    .await;
    assert_eq!(
        page["structuredContent"]["turns"].as_array().unwrap().len(),
        1
    );
    let closed = tool(
        r,
        &tok,
        "close_session",
        json!({"operation_key": fresh_key(), "session_id": session}),
    )
    .await;
    assert_eq!(closed["structuredContent"]["state"], "closed");
    let again = tool(
        r,
        &tok,
        "close_session",
        json!({"operation_key": fresh_key(), "session_id": session}),
    )
    .await;
    assert_eq!(
        again["structuredContent"]["state"], "closed",
        "idempotent close"
    );

    // The publication route remains native.
    let (status, _) = f
        .native(
            "GET",
            "/v1.2/collections/alpha/publications/pub-none",
            &tok,
            uid,
            None,
        )
        .await;
    assert_eq!(status, 404);

    // Read the manifest and rows of a synthetic sealed CSV.
    let evidence_id = seal(&f).await;
    let manifest = tool(r, &tok, "get_evidence", json!({"evidence_id": evidence_id})).await;
    let (status, native) = f
        .native(
            "GET",
            &format!("/v1/evidence/{evidence_id}"),
            &tok,
            uid,
            None,
        )
        .await;
    assert_eq!(status, 200, "the read-only grant reads natively too");
    assert_eq!(
        manifest["structuredContent"],
        serde_json::from_slice::<Value>(&native).unwrap()
    );
    let rows = tool(
        r,
        &tok,
        "get_evidence",
        json!({"evidence_id": evidence_id, "rows": {"cursor": 0, "limit": 1}}),
    )
    .await;
    let (_, native) = f
        .native(
            "GET",
            &format!("/v1/evidence/{evidence_id}/rows?from=0&limit=1"),
            &tok,
            uid,
            None,
        )
        .await;
    let mut page: Value = serde_json::from_slice(&native).unwrap();
    page["next_cursor"] = json!(1);
    assert_eq!(rows["structuredContent"], page);
    let rows = tool(
        r,
        &tok,
        "get_evidence",
        json!({"evidence_id": evidence_id, "rows": {"cursor": page["next_cursor"], "limit": 1}}),
    )
    .await;
    assert_eq!(rows["structuredContent"]["from"], 1);
    assert_eq!(
        rows["structuredContent"]["rows"].as_array().unwrap().len(),
        1
    );
    assert_eq!(rows["structuredContent"]["rows"][0]["region"], "AMER");
    assert!(rows["structuredContent"]["next_cursor"].is_null());

    // The tool and action appear in the interaction log and the durable
    // invocation has the new tool name, the execution form and the caller.
    let durable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_invocations WHERE tenant_id = $1 AND uid = $2
         AND tool = 'ask' AND form = 'execute' AND outcome = 'completed'",
    )
    .bind(&f.tenant)
    .bind(uid)
    .fetch_one(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(durable, 3);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let records: Vec<(String, Value)> = sqlx::query_as(
                "SELECT method, request FROM interactions WHERE tenant_id = $1 AND uid = $2
                 AND plane = 'mcp' AND method IN ('tools/call list', 'tools/call ask', 'tools/call get_evidence')",
            )
            .bind(&f.tenant)
            .bind(uid)
            .fetch_all(f.a.pg_pool().unwrap())
            .await
            .unwrap();
            let actions: Vec<_> = records
                .iter()
                .filter_map(|(method, request)| {
                    let name = request["tool"].as_str()?;
                    assert_eq!(method, &format!("tools/call {name}"));
                    assert!(!request.to_string().contains("orchid"));
                    Some((name, request["action"].as_str()?))
                })
                .collect();
            if [
                ("list", "collections"),
                ("list", "runbooks"),
                ("ask", "collections"),
                ("ask", "open_and_ask"),
                ("ask", "ask_turn"),
                ("get_evidence", "manifest"),
                ("get_evidence", "rows"),
            ]
            .into_iter()
            .all(|action| actions.contains(&action))
            {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("MCP interaction records contain the tool and action");
    let (status, report) = f
        .native(
            "GET",
            "/v1/reports/timeseries?window=1h&plane=mcp",
            RW,
            "operator",
            None,
        )
        .await;
    let _ = report;
    assert!(
        status == 200 || status == 403,
        "the mcp plane filter is accepted: {status}"
    );
}

const CSV: &str = "region,amount\nEMEA,2770001.00\nAMER,900000.50\n";

async fn seal(f: &Fixture) -> String {
    seal_table(f, CSV, '2', 0).await
}

/// Seal `csv` as its own table. A different `result` digit gives a different
/// logical result, so the seal is not a replay of an earlier one.
async fn seal_table(f: &Fixture, csv: &str, result: char, access_level: i32) -> String {
    use base64::Engine as _;
    use sha2::Digest as _;
    let sha = |b: &[u8]| format!("sha256:{}", hex::encode(sha2::Sha256::digest(b)));
    let manifest = json!({
        "contract_version": munarium_core::evidence::CONTRACT_VERSION.trim(),
        "canon": "canon@1",
        "tenant": f.tenant,
        "kind": "table",
        "logical_result_hash": format!("sha256:{}", result.to_string().repeat(64)),
        "artifact_hash": sha(csv.as_bytes()),
        "bytes_len": csv.len(),
        "media_type": "text/csv; charset=utf-8",
        "source": { "source_id": "fiction", "source_version": 1, "adapter": "postgres" },
        "versions": { "policy": "policy@1" },
        "schema": { "columns": [
            {"id": "c1", "name": "region", "type": "string", "nullable": false, "key": true},
            {"id": "c2", "name": "amount", "type": "decimal", "nullable": false, "scale": 2}
        ]},
        "identity": { "row_id_rule": "keys", "rows": csv.lines().count() - 1 },
        "completeness": { "truncated": false },
        "snapshot_vector": [{ "source_id": "fiction", "replay_level": "sealed_result" }],
        "execution": { "started_at": "2026-11-20T10:00:00Z", "ended_at": "2026-11-20T10:00:01Z" },
        "authorization_class": { "access_level": access_level, "compartments": [] }
    });
    let body = json!({
        "manifest": manifest,
        "bytes_base64": base64::engine::general_purpose::STANDARD.encode(csv.as_bytes()),
    });
    let (status, out) = f
        .native("POST", "/v1/evidence", RW, "sealer", Some(body))
        .await;
    let out: Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(status, 200, "{out}");
    out["evidence_id"].as_str().unwrap().to_string()
}

/// A4-T1: the read-only grant reads natively, cannot seal, and is refused
/// MCP entry without `mcp`; `mcp` + `query` alone cannot reach the readers.
#[tokio::test]
async fn a4_the_read_only_evidence_grant() {
    let Some(url) = database() else { return };
    let f = fixture(url, enabled()).await;
    let id = seal(&f).await;
    let read_only = f.tok("auditor", 0, &["evidence_read"]);
    let (status, _) = f
        .native(
            "GET",
            &format!("/v1/evidence/{id}"),
            &read_only,
            "auditor",
            None,
        )
        .await;
    assert_eq!(status, 200);
    let (status, _) = f
        .native(
            "GET",
            &format!("/v1/evidence/{id}/rows"),
            &read_only,
            "auditor",
            None,
        )
        .await;
    assert_eq!(status, 200);
    let r = rpc(&f.ra, &read_only, "tools/list", json!({})).await;
    assert_eq!(r.status, 403, "no mcp scope, no entry");
    let seal_attempt = json!({"manifest": {}, "bytes_base64": ""});
    let (status, _) = f
        .native(
            "POST",
            "/v1/evidence",
            &read_only,
            "auditor",
            Some(seal_attempt),
        )
        .await;
    assert_eq!(status, 403, "the read-only grant cannot seal");
    let (status, _) = f
        .native(
            "POST",
            &format!("/v1/evidence/{id}/commit"),
            &read_only,
            "auditor",
            None,
        )
        .await;
    assert_eq!(status, 403, "...or commit");
    // Under-cleared: refused on both planes; cross-tenant: not found.
    let both = f.tok("auditor", 0, &["mcp", "query"]);
    assert_eq!(
        problem_slug(&tool(&f.ra, &both, "get_evidence", json!({"evidence_id": id})).await),
        "scope-missing"
    );
    let elsewhere = token(
        "another-tenant",
        "auditor",
        9,
        &["mcp", "evidence_read"],
        None,
    );
    let res = tool(
        &f.ra,
        &elsewhere,
        "get_evidence",
        json!({"evidence_id": id}),
    )
    .await;
    assert_eq!(res["isError"], true, "{res}");
    // The accesses audit records the MCP reads.
    let readers = f.tok("auditor", 0, &["mcp", "evidence_read"]);
    let ok = tool(
        &f.ra,
        &readers,
        "get_evidence",
        json!({"evidence_id": id, "rows": {}}),
    )
    .await;
    assert_eq!(ok["isError"], false, "{ok}");
    // A v1.4 `evidence` token keeps its native read.
    let v14 = f.tok("matrix", 0, &["evidence"]);
    let (status, _) = f
        .native("GET", &format!("/v1/evidence/{id}"), &v14, "matrix", None)
        .await;
    assert_eq!(status, 200);
}

/// Two tokens each read both pages of the same two-row table. A third reads
/// only one page. Expect two whole-table reads in size class 1-100 and one
/// unlinked native read. Another tenant sees all zeros.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_whole_table_read_summary_is_tenant_scoped_over_postgres() {
    let url = required_database();
    let f = fixture(url, enabled()).await;
    let id = seal(&f).await;

    let reader_a = f.tok("auditor", 0, &["mcp", "evidence_read"]);
    let reader_b = f.tok("auditor", 0, &["mcp", "evidence_read"]);
    let partial_reader = f.tok("auditor", 0, &["mcp", "evidence_read"]);
    // With cursor ordering alone, at most one reader's pages can be adjacent
    // across the boundary between page 0 and page 1. Both need token grouping.
    for (reader, cursor) in [
        (&reader_a, 1),
        (&reader_b, 1),
        (&partial_reader, 0),
        (&reader_a, 0),
        (&reader_b, 0),
    ] {
        let res = tool(
            &f.ra,
            reader,
            "get_evidence",
            json!({"evidence_id": id, "rows": {"cursor": cursor, "limit": 1}}),
        )
        .await;
        assert_eq!(res["isError"], false, "page {cursor}: {res}");
    }

    let native_reader = f.tok("auditor", 0, &["evidence_read"]);
    let (status, _) = f
        .native(
            "GET",
            &format!("/v1/evidence/{id}/rows?from=0&limit=2"),
            &native_reader,
            "auditor",
            None,
        )
        .await;
    assert_eq!(status, 200);

    let summary = crate::evidence_reads::summary_for_tenant(&f.a, &f.tenant)
        .await
        .unwrap();
    assert_eq!(summary.total, 2, "{summary:?}");
    assert_eq!(
        summary.count_for(crate::evidence_reads::TableSizeClass::UpTo100),
        2,
        "{summary:?}"
    );
    for class in crate::evidence_reads::TableSizeClass::ALL {
        if class != crate::evidence_reads::TableSizeClass::UpTo100 {
            assert_eq!(summary.count_for(class), 0, "{class:?}: {summary:?}");
        }
    }
    assert_eq!(summary.unlinked_row_reads, 1, "{summary:?}");

    let other_tenant = format!("other-{}", uuid::Uuid::new_v4().simple());
    let other = crate::evidence_reads::summary_for_tenant(&f.a, &other_tenant)
        .await
        .unwrap();
    assert_eq!(
        other,
        crate::evidence_reads::WholeTableReadSummary::default()
    );
}

/// UX13 over PostgreSQL: a page over the reply bound is not a delivered page,
/// and deleting the records of the calls moves their reads to the row reads
/// with no recorded MCP call.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_undelivered_pages_and_deleted_calls_over_postgres() {
    let url = required_database();
    const LIMIT: usize = 4096;
    let settings = McpSettings {
        result_max_bytes: LIMIT,
        ..enabled()
    };
    // Seal and read through one replica so all requests see the same bytes.
    let f = fixture(url, settings).await;
    let id = seal(&f).await;
    let whole = json!({"evidence_id": id, "rows": {"cursor": 0, "limit": 2}});
    let params = json!({"name": "get_evidence", "arguments": whole});

    // Measure the full modern reply, including metadata. Use a separate token
    // so this successful read cannot mask lost coverage at the boundary.
    let probe = f.tok("auditor", 0, &["mcp", "evidence_read"]);
    let baseline = rpc(&f.ra, &probe, "tools/call", params.clone()).await;
    assert_eq!(
        baseline.body["result"]["isError"], false,
        "{}",
        baseline.body
    );
    let id_len = serde_json::to_vec(&baseline.body["id"]).unwrap().len();
    let room = LIMIT - (baseline.bytes.len() - id_len) - 2; // string quotes
    assert!(room > 0);

    let reader = f.tok("auditor", 0, &["mcp", "evidence_read"]);
    let mut headers = JSON_HEADERS.to_vec();
    headers.extend([
        ("mcp-protocol-version", MODERN),
        ("mcp-method", "tools/call"),
        ("mcp-name", "get_evidence"),
    ]);
    let call = |rpc_id: String| {
        let mut request = modern("tools/call", params.clone());
        request["id"] = Value::String(rpc_id);
        send_raw(
            &f.ra,
            "POST",
            Some(&reader),
            &headers,
            serde_json::to_vec(&request).unwrap(),
        )
    };
    // The escaped newline takes two bytes, putting this reply one byte over.
    let over = "a".repeat(room - 1) + "\n";
    let refused = call(over.clone()).await;
    assert_eq!(refused.status, 200);
    assert_eq!(refused.body["id"], over);
    assert_eq!(refused.body["error"]["code"], -32600, "{}", refused.body);
    assert!(refused.body.get("result").is_none());
    let records: Vec<(Option<String>, Option<i64>)> = sqlx::query_as(
        "SELECT outcome, evidence_table_rows FROM mcp_invocations
          WHERE tenant_id = $1 AND tool = 'get_evidence'
          ORDER BY evidence_table_rows NULLS FIRST",
    )
    .bind(&f.tenant)
    .fetch_all(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(
        records,
        vec![
            (Some("completed".into()), None),
            (Some("completed".into()), Some(2))
        ]
    );
    let summary = crate::evidence_reads::summary_for_tenant(&f.a, &f.tenant)
        .await
        .unwrap();
    assert_eq!((summary.total, summary.unlinked_row_reads), (1, 0));

    let exact = "a".repeat(room);
    let page = call(exact.clone()).await;
    assert_eq!(page.status, 200);
    assert_eq!(page.body["id"], exact);
    assert_eq!(page.bytes.len(), LIMIT);
    assert_eq!(page.body["result"]["isError"], false, "{}", page.body);
    let summary = crate::evidence_reads::summary_for_tenant(&f.a, &f.tenant)
        .await
        .unwrap();
    assert_eq!((summary.total, summary.unlinked_row_reads), (2, 0));

    sqlx::query("DELETE FROM mcp_invocations WHERE tenant_id = $1")
        .bind(&f.tenant)
        .execute(f.a.pg_pool().unwrap())
        .await
        .unwrap();
    let summary = crate::evidence_reads::summary_for_tenant(&f.a, &f.tenant)
        .await
        .unwrap();
    assert_eq!((summary.total, summary.unlinked_row_reads), (0, 3));
}

/// UX13 over PostgreSQL: a token that completes two tables counts once for
/// each, and an empty table counts from row 0. A denied read, and an allowed
/// read whose call then fails, add nothing and are not unlinked reads.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_two_tables_and_refused_reads_over_postgres() {
    use crate::evidence_reads::{summary_for_tenant, TableSizeClass};

    let url = required_database();
    let f = fixture(url, enabled()).await;
    let first = seal(&f).await;
    let second = seal_table(&f, "region,amount\nAPAC,10.00\nLATAM,20.00\n", '3', 0).await;
    let empty = seal_table(&f, "region,amount\n", '4', 0).await;
    // Sealing checks the hash and length. Only a read finds the short row.
    let malformed = seal_table(&f, "region,amount\nAPAC\n", '5', 0).await;
    let restricted = seal_table(&f, "region,amount\nEMEA,30.00\n", '6', 3).await;
    let ids = std::collections::BTreeSet::from([&first, &second, &empty, &malformed, &restricted]);
    assert_eq!(ids.len(), 5, "each seal must be a separate table");

    let a = f.tok("auditor", 0, &["mcp", "evidence_read"]);
    let b = f.tok("auditor", 0, &["mcp", "evidence_read"]);
    // (reader, table, cursor, refused, whole-table reads, of them empty tables)
    for (step, (reader, table, cursor, refused, total, zero)) in [
        (&a, &first, 1, false, 0, 0),
        (&b, &second, 1, false, 0, 0),
        (&a, &second, 1, false, 0, 0),
        (&a, &malformed, 0, true, 0, 0),
        (&a, &restricted, 0, true, 0, 0),
        (&a, &second, 0, false, 1, 0),
        (&a, &first, 0, false, 2, 0),
        (&a, &empty, 0, false, 3, 1),
        (&b, &first, 0, false, 3, 1),
    ]
    .into_iter()
    .enumerate()
    {
        let args = json!({"evidence_id": table, "rows": {"cursor": cursor, "limit": 1}});
        let res = tool(&f.ra, reader, "get_evidence", args).await;
        assert_eq!(res["isError"], refused, "step {step}: {res}");
        let summary = summary_for_tenant(&f.a, &f.tenant).await.unwrap();
        assert_eq!(
            (
                summary.total,
                summary.count_for(TableSizeClass::Zero),
                summary.count_for(TableSizeClass::UpTo100),
                summary.unlinked_row_reads
            ),
            (total, zero, total - zero, 0),
            "step {step}: {summary:?}"
        );
    }

    // The two refusals differ in the records they leave.
    let pool = f.a.pg_pool().unwrap();
    for (table, access) in [(&malformed, "ok"), (&restricted, "denied")] {
        let row: (String, Option<String>, Option<i64>) = sqlx::query_as(
            "SELECT a.outcome, i.outcome, i.evidence_table_rows
               FROM evidence_access a
               JOIN mcp_invocations i ON i.invocation_id = a.mcp_invocation_id
              WHERE a.tenant_id = $1 AND a.evidence_id = $2",
        )
        .bind(&f.tenant)
        .bind(table)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(row, (access.into(), Some("refused".into()), None));
    }

    // Synthetic: change only the access outcome of one page of `second`.
    for (outcome, total) in [("denied", 2), ("ok", 3)] {
        let changed = sqlx::query(
            "UPDATE evidence_access a SET outcome = $3
               FROM mcp_invocations i
              WHERE a.tenant_id = $1 AND a.evidence_id = $2 AND a.row_from = 0
                AND i.invocation_id = a.mcp_invocation_id",
        )
        .bind(&f.tenant)
        .bind(&second)
        .bind(outcome)
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(changed.rows_affected(), 1);
        let summary = summary_for_tenant(&f.a, &f.tenant).await.unwrap();
        assert_eq!(
            (summary.total, summary.unlinked_row_reads),
            (total, 0),
            "{outcome}: {summary:?}"
        );
    }
}

/// Migration 0105 leaves existing accesses and calls in place with NULL in the
/// new columns, can run twice, and accepts writers that do not name them.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_pg_upgrade_preserves_pre_0105_rows() {
    let url = required_database();
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("pre_0105_{}", uuid::Uuid::new_v4().simple());
    let mut conn = pool.acquire().await.unwrap();
    for sql in [
        format!("CREATE SCHEMA {schema}"),
        format!("SET search_path TO {schema}"),
    ] {
        sqlx::query(&sql).execute(&mut *conn).await.unwrap();
    }
    for ddl in [
        include_str!("../../munarium-store-pg/migrations/0023_evidence.sql"),
        include_str!("../../munarium-store-pg/migrations/0070_mcp_endpoint.sql"),
    ] {
        sqlx::raw_sql(ddl).execute(&mut *conn).await.unwrap();
    }

    // The statements of a writer from before 0105, run on both sides of it.
    let access = "INSERT INTO evidence_access
            (tenant_id, evidence_id, uid, kind, row_from, row_limit, outcome)
         VALUES ('north-library', 'ev-old', 'reader-old', 'rows', 0, 100, 'ok')";
    let call = |id: &str| {
        format!(
            "INSERT INTO mcp_invocations
                (invocation_id, tenant_id, uid, token_jti, request_id, tool, protocol_version, form, instance_id)
             VALUES ('{id}', 'north-library', 'reader-old', 'tok-old', 'req-old', 'get_evidence', '2026-07-28', 'read', 'inst-old')"
        )
    };
    sqlx::query(access).execute(&mut *conn).await.unwrap();
    sqlx::query(&call("mci-before"))
        .execute(&mut *conn)
        .await
        .unwrap();
    for _ in 0..2 {
        sqlx::raw_sql(include_str!(
            "../../munarium-store-pg/migrations/0105_evidence_read_measurement.sql"
        ))
        .execute(&mut *conn)
        .await
        .unwrap();
    }
    sqlx::query(access).execute(&mut *conn).await.unwrap();
    sqlx::query(&call("mci-after"))
        .execute(&mut *conn)
        .await
        .unwrap();

    let accesses: (i64, i64) =
        sqlx::query_as("SELECT count(*), count(mcp_invocation_id) FROM evidence_access")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert_eq!(accesses, (2, 0));
    let calls: (i64, i64) =
        sqlx::query_as("SELECT count(*), count(evidence_table_rows) FROM mcp_invocations")
            .fetch_one(&mut *conn)
            .await
            .unwrap();
    assert_eq!(calls, (2, 0));

    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&mut *conn)
        .await
        .unwrap();
}

/// UX13 over PostgreSQL: `GET /admin/mcp/whole-table-reads` renders exact
/// tenant-scoped totals, all seven table-size classes, and unlinked row
/// accesses from live rows, returns all zeros for another tenant, and omits
/// token IDs, uids, evidence IDs, and served row values; `GET /admin/mcp`
/// links to the separate view without loading totals or exposing evidence IDs
/// or row values.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_populated_admin_mcp_page_over_postgres() {
    use crate::evidence_reads::TableSizeClass;

    let url = required_database();
    let f = fixture(url.clone(), enabled()).await;
    let first = seal_table(
        &f,
        "region,amount\nEMEA-SENTINEL-901,2770001.00\nAMER-SENTINEL-902,900000.50\n",
        '7',
        0,
    )
    .await;
    let empty = seal_table(&f, "region,amount\n", '8', 0).await;
    assert_ne!(first, empty, "each seal must be a distinct table");

    const UID: &str = "ux13-page-auditor-771";
    let reader = f.tok(UID, 0, &["mcp", "evidence_read"]);
    let reader_jti = munarium_access::verify(SECRET, &reader).unwrap().jti;

    let p0 = tool(
        &f.ra,
        &reader,
        "get_evidence",
        json!({"evidence_id": first, "rows": {"cursor": 0, "limit": 1}}),
    )
    .await;
    assert_eq!(p0["isError"], false, "{p0}");
    assert!(
        p0.to_string().contains("EMEA-SENTINEL-901"),
        "page 0 must serve the first sentinel row value: {p0}"
    );
    let p1 = tool(
        &f.ra,
        &reader,
        "get_evidence",
        json!({"evidence_id": first, "rows": {"cursor": 1, "limit": 1}}),
    )
    .await;
    assert_eq!(p1["isError"], false, "{p1}");
    assert!(
        p1.to_string().contains("AMER-SENTINEL-902"),
        "page 1 must serve the second sentinel row value: {p1}"
    );
    let p_empty = tool(
        &f.ra,
        &reader,
        "get_evidence",
        json!({"evidence_id": empty, "rows": {"cursor": 0, "limit": 1}}),
    )
    .await;
    assert_eq!(p_empty["isError"], false, "{p_empty}");

    let native_reader = f.tok(UID, 0, &["evidence_read"]);
    let (status, native_body) = f
        .native(
            "GET",
            &format!("/v1/evidence/{first}/rows?from=0&limit=2"),
            &native_reader,
            UID,
            None,
        )
        .await;
    assert_eq!(status, 200);
    assert!(
        String::from_utf8_lossy(&native_body).contains("EMEA-SENTINEL-901"),
        "native read must serve the sentinel row value"
    );

    // Confirm token ID, uid, and evidence IDs are present in PostgreSQL before
    // checking their absence from the rendered card.
    let pool = f.a.pg_pool().unwrap();
    let inv_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_invocations
          WHERE tenant_id = $1 AND token_jti = $2 AND uid = $3",
    )
    .bind(&f.tenant)
    .bind(&reader_jti)
    .bind(UID)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(inv_count, 3);
    let acc_count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM evidence_access
          WHERE tenant_id = $1 AND uid = $2 AND evidence_id IN ($3, $4)",
    )
    .bind(&f.tenant)
    .bind(UID)
    .bind(&first)
    .bind(&empty)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(acc_count, 4);

    let other_tenant = format!("other-{}", uuid::Uuid::new_v4().simple());
    const MGMT_A: &str = "ux13-page-mgmt-a";
    const MGMT_B: &str = "ux13-page-mgmt-b";
    let mut admin_cfg = config(Some(url), &f.tenant, "mcp-admin-page");
    admin_cfg.auth = AuthMode::Static(vec![
        (
            MGMT_A.into(),
            f.tenant.clone(),
            crate::config::StaticRole::Mgmt,
        ),
        (
            MGMT_B.into(),
            other_tenant.clone(),
            crate::config::StaticRole::Mgmt,
        ),
    ]);
    let admin_state = AppState::new_with_mcp(admin_cfg, enabled()).await.unwrap();
    let admin_router = crate::rest::router(admin_state);

    let mcp_a = send_at(
        &admin_router,
        "/admin/mcp",
        "GET",
        Some(MGMT_A),
        &[("x-munarium-uid", "operator")],
        Vec::new(),
    )
    .await;
    assert_eq!(mcp_a.status, 200);
    let mcp_html_a = String::from_utf8(mcp_a.html_bytes().to_vec()).unwrap();
    let (_, mcp_rest_a) = mcp_html_a
        .split_once("<h2>Whole-table evidence reads</h2>")
        .unwrap_or_else(|| panic!("missing whole-table link card on /admin/mcp: {mcp_html_a}"));
    let mcp_card_a = mcp_rest_a.split(r#"<div class="card">"#).next().unwrap();
    assert!(
        mcp_card_a.contains(
            r#"<a href="/admin/mcp/whole-table-reads">Load exact whole-table evidence read totals</a>"#
        ),
        "missing link to totals view on /admin/mcp: {mcp_card_a}"
    );
    assert!(
        mcp_card_a.contains("not loaded on this page")
            && !mcp_card_a.contains("<td>")
            && !mcp_card_a.contains("no recorded MCP call"),
        "/admin/mcp card must not load totals inline: {mcp_card_a}"
    );
    for omitted in [
        first.as_str(),
        empty.as_str(),
        "EMEA-SENTINEL-901",
        "AMER-SENTINEL-902",
    ] {
        assert!(
            !mcp_html_a.contains(omitted),
            "/admin/mcp page must omit evidence ID and row values ({omitted})"
        );
    }

    let reply_a = send_at(
        &admin_router,
        "/admin/mcp/whole-table-reads",
        "GET",
        Some(MGMT_A),
        &[("x-munarium-uid", "operator")],
        Vec::new(),
    )
    .await;
    assert_eq!(reply_a.status, 200);
    let html_a = String::from_utf8(reply_a.html_bytes().to_vec()).unwrap();
    assert!(
        html_a.contains("<h1>MCP whole-table evidence reads</h1>")
            && html_a.contains(r#"<a href="/admin/mcp">Back to MCP</a>"#),
        "missing heading or return link on /admin/mcp/whole-table-reads: {html_a}"
    );
    let (_, rest_a) = html_a
        .split_once("<h2>Whole-table evidence reads</h2>")
        .unwrap_or_else(|| {
            panic!("missing whole-table card on /admin/mcp/whole-table-reads: {html_a}")
        });
    let card_a = rest_a.split(r#"<div class="card">"#).next().unwrap();

    assert!(card_a.contains("<p>2</p>"), "expected total 2: {card_a}");
    for class in TableSizeClass::ALL {
        let expected = match class {
            TableSizeClass::Zero | TableSizeClass::UpTo100 => 1,
            _ => 0,
        };
        let row_html = format!("<td>{}</td><td>{expected}</td>", class.label());
        assert!(
            card_a.contains(&row_html),
            "missing size class row {row_html}: {card_a}"
        );
    }
    assert!(
        card_a.contains("Row accesses with no recorded MCP call: 1"),
        "expected unlinked count 1: {card_a}"
    );
    assert!(
        card_a.contains("All retained records of this tenant."),
        "missing scope text: {card_a}"
    );
    for omitted in [
        reader_jti.as_str(),
        UID,
        first.as_str(),
        empty.as_str(),
        "EMEA-SENTINEL-901",
        "AMER-SENTINEL-902",
    ] {
        assert!(
            !card_a.contains(omitted),
            "whole-table card must omit {omitted}: {card_a}"
        );
        assert!(
            !html_a.contains(omitted),
            "/admin/mcp/whole-table-reads page must omit {omitted}"
        );
    }

    let mcp_b = send_at(
        &admin_router,
        "/admin/mcp",
        "GET",
        Some(MGMT_B),
        &[("x-munarium-uid", "operator")],
        Vec::new(),
    )
    .await;
    assert_eq!(mcp_b.status, 200);
    let mcp_html_b = String::from_utf8(mcp_b.html_bytes().to_vec()).unwrap();
    for omitted in [
        reader_jti.as_str(),
        UID,
        first.as_str(),
        empty.as_str(),
        "EMEA-SENTINEL-901",
        "AMER-SENTINEL-902",
    ] {
        assert!(
            !mcp_html_b.contains(omitted),
            "other tenant /admin/mcp page must omit {omitted}"
        );
    }

    let reply_b = send_at(
        &admin_router,
        "/admin/mcp/whole-table-reads",
        "GET",
        Some(MGMT_B),
        &[("x-munarium-uid", "operator")],
        Vec::new(),
    )
    .await;
    assert_eq!(reply_b.status, 200);
    let html_b = String::from_utf8(reply_b.html_bytes().to_vec()).unwrap();
    assert!(
        html_b.contains("<h1>MCP whole-table evidence reads</h1>")
            && html_b.contains(r#"<a href="/admin/mcp">Back to MCP</a>"#),
        "missing heading or return link for other tenant: {html_b}"
    );
    let (_, rest_b) = html_b
        .split_once("<h2>Whole-table evidence reads</h2>")
        .unwrap_or_else(|| panic!("missing whole-table card for other tenant: {html_b}"));
    let card_b = rest_b.split(r#"<div class="card">"#).next().unwrap();
    assert!(card_b.contains("<p>0</p>"), "expected total 0: {card_b}");
    for class in TableSizeClass::ALL {
        let row_html = format!("<td>{}</td><td>0</td>", class.label());
        assert!(
            card_b.contains(&row_html),
            "expected zero row {row_html}: {card_b}"
        );
    }
    assert!(
        card_b.contains("Row accesses with no recorded MCP call: 0"),
        "expected unlinked count 0: {card_b}"
    );
    for omitted in [
        reader_jti.as_str(),
        UID,
        first.as_str(),
        empty.as_str(),
        "EMEA-SENTINEL-901",
        "AMER-SENTINEL-902",
    ] {
        assert!(
            !html_b.contains(omitted),
            "other tenant page must omit {omitted}"
        );
    }
}

/// UX13 over PostgreSQL: `/admin/mcp` never starts, waits for or depends on a
/// read of the retained access history, and the separate totals page returns the
/// exact totals, waits only for its own query and reports a failed read as a
/// notice. Uses its own database because it locks and renames `evidence_access`.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_admin_mcp_page_does_not_read_the_history_over_postgres() {
    let url = required_database();
    let admin_pool = sqlx::PgPool::connect(&url).await.unwrap();
    let db_name = format!("ux13_separate_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {db_name}"))
        .execute(&admin_pool)
        .await
        .unwrap();
    let mut db_url = reqwest::Url::parse(&url).unwrap();
    db_url.set_path(&db_name);
    let result = tokio::spawn(check_ux13_separate_totals(db_url.to_string())).await;
    sqlx::query(&format!("DROP DATABASE {db_name} WITH (FORCE)"))
        .execute(&admin_pool)
        .await
        .unwrap();
    result.unwrap();
}

async fn check_ux13_separate_totals(url: String) {
    use crate::evidence_reads::TableSizeClass;
    use std::time::Duration;

    const TENANT: &str = "ux13-separate-tenant";
    const MGMT: &str = "ux13-separate-mgmt";
    const PAGE: &str = "/admin/mcp";
    const TOTALS: &str = "/admin/mcp/whole-table-reads";
    const LIMIT: Duration = Duration::from_secs(20);

    async fn load(router: axum::Router, path: &'static str, view_only: bool) -> String {
        let headers: &[(&str, &str)] = if view_only {
            &[(crate::dashboard::VIEW_ONLY_HEADER, "1")]
        } else {
            &[]
        };
        let reply = send_at(&router, path, "GET", Some(MGMT), headers, Vec::new()).await;
        assert_eq!(reply.status, 200, "{path}");
        // A `Link` response header can ask the browser to load another page.
        assert!(
            !reply.headers.contains_key(axum::http::header::LINK),
            "{path}: {:?}",
            reply.headers
        );
        String::from_utf8(reply.html_bytes().to_vec()).unwrap()
    }
    async fn html(router: axum::Router, path: &'static str) -> String {
        load(router, path, false).await
    }
    // The queries waiting to read the history table. They are found by the
    // table they wait for, not by their text, so any read of it is seen and a
    // wait for another table is not counted.
    async fn waiting_for_history(pool: &sqlx::PgPool) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT query FROM pg_stat_activity
              WHERE datname = current_database() AND backend_type = 'client backend'
                AND pid IN (SELECT pid FROM pg_locks
                             WHERE relation = 'evidence_access'::regclass AND NOT granted)",
        )
        .fetch_all(pool)
        .await
        .unwrap()
    }
    // A query that a page starts without waiting for it can reach PostgreSQL
    // after the page has answered, so look for a full second. While the table
    // stays locked such a query keeps waiting, so a later look finds it too.
    async fn assert_waiting(pool: &sqlx::PgPool, expected: usize, when: &str) {
        for _ in 0..20 {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let waiting = waiting_for_history(pool).await;
            assert_eq!(
                waiting.len(),
                expected,
                "{when}: queries waiting for the access history: {waiting:?}"
            );
        }
    }
    let card = |html: &str| -> String {
        let (_, rest) = html
            .split_once("<h2>Whole-table evidence reads</h2>")
            .unwrap_or_else(|| panic!("missing whole-table card: {html}"));
        rest.split(r#"<div class="card">"#).next().unwrap().into()
    };
    // The activity and token tables are present, and nothing on the page failed.
    let assert_page = |html: &str, when: &str| {
        assert!(html.contains("<code>get_evidence</code>"), "{when}: {html}");
        assert!(html.contains("ux13-separate-token"), "{when}: {html}");
        assert!(!html.contains("· problem"), "{when}: {html}");
        let card = card(html);
        assert!(card.contains(TOTALS), "{when}: {card}");
        // The link is the only place the page names the totals address.
        assert!(
            card.contains(&format!(r#"<a href="{TOTALS}">"#)),
            "{when}: {card}"
        );
        assert_eq!(
            html.matches("whole-table-reads").count(),
            1,
            "{when}: {html}"
        );
        for hint in ["prefetch", "preload", "prerender"] {
            assert!(
                !html.to_ascii_lowercase().contains(hint),
                "{when}: {hint}: {html}"
            );
        }
        for number in ["<td>", "no recorded MCP call"] {
            assert!(!card.contains(number), "{when}: {number}: {card}");
        }
    };
    // Loaded or failed, the totals page has its own heading and a way back.
    let assert_frame = |html: &str, when: &str| {
        for part in [
            "<h1>MCP whole-table evidence reads</h1>",
            r#"<a href="/admin/mcp">Back to MCP</a>"#,
        ] {
            assert!(html.contains(part), "{when}: missing {part}: {html}");
        }
    };
    let assert_totals = |html: &str, when: &str| {
        assert_frame(html, when);
        let card = card(html);
        assert!(card.contains("<p>1</p>"), "{when}: {card}");
        for class in TableSizeClass::ALL {
            let expected = usize::from(class == TableSizeClass::UpTo100);
            let row = format!("<td>{}</td><td>{expected}</td>", class.label());
            assert!(card.contains(&row), "{when}: missing {row}: {card}");
        }
        assert!(
            card.contains("Row accesses with no recorded MCP call: 1"),
            "{when}: {card}"
        );
    };

    let mut cfg = config(Some(url.clone()), TENANT, "mcp-separate-totals");
    cfg.auth = AuthMode::Static(vec![(
        MGMT.into(),
        TENANT.into(),
        crate::config::StaticRole::Mgmt,
    )]);
    let router = crate::rest::router(AppState::new_with_mcp(cfg, enabled()).await.unwrap());
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO evidence_artifacts
            (tenant_id, evidence_id, state, manifest, domain_key, logical_result_hash,
             artifact_hash, bytes_len, media_type, kind, access_level, compartments, blob_path)
         VALUES
            ('ux13-separate-tenant', 'ev-1', 'committed', '{}'::jsonb, 'dk-1',
             'sha256:logical-1', 'sha256:artifact-1', 42, 'text/csv; charset=utf-8',
             'table', 0, '{}', 'evidence/ev-1');
         INSERT INTO access_tokens
            (tenant_id, jti, uid, access_level, scopes, issued_by, expires_at)
         VALUES
            ('ux13-separate-tenant', 'ux13-separate-token', 'reader', 0, '{mcp}', 'operator',
             now() + interval '1 hour');
         INSERT INTO mcp_invocations
            (invocation_id, tenant_id, uid, token_jti, request_id, tool, protocol_version,
             form, instance_id, outcome, outcome_status, evidence_table_rows)
         VALUES
            ('mci-1', 'ux13-separate-tenant', 'reader', 'tok-1', 'req-1', 'get_evidence',
             '2026-07-28', 'read', 'inst', 'completed', 200, 2);
         INSERT INTO evidence_access
            (tenant_id, evidence_id, uid, kind, row_from, row_limit, outcome, mcp_invocation_id)
         VALUES
            ('ux13-separate-tenant', 'ev-1', 'reader', 'rows', 0, 2, 'ok', 'mci-1'),
            ('ux13-separate-tenant', 'ev-1', 'reader', 'rows', 0, 2, 'ok', NULL);",
    )
    .execute(&pool)
    .await
    .unwrap();

    // Delayed: another session holds the history table.
    let mut held = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE evidence_access IN ACCESS EXCLUSIVE MODE")
        .execute(&mut *held)
        .await
        .unwrap();
    for view_only in [false, true] {
        let page = tokio::time::timeout(LIMIT, load(router.clone(), PAGE, view_only))
            .await
            .expect("/admin/mcp waited for the locked access history");
        assert_page(&page, "history locked");
    }
    assert_waiting(&pool, 0, "only /admin/mcp was loaded").await;

    let totals = tokio::spawn(html(router.clone(), TOTALS));
    // The totals query is really waiting in PostgreSQL, not merely slow to start.
    tokio::time::timeout(LIMIT, async {
        loop {
            let waiting = waiting_for_history(&pool).await;
            if waiting.len() == 1 && waiting[0].contains("FROM evidence_access a") {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the totals page never read the access history");
    for view_only in [false, true] {
        let page = tokio::time::timeout(LIMIT, load(router.clone(), PAGE, view_only))
            .await
            .expect("/admin/mcp waited for a pending totals request");
        assert_page(&page, "totals pending");
    }
    assert_waiting(&pool, 1, "one totals request is pending").await;
    assert!(!totals.is_finished(), "the totals page did not wait");

    held.rollback().await.unwrap();
    let reply = tokio::time::timeout(LIMIT, totals).await.unwrap().unwrap();
    assert_totals(&reply, "after the wait");

    // Unavailable: the history cannot be read at all.
    sqlx::query("ALTER TABLE evidence_access RENAME TO evidence_access_away")
        .execute(&pool)
        .await
        .unwrap();
    assert_page(&html(router.clone(), PAGE).await, "history unavailable");
    let failed = html(router.clone(), TOTALS).await;
    assert_frame(&failed, "history unavailable");
    let failed_card = card(&failed);
    assert!(failed_card.contains(r#"class="notice""#), "{failed_card}");
    assert!(failed_card.contains("· problem"), "{failed_card}");
    for number in ["<p>0</p>", "<td>", "no recorded MCP call"] {
        assert!(!failed_card.contains(number), "{number}: {failed_card}");
    }

    // The failure is not remembered.
    sqlx::query("ALTER TABLE evidence_access_away RENAME TO evidence_access")
        .execute(&pool)
        .await
        .unwrap();
    assert_totals(&html(router.clone(), TOTALS).await, "history back");
}

/// One Server process over its own database, with a small connection pool and
/// two tenants whose exact totals differ: tenant A has one whole-table read
/// and one unlinked access, tenant B has two unlinked accesses.
struct TotalsServer {
    state: Arc<AppState>,
    router: axum::Router,
    /// Connections of the test itself, outside the Server's pool.
    observer: sqlx::PgPool,
}

const TOTALS_PATH: &str = "/admin/mcp/whole-table-reads";
const TOTALS_A: &str = "ux13-limit-a";
const TOTALS_B: &str = "ux13-limit-b";
/// Far below the 30 seconds a request waits for a pool connection.
const PROMPT: std::time::Duration = std::time::Duration::from_secs(8);

impl TotalsServer {
    async fn start(url: &str, connections: u32, settings: McpSettings) -> Self {
        let mut cfg = config(Some(url.into()), TOTALS_A, "mcp-totals-limit");
        cfg.db_max_conns = connections;
        cfg.auth = AuthMode::Static(
            [TOTALS_A, TOTALS_B]
                .map(|t| (t.into(), t.into(), crate::config::StaticRole::Mgmt))
                .into(),
        );
        let state = AppState::new_with_mcp(cfg, settings).await.unwrap();
        let observer = sqlx::PgPool::connect(url).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO tenants (id, slug)
             VALUES ('ux13-limit-a', 'ux13-limit-a'), ('ux13-limit-b', 'ux13-limit-b')
             ON CONFLICT DO NOTHING;
             INSERT INTO evidence_artifacts
                (tenant_id, evidence_id, state, manifest, domain_key, logical_result_hash,
                 artifact_hash, bytes_len, media_type, kind, access_level, compartments, blob_path)
             SELECT t, 'ev-1', 'committed', '{}'::jsonb, 'dk-1', 'sha256:logical-1',
                    'sha256:artifact-1', 42, 'text/csv; charset=utf-8', 'table', 0, '{}',
                    'evidence/ev-1'
               FROM unnest(ARRAY['ux13-limit-a', 'ux13-limit-b']) AS t
             ON CONFLICT DO NOTHING;
             INSERT INTO mcp_invocations
                (invocation_id, tenant_id, uid, token_jti, request_id, tool, protocol_version,
                 form, instance_id, outcome, outcome_status, evidence_table_rows)
             VALUES ('mci-1', 'ux13-limit-a', 'reader', 'tok-1', 'req-1', 'get_evidence',
                     '2026-07-28', 'read', 'inst', 'completed', 200, 2)
             ON CONFLICT DO NOTHING;
             DELETE FROM evidence_access;
             INSERT INTO evidence_access
                (tenant_id, evidence_id, uid, kind, row_from, row_limit, outcome,
                 mcp_invocation_id)
             VALUES ('ux13-limit-a', 'ev-1', 'reader', 'rows', 0, 2, 'ok', 'mci-1'),
                    ('ux13-limit-a', 'ev-1', 'reader', 'rows', 0, 2, 'ok', NULL),
                    ('ux13-limit-b', 'ev-1', 'reader', 'rows', 0, 2, 'ok', NULL),
                    ('ux13-limit-b', 'ev-1', 'reader', 'rows', 0, 2, 'ok', NULL);",
        )
        .execute(&observer)
        .await
        .unwrap();
        Self {
            router: crate::rest::router(state.clone()),
            state,
            observer,
        }
    }

    /// Starts one page load as the tenant's operator.
    fn load(&self, tenant: &'static str, path: &'static str) -> tokio::task::JoinHandle<Reply> {
        let router = self.router.clone();
        tokio::spawn(
            async move { send_at(&router, path, "GET", Some(tenant), &[], Vec::new()).await },
        )
    }

    /// Loads a page that must answer promptly.
    async fn prompt(&self, tenant: &'static str, path: &'static str, when: &str) -> Reply {
        tokio::time::timeout(PROMPT, self.load(tenant, path))
            .await
            .unwrap_or_else(|_| panic!("{when}: {path} gave no answer within {PROMPT:?}"))
            .unwrap()
    }

    /// Makes every read of the access history wait until the result is dropped
    /// or rolled back.
    async fn hold_history(&self) -> sqlx::Transaction<'static, sqlx::Postgres> {
        let mut held = self.observer.begin().await.unwrap();
        sqlx::query("LOCK TABLE evidence_access IN ACCESS EXCLUSIVE MODE")
            .execute(&mut *held)
            .await
            .unwrap();
        held
    }

    /// The number of queries that wait for the access history.
    async fn waiting(&self) -> i64 {
        sqlx::query_scalar(
            "SELECT count(*) FROM pg_locks
              WHERE relation = 'evidence_access'::regclass AND NOT granted
                AND database = (SELECT oid FROM pg_database WHERE datname = current_database())",
        )
        .fetch_one(&self.observer)
        .await
        .unwrap()
    }

    async fn until_waiting(&self, expected: i64, when: &str) {
        let mut seen = -1;
        for _ in 0..(PROMPT.as_millis() / 25) {
            seen = self.waiting().await;
            if seen == expected {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
        panic!("{when}: {seen} queries wait for the access history, expected {expected}");
    }

    fn outcomes(&self, outcome: &str) -> u64 {
        counter(
            &self.state,
            "munarium_mcp_whole_table_totals_total",
            outcome,
        )
    }

    /// The page without totals: it says so, says how to retry, and shows no
    /// number and no other tenant.
    fn assert_unavailable(reply: &Reply, reason: &str, when: &str) {
        let html = String::from_utf8_lossy(reply.html_bytes());
        assert_eq!(reply.status, 503, "{when}: {html}");
        assert!(reply.headers.contains_key("retry-after"), "{when}");
        for part in [
            "<h1>MCP whole-table evidence reads</h1>",
            "Exact totals are unavailable",
            reason,
            r#"<a href="/admin/mcp/whole-table-reads">Load exact whole-table evidence read totals</a>"#,
            r#"<a href="/admin/mcp">Back to MCP</a>"#,
        ] {
            assert!(html.contains(part), "{when}: missing {part}: {html}");
        }
        let (_, card) = html
            .split_once("<h2>Whole-table evidence reads</h2>")
            .unwrap();
        for absent in ["<td>", "<p>0</p>", "<p>1</p>", "no recorded MCP call"] {
            assert!(!card.contains(absent), "{when}: {absent}: {card}");
        }
    }

    /// The tenant's exact totals, which no other tenant shares.
    fn assert_exact(reply: &Reply, tenant: &str, when: &str) {
        let html = String::from_utf8_lossy(reply.html_bytes());
        assert_eq!(reply.status, 200, "{when}: {html}");
        let (reads, unlinked) = if tenant == TOTALS_A { (1, 1) } else { (0, 2) };
        for part in [
            format!("<h2>Whole-table evidence reads</h2><p>{reads}</p>"),
            format!("<td>1-100</td><td>{reads}</td>"),
            format!("Row accesses with no recorded MCP call: {unlinked}"),
        ] {
            assert!(html.contains(&part), "{when}: missing {part}: {html}");
        }
    }
}

/// Runs `check` over a new database and drops the database afterwards, whether
/// or not the check passed. The checks lock and rename `evidence_access`.
async fn with_totals_database<F, Fut>(check: F)
where
    F: FnOnce(String) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let url = required_database();
    let admin_pool = sqlx::PgPool::connect(&url).await.unwrap();
    let db_name = format!("ux13_limit_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {db_name}"))
        .execute(&admin_pool)
        .await
        .unwrap();
    let mut db_url = reqwest::Url::parse(&url).unwrap();
    db_url.set_path(&db_name);
    let result = tokio::spawn(check(db_url.to_string())).await;
    sqlx::query(&format!("DROP DATABASE {db_name} WITH (FORCE)"))
        .execute(&admin_pool)
        .await
        .unwrap();
    result.unwrap();
}

/// UX13 over PostgreSQL: with a pool of three and three totals requests that
/// cannot finish, the next console page still answers.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_waiting_totals_leave_connections_for_the_next_page_over_postgres() {
    with_totals_database(|url| async move {
        let server = TotalsServer::start(&url, 3, enabled()).await;
        let held = server.hold_history().await;
        let totals = [TOTALS_A, TOTALS_A, TOTALS_B].map(|t| server.load(t, TOTALS_PATH));
        // Every request that will reach the database has reached it.
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(server.waiting().await >= 1, "no totals query is waiting");

        let page = server
            .prompt(TOTALS_A, "/admin/mcp", "three totals requests wait")
            .await;
        let html = String::from_utf8_lossy(page.html_bytes());
        assert_eq!(page.status, 200, "{html}");
        assert!(html.contains("<code>get_evidence</code>"), "{html}");
        assert!(!html.contains("· problem"), "{html}");

        // One request keeps the place. The others were told so at once.
        assert_eq!(server.waiting().await, 1);
        let mut running = Vec::new();
        for (request, tenant) in totals.into_iter().zip([TOTALS_A, TOTALS_A, TOTALS_B]) {
            if request.is_finished() {
                let reply = request.await.unwrap();
                TotalsServer::assert_unavailable(&reply, "already running", "place taken");
            } else {
                running.push((request, tenant));
            }
        }
        assert_eq!(running.len(), 1, "requests that hold the place");
        assert_eq!(server.outcomes("busy"), 2);

        held.rollback().await.unwrap();
        let (request, tenant) = running.pop().unwrap();
        let reply = tokio::time::timeout(PROMPT, request)
            .await
            .unwrap()
            .unwrap();
        TotalsServer::assert_exact(&reply, tenant, "the request with the place");
        for tenant in [TOTALS_A, TOTALS_B] {
            let reply = server.prompt(tenant, TOTALS_PATH, "afterwards").await;
            TotalsServer::assert_exact(&reply, tenant, "afterwards");
        }
        assert_eq!(server.outcomes("completed"), 3);
    })
    .await;
}

/// UX13 over PostgreSQL: one tenant's running query makes the other tenant's
/// totals unavailable, never wrong, and each tenant then reads its own.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_totals_of_two_tenants_take_turns_over_postgres() {
    with_totals_database(|url| async move {
        let server = TotalsServer::start(&url, 3, enabled()).await;
        for (first, second) in [(TOTALS_A, TOTALS_B), (TOTALS_B, TOTALS_A)] {
            let held = server.hold_history().await;
            let running = server.load(first, TOTALS_PATH);
            server.until_waiting(1, first).await;
            for view_only in [false, true] {
                let headers: &[(&str, &str)] = if view_only {
                    &[(crate::dashboard::VIEW_ONLY_HEADER, "1")]
                } else {
                    &[]
                };
                let request = send_at(
                    &server.router,
                    TOTALS_PATH,
                    "GET",
                    Some(second),
                    headers,
                    Vec::new(),
                );
                let refused = tokio::time::timeout(PROMPT, request)
                    .await
                    .unwrap_or_else(|_| panic!("{second} waited for {first}"));
                TotalsServer::assert_unavailable(&refused, "already running", second);
                let html = String::from_utf8_lossy(refused.html_bytes());
                assert!(!html.contains(first), "{second} sees {first}: {html}");
            }
            held.rollback().await.unwrap();
            let reply = tokio::time::timeout(PROMPT, running)
                .await
                .unwrap()
                .unwrap();
            TotalsServer::assert_exact(&reply, first, "the running request");
            let reply = server.prompt(second, TOTALS_PATH, "its turn").await;
            TotalsServer::assert_exact(&reply, second, "its turn");
        }
    })
    .await;
}

fn totals_limit(secs: u64) -> McpSettings {
    McpSettings {
        whole_table_reads_timeout_secs: secs,
        ..enabled()
    }
}

/// UX13 over PostgreSQL: a totals query ends at its time limit, the page says
/// so, and neither the place nor the limit stays behind.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_totals_end_at_their_time_limit_over_postgres() {
    with_totals_database(|url| async move {
        let server = TotalsServer::start(&url, 3, totals_limit(1)).await;
        let held = server.hold_history().await;
        // Twice: the first one must give the place back.
        for when in ["first", "second"] {
            let reply = server.prompt(TOTALS_A, TOTALS_PATH, when).await;
            TotalsServer::assert_unavailable(&reply, "time limit", when);
            assert_eq!(reply.headers["retry-after"], "1", "{when}");
            assert_eq!(server.waiting().await, 0, "{when}: the query still runs");
        }
        assert_eq!(server.outcomes("timeout"), 2);
        held.rollback().await.unwrap();

        // Every connection of the pool, the one that ran the query included.
        let pool = server.state.pg_pool().unwrap();
        let mut connections = Vec::new();
        for _ in 0..3 {
            let mut conn = pool.acquire().await.unwrap();
            let limit: String = sqlx::query_scalar("SHOW statement_timeout")
                .fetch_one(&mut *conn)
                .await
                .unwrap();
            assert_eq!(limit, "0", "a pooled connection kept the time limit");
            connections.push(conn);
        }
        drop(connections);
        let reply = server.prompt(TOTALS_A, TOTALS_PATH, "afterwards").await;
        TotalsServer::assert_exact(&reply, TOTALS_A, "afterwards");
    })
    .await;
}

/// UX13 over PostgreSQL: the database itself ends the query. With every other
/// connection in use Server cannot ask for that, and the query's connection
/// must still come back usable.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_totals_time_limit_needs_no_second_connection_over_postgres() {
    with_totals_database(|url| async move {
        let server = TotalsServer::start(&url, 2, totals_limit(1)).await;
        let pool = server.state.pg_pool().unwrap().clone();
        // Open both connections, then keep one of them in use.
        let (used, spare) = (pool.acquire().await.unwrap(), pool.acquire().await.unwrap());
        drop(spare);
        let backends = || async {
            sqlx::query_scalar::<_, Vec<i32>>(
                "SELECT array_agg(pid ORDER BY pid) FROM pg_stat_activity
                  WHERE datname = current_database() AND pid <> pg_backend_pid()
                    AND client_port IS NOT NULL",
            )
            .fetch_one(&server.observer)
            .await
            .unwrap()
        };
        let held = server.hold_history().await;
        let before = backends().await;
        let reply = server.prompt(TOTALS_A, TOTALS_PATH, "pool in use").await;
        TotalsServer::assert_unavailable(&reply, "time limit", "pool in use");
        held.rollback().await.unwrap();
        let reply = server.prompt(TOTALS_A, TOTALS_PATH, "afterwards").await;
        TotalsServer::assert_exact(&reply, TOTALS_A, "afterwards");
        assert_eq!(backends().await, before, "the connection was replaced");
        drop(used);
    })
    .await;
}

/// UX13 over PostgreSQL: when every shared connection stays in use, the totals
/// page says so instead of waiting for one, and gives the place back.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_totals_do_not_wait_for_a_busy_pool_over_postgres() {
    with_totals_database(|url| async move {
        let server = TotalsServer::start(&url, 2, enabled()).await;
        let pool = server.state.pg_pool().unwrap();
        let used = [pool.acquire().await.unwrap(), pool.acquire().await.unwrap()];
        let reply = server.prompt(TOTALS_A, TOTALS_PATH, "no connection").await;
        TotalsServer::assert_unavailable(
            &reply,
            "database connections are in use",
            "no connection",
        );
        assert_eq!(server.outcomes("no-connection"), 1);
        drop(used);
        let reply = server.prompt(TOTALS_A, TOTALS_PATH, "afterwards").await;
        TotalsServer::assert_exact(&reply, TOTALS_A, "afterwards");
    })
    .await;
}

/// UX13 over PostgreSQL: a stricter `statement_timeout` of the database wins.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_totals_keep_a_stricter_database_limit_over_postgres() {
    with_totals_database(|url| async move {
        drop(TotalsServer::start(&url, 2, enabled()).await);
        let name = reqwest::Url::parse(&url).unwrap().path()[1..].to_string();
        let admin = sqlx::PgPool::connect(&url).await.unwrap();
        sqlx::query(&format!(
            "ALTER DATABASE {name} SET statement_timeout = '3s'"
        ))
        .execute(&admin)
        .await
        .unwrap();
        let server = TotalsServer::start(&url, 2, totals_limit(300)).await;
        let held = server.hold_history().await;
        let reply = server.prompt(TOTALS_A, TOTALS_PATH, "stricter limit").await;
        TotalsServer::assert_unavailable(&reply, "time limit", "stricter limit");
        held.rollback().await.unwrap();
    })
    .await;
}

/// UX13 over PostgreSQL, through a real socket: a client that leaves ends its
/// query at once, and the next request gets the place.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_totals_stop_when_the_client_leaves_over_postgres() {
    use tokio::io::AsyncWriteExt as _;

    with_totals_database(|url| async move {
        let server = TotalsServer::start(&url, 3, totals_limit(300)).await;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let router = server.router.clone();
        let _serving = Abort(tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap()
        }));

        let held = server.hold_history().await;
        for visit in 1..=4 {
            let mut client = tokio::net::TcpStream::connect(address).await.unwrap();
            client
                .write_all(
                    format!(
                        "GET {TOTALS_PATH} HTTP/1.1\r\nhost: {address}\r\n\
                         authorization: Bearer {TOTALS_A}\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
            server.until_waiting(1, &format!("visit {visit}")).await;
            drop(client);
            server
                .until_waiting(0, &format!("visit {visit}, client gone"))
                .await;
        }
        // The reload that follows a client that left at the same moment.
        let left = server.load(TOTALS_A, TOTALS_PATH);
        server.until_waiting(1, "before the reload").await;
        left.abort();
        let reloaded = server.load(TOTALS_A, TOTALS_PATH);
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        assert!(!reloaded.is_finished(), "the reload was refused");
        server.until_waiting(1, "the reload").await;
        held.rollback().await.unwrap();
        let reply = tokio::time::timeout(PROMPT, reloaded)
            .await
            .unwrap()
            .unwrap();
        TotalsServer::assert_exact(&reply, TOTALS_A, "the reload");
        assert_eq!(server.outcomes("abandoned"), 5);
        assert_eq!(server.outcomes("busy"), 0);
    })
    .await;
}

/// UX13 over PostgreSQL: while the query of a client that left still runs, its
/// place stays taken. Otherwise reloads could use every connection. Here no
/// connection is free to stop it, so it ends at its time limit.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_totals_place_follows_the_query_and_not_the_client_over_postgres() {
    with_totals_database(|url| async move {
        let server = TotalsServer::start(&url, 3, totals_limit(4)).await;
        let pool = server.state.pg_pool().unwrap();
        let held = server.hold_history().await;
        let left = server.load(TOTALS_A, TOTALS_PATH);
        server.until_waiting(1, "the first request").await;
        let used = [pool.acquire().await.unwrap(), pool.acquire().await.unwrap()];
        left.abort();
        for _ in 0..3 {
            let reply = server
                .prompt(TOTALS_B, TOTALS_PATH, "query still runs")
                .await;
            assert_eq!(server.waiting().await, 1, "one query, whoever left");
            TotalsServer::assert_unavailable(&reply, "already running", "query still runs");
        }
        server.until_waiting(0, "at the time limit").await;
        drop(used);
        held.rollback().await.unwrap();
        let reply = server.prompt(TOTALS_B, TOTALS_PATH, "afterwards").await;
        TotalsServer::assert_exact(&reply, TOTALS_B, "afterwards");
    })
    .await;
}

/// UX13 over PostgreSQL: a failed read gives the place back every time, keeps
/// its notice and is not remembered.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_failed_totals_give_the_place_back_over_postgres() {
    with_totals_database(|url| async move {
        let server = TotalsServer::start(&url, 3, enabled()).await;
        sqlx::query("ALTER TABLE evidence_access RENAME TO evidence_access_away")
            .execute(&server.observer)
            .await
            .unwrap();
        for when in ["first", "second", "third"] {
            let reply = server.prompt(TOTALS_A, TOTALS_PATH, when).await;
            let html = String::from_utf8_lossy(reply.html_bytes());
            assert_eq!(reply.status, 200, "{when}: {html}");
            assert!(html.contains("· problem"), "{when}: {html}");
            assert!(!html.contains("<td>"), "{when}: {html}");
            assert!(!html.contains("already running"), "{when}: {html}");
        }
        assert_eq!(server.outcomes("failed"), 3);
        sqlx::query("ALTER TABLE evidence_access_away RENAME TO evidence_access")
            .execute(&server.observer)
            .await
            .unwrap();
        let reply = server.prompt(TOTALS_A, TOTALS_PATH, "afterwards").await;
        TotalsServer::assert_exact(&reply, TOTALS_A, "afterwards");
    })
    .await;
}
/// UX13 over PostgreSQL: full migration chain from 0001 through 0104 in an
/// isolated database with populated rows, upgrade to 0105, replay 0105,
/// verify pre-0105 rows unchanged, write with both old and new statements,
/// and verify `summary_for_tenant`.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn ux13_full_chain_upgrade_0104_to_0105_over_postgres() {
    let url = required_database();
    let admin_pool = sqlx::PgPool::connect(&url).await.unwrap();
    let db_name = format!("ux13_upgrade_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {db_name}"))
        .execute(&admin_pool)
        .await
        .unwrap();
    let mut db_url = reqwest::Url::parse(&url).unwrap();
    db_url.set_path(&db_name);
    let result = tokio::spawn(check_ux13_full_chain_upgrade(db_url.to_string())).await;
    sqlx::query(&format!("DROP DATABASE {db_name} WITH (FORCE)"))
        .execute(&admin_pool)
        .await
        .unwrap();
    result.unwrap();
}

async fn check_ux13_full_chain_upgrade(url: String) {
    use crate::evidence_reads::{summary_for_tenant, TableSizeClass};
    use sqlx::migrate::Migrator;

    const TENANT: &str = "ux13-upgrade-tenant";
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../munarium-store-pg/migrations");
    // Stop each run at its version, so later migrations do not change this test.
    let mut to_104 = Migrator::new(path.as_path()).await.unwrap();
    to_104.migrations.to_mut().retain(|m| m.version <= 104);
    let mut to_105 = Migrator::new(path.as_path()).await.unwrap();
    to_105.migrations.to_mut().retain(|m| m.version <= 105);

    to_104.run(&pool).await.unwrap();
    let pre_ver: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(pre_ver, 104);

    // Populate pre-0105 rows using only pre-0105 columns.
    sqlx::raw_sql(
        "INSERT INTO evidence_artifacts
            (tenant_id, evidence_id, state, manifest, domain_key, logical_result_hash,
             artifact_hash, bytes_len, media_type, kind, access_level, compartments, blob_path)
         VALUES
            ('ux13-upgrade-tenant', 'ev-pre', 'committed', '{}'::jsonb, 'dk-pre',
             'sha256:pre-logical', 'sha256:pre-artifact', 42, 'text/csv; charset=utf-8',
             'table', 0, '{}', 'evidence/ev-pre');
         INSERT INTO evidence_access
            (tenant_id, evidence_id, uid, kind, row_from, row_limit, outcome)
         VALUES
            ('ux13-upgrade-tenant', 'ev-pre', 'reader-pre', 'rows', 0, 1, 'ok'),
            ('ux13-upgrade-tenant', 'ev-pre', 'reader-pre', 'rows', 1, 1, 'ok');
         INSERT INTO mcp_invocations
            (invocation_id, tenant_id, uid, token_jti, request_id, tool, protocol_version,
             form, instance_id, outcome, outcome_status)
         VALUES
            ('mci-pre-0', 'ux13-upgrade-tenant', 'reader-pre', 'tok-pre', 'req-pre-0',
             'get_evidence', '2026-07-28', 'read', 'inst-old', 'completed', 200),
            ('mci-pre-1', 'ux13-upgrade-tenant', 'reader-pre', 'tok-pre', 'req-pre-1',
             'get_evidence', '2026-07-28', 'read', 'inst-old', 'completed', 200);",
    )
    .execute(&pool)
    .await
    .unwrap();

    let snapshot = |upgraded: bool| {
        let pool = &pool;
        async move {
            let artifacts: Vec<Value> = sqlx::query_scalar(
                "SELECT to_jsonb(e) FROM evidence_artifacts e ORDER BY evidence_id",
            )
            .fetch_all(pool)
            .await
            .unwrap();
            let acc_drop = if upgraded {
                " - 'mcp_invocation_id'"
            } else {
                ""
            };
            let accesses: Vec<Value> = sqlx::query_scalar(&format!(
                "SELECT to_jsonb(a){acc_drop} FROM evidence_access a ORDER BY row_from, uid"
            ))
            .fetch_all(pool)
            .await
            .unwrap();
            let inv_drop = if upgraded {
                " - 'evidence_table_rows'"
            } else {
                ""
            };
            let calls: Vec<Value> = sqlx::query_scalar(&format!(
                "SELECT to_jsonb(i){inv_drop} FROM mcp_invocations i ORDER BY invocation_id"
            ))
            .fetch_all(pool)
            .await
            .unwrap();
            (artifacts, accesses, calls)
        }
    };
    let before = snapshot(false).await;
    assert_eq!((before.0.len(), before.1.len(), before.2.len()), (1, 2, 2));

    // Upgrade to 0105, then replay both the migrator and the 0105 DDL.
    to_105.run(&pool).await.unwrap();
    to_105.run(&pool).await.unwrap();
    sqlx::raw_sql(include_str!(
        "../../munarium-store-pg/migrations/0105_evidence_read_measurement.sql"
    ))
    .execute(&pool)
    .await
    .unwrap();

    let post_ver: i64 = sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(post_ver, 105);
    let applied_105: i64 =
        sqlx::query_scalar("SELECT count(*) FROM _sqlx_migrations WHERE version = 105 AND success")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(applied_105, 1);

    assert_eq!(snapshot(true).await, before);
    let acc_nulls: (i64, i64) =
        sqlx::query_as("SELECT count(*), count(mcp_invocation_id) FROM evidence_access")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(acc_nulls, (2, 0));
    let inv_nulls: (i64, i64) =
        sqlx::query_as("SELECT count(*), count(evidence_table_rows) FROM mcp_invocations")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(inv_nulls, (2, 0));

    // Write post-upgrade rows with both old-writer statements (omitting the new
    // columns) and new-writer statements (populating both new columns).
    sqlx::raw_sql(
        "INSERT INTO evidence_access
            (tenant_id, evidence_id, uid, kind, row_from, row_limit, outcome)
         VALUES
            ('ux13-upgrade-tenant', 'ev-pre', 'reader-old-post', 'rows', 0, 2, 'ok');
         INSERT INTO mcp_invocations
            (invocation_id, tenant_id, uid, token_jti, request_id, tool, protocol_version,
             form, instance_id, outcome, outcome_status)
         VALUES
            ('mci-old-post', 'ux13-upgrade-tenant', 'reader-old-post', 'tok-old-post',
             'req-old-post', 'get_evidence', '2026-07-28', 'read', 'inst-old', 'completed', 200);
         INSERT INTO mcp_invocations
            (invocation_id, tenant_id, uid, token_jti, request_id, tool, protocol_version,
             form, instance_id, outcome, outcome_status, evidence_table_rows)
         VALUES
            ('mci-new-0', 'ux13-upgrade-tenant', 'reader-new', 'tok-new', 'req-new-0',
             'get_evidence', '2026-07-28', 'read', 'inst-new', 'completed', 200, 2),
            ('mci-new-1', 'ux13-upgrade-tenant', 'reader-new', 'tok-new', 'req-new-1',
             'get_evidence', '2026-07-28', 'read', 'inst-new', 'completed', 200, 2),
            ('mci-part-0', 'ux13-upgrade-tenant', 'reader-part', 'tok-part', 'req-part-0',
             'get_evidence', '2026-07-28', 'read', 'inst-new', 'completed', 200, 2);
         INSERT INTO evidence_access
            (tenant_id, evidence_id, uid, kind, row_from, row_limit, outcome, mcp_invocation_id)
         VALUES
            ('ux13-upgrade-tenant', 'ev-pre', 'reader-new', 'rows', 1, 1, 'ok', 'mci-new-1'),
            ('ux13-upgrade-tenant', 'ev-pre', 'reader-new', 'rows', 0, 1, 'ok', 'mci-new-0'),
            ('ux13-upgrade-tenant', 'ev-pre', 'reader-part', 'rows', 0, 1, 'ok', 'mci-part-0');",
    )
    .execute(&pool)
    .await
    .unwrap();

    let state = AppState::new_with_mcp(config(Some(url), TENANT, "ux13-upg"), enabled())
        .await
        .unwrap();
    let summary = summary_for_tenant(&state, TENANT).await.unwrap();
    assert_eq!(summary.total, 1, "{summary:?}");
    assert_eq!(summary.count_for(TableSizeClass::UpTo100), 1, "{summary:?}");
    for class in TableSizeClass::ALL {
        if class != TableSizeClass::UpTo100 {
            assert_eq!(summary.count_for(class), 0, "{class:?}: {summary:?}");
        }
    }
    assert_eq!(summary.unlinked_row_reads, 3, "{summary:?}");

    drop(state);
    pool.close().await;
}

/// Session authority (§5.1) and A1-T1's resource rows: another user, a
/// narrower same-uid token and a runbook outside the allowlist are refused;
/// a renewed token with the same authority continues.
#[tokio::test]
async fn a1_session_authority_and_renewal() {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let r = &f.ra;
    let wide = f.tok("owner", 3, &["mcp", "query"]);
    let opened = tool(
        r,
        &wide,
        "ask",
        json!({"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    let session = session_of(&opened);
    let read = |tok: String| {
        let session = session.clone();
        async move { tool(r, &tok, "get_session", json!({"session_id": session})).await }
    };
    assert_eq!(
        read(f.tok("owner", 3, &["mcp", "query"])).await["isError"],
        false,
        "renewed"
    );
    assert_eq!(
        problem_slug(&read(f.tok("owner", 0, &["mcp", "query"])).await),
        "forbidden",
        "narrower"
    );
    assert_eq!(
        problem_slug(&read(f.tok("intruder", 9, &["mcp", "query"])).await),
        "forbidden",
        "other uid"
    );
    let restricted = token(
        &f.tenant,
        "owner",
        3,
        &["mcp", "query"],
        Some(&["expander"]),
    );
    assert_eq!(
        problem_slug(&read(restricted.clone()).await),
        "forbidden",
        "runbook allowlist"
    );
    let res = tool(
        r,
        &restricted,
        "ask",
        json!({"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    assert_eq!(
        res["isError"], true,
        "the native runbook check applies: {res}"
    );
    let ask_turn = |credential: String, id: String, runbook: &str| {
        let args = json!({"operation_key": fresh_key(), "runbook": runbook, "session_id": id,
                          "query": "orchid", "complete": false});
        async move { tool(r, &credential, "ask", args).await }
    };
    let intruder = f.tok("intruder", 9, &["mcp", "query"]);
    let foreign_tenant = token("other-tenant", "owner", 9, &["mcp", "query"], None);
    let missing = ask_turn(wide.clone(), "ses-missing".into(), "handbook").await;
    assert_eq!(problem_slug(&missing), "forbidden");
    for (credential, runbook) in [
        (intruder, "handbook"),
        (foreign_tenant, "handbook"),
        (wide.clone(), "expander"),
        (f.tok("owner", 0, &["mcp", "query"]), "handbook"),
    ] {
        let refused = ask_turn(credential, session.clone(), runbook).await;
        assert_eq!(refused, missing, "same refusal as an unknown session");
    }
    // Turns and closes get the same check, after admission and before any
    // native work: the refused close leaves the session open.
    let res = tool(
        r,
        &f.tok("intruder", 9, &["mcp", "query"]),
        "close_session",
        json!({"operation_key": fresh_key(), "session_id": session}),
    )
    .await;
    assert_eq!(problem_slug(&res), "forbidden");
    let state: String =
        sqlx::query_scalar("SELECT state FROM sessions WHERE tenant_id = $1 AND id = $2")
            .bind(&f.tenant)
            .bind(&session)
            .fetch_one(f.a.pg_pool().unwrap())
            .await
            .unwrap();
    assert_eq!(state, "open");
    // A revoked token stops at entry.
    let revoked = f.tok("owner", 3, &["mcp", "query"]);
    let claims = munarium_access::verify(SECRET, &revoked).unwrap();
    sqlx::query(
        "INSERT INTO access_tokens (tenant_id, jti, uid, access_level, compartments, scopes, issued_by, expires_at, revoked_at)
         VALUES ($1, $2, 'owner', 3, '{}', '{mcp,query}', 'broker', now() + interval '1 hour', now())",
    )
    .bind(&f.tenant)
    .bind(&claims.jti)
    .execute(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    let r2 = rpc(r, &revoked, "tools/list", json!({})).await;
    assert_eq!(r2.status, 401);
    assert!(r2.body["type"]
        .as_str()
        .unwrap()
        .ends_with("/token-revoked"));
}

/// A6-T1 / A6-T2: a confirmed record precedes every handler; a failure
/// before commit, an expired deadline and a committed-but-unacknowledged
/// write each refuse with zero reads, mutations and provider attempts.
#[tokio::test]
async fn a6_durable_admission_under_faults() {
    let Some(url) = database() else { return };
    let mut s = paid();
    s.audit_deadline_ms = 1_500;
    let f = fixture(url, McpSettings { ..s.clone() }).await;
    let mut s2 = s.clone();
    s2.generation = policy(&f.tenant, Some("library"), Some(100_000), Some(1_000_000));
    let (a, r) = replica(&f, s2, "mcp-a6").await;
    let uid = "a6-user";
    let tok = f.reader(uid);
    let arrivals = f.rec.arrivals.load(Ordering::SeqCst);

    // Normal: the record exists before the handler (dispatched_at after
    // admitted_at), and the dispatch is counted once.
    let opened = tool(
        &r,
        &tok,
        "ask",
        json!({"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    let session = session_of(&opened);
    let (admitted_before, outcome): (bool, Option<String>) = sqlx::query_as(
        "SELECT admitted_at <= dispatched_at, outcome FROM mcp_invocations
          WHERE tenant_id = $1 AND tool = 'ask'",
    )
    .bind(&f.tenant)
    .fetch_one(a.pg_pool().unwrap())
    .await
    .unwrap();
    assert!(admitted_before);
    assert_eq!(outcome.as_deref(), Some("completed"));
    assert_eq!(counter(&a, "munarium_mcp_dispatches_total", "ask"), 1);

    for (fault, label) in [
        ("fail", "store-error"),
        ("delay", "deadline"),
        ("lost", "lost-ack"),
    ] {
        a.mcp
            .faults
            .fail_before_commit
            .store(fault == "fail", Ordering::SeqCst);
        a.mcp
            .faults
            .delay_ms
            .store(if fault == "delay" { 3_000 } else { 0 }, Ordering::SeqCst);
        a.mcp
            .faults
            .lose_ack
            .store(fault == "lost", Ordering::SeqCst);
        let sessions = f.sessions_of(uid).await;
        let dispatches = counter(&a, "munarium_mcp_dispatches_total", "");
        let k = fresh_key();
        for (name, args) in [
            ("list", json!({"kind": "collections"})),
            ("list", json!({"kind": "runbooks"})),
            (
                "ask",
                json!({"operation_key": k.clone(), "runbook": "handbook", "query": "orchid", "complete": false}),
            ),
            (
                "ask",
                json!({"operation_key": fresh_key(), "runbook": "handbook", "session_id": session, "query": "orchid", "complete": true}),
            ),
            (
                "close_session",
                json!({"operation_key": fresh_key(), "session_id": session}),
            ),
            ("get_session", json!({"session_id": session})),
            (
                "search",
                json!({"operation_key": fresh_key(), "query": "orchid", "collection": "alpha"}),
            ),
        ] {
            let res = tool(&r, &tok, name, args).await;
            assert_eq!(
                problem_slug(&res),
                "mcp-audit-unavailable",
                "{fault} {name}"
            );
            assert_eq!(res["structuredContent"]["executed"], false);
            assert!(!res.to_string().contains("injected"), "content-free");
        }
        assert_eq!(
            f.sessions_of(uid).await,
            sessions,
            "{fault}: zero mutations"
        );
        assert_eq!(
            counter(&a, "munarium_mcp_dispatches_total", ""),
            dispatches,
            "{fault}: zero dispatches"
        );
        assert_eq!(
            f.rec.arrivals.load(Ordering::SeqCst),
            arrivals,
            "{fault}: zero provider attempts"
        );
        assert!(
            counter(&a, "munarium_mcp_audit_refusals_total", label) >= 7,
            "{fault}"
        );
        a.mcp
            .faults
            .fail_before_commit
            .store(false, Ordering::SeqCst);
        a.mcp.faults.delay_ms.store(0, Ordering::SeqCst);
        a.mcp.faults.lose_ack.store(false, Ordering::SeqCst);
        if fault == "lost" {
            // The committed claim is marked withheld; a recovery read on a
            // second replica says it never ran, and dispatches nothing.
            let (b, rb) = replica(&f, enabled(), "mcp-a6-b").await;
            let mut status = String::new();
            for _ in 0..50 {
                let rcpt = tool(&rb, &tok, "ask", json!({"operation_key": k.clone()})).await;
                status = rcpt["structuredContent"]["status"]
                    .as_str()
                    .unwrap_or_default()
                    .to_string();
                if status == "not_executed" {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            assert_eq!(status, "not_executed");
            assert_eq!(counter(&b, "munarium_mcp_dispatches_total", ""), 0);
        }
    }
    // Discovery and listing are protocol operations, unaffected by faults.
    a.mcp
        .faults
        .fail_before_commit
        .store(true, Ordering::SeqCst);
    assert_eq!(rpc(&r, &tok, "tools/list", json!({})).await.status, 200);
    a.mcp
        .faults
        .fail_before_commit
        .store(false, Ordering::SeqCst);
}

/// A2-T1: with a recording provider, generation is refused with zero
/// physical calls unless paid tools are on AND the scope names an owner and
/// both allowances; a zero allowance admits nothing; expansion on a
/// `complete: false` turn is held to the same rule.
#[tokio::test]
async fn a2_generation_opt_in_counts_physical_arrivals() {
    let Some(url) = database() else { return };
    let f = fixture(url, enabled()).await;
    let uid = "a2-user";
    let tok = f.reader(uid);
    let session = native_session(&f, &tok, uid, "handbook").await;
    let exp_session = native_session(&f, &tok, uid, "expander").await;
    let cases: Vec<(&str, McpSettings)> = vec![
        ("paid tools disabled", enabled()),
        ("no policy", paid()),
        (
            "no owner",
            McpSettings {
                generation: policy(&f.tenant, None, Some(9_999), Some(99_999)),
                ..paid()
            },
        ),
        (
            "no request allowance",
            McpSettings {
                generation: policy(&f.tenant, Some("o"), None, Some(99_999)),
                ..paid()
            },
        ),
        (
            "no daily allowance",
            McpSettings {
                generation: policy(&f.tenant, Some("o"), Some(9_999), None),
                ..paid()
            },
        ),
        (
            "zero request",
            McpSettings {
                generation: policy(&f.tenant, Some("o"), Some(0), Some(99_999)),
                ..paid()
            },
        ),
        (
            "zero daily",
            McpSettings {
                generation: policy(&f.tenant, Some("o"), Some(9_999), Some(0)),
                ..paid()
            },
        ),
    ];
    for (case, settings) in cases {
        let (_, r) = replica(&f, settings, "mcp-a2").await;
        let before = f.rec.arrivals.load(Ordering::SeqCst);
        let res = tool(&r, &tok, "ask", json!({"operation_key": fresh_key(), "runbook": "handbook", "session_id": session, "query": "orchid", "complete": true})).await;
        assert_eq!(res["isError"], true, "{case}: {res}");
        let slug = problem_slug(&res);
        assert!(
            [
                "mcp-tool-unavailable",
                "mcp-generation-not-authorized",
                "mcp-allowance-exhausted"
            ]
            .contains(&slug.as_str()),
            "{case}: {slug}"
        );
        // Expansion on a complete:false turn: never reaches the provider.
        let _ = tool(&r, &tok, "ask", json!({"operation_key": fresh_key(), "runbook": "expander", "session_id": exp_session, "query": "orchid", "complete": false})).await;
        let _ = tool(
            &r,
            &tok,
            "ask",
            json!({"operation_key": fresh_key(), "question": "q?", "collections": ["alpha"]}),
        )
        .await;
        assert_eq!(
            f.rec.arrivals.load(Ordering::SeqCst),
            before,
            "{case}: zero physical calls"
        );
    }
    // Authorized generation for a model without pricing data.
    let (_, r) = replica(
        &f,
        McpSettings {
            generation: policy(&f.tenant, Some("o"), Some(50_000), Some(500_000)),
            ..paid()
        },
        "mcp-a2-ok",
    )
    .await;
    let before = f.rec.arrivals.load(Ordering::SeqCst);
    let res = tool(&r, &tok, "ask", json!({"operation_key": fresh_key(), "runbook": "handbook", "session_id": session, "query": "orchid", "complete": true})).await;
    assert_eq!(res["isError"], false, "{res}");
    let arrivals = f.rec.arrivals.load(Ordering::SeqCst) - before;
    assert_eq!(
        arrivals as i64,
        f.attempts().await,
        "every arrival was an admitted attempt"
    );
    // Native traffic is untouched by the MCP policy (no MCP rows added).
    let attempts = f.attempts().await;
    let (status, _) = f
        .native(
            "POST",
            &format!("/v1/sessions/{session}/turns"),
            &f.tok(uid, 0, &["query"]),
            uid,
            Some(json!({"query": "orchid", "complete": true})),
        )
        .await;
    assert_eq!(status, 200);
    assert_eq!(f.attempts().await, attempts);
}

fn ctx(
    tenant: &str,
    invocation: &str,
    policy: crate::mcp_generation::SharedPolicy,
) -> crate::mcp_generation::CallContext {
    crate::mcp_generation::CallContext {
        tenant: tenant.into(),
        invocation_id: invocation.into(),
        paid_enabled: true,
        policy: Ok(policy),
        admitted: Default::default(),
        settlement_failed: Default::default(),
    }
}

fn shared(request: u64, daily: &[(&str, &str, u64)]) -> crate::mcp_generation::SharedPolicy {
    crate::mcp_generation::SharedPolicy {
        payer: "shared".into(),
        request_ceiling: request,
        daily: daily
            .iter()
            .map(|(k, id, v)| ((k.to_string(), id.to_string()), *v))
            .collect(),
    }
}

async fn day_used(pool: &sqlx::PgPool, tenant: &str, kind: &str, id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COALESCE(sum(COALESCE(a.settled_units, a.bound_units)), 0)::bigint
           FROM mcp_token_attempt_scopes s JOIN mcp_token_attempts a USING (attempt_id)
          WHERE s.tenant_id = $1 AND s.scope_kind = $2 AND s.scope_id = $3",
    )
    .bind(tenant)
    .bind(kind)
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// A8-T1/A8-T2/A9-T1/A9-T2 on the accounting engine directly: the shared
/// request ceiling across stages and retries, every daily scope reserved
/// together, no partial reservation on refusal, two replicas racing for the
/// last capacity, settlement once, uncertain usage held, bound violations.
#[tokio::test]
async fn a8_a9_allowances_under_retries_and_concurrency() {
    use crate::mcp_generation::{admit_attempt, settle};
    let Some(url) = database() else { return };
    let f = fixture(url, enabled()).await;
    let pool = f.a.pg_pool().unwrap().clone();
    let t = &f.tenant;
    // The governing example: Legal (2,000/request) and Finance (8,000).
    let both = shared(
        8_000,
        &[
            ("collection", "legal", 50_000),
            ("collection", "finance", 50_000),
        ],
    );
    let c = ctx(t, "inv-shared", both.clone());
    let a1 = admit_attempt(Some(&pool), &c, "fixture", "m", 5_000)
        .await
        .unwrap();
    settle(Some(&pool), &a1, Some(5_000)).await.unwrap();
    let a2 = admit_attempt(Some(&pool), &c, "fixture", "m", 2_000)
        .await
        .unwrap();
    settle(Some(&pool), &a2, Some(2_000)).await.unwrap();
    let a3 = admit_attempt(Some(&pool), &c, "fixture", "m", 1_000)
        .await
        .unwrap(); // a retry
    settle(Some(&pool), &a3, Some(1_000)).await.unwrap();
    let refused = admit_attempt(Some(&pool), &c, "fixture", "m", 1)
        .await
        .unwrap_err();
    assert!(refused
        .to_string()
        .contains(crate::mcp_generation::ALLOWANCE_PREFIX));
    assert_eq!(day_used(&pool, t, "collection", "legal").await, 8_000);
    assert_eq!(day_used(&pool, t, "collection", "finance").await, 8_000);
    let payer: i64 = sqlx::query_scalar(
        "SELECT COALESCE(sum(COALESCE(settled_units, bound_units)), 0)::bigint FROM mcp_token_attempts WHERE tenant_id = $1 AND payer = 'shared'",
    )
    .bind(t)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(payer, 8_000, "the common payer is charged once per attempt");
    // A duplicate settlement receipt changes nothing.
    assert_eq!(
        settle(Some(&pool), &a3, Some(999)).await.unwrap(),
        (false, 0)
    );
    // Legal alone keeps its 2,000 ceiling.
    let legal = ctx(
        t,
        "inv-legal",
        shared(2_000, &[("collection", "legal", 50_000)]),
    );
    assert!(admit_attempt(Some(&pool), &legal, "fixture", "m", 2_001)
        .await
        .is_err());

    // A9-T2: one contributor's daily balance below the bound refuses the
    // whole attempt with no partial debit.
    let low = ctx(
        t,
        "inv-low",
        shared(
            10_000,
            &[
                ("collection", "roomy", 50_000),
                ("collection", "tight", 100),
            ],
        ),
    );
    assert!(admit_attempt(Some(&pool), &low, "fixture", "m", 500)
        .await
        .is_err());
    assert_eq!(
        day_used(&pool, t, "collection", "roomy").await,
        0,
        "no partial reservation"
    );
    // Unknown contributor / no common payer refuse before any reservation.
    let unknown = crate::mcp_generation::CallContext {
        policy: Err("unknown contributor".into()),
        ..ctx(t, "inv-unknown", shared(1, &[]))
    };
    assert!(admit_attempt(Some(&pool), &unknown, "fixture", "m", 1)
        .await
        .unwrap_err()
        .to_string()
        .contains(crate::mcp_generation::NOT_AUTHORIZED_PREFIX));

    // Two replicas race for the last daily capacity: exactly one wins.
    let pool_b = sqlx::PgPool::connect(&f.url).await.unwrap();
    let race = shared(10_000, &[("collection", "race", 1_000)]);
    let ca = ctx(t, "inv-race-a", race.clone());
    let cb = ctx(t, "inv-race-b", race);
    let (ra, rb) = tokio::join!(
        admit_attempt(Some(&pool), &ca, "fixture", "m", 600),
        admit_attempt(Some(&pool_b), &cb, "fixture", "m", 600),
    );
    assert_eq!(ra.is_ok() as u8 + rb.is_ok() as u8, 1, "{ra:?} {rb:?}");
    assert_eq!(day_used(&pool, t, "collection", "race").await, 600);

    // A8-T2: uncertain usage keeps the full reservation against its day.
    let unsure = ctx(
        t,
        "inv-unsure",
        shared(10_000, &[("collection", "unsure", 10_000)]),
    );
    let u = admit_attempt(Some(&pool), &unsure, "fixture", "m", 700)
        .await
        .unwrap();
    settle(Some(&pool), &u, None).await.unwrap();
    assert_eq!(day_used(&pool, t, "collection", "unsure").await, 700);
    let (state, day_ok): (String, bool) = sqlx::query_as(
        "SELECT state, day = (now() AT TIME ZONE 'UTC')::date FROM mcp_token_attempts WHERE attempt_id = $1",
    )
    .bind(&u.attempt_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), day_ok), ("uncertain", true));
    // A late reliable receipt settles once; a repeat does nothing.
    assert_eq!(settle(Some(&pool), &u, Some(650)).await.unwrap(), (true, 0));
    assert_eq!(
        settle(Some(&pool), &u, Some(650)).await.unwrap(),
        (false, 0)
    );
    // Overage is charged and recorded atomically; it doesn't suspend the model.
    let over = ctx(
        t,
        "inv-over",
        shared(5_010, &[("collection", "over", 100_000)]),
    );
    let o = admit_attempt(Some(&pool), &over, "fixture", "over-model", 100)
        .await
        .unwrap();
    assert_eq!(
        settle(Some(&pool), &o, Some(5_000)).await.unwrap(),
        (true, 4_900)
    );
    let observed: i64 =
        sqlx::query_scalar("SELECT observed_units FROM mcp_bound_violations WHERE attempt_id = $1")
            .bind(&o.attempt_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(observed, 5_000);
    assert_eq!(day_used(&pool, t, "collection", "over").await, 5_000);
    let last = admit_attempt(Some(&pool), &over, "fixture", "over-model", 10)
        .await
        .unwrap();
    assert_eq!(
        settle(Some(&pool), &last, Some(30)).await.unwrap(),
        (true, 20)
    );
    let next = admit_attempt(Some(&pool), &over, "fixture", "over-model", 1)
        .await
        .unwrap_err();
    assert!(
        next.to_string()
            .contains(crate::mcp_generation::ALLOWANCE_PREFIX),
        "{next}"
    );
    // No durable store: accounting is unavailable and nothing is sent.
    let none = admit_attempt(None, &over, "fixture", "m", 1)
        .await
        .unwrap_err();
    assert!(none
        .to_string()
        .contains(crate::mcp_generation::ACCOUNTING_PREFIX));
}

/// A8-T2: an MCP model call whose provider answers with an error, or whose
/// transport fails, leaves no attempt `reserved`: each physical attempt is
/// settled `uncertain` at its full bound (it may have run), charged once.
#[tokio::test]
async fn a8_failed_model_calls_settle_uncertain_at_the_full_bound() {
    let Some(url) = database() else { return };
    let f = fixture(url, enabled()).await;
    let (state, _) = replica(
        &f,
        McpSettings {
            generation: policy(&f.tenant, Some("o"), Some(50_000), Some(500_000)),
            ..paid()
        },
        "mcp-accounting",
    )
    .await;
    let pool = f.a.pg_pool().unwrap().clone();
    let t = &f.tenant;
    let arrivals = Arc::new(AtomicUsize::new(0));
    let seen = arrivals.clone();
    let app = axum::Router::new().route(
        "/api/chat",
        axum::routing::post(move || {
            let seen = seen.clone();
            async move {
                seen.fetch_add(1, Ordering::SeqCst);
                axum::http::StatusCode::BAD_REQUEST
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let refusing = format!("http://{}", listener.local_addr().unwrap());
    let _server = Abort(tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap()
    }));
    // A port with nothing listening: the transport fails.
    let closed = {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        format!("http://{}", l.local_addr().unwrap())
    };
    apply_named(&state, t, "refusing", &refusing).await;
    apply_named(&state, t, "unreachable", &closed).await;
    let store = state.store_for(t).await.unwrap();
    for (config, invocation) in [("refusing", "inv-error"), ("unreachable", "inv-transport")] {
        let c = Arc::new(ctx(
            t,
            invocation,
            shared(100_000, &[("collection", invocation, 100_000)]),
        ));
        let result = crate::mcp_generation::scope(
            c,
            crate::providers_api::op_complete(
                &state.provider_calls,
                t,
                store.as_ref(),
                config,
                munarium_api_types::CompleteRequest {
                    model: None,
                    provider: None,
                    tier: Some("fast".into()),
                    system: None,
                    prompt: Some("orchid?".into()),
                    max_tokens: Some(16),
                    temperature: None,
                    version_id: None,
                },
            ),
        )
        .await;
        assert!(result.is_err(), "{config}: the provider call failed");
        let rows: Vec<(String, Option<i64>, i64)> = sqlx::query_as(
            "SELECT state, settled_units, bound_units FROM mcp_token_attempts
              WHERE tenant_id = $1 AND invocation_id = $2",
        )
        .bind(t)
        .bind(invocation)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(rows.len(), 1, "{config}: one physical attempt");
        let (state, settled, bound) = &rows[0];
        assert_eq!(state, "uncertain", "{config}: never left reserved");
        assert_eq!(*settled, None, "{config}: the full bound stays charged");
        assert_eq!(
            day_used(&pool, t, "collection", invocation).await,
            *bound,
            "{config}: charged exactly once, at the bound"
        );
        let spend = crate::mcp_store::spend(&f.a, t, invocation).await.unwrap();
        assert_eq!(spend["attempts"], 1, "{config}");
        assert_eq!(spend["outstanding_reserved_tokens"], *bound, "{config}");
    }
    assert_eq!(
        arrivals.load(Ordering::SeqCst),
        1,
        "the error reached the stub once"
    );

    let overage = recorder(500, 50).await;
    apply_named(&state, t, "overage", &overage.endpoint).await;
    let invocation = "inv-metered-overage";
    let c = Arc::new(ctx(
        t,
        invocation,
        shared(50_000, &[("collection", invocation, 50_000)]),
    ));
    crate::mcp_generation::scope(
        c,
        crate::providers_api::op_complete(
            &state.provider_calls,
            t,
            store.as_ref(),
            "overage",
            munarium_api_types::CompleteRequest {
                tier: Some("fast".into()),
                prompt: Some("orchid?".into()),
                max_tokens: Some(16),
                ..Default::default()
            },
        ),
    )
    .await
    .unwrap();
    let (reserved, settled): (i64, i64) = sqlx::query_as(
        "SELECT bound_units, settled_units FROM mcp_token_attempts
          WHERE tenant_id = $1 AND invocation_id = $2",
    )
    .bind(t)
    .bind(invocation)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(settled, 550);
    assert!(settled > reserved);
    assert_eq!(
        counter(&state, "munarium_mcp_generation_excess_tokens_total", ""),
        (settled - reserved) as u64
    );
}

/// A8-T1 end to end: a request allowance that covers the expansion stage but
/// not the answer stage refuses the answer with zero further arrivals; a
/// daily allowance is exhausted across requests while request capacity
/// remains; provider arrivals always equal admitted attempts.
#[tokio::test]
async fn a8_request_and_daily_limits_through_the_endpoint() {
    let Some(url) = database() else { return };
    let f = fixture(url, enabled()).await;
    let uid = "a8-user";
    let tok = f.reader(uid);
    let session = native_session(&f, &tok, uid, "expander").await;
    let turn = || json!({"operation_key": fresh_key(), "runbook": "expander", "session_id": session, "query": "orchid", "complete": true});
    let arrivals = || f.rec.arrivals.load(Ordering::SeqCst);
    // The recorder reports 30 + 10 tokens per call, so each settled attempt
    // uses 40; a reservation is checked at its full bound before dispatch.
    const SETTLED: u64 = 40;
    let (_, r) = replica(
        &f,
        McpSettings {
            generation: policy(&f.tenant, Some("o"), Some(1_000_000), Some(10_000_000)),
            ..paid()
        },
        "mcp-a8-m",
    )
    .await;
    let res = tool(&r, &tok, "ask", turn()).await;
    assert_eq!(res["isError"], false, "{res}");
    let rows: Vec<(i64, Option<i64>)> = sqlx::query_as(
        "SELECT bound_units, settled_units FROM mcp_token_attempts WHERE tenant_id = $1 ORDER BY created_at",
    )
    .bind(&f.tenant)
    .fetch_all(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(rows.len(), 2, "expansion + answer: {rows:?}");
    assert!(
        rows.iter().all(|(_, s)| *s == Some(SETTLED as i64)),
        "settled once from reported usage: {rows:?}"
    );
    let (expansion, answer) = (rows[0].0 as u64, rows[1].0 as u64);
    assert!(
        expansion <= SETTLED + answer,
        "fixture precondition: {expansion} vs {answer}"
    );

    // Request allowance: room for the expansion only. The expansion runs,
    // the answer is refused before dispatch: one arrival, one attempt.
    let (_, r) = replica(
        &f,
        McpSettings {
            generation: policy(&f.tenant, Some("o"), Some(expansion + 1), Some(10_000_000)),
            ..paid()
        },
        "mcp-a8-r",
    )
    .await;
    let (a0, t0) = (arrivals(), f.attempts().await);
    let res = tool(&r, &tok, "ask", turn()).await;
    assert_eq!(problem_slug(&res), "mcp-allowance-exhausted", "{res}");
    assert_eq!((arrivals() - a0, f.attempts().await - t0), (1, 1));

    // Daily allowance with request capacity to spare: room for one more
    // request (its settled expansion, then its answer at full bound). The
    // next request's answer cannot fit: refused, with at most its optional
    // expansion admitted first, and every arrival an admitted attempt.
    let so_far = day_used(f.a.pg_pool().unwrap(), &f.tenant, "collection", &f.alpha).await as u64;
    let (_, r) = replica(
        &f,
        McpSettings {
            generation: policy(
                &f.tenant,
                Some("o"),
                Some(1_000_000),
                Some(so_far + SETTLED + answer),
            ),
            ..paid()
        },
        "mcp-a8-d",
    )
    .await;
    let first = tool(&r, &tok, "ask", turn()).await;
    assert_eq!(first["isError"], false, "{first}");
    let (a1, t1) = (arrivals(), f.attempts().await);
    let second = tool(&r, &tok, "ask", turn()).await;
    assert_eq!(problem_slug(&second), "mcp-allowance-exhausted", "{second}");
    assert!(
        arrivals() - a1 <= 1,
        "the answer never reached the provider"
    );
    assert_eq!((arrivals() - a1) as i64, f.attempts().await - t1);
    assert_eq!(
        arrivals() as i64,
        f.attempts().await,
        "arrivals == admitted attempts"
    );
    let _ = f.beta.clone();
}

/// A5-T5: recovery after a lost reply, across two `AppState`s over one
/// database; duplicates and races; conflicts; isolation; recovery-only mode;
/// expiry and pruning; renewal and narrowed authority.
#[tokio::test]
async fn a5_t5_recovery_across_replicas() {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let (b, rb) = replica(&f, paid(), "mcp-b").await;
    let uid = "t5-user";
    let tok = f.reader(uid);

    // Open and ask on A; recover the first turn across replicas after a lost reply.
    let k = fresh_key();
    let opened = tool(
        &f.ra,
        &tok,
        "ask",
        json!({"operation_key": k.clone(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    let session = session_of(&opened);
    let renewed = f.reader(uid); // a new jti, same authority
    let rcpt = tool(&rb, &renewed, "ask", json!({"operation_key": k.clone()})).await;
    assert_eq!(
        rcpt["_meta"][crate::mcp_tools::RESULT_KIND],
        "receipt",
        "{rcpt}"
    );
    let s = &rcpt["structuredContent"];
    assert_eq!(
        (s["kind"].as_str(), s["status"].as_str()),
        (Some("operation_receipt"), Some("completed"))
    );
    assert_eq!(s["outcome"]["session_id"], json!(session));
    assert_eq!(
        s["outcome"]["turn_ordinal"],
        opened["structuredContent"]["ordinal"]
    );
    assert!(s["outcome"]["turn_ordinal"].is_number());
    assert!(
        !rcpt.to_string().contains("permitted_collections"),
        "no body in a receipt"
    );
    // A duplicate execution on B returns the receipt, not a second session.
    let sessions = f.sessions_of(uid).await;
    let dup = tool(
        &rb,
        &tok,
        "ask",
        json!({"operation_key": k.clone(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    assert_eq!(dup["structuredContent"]["status"], "completed");
    assert_eq!(dup["structuredContent"]["outcome"], s["outcome"]);
    assert_eq!(sessions, 1);
    assert_eq!(f.sessions_of(uid).await, sessions);
    let transcript = tool(&rb, &tok, "get_session", json!({"session_id": session})).await;
    assert_eq!(
        transcript["structuredContent"]["turns"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        counter(&b, "munarium_mcp_dispatches_total", "ask"),
        0,
        "zero further dispatches"
    );
    // Changed arguments: a typed conflict.
    let conflict = tool(
        &rb,
        &tok,
        "ask",
        json!({"operation_key": k.clone(), "runbook": "expander", "query": "orchid", "complete": false}),
    )
    .await;
    assert_eq!(problem_slug(&conflict), "mcp-operation-conflict");
    // Another uid, the same key: indistinguishable from absent.
    let stranger = tool(
        &rb,
        &f.reader("t5-other"),
        "ask",
        json!({"operation_key": k.clone()}),
    )
    .await;
    assert_eq!(stranger["structuredContent"]["status"], "not_found");
    let absent = tool(&rb, &tok, "ask", json!({"operation_key": fresh_key()})).await;
    assert_eq!(
        absent["structuredContent"],
        json!({"kind": "operation_receipt", "tool": "ask", "operation_key": absent["structuredContent"]["operation_key"], "status": "not_found"})
    );
    // Narrowed authority: the runbook leaves the allowlist; same response.
    let narrowed = token(&f.tenant, uid, 0, &["mcp", "query"], Some(&["expander"]));
    let hidden = tool(&rb, &narrowed, "ask", json!({"operation_key": k.clone()})).await;
    assert_eq!(hidden["structuredContent"]["status"], "not_found");
    // Each lookup was admitted separately and linked to the original.
    let linked: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_invocations i JOIN mcp_operations o
            ON o.invocation_id = i.original_invocation_id
         WHERE i.tenant_id = $1 AND o.key_id = $2",
    )
    .bind(&f.tenant)
    .bind(k["id"].as_str().unwrap())
    .fetch_one(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert!(linked >= 3, "{linked}");

    // Race identical arguments under one key: one session. Under distinct
    // keys: two sessions.
    let before = f.sessions_of(uid).await;
    let same = fresh_key();
    let (x, y) = tokio::join!(
        tool(
            &f.ra,
            &tok,
            "ask",
            json!({"operation_key": same.clone(), "runbook": "handbook", "query": "orchid", "complete": false})
        ),
        tool(
            &rb,
            &tok,
            "ask",
            json!({"operation_key": same.clone(), "runbook": "handbook", "query": "orchid", "complete": false})
        ),
    );
    assert_eq!(f.sessions_of(uid).await, before + 1, "{x} {y}");
    let (x, y) = tokio::join!(
        tool(
            &f.ra,
            &tok,
            "ask",
            json!({"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false})
        ),
        tool(
            &rb,
            &tok,
            "ask",
            json!({"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false})
        ),
    );
    assert_eq!(f.sessions_of(uid).await, before + 3, "{x} {y}");

    // Recover the session ask's ordinal, then read the turn.
    let ka = fresh_key();
    let turn = tool(&f.ra, &tok, "ask", json!({"operation_key": ka.clone(), "runbook": "handbook", "session_id": session, "query": "orchid", "complete": false})).await;
    assert_eq!(turn["isError"], false, "{turn}");
    let rc = tool(&rb, &tok, "ask", json!({"operation_key": ka.clone()})).await;
    let ordinal = rc["structuredContent"]["outcome"]["turn_ordinal"]
        .as_u64()
        .unwrap();
    assert_eq!(Some(ordinal), turn["structuredContent"]["ordinal"].as_u64());
    assert_eq!(
        rc["structuredContent"]["spend"]["attempts"], 0,
        "zero provider work: {rc}"
    );
    let read = tool(
        &rb,
        &tok,
        "get_session",
        json!({"session_id": session, "ordinal": ordinal}),
    )
    .await;
    assert_eq!(
        read["structuredContent"]["turns"][0]["ordinal"].as_u64(),
        Some(ordinal)
    );

    // A local-only search records zero inference work.
    let ks = fresh_key();
    tool(
        &f.ra,
        &tok,
        "search",
        json!({"operation_key": ks.clone(), "query": "orchid", "collection": "alpha"}),
    )
    .await;
    let rs = tool(&rb, &tok, "search", json!({"operation_key": ks.clone()})).await;
    assert_eq!(rs["structuredContent"]["status"], "completed");
    assert_eq!(
        rs["structuredContent"]["inference"]["generation"]["attempts"],
        0
    );

    // close_session: idempotent, its recovery returns the state.
    let kc = fresh_key();
    tool(
        &f.ra,
        &tok,
        "close_session",
        json!({"operation_key": kc.clone(), "session_id": session}),
    )
    .await;
    let rcl = tool(
        &rb,
        &tok,
        "close_session",
        json!({"operation_key": kc.clone()}),
    )
    .await;
    assert_eq!(
        rcl["structuredContent"]["outcome"]["session_id"],
        json!(session)
    );

    // Recover a stateless ask that incurred spend. Recovery creates zero new reservations and
    // reports settled usage separately from outstanding reservations.
    let (_, rpaid) = replica(
        &f,
        McpSettings {
            generation: policy(&f.tenant, Some("o"), Some(100_000), Some(1_000_000)),
            ..paid()
        },
        "mcp-b-paid",
    )
    .await;
    let kq = fresh_key();
    let asked = tool(&rpaid, &tok, "ask", json!({"operation_key": kq.clone(), "question": "What is described?", "collections": ["alpha"]})).await;
    assert_eq!(asked["isError"], false, "{asked}");
    let attempts = f.attempts().await;
    // Disable new work and exhaust the budget: recovery still answers.
    let mut recovery_only = paid();
    recovery_only.execution = Execution::RecoveryOnly;
    recovery_only.generation = policy(&f.tenant, Some("o"), Some(0), Some(0));
    let (_, rro) = replica(&f, recovery_only, "mcp-b-ro").await;
    let listed = rpc(&rro, &tok, "tools/list", json!({})).await;
    let ask_tool = listed.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "ask")
        .unwrap()
        .clone();
    assert_eq!(
        ask_tool["inputSchema"]["required"],
        json!(["operation_key"])
    );
    let rq = tool(&rro, &tok, "ask", json!({"operation_key": kq.clone()})).await;
    assert_eq!(rq["structuredContent"]["status"], "completed", "{rq}");
    let spend = &rq["structuredContent"]["spend"];
    assert!(spend["attempts"].as_i64().unwrap() >= 1);
    assert_eq!(spend["outstanding_reserved_tokens"], 0);
    assert!(spend["settled_tokens"].as_i64().unwrap() > 0);
    assert_eq!(f.attempts().await, attempts, "recovery made no reservation");
    let blocked = tool(
        &rro,
        &tok,
        "ask",
        json!({"operation_key": fresh_key(), "question": "q?", "collections": ["alpha"]}),
    )
    .await;
    assert_eq!(problem_slug(&blocked), "mcp-tool-unavailable");

    // Expiry: a key already expired, beyond the window, or too short for the
    // work deadline cannot admit work; nothing runs.
    let sessions = f.sessions_of(uid).await;
    for (k, why) in [
        (
            key(&format!("k{}", uuid::Uuid::new_v4().simple()), -10),
            "expired",
        ),
        (
            key(&format!("k{}", uuid::Uuid::new_v4().simple()), 30 * 86_400),
            "window",
        ),
        (
            key(&format!("k{}", uuid::Uuid::new_v4().simple()), 60),
            "deadline",
        ),
    ] {
        let res = tool(
            &rb,
            &tok,
            "ask",
            json!({"operation_key": k, "runbook": "handbook", "query": "orchid", "complete": false}),
        )
        .await;
        assert_eq!(
            problem_slug(&res),
            "mcp-operation-key-invalid",
            "{why}: {res}"
        );
    }
    assert_eq!(f.sessions_of(uid).await, sessions);
    // A claimed key past its expiry is pruned; a late execution with it is
    // refused and its lookup finds nothing: zero new execution.
    let kp = fresh_key();
    tool(
        &f.ra,
        &tok,
        "ask",
        json!({"operation_key": kp.clone(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    sqlx::query("UPDATE mcp_operations SET expires_at = now() - interval '2 days' WHERE tenant_id = $1 AND key_id = $2")
        .bind(&f.tenant)
        .bind(kp["id"].as_str().unwrap())
        .execute(f.a.pg_pool().unwrap())
        .await
        .unwrap();
    assert!(
        crate::cleanup::tests::remove_now(
            f.a.pg_pool().unwrap(),
            munarium_store_pg::cleanup::Records::McpOperationKeys,
            std::time::Duration::from_secs(86_400),
        )
        .await
            >= 1
    );
    let sessions = f.sessions_of(uid).await;
    let mut late = kp.clone();
    late["expires_at"] = json!((chrono::Utc::now() - chrono::Duration::days(2))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    let res = tool(
        &rb,
        &tok,
        "ask",
        json!({"operation_key": late.clone(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    assert_eq!(problem_slug(&res), "mcp-operation-key-invalid");
    let gone = tool(&rb, &tok, "ask", json!({"operation_key": late})).await;
    assert_eq!(gone["structuredContent"]["status"], "not_found");
    assert_eq!(f.sessions_of(uid).await, sessions);
    // The same pruned key id with a NEW, valid expiry: the tombstone keeps
    // it spent, so it is refused and nothing runs a second time.
    let reopened = key(kp["id"].as_str().unwrap(), 3600);
    let res = tool(
        &rb,
        &tok,
        "ask",
        json!({"operation_key": reopened, "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    assert_eq!(problem_slug(&res), "mcp-operation-key-invalid", "{res}");
    assert_eq!(
        f.sessions_of(uid).await,
        sessions,
        "a pruned key never reopens"
    );
    let tombstones: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM mcp_operation_tombstones WHERE tenant_id = $1 AND key_id = $2",
    )
    .bind(&f.tenant)
    .bind(kp["id"].as_str().unwrap())
    .fetch_one(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(tombstones, 1);
    // A live key presented again with a different expiry is not the same
    // key: refused, never a receipt or a second claim.
    let kx = fresh_key();
    tool(
        &f.ra,
        &tok,
        "ask",
        json!({"operation_key": kx.clone(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    let sessions = f.sessions_of(uid).await;
    let shifted = key(kx["id"].as_str().unwrap(), 7200);
    let res = tool(
        &rb,
        &tok,
        "ask",
        json!({"operation_key": shifted, "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    assert_eq!(problem_slug(&res), "mcp-operation-key-invalid", "{res}");
    assert_eq!(f.sessions_of(uid).await, sessions);
    let _ = f.beta.clone();
}

#[tokio::test]
async fn a_refused_first_turn_preserves_the_opened_session_in_the_receipt() {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let uid = "first-turn-refusal";
    let tok = f.reader(uid);
    let args = json!({"operation_key": fresh_key(), "runbook": "handbook",
                      "query": "orchid", "complete": true});
    let first = tool(&f.ra, &tok, "ask", args.clone()).await;
    assert_eq!(problem_slug(&first), "mcp-generation-not-authorized");
    let replay = tool(&f.ra, &tok, "ask", args).await;
    assert_eq!(replay["structuredContent"]["status"], "refused");
    let id = replay["structuredContent"]["outcome"]["session_id"]
        .as_str()
        .unwrap();
    let session = tool(&f.ra, &tok, "get_session", json!({"session_id": id})).await;
    assert_eq!(session["structuredContent"]["session_id"], id);
    assert_eq!(f.sessions_of(uid).await, 1);
    assert_eq!(f.rec.arrivals.load(Ordering::SeqCst), 0);
}

fn checkpoint_credential(f: &Fixture, uid: &str, clearance: i32, compartments: &[&str]) -> String {
    munarium_access::issue(
        SECRET,
        uid,
        &f.tenant,
        clearance,
        compartments.iter().map(|name| name.to_string()).collect(),
        vec!["mcp".into(), "query".into()],
        Some(vec!["handbook".into()]),
        3600,
        format!("tok-{}", uuid::Uuid::new_v4().simple()),
    )
    .unwrap()
    .0
}

fn checkpoint_ask() -> Value {
    json!({"operation_key": fresh_key(), "runbook": "handbook",
           "query": "orchid", "complete": false})
}

fn start_checkpoint_ask(f: &Fixture, bearer: &str, args: &Value) -> tokio::task::JoinHandle<Value> {
    let router = f.ra.clone();
    let bearer = bearer.to_string();
    let args = args.clone();
    tokio::spawn(async move { tool(&router, &bearer, "ask", args).await })
}

async fn await_session_pause(pause: &crate::mcp_store::SessionPause) {
    tokio::time::timeout(std::time::Duration::from_secs(20), pause.reached.notified())
        .await
        .expect("the combined ask reached the pause");
}

async fn opened_checkpoint_session(f: &Fixture, uid: &str) -> String {
    sqlx::query_scalar("SELECT id FROM sessions WHERE tenant_id = $1 AND uid = $2")
        .bind(&f.tenant)
        .bind(uid)
        .fetch_one(f.a.pg_pool().unwrap())
        .await
        .unwrap()
}

async fn assert_checkpoint_hidden(f: &Fixture, router: &axum::Router, uid: &str, args: &Value) {
    let recovery = json!({"operation_key": args["operation_key"]});
    let hidden = json!({"kind": "operation_receipt", "tool": "ask",
                        "operation_key": args["operation_key"]["id"], "status": "not_found"});
    // Each credential still permits the runbook and has the same tenant and uid.
    for narrowed in [
        checkpoint_credential(f, uid, 2, &["review"]),
        checkpoint_credential(f, uid, 3, &[]),
    ] {
        for call in [recovery.clone(), args.clone()] {
            let result = tool(router, &narrowed, "ask", call).await;
            assert_eq!(result["structuredContent"], hidden);
        }
    }
}

async fn assert_unknown_checkpoint(f: &Fixture, uid: &str, bearer: &str, args: Value) {
    let session = opened_checkpoint_session(f, uid).await;
    let replay = tool(&f.ra, bearer, "ask", args).await;
    assert_eq!(replay["structuredContent"]["status"], "unknown", "{replay}");
    assert_eq!(
        replay["structuredContent"]["outcome"]["session_id"],
        session
    );
    assert!(replay["structuredContent"]["outcome"]["turn_ordinal"].is_null());
    let invocation = replay["structuredContent"]["invocation_id"]
        .as_str()
        .unwrap();
    assert_eq!(f.sessions_of(uid).await, 1);
    let transcript = tool(&f.ra, bearer, "get_session", json!({"session_id": session})).await;
    assert_eq!(transcript["structuredContent"]["turns"], json!([]));

    // The audit writer is asynchronous. Check the original execution's attribution.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            let recorded: Option<Option<String>> = sqlx::query_scalar(
                "SELECT session_id FROM interactions WHERE tenant_id = $1 AND uid = $2
                 AND plane = 'mcp' AND method = 'tools/call ask'
                 AND request->>'action' = 'open_and_ask' AND request->>'invocation_id' = $3",
            )
            .bind(&f.tenant)
            .bind(uid)
            .bind(invocation)
            .fetch_optional(f.a.pg_pool().unwrap())
            .await
            .unwrap();
            if let Some(recorded) = recorded {
                assert_eq!(recorded.as_deref(), Some(session.as_str()));
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the open-and-ask interaction was recorded");
}

#[tokio::test]
async fn interrupted_runbook_ask_recovers_its_checkpoint_across_deadline() {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let (_, recovery_router) = replica(&f, paid(), "mcp-recovery").await;
    let uid = "after-checkpoint";
    let bearer = checkpoint_credential(&f, uid, 3, &["review"]);
    let args = checkpoint_ask();
    let pause = &f.a.mcp.faults.before_first_turn;
    pause.enabled.store(true, Ordering::SeqCst);
    let call = start_checkpoint_ask(&f, &bearer, &args);
    await_session_pause(pause).await;
    call.abort();
    assert!(call.await.unwrap_err().is_cancelled());

    let session = opened_checkpoint_session(&f, uid).await;
    let replay = tool(&recovery_router, &bearer, "ask", args.clone()).await;
    assert_eq!(replay["structuredContent"]["status"], "pending", "{replay}");
    assert_eq!(
        replay["structuredContent"]["outcome"]["session_id"],
        session
    );
    assert_eq!(f.sessions_of(uid).await, 1);
    assert_checkpoint_hidden(&f, &recovery_router, uid, &args).await;

    // Advance this claim past its deadline on the database clock. The
    // interrupted task never records a terminal outcome.
    let expired = sqlx::query(
        "UPDATE mcp_operations SET deadline_at = clock_timestamp() - interval '1 second'
         WHERE tenant_id = $1 AND uid = $2 AND tool = 'ask' AND key_id = $3 AND state = 'pending'",
    )
    .bind(&f.tenant)
    .bind(uid)
    .bind(args["operation_key"]["id"].as_str().unwrap())
    .execute(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(expired.rows_affected(), 1);

    let replay = tool(&recovery_router, &bearer, "ask", args.clone()).await;
    assert_eq!(replay["structuredContent"]["status"], "unknown", "{replay}");
    assert_eq!(
        replay["structuredContent"]["outcome"]["session_id"],
        session
    );
    assert_checkpoint_hidden(&f, &recovery_router, uid, &args).await;
    assert_eq!(f.sessions_of(uid).await, 1);
    let transcript = tool(
        &recovery_router,
        &bearer,
        "get_session",
        json!({"session_id": session}),
    )
    .await;
    assert_eq!(transcript["structuredContent"]["turns"], json!([]));
}

#[tokio::test]
async fn checkpoint_timeout_retains_session_and_checks_authority_before_linkage() {
    let Some(url) = database() else { return };
    let f = fixture(
        url,
        McpSettings {
            call_deadline_secs: 12,
            ..paid()
        },
    )
    .await;
    let uid = "checkpoint-timeout";
    let bearer = checkpoint_credential(&f, uid, 3, &["review"]);
    let args = checkpoint_ask();
    let pause = &f.a.mcp.faults.before_session_checkpoint;
    pause.enabled.store(true, Ordering::SeqCst);
    let call = start_checkpoint_ask(&f, &bearer, &args);
    await_session_pause(pause).await;

    let pending = tool(
        &f.ra,
        &bearer,
        "ask",
        json!({"operation_key": args["operation_key"]}),
    )
    .await;
    assert_eq!(
        pending["structuredContent"]["status"], "pending",
        "{pending}"
    );
    assert!(pending["structuredContent"]["outcome"]["session_id"].is_null());
    assert_checkpoint_hidden(&f, &f.ra, uid, &args).await;
    assert!(
        !call.is_finished(),
        "attenuation was checked before the checkpoint deadline"
    );

    let timed_out = call.await.unwrap();
    assert_eq!(problem_slug(&timed_out), "storage-error", "{timed_out}");
    assert_unknown_checkpoint(&f, uid, &bearer, args).await;
}

#[tokio::test]
async fn checkpoint_write_failure_retains_the_opened_session() {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let uid = "checkpoint-write-failure";
    let bearer = f.reader(uid);
    let args = checkpoint_ask();
    f.a.mcp
        .faults
        .fail_session_checkpoint
        .store(true, Ordering::SeqCst);
    let failed = tool(&f.ra, &bearer, "ask", args.clone()).await;
    assert_eq!(problem_slug(&failed), "storage-error", "{failed}");
    assert_unknown_checkpoint(&f, uid, &bearer, args).await;
}

/// A5-T3 / A6-T3: with MCP rows in place, a replica with the switch off
/// serves every native read and write, `/mcp` is gone, and the report
/// filters work for every plane; the inner dispatch was counted once.
#[tokio::test]
async fn a5_t3_default_off_rollback_over_mcp_rows() {
    let Some(url) = database() else { return };
    let f = fixture(url, paid()).await;
    let uid = "rollback-user";
    let tok = f.reader(uid);
    let rest_before = counter(&f.a, "munarium_admission_total", "plane=\"rest\"");
    let opened = tool(
        &f.ra,
        &tok,
        "ask",
        json!({"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    let session = session_of(&opened);
    // Counted once: one MCP admission, and one REST-plane R7 slot for the
    // MCP request; the inner dispatch is not admitted again.
    assert_eq!(counter(&f.a, "munarium_mcp_admissions_total", "ask"), 1);
    assert_eq!(
        counter(&f.a, "munarium_admission_total", "plane=\"rest\"") - rest_before,
        1,
        "one R7 slot for the MCP request"
    );
    assert!(f.invocations().await >= 1);

    let (_, off) = replica(&f, McpSettings::default(), "mcp-off").await;
    let r = send_raw(&off, "POST", Some(&tok), JSON_HEADERS, b"{}".to_vec()).await;
    assert_eq!(r.status, 404);
    let native_tok = f.tok(uid, 0, &["query"]);
    let get = off
        .clone()
        .oneshot(
            axum::http::Request::get(format!("/v1/sessions/{session}"))
                .header("authorization", format!("Bearer {native_tok}"))
                .header("x-munarium-uid", uid)
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(get.status(), 200);
    let turn = off
        .clone()
        .oneshot(
            axum::http::Request::post(format!("/v1/sessions/{session}/turns"))
                .header("authorization", format!("Bearer {native_tok}"))
                .header("x-munarium-uid", uid)
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"query": "orchid"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(turn.status(), 200);
    for plane in ["rest", "grpc", "mcp"] {
        let rows = crate::reports_api::op_timeseries(&f.a, &f.tenant, "1h", Some(plane)).await;
        assert!(rows.is_ok(), "{plane}");
    }
    assert!(
        crate::reports_api::op_timeseries(&f.a, &f.tenant, "1h", Some("ws"))
            .await
            .is_err()
    );
}

// A7-T1 candidate tests. The published v1.4.0 comparison belongs to release qualification.
const MGMT: &str = "mcp-test-mgmt";

/// A config with a management credential for the broker and the given
/// configured token lifetime.
fn broker_config(database_url: Option<String>, tenant: &str, instance: &str, ttl: u64) -> Config {
    let mut c = config(database_url, tenant, instance);
    c.auth = AuthMode::Static(vec![
        (RW.into(), tenant.into(), crate::config::StaticRole::Rw),
        (MGMT.into(), tenant.into(), crate::config::StaticRole::Mgmt),
    ]);
    c.token_ttl_secs = ttl;
    c
}

/// `POST /v1/access-tokens` as the broker, with a raw JSON body.
async fn issue_raw(router: &axum::Router, credential: &str, body: String) -> (u16, Value) {
    let resp = router
        .clone()
        .oneshot(
            axum::http::Request::post("/v1/access-tokens")
                .header("authorization", format!("Bearer {credential}"))
                .header("x-munarium-uid", "broker")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = resp.status().as_u16();
    let bytes = to_bytes(resp.into_body(), 1 << 20).await.unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

/// A reader grant with an optional `ttl_secs` (any JSON value).
fn grant(uid: &str, ttl: Option<Value>) -> String {
    let mut body = json!({
        "uid": uid,
        "access_level": 0,
        "scopes": ["mcp", "query", "evidence_read"],
    });
    if let Some(t) = ttl {
        body["ttl_secs"] = t;
    }
    body.to_string()
}

/// Issue through REST and return the token with its verified claims, after
/// checking that the response's `expires_at` is the signed `exp`.
async fn issue_ok(
    router: &axum::Router,
    uid: &str,
    ttl: Option<Value>,
) -> (String, munarium_access::AccessClaims) {
    let (status, body) = issue_raw(router, MGMT, grant(uid, ttl)).await;
    assert_eq!(status, 200, "{body}");
    let token = body["token"].as_str().unwrap().to_string();
    let claims = munarium_access::verify(SECRET, &token).unwrap();
    assert_eq!(body["jti"], json!(claims.jti));
    let expires_at = chrono::DateTime::parse_from_rfc3339(body["expires_at"].as_str().unwrap())
        .unwrap()
        .timestamp();
    assert_eq!(
        expires_at, claims.exp,
        "the reported expiry is the signed one"
    );
    (token, claims)
}

/// Undo one intended change, which must occur exactly `count` times.
fn undo_listing_change(bytes: &mut String, count: usize, current: &str, old: &str) {
    assert_eq!(bytes.matches(current).count(), count, "{current}");
    *bytes = bytes.replace(current, old);
}

// Only the ask input schema changed shape. Verify every new description,
// then reconstruct the old constraints without replacing other fields.
fn restore_ask(reply: &Reply, paid: bool, bytes: &mut String) {
    let ask = reply.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "ask")
        .unwrap();
    let mut schema = ask["inputSchema"].clone();
    assert_eq!(schema.as_object().unwrap().len(), 4);
    let current = schema.to_string();
    let fields = &mut schema["properties"];
    if paid {
        // Server 1.7 added this argument. Check all of it, then take it out.
        assert_eq!(
            fields.as_object_mut().unwrap().remove("multi_collection"),
            Some(json!({
                "type": "boolean",
                "description": "Optional with collections only. Set true to attribute statements and report possible conflicts between the collections. An empty list does not establish agreement."
            }))
        );
        for (name, detail) in [
            (
                "collections",
                "For a stateless answer, supply collections and question. Omit runbook and query.",
            ),
            ("question", "Required with collections only."),
            ("effective_on", "Optional with collections only."),
            (
                "runbook",
                "For a session turn, supply runbook and query. Omit collections and question.",
            ),
            ("query", "Required with runbook only."),
            (
                "session_id",
                "With runbook and query, continue a session on that runbook. Omit to open a session.",
            ),
            ("filter", "Optional with either collections and question or runbook and query."),
            ("top_k", "Optional with runbook only."),
            ("complete", "Optional with runbook only."),
            ("research_profile", "Optional with runbook only."),
        ] {
            let actual = fields[name].as_object_mut().unwrap().remove("description");
            assert_eq!(actual, Some(json!(detail)), "{name}");
        }
        schema["oneOf"] = json!([
            {"maxProperties": 1},
            {
                "required": ["collections", "question"],
                "propertyNames": {"enum": ["operation_key", "collections", "question", "effective_on", "filter"]}
            },
            {
                "required": ["runbook", "query"],
                "propertyNames": {"enum": ["operation_key", "runbook", "query", "filter", "session_id", "top_k", "complete", "research_profile"]}
            }
        ]);
        schema["description"] = json!(
            "Use collections and question for a stateless answer, or runbook and query for a session turn. Include session_id to continue a session on that runbook. Send operation_key alone to recover."
        );
    } else {
        assert_eq!(fields["operation_key"]["description"], "Recovery only on this deployment. Send the original operation_key alone to read the receipt.");
        fields["operation_key"]["description"] = json!("Chosen and retained by the client BEFORE the call. Reuse it, alone, to recover an interrupted call; never extend it or mint a new one automatically.");
        schema["description"] = json!(
            "Recovery only on this deployment: operation_key alone reads the call's receipt."
        );
    }
    undo_listing_change(bytes, 1, &current, &schema.to_string());
}

// Check the new guidance before restoring only the former report constraints.
// All other bytes still participate in the no-policy digest.
fn restore_usage_report(reply: &Reply, bytes: &mut String) {
    let report = reply.body["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == "usage_report")
        .unwrap();
    let mut schema = report["inputSchema"].clone();
    let current = schema.to_string();
    assert!(schema.get("oneOf").is_none());
    for (field, expected) in [
        ("report", "Choose usage, cost or budgets. For budgets supply only report and optional limit and cursor."),
        ("group_by", "For usage only. Omit for cost and budgets."),
        ("from", "Optional for usage and cost. Omit for budgets."),
        ("to", "Optional for usage and cost. Omit for budgets."),
    ] {
        let actual = schema["properties"][field].as_object_mut().unwrap().remove("description");
        assert_eq!(actual, Some(json!(expected)), "{field}");
    }
    schema["oneOf"] = json!([
        {"properties":{"report":{"const":"usage"}}},
        {"properties":{"report":{"const":"cost"}},"not":{"required":["group_by"]}},
        {"properties":{"report":{"const":"budgets"}},"propertyNames":{"enum":["report","limit","cursor"]}}
    ]);
    undo_listing_change(bytes, 1, &current, &schema.to_string());
}

#[tokio::test]
async fn unconfigured_compute_preserves_the_research_listing() {
    check_unconfigured_listing(None).await;
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "requires isolated PostgreSQL")]
async fn unconfigured_compute_preserves_the_postgres_listing() {
    let (_db, url) = crate::quota_tests::isolated_database()
        .await
        .expect("requires isolated PostgreSQL");
    check_unconfigured_listing(Some(url)).await;
}

async fn check_unconfigured_listing(database: Option<String>) {
    let app = |settings| {
        AppState::new_with_mcp(
            config(database.clone(), "tenant-m", "mcp-listing"),
            settings,
        )
    };
    let ordinary = ["mcp", "query", "audit_read", "ops_read", "evidence_read"];
    let mut scopes = ordinary.to_vec();
    scopes.push("evidence_code");
    let bearer = token("tenant-m", "reader", 0, &scopes, None);
    let disabled = McpSettings::from_lookup(|_| None).unwrap();
    let off = crate::rest::router(app(disabled).await.unwrap());
    assert_eq!(
        rpc(&off, &bearer, "tools/list", json!({})).await.status,
        404
    );

    let research = [
        "list",
        "search",
        "ask",
        "get_session",
        "close_session",
        "get_evidence",
    ];
    for named in [false, true] {
        let settings = McpSettings::from_lookup(|key| {
            (key == "MUNARIUM_MCP" || (named && key == "MUNARIUM_MCP_TOOL_SETS"))
                .then(|| "enabled".to_string())
        })
        .unwrap();
        let router = crate::rest::router(app(settings).await.unwrap());
        let issue = |grants: &[&str]| {
            if named {
                token_with_sets(
                    "tenant-m",
                    "reader",
                    grants,
                    Some(&["research", "audit", "operator", "evidence"]),
                )
            } else {
                token("tenant-m", "reader", 0, grants, None)
            }
        };
        let bearer = issue(&scopes);
        let before = issue(&ordinary);
        for (list, original) in [
            (
                rpc(&router, &bearer, "tools/list", json!({})).await,
                rpc(&router, &before, "tools/list", json!({})).await,
            ),
            (
                legacy(&router, &bearer, "tools/list", json!({})).await,
                legacy(&router, &before, "tools/list", json!({})).await,
            ),
        ] {
            assert_eq!(list.status, 200);
            assert_eq!(tool_names(&list), research);
            assert_eq!(list.bytes, original.bytes);
        }
        let call = rpc(
            &router,
            &bearer,
            "tools/call",
            json!({"name":"compute_evidence","arguments":{}}),
        )
        .await;
        assert_eq!(call.body["error"]["code"], INVALID_PARAMS);
        assert_eq!(
            call.body["error"]["message"],
            "Unknown tool: compute_evidence"
        );
        let evidence = rpc_on(&router, "/mcp/evidence", &bearer, "tools/list", json!({})).await;
        assert_eq!(evidence.status, 404);
        if named {
            assert!(evidence.body["type"]
                .as_str()
                .unwrap()
                .ends_with("/mcp-set-unavailable"));
            for (path, expected) in [
                ("/mcp/audit", crate::mcp_tool_sets::AUDIT_TOOLS),
                (OP_PATH, crate::mcp_tool_sets::OPERATOR_TOOLS),
            ] {
                let list = rpc_on(&router, path, &bearer, "tools/list", json!({})).await;
                assert_eq!(list.status, 200);
                assert_eq!(tool_names(&list), expected);
                assert!(!expected.contains(&"compute_evidence"));
                let original = rpc_on(&router, path, &before, "tools/list", json!({})).await;
                assert_eq!(list.bytes, original.bytes, "{path}");
            }
        }
    }
}

#[tokio::test]
async fn research_tool_sets_preserve_1_6_listing_except_for_limits_and_search_filter() {
    use sha2::{Digest, Sha256};

    // The evidence page change raised only this maximum from 200 to 10,000.
    // Check the new value before comparing the original bytes with the 1.6 fixtures.
    fn baseline_listing(reply: &Reply, scopes: &[&str], paid: bool) -> String {
        let mut bytes = std::str::from_utf8(&reply.bytes).unwrap().to_owned();
        if scopes.contains(&"query") {
            restore_ask(reply, paid, &mut bytes);
        }
        // With paid tools, ask offers its full form. It has the same new filter
        // and question length, and the collection limit rose from 16 to 64.
        if paid && scopes.contains(&"query") {
            undo_listing_change(&mut bytes, 1, r#""maxItems":64"#, r#""maxItems":16"#);
            undo_listing_change(&mut bytes, 1, r#","filter"]"#, "]");
            undo_listing_change(&mut bytes, 1, r#""query","filter","#, r#""query","#);
        }
        // Without paid tools, this fixture offers search and only receipt recovery for ask.
        // The question limit also raised search.query from 8,000 to 32,000 bytes.
        // Verify the new limit and filter before comparing every old byte.
        if scopes.contains(&"query") {
            let search = reply.body["result"]["tools"]
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == "search")
                .unwrap();
            assert_eq!(
                search["inputSchema"]["properties"]["filter"],
                json!({"type":"object"})
            );
            let query = &search["inputSchema"]["properties"]["query"];
            assert_eq!(query["maxLength"], 32_000);
            let (lengths, filters) = if paid { (3, 2) } else { (1, 1) };
            let current = r#""maxLength":32000"#;
            undo_listing_change(&mut bytes, lengths, current, r#""maxLength":8000"#);
            undo_listing_change(&mut bytes, filters, r#""filter":{"type":"object"},"#, "");
        }
        if !scopes.contains(&"evidence_read") {
            return bytes;
        }
        let evidence = reply.body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|tool| tool["name"] == "get_evidence")
            .expect("get_evidence in the research listing");
        let limit = &evidence["inputSchema"]["properties"]["rows"]["properties"]["limit"];
        assert_eq!(limit["maximum"], 10_000);
        undo_listing_change(&mut bytes, 1, r#""maximum":10000"#, r#""maximum":200"#);
        bytes
    }

    let free = crate::rest::router(mem_state(enabled()).await);
    let mut settings = enabled();
    settings.paid_tools = true;
    let paid_router = crate::rest::router(mem_state(settings).await);
    let advertised = format!(
        "\"name\":\"munarium-server\",\"version\":\"{}\"",
        env!("CARGO_PKG_VERSION")
    );
    // Keep the compatibility fixture valid when the Server version changes.
    let baseline = "\"name\":\"munarium-server\",\"version\":\"1.6.0\"";
    for (paid, scopes, modern_digest, legacy_digest) in [
        (
            false,
            &["mcp", "query"][..],
            "acfa429e3ef0ae1d1057f9d0b091f76624cbc6a725dda1b6e6f2a6630ad3c0ec",
            "71f9d3b92beab201836cf8f8ca1194fa843d4100bae258bf585277c6c3423f07",
        ),
        (
            false,
            &["mcp", "evidence_read"][..],
            "ab5fb0ae06a644a4485f506a4498ed0e8113b9a3f97c1af554b6553f44594cb1",
            "ecc316a054fec79055ee71d1b4f0c2bbe876ccd095e1765cfc854898acfa501e",
        ),
        (
            false,
            &["mcp", "query", "evidence_read"][..],
            "547accf5eab8809355beb9b3c082fceff83180e01c819af7c8a2485db83554dd",
            "0924115e692ff475c98e2651f3ea47039f7551b7c3edb547fab520e7af9f4305",
        ),
        // Recorded from the published 1.6.0 image with MUNARIUM_MCP_PAID_TOOLS=enabled.
        (
            true,
            &["mcp", "query"][..],
            "ccb705e4486023be395fdeee3536ea3f4329dc40d89b042e0e5a82b966fedcb0",
            "a9499861305b3a4ca1cdfa2c6c793fc273ab80bf3624b2d905d836cd4ff25adb",
        ),
        (
            true,
            &["mcp", "query", "evidence_read"][..],
            "9c47a0284a32a37c22e6d1c97cb4d385e8149b0e5523a6613c1d700dd6147ada",
            "2d7d1a4eef7c0e1e1ca363d604b668a5b21a36a6cf3e53b018c984f060c69731",
        ),
    ] {
        let router = if paid { &paid_router } else { &free };
        let bearer = token("tenant-m", "reader", 0, scopes, None);
        let modern = rpc(router, &bearer, "tools/list", json!({})).await;
        assert_eq!(modern.status, 200);
        let body = baseline_listing(&modern, scopes, paid);
        assert!(body.contains(&advertised));
        let body = body.replacen(&advertised, baseline, 1);
        assert_eq!(
            hex::encode(Sha256::digest(body)),
            modern_digest,
            "{scopes:?} {paid}"
        );

        let legacy = legacy(router, &bearer, "tools/list", json!({})).await;
        assert_eq!(legacy.status, 200);
        assert_eq!(
            hex::encode(Sha256::digest(baseline_listing(&legacy, scopes, paid))),
            legacy_digest,
            "{scopes:?} {paid}"
        );
    }
}

#[tokio::test]
async fn research_tool_sets_issue_validates_and_records_the_claim() {
    let state = AppState::new_with_mcp(
        broker_config(None, "tenant-issue", "sets-issue", 3600),
        enabled(),
    )
    .await
    .unwrap();
    let router = crate::rest::router(state);
    let sixteen: Vec<_> = (0..16).map(|i| format!("desk-{i}")).collect();
    let mut seventeen = sixteen.clone();
    seventeen.push("desk-16".into());
    let max_name = "a".repeat(32);
    let long_name = "a".repeat(33);
    let mut unmet = Vec::new();
    for (label, requested, expected) in [
        ("omitted", None, Some(None)),
        ("null", Some(Value::Null), Some(None)),
        ("empty", Some(json!([])), Some(None)),
        (
            "future set",
            Some(json!(["evidence"])),
            Some(Some(json!(["evidence"]))),
        ),
        (
            "length 32",
            Some(json!([max_name])),
            Some(Some(json!([max_name]))),
        ),
        ("sixteen", Some(json!(sixteen)), Some(Some(json!(sixteen)))),
        ("seventeen", Some(json!(seventeen)), None),
        (
            "duplicate",
            Some(json!(["support-desk", "support-desk"])),
            None,
        ),
        ("empty name", Some(json!([""])), None),
        ("length 33", Some(json!([long_name])), None),
        ("uppercase", Some(json!(["Support"])), None),
        ("initial digit", Some(json!(["1desk"])), None),
        ("initial hyphen", Some(json!(["-desk"])), None),
        ("double hyphen", Some(json!(["help--desk"])), None),
        ("final hyphen", Some(json!(["desk-"])), None),
        ("underscore", Some(json!(["help_desk"])), None),
        ("non-ASCII letter", Some(json!(["équipe"])), None),
        ("string", Some(json!("support-desk")), None),
    ] {
        let mut body = json!({
            "uid": "reader",
            "access_level": 0,
            "scopes": ["query"],
        });
        if let Some(sets) = requested {
            body["mcp_sets"] = sets;
        }
        let (status, response) = issue_raw(&router, MGMT, body.to_string()).await;
        if let Some(expected_claim) = expected {
            if status != 200 {
                unmet.push(format!("{label}: expected 200, got {status}"));
                continue;
            }
            let token = response["token"].as_str().unwrap();
            let claim = munarium_access::verify(SECRET, token).unwrap();
            let claim = serde_json::to_value(claim).unwrap();
            if claim.get("mcp_sets") != expected_claim.as_ref() {
                unmet.push(format!("{label}: unexpected verified mcp_sets"));
            }
        } else if status != 400
            || !response["type"]
                .as_str()
                .is_some_and(|slug| slug.ends_with("/invalid-input"))
        {
            unmet.push(format!("{label}: expected invalid-input, got {status}"));
        }
    }
    assert!(unmet.is_empty(), "{}", unmet.join("\n"));
}

#[tokio::test]
async fn research_tool_sets_grpc_issue_matches_rest() {
    use munarium_proto::mmp::v1 as pb;
    use munarium_proto::mmp::v1::admin_service_server::AdminService as _;

    let state = AppState::new_with_mcp(
        broker_config(None, "tenant-issue", "sets-grpc", 3600),
        enabled(),
    )
    .await
    .unwrap();
    let svc = crate::grpc_platform::AdminSvc {
        state: state.clone(),
    };
    let req_with = |mcp_sets: Vec<String>| {
        let mut req = tonic::Request::new(pb::IssueAccessTokenRequest {
            uid: "reader".into(),
            access_level: 0,
            compartments: vec![],
            scopes: vec!["query".into()],
            runbook_refs: vec![],
            ttl_secs: 60,
            mcp_sets,
        });
        req.metadata_mut()
            .insert("authorization", format!("Bearer {MGMT}").parse().unwrap());
        req
    };

    let empty_resp = svc
        .issue_access_token(req_with(vec![]))
        .await
        .unwrap()
        .into_inner();
    let empty_claims = munarium_access::verify(SECRET, &empty_resp.token).unwrap();
    assert_eq!(empty_claims.mcp_sets, None);

    let filled = vec!["evidence".to_string(), "support-desk".to_string()];
    let filled_resp = svc
        .issue_access_token(req_with(filled.clone()))
        .await
        .unwrap()
        .into_inner();
    let filled_claims = munarium_access::verify(SECRET, &filled_resp.token).unwrap();
    assert_eq!(filled_claims.mcp_sets, Some(filled));

    let seventeen: Vec<String> = (0..17).map(|i| format!("desk-{i}")).collect();
    for bad in [
        seventeen,
        vec!["support-desk".into(), "support-desk".into()],
        vec!["BadName".into()],
    ] {
        let err = svc.issue_access_token(req_with(bad)).await.unwrap_err();
        assert_eq!(err.code(), tonic::Code::InvalidArgument);
    }
}

fn lifetime(c: &munarium_access::AccessClaims) -> i64 {
    c.exp - c.iat
}

fn grpc_issue_request(
    credential: &str,
    ttl_secs: u64,
) -> tonic::Request<munarium_proto::mmp::v1::IssueAccessTokenRequest> {
    use munarium_proto::mmp::v1 as pb;
    let mut req = tonic::Request::new(pb::IssueAccessTokenRequest {
        uid: "grpc-reader".into(),
        access_level: 0,
        compartments: vec![],
        scopes: vec!["mcp".into(), "query".into()],
        runbook_refs: vec![],
        ttl_secs,
        mcp_sets: vec![],
    });
    req.metadata_mut().insert(
        "authorization",
        format!("Bearer {credential}").parse().unwrap(),
    );
    req
}

/// The typed gRPC issuer, called in process.
async fn issue_grpc(state: &Arc<AppState>, ttl_secs: u64) -> munarium_access::AccessClaims {
    use munarium_proto::mmp::v1::admin_service_server::AdminService as _;
    let svc = crate::grpc_platform::AdminSvc {
        state: state.clone(),
    };
    let resp = svc
        .issue_access_token(grpc_issue_request(MGMT, ttl_secs))
        .await
        .unwrap()
        .into_inner();
    let claims = munarium_access::verify(SECRET, &resp.token).unwrap();
    assert_eq!(resp.jti, claims.jti);
    assert_eq!(
        chrono::DateTime::parse_from_rfc3339(&resp.expires_at)
            .unwrap()
            .to_utc(),
        chrono::DateTime::from_timestamp(claims.exp, 0).unwrap(),
        "the reported expiry is the signed one"
    );
    claims
}

/// Preserve the grant and signed lifetime while moving its expiry relative to now.
fn aged(claims: &munarium_access::AccessClaims, seconds_past_expiry: i64) -> String {
    let mut c = claims.clone();
    c.exp = chrono::Utc::now().timestamp() - seconds_past_expiry;
    c.iat = c.exp - lifetime(claims);
    munarium_access::mint(SECRET, &c).unwrap()
}

/// A7-T1 (candidate): lifetime precedence on both issuers, the 1- and
/// 86,400-second bounds with native clamping, refusal of malformed input,
/// and that only the management plane can choose a lifetime.
#[tokio::test]
async fn a7_t1_issued_lifetime_precedence_bounds_and_malformed_input() {
    use munarium_proto::mmp::v1::admin_service_server::AdminService as _;

    // The built-in default (3,600) and a configured default (900).
    let builtin = AppState::new_with_mcp(
        broker_config(None, "tenant-a7", "a7-builtin", 3600),
        enabled(),
    )
    .await
    .unwrap();
    let configured = AppState::new_with_mcp(
        broker_config(None, "tenant-a7", "a7-configured", 900),
        enabled(),
    )
    .await
    .unwrap();
    let rb = crate::rest::router(builtin.clone());
    let rc = crate::rest::router(configured.clone());

    let (_, c) = issue_ok(&rb, "reader", None).await;
    assert_eq!(lifetime(&c), 3600, "built-in default");
    let (_, c) = issue_ok(&rc, "reader", None).await;
    assert_eq!(lifetime(&c), 900, "configured default");
    let (_, c) = issue_ok(&rc, "reader", Some(Value::Null)).await;
    assert_eq!(lifetime(&c), 900, "an explicit null is an omitted value");
    let (_, c) = issue_ok(&rc, "reader", Some(json!(120))).await;
    assert_eq!(lifetime(&c), 120, "a trusted per-request override wins");
    assert_eq!(
        (c.sub.as_str(), c.ten.as_str()),
        ("reader", "tenant-a7"),
        "subject and tenant come from the grant and the credential"
    );
    assert_eq!(c.scopes, ["mcp", "query", "evidence_read"]);

    // Bounds and native clamping on REST: explicit 0 is one second.
    for (ttl, expected) in [
        (json!(1), 1),
        (json!(86_400), 86_400),
        (json!(0), 1),
        (json!(86_401), 86_400),
        (json!(u64::MAX), 86_400),
    ] {
        let (_, c) = issue_ok(&rc, "reader", Some(ttl.clone())).await;
        assert_eq!(lifetime(&c), expected, "ttl_secs {ttl}");
    }
    // Malformed lifetimes are refused, never defaulted or clamped.
    for ttl in [
        json!(-1),
        json!(1.5),
        json!("60"),
        json!(true),
        json!([60]),
        json!(1e30),
    ] {
        let (status, body) = issue_raw(&rc, MGMT, grant("reader", Some(ttl.clone()))).await;
        assert_eq!(status, 400, "ttl_secs {ttl}");
        assert!(
            body.get("token").is_none(),
            "ttl_secs {ttl} yielded a token"
        );
    }
    let (status, body) = issue_raw(
        &rc,
        MGMT,
        r#"{"uid":"reader","access_level":0,"scopes":["mcp"],"ttl_secs":18446744073709551616}"#
            .into(),
    )
    .await;
    assert_eq!(status, 400, "beyond u64 is malformed, not clamped");
    assert!(body.get("token").is_none());
    // Only the management plane issues, so only it chooses a lifetime.
    let (status, body) = issue_raw(&rc, RW, grant("reader", Some(json!(60)))).await;
    assert_eq!(status, 403);
    assert!(body.get("token").is_none());
    let grpc = crate::grpc_platform::AdminSvc {
        state: configured.clone(),
    };
    let denied = grpc
        .issue_access_token(grpc_issue_request(RW, 60))
        .await
        .unwrap_err();
    assert_eq!(denied.code(), tonic::Code::PermissionDenied);

    // The typed gRPC issuer: zero is an omitted value there (the v1.4
    // behaviour), so it takes the configured default; the bounds clamp.
    assert_eq!(lifetime(&issue_grpc(&configured, 0).await), 900);
    assert_eq!(lifetime(&issue_grpc(&builtin, 0).await), 3600);
    assert_eq!(lifetime(&issue_grpc(&configured, 1).await), 1);
    assert_eq!(lifetime(&issue_grpc(&configured, 120).await), 120);
    assert_eq!(lifetime(&issue_grpc(&configured, 86_400).await), 86_400);
    assert_eq!(lifetime(&issue_grpc(&configured, 86_401).await), 86_400);

    for (configured_ttl, expected) in [(0, 1), (86_401, 86_400)] {
        let state = AppState::new_with_mcp(
            broker_config(None, "tenant-a7", "a7-clamped", configured_ttl),
            enabled(),
        )
        .await
        .unwrap();
        let router = crate::rest::router(state.clone());
        let (_, rest) = issue_ok(&router, "reader", None).await;
        let grpc = issue_grpc(&state, 0).await;
        assert_eq!(lifetime(&rest), expected, "REST default {configured_ttl}");
        assert_eq!(lifetime(&grpc), expected, "gRPC default {configured_ttl}");
    }
}

#[test]
fn the_token_lifetime_defaults_and_rejects_malformed_values() {
    const TTL: &str = "MUNARIUM_TOKEN_TTL_SECS";
    const EXPECTED: &str = "MUNARIUM_TEST_EXPECTED_TOKEN_TTL";
    if let Ok(expected) = std::env::var(EXPECTED) {
        let config = Config::from_env();
        if expected == "invalid" {
            let err = config.expect_err("invalid token lifetime");
            assert!(err.contains(TTL), "{err}");
        } else {
            assert_eq!(
                config.unwrap().token_ttl_secs,
                expected.parse::<u64>().unwrap()
            );
        }
        return;
    }

    // Run the public parser with a clean environment for each value. Other
    // tests in this binary read and write process-wide configuration variables.
    let exe = std::env::current_exe().unwrap();
    let (_, module) = module_path!().split_once("::").unwrap();
    let test = format!("{module}::the_token_lifetime_defaults_and_rejects_malformed_values");
    for (value, expected) in [
        (None, "3600"),
        // The configuration holds the value in use.
        (Some("0"), "1"),
        (Some("1"), "1"),
        (Some("900"), "900"),
        (Some("86400"), "86400"),
        (Some("86401"), "86400"),
        (Some("-1"), "invalid"),
        (Some("1.5"), "invalid"),
        (Some("60s"), "invalid"),
        (Some(""), "invalid"),
        (Some(" 60"), "invalid"),
        (Some("18446744073709551616"), "invalid"),
    ] {
        let mut child = std::process::Command::new(&exe);
        child
            .args(["--exact", &test, "--nocapture"])
            .env_clear()
            .env("MUNARIUM_AUTH_MODE", "disabled")
            .env(EXPECTED, expected);
        if let Some(value) = value {
            child.env(TTL, value);
        }
        let output = child.output().unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("running 1 test"),
            "{TTL}={value:?}: {stdout}{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

/// A7-T1 (candidate) across two Server instances over one PostgreSQL: an
/// `mcp` token keeps its signed expiry when the configured default changes;
/// past expiry plus the 30-second verification leeway it gets 401 and no
/// tool runs; the broker renews it and the client reconnects on the other
/// instance with the same subject, tenant and scopes and the new expiry; and
/// the reconnection replays neither an interrupted call nor a completed call
/// whose reply was lost.
#[tokio::test]
async fn a7_t1_renewal_and_reconnection_across_instances() {
    let Some(url) = database() else { return };
    // The shared fixture: collections, runbooks and a provider over the
    // database. The two instances under test are the broker-facing pair.
    let f = fixture(url.clone(), enabled()).await;
    let a = AppState::new_with_mcp(
        broker_config(Some(url.clone()), &f.tenant, "a7-a", 600),
        paid(),
    )
    .await
    .unwrap();
    apply_provider(&a, &f.tenant, &f.rec.endpoint).await;
    let ra = crate::rest::router(a.clone());
    let uid = "a7-user";

    // Issue at A's configured default.
    let (old, old_claims) = issue_ok(&ra, uid, None).await;
    assert_eq!(lifetime(&old_claims), 600);
    assert_eq!(old_claims.scopes, ["mcp", "query", "evidence_read"]);
    let opened = tool(
        &ra,
        &old,
        "ask",
        json!({"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    let session = session_of(&opened);

    // A completed call whose reply the client never saw.
    let completed = fresh_key();
    let lost_reply = tool(
        &ra,
        &old,
        "ask",
        json!({"operation_key": completed.clone(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    let lost_session = session_of(&lost_reply);
    // An interrupted call: its admission committed, the acknowledgment was
    // lost, and it never ran.
    let interrupted = fresh_key();
    a.mcp.faults.lose_ack.store(true, Ordering::SeqCst);
    let res = tool(
        &ra,
        &old,
        "ask",
        json!({"operation_key": interrupted.clone(), "runbook": "handbook", "query": "orchid", "complete": false}),
    )
    .await;
    a.mcp.faults.lose_ack.store(false, Ordering::SeqCst);
    assert_eq!(problem_slug(&res), "mcp-audit-unavailable", "{res}");
    assert_eq!(res["structuredContent"]["executed"], false);
    let sessions = f.sessions_of(uid).await;
    assert_eq!(sessions, 2);

    // The configured default changes: instance B starts with 120 seconds.
    let b = AppState::new_with_mcp(broker_config(Some(url), &f.tenant, "a7-b", 120), paid())
        .await
        .unwrap();
    apply_provider(&b, &f.tenant, &f.rec.endpoint).await;
    let rb = crate::rest::router(b.clone());
    // The old token's signed expiry is unchanged: B verifies it as issued,
    // and the issuance audit still records the original expiry.
    assert_eq!(rpc(&rb, &old, "tools/list", json!({})).await.status, 200);
    assert_eq!(munarium_access::verify(SECRET, &old).unwrap(), old_claims);
    let audited: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(
        "SELECT expires_at FROM access_tokens WHERE tenant_id = $1 AND jti = $2",
    )
    .bind(&f.tenant)
    .bind(&old_claims.jti)
    .fetch_one(b.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(audited.timestamp(), old_claims.exp);
    let (_, fresh) = issue_ok(&rb, "a7-probe", None).await;
    assert_eq!(
        lifetime(&fresh),
        120,
        "only new tokens take the new default"
    );

    // Inside the leeway the old token still works; past expiry plus the
    // leeway it is refused at entry on both instances and nothing runs.
    let within = aged(&old_claims, 5);
    assert_eq!(rpc(&rb, &within, "tools/list", json!({})).await.status, 200);
    let expired_old = aged(&old_claims, 31);
    let invocations = f.invocations().await;
    let dispatches_a = counter(&a, "munarium_mcp_dispatches_total", "");
    let dispatches_b = counter(&b, "munarium_mcp_dispatches_total", "");
    for router in [&ra, &rb] {
        for (method, params) in [
            ("tools/list", json!({})),
            (
                "tools/call",
                json!({"name": "ask", "arguments": {"operation_key": fresh_key(), "runbook": "handbook", "query": "orchid", "complete": false}}),
            ),
            (
                "tools/call",
                json!({"name": "get_session", "arguments": {"session_id": session}}),
            ),
        ] {
            let r = rpc(router, &expired_old, method, params).await;
            assert_eq!(r.status, 401, "{method}: {}", r.body);
            assert!(r.body["type"].as_str().unwrap().ends_with("/token-expired"));
        }
    }
    assert_eq!(f.invocations().await, invocations, "zero admitted calls");
    assert_eq!(
        counter(&a, "munarium_mcp_dispatches_total", ""),
        dispatches_a
    );
    assert_eq!(
        counter(&b, "munarium_mcp_dispatches_total", ""),
        dispatches_b
    );
    assert_eq!(f.sessions_of(uid).await, sessions, "zero tool executions");

    // Renew through the broker (now on the reconfigured instance) and
    // reconnect on B, the instance that did not serve the session.
    let (renewed, renewed_claims) = issue_ok(&rb, uid, None).await;
    assert_ne!(renewed_claims.jti, old_claims.jti);
    assert_eq!(
        (
            renewed_claims.sub.as_str(),
            renewed_claims.ten.as_str(),
            renewed_claims.lvl,
            &renewed_claims.cmp,
            &renewed_claims.scopes,
            &renewed_claims.rb,
        ),
        (
            old_claims.sub.as_str(),
            old_claims.ten.as_str(),
            old_claims.lvl,
            &old_claims.cmp,
            &old_claims.scopes,
            &old_claims.rb,
        ),
        "the same subject, tenant and authority"
    );
    assert_eq!(lifetime(&renewed_claims), 120);
    let (audit_uid, audit_scopes, audit_exp): (String, Vec<String>, chrono::DateTime<chrono::Utc>) =
        sqlx::query_as(
            "SELECT uid, scopes, expires_at FROM access_tokens WHERE tenant_id = $1 AND jti = $2",
        )
        .bind(&f.tenant)
        .bind(&renewed_claims.jti)
        .fetch_one(a.pg_pool().unwrap())
        .await
        .unwrap();
    assert_eq!(
        (audit_uid.as_str(), audit_scopes, audit_exp.timestamp()),
        (uid, renewed_claims.scopes.clone(), renewed_claims.exp),
        "the issuance is audited in the shared database"
    );

    let dispatches_b = counter(&b, "munarium_mcp_dispatches_total", "ask");
    let listed = rpc(&rb, &renewed, "tools/list", json!({})).await;
    assert_eq!(listed.status, 200);
    assert!(tool_names(&listed).contains(&"ask".to_string()));
    let read = tool(&rb, &renewed, "get_session", json!({"session_id": session})).await;
    assert_eq!(
        read["isError"], false,
        "the renewed subject owns the session: {read}"
    );
    // Reconnection replays nothing: the interrupted call reads as never
    // executed and the completed one as its receipt, and neither runs.
    let mut status = String::new();
    for _ in 0..50 {
        let rcpt = tool(
            &rb,
            &renewed,
            "ask",
            json!({"operation_key": interrupted.clone()}),
        )
        .await;
        status = rcpt["structuredContent"]["status"]
            .as_str()
            .unwrap_or_default()
            .to_string();
        if status == "not_executed" {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(status, "not_executed");
    let rcpt = tool(
        &rb,
        &renewed,
        "ask",
        json!({"operation_key": completed.clone()}),
    )
    .await;
    assert_eq!(rcpt["structuredContent"]["status"], "completed", "{rcpt}");
    assert_eq!(
        rcpt["structuredContent"]["outcome"]["session_id"],
        json!(lost_session)
    );
    let other_tenant = token(
        &format!("{}-other", f.tenant),
        uid,
        0,
        &["mcp", "query", "evidence_read"],
        None,
    );
    let hidden = tool(
        &rb,
        &other_tenant,
        "get_session",
        json!({"session_id": session}),
    )
    .await;
    assert_eq!(problem_slug(&hidden), "forbidden");
    let hidden = tool(
        &rb,
        &other_tenant,
        "ask",
        json!({"operation_key": completed}),
    )
    .await;
    assert_eq!(hidden["structuredContent"]["status"], "not_found");
    assert_eq!(f.sessions_of(uid).await, sessions, "nothing replayed");
    assert_eq!(
        counter(&b, "munarium_mcp_dispatches_total", "ask"),
        dispatches_b,
        "zero ask dispatches on reconnection"
    );
}

#[tokio::test]
async fn tool_sets_store_refuses_writes_in_file_mode_and_on_memory_store() {
    let mem = mem_state(McpSettings {
        tool_sets_enabled: true,
        ..enabled()
    })
    .await;
    assert!(crate::mcp_tool_sets::save_operator_set(
        &mem,
        "north-library",
        "support-desk",
        &["search".into()],
        true,
        "operator-1",
        None,
    )
    .await
    .is_err());

    let parsed = std::sync::Arc::new(
        crate::mcp_tool_sets::ToolSetsFile::parse(
            br#"{"version":1,"sets":[{"tenant":"north-library","name":"support-desk","enabled":true,"version":1,"tools":["search"]}]}"#,
        )
        .unwrap(),
    );
    let file_state = mem_state(McpSettings {
        tool_sets_enabled: true,
        tool_sets_file: Some(parsed),
        ..enabled()
    })
    .await;
    let err = crate::mcp_tool_sets::save_operator_set(
        &file_state,
        "north-library",
        "support-desk",
        &["search".into()],
        true,
        "operator-1",
        None,
    )
    .await
    .unwrap_err();
    assert!(matches!(err, munarium_core::KernelError::InvalidInput(_)));
    assert!(crate::mcp_tool_sets::set_builtin_enabled(
        &file_state,
        "north-library",
        "research",
        false,
        "operator-1",
        None,
    )
    .await
    .is_err());
}

async fn rpc_on(
    router: &axum::Router,
    path: &str,
    bearer: &str,
    method: &str,
    params: Value,
) -> Reply {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let mut headers: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
    headers.push(("mcp-protocol-version", MODERN));
    headers.push(("mcp-method", method));
    if method == "tools/call" {
        headers.push(("mcp-name", &name));
    }
    send_at(
        router,
        path,
        "POST",
        Some(bearer),
        &headers,
        serde_json::to_vec(&modern(method, params)).unwrap(),
    )
    .await
}

fn token_with_sets(tenant: &str, uid: &str, scopes: &[&str], sets: Option<&[&str]>) -> String {
    munarium_access::issue_with_mcp_sets(
        SECRET,
        uid,
        tenant,
        0,
        vec![],
        scopes.iter().map(|s| (*s).into()).collect(),
        None,
        sets.map(|list| list.iter().map(|s| (*s).into()).collect()),
        3600,
        format!("tok-{}", uuid::Uuid::new_v4().simple()),
    )
    .unwrap()
    .0
}

// PostgreSQL qualification needs lexical search and in-process HTTP only.
async fn tool_sets_pg_app(
    url: &str,
    tenant: &str,
    instance: &str,
    settings: McpSettings,
) -> (Arc<AppState>, axum::Router) {
    let state = AppState::new_with_mcp(config(Some(url.into()), tenant, instance), settings)
        .await
        .unwrap();
    state.fleet.set_environment(tenant);
    crate::replica_fleet::beat(&state).await.unwrap();
    let router = crate::rest::router(state.clone());
    (state, router)
}

#[tokio::test]
async fn tool_sets_pg_versioned_store_constraints_actions_and_tenant_isolation() {
    let Some(url) = database() else { return };
    let settings = McpSettings {
        tool_sets_enabled: true,
        ..enabled()
    };
    let tenant_a = format!("mcp-set-test-{}", uuid::Uuid::new_v4().simple());
    let (state, router) = tool_sets_pg_app(&url, &tenant_a, "mcp-sets", settings).await;
    let tenant_b = format!("mcp-iso-{}", uuid::Uuid::new_v4().simple());
    let pool = state.pg_pool().unwrap();

    // Point 4: saving, redefining, or retiring `research` (or unshipped built-ins) is refused.
    for reserved in ["research", "evidence", "munarium-future"] {
        assert!(crate::mcp_tool_sets::save_operator_set(
            &state,
            &tenant_a,
            reserved,
            &["search".into()],
            true,
            "op-a",
            Some("dec-1"),
        )
        .await
        .is_err());
        assert!(crate::mcp_tool_sets::retire_operator_set(
            &state,
            &tenant_a,
            reserved,
            "op-a",
            Some("dec-1"),
        )
        .await
        .is_err());
    }

    // Point 7: saving 0, 8, duplicate, or unknown tools is refused.
    assert!(crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant_a,
        "bad-zero",
        &[],
        true,
        "op-a",
        None
    )
    .await
    .is_err());
    assert!(crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant_a,
        "bad-dup",
        &["search".into(), "search".into()],
        true,
        "op-a",
        None
    )
    .await
    .is_err());
    assert!(crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant_a,
        "bad-unk",
        &["not_in_catalog".into()],
        true,
        "op-a",
        None
    )
    .await
    .is_err());

    // Point 8: two saves give versions 1 and 2, and version 1 still reads back unchanged.
    let v1 = crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant_a,
        "support-desk",
        &["search".into()],
        true,
        "op-a",
        Some("dec-create"),
    )
    .await
    .unwrap();
    assert_eq!(v1.current_version, 1);
    assert!(v1.enabled && !v1.retired);

    let v2 = crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant_a,
        "support-desk",
        &["get_evidence".into(), "search".into()],
        true,
        "op-a",
        Some("dec-update"),
    )
    .await
    .unwrap();
    assert_eq!(v2.current_version, 2);
    let same = crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant_a,
        "support-desk",
        &["get_evidence".into(), "search".into()],
        false,
        "op-repeat",
        None,
    )
    .await
    .unwrap();
    assert_eq!(same.current_version, 2);
    assert!(same.enabled);
    assert_eq!(same.updated_by, "op-a");
    let snap1 = crate::mcp_tool_sets::get_operator_version(pool, &tenant_a, "support-desk", 1)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap1.tools, vec!["search"]);
    let snap2 = crate::mcp_tool_sets::get_operator_version(pool, &tenant_a, "support-desk", 2)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(snap2.tools, vec!["get_evidence", "search"]);

    // Point 7: inserting 8 tools directly in the database is refused by the CHECK constraint.
    let eight = vec![
        "list",
        "search",
        "ask",
        "get_session",
        "close_session",
        "get_evidence",
        "extra_7",
        "extra_8",
    ];
    let db_err = sqlx::query(
        "INSERT INTO mcp_tool_set_versions (tenant_id, name, version, tools, created_by)
         VALUES ($1, 'support-desk', 99, $2, 'direct-sql')",
    )
    .bind(&tenant_a)
    .bind(&eight)
    .execute(pool)
    .await;
    assert!(db_err.is_err(), "database constraint must refuse 8 tools");

    // Enabling and disabling do not change version and record audited actions.
    let disabled = crate::mcp_tool_sets::set_operator_enabled(
        &state,
        &tenant_a,
        "support-desk",
        false,
        "op-a",
        Some("dec-disable"),
    )
    .await
    .unwrap();
    assert_eq!(disabled.current_version, 2);
    assert!(!disabled.enabled);

    let reenabled = crate::mcp_tool_sets::set_operator_enabled(
        &state,
        &tenant_a,
        "support-desk",
        true,
        "op-a",
        Some("dec-enable"),
    )
    .await
    .unwrap();
    assert_eq!(reenabled.current_version, 2);
    assert!(reenabled.enabled);

    // Point 4: disabling `research` closes `/mcp` while `/mcp/support-desk` still serves.
    crate::mcp_tool_sets::set_builtin_enabled(
        &state,
        &tenant_a,
        "research",
        false,
        "op-a",
        Some("dec-off-research"),
    )
    .await
    .unwrap();
    let tok_a = token_with_sets(
        &tenant_a,
        "reader-a",
        &["mcp", "query", "evidence_read"],
        Some(&["research", "support-desk"]),
    );
    let r_research = rpc_on(&router, "/mcp", &tok_a, "tools/list", json!({})).await;
    assert_eq!(r_research.status, 404);
    assert!(r_research.body["type"]
        .as_str()
        .unwrap()
        .ends_with("/mcp-set-unavailable"));
    let r_desk = rpc_on(
        &router,
        "/mcp/support-desk",
        &tok_a,
        "tools/list",
        json!({}),
    )
    .await;
    assert_eq!(r_desk.status, 200);
    assert_eq!(tool_names(&r_desk), ["search", "get_evidence"]);

    // Point 8: tenant isolation — tenant B still has `research` on and does not see tenant A's set.
    let tok_b_research = token_with_sets(&tenant_b, "reader-b", &["mcp", "query"], None);
    let b_res = rpc_on(&router, "/mcp", &tok_b_research, "tools/list", json!({})).await;
    assert_eq!(b_res.status, 200);
    let tok_b_desk = token_with_sets(
        &tenant_b,
        "reader-b",
        &["mcp", "query"],
        Some(&["support-desk"]),
    );
    let b_desk = rpc_on(
        &router,
        "/mcp/support-desk",
        &tok_b_desk,
        "tools/list",
        json!({}),
    )
    .await;
    assert_eq!(b_desk.status, 404);

    // Point 8: retiring is final, keeps version unchanged, and blocks reuse in tenant A only.
    let retired = crate::mcp_tool_sets::retire_operator_set(
        &state,
        &tenant_a,
        "support-desk",
        "op-a",
        Some("dec-retire"),
    )
    .await
    .unwrap();
    assert_eq!(retired.current_version, 2);
    assert!(retired.retired && !retired.enabled);
    assert!(crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant_a,
        "support-desk",
        &["list".into()],
        true,
        "op-a",
        None
    )
    .await
    .is_err());
    assert!(crate::mcp_tool_sets::set_operator_enabled(
        &state,
        &tenant_a,
        "support-desk",
        true,
        "op-a",
        None
    )
    .await
    .is_err());
    let retired_reply = rpc_on(
        &router,
        "/mcp/support-desk",
        &tok_a,
        "tools/list",
        json!({}),
    )
    .await;
    assert_eq!(retired_reply.status, 404);
    assert!(retired_reply.body["type"]
        .as_str()
        .unwrap()
        .ends_with("/mcp-set-unavailable"));
    // Tenant B can still create its own `support-desk`.
    let b_v1 = crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant_b,
        "support-desk",
        &["list".into()],
        true,
        "op-b",
        None,
    )
    .await
    .unwrap();
    assert_eq!(b_v1.current_version, 1);

    // Verify audited actions recorded in mcp_tool_set_actions.
    let actions: Vec<(String, i64, String)> = sqlx::query_as(
        "SELECT action, set_version, actor_uid
           FROM mcp_tool_set_actions
          WHERE tenant_id = $1 AND name = 'support-desk'
          ORDER BY recorded_at ASC, action_id ASC",
    )
    .bind(&tenant_a)
    .fetch_all(pool)
    .await
    .unwrap();
    let action_names: Vec<&str> = actions.iter().map(|a| a.0.as_str()).collect();
    assert_eq!(
        action_names,
        ["create", "update", "disable", "enable", "retire"]
    );
    assert_eq!(actions[0].1, 1);
    assert_eq!(actions[1].1, 2);
    assert_eq!(actions[2].1, 2);
    assert_eq!(actions[3].1, 2);
    assert_eq!(actions[4].1, 2);

    // Point 14: with both a file and saved DB sets, only the file's sets serve and DB writes refuse.
    let file_settings = McpSettings {
        tool_sets_enabled: true,
        tool_sets_file: Some(std::sync::Arc::new(
            crate::mcp_tool_sets::ToolSetsFile::parse(
                format!(
                    r#"{{"version":1,"sets":[{{"tenant":"{tenant_b}","name":"file-only","enabled":true,"version":4,"tools":["search"]}}]}}"#
                )
                .as_bytes(),
            )
            .unwrap(),
        )),
        ..enabled()
    };
    let (file_state, file_router) =
        tool_sets_pg_app(&url, &tenant_a, "mcp-file", file_settings).await;
    let observed = crate::scale_diagnostics::op_scale_report(&file_state, &tenant_a).await;
    assert_eq!(
        observed.replica_membership.mcp_tool_sets_file_mismatch,
        Some(true)
    );
    assert!(observed
        .replica_membership
        .replicas
        .iter()
        .any(|r| r.instance_id == "mcp-file" && r.mcp_tool_sets_file_sha256.is_some()));
    assert!(crate::mcp_tool_sets::save_operator_set(
        &file_state,
        &tenant_b,
        "another-set",
        &["list".into()],
        true,
        "op-b",
        None
    )
    .await
    .is_err());
    let tok_b_both = token_with_sets(
        &tenant_b,
        "reader-b",
        &["mcp", "query"],
        Some(&["support-desk", "file-only"]),
    );
    let db_set_under_file = rpc_on(
        &file_router,
        "/mcp/support-desk",
        &tok_b_both,
        "tools/list",
        json!({}),
    )
    .await;
    assert_eq!(db_set_under_file.status, 404);
    let file_set = rpc_on(
        &file_router,
        "/mcp/file-only",
        &tok_b_both,
        "tools/list",
        json!({}),
    )
    .await;
    assert_eq!(file_set.status, 200);
    assert_eq!(tool_names(&file_set), ["search"]);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn mcp_audit_before_delivery_and_refusal_before_invocation() {
    let url = required_database();
    let tenant = format!("mcp-audit-{}", uuid::Uuid::new_v4().simple());
    let (state, router) = tool_sets_pg_app(&url, &tenant, "mcp-audit", enabled()).await;
    let token = token_with_sets(&tenant, "reader-1", &["mcp", "query"], None);
    let call = || {
        rpc_on(
            &router,
            "/mcp",
            &token,
            "tools/call",
            json!({"name":"list","arguments":{"kind":"collections"}}),
        )
    };
    let reply = call().await;
    assert_eq!(reply.body["result"]["isError"], false);
    let db = state.pg_pool().unwrap();
    let n: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM interactions i JOIN mcp_invocations m
        ON i.tenant_id=m.tenant_id AND i.request->>'invocation_id'=m.invocation_id
        WHERE i.tenant_id=$1 AND i.plane='mcp' AND i.uid='reader-1' AND i.status=200",
    )
    .bind(&tenant)
    .fetch_one(db)
    .await
    .unwrap();
    assert_eq!(n, 1);
    let budget = &state.audit_memory;
    let _busy = budget
        .reserve_exact(
            (budget.limit - budget.current.load(std::sync::atomic::Ordering::Relaxed)) as usize,
        )
        .unwrap();
    let refused = call().await;
    assert_eq!(refused.body["result"]["isError"], true);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_invocations WHERE tenant_id=$1")
        .bind(&tenant)
        .fetch_one(db)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn tool_sets_pg_admission_audit_in_flight_pin_and_cross_set_recovery() {
    let Some(url) = database() else { return };
    let settings = McpSettings {
        tool_sets_enabled: true,
        ..enabled()
    };
    let tenant = format!("mcp-invocations-test-{}", uuid::Uuid::new_v4().simple());
    let (state, router) = tool_sets_pg_app(&url, &tenant, "mcp-audit", settings).await;
    indexed(
        &state,
        &tenant,
        "alpha",
        0,
        b"Fictional orchid archive evidence from alpha.",
    )
    .await;
    let pool = state.pg_pool().unwrap();

    // Default-off upgrade replica still records ('research', 1, 'builtin') on `/mcp`.
    let (off_state, off_router) = tool_sets_pg_app(&url, &tenant, "mcp-off", enabled()).await;
    let tok_default = token_with_sets(&tenant, "reader-1", &["mcp", "query"], None);
    let r_off = rpc_on(
        &off_router,
        "/mcp",
        &tok_default,
        "tools/call",
        json!({"name": "list", "arguments": {"kind": "collections"}}),
    )
    .await;
    assert_eq!(r_off.status, 200);
    let off_row: (Option<String>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT tool_set, tool_set_version, tool_set_source
           FROM mcp_invocations
          WHERE tenant_id = $1 AND instance_id = $2
          ORDER BY admitted_at DESC LIMIT 1",
    )
    .bind(&tenant)
    .bind(&off_state.config.instance_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        off_row,
        (Some("research".into()), Some(1), Some("builtin".into()))
    );

    // Create operator set v1 with `search`, then run keyed `search` through `/mcp/support-desk`.
    crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant,
        "support-desk",
        &["search".into()],
        true,
        "op-a",
        None,
    )
    .await
    .unwrap();

    // Point 8: resolve v1 once for an in-flight call, save v2 before execution, verify row keeps v1.
    let pinned = crate::mcp_tool_sets::resolve_for_request(&state, &tenant, "support-desk", true)
        .await
        .unwrap();
    assert_eq!(pinned.version, 1);
    crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant,
        "support-desk",
        &["search".into(), "list".into()],
        true,
        "op-a",
        None,
    )
    .await
    .unwrap();
    let svc = std::sync::Arc::new(crate::mcp::McpService {
        inner: crate::rest::router_without_mcp(state.clone()),
        state: state.clone(),
    });
    let key_pin = fresh_key();
    let tok_both = token_with_sets(
        &tenant,
        "reader-1",
        &["mcp", "query"],
        Some(&["support-desk", "research"]),
    );
    let access: munarium_access::AccessCtx =
        munarium_access::verify(SECRET, &tok_both).unwrap().into();
    let caller = crate::mcp::Caller {
        access,
        bearer: tok_both.clone(),
    };
    let pin_res = crate::mcp_tools::call(
        &svc,
        &caller,
        &pinned,
        crate::mcp::Revision::Modern,
        &json!(1),
        "req-pin-v1",
        &json!({
            "name": "search",
            "arguments": {
                "operation_key": key_pin,
                "query": "orchid",
                "collection": "alpha"
            }
        }),
    )
    .await
    .unwrap();
    assert_ne!(pin_res["isError"], json!(true), "{pin_res}");
    let pin_row: (Option<String>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT tool_set, tool_set_version, tool_set_source
           FROM mcp_invocations
          WHERE tenant_id = $1 AND request_id = 'req-pin-v1'",
    )
    .bind(&tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        pin_row,
        (Some("support-desk".into()), Some(1), Some("console".into()))
    );

    // Point 11: keyed `search` through `/mcp/support-desk` (now v2), then recover and repeat through `/mcp`.
    let shared_key = fresh_key();
    let exec_reply = rpc_on(
        &router,
        "/mcp/support-desk",
        &tok_both,
        "tools/call",
        json!({
            "name": "search",
            "arguments": {
                "operation_key": shared_key,
                "query": "orchid",
                "collection": "alpha"
            }
        }),
    )
    .await;
    assert_eq!(exec_reply.status, 200);
    assert_ne!(exec_reply.body["result"]["isError"], json!(true));

    let recover_reply = rpc_on(
        &router,
        "/mcp",
        &tok_both,
        "tools/call",
        json!({
            "name": "search",
            "arguments": { "operation_key": shared_key }
        }),
    )
    .await;
    assert_eq!(recover_reply.status, 200);
    assert_eq!(
        recover_reply.body["result"]["structuredContent"]["kind"],
        "operation_receipt"
    );
    assert_eq!(
        recover_reply.body["result"]["structuredContent"]["status"],
        "completed"
    );

    let repeat_reply = rpc_on(
        &router,
        "/mcp",
        &tok_both,
        "tools/call",
        json!({
            "name": "search",
            "arguments": {
                "operation_key": shared_key,
                "query": "orchid",
                "collection": "alpha"
            }
        }),
    )
    .await;
    assert_eq!(repeat_reply.status, 200);
    assert_eq!(
        repeat_reply.body["result"]["structuredContent"]["kind"],
        "operation_receipt"
    );
    assert_eq!(
        repeat_reply.body["result"]["structuredContent"]["status"],
        "completed"
    );

    let op_id: String = sqlx::query_scalar(
        "SELECT invocation_id FROM mcp_operations
          WHERE tenant_id = $1 AND uid = 'reader-1' AND tool = 'search' AND key_id = $2",
    )
    .bind(&tenant)
    .bind(shared_key["id"].as_str().unwrap())
    .fetch_one(pool)
    .await
    .unwrap();

    type LinkedAdmission = (
        String,
        Option<String>,
        Option<i64>,
        Option<String>,
        Option<String>,
    );
    let linked: Vec<LinkedAdmission> = sqlx::query_as(
        "SELECT form, tool_set, tool_set_version, tool_set_source, original_invocation_id
               FROM mcp_invocations
              WHERE tenant_id = $1
                AND (invocation_id = $2 OR original_invocation_id = $2)
              ORDER BY admitted_at ASC, invocation_id ASC",
    )
    .bind(&tenant)
    .bind(&op_id)
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(linked.len(), 3);
    assert_eq!(
        linked[0],
        (
            "execute".into(),
            Some("support-desk".into()),
            Some(2),
            Some("console".into()),
            None
        )
    );
    assert_eq!(
        linked[1],
        (
            "recover".into(),
            Some("research".into()),
            Some(1),
            Some("builtin".into()),
            Some(op_id.clone())
        )
    );
    assert_eq!(
        linked[2],
        (
            "execute".into(),
            Some("research".into()),
            Some(1),
            Some("builtin".into()),
            Some(op_id)
        )
    );
}

#[tokio::test]
async fn tool_sets_pg_token_issuance_audit_and_rest_grpc_listing_parity() {
    use munarium_proto::mmp::v1 as pb;
    use munarium_proto::mmp::v1::admin_service_server::AdminService as _;

    let Some(url) = database() else { return };
    let tenant = format!("tok-sets-{}", uuid::Uuid::new_v4().simple());
    let state = AppState::new_with_mcp(
        broker_config(Some(url), &tenant, "tok-sets", 3600),
        enabled(),
    )
    .await
    .unwrap();
    let router = crate::rest::router(state.clone());
    let svc = crate::grpc_platform::AdminSvc {
        state: state.clone(),
    };

    // Issue via REST: omitted and filled.
    let (st_omitted, resp_omitted) = issue_raw(
        &router,
        MGMT,
        json!({"uid": "alice", "access_level": 0, "scopes": ["mcp", "query"]}).to_string(),
    )
    .await;
    assert_eq!(st_omitted, 200);
    let jti_rest_omitted = resp_omitted["jti"].as_str().unwrap().to_string();

    let (st_filled, resp_filled) = issue_raw(
        &router,
        MGMT,
        json!({
            "uid": "alice",
            "access_level": 0,
            "scopes": ["mcp", "query"],
            "mcp_sets": ["support-desk", "evidence"]
        })
        .to_string(),
    )
    .await;
    assert_eq!(st_filled, 200);
    let jti_rest_filled = resp_filled["jti"].as_str().unwrap().to_string();

    // Issue via gRPC: empty and filled.
    let mut g_empty = tonic::Request::new(pb::IssueAccessTokenRequest {
        uid: "alice".into(),
        access_level: 0,
        compartments: vec![],
        scopes: vec!["mcp".into(), "query".into()],
        runbook_refs: vec![],
        ttl_secs: 60,
        mcp_sets: vec![],
    });
    g_empty
        .metadata_mut()
        .insert("authorization", format!("Bearer {MGMT}").parse().unwrap());
    let jti_grpc_empty = svc
        .issue_access_token(g_empty)
        .await
        .unwrap()
        .into_inner()
        .jti;

    let mut g_filled = tonic::Request::new(pb::IssueAccessTokenRequest {
        uid: "alice".into(),
        access_level: 0,
        compartments: vec![],
        scopes: vec!["mcp".into(), "query".into()],
        runbook_refs: vec![],
        ttl_secs: 60,
        mcp_sets: vec!["support-desk".into(), "evidence".into()],
    });
    g_filled
        .metadata_mut()
        .insert("authorization", format!("Bearer {MGMT}").parse().unwrap());
    let jti_grpc_filled = svc
        .issue_access_token(g_filled)
        .await
        .unwrap()
        .into_inner()
        .jti;

    // REST listing and single-token read.
    let rest_list = crate::reports_api::op_list_tokens(&state, &tenant, Some("alice"), false)
        .await
        .unwrap()
        .tokens;
    let find_rest = |jti: &str| rest_list.iter().find(|t| t.jti == jti).unwrap().clone();
    assert_eq!(find_rest(&jti_rest_omitted).mcp_sets, None);
    assert_eq!(find_rest(&jti_grpc_empty).mcp_sets, None);
    assert_eq!(
        find_rest(&jti_rest_filled).mcp_sets,
        Some(vec!["support-desk".into(), "evidence".into()])
    );
    assert_eq!(
        find_rest(&jti_grpc_filled).mcp_sets,
        Some(vec!["support-desk".into(), "evidence".into()])
    );
    assert_eq!(
        crate::reports_api::op_get_token(&state, &tenant, &jti_rest_filled)
            .await
            .unwrap()
            .mcp_sets,
        Some(vec!["support-desk".into(), "evidence".into()])
    );
    let page = crate::reports_api::op_tokens_page(&state, &tenant, Some("alice"), false, None, 10)
        .await
        .unwrap();
    assert_eq!(
        page.rows
            .iter()
            .find(|t| t.jti == jti_grpc_filled)
            .unwrap()
            .mcp_sets,
        Some(vec!["support-desk".into(), "evidence".into()])
    );

    // gRPC listing parity.
    let mut g_list = tonic::Request::new(pb::ListAccessTokensRequest {
        uid: "alice".into(),
        active: false,
    });
    g_list
        .metadata_mut()
        .insert("authorization", format!("Bearer {MGMT}").parse().unwrap());
    let grpc_tokens = svc
        .list_access_tokens(g_list)
        .await
        .unwrap()
        .into_inner()
        .tokens;
    let find_grpc = |jti: &str| grpc_tokens.iter().find(|t| t.jti == jti).unwrap().clone();
    assert!(find_grpc(&jti_rest_omitted).mcp_sets.is_empty());
    assert!(find_grpc(&jti_grpc_empty).mcp_sets.is_empty());
    assert_eq!(
        find_grpc(&jti_rest_filled).mcp_sets,
        vec!["support-desk", "evidence"]
    );
    assert_eq!(
        find_grpc(&jti_grpc_filled).mcp_sets,
        vec!["support-desk", "evidence"]
    );
}

#[tokio::test]
async fn tool_sets_pg_upgrade_preserves_pre_0104_null_rows() {
    let Some(url) = database() else { return };
    let pool = sqlx::PgPool::connect(&url).await.unwrap();
    let schema = format!("pre_0104_{}", uuid::Uuid::new_v4().simple());
    let mut conn = pool.acquire().await.unwrap();

    sqlx::query(&format!("CREATE SCHEMA {schema}"))
        .execute(&mut *conn)
        .await
        .unwrap();
    sqlx::query(&format!("SET search_path TO {schema}"))
        .execute(&mut *conn)
        .await
        .unwrap();

    // Apply pre-0104 table definitions touched by 0104_mcp_tool_sets.sql.
    for ddl in [
        include_str!("../../munarium-store-pg/migrations/0010_identity_interactions.sql"),
        include_str!("../../munarium-store-pg/migrations/0050_console_sessions.sql"),
        include_str!("../../munarium-store-pg/migrations/0070_mcp_endpoint.sql"),
        include_str!(
            "../../munarium-store-pg/migrations/0087_replica_heartbeats_console_fleet.sql"
        ),
        include_str!("../../munarium-store-pg/migrations/0088_mcp_generation_policy_digest.sql"),
    ] {
        sqlx::raw_sql(ddl).execute(&mut *conn).await.unwrap();
    }

    // Seed fictional pre-upgrade rows before 0104 runs.
    sqlx::query(
        "INSERT INTO access_tokens
            (tenant_id, jti, uid, access_level, compartments, scopes, runbook_refs, issued_by, expires_at)
         VALUES ('north-library', 'tok-pre-0104', 'reader-old', 1, '{}', ARRAY['mcp','query'], NULL, 'op-old', now() + interval '1 hour')",
    )
    .execute(&mut *conn)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO mcp_invocations
            (invocation_id, tenant_id, uid, token_jti, request_id, tool, protocol_version, form, instance_id)
         VALUES ('mci-pre-0104', 'north-library', 'reader-old', 'tok-pre-0104', 'req-old', 'list', '2026-07-28', 'read', 'inst-old')",
    )
    .execute(&mut *conn)
    .await
    .unwrap();

    // Apply candidate migration 0104 on top of existing pre-upgrade rows.
    sqlx::raw_sql(include_str!(
        "../../munarium-store-pg/migrations/0104_mcp_tool_sets.sql"
    ))
    .execute(&mut *conn)
    .await
    .unwrap();

    // Verify existing pre-0104 rows remain readable with NULL in every new column.
    let old_token_sets: Option<Vec<String>> = sqlx::query_scalar(
        "SELECT mcp_sets FROM access_tokens WHERE tenant_id = 'north-library' AND jti = 'tok-pre-0104'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(old_token_sets, None);

    let old_inv: (Option<String>, Option<i64>, Option<String>) = sqlx::query_as(
        "SELECT tool_set, tool_set_version, tool_set_source
           FROM mcp_invocations
          WHERE invocation_id = 'mci-pre-0104'",
    )
    .fetch_one(&mut *conn)
    .await
    .unwrap();
    assert_eq!(old_inv, (None, None, None));

    sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
        .execute(&mut *conn)
        .await
        .unwrap();
}

#[tokio::test]
async fn tool_sets_pg_unreadable_store_refuses_before_body_validation() {
    let Some(url) = database() else { return };
    let tenant = format!("mcp-store-read-{}", uuid::Uuid::new_v4().simple());
    let mut config = config(Some(url), &tenant, "mcp-store-read");
    // Isolate the set lookup from the independent database revocation check.
    config.token_revocation_check = false;
    let with_sets = AppState::new_with_mcp(
        config.clone(),
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
    )
    .await
    .unwrap();
    let without_sets = AppState::new_with_mcp(config, enabled()).await.unwrap();
    let on = crate::rest::router(with_sets.clone());
    let off = crate::rest::router(without_sets.clone());
    with_sets.pg_pool().unwrap().close().await;
    without_sets.pg_pool().unwrap().close().await;

    let implicit = token_with_sets(&tenant, "reader", &["mcp", "query"], None);
    let explicit = token_with_sets(
        &tenant,
        "reader",
        &["mcp", "query"],
        Some(&["support-desk"]),
    );
    for (bearer, status, slug) in [
        (implicit.as_str(), 403, "mcp-set-not-granted"),
        (explicit.as_str(), 500, "storage-error"),
    ] {
        let result = send_at(
            &on,
            "/mcp/support-desk",
            "POST",
            Some(bearer),
            &[],
            b"not JSON".to_vec(),
        )
        .await;
        assert_eq!(result.status, status);
        assert_eq!(
            result.body["type"]
                .as_str()
                .and_then(|value| value.rsplit('/').next()),
            Some(slug)
        );
    }
    let research = rpc(&off, &implicit, "tools/list", json!({})).await;
    assert_eq!(research.status, 200);
    assert!(tool_names(&research).iter().any(|name| name == "search"));
}

#[tokio::test]
async fn tool_sets_pg_removed_tool_matches_unknown_tool_and_writes_no_admission() {
    let Some(url) = database() else { return };
    let tenant = format!("mcp-removed-tool-{}", uuid::Uuid::new_v4().simple());
    let settings = McpSettings {
        tool_sets_enabled: true,
        ..enabled()
    };
    let (state, router) = tool_sets_pg_app(&url, &tenant, "mcp-removed", settings).await;
    crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant,
        "support-desk",
        &["list".into(), "search".into()],
        true,
        "operator",
        None,
    )
    .await
    .unwrap();
    let bearer = token_with_sets(
        &tenant,
        "reader",
        &["mcp", "query"],
        Some(&["support-desk"]),
    );
    let available = rpc_on(
        &router,
        "/mcp/support-desk",
        &bearer,
        "tools/list",
        json!({}),
    )
    .await;
    assert_eq!(tool_names(&available), ["list", "search"]);

    crate::mcp_tool_sets::save_operator_set(
        &state,
        &tenant,
        "support-desk",
        &["list".into()],
        true,
        "operator",
        None,
    )
    .await
    .unwrap();
    let mut errors = Vec::new();
    for name in ["search", "unlisted-tool"] {
        let reply = rpc_on(
            &router,
            "/mcp/support-desk",
            &bearer,
            "tools/call",
            json!({"name": name, "arguments": 123}),
        )
        .await;
        assert_eq!(reply.status, 400);
        assert_eq!(reply.body["error"]["code"], -32602);
        assert_eq!(
            reply.body["error"]["message"],
            format!("Unknown tool: {name}")
        );
        let mut body = reply.body;
        body["error"]["message"] = Value::Null;
        errors.push(body);
    }
    assert_eq!(errors[0], errors[1]);
    let admissions: i64 =
        sqlx::query_scalar("SELECT count(*) FROM mcp_invocations WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(state.pg_pool().unwrap())
            .await
            .unwrap();
    assert_eq!(admissions, 0);
}

#[tokio::test]
async fn completed_mcp_write_is_delivered_and_recorded() {
    let Some(url) = database() else { return };
    let f = fixture(
        url,
        McpSettings {
            result_max_bytes: 12 * 1024 * 1024,
            ..enabled()
        },
    )
    .await;
    let uid = "mcp-completed-write";
    let tok = f.reader(uid);
    let session = native_session(&f, &tok, uid, "handbook").await;
    let returned = session.clone();
    let count = Arc::new(AtomicUsize::new(0));
    let writes = count.clone();
    let (pool, busy) = (f.a.memory.clone(), Arc::new(std::sync::Mutex::new(None)));
    let filled = busy.clone();
    let size = crate::body_budget::SMALL + 1;
    // Use the actual tool ledger and REST capture, with a counted writer
    // that returns a large result without needing an external provider.
    let write = move || async move {
        writes.fetch_add(1, Ordering::Relaxed);
        // The pool is full when the write has taken effect.
        *filled.lock().unwrap() = Some(pool.reply(pool.limit as usize));
        axum::Json(json!({"session_id":returned, "result":"x".repeat(size)}))
    };
    let inner = axum::Router::new()
        .route(
            "/v1/sessions/{id}/close",
            axum::routing::post(write.clone()),
        )
        .route("/v1/sources", axum::routing::put(write))
        .layer(axum::middleware::from_fn_with_state(
            f.a.clone(),
            crate::middleware::capture,
        ));
    let service = Arc::new(McpService {
        state: f.a.clone(),
        inner: inner.clone(),
    });
    let router = axum::Router::new().route(
        "/mcp",
        axum::routing::post(move |req: axum::extract::Request| {
            handle(service.clone(), TargetRoute::DefaultResearch, req)
        }),
    );
    let call = json!({"name":"close_session",
        "arguments":{"session_id":session,"operation_key":fresh_key()}});
    // A pool without room for the largest result refuses before the tool runs.
    let full = f.a.memory.reserve(f.a.memory.limit as usize).unwrap();
    let refused = rpc(&router, &tok, "tools/call", call.clone()).await;
    assert_eq!(refused.status, 503);
    assert_eq!(count.load(Ordering::Relaxed), 0);
    drop(full);
    let reply = rpc(&router, &tok, "tools/call", call).await;
    assert_eq!(reply.status, 200);
    assert_eq!(count.load(Ordering::Relaxed), 1);
    assert_eq!(
        reply.body["result"]["structuredContent"]["result"]
            .as_str()
            .map(str::len),
        Some(size),
        "{}",
        problem_slug(&reply.body["result"])
    );
    assert!(f.a.memory.current.load(Ordering::Relaxed) > f.a.memory.limit);
    let req = axum::http::Request::put("/v1/sources")
        .header("authorization", format!("Bearer {RW}"))
        .body(Body::from(vec![0u8; size]))
        .unwrap();
    let refused = inner.oneshot(req).await.unwrap();
    assert_eq!(refused.status(), 503);
    assert!(
        String::from_utf8_lossy(&to_bytes(refused.into_body(), 4096).await.unwrap())
            .contains("overloaded")
    );
    assert_eq!(count.load(Ordering::Relaxed), 1);
    // The audit record is complete before the caller has the reply.
    let records: Vec<(String, Option<i32>)> = sqlx::query_as(
        "SELECT method, status FROM interactions
          WHERE tenant_id = $1 AND uid = $2 AND plane = 'mcp'",
    )
    .bind(&f.tenant)
    .bind(uid)
    .fetch_all(f.a.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(
        records,
        [("tools/call close_session".to_owned(), Some(200))]
    );
    drop(reply);
    assert_eq!(f.a.memory.current.load(Ordering::Relaxed), f.a.memory.limit);
    busy.lock().unwrap().take();
    assert_eq!(f.a.memory.current.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn audit_set_memory_requires_its_own_scope_and_durable_admission() {
    let tenant = "audit-memory";
    let state = AppState::new_with_mcp(
        config(None, tenant, "audit-mem"),
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
    )
    .await
    .unwrap();
    let router = crate::rest::router(state.clone());
    let query = token_with_sets(tenant, "reader", &["mcp", "query"], Some(&["audit"]));
    let path = "/v1/audit/sessions/s1/turns/1";
    let get = |token: &str| {
        let t = token.to_owned();
        let router = router.clone();
        async move {
            send_at(&router, path, "GET", Some(&t), &[], vec![])
                .await
                .status
        }
    };
    assert_eq!(get(&query).await, 403);
    assert_eq!(get(RW).await, 403);
    let list = rpc_on(&router, "/mcp/audit", &query, "tools/list", json!({})).await;
    assert_eq!(list.status, 200);
    assert!(tool_names(&list).is_empty());
    let auditor = token_with_sets(tenant, "auditor", &["mcp", "audit_read"], Some(&["audit"]));
    let names = tool_names(&rpc_on(&router, "/mcp/audit", &auditor, "tools/list", json!({})).await);
    assert_eq!(
        names,
        [
            "audit_search",
            "usage_report",
            "mcp_activity",
            "list_tokens",
            "trace_answer"
        ]
    );
    let both = token_with_sets(
        tenant,
        "auditor",
        &["mcp", "audit_read", "evidence_read"],
        Some(&["audit", "research"]),
    );
    let six = rpc_on(&router, "/mcp/audit", &both, "tools/list", json!({})).await;
    assert_eq!(tool_names(&six), crate::mcp_tool_sets::AUDIT_TOOLS);
    let research = rpc_on(&router, "/mcp", &both, "tools/list", json!({})).await;
    assert_eq!(
        six.body["result"]["tools"][5],
        research.body["result"]["tools"][0]
    );
    let no_grant = token(tenant, "auditor", 0, &["mcp", "audit_read"], None);
    assert_eq!(
        rpc_on(&router, "/mcp/audit", &no_grant, "tools/list", json!({}))
            .await
            .status,
        403
    );
    assert!(
        tool_names(&rpc_on(&router, "/mcp", &no_grant, "tools/list", json!({})).await).is_empty()
    );
    assert_eq!(get(&auditor).await, 503);
    assert_eq!(
        grpc_audit(&state, &auditor).await.unwrap_err().code(),
        tonic::Code::Unavailable
    );
    for (name, args) in [
        ("audit_search", json!({"bodies":true})),
        ("list_tokens", json!({"limit":101})),
        ("mcp_activity", json!({"cursor":1})),
        (
            "usage_report",
            json!({"report":"budgets","from":"2026-01-01T00:00:00Z"}),
        ),
        ("trace_answer", json!({"session_id":"s1","ordinal":0})),
    ] {
        let r = rpc_on(
            &router,
            "/mcp/audit",
            &auditor,
            "tools/call",
            json!({"name":name,"arguments":args}),
        )
        .await;
        assert_eq!(r.body["result"]["isError"], true);
        assert_ne!(problem_slug(&r.body["result"]), "mcp-audit-unavailable");
    }
    let dispatches = counter(&state, "munarium_mcp_dispatches_total", "");
    for (caller, name) in [
        (&auditor, "list_tokens"),
        (&auditor, "get_evidence"),
        (&query, "list_tokens"),
    ] {
        let reply = rpc_on(
            &router,
            "/mcp/audit",
            caller,
            "tools/call",
            json!({"name":name,"arguments":{}}),
        )
        .await;
        let result = &reply.body["result"];
        assert_eq!(result["isError"], true);
        if caller == &auditor && name == "list_tokens" {
            assert_eq!(problem_slug(result), "mcp-audit-unavailable");
            assert_eq!(result["structuredContent"]["executed"], false);
        } else {
            assert_eq!(problem_slug(result), "scope-missing");
        }
    }
    assert_eq!(
        counter(&state, "munarium_mcp_dispatches_total", ""),
        dispatches
    );
}

#[tokio::test]
async fn audit_set_management_issue_is_named_and_expires() {
    use munarium_proto::mmp::v1::admin_service_server::AdminService as _;
    let state =
        AppState::new_with_mcp(broker_config(None, "audit-issue", "issue", 3600), enabled())
            .await
            .unwrap();
    let router = crate::rest::router(state.clone());
    let body =
        json!({"uid":"alice","scopes":["audit_read"],"access_level":1,"ttl_secs":90}).to_string();
    assert_eq!(issue_raw(&router, RW, body.clone()).await.0, 403);
    let (status, v) = issue_raw(&router, MGMT, body.clone()).await;
    assert_eq!(status, 200);
    let token = v["token"].as_str().unwrap();
    assert_ne!(issue_raw(&router, token, body).await.0, 200);
    let svc = crate::grpc_platform::AdminSvc { state };
    let mut req = grpc_issue_request(MGMT, 90);
    req.get_mut().scopes = vec!["audit_read".into()];
    let grpc = svc.issue_access_token(req).await.unwrap().into_inner();
    for raw in [token, &grpc.token] {
        let claims = munarium_access::verify(SECRET, raw).unwrap();
        assert_eq!(claims.scopes, ["audit_read"]);
        assert_eq!(claims.exp - claims.iat, 90);
    }
}

async fn grpc_audit(state: &Arc<AppState>, token: &str) -> Result<Value, tonic::Status> {
    use munarium_proto::mmp::v1::{
        server_api_service_server::ServerApiService as _, ServerApiRequest,
    };
    let mut req = tonic::Request::new(ServerApiRequest {
        path_parameters: [
            ("session_id".into(), "s1".into()),
            ("ordinal".into(), "1".into()),
        ]
        .into(),
        ..Default::default()
    });
    req.metadata_mut()
        .insert("authorization", format!("Bearer {token}").parse().unwrap());
    let r = crate::grpc_api::ServerApiSvc::new(state.clone())
        .trace_answer(req)
        .await?;
    Ok(serde_json::from_slice(&r.into_inner().body).unwrap())
}

#[tokio::test]
async fn audit_set_pg_trace_clearance_and_activity() {
    // The quota check below uses the same audit token and recorded turn.
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let tenant = format!("audit-{}", uuid::Uuid::new_v4());
    let state = AppState::new_with_mcp(
        broker_config(Some(url), &tenant, "trace", 3600),
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
    )
    .await
    .unwrap();
    let router = crate::rest::router(state.clone());
    let pool = state.pg_pool().unwrap();
    for (name, level, compartments) in [("a", 1, vec![]), ("b", 2, vec!["green"])] {
        sqlx::query("INSERT INTO collections(tenant_id,id,name,shape_ref,access_level,compartments) VALUES($1,$2,$3,'sample', $4,$5)")
            .bind(&tenant).bind(format!("{tenant}-{name}")).bind(name).bind(level).bind(compartments).execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO sessions(tenant_id,id,uid,runbook_ref,access_level,compartments) VALUES($1,'s1','reader','guide@3',2,'{green}')").bind(&tenant).execute(pool).await.unwrap();
    // Even a reader cleared for every collection needs clearance for
    // each independently classified artifact in the recorded hierarchy.
    sqlx::query(
        "INSERT INTO evidence_artifacts
         (tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,artifact_hash,
          bytes_len,media_type,kind,access_level,compartments,blob_path)
         VALUES ($1,'historic','committed','{}','one','private-hash','fixture',
                 20,'text/csv','table',1,'{}','fixture'),
                ($1,'restricted','committed','{}','two','private-hash','fixture',
                 20,'text/csv','table',3,'{blue}','fixture')",
    )
    .bind(&tenant)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion,hierarchy) VALUES($1,'s1',1,'reader','private question','{a,b}',$2,$3,$4,$5)")
        .bind(&tenant).bind(json!([{"collection":"a","chunk_id":"chunk","source_id":"s","source_content_hash":"abc","source_path":"private path","score":1.0,"text":"private passage"}]))
        .bind(json!([{"collection":"a","envelope":{"index_version":"v2","source_ids":["s"]}},{"collection":"b","envelope":{"index_version":"v4","source_ids":[]}}]))
        .bind(json!({"provider":"demo","model":"fixture","input_tokens":10,"output_tokens":3,"text":"private answer","filter":{"source_path_prefixes":["private/path"]},"verification":{"checks":["quotes"],"violations":["private words"]},
            "multi_collection":{"compared":["a","b"],"not_searched":["hidden-collection"],"partial":true,
            "exhaustive":false,"unverified":2,"statements":[{"quote":"hidden-quotation"}],
            "conflicts":[{"left":"hidden-quotation","right":"hidden-quotation"}]}}))
        .bind(json!({
            "profile":"example", "intent_explicit":true, "completeness_available":false,
            "conflicts_policy":"disclose",
            "layers":[{"layer":"metrics","role":"supporting","requirement":"optional",
                       "block":"count","evidence_id":"historic","supports_completeness":false,
                       "elapsed_ms":1},
                      {"layer":"table","role":"primary","requirement":"required",
                       "block":"complete_table","evidence_id":"restricted",
                       "supports_completeness":true,"elapsed_ms":1}]
        }))
        .execute(pool).await.unwrap();
    let path = "/v1/audit/sessions/s1/turns/1";
    // Existing operation receipts identify a turn by all of tenant, subject,
    // session and ordinal. No inference from the last call in a session.
    let invocation = format!("inv-{tenant}");
    sqlx::query(
        "INSERT INTO mcp_invocations (invocation_id,tenant_id,uid,token_jti,request_id,
             tool,protocol_version,form,instance_id,tool_set,tool_set_version,client_name,outcome)
         VALUES ($1,$2,'reader','fixture','fixture','ask','2026-07-28','execute',
             'fixture','research',1,'example-client','completed')",
    )
    .bind(&invocation)
    .bind(&tenant)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO mcp_operations (tenant_id,uid,tool,key_id,expires_at,args_digest,
             invocation_id,state,deadline_at,session_id,turn_ordinal)
         VALUES ($1,'reader','ask','fixture',now(),'fixture',$2,'completed',now(),'s1',1)",
    )
    .bind(&tenant)
    .bind(&invocation)
    .execute(pool)
    .await
    .unwrap();
    let mut tokens = Vec::new();
    for (level, cmp, clear) in [
        (2, vec!["green"], false), // both collections, neither evidence requirement
        (2, vec!["green", "blue"], false), // evidence level
        (0, vec![], false),
        (1, vec!["green"], false),
        (2, vec![], false),
        (3, vec!["green"], false), // evidence compartment
        (3, vec!["green", "blue"], true),
    ] {
        let (status, creds) = issue_raw(
            &router,
            MGMT,
            json!({
                "uid":"alice", "access_level":level, "compartments":cmp,
                "scopes":["mcp","audit_read"], "mcp_sets":["audit"]
            })
            .to_string(),
        )
        .await;
        assert_eq!(status, 200);
        let t = creds["token"].as_str().unwrap();
        let reply = send_at(&router, path, "GET", Some(t), &[], vec![]).await;
        assert_eq!(reply.status, 200);
        let trace = reply.body;
        assert_eq!(trace["uid"], "reader");
        assert_eq!(trace["invocation_id"], invocation);
        assert_eq!(trace["tool_set"], "research");
        assert_eq!(trace["client"], "example-client");
        assert_eq!(trace["indexes"][1]["index_version"], "v4");
        assert_eq!(trace["citations"][0]["source_content_hash"], "abc");
        assert_eq!(trace["verification"], "failed");
        assert_eq!(trace["runbook_ref"], "guide@3");
        assert_eq!(trace["input_tokens"], 10);
        assert_eq!(trace["application_id"], json!({"state":"not_recorded"}));
        assert_eq!(trace["evidence"][0]["evidence_id"], "historic");
        assert_eq!(trace["evidence"][1]["evidence_id"], "restricted");
        assert_eq!(
            trace["evidence"][1]["logical_result_hash"]["state"],
            "not_recorded"
        );
        assert!(!trace.to_string().contains("private-hash"));
        assert_eq!(
            trace["evidence"][0]["logical_result_hash"]["state"],
            "not_recorded"
        );
        if clear {
            assert_eq!(trace["question"], "private question");
            assert_eq!(trace["answer"], "private answer");
            assert_eq!(trace["filter"]["source_path_prefixes"][0], "private/path");
            assert_eq!(trace["citations"][0]["text"], "private passage");
        } else {
            assert_eq!(trace["question"], json!({"state":"withheld"}));
            assert_eq!(trace["answer"]["state"], "withheld");
            assert_eq!(trace["citations"][0]["text"]["state"], "withheld");
            assert_eq!(trace["filter"]["state"], "withheld");
            assert!(!trace.to_string().contains("private"));
        }
        assert_eq!(
            trace["multi_collection"],
            json!({
                "compared":["a","b"], "partial":true, "unverified":2, "conflicts":1
            })
        );
        assert!(!trace.to_string().contains("hidden-"));
        let res = rpc_on(
            &router,
            "/mcp/audit",
            t,
            "tools/call",
            json!({"name":"trace_answer","arguments":{"session_id":"s1","ordinal":1}}),
        )
        .await;
        assert_eq!(res.body["result"]["structuredContent"], trace);
        assert_eq!(grpc_audit(&state, t).await.unwrap(), trace);
        tokens.push(creds);
    }

    let t = tokens.last().unwrap()["token"].as_str().unwrap();
    // The missing id exists in a different tenant and must not grant access.
    sqlx::query(
        "INSERT INTO evidence_artifacts
         (tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,artifact_hash,
          bytes_len,media_type,kind,access_level,compartments,blob_path)
         VALUES ($1,'missing','committed','{}','foreign','private-hash','fixture',
                 20,'text/csv','table',0,'{}','fixture')",
    )
    .bind(format!("foreign-{tenant}"))
    .execute(pool)
    .await
    .unwrap();
    // Retention and existence apply independently of collection access.
    // New turns reference different artifact states without changing history.
    for (ordinal, id, status, expiry, purge) in [
        (3, "missing", None, false, false),
        (4, "expired", Some("committed"), true, false),
        (5, "purged", Some("purged"), false, true),
        (6, "pending", Some("pending"), false, false),
    ] {
        if let Some(status) = status {
            sqlx::query(
                "INSERT INTO evidence_artifacts
                 (tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,artifact_hash,
                  bytes_len,media_type,kind,access_level,compartments,blob_path,expires_at,purged_at)
                 VALUES ($1,$2,$3,'{}',$2,'private-hash','fixture',20,'text/csv','table',1,'{}',
                     'fixture',CASE WHEN $4 THEN now()-interval '1 hour' END,
                     CASE WHEN $5 THEN now() END)",
            )
            .bind(&tenant).bind(id).bind(status).bind(expiry).bind(purge)
            .execute(pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion,hierarchy)
             SELECT tenant_id,session_id,$2,uid,query,collections_searched,hits,envelope,completion,
                    jsonb_set(hierarchy,'{layers,1,evidence_id}',to_jsonb($3::text))
             FROM session_turns WHERE tenant_id=$1 AND session_id='s1' AND ordinal=1",
        ).bind(&tenant).bind(ordinal).bind(id).execute(pool).await.unwrap();
        let page = rpc_on(
            &router,
            "/mcp/audit",
            t,
            "tools/call",
            json!({"name":"trace_answer","arguments":{"session_id":"s1","ordinal":ordinal}}),
        )
        .await;
        let trace = &page.body["result"]["structuredContent"];
        assert_eq!(trace["question"]["state"], "withheld", "{id}");
        assert_eq!(trace["evidence"][1]["evidence_id"], id);
        assert_eq!(
            trace["evidence"][1]["logical_result_hash"]["state"],
            "not_recorded"
        );
        assert!(!trace.to_string().contains("private"));
    }
    // The same stored turns remain off limits to a valid application
    // credential even when its clearance covers the restricted evidence.
    let (app_state, app_token) = crate::application_tests::query_application(&tenant).await;
    let app_router = crate::rest::router(app_state.clone());
    for ordinal in [1, 3, 4, 5, 6] {
        let url = format!("/v1/audit/sessions/s1/turns/{ordinal}");
        let reply = send_at(&app_router, &url, "GET", Some(&app_token), &[], vec![]).await;
        assert_eq!(reply.status, 403, "{url}");
        assert!(!String::from_utf8_lossy(&reply.bytes).contains("private"));
    }
    assert_eq!(
        grpc_audit(&app_state, &app_token).await.unwrap_err().code(),
        tonic::Code::PermissionDenied
    );
    // Refusals persist the receipt and an empty answer. The filter can
    // contain a path, so only cleared readers may see the stored value.
    let receipt = json!({"mode":"refuse","refused":true,"supported":0,"weak":0,
        "unsupported":1,"not_checked":0,"not_statement":0,
        "results":[{"start":0,"end":14,"result":"unsupported","passages":1}]});
    let filter = json!({"source_path_prefixes":["private/path"]});
    sqlx::query(
        "INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion)
         SELECT tenant_id,session_id,7,uid,query,collections_searched,hits,envelope,$2
         FROM session_turns WHERE tenant_id=$1 AND session_id='s1' AND ordinal=1"
    )
    .bind(&tenant)
    .bind(json!({
        "provider":"demo","model":"fixture","input_tokens":10,"output_tokens":3,
        "text":"","filter":filter,"statement_support":receipt
    }))
    .execute(pool)
    .await
    .unwrap();
    for (caller, clear) in [(t, true), (tokens[2]["token"].as_str().unwrap(), false)] {
        let page = rpc_on(
            &router,
            "/mcp/audit",
            caller,
            "tools/call",
            json!({"name":"trace_answer","arguments":{"session_id":"s1","ordinal":7}}),
        )
        .await;
        let trace = &page.body["result"]["structuredContent"];
        assert_eq!(trace["outcome"], "refused");
        assert_eq!(trace["statement_support"], receipt);
        assert_eq!(trace["verification"]["state"], "not_recorded");
        assert_eq!(trace["multi_collection"]["state"], "not_recorded");
        if clear {
            assert_eq!(trace["answer"], "");
            assert_eq!(trace["filter"], filter);
        } else {
            assert_eq!(trace["answer"]["state"], "withheld");
            assert_eq!(trace["filter"]["state"], "withheld");
            assert!(!trace.to_string().contains("private"));
        }
    }
    // This older turn lacks the hash, completion and invocation. Never fill
    // them from the other turn, its session or the active index.
    sqlx::query(
        "INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope)
         SELECT tenant_id,session_id,2,uid,repeat('private ',40000),collections_searched,
                jsonb_build_array((hits->0)-'source_content_hash'),envelope
           FROM session_turns WHERE tenant_id=$1 AND session_id='s1' AND ordinal=1",
    )
    .bind(&tenant)
    .execute(pool)
    .await
    .unwrap();
    for (caller, cleared) in [(t, true), (tokens[2]["token"].as_str().unwrap(), false)] {
        let page = rpc_on(
            &router,
            "/mcp/audit",
            caller,
            "tools/call",
            json!({"name":"trace_answer","arguments":{"session_id":"s1","ordinal":2}}),
        )
        .await;
        let result = &page.body["result"];
        assert!(!result.to_string().contains("private"));
        if cleared {
            assert_eq!(problem_slug(result), "result-too-large");
        } else {
            let trace = &result["structuredContent"];
            assert_eq!(trace["question"]["state"], "withheld");
            assert_eq!(
                trace["citations"][0]["source_content_hash"]["state"],
                "not_recorded"
            );
            for name in [
                "answer",
                "model",
                "input_tokens",
                "invocation_id",
                "client",
                "filter",
                "statement_support",
            ] {
                assert_eq!(trace[name]["state"], "not_recorded");
            }
        }
    }
    let other = token("elsewhere", "alice", 5, &["audit_read"], None);
    let foreign = send_at(&router, path, "GET", Some(&other), &[], vec![]).await;
    let absent = send_at(
        &router,
        "/v1/audit/sessions/missing/turns/1",
        "GET",
        Some(&other),
        &[],
        vec![],
    )
    .await;
    assert_eq!(foreign.status, 404);
    assert_eq!(foreign.body["detail"], absent.body["detail"]);
    for route in [
        "/v1/reports/audit",
        "/v1/reports/usage",
        "/v1/reports/cost",
        "/v1/reports/budgets",
        "/v1/access-tokens",
    ] {
        assert_eq!(
            send_at(&router, route, "GET", Some(t), &[], vec![])
                .await
                .status,
            403
        );
        assert_eq!(
            send_at(&router, route, "GET", Some(MGMT), &[], vec![])
                .await
                .status,
            200,
            "{route}"
        );
    }
    assert_eq!(
        send_at(&router, path, "GET", Some(MGMT), &[], vec![])
            .await
            .status,
        200
    );
    sqlx::query("INSERT INTO source_retention(tenant_id,source_id,path,denied) VALUES ($1,'s','fixture',true)").bind(&tenant).execute(pool).await.unwrap();
    let restricted = grpc_audit(&state, t).await.unwrap();
    assert_eq!(restricted["answer"], json!({"state":"withheld"}));
    assert!(!restricted.to_string().contains("private"));
    for (tool, args) in [
        ("audit_search", json!({"status":200})),
        ("mcp_activity", json!({})),
        (
            "usage_report",
            json!({"report":"usage","group_by":"collection"}),
        ),
        ("usage_report", json!({"report":"cost"})),
        ("usage_report", json!({"report":"budgets"})),
        ("list_tokens", json!({"limit":1})),
    ] {
        let reply = rpc_on(
            &router,
            "/mcp/audit",
            t,
            "tools/call",
            json!({"name":tool,"arguments":args}),
        )
        .await;
        let result = &reply.body["result"];
        assert_eq!(result["isError"], false, "{tool}");
        let page = &result["structuredContent"];
        assert!(page["items"].is_array());
        assert!(!page.to_string().contains("private"));
        if tool == "list_tokens" {
            let first = &page["items"][0];
            assert!(first["jti"].is_string());
            assert_eq!(first.as_object().unwrap().len(), 7);
            assert!(!page.to_string().contains(t));
            let cursor = page["next_cursor"].as_str().unwrap();
            for (token, ok) in [(t, true), (tokens[2]["token"].as_str().unwrap(), false)] {
                let r = rpc_on(
                    &router,
                    "/mcp/audit",
                    token,
                    "tools/call",
                    json!({"name":tool,"arguments":{"cursor":cursor}}),
                )
                .await;
                assert_eq!(r.body["result"]["isError"], !ok);
                if ok {
                    assert_ne!(
                        r.body["result"]["structuredContent"]["items"][0]["jti"],
                        first["jti"]
                    );
                }
            }
        }
    }
    let reads: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM audit_trace_reads WHERE tenant_id=$1 AND uid='alice'",
    )
    .bind(&tenant)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(reads, 2 * tokens.len() as i64 + 1);

    {
        // Keep the outage check below on its original configuration.
        let state = AppState::new_with_mcp(
            state.config.clone(),
            McpSettings {
                tool_sets_enabled: true,
                ..enabled()
            },
        )
        .await
        .unwrap();
        let router = crate::rest::router(state.clone());
        // Use the same proved audit token and recorded turn. The outer MCP
        // envelope covers the tool's internal operations exactly once.
        state
            .quotas
            .configure(
                &state.config.auth,
                &crate::state::request_hash(MGMT.as_bytes()),
            )
            .unwrap();
        state.fleet.set_environment(&tenant);
        crate::replica_fleet::beat(&state).await.unwrap();
        crate::quota_tests::fresh_window(&state, 6).await;
        let set = |body| crate::quota_tests::request(&router, "PUT", "/v1/quotas", MGMT, body);
        assert_eq!(
            set(json!({"quota":"requests_per_minute","value":5,"revision":0}))
                .await
                .0,
            200
        );
        let calls = [
            ("audit_search", json!({"status":200})),
            ("mcp_activity", json!({})),
            (
                "usage_report",
                json!({"report":"usage","group_by":"collection"}),
            ),
            ("list_tokens", json!({"limit":1})),
            ("trace_answer", json!({"session_id":"s1","ordinal":1})),
        ];
        let invocations = || {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM mcp_invocations WHERE tenant_id=$1 AND tool_set='audit'",
            )
            .bind(&tenant)
            .fetch_one(pool)
        };
        let prior = invocations().await.unwrap();
        for exhausted in [false, true] {
            for (name, args) in &calls {
                let reply = rpc_on(
                    &router,
                    "/mcp/audit",
                    t,
                    "tools/call",
                    json!({"name":name,"arguments":args}),
                )
                .await;
                if exhausted {
                    assert_eq!(reply.status, 429, "{name}");
                    assert_eq!(reply.body["quota"], "requests_per_minute");
                } else {
                    assert_eq!(reply.status, 200, "{name}");
                    assert_eq!(reply.body["result"]["isError"], false, "{name}");
                }
            }
            assert_eq!(invocations().await.unwrap(), prior + 5);
        }
        assert_eq!(
            state
                .quotas
                .usage(&tenant, None, crate::quotas::MINUTE)
                .await
                .unwrap()
                .used,
            5
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM audit_trace_reads WHERE tenant_id=$1 AND uid='alice'"
            )
            .bind(&tenant)
            .fetch_one(pool)
            .await
            .unwrap(),
            // MCP logs the call in mcp_invocations. Only REST and its bridge
            // insert audit_trace_reads.
            reads
        );
        assert_eq!(
            set(json!({"quota":"requests_per_minute","clear":true,"revision":1}))
                .await
                .0,
            200
        );
    }
    crate::reports_api::op_revoke_token(
        &state,
        &tenant,
        tokens.last().unwrap()["jti"].as_str().unwrap().to_owned(),
    )
    .await
    .unwrap();
    assert_eq!(
        send_at(&router, path, "GET", Some(t), &[], vec![])
            .await
            .status,
        401
    );
    assert_eq!(
        grpc_audit(&state, t).await.unwrap_err().code(),
        tonic::Code::Unauthenticated
    );
    assert_eq!(
        rpc_on(&router, "/mcp/audit", t, "tools/list", json!({}))
            .await
            .status,
        401
    );

    // A management request reaches the insertion even if token revocation
    // checks also need the database. The failed write must prevent a reply.
    pool.close().await;
    let failed = send_at(&router, path, "GET", Some(MGMT), &[], vec![]).await;
    assert_eq!(failed.status, 503);
    assert!(!failed.body.to_string().contains("private"));
    assert_eq!(
        grpc_audit(&state, MGMT).await.unwrap_err().code(),
        tonic::Code::Unavailable
    );
}

fn load_set_policy(value: Value) -> Result<McpSettings, String> {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("policy.json");
    std::fs::write(&file, value.to_string()).unwrap();
    McpSettings::from_lookup(|key| match key {
        "MUNARIUM_MCP_SET_POLICY" => Some(file.to_string_lossy().into_owned()),
        "MUNARIUM_MCP" | "MUNARIUM_MCP_TOOL_SETS" => Some("enabled".into()),
        _ => None,
    })
}

#[test]
fn set_policy_rejects_unknown_members_and_early_lineage_rules_at_startup() {
    let rule = json!({"tenant":"library","collection":"alpha","sets":["desk"]});
    for (field, value) in [
        ("lineages", json!(["news"])),
        ("set", json!("desk")),
        ("sets", json!(["Bad"])),
        ("sets", json!(["desk", "desk"])),
        ("sets", Value::Null),
    ] {
        let mut entry = rule.clone();
        entry[field] = value;
        let error = load_set_policy(json!({"version":1,"collections":[entry]})).unwrap_err();
        for part in ["MUNARIUM_MCP_SET_POLICY", "library", "alpha", field] {
            assert!(error.contains(part), "{error}");
        }
    }
    for bad in [
        json!({"version":2,"collections":[]}),
        json!({"version":2,"lineages":[]}),
        json!({"version":2,"collections":[],"lineages":null}),
        json!({"version":2,"collections":[],"lineages":[],"lineage":[]}),
        json!({"version":3,"collections":[],"lineages":[]}),
        json!({"version":1,"collections":[],"lineages":[]}),
        json!({"collections":[]}),
    ] {
        assert!(load_set_policy(bad).is_err());
    }
    let duplicate = load_set_policy(json!({"version":1,"collections":[rule,rule]})).unwrap_err();
    for part in ["library", "alpha", "duplicate collection"] {
        assert!(duplicate.contains(part), "{duplicate}");
    }
    load_set_policy(json!({"version":1,"collections":[rule]})).unwrap();
    load_set_policy(json!({"version":2,"collections":[rule],"lineages":[]})).unwrap();
    let old = load_set_policy(json!({"version":1,"collections":[],"lineages":[]})).unwrap_err();
    assert!(old.contains("\"version\": 2"), "{old}");
}

#[test]
fn set_policy_checks_lineage_rules_as_strictly_as_collection_rules() {
    let rule = json!({"tenant":"library","lineage":"mv-7","sets":["desk"]});
    let load =
        |rules: Value| load_set_policy(json!({"version":2,"collections":[],"lineages":rules}));
    for (field, value) in [
        ("collection", json!("alpha")),
        ("set", json!("desk")),
        ("sets", json!(["Bad"])),
        ("sets", json!(["desk", "desk"])),
        ("sets", Value::Null),
    ] {
        let mut entry = rule.clone();
        entry[field] = value;
        let error = load(json!([entry])).unwrap_err();
        for part in [
            "MUNARIUM_MCP_SET_POLICY",
            "lineages[0]",
            "library",
            "mv-7",
            field,
        ] {
            assert!(error.contains(part), "{error}");
        }
    }
    for (field, value) in [
        ("tenant", ""),
        ("tenant", " a"),
        ("lineage", ""),
        ("lineage", "a "),
    ] {
        let mut entry = rule.clone();
        entry[field] = json!(value);
        let error = load(json!([entry])).unwrap_err();
        assert!(
            error.contains(&format!("{field} must be nonempty")),
            "{error}"
        );
    }
    for field in ["tenant", "lineage", "sets"] {
        let mut entry = rule.clone();
        entry.as_object_mut().unwrap().remove(field);
        let error = load(json!([entry])).unwrap_err();
        assert!(
            error.contains(&format!("missing field `{field}`")),
            "{error}"
        );
    }
    let duplicate = load(json!([rule, rule])).unwrap_err();
    for part in ["lineages[1]", "library", "mv-7", "duplicate lineage"] {
        assert!(duplicate.contains(part), "{duplicate}");
    }
    let mut other = rule.clone();
    other["tenant"] = json!("archive");
    load(json!([rule, other])).unwrap();
}

async fn set_policy_fixture() -> Option<(Fixture, String)> {
    let f = fixture(
        database()?,
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
    )
    .await;
    crate::mcp_tool_sets::save_operator_set(
        &f.a,
        &f.tenant,
        "desk",
        &[
            "list".into(),
            "search".into(),
            "ask".into(),
            "get_session".into(),
        ],
        true,
        "manager",
        None,
    )
    .await
    .unwrap();
    let bearer = token_with_sets(
        &f.tenant,
        "reader",
        &["mcp", "query"],
        Some(&["research", "desk"]),
    );
    Some((f, bearer))
}

fn split_policy(tenant: &str) -> McpSettings {
    load_set_policy(json!({"version":1,"collections":[
        {"tenant":tenant,"collection":"alpha","sets":["desk"]},
        {"tenant":tenant,"collection":"hidden","sets":["research","desk"]},
        {"tenant":"another","collection":"beta","sets":["desk"]}
    ]}))
    .unwrap()
}

#[tokio::test]
async fn set_policy_filters_before_counts_paging_and_runbook_resolution() {
    let Some((f, tok)) = set_policy_fixture().await else {
        return;
    };
    let mut settings = split_policy(&f.tenant);
    settings.paid_tools = true;
    let (_, r) = replica(&f, settings, "split").await;
    for (path, visible, hidden) in [("/mcp", "beta", "alpha"), ("/mcp/desk", "alpha", "beta")] {
        let call = |name: &str, args: Value| {
            rpc_on(
                &r,
                path,
                &tok,
                "tools/call",
                json!({"name":name,"arguments":args}),
            )
        };
        let page = call("list", json!({"kind":"collections","limit":1})).await;
        let data = &page.body["result"]["structuredContent"];
        assert_eq!(data["total"], 1, "{data}");
        assert!(!data.to_string().contains("hidden"));
        assert_eq!(data["collections"][0]["name"], visible);
        assert!(data["next_cursor"].is_null());
        let books = call("list", json!({"kind":"runbooks"})).await;
        let books = &books.body["result"]["structuredContent"]["runbooks"];
        assert!(!books.to_string().contains(hidden));
        assert_eq!(
            books
                .as_array()
                .unwrap()
                .iter()
                .find(|b| b["name"] == "handbook")
                .unwrap()["collections"],
            json!([visible])
        );
        let search = |name: &str| {
            call(
                "search",
                json!({"collection":name,"query":"orchid","operation_key":fresh_key()}),
            )
        };
        let absent = search("missing").await;
        let hidden_id = if hidden == "alpha" { &f.alpha } else { &f.beta };
        for refused in [hidden, hidden_id.as_str()] {
            let reply = search(refused).await;
            assert_eq!(
                problem_slug(&reply.body["result"]),
                problem_slug(&absent.body["result"])
            );
            let normalize = |v: &Value, name: &str| {
                let mut error = v["structuredContent"].clone();
                if let Some(map) = error.as_object_mut() {
                    map.remove("request_id");
                    map.remove("instance");
                }
                error.to_string().replace(name, "missing")
            };
            assert_eq!(
                normalize(&reply.body["result"], refused),
                normalize(&absent.body["result"], "missing")
            );
        }
        assert_eq!(search(visible).await.body["result"]["isError"], false);
        let turn=call("ask",json!({"runbook":"handbook","query":"orchid","complete":false,"operation_key":fresh_key()})).await;
        let session = session_of(&turn.body["result"]);
        let transcript = call("get_session", json!({"session_id":session})).await;
        assert_eq!(
            transcript.body["result"]["isError"], false,
            "{}",
            transcript.body
        );
        for result in [&turn.body, &transcript.body] {
            assert!(result.to_string().contains(visible));
            assert!(!result.to_string().contains(hidden));
        }
    }
}

/// One `tools/call` in the given protocol revision, on any tool set.
async fn call_in(
    router: &axum::Router,
    revision: &str,
    path: &str,
    bearer: &str,
    name: &str,
    args: Value,
) -> Value {
    let params = json!({"name": name, "arguments": args});
    let reply = if revision == MODERN {
        rpc_on(router, path, bearer, "tools/call", params).await
    } else {
        let mut headers: Vec<(&str, &str)> = JSON_HEADERS.to_vec();
        headers.push(("mcp-protocol-version", revision));
        let body = json!({"jsonrpc":"2.0","id":"l-1","method":"tools/call","params":params});
        let body = serde_json::to_vec(&body).unwrap();
        send_at(router, path, "POST", Some(bearer), &headers, body).await
    };
    assert_eq!(reply.status, 200, "{name}: {}", reply.body);
    reply.body["result"].clone()
}

/// What a caller can tell about a refusal, without the identity of the request.
fn refusal_text(result: &Value) -> String {
    assert_eq!(result["isError"], true, "expected a refusal: {result}");
    let mut shown = result["structuredContent"].clone();
    for field in ["request_id", "instance"] {
        shown.as_object_mut().unwrap().remove(field);
    }
    shown.to_string()
}

/// A new question, a stored answer and its trace must agree about a lineage.
#[tokio::test]
async fn set_policy_withholds_a_hidden_lineage_from_questions_sessions_and_traces() {
    use munarium_core::storage::NewClaim;
    let Some((f, _)) = set_policy_fixture().await else {
        return;
    };
    let scopes = ["mcp", "query", "audit_read"];
    let sets = ["research", "desk", "audit"];
    let tok = token_with_sets(&f.tenant, "reader", &scopes, Some(&sets));
    let store = f.a.store_for(&f.tenant).await.unwrap();
    let mut versions = Vec::new();
    // `branch` starts from `root`, and nothing in the file names `free`.
    for (subject, value, parent) in [
        ("root", "rootfact", None),
        ("branch", "branchfact", Some(0)),
        ("free", "freefact", None),
    ] {
        let parent = parent.map(|i: usize| versions[i]);
        let version: &str = store.create_version(parent, None).await.unwrap().leak();
        let claim = NewClaim::fact(subject, "approver", value);
        store.append_claim(version, claim, None).await.unwrap();
        versions.push(version);
    }
    let [root, branch, free] = versions[..] else {
        unreachable!()
    };
    for (name, version, requirement) in [
        ("root", root, "optional"),
        ("branch", branch, "optional"),
        ("free", free, "optional"),
        ("absent", "no-such-version", "optional"),
        ("needed", root, "required"),
        ("needed-absent", "no-such-version", "required"),
    ] {
        let yaml = format!(
            "apiVersion: munarium.ioka.io/v1\nkind: Runbook\nmetadata: {{ name: {name}, version: 1 }}\nspec:\n  collections: [{{ name: alpha, shape: article@1 }}]\n  retrieval:\n    defaultResearchProfile: both\n    researchProfiles:\n      - name: both\n        layers:\n          - {{ name: ledger, sources: [\"facts:{version}\"], role: primary, requirement: {requirement} }}\n          - {{ name: pages, sources: [alpha], role: supporting, requirement: optional }}\n  models: {{ tasks: {{ completion: {{ provider: fixture, tier: fast }} }} }}\n  completion: {{ promptTemplate: \"{{query}}\\n{{context}}\", maxTokens: 64 }}\n  steps: [{{ buildIndex: {{}} }}]\n"
        );
        sqlx::query("INSERT INTO runbooks (tenant_id, runbook_ref, yaml) VALUES ($1, $2, $3)")
            .bind(&f.tenant)
            .bind(format!("{name}@1"))
            .bind(yaml)
            .execute(f.a.pg_pool().unwrap())
            .await
            .unwrap();
    }
    let collections = json!([
        {"tenant": f.tenant, "collection": "alpha", "sets": ["research", "desk", "audit"]}
    ]);
    let generation = policy(&f.tenant, Some("o"), Some(100_000), Some(100_000_000));
    // Each of the many calls here must be admitted. On a loaded database one
    // admission can pass the default of 2 seconds and the call is then refused,
    // so the limit is set far above it. The limit itself has its own test.
    let audit_deadline_ms = 30_000;
    let with = |lineages: Value| McpSettings {
        paid_tools: true,
        audit_deadline_ms,
        generation: generation.clone(),
        ..load_set_policy(json!({"version": 2, "collections": collections, "lineages": lineages}))
            .unwrap()
    };
    let rule =
        |lineage: &str, sets: Value| json!({"tenant": f.tenant, "lineage": lineage, "sets": sets});
    let (_, closed) = replica(&f, with(json!([rule(root, json!(["desk"]))])), "closed").await;
    let every = json!(["desk", "research", "audit"]);
    let (_, open) = replica(&f, with(json!([rule(root, every.clone())])), "open").await;
    let split = json!([rule(root, every.clone()), rule(branch, json!(["desk"]))]);
    let (_, split) = replica(&f, with(split), "split").await;
    let inner = json!([rule(branch, json!(["desk"]))]);
    let (_, inner) = replica(&f, with(inner), "inner").await;
    let elsewhere = json!([{"tenant": "another", "lineage": root, "sets": every}]);
    let (_, elsewhere) = replica(&f, with(elsewhere), "elsewhere").await;
    let old = McpSettings {
        paid_tools: true,
        audit_deadline_ms,
        generation: generation.clone(),
        ..load_set_policy(json!({"version": 1, "collections": collections})).unwrap()
    };
    let (_, old) = replica(&f, old, "old").await;

    for revision in [MODERN, LEGACY] {
        // The prompt shows what reached the answer.
        let ask = |router: &axum::Router, path: &'static str, book: &'static str| {
            let (router, tok, prompt) = (router.clone(), tok.clone(), f.rec.last_prompt.clone());
            async move {
                prompt.lock().unwrap().clear();
                let key = fresh_key();
                let args = json!({"runbook": book, "query": "orchid", "complete": true,
                                  "operation_key": key});
                let result = call_in(&router, revision, path, &tok, "ask", args).await;
                let prompt = prompt.lock().unwrap().clone();
                (result, prompt, key)
            }
        };
        // Router, path, runbook, and the facts that must reach the prompt.
        for (router, path, book, facts) in [
            (&closed, "/mcp/desk", "root", &["rootfact"][..]),
            (&closed, "/mcp/desk", "branch", &["rootfact", "branchfact"]),
            (&closed, "/mcp", "free", &["freefact"]),
            (&closed, "/mcp", "root", &[]),
            (&closed, "/mcp", "branch", &[]),
            (&closed, "/mcp/desk", "free", &[]),
            (&open, "/mcp", "branch", &["rootfact", "branchfact"]),
            (&split, "/mcp/desk", "branch", &["rootfact", "branchfact"]),
            (&split, "/mcp", "root", &["rootfact"]),
            (&split, "/mcp", "branch", &[]),
            // A rule on a branch does not open the facts it repeats.
            (&inner, "/mcp/desk", "branch", &[]),
            (&inner, "/mcp/desk", "root", &[]),
            (&inner, "/mcp", "root", &["rootfact"]),
            (&inner, "/mcp", "branch", &[]),
            (&elsewhere, "/mcp/desk", "root", &[]),
            (&old, "/mcp/desk", "root", &["rootfact"]),
            (&old, "/mcp", "free", &["freefact"]),
        ] {
            let at = format!("{revision} {path} {book} {facts:?}");
            let (result, prompt, _) = ask(router, path, book).await;
            assert_eq!(result["isError"], false, "{at}: {result}");
            assert!(prompt.contains("orchid"), "{at}: {prompt}");
            for fact in ["rootfact", "branchfact", "freefact"] {
                assert_eq!(
                    prompt.contains(fact),
                    facts.contains(&fact),
                    "{at}: {prompt}"
                );
            }
            if facts.is_empty() {
                for fact in ["rootfact", "branchfact", "freefact", root, branch, free] {
                    assert!(!result.to_string().contains(fact), "{at}: {result}");
                }
            }
        }

        // A hidden lineage answers like one that does not exist.
        let (_, hidden, _) = ask(&closed, "/mcp", "root").await;
        let (_, absent, _) = ask(&closed, "/mcp", "absent").await;
        assert_eq!(hidden, absent, "{revision}");
        let (hidden, hidden_prompt, _) = ask(&closed, "/mcp", "needed").await;
        let (absent, absent_prompt, _) = ask(&closed, "/mcp", "needed-absent").await;
        assert_eq!(refusal_text(&hidden), refusal_text(&absent), "{revision}");
        assert_eq!(
            (hidden_prompt, absent_prompt),
            (String::new(), String::new())
        );
        let (shown, prompt, _) = ask(&closed, "/mcp/desk", "needed").await;
        assert_eq!(shown["isError"], false, "{revision}: {shown}");
        assert!(prompt.contains("rootfact"), "{revision}: {prompt}");

        // The answer that `desk` stored, its receipt and its trace.
        let (answer, _, key) = ask(&closed, "/mcp/desk", "branch").await;
        let stored = session_of(&answer);
        let read = |router: &axum::Router, path: &'static str, name: &'static str, args: Value| {
            let (router, tok) = (router.clone(), tok.clone());
            async move { call_in(&router, revision, path, &tok, name, args).await }
        };
        let session = json!({"session_id": stored});
        let missing = json!({"session_id": "no-such-session"});
        let shown = read(&closed, "/mcp/desk", "get_session", session.clone()).await;
        assert_eq!(shown["isError"], false, "{revision}: {shown}");
        for (name, more) in [
            ("get_session", json!({})),
            ("ask", json!({"runbook": "branch", "query": "orchid"})),
        ] {
            let merge = |base: &Value| {
                let mut args = base.clone();
                for (k, v) in more.as_object().unwrap() {
                    args[k] = v.clone();
                }
                if name == "ask" {
                    args["operation_key"] = json!(fresh_key());
                }
                args
            };
            let withheld = read(&closed, "/mcp", name, merge(&session)).await;
            let unknown = read(&closed, "/mcp", name, merge(&missing)).await;
            assert_eq!(
                refusal_text(&withheld),
                refusal_text(&unknown),
                "{revision} {name}"
            );
        }
        let receipt = json!({"operation_key": key});
        let shown = read(&closed, "/mcp/desk", "ask", receipt.clone()).await;
        assert_eq!(shown["structuredContent"]["status"], "completed", "{shown}");
        let other = read(&closed, "/mcp", "ask", receipt).await;
        assert_eq!(other["structuredContent"]["status"], "not_found", "{other}");

        let turn = json!({"session_id": stored, "ordinal": 1});
        let no_turn = json!({"session_id": stored, "ordinal": 9});
        let withheld = read(&closed, "/mcp/audit", "trace_answer", turn.clone()).await;
        let unknown = read(&closed, "/mcp/audit", "trace_answer", no_turn).await;
        assert_eq!(
            refusal_text(&withheld),
            refusal_text(&unknown),
            "{revision}"
        );
        for router in [&open, &old] {
            let shown = read(router, "/mcp/audit", "trace_answer", turn.clone()).await;
            assert_eq!(shown["isError"], false, "{revision}: {shown}");
            let shown = read(router, "/mcp", "get_session", session.clone()).await;
            assert_eq!(shown["isError"], false, "{revision}: {shown}");
        }
        let withheld = read(&split, "/mcp/audit", "trace_answer", turn.clone()).await;
        assert_eq!(
            refusal_text(&withheld),
            refusal_text(&unknown),
            "{revision}"
        );

        // The stored turn decides, also after its runbook reads another ledger.
        // A turn from an earlier release names no version. It is withheld from
        // every set that a rule could hide it from.
        let point_to = |version: &'static str, old: &'static str| {
            let (pool, tenant) = (f.a.pg_pool().unwrap().clone(), f.tenant.clone());
            async move {
                sqlx::query("UPDATE runbooks SET yaml = replace(yaml, $3, $2), updated_at = now() WHERE tenant_id = $1 AND runbook_ref = 'root@1'")
                    .bind(tenant).bind(version).bind(old).execute(&pool).await.unwrap();
            }
        };
        let forget = |id: String| {
            let (pool, tenant) = (f.a.pg_pool().unwrap().clone(), f.tenant.clone());
            async move {
                let done = sqlx::query("UPDATE session_turns SET hierarchy = jsonb_set(hierarchy, '{layers,0}', (hierarchy->'layers'->0) - 'memory_version') WHERE tenant_id = $1 AND session_id = $2 AND hierarchy->'layers'->0 ? 'memory_version'")
                    .bind(tenant).bind(id).execute(&pool).await.unwrap();
                assert_eq!(done.rows_affected(), 1);
            }
        };
        let (answer, _, _) = ask(&closed, "/mcp/desk", "root").await;
        let id = session_of(&answer).to_string();
        let session = json!({"session_id": id});
        let turn = json!({"session_id": id, "ordinal": 1});
        let (answer, _, _) = ask(&closed, "/mcp/desk", "root").await;
        let older_id = session_of(&answer).to_string();
        let older = json!({"session_id": older_id});
        forget(older_id.clone()).await;
        let older_turn = json!({"session_id": older_id, "ordinal": 1});
        for (router, set, shown) in [
            (&closed, "/mcp", false),
            (&closed, "/mcp/desk", false),
            (&split, "/mcp", false),
            (&open, "/mcp/desk", false),
            (&open, "/mcp", true),
            (&old, "/mcp", true),
            (&old, "/mcp/desk", true),
        ] {
            let result = read(router, set, "get_session", older.clone()).await;
            assert_eq!(result["isError"], !shown, "{revision} {set}: {result}");
        }
        for (router, shown) in [(&closed, false), (&open, false), (&old, true)] {
            let result = read(router, "/mcp/audit", "trace_answer", older_turn.clone()).await;
            assert_eq!(result["isError"], !shown, "{revision}: {result}");
        }
        point_to(free, root).await;
        let shown = read(&closed, "/mcp/desk", "get_session", session.clone()).await;
        assert_eq!(shown["isError"], false, "{revision}: {shown}");
        for (set, name, args) in [
            ("/mcp", "get_session", &session),
            ("/mcp/audit", "trace_answer", &turn),
        ] {
            let withheld = read(&closed, set, name, args.clone()).await;
            assert_eq!(withheld["isError"], true, "{revision} {set}: {withheld}");
        }
        point_to(root, free).await;

        // An answer without the hidden facts stays readable.
        let (answer, _, _) = ask(&closed, "/mcp", "branch").await;
        let session = json!({"session_id": session_of(&answer)});
        let shown = read(&closed, "/mcp", "get_session", session.clone()).await;
        assert_eq!(shown["isError"], false, "{revision}: {shown}");
        let turn = json!({"session_id": session["session_id"], "ordinal": 1});
        let shown = read(&closed, "/mcp/audit", "trace_answer", turn).await;
        assert_eq!(shown["isError"], false, "{revision}: {shown}");
    }
}

#[tokio::test]
async fn set_policy_rechecks_old_cursors_receipts_and_sessions() {
    let Some((f, tok)) = set_policy_fixture().await else {
        return;
    };
    let old = tool(&f.ra, &tok, "list", json!({"kind":"collections","limit":1})).await;
    assert_eq!(old["structuredContent"]["total"], 2);
    let cursor = old["structuredContent"]["next_cursor"].as_str().unwrap();
    let key = fresh_key();
    let result = tool(
        &f.ra,
        &tok,
        "search",
        json!({"collection":"alpha","query":"orchid","operation_key":key}),
    )
    .await;
    assert_eq!(result["isError"], false);
    let (_, open) = replica(&f, paid(), "before").await;
    let turn = tool(
        &open,
        &tok,
        "ask",
        json!({"runbook":"handbook","query":"orchid","complete":false,"operation_key":fresh_key()}),
    )
    .await;
    let session = session_of(&turn);
    let (_, r) = replica(&f, split_policy(&f.tenant), "after").await;
    let result = tool(
        &r,
        &tok,
        "list",
        json!({"kind":"collections","cursor":cursor}),
    )
    .await;
    assert_eq!(problem_slug(&result), "invalid-input");
    let result = tool(&r, &tok, "search", json!({"operation_key":key})).await;
    assert_eq!(result["structuredContent"]["status"], "not_found");
    let receipt = rpc_on(
        &r,
        "/mcp/desk",
        &tok,
        "tools/call",
        json!({"name":"search","arguments":{"operation_key":key}}),
    )
    .await;
    assert_eq!(
        receipt.body["result"]["structuredContent"]["status"],
        "completed"
    );
    let result = tool(&r, &tok, "get_session", json!({"session_id":session})).await;
    assert_eq!(problem_slug(&result), "forbidden");
    // The same after the retention has removed the turn that decided this.
    let pool = f.a.pg_pool().unwrap();
    for statement in [
        "DELETE FROM session_turns WHERE session_id = $1",
        "UPDATE sessions SET state = 'closed', last_turn_at = now() WHERE id = $1",
        "INSERT INTO session_range_removals (range_name, from_id, to_id, kept_days, removed_at)
         VALUES ($1, $1, $1 || '!', 9999, now())",
    ] {
        sqlx::query(statement)
            .bind(&session)
            .execute(pool)
            .await
            .unwrap();
    }
    for (router, problem) in [(&r, "forbidden"), (&f.ra, "session-turns-removed")] {
        for ordinal in [json!(null), json!(1)] {
            let mut args = json!({"session_id": session});
            if ordinal.is_u64() {
                args["ordinal"] = ordinal;
            }
            let result = tool(router, &tok, "get_session", args).await;
            assert_eq!(problem_slug(&result), problem, "{result}");
        }
    }
    sqlx::query("DELETE FROM session_range_removals WHERE range_name = $1")
        .bind(&session)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn set_policy_disagreement_also_stops_a_replica_without_a_file() {
    let Some((f, tok)) = set_policy_fixture().await else {
        return;
    };
    let (a, ra) = replica(&f, split_policy(&f.tenant), "with-file").await;
    let (b, rb) = replica(
        &f,
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
        "without-file",
    )
    .await;
    assert_eq!(
        rpc_on(&ra, "/mcp/desk", &tok, "tools/list", json!({}))
            .await
            .status,
        200
    );
    b.fleet.set_environment(&a.fleet.environment());
    crate::replica_fleet::beat(&b).await.unwrap();
    let baseline = tool(&f.ra, &tok, "list", json!({"kind":"collections"})).await;
    let local = tool(&ra, &tok, "list", json!({"kind":"collections"})).await;
    assert_eq!(local["structuredContent"]["total"], 1);
    assert!(!local.to_string().contains("alpha"));
    assert_eq!(
        tool(&rb, &tok, "list", json!({"kind":"collections"})).await,
        baseline
    );
    for r in [&ra, &rb] {
        assert_eq!(
            rpc_on(r, "/mcp/desk", &tok, "tools/list", json!({}))
                .await
                .status,
            404
        );
        assert_eq!(rpc(r, &tok, "tools/list", json!({})).await.status, 200);
    }
    let report = crate::scale_diagnostics::op_scale_report(&a, &f.tenant).await;
    let membership = json!(report.replica_membership);
    assert_eq!(membership["mcp_set_policy_mismatch"], true);
    assert!(membership.to_string().contains("mcp_set_policy_sha256"));
}

#[tokio::test]
async fn set_policy_research_keeps_both_denials_during_a_rollout() {
    let Some((f, tok)) = set_policy_fixture().await else {
        return;
    };
    let (_, before) = replica(&f, paid(), "before-rollout").await;
    let ask = || json!({"runbook":"handbook","query":"orchid","complete":false,"operation_key":fresh_key()});
    let recorded = tool(&before, &tok, "ask", ask()).await;
    assert!(recorded.to_string().contains("alpha"));
    let session = session_of(&recorded);
    let policy = |beta: Vec<&str>| {
        let mut settings = load_set_policy(json!({"version":1,"collections":[
            {"tenant":f.tenant,"collection":"alpha","sets":[]},
            {"tenant":f.tenant,"collection":"beta","sets":beta}
        ]}))
        .unwrap();
        settings.paid_tools = true;
        settings
    };
    let (a, old) = replica(&f, policy(vec!["research"]), "old-policy").await;
    let (b, new) = replica(&f, policy(vec![]), "new-policy").await;
    b.fleet.set_environment(&a.fleet.environment());
    crate::replica_fleet::beat(&b).await.unwrap();
    for state in [&a, &b] {
        let report = crate::scale_diagnostics::op_scale_report(state, &f.tenant).await;
        assert_eq!(
            report.replica_membership.mcp_set_policy_mismatch,
            Some(true)
        );
    }

    let mut observations = Vec::new();
    for r in [&old, &new] {
        assert_eq!(
            rpc_on(r, "/mcp/desk", &tok, "tools/list", json!({}))
                .await
                .status,
            404
        );
        let list = tool(r, &tok, "list", json!({"kind":"collections"})).await;
        let search = tool(
            r,
            &tok,
            "search",
            json!({"collection":"alpha","query":"orchid","operation_key":fresh_key()}),
        )
        .await;
        let turn = tool(r, &tok, "ask", ask()).await;
        let stored = tool(r, &tok, "get_session", json!({"session_id":session})).await;
        observations.push(json!({
            "count":list["structuredContent"]["total"],
            "listed":list.to_string().contains("alpha"),
            "search_refused":search["isError"],
            "answer_has_alpha":turn.to_string().contains("alpha"),
            "answer_has_beta":turn.to_string().contains("beta"),
            "stored_refused":stored["_meta"][crate::mcp_tools::PROBLEM_SLUG],
            "stored_has_alpha":stored.to_string().contains("alpha")
        }));
    }
    let expected = |count: u64| {
        json!({"count":count,"listed":false,"search_refused":true,
        "answer_has_alpha":false,"answer_has_beta":count==1,"stored_refused":"forbidden","stored_has_alpha":false})
    };
    assert_eq!(observations, [expected(1), expected(0)]);
}

#[tokio::test]
async fn set_policy_no_file_listing_bytes() {
    use sha2::{Digest, Sha256};
    let file=crate::mcp_tool_sets::ToolSetsFile::parse(br#"{"version":1,"sets":[{"tenant":"tenant-m","name":"desk","enabled":true,"version":1,"tools":["list","search","ask","get_evidence"]}]}"#).unwrap();
    let r = crate::rest::router(
        mem_state(McpSettings {
            tool_sets_enabled: true,
            tool_sets_file: Some(Arc::new(file)),
            ..enabled()
        })
        .await,
    );
    let bearer = token_with_sets(
        "tenant-m",
        "reader",
        &["mcp", "query", "evidence_read", "audit_read"],
        Some(&["research", "desk", "audit"]),
    );
    let mut digests = Vec::new();
    for path in ["/mcp", "/mcp/desk", "/mcp/audit"] {
        let reply = rpc_on(&r, path, &bearer, "tools/list", json!({})).await;
        assert_eq!(reply.status, 200);
        let mut bytes = std::str::from_utf8(&reply.bytes).unwrap().to_owned();
        if path == "/mcp/audit" {
            restore_usage_report(&reply, &mut bytes);
        } else {
            restore_ask(&reply, false, &mut bytes);
        }
        digests.push(hex::encode(Sha256::digest(bytes)));
    }
    // Captured without collection policy after question.bytes rose to 32,000
    // and mcp.collections to 64. Only the recovery and report schema changes
    // are undone here. All tool names, annotations and limits stay in scope.
    assert_eq!(
        digests,
        [
            "4824c0df50c144b6eedf33a3e5d8a541e67c37748211f28af5ccd8d925ef72a1",
            "6db98b88863c8eb41b633a886bfca743a369adb85896a66b1539b3cbf2215fde",
            "d1bd98370a0105fb30dbec63e2cf25c012c09dbcfc9524fcd471c089bfb1921d"
        ]
    );
}

#[tokio::test]
async fn set_policy_empty_rule_refuses_every_set() {
    let Some((f, tok)) = set_policy_fixture().await else {
        return;
    };
    let policy = load_set_policy(
        json!({"version":1,"collections":[{"tenant":f.tenant,"collection":f.alpha,"sets":[]}]}),
    )
    .unwrap();
    let (_, r) = replica(&f, policy, "empty").await;
    for (path, total) in [("/mcp", 1), ("/mcp/desk", 0)] {
        let page = rpc_on(
            &r,
            path,
            &tok,
            "tools/call",
            json!({"name":"list","arguments":{"kind":"collections"}}),
        )
        .await;
        assert_eq!(page.body["result"]["structuredContent"]["total"], total);
        assert!(!page.body.to_string().contains("alpha"));
    }
}

#[tokio::test]
async fn set_policy_membership_read_failure_never_widens_the_local_view() {
    let Some((f, _)) = set_policy_fixture().await else {
        return;
    };
    let (state, _) = replica(&f, split_policy(&f.tenant), "membership-unavailable").await;
    state.pg_pool().unwrap().close().await;
    let local = crate::mcp_set_policy::effective(&state, false)
        .await
        .unwrap()
        .unwrap();
    assert!(!local.allows(&f.tenant, "research", &f.alpha, "alpha"));
    assert!(crate::mcp_set_policy::effective(&state, true)
        .await
        .is_err());
    let report = crate::scale_diagnostics::op_scale_report(&state, &f.tenant).await;
    assert_eq!(report.replica_membership.status, "unavailable");
    assert!(report.replica_membership.mcp_set_policy_mismatch.is_none());
}

#[tokio::test]
async fn set_policy_combined_audit_reads_apply_collection_policy_before_paging() {
    let Some(url) = database() else {
        return;
    };
    let tenant = format!("ops-policy-{}", uuid::Uuid::new_v4());
    let settings = load_set_policy(json!({"version":1,"collections":[
        {"tenant":tenant,"collection":"allowed","sets":["audit"]},
        {"tenant":tenant,"collection":"private","sets":["research"]}
    ]}))
    .unwrap();
    let state = AppState::new_with_mcp(
        broker_config(Some(url), &tenant, "ops-policy", 3600),
        settings,
    )
    .await
    .unwrap();
    let router = crate::rest::router(state.clone());
    let pool = state.pg_pool().unwrap();
    for name in ["private", "allowed"] {
        sqlx::query(
            "INSERT INTO collections (tenant_id,id,name,shape_ref,access_level,compartments)
             VALUES ($1,$2,$3,'sample',0,'{}')",
        )
        .bind(&tenant)
        .bind(format!("{tenant}-{name}"))
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO sessions(tenant_id,id,uid,runbook_ref,access_level,compartments)
        VALUES ($1,'s','reader','book@1',0,'{}')",
    )
    .bind(&tenant)
    .execute(pool)
    .await
    .unwrap();
    for (ordinal, name) in [(1, "private"), (2, "allowed")] {
        sqlx::query("INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope)
            VALUES ($1,'s',$2,'reader','sample',ARRAY[$3],'[]',$4)").bind(&tenant).bind(ordinal).bind(name)
            .bind(json!([{"collection":name,"envelope":{"source_ids":[]}}])).execute(pool).await.unwrap();
    }
    // Permission to read the collection does not grant access to the
    // independently classified evidence behind this additional turn.
    sqlx::query(
        "INSERT INTO evidence_artifacts
         (tenant_id,evidence_id,state,manifest,domain_key,logical_result_hash,artifact_hash,
          bytes_len,media_type,kind,access_level,compartments,blob_path)
         VALUES ($1,'sealed','committed','{}','domain','hash','fixture',
                 20,'text/csv','table',3,'{}','fixture')",
    )
    .bind(&tenant)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,
                                   hits,envelope,completion,hierarchy)
         VALUES ($1,'s',4,'reader','sealed question','{allowed}','[]',$2,$3,$4)",
    )
    .bind(&tenant)
    .bind(json!([{"collection":"allowed","envelope":{"source_ids":[]}}]))
    .bind(json!({"text":"sealed answer"}))
    .bind(json!({"layers":[{"evidence_id":"sealed"}]}))
    .execute(pool)
    .await
    .unwrap();
    let token = token_with_sets(&tenant, "auditor", &["mcp", "audit_read"], Some(&["audit"]));
    let read = |name: &str, args: Value| {
        let params = json!({"name":name,"arguments":args});
        let router = router.clone();
        let token = token.clone();
        async move {
            rpc_on(&router, "/mcp/audit", &token, "tools/call", params)
                .await
                .body["result"]
                .clone()
        }
    };
    let hidden = read("trace_answer", json!({"session_id":"s","ordinal":1})).await;
    let absent = read("trace_answer", json!({"session_id":"s","ordinal":3})).await;
    let shown = read("trace_answer", json!({"session_id":"s","ordinal":2})).await;
    assert_eq!(shown["structuredContent"]["question"], "sample");
    let sealed = read("trace_answer", json!({"session_id":"s","ordinal":4})).await;
    assert_eq!(
        sealed["structuredContent"]["collections"],
        json!(["allowed"])
    );
    for field in ["question", "answer"] {
        assert_eq!(sealed["structuredContent"][field]["state"], "withheld");
        assert!(!sealed.to_string().contains(&format!("sealed {field}")));
    }
    let usage = read(
        "usage_report",
        json!({"report":"usage","group_by":"collection","limit":1}),
    )
    .await;
    assert_eq!(
        shown["structuredContent"]["collections"],
        json!(["allowed"])
    );
    assert_eq!(usage["structuredContent"]["items"][0]["key"], "allowed");
    assert!(
        usage["structuredContent"]["next_cursor"].is_null()
            && !hidden.to_string().contains("private"),
        "unexpected continuation {} or hidden trace {}",
        !usage["structuredContent"]["next_cursor"].is_null(),
        hidden.to_string().contains("private")
    );
    assert_eq!(problem_slug(&hidden), problem_slug(&absent));
    assert_eq!(
        hidden["structuredContent"]["detail"],
        absent["structuredContent"]["detail"]
    );
    // Native audit remains governed by its own clearance and retention checks.
    let native = send_at(
        &router,
        "/v1/audit/sessions/s/turns/1",
        "GET",
        Some(&token),
        &[],
        vec![],
    )
    .await;
    assert_eq!(native.status, 200);
    assert_eq!(native.body["collections"], json!(["private"]));
}

const OP_PATH: &str = "/mcp/operator";

#[tokio::test]
async fn operator_set_memory_requires_an_explicit_grant_and_durable_admission() {
    let tenant = "operator-memory";
    let state = AppState::new_with_mcp(
        config(None, tenant, "operator-mem"),
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
    )
    .await
    .unwrap();
    let router = crate::rest::router(state.clone());
    let file = crate::mcp_tool_sets::ToolSetsFile::parse(
        br#"{"version":1,"sets":[{"tenant":"operator-memory","name":"operator","enabled":false}]}"#,
    )
    .unwrap();
    let settings = McpSettings {
        tool_sets_enabled: true,
        tool_sets_file: Some(Arc::new(file)),
        ..enabled()
    };
    assert!(crate::mcp_tool_sets::resolve_configured(&settings, tenant, "operator", true).is_err());
    let read = token_with_sets(
        tenant,
        "alex",
        &["mcp", "audit_read", "query"],
        Some(&["operator"]),
    );
    let listing = rpc_on(&router, OP_PATH, &read, "tools/list", json!({})).await;
    assert_eq!(listing.status, 200);
    assert!(tool_names(&listing).is_empty());
    let args = json!({"name":"status","arguments":{}});
    let denied = rpc_on(&router, OP_PATH, &read, "tools/call", args.clone()).await;
    assert_eq!(problem_slug(&denied.body["result"]), "scope-missing");
    for (scopes, sets) in [
        (vec!["mcp", "ops_read"], None),
        (vec!["ops_read"], Some(vec!["operator"])),
    ] {
        let missing = token_with_sets(tenant, "alex", &scopes, sets.as_deref());
        assert_eq!(
            rpc_on(&router, OP_PATH, &missing, "tools/list", json!({}))
                .await
                .status,
            403
        );
    }
    let ops = token_with_sets(
        tenant,
        "alex",
        &["mcp", "ops_read"],
        Some(&["operator", "research", "audit"]),
    );
    for path in ["/mcp", "/mcp/audit"] {
        assert!(tool_names(&rpc_on(&router, path, &ops, "tools/list", json!({})).await).is_empty());
    }
    let list = rpc_on(&router, OP_PATH, &ops, "tools/list", json!({})).await;
    assert_eq!(
        tool_names(&list),
        [
            "status",
            "attention",
            "list_work",
            "report",
            "explain_problem"
        ]
    );
    for tool in list.body["result"]["tools"].as_array().unwrap() {
        assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        assert_eq!(tool["annotations"]["readOnlyHint"], true);
    }
    for (name, arguments) in [
        ("status", json!({"tenant":"other"})),
        ("status", json!({(OPS_MARKER):true})),
        ("attention", json!({"body":true})),
        ("list_work", json!({"kind":"runs","limit":101})),
        ("list_work", json!({"kind":"approve"})),
        ("report", json!({"kind":"traffic","window":"100y"})),
        ("report", json!({"kind":"raw"})),
        ("explain_problem", json!({"slug":null})),
    ] {
        let reply = rpc_on(
            &router,
            OP_PATH,
            &ops,
            "tools/call",
            json!({"name":name,"arguments":arguments}),
        )
        .await;
        assert_eq!(problem_slug(&reply.body["result"]), "invalid-input");
        assert_ops_projection(&reply.body);
    }
    let refused = rpc_on(&router, OP_PATH, &ops, "tools/call", args).await;
    assert_eq!(
        problem_slug(&refused.body["result"]),
        "mcp-audit-unavailable"
    );
    assert_eq!(
        refused.body["result"]["structuredContent"]["executed"],
        false
    );
    for name in ["approve", "revoke", "enroll", "rollback"] {
        let write = rpc_on(
            &router,
            OP_PATH,
            &ops,
            "tools/call",
            json!({"name":name,"arguments":{}}),
        )
        .await;
        assert_eq!(write.body["error"]["code"], -32602);
    }
    let all = token_with_sets(
        tenant,
        "alex",
        &["mcp", "query", "audit_read", "evidence_read", "ops_read"],
        Some(&["research", "audit", "operator"]),
    );
    for (path, tools) in [
        ("/mcp", crate::mcp_tool_sets::RESEARCH_TOOLS),
        ("/mcp/audit", crate::mcp_tool_sets::AUDIT_TOOLS),
    ] {
        let listed = rpc_on(&router, path, &all, "tools/list", json!({})).await;
        assert_eq!(tool_names(&listed), tools);
    }
}

#[tokio::test]
async fn operator_status_reports_matrix_readiness_apart_from_the_circuit() {
    use crate::test_support::{
        certs::RunPki,
        stubs::{Reply, Stub, Transport},
    };
    let tenant = "operator-matrix";
    let access = munarium_access::AccessCtx::unrestricted("reader", tenant);
    let stub = Stub::start(&RunPki::generate(), Transport::Plaintext).await;
    let mut cfg = config(None, tenant, "operator-matrix");
    cfg.matrix_base_url = Some(stub.url());
    let state = AppState::new_with_mcp(cfg, enabled()).await.unwrap();
    let read = || async {
        crate::mcp_operator::read(&state, &access, "status", &Default::default())
            .await
            .unwrap()["matrix"]
            .clone()
    };
    for (reply, expected) in [
        (Reply::Json(200, json!({"ok":true})), "ready"),
        (
            Reply::Json(503, json!({"ok":false,"status":"draining"})),
            "not_ready",
        ),
        (Reply::Json(502, json!({"detail":OPS_MARKER})), "unknown"),
    ] {
        stub.set("GET", "/readyz", reply);
        let matrix = read().await;
        assert_eq!(
            matrix,
            json!({"state":expected,"query":expected,"control":expected,
                "circuit":"closed","consecutive_failures":0})
        );
        assert_ops_projection(&matrix);
    }
    // An open circuit says nothing about Matrix, and reading readiness
    // neither closes the circuit nor counts as a failure.
    for _ in 0..5 {
        state.matrix.breaker.record_failure();
    }
    stub.set("GET", "/readyz", Reply::Json(200, json!({"ok":true})));
    assert_eq!(
        read().await,
        json!({"state":"ready","query":"ready","control":"ready",
            "circuit":"open","consecutive_failures":5})
    );
    assert!(stub.seen().iter().all(|call| call.path == "/readyz"));

    // Separate addresses: the worse answer decides, and each keeps its own state.
    let pki = RunPki::generate();
    let control = Stub::start(&pki, Transport::Plaintext).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let silent_url = format!("http://{}", listener.local_addr().unwrap());
    let silent = tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            open.push(stream);
        }
    });
    let refused = Reply::Json(503, json!({"ok":false,"status":"store not ready"}));
    let ready = Reply::Json(200, json!({"ok":true}));
    stub.set("GET", "/readyz", ready.clone());
    for (answer, query_url, expected) in [
        (
            refused.clone(),
            Some(silent_url.clone()),
            ["not_ready", "unknown", "not_ready"],
        ),
        (
            refused,
            Some(stub.url()),
            ["not_ready", "ready", "not_ready"],
        ),
        (
            ready.clone(),
            Some(silent_url),
            ["unknown", "unknown", "ready"],
        ),
        (ready, None, ["ready", "not_configured", "ready"]),
    ] {
        control.set("GET", "/readyz", answer);
        let mut cfg = config(None, tenant, "operator-split-matrix");
        cfg.matrix_management = crate::matrix_mgmt::Settings::from_lookup(&cfg.outbound, |key| {
            (key == "MUNARIUM_MATRIX_CONTROL_URL").then(|| control.url())
        })
        .unwrap();
        cfg.matrix_base_url = query_url;
        let state = AppState::new_with_mcp(cfg, enabled()).await.unwrap();
        let status = crate::mcp_operator::read(&state, &access, "status", &Default::default())
            .await
            .unwrap();
        let [overall, query, control] = expected;
        assert_eq!(
            status["matrix"],
            json!({"state":overall,"query":query,"control":control,
                "circuit":"closed","consecutive_failures":0})
        );
    }
    silent.abort();

    let state = AppState::new_with_mcp(config(None, tenant, "operator-no-matrix"), enabled())
        .await
        .unwrap();
    let status = crate::mcp_operator::read(&state, &access, "status", &Default::default())
        .await
        .unwrap();
    assert_eq!(status["matrix"], json!({"state":"not_configured"}));
}

#[tokio::test]
async fn operator_set_issue_is_management_only_on_both_transports() {
    use munarium_proto::mmp::v1::admin_service_server::AdminService as _;
    let state = AppState::new_with_mcp(broker_config(None, "ops-issue", "ops", 3600), enabled())
        .await
        .unwrap();
    let router = crate::rest::router(state.clone());
    let body=json!({"uid":"alex","scopes":["mcp","ops_read"],"mcp_sets":["operator"],"access_level":0,"ttl_secs":90}).to_string();
    assert_eq!(issue_raw(&router, RW, body.clone()).await.0, 403);
    let (code, data) = issue_raw(&router, MGMT, body.clone()).await;
    assert_eq!(code, 200);
    let token = data["token"].as_str().unwrap();
    assert_ne!(issue_raw(&router, token, body.clone()).await.0, 200);
    let svc = crate::grpc_platform::AdminSvc { state };
    let request = |credential: &str| {
        let mut req = grpc_issue_request(credential, 90);
        req.get_mut().scopes = vec!["mcp".into(), "ops_read".into()];
        req.get_mut().mcp_sets = vec!["operator".into()];
        req
    };
    assert!(svc.issue_access_token(request(RW)).await.is_err());
    let mut disabled = broker_config(None, "ops-issue", "disabled", 3600);
    disabled.auth = AuthMode::Disabled;
    let state = AppState::new_with_mcp(disabled, McpSettings::default())
        .await
        .unwrap();
    let (code, problem) = issue_raw(&crate::rest::router(state.clone()), MGMT, body).await;
    assert_eq!(code, 403);
    assert!(problem["detail"]
        .as_str()
        .unwrap()
        .contains("requested scope requires a management credential"));
    let disabled = crate::grpc_platform::AdminSvc { state };
    let error = disabled
        .issue_access_token(request(MGMT))
        .await
        .unwrap_err();
    assert_eq!(error.code(), tonic::Code::PermissionDenied);
    assert!(error
        .message()
        .contains("requested scope requires a management credential"));
    let issued = svc
        .issue_access_token(request(MGMT))
        .await
        .unwrap()
        .into_inner();
    for raw in [token, &issued.token] {
        let claims = munarium_access::verify(SECRET, raw).unwrap();
        assert_eq!(claims.scopes, ["mcp", "ops_read"]);
        assert_eq!(claims.mcp_sets.unwrap(), ["operator"]);
        assert_eq!(claims.exp - claims.iat, 90);
    }
}

const OPS_MARKER: &str = "fictional-question fictional-username fictional-secret";

fn assert_ops_projection(value: &Value) {
    let body = value.to_string();
    assert!(body.len() <= 256 * 1024);
    for part in OPS_MARKER.split_whitespace() {
        assert!(
            !body.contains(part),
            "operations projection contained fixture text"
        );
    }
}

async fn seed_ops_records(pool: &sqlx::PgPool, tenant: &str) {
    for statement in [
        "INSERT INTO runbook_runs(tenant_id,id,runbook_ref,state,created_at)
         VALUES ($1,'r1',$2,'awaiting_approval',now()),($1,'r2',$2,'failed',now()-interval '1 hour')",
        "INSERT INTO index_build_jobs(tenant_id,job_id,kind,scope_kind,scope_id,requested_by,state,error)
         VALUES ($1,'b1','backfill','collection',$2,$2,'failed',$2)",
        "INSERT INTO command_receipts(tenant_id,key,operation,request_hash,state)
         VALUES ($1,$2,$2,'fixture','unresolved')",
        "INSERT INTO mcp_operations(tenant_id,uid,tool,key_id,expires_at,args_digest,invocation_id,state,deadline_at,problem_type)
         VALUES ($1,$2,'ask','k',now()+interval '1 hour','digest',$2,'pending',now()-interval '1 minute',$2)",
        "INSERT INTO interactions(tenant_id,id,uid,plane,method,request,response,status,latency_ms)
         VALUES ($1,'i1',$2,'rest',$2,to_jsonb($2::text),to_jsonb($2::text),500,132417)",
        "INSERT INTO inference_attempts(tenant_id,attempt_id,purpose,stage,provider_config,model,caller,estimate_units,outcome,reason)
         VALUES ($1,'a1','serving','embed',$2,$2,$2,1,'failed',$2)",
        "INSERT INTO sessions(tenant_id,id,uid,runbook_ref,access_level,compartments)
         VALUES ($1,'s1',$2,$2,0,'{}')",
    ] {
        sqlx::query(statement).bind(tenant).bind(OPS_MARKER).execute(pool).await.unwrap();
    }
    sqlx::query("INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion,hierarchy)
        VALUES ($1,'s1',1,$2,$2,ARRAY[$2],$3,'[]',$4,$5)")
        .bind(tenant).bind(OPS_MARKER).bind(json!([{"text":OPS_MARKER}])).bind(json!({"text":OPS_MARKER}))
        .bind(json!({"profile":OPS_MARKER,"intent_explicit":true,"completeness_available":false,"conflicts_policy":"disclose",
            "layers":[{"layer":OPS_MARKER,"role":"supporting","requirement":"optional","block":"refusal",
            "refusal_code":OPS_MARKER,"supports_completeness":false,"elapsed_ms":3}]}))
        .execute(pool).await.unwrap();
}

#[tokio::test]
async fn operator_set_pg_counts_policy_hidden_builds_without_naming_collections() {
    let Some(url) = database() else {
        return;
    };
    let tenant = format!("ops-totals-{}", uuid::Uuid::new_v4());
    let settings = load_set_policy(json!({"version":1,"collections":[
        {"tenant":tenant,"collection":"sealed-archive","sets":[]},
        {"tenant":tenant,"collection":"open-archive","sets":["operator"]}
    ]}))
    .unwrap();
    let state = AppState::new_with_mcp(
        broker_config(Some(url), &tenant, "ops-totals", 3600),
        settings,
    )
    .await
    .unwrap();
    let pool = state.pg_pool().unwrap();
    for owner in [&tenant, &format!("{tenant}-elsewhere")] {
        sqlx::query(
            "INSERT INTO collections (tenant_id,id,name,shape_ref,access_level,compartments)
             VALUES ($1,'sealed-id','sealed-archive','sample',0,'{}'),
                    ($1,'open-id','open-archive','sample',0,'{}')",
        )
        .bind(owner)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO index_build_jobs(tenant_id,job_id,kind,scope_kind,scope_id,requested_by,state,updated_at)
             VALUES ($1,'b1','backfill','collection','sealed-id',$2,'failed',now()),
                    ($1,'b2','backfill','collection','open-id',$2,'failed',now())",
        )
        .bind(owner)
        .bind(OPS_MARKER)
        .execute(pool)
        .await
        .unwrap();
    }
    let router = crate::rest::router(state);
    let ops = token_with_sets(&tenant, "reader", &["mcp", "ops_read"], Some(&["operator"]));
    for (name, args) in [
        ("attention", json!({})),
        ("list_work", json!({"kind":"builds"})),
    ] {
        let reply = rpc_on(
            &router,
            OP_PATH,
            &ops,
            "tools/call",
            json!({"name":name,"arguments":args}),
        )
        .await;
        assert_ops_projection(&reply.body);
        for marker in ["sealed-archive", "sealed-id", "open-archive", "open-id"] {
            assert!(!reply.body.to_string().contains(marker));
        }
        let items = reply.body["result"]["structuredContent"]["items"]
            .as_array()
            .unwrap();
        if name == "attention" {
            assert!(items
                .iter()
                .any(|v| v["check"] == "failed_builds_24h" && v["count"] == 2));
        } else {
            assert_eq!(items.len(), 1);
            assert_eq!(items[0]["state"], "failed");
            assert_eq!(items[0]["count"], 2);
        }
    }
}

#[tokio::test]
async fn operator_set_pg_pages_unknown_work_across_equal_times() {
    let Some(url) = database() else {
        return;
    };
    let tenant = format!("ops-ties-{}", uuid::Uuid::new_v4());
    let state = AppState::new_with_mcp(
        broker_config(Some(url), &tenant, "ops-ties", 3600),
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
    )
    .await
    .unwrap();
    let pool = state.pg_pool().unwrap();
    sqlx::query(
        "INSERT INTO command_receipts(tenant_id,key,operation,request_hash,state,created_at)
         VALUES ($1,'a',$2,'fixture','unresolved','2026-01-02'),
                ($1,'b',$2,'fixture','unresolved','2026-01-02'),
                ($1,'c',$2,'fixture','unresolved','2026-01-01')",
    )
    .bind(&tenant)
    .bind(OPS_MARKER)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO mcp_operations(tenant_id,uid,tool,key_id,expires_at,args_digest,invocation_id,state,deadline_at,created_at)
         SELECT $1,$2,'ask',k,now()+interval '1 hour','digest',k,status,now()+delta,'2026-01-02'
         FROM (VALUES ('a','unknown',interval '-1 minute'),('b','pending',interval '-1 minute'),
                      ('c','pending',interval '1 hour')) AS fixtures(k,status,delta)",
    )
    .bind(&tenant)
    .bind(OPS_MARKER)
    .execute(pool)
    .await
    .unwrap();
    let router = crate::rest::router(state);
    let ops = token_with_sets(&tenant, "reader", &["mcp", "ops_read"], Some(&["operator"]));
    let mut args = json!({"kind":"unknown","limit":1});
    for (label, count, more) in [
        ("unresolved", 2, true),
        ("unknown", 2, true),
        ("unresolved", 1, false),
    ] {
        let reply = rpc_on(
            &router,
            OP_PATH,
            &ops,
            "tools/call",
            json!({"name":"list_work","arguments":args}),
        )
        .await;
        assert_ops_projection(&reply.body);
        let page = &reply.body["result"]["structuredContent"];
        assert_eq!(page["items"].as_array().unwrap().len(), 1);
        assert_eq!(page["items"][0]["state"], label);
        assert_eq!(page["items"][0]["count"], count);
        assert_eq!(page["next_cursor"].is_string(), more);
        args["cursor"] = page["next_cursor"].clone();
    }
}

#[tokio::test]
async fn lifecycle_heartbeat_preserves_policy_and_expires_after_drain() {
    use crate::replica_fleet::{beat, live_replicas, vocabulary_obstacle, HEARTBEAT_INTERVAL};
    use std::time::Duration;
    // Starting listeners checks active quotas across the database. This
    // replica must not inherit another test's operator requirements.
    let Some((_db, isolated)) = crate::datastore_jobs::drain_tests::isolated_postgres().await
    else {
        return;
    };
    let url = isolated.database_url.expect("isolated PostgreSQL database");
    let tenant = format!("heartbeat-{}", uuid::Uuid::new_v4().simple());
    let settings = McpSettings {
        generation: policy(&tenant, Some("library"), Some(100_000), Some(1_000_000)),
        tool_sets_file: Some(Arc::new(crate::mcp_tool_sets::ToolSetsFile::parse(
            br#"{"version":1,"sets":[{"tenant":"tenant-m","name":"research","enabled":false}]}"#
        ).unwrap())),
        ..split_policy(&tenant)
    };
    let mut cfg = config(Some(url.clone()), &tenant, "configured");
    cfg.matrix_base_url = Some("https://matrix.example".into());
    let state = AppState::new_with_mcp(cfg, settings).await.unwrap();
    state.fleet.set_environment(&tenant);
    let pool = state.pg_pool().unwrap();
    let mut tasks = crate::Planes::new();
    let shutdown = crate::lifecycle::tests::listeners()
        .start(&state, &mut tasks, None, None)
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(5), async {
        while vocabulary_obstacle(&state.fleet, pool)
            .await
            .unwrap()
            .is_some()
        {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    let live = live_replicas(&state).await.unwrap();
    assert_eq!(live.len(), 1);
    let mine = &live[0];
    assert!(mine.capabilities.iter().any(|c| c == "indexed-vocabulary"));
    let settings = &state.mcp.settings;
    assert_eq!(
        mine.mcp_generation_policy_sha256.as_deref().unwrap(),
        settings.generation.digest().unwrap()
    );
    assert_eq!(
        mine.mcp_tool_sets_file_sha256.as_deref().unwrap(),
        settings.tool_sets_file.as_ref().unwrap().digest()
    );
    assert_eq!(
        mine.mcp_set_policy_sha256.as_ref().unwrap(),
        &settings.set_policy.as_ref().unwrap().digest
    );

    shutdown.request();
    assert!(!crate::drain(&state, tasks, shutdown).await);
    let next = AppState::new_with_mcp(config(Some(url), &tenant, "default"), enabled())
        .await
        .unwrap();
    next.fleet.set_environment(&tenant);
    beat(&next).await.unwrap();
    let access = munarium_access::AccessCtx::unrestricted("reader", &tenant);
    let status = crate::mcp_operator::read(&state, &access, "status", &Default::default())
        .await
        .unwrap();
    assert_eq!(status["server"]["state"], "not_ready");
    for field in [
        "set_policy_mismatch",
        "tool_sets_mismatch",
        "generation_policy_mismatch",
    ] {
        assert_eq!(status["replicas"][field], true, "{field}");
    }
    // No service answers at this reserved name.
    assert_eq!(
        status["matrix"],
        json!({"state":"unknown","query":"unknown","control":"unknown",
            "circuit":"closed","consecutive_failures":0})
    );

    // The old state signed off after its workers stopped. Keep it alive past
    // a renewal: a detached heartbeat would bring it back.
    for wait in [Duration::ZERO, HEARTBEAT_INTERVAL + Duration::from_secs(1)] {
        tokio::time::sleep(wait).await;
        let live = live_replicas(&next).await.unwrap();
        assert_eq!(live.len(), 1, "{live:?}");
        assert_eq!(live[0].replica_id, next.fleet.replica_id);
        assert_eq!(vocabulary_obstacle(&next.fleet, pool).await.unwrap(), None);
    }
    assert!(vocabulary_obstacle(&state.fleet, pool)
        .await
        .unwrap()
        .is_some());
}

#[tokio::test]
async fn operator_set_pg_projects_only_tenant_counts_and_times() {
    let Some(url) = database() else {
        return;
    };
    let tenant = format!("ops-{}", uuid::Uuid::new_v4());
    let state = AppState::new_with_mcp(
        broker_config(Some(url), &tenant, "ops", 3600),
        McpSettings {
            tool_sets_enabled: true,
            ..enabled()
        },
    )
    .await
    .unwrap();
    let pool = state.pg_pool().unwrap();
    seed_ops_records(pool, &tenant).await;
    seed_ops_records(pool, &format!("{tenant}-elsewhere")).await;
    let router = crate::rest::router(state.clone());
    let (code,data)=issue_raw(&router,MGMT,json!({"uid":OPS_MARKER,"scopes":["mcp","ops_read"],"mcp_sets":["operator"],"access_level":0,"ttl_secs":300}).to_string()).await;
    assert_eq!(code, 200);
    let ops = data["token"].as_str().unwrap();
    let claims = munarium_access::verify(SECRET, ops).unwrap();
    let expired = aged(&claims, 31);
    let status_call = json!({"name":"status","arguments":{}});
    assert!(matches!(
        munarium_access::verify(SECRET, &expired),
        Err(munarium_access::AccessError::Expired)
    ));
    let refused = rpc_on(
        &router,
        OP_PATH,
        &expired,
        "tools/call",
        status_call.clone(),
    )
    .await;
    assert_eq!(refused.status, 401);
    assert!(refused.body["type"]
        .as_str()
        .unwrap()
        .ends_with("/token-expired"));
    let call = |name: &str, args: Value| {
        let params = json!({"name":name,"arguments":args});
        let router = router.clone();
        async move {
            let reply = rpc_on(&router, OP_PATH, ops, "tools/call", params).await;
            assert_eq!(reply.status, 200);
            assert_ops_projection(&reply.body);
            assert_eq!(reply.body["result"]["isError"], false);
            reply.body["result"]["structuredContent"].clone()
        }
    };
    let status = call("status", json!({})).await;
    assert_eq!(status["server"]["state"], "ready");
    assert_eq!(status["matrix"]["state"], "not_configured");
    assert_eq!(status["inference"]["state"], "not_configured");
    // The configuration record cannot be parsed. No network request is made.
    sqlx::query("INSERT INTO provider_configs(tenant_id,name,yaml) VALUES ($1,$2,$2)")
        .bind(&tenant)
        .bind(OPS_MARKER)
        .execute(pool)
        .await
        .unwrap();
    let incomplete = call("status", json!({})).await;
    assert_eq!(incomplete["inference"]["state"], "unknown");
    assert_eq!(incomplete["inference"]["unknown"], 1);
    let attention = call("attention", json!({})).await;
    for key in [
        "runs_awaiting_approval",
        "failed_builds_24h",
        "unresolved_commands",
    ] {
        assert!(attention["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["check"] == key && item["count"] == 1));
    }
    let page = call("list_work", json!({"kind":"runs","limit":1})).await;
    assert_eq!(
        page["items"],
        json!([{"at":page["items"][0]["at"],"state":"awaiting_approval","count":1}])
    );
    let cursor = page["next_cursor"].as_str().unwrap();
    let second = call("list_work", json!({"kind":"runs","cursor":cursor})).await;
    assert_eq!(second["items"].as_array().unwrap().len(), 1);
    assert_eq!(second["items"][0]["state"], "failed");
    assert!(second["next_cursor"].is_null());
    for caller in [
        ops,
        &token_with_sets(&tenant, "bob", &["mcp", "ops_read"], Some(&["operator"])),
    ] {
        let kind = if caller == ops { "builds" } else { "runs" };
        let refused = rpc_on(
            &router,
            OP_PATH,
            caller,
            "tools/call",
            json!({"name":"list_work","arguments":{"kind":kind,"cursor":cursor}}),
        )
        .await;
        assert_eq!(problem_slug(&refused.body["result"]), "invalid-input");
        assert_ops_projection(&refused.body);
    }
    let builds = call("list_work", json!({"kind":"builds"})).await;
    assert_eq!(builds["items"].as_array().unwrap().len(), 1);
    assert_eq!(builds["items"][0]["state"], "failed");
    let pending = call("list_work", json!({"kind":"unknown"})).await;
    assert_eq!(pending["items"].as_array().unwrap().len(), 2);
    for (kind, key) in [
        ("traffic", "errors_5xx"),
        ("inference", "attempts"),
        ("evidence", "refusals"),
    ] {
        let report = call("report", json!({"kind":kind,"window":"1h"})).await;
        assert_eq!(report["state"], "observed", "{kind}");
        assert_eq!(
            report["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|row| row[key].as_i64().unwrap())
                .sum::<i64>(),
            1,
            "{kind}"
        );
    }
    // Refused cursor requests are also recorded as errors. Identify the
    // fixture by its unique elapsed time and count only that endpoint.
    let endpoint = call("report", json!({"kind":"endpoints","window":"1h"})).await;
    let rows: Vec<_> = endpoint["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["avg_ms"] == 132417.0)
        .collect();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["requests"], 1);
    assert_eq!(rows[0]["errors"], 1);
    let problem = call("explain_problem", json!({"slug":"storage-error"})).await;
    assert_eq!(problem["explanation"], "backend failure.");
    assert_eq!(
        call("explain_problem", json!({"slug":OPS_MARKER})).await,
        json!({"state":"unknown"})
    );
    let recorded: i64=sqlx::query_scalar("SELECT count(DISTINCT tool) FROM mcp_invocations WHERE tenant_id=$1 AND tool_set='operator' AND outcome='completed' AND dispatched_at IS NOT NULL")
        .bind(&tenant).fetch_one(pool).await.unwrap();
    assert_eq!(recorded, 5);
    for enabled in [false, true] {
        crate::mcp_tool_sets::set_builtin_enabled(
            &state,
            &tenant,
            "operator",
            enabled,
            "manager",
            Some("review"),
        )
        .await
        .unwrap();
        let listing = rpc_on(&router, OP_PATH, ops, "tools/list", json!({})).await;
        assert_eq!(listing.status, if enabled { 200 } else { 404 });
    }
    crate::reports_api::op_revoke_token(&state, &tenant, claims.jti.clone())
        .await
        .unwrap();
    let revoked = rpc_on(&router, OP_PATH, ops, "tools/call", status_call.clone()).await;
    assert_eq!(revoked.status, 401);
    assert!(revoked.body["type"]
        .as_str()
        .unwrap()
        .ends_with("/token-revoked"));

    // Admission itself must fail closed on a database outage. A source lost
    // after admission must never be mistaken for an empty or healthy source.
    let live = token_with_sets(&tenant, "alex", &["mcp", "ops_read"], Some(&["operator"]));
    let access = munarium_access::AccessCtx::from(munarium_access::verify(SECRET, &live).unwrap());
    pool.close().await;
    let denied = rpc_on(&router, OP_PATH, &live, "tools/call", status_call).await;
    assert!(denied.status >= 500);
    for (tool, args) in [
        ("status", json!({})),
        ("attention", json!({})),
        ("report", json!({"kind":"traffic"})),
        ("list_work", json!({"kind":"runs"})),
    ] {
        let projection =
            crate::mcp_operator::read(&state, &access, tool, args.as_object().unwrap())
                .await
                .unwrap();
        assert_ops_projection(&projection);
        if tool == "status" {
            for key in ["server", "replicas", "inference"] {
                assert_eq!(projection[key]["state"], "unknown");
            }
        } else {
            assert_eq!(projection["state"], "unknown");
        }
    }
}
