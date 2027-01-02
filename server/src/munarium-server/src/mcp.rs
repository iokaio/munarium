// SPDX-License-Identifier: Apache-2.0
//! The opt-in MCP endpoint (ClearView A1–A9, `docs/design/mcp-analysis.md`;
//! operator guide `docs/ops/mcp.md`).
//!
//! **Off by default.** With `MUNARIUM_MCP` unset or `disabled` no `/mcp` route
//! is registered (the path answers the router's ordinary 404), no listener,
//! task or outbound call exists, and no MCP table is read or written. The
//! switch is read once at startup.
//!
//! When enabled, `POST /mcp` on the existing REST listener speaks JSON-RPC
//! over Streamable HTTP with unary `application/json` responses only (no SSE,
//! no MCP session id), in two protocol revisions (A3):
//!
//! - `2026-07-28`: stateless requests carrying their version and client
//!   metadata under `params._meta`, validated against the
//!   `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name` headers;
//!   `server/discover`, `tools/list`, `tools/call`.
//! - `2025-11-25`: the `initialize` handshake, `notifications/initialized`,
//!   `ping`, then `tools/list` and `tools/call` under that revision's header.
//!
//! Every request is admitted on the REST plane's R7 ordinary pool AND the MCP
//! concurrency bound before its body is read, then authenticated: a
//! tenant-bound capability JWT carrying `mcp` (A1). Static role credentials
//! are refused even where they could call the native operation. The tool
//! table, its authority, the durable audit admission (A6) and the recovery
//! contract (§5.3) live in `mcp_tools`; the stores in `mcp_store`; the
//! generation allowances (A2/A8/A9) in `mcp_generation`.

use crate::error::{ApiError, CustomError};
use crate::mcp_tool_sets::{self, ResolveError, ResolvedToolSet, ToolSetsFile};
use crate::settings::{MCP_TOOL_SETS, MCP_TOOL_SETS_FILE};
use crate::state::{AppState, Principal};
use axum::body::Body;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{json, Map, Value};
use std::sync::Arc;

/// The modern revision (stateless, `server/discover`).
pub const MODERN: &str = "2026-07-28";
/// The legacy revision (`initialize` handshake).
pub const LEGACY: &str = "2025-11-25";
/// Every revision this profile serves, newest first.
pub const SUPPORTED: &[&str] = &[MODERN, LEGACY];

/// `params._meta` keys of the modern revision.
const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CLIENT_CAPS: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// JSON-RPC and MCP error codes.
const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
pub(crate) const INVALID_PARAMS: i64 = -32602;
const HEADER_MISMATCH: i64 = -32020;
const UNSUPPORTED_VERSION: i64 = -32022;

// ---------------------------------------------------------------------------
// settings
// ---------------------------------------------------------------------------

/// Whether new keyed work may start (`MUNARIUM_MCP_EXECUTION`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Execution {
    /// Every enabled form is listed and callable.
    Enabled,
    /// Search, ask and close_session offer receipt recovery (§5.3).
    /// List, get_session and get_evidence stay available.
    RecoveryOnly,
}

/// The validated MCP settings. Read once at startup, like the console login.
#[derive(Debug, Clone)]
pub struct McpSettings {
    /// `MUNARIUM_MCP`: `disabled` (default) or `enabled`.
    pub enabled: bool,
    /// Enables named sets and per-tenant enablement.
    pub tool_sets_enabled: bool,
    #[cfg(feature = "code-mode")]
    pub(crate) compute: Option<crate::mcp_compute::Connection>,
    /// When present, the file is the exclusive source for configured sets.
    pub tool_sets_file: Option<Arc<ToolSetsFile>>,
    /// `MUNARIUM_MCP_ALLOWED_ORIGINS`: exact `Origin` values accepted when a
    /// request carries one. Empty: any request WITH an `Origin` is refused,
    /// and server-side agents (which send none) are unaffected.
    pub allowed_origins: Vec<String>,
    /// `MUNARIUM_MCP_MAX_CONCURRENCY`: MCP requests in flight per replica,
    /// inside the REST plane's ordinary pool. 0 (default) resolves to half
    /// the ordinary pool, at least 1, at startup.
    pub max_concurrency: usize,
    /// `MUNARIUM_MCP_PAID_TOOLS`: `disabled` (default) omits the execution
    /// form of the generating tool (`ask`).
    pub paid_tools: bool,
    /// `MUNARIUM_MCP_EXECUTION`: `enabled` (default) or `recovery-only`.
    pub execution: Execution,
    /// `MUNARIUM_MCP_RESULT_MAX_BYTES`: the whole serialized response.
    pub result_max_bytes: usize,
    /// `MUNARIUM_MCP_INPUT_MAX_BYTES`: the request body.
    pub input_max_bytes: usize,
    /// `MUNARIUM_MCP_AUDIT_DEADLINE_MS`: how long an admission waits for the
    /// durable store's commit acknowledgment before refusing (A6).
    pub audit_deadline_ms: u64,
    /// `MUNARIUM_MCP_CALL_DEADLINE_SECS`: the bound on one admitted tool's
    /// execution; a keyed outcome still missing after it is `unknown`.
    pub call_deadline_secs: u64,
    /// `MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS`: the longest an operation key may
    /// live, measured on the shared store clock at claim time.
    pub key_max_validity_secs: u64,
    /// `MUNARIUM_MCP_GENERATION_POLICY`: the trusted collection/index
    /// generation policy (A2/A8), a JSON file. Absent: no scope may generate.
    pub generation: crate::mcp_generation::GenerationPolicy,
    pub(crate) set_policy: Option<Arc<crate::mcp_set_policy::Policy>>,
    /// `MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS`: the time limit of the
    /// exact totals query behind `/admin/mcp/whole-table-reads`.
    pub whole_table_reads_timeout_secs: u64,
}

pub const DEFAULT_RESULT_MAX_BYTES: usize =
    munarium_limits::Limit::McpOutput.default_value() as usize;
pub const DEFAULT_INPUT_MAX_BYTES: usize =
    munarium_limits::Limit::McpInput.default_value() as usize;
pub const DEFAULT_AUDIT_DEADLINE_MS: u64 = 2_000;
pub const DEFAULT_CALL_DEADLINE_SECS: u64 = 300;
pub const DEFAULT_KEY_MAX_VALIDITY_SECS: u64 = 86_400;
/// Over three times the four seconds measured for one million recorded reads, and
/// half of the 30 seconds that other work waits for a pooled connection.
pub const DEFAULT_WHOLE_TABLE_READS_TIMEOUT_SECS: u64 =
    munarium_limits::Limit::WholeTableTimeout.default_value();

impl Default for McpSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            tool_sets_enabled: false,
            #[cfg(feature = "code-mode")]
            compute: None,
            tool_sets_file: None,
            allowed_origins: Vec::new(),
            max_concurrency: munarium_limits::Limit::McpRequests.default_value() as usize,
            paid_tools: false,
            execution: Execution::Enabled,
            result_max_bytes: DEFAULT_RESULT_MAX_BYTES,
            input_max_bytes: DEFAULT_INPUT_MAX_BYTES,
            audit_deadline_ms: DEFAULT_AUDIT_DEADLINE_MS,
            call_deadline_secs: DEFAULT_CALL_DEADLINE_SECS,
            key_max_validity_secs: DEFAULT_KEY_MAX_VALIDITY_SECS,
            generation: Default::default(),
            set_policy: None,
            whole_table_reads_timeout_secs: DEFAULT_WHOLE_TABLE_READS_TIMEOUT_SECS,
        }
    }
}

impl McpSettings {
    /// The request memory that every tool call holds for its result.
    pub(crate) fn reserved(&self) -> usize {
        match self.result_max_bytes {
            0..=crate::body_budget::SMALL => 0,
            bytes => bytes,
        }
    }

    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|k| std::env::var(k).ok())
    }

    /// Every value is validated whether or not the endpoint is enabled, so a
    /// typo is found before the switch is turned on, not after.
    pub fn from_lookup(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |k: &str| {
            lookup(k)
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let switch = |k: &str, default: bool| -> Result<bool, String> {
            match get(k).as_deref() {
                None => Ok(default),
                Some("enabled") => Ok(true),
                Some("disabled") => Ok(false),
                Some(other) => Err(format!("{k} must be enabled or disabled, got '{other}'")),
            }
        };
        let number = |k: &str, default: u64, min: u64, max: u64| -> Result<u64, String> {
            match get(k) {
                None => Ok(default),
                Some(v) => {
                    let n: u64 = v
                        .parse()
                        .map_err(|e| format!("{k}: '{v}' is not a whole number: {e}"))?;
                    if n < min || n > max {
                        return Err(format!("{k} must be between {min} and {max}, got {n}"));
                    }
                    Ok(n)
                }
            }
        };
        let bounded = |key: &str, id: munarium_limits::Limit| -> Result<usize, String> {
            let value = number(key, id.default_value(), 0, u64::MAX)?;
            id.check(value).map_err(|e| format!("{key}: {e}"))?;
            Ok(value as usize)
        };
        let execution = match get("MUNARIUM_MCP_EXECUTION").as_deref() {
            None | Some("enabled") => Execution::Enabled,
            Some("recovery-only") => Execution::RecoveryOnly,
            Some(other) => {
                return Err(format!(
                    "MUNARIUM_MCP_EXECUTION must be enabled or recovery-only, got '{other}'"
                ))
            }
        };
        let allowed_origins = get("MUNARIUM_MCP_ALLOWED_ORIGINS")
            .map(|v| {
                v.split(',')
                    .map(|o| o.trim().to_string())
                    .filter(|o| !o.is_empty())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for o in &allowed_origins {
            if !(o.starts_with("https://") || o.starts_with("http://")) || o.ends_with('/') {
                return Err(format!(
                    "MUNARIUM_MCP_ALLOWED_ORIGINS entries are exact origins like \
                     https://agent.example.com (scheme and host, no path), got '{o}'"
                ));
            }
        }
        let setting = crate::settings::MCP_SET_POLICY.name;
        let set_policy = get(setting)
            .map(|path| {
                let bytes = std::fs::read(&path)
                    .map_err(|e| format!("{setting}: cannot read '{path}': {e}"))?;
                crate::mcp_set_policy::Policy::parse(&bytes)
                    .map(Arc::new)
                    .map_err(|e| format!("{setting}: {e}"))
            })
            .transpose()?;
        let generation = match get("MUNARIUM_MCP_GENERATION_POLICY") {
            None => crate::mcp_generation::GenerationPolicy::default(),
            Some(path) => {
                let text = std::fs::read_to_string(&path).map_err(|e| {
                    format!("MUNARIUM_MCP_GENERATION_POLICY: cannot read '{path}': {e}")
                })?;
                crate::mcp_generation::GenerationPolicy::parse(&text)
                    .map_err(|e| format!("MUNARIUM_MCP_GENERATION_POLICY: {e}"))?
            }
        };
        let tool_sets_enabled = switch(MCP_TOOL_SETS.name, MCP_TOOL_SETS.default == "enabled")?;
        let tool_sets_file = match get(MCP_TOOL_SETS_FILE.name) {
            None => None,
            Some(path) => {
                let setting = MCP_TOOL_SETS_FILE.name;
                let bytes = std::fs::read(&path)
                    .map_err(|error| format!("{setting}: cannot read {path}: {error}"))?;
                let file =
                    ToolSetsFile::parse(&bytes).map_err(|error| format!("{setting}: {error}"))?;
                #[cfg(feature = "code-mode")]
                let file = {
                    let mut file = file;
                    file.path = Some(path.into());
                    file
                };
                Some(Arc::new(file))
            }
        };
        let s = Self {
            enabled: switch("MUNARIUM_MCP", false)?,
            tool_sets_enabled,
            #[cfg(feature = "code-mode")]
            compute: crate::mcp_compute::Connection::from_lookup(get)?,
            tool_sets_file,
            allowed_origins,
            max_concurrency: bounded(
                "MUNARIUM_MCP_MAX_CONCURRENCY",
                munarium_limits::Limit::McpRequests,
            )?,
            paid_tools: switch("MUNARIUM_MCP_PAID_TOOLS", false)?,
            execution,
            result_max_bytes: bounded(
                "MUNARIUM_MCP_RESULT_MAX_BYTES",
                munarium_limits::Limit::McpOutput,
            )?,
            input_max_bytes: bounded(
                "MUNARIUM_MCP_INPUT_MAX_BYTES",
                munarium_limits::Limit::McpInput,
            )?,
            audit_deadline_ms: number(
                "MUNARIUM_MCP_AUDIT_DEADLINE_MS",
                DEFAULT_AUDIT_DEADLINE_MS,
                50,
                60_000,
            )?,
            call_deadline_secs: number(
                "MUNARIUM_MCP_CALL_DEADLINE_SECS",
                DEFAULT_CALL_DEADLINE_SECS,
                1,
                3_600,
            )?,
            key_max_validity_secs: number(
                "MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS",
                DEFAULT_KEY_MAX_VALIDITY_SECS,
                60,
                7 * 86_400,
            )?,
            generation,
            set_policy,
            whole_table_reads_timeout_secs: bounded(
                "MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS",
                munarium_limits::Limit::WholeTableTimeout,
            )? as u64,
        };
        #[cfg(feature = "code-mode")]
        crate::mcp_compute::check_reply_size(&s)?;
        if s.key_max_validity_secs <= s.call_deadline_secs {
            return Err(format!(
                "MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS ({}) must exceed \
                 MUNARIUM_MCP_CALL_DEADLINE_SECS ({}): a key must outlive the work it admits",
                s.key_max_validity_secs, s.call_deadline_secs
            ));
        }
        Ok(s)
    }

    /// The configuration an enabled endpoint cannot run with. Checked at
    /// startup with an actionable message; a disabled endpoint checks nothing
    /// here, so the default configuration can never fail on MCP grounds.
    pub fn check_compatible(&self, config: &crate::config::Config) -> Result<(), String> {
        #[cfg(feature = "code-mode")]
        crate::mcp_compute::check_reply_size(self)?;
        if !self.enabled {
            return Ok(());
        }
        if matches!(config.auth, crate::config::AuthMode::Disabled) {
            return Err(
                "MUNARIUM_MCP=enabled requires authentication: MCP entry needs a \
                        capability JWT carrying the mcp scope, and MUNARIUM_AUTH_MODE=disabled \
                        authenticates nobody"
                    .into(),
            );
        }
        if config.token_secret.is_none() && !config.token_keys.configured() {
            return Err(
                "MUNARIUM_MCP=enabled requires MUNARIUM_TOKEN_SECRET or MUNARIUM_TOKEN_ED25519: MCP accepts only \
                        capability JWTs, which cannot be verified without it"
                    .into(),
            );
        }
        if config.platform.is_some() {
            return Err(
                "MUNARIUM_MCP=enabled is not supported with the platform-v1 authority \
                        profile; leave MUNARIUM_MCP unset on platform replicas"
                    .into(),
            );
        }
        Ok(())
    }
}

/// Per-process MCP state held in `AppState`.
pub struct McpRuntime {
    #[cfg(feature = "code-mode")]
    pub(crate) queue: std::sync::OnceLock<crate::mcp_compute::ActiveOwner>,
    pub settings: McpSettings,
    /// The MCP concurrency bound, resolved at startup.
    pub slots: Arc<tokio::sync::Semaphore>,
    pub slot_capacity: usize,
    /// The bound on the exact whole-table read totals query, which needs no
    /// enabled endpoint: the console page exists either way.
    pub(crate) totals: crate::evidence_reads::TotalsLimit,
    /// Test-only fault injection for the durable admission (A6-T1).
    #[cfg(test)]
    pub faults: crate::mcp_store::Faults,
    #[cfg(test)]
    pub(crate) tool_sets_test_backend: std::sync::OnceLock<mcp_tool_sets::TestToolSetBackend>,
}

impl McpRuntime {
    pub fn new(settings: McpSettings, ordinary_slots: usize) -> Self {
        let capacity = if settings.max_concurrency == 0 {
            (ordinary_slots / 2).max(1)
        } else {
            settings.max_concurrency
        };
        let totals = crate::evidence_reads::TotalsLimit::new(std::time::Duration::from_secs(
            settings.whole_table_reads_timeout_secs,
        ));
        Self {
            #[cfg(feature = "code-mode")]
            queue: Default::default(),
            settings,
            totals,
            slots: Arc::new(tokio::sync::Semaphore::new(capacity)),
            slot_capacity: capacity,
            #[cfg(test)]
            faults: Default::default(),
            #[cfg(test)]
            tool_sets_test_backend: Default::default(),
        }
    }
}

// ---------------------------------------------------------------------------
// routing
// ---------------------------------------------------------------------------

/// Marks an in-process dispatch from an admitted MCP tool call. The REST
/// capture middleware neither charges a second R7 slot nor records a second
/// interaction for it: the MCP layer already did both, once (§7.4, A6).
/// Evidence read handlers also read `invocation_id` to link `evidence_access`
/// rows to the originating MCP call. Only in-process MCP dispatch constructs
/// it; it never comes off the wire.
#[derive(Debug, Clone)]
pub struct McpInner {
    pub invocation_id: String,
}

/// The endpoint and its inner router. The inner router is the native REST
/// router WITHOUT `/mcp`, built once and cloned per dispatch.
pub struct McpService {
    pub state: Arc<AppState>,
    pub inner: axum::Router,
}

enum TargetRoute {
    DefaultResearch,
    Named(Result<String, ()>),
}

/// Mounts `/mcp` (and `/mcp/{set}` when tool sets are enabled) on the REST
/// router. Called only when `MUNARIUM_MCP=enabled`.
pub fn mount(
    router: axum::Router<Arc<AppState>>,
    state: Arc<AppState>,
) -> axum::Router<Arc<AppState>> {
    let mount_named = state.mcp.settings.tool_sets_enabled;
    let service = Arc::new(McpService {
        inner: crate::rest::router_without_mcp(state.clone()),
        state,
    });
    let default_service = service.clone();
    let router = router.route(
        "/mcp",
        axum::routing::any(move |req: axum::extract::Request| {
            let service = default_service.clone();
            async move { handle(service, TargetRoute::DefaultResearch, req).await }
        }),
    );
    if mount_named {
        router.route(
            "/mcp/{set}",
            axum::routing::any(
                move |path: Result<
                    axum::extract::Path<String>,
                    axum::extract::rejection::PathRejection,
                >,
                      req: axum::extract::Request| {
                    let service = service.clone();
                    let target =
                        TargetRoute::Named(path.map(|axum::extract::Path(s)| s).map_err(|_| ()));
                    async move { handle(service, target, req).await }
                },
            ),
        )
    } else {
        router
    }
}

// ---------------------------------------------------------------------------
// responses
// ---------------------------------------------------------------------------

fn no_store(mut r: Response) -> Response {
    r.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    r
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let bytes = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let mut r = (status, bytes).into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    no_store(r)
}

fn rpc_error_body(id: Option<&Value>, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = json!({"code": code, "message": message});
    if let Some(d) = data {
        error["data"] = d;
    }
    let mut body = json!({"jsonrpc": "2.0", "error": error});
    if let Some(id) = id {
        body["id"] = id.clone();
    }
    body
}

pub(crate) fn rpc_error(
    status: StatusCode,
    id: Option<&Value>,
    code: i64,
    message: &str,
    data: Option<Value>,
) -> Response {
    let body = rpc_error_body(id, code, message, data);
    json_response(status, &body)
}

fn problem(error: CustomError) -> Response {
    let unauthorized = error.status == StatusCode::UNAUTHORIZED;
    let mut r = ApiError::Custom(error).into_response();
    if unauthorized {
        // A bare Server advertises only the mechanism it supplies: a bearer
        // capability token from the deployment's broker (A1, A7).
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"munarium-mcp\""),
        );
    }
    no_store(r)
}

fn api_problem(e: ApiError) -> Response {
    let unauthorized = matches!(&e, ApiError::Custom(c) if c.status == StatusCode::UNAUTHORIZED)
        || matches!(
            &e,
            ApiError::Mesh(munarium_core::KernelError::Unauthenticated(_))
        );
    let mut r = e.into_response();
    if unauthorized {
        r.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Bearer realm=\"munarium-mcp\""),
        );
    }
    no_store(r)
}

fn shed(state: &AppState, why: &'static str, error: CustomError) -> Response {
    state.metrics.inc(
        "munarium_mcp_requests_total",
        crate::metrics::labels(&[("method", "(unparsed)"), ("outcome", why)]),
    );
    problem(error)
}

fn count(state: &AppState, method: &str, outcome: &str) {
    // `method` is bounded: unknown methods are counted as "(other)".
    let method = match method {
        "server/discover"
        | "tools/list"
        | "tools/call"
        | "initialize"
        | "ping"
        | "notifications/initialized" => method,
        m if m.starts_with("notifications/") => "notifications/*",
        _ => "(other)",
    };
    state.metrics.inc(
        "munarium_mcp_requests_total",
        crate::metrics::labels(&[("method", method), ("outcome", outcome)]),
    );
}

// ---------------------------------------------------------------------------
// entry
// ---------------------------------------------------------------------------

/// The verified caller of one MCP request.
#[derive(Debug, Clone)]
pub struct Caller {
    pub access: munarium_access::AccessCtx,
    pub bearer: String,
}

/// Resolve the credential without checking a set or reading its tenant state.
/// Static role credentials cannot enter MCP.
pub(crate) fn authenticate_caller(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<Caller, Response> {
    let Some(bearer) = crate::rest::bearer(headers) else {
        return Err(api_problem(ApiError::Mesh(
            munarium_core::KernelError::Unauthenticated("missing bearer token".into()),
        )));
    };
    let principal = state
        .authenticate_principal(Some(bearer))
        .map_err(|e| api_problem(crate::rest::promote_auth_error(e)))?;
    let access = match principal {
        Principal::Access(a) => a,
        Principal::Static(_) => {
            return Err(api_problem(ApiError::Mesh(
                munarium_core::KernelError::Forbidden(
                    "static role credentials cannot enter the MCP endpoint; use a capability \
                     token issued with the mcp scope"
                        .into(),
                ),
            )))
        }
    };
    Ok(Caller {
        access,
        bearer: bearer.to_string(),
    })
}

pub(crate) async fn authorize_caller(
    state: &AppState,
    headers: &HeaderMap,
    caller: &Caller,
) -> Result<(), Response> {
    let access = &caller.access;
    if let Some(asserted) = headers
        .get("x-munarium-uid")
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if asserted != access.uid {
            return Err(problem(CustomError::uid_mismatch(asserted, &access.uid)));
        }
    }
    if access.tenant_id.trim().is_empty() {
        return Err(api_problem(ApiError::Mesh(
            munarium_core::KernelError::Forbidden("the token is not bound to a tenant".into()),
        )));
    }
    state
        .check_revocation(access)
        .await
        .map_err(|e| api_problem(crate::rest::promote_auth_error(e)))?;
    if !access.has_scope(munarium_access::SCOPE_MCP) {
        return Err(problem(CustomError::scope_missing(
            munarium_access::SCOPE_MCP,
        )));
    }
    Ok(())
}

/// A1 entry: a valid, unrevoked, tenant-bound capability JWT carrying `mcp`.
pub(crate) async fn entry(state: &AppState, headers: &HeaderMap) -> Result<Caller, Response> {
    let caller = authenticate_caller(state, headers)?;
    authorize_caller(state, headers, &caller).await?;
    Ok(caller)
}

pub(crate) enum SetEntryError {
    NotGranted { valid_name: bool },
    Resolve(ResolveError),
}

pub(crate) async fn resolve_granted_set(
    state: &AppState,
    caller: &Caller,
    name: &str,
    named_route: bool,
) -> Result<ResolvedToolSet, SetEntryError> {
    let valid_name = munarium_access::is_valid_mcp_set_name(name);
    if !valid_name || !caller.access.permits_mcp_set(name) {
        return Err(SetEntryError::NotGranted { valid_name });
    }
    mcp_tool_sets::resolve_for_request(state, &caller.access.tenant_id, name, named_route)
        .await
        .map_err(SetEntryError::Resolve)
}

fn accepts_json(headers: &HeaderMap) -> bool {
    headers
        .get_all(header::ACCEPT)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|m| {
            m.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase()
        })
        .any(|m| m == "application/json" || m == "application/*" || m == "*/*")
}

fn is_json_content(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(|v| {
            v.split(';')
                .next()
                .unwrap_or("")
                .trim()
                .eq_ignore_ascii_case("application/json")
        })
        .unwrap_or(false)
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|v| v.to_str().ok())
}

/// The Streamable HTTP decoding rule: a value of the form
/// `=?base64?{Base64}?=` carries non-ASCII text; anything else is literal.
pub(crate) fn decode_header_value(raw: &str) -> Option<String> {
    use base64::Engine as _;
    match raw
        .strip_prefix("=?base64?")
        .and_then(|r| r.strip_suffix("?="))
    {
        Some(encoded) => base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .ok()
            .and_then(|b| String::from_utf8(b).ok()),
        None => Some(raw.to_string()),
    }
}

fn server_info() -> Value {
    json!({"name": "munarium-server", "version": env!("CARGO_PKG_VERSION")})
}

/// Which revision a request is served under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Revision {
    Modern,
    Legacy,
}

impl Revision {
    pub fn as_str(self) -> &'static str {
        match self {
            Revision::Modern => MODERN,
            Revision::Legacy => LEGACY,
        }
    }
}

/// Wraps a method result for the revision: the modern revision adds
/// `resultType`, the server identity under `_meta` and cache policy where
/// required. Discovery is authenticated and the catalog varies by scope.
fn finish_result(revision: Revision, method: &str, mut result: Value) -> Value {
    if revision == Revision::Modern {
        if let Some(obj) = result.as_object_mut() {
            obj.insert("resultType".into(), json!("complete"));
            if matches!(method, "server/discover" | "tools/list") {
                obj.insert("ttlMs".into(), json!(0));
                obj.insert("cacheScope".into(), json!("private"));
            }
            let meta = obj
                .entry("_meta")
                .or_insert_with(|| Value::Object(Map::new()));
            if let Some(m) = meta.as_object_mut() {
                m.insert(META_SERVER_INFO.into(), server_info());
            }
        }
    }
    result
}

fn rpc_result(id: &Value, result: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// Complete JSON-RPC response produced after protocol-revision finalization
/// and the replica's `MUNARIUM_MCP_RESULT_MAX_BYTES` check.
pub(crate) struct FinalizedRpc {
    pub(crate) status: StatusCode,
    pub(crate) body: Value,
    pub(crate) bytes: Vec<u8>,
    pub(crate) too_large: bool,
}

/// Finalize a method result into the exact JSON-RPC response served on `/mcp`
/// and `/mcp/{name}` for the given protocol revision and result byte limit.
pub(crate) fn finalize_rpc_response(
    state: &AppState,
    revision: Revision,
    method: &str,
    id: &Value,
    result: Value,
) -> FinalizedRpc {
    let body = rpc_result(id, finish_result(revision, method, result));
    let bytes = serde_json::to_vec(&body).unwrap_or_default();
    if bytes.len() > state.mcp.settings.result_max_bytes {
        let error_body = rpc_error_body(
            Some(id),
            INVALID_REQUEST,
            &munarium_limits::Limit::McpOutput.refusal(
                state.mcp.settings.result_max_bytes as u64,
                Some(bytes.len() as u64),
            ),
            None,
        );
        let error_bytes = serde_json::to_vec(&error_body).unwrap_or_default();
        return FinalizedRpc {
            status: StatusCode::OK,
            body: error_body,
            bytes: error_bytes,
            too_large: true,
        };
    }
    FinalizedRpc {
        status: StatusCode::OK,
        body,
        bytes,
        too_large: false,
    }
}

// ---------------------------------------------------------------------------
// the handler
// ---------------------------------------------------------------------------

async fn handle(
    service: Arc<McpService>,
    target: TargetRoute,
    req: axum::extract::Request,
) -> Response {
    let state = service.state.clone();
    if req.method() != Method::POST {
        // GET (a standalone stream) and DELETE (session teardown) are not part
        // of this profile; every other method is not either.
        count(&state, "(http)", "method-not-allowed");
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "").into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("POST"));
        return no_store(r);
    }
    let (parts, body) = req.into_parts();
    let headers = parts.headers;

    // Every Origin value must be readable and allowed: an unreadable value
    // is present, not absent, and a second header is checked like the first.
    let mut origins = headers.get_all(header::ORIGIN).iter().peekable();
    if origins.peek().is_some() {
        let allowed = &state.mcp.settings.allowed_origins;
        if !origins.all(|v| {
            v.to_str()
                .is_ok_and(|origin| allowed.iter().any(|o| o == origin))
        }) {
            count(&state, "(http)", "origin-refused");
            return rpc_error(
                StatusCode::FORBIDDEN,
                None,
                INVALID_REQUEST,
                "origin not allowed",
                None,
            );
        }
    }
    let caller = match entry(&state, &headers).await {
        Ok(c) => c,
        Err(r) => {
            count(&state, "(http)", "entry-refused");
            return r;
        }
    };
    let (target_name, is_named_route) = match target {
        TargetRoute::DefaultResearch => (munarium_access::DEFAULT_MCP_SET.to_string(), false),
        TargetRoute::Named(Ok(name)) => (name, true),
        TargetRoute::Named(Err(())) => {
            tracing::debug!(
                tenant = %caller.access.tenant_id,
                reason = "invalid-path",
                "MCP tool set entry refused: path segment is not valid UTF-8"
            );
            state.metrics.inc(
                "munarium_mcp_set_refusals_total",
                crate::metrics::labels(&[("reason", "invalid-path")]),
            );
            count(&state, "(http)", "set-not-granted");
            return problem(CustomError::mcp_set_not_granted());
        }
    };
    let resolved_set =
        match resolve_granted_set(&state, &caller, &target_name, is_named_route).await {
            Ok(set) => set,
            Err(SetEntryError::NotGranted { valid_name }) => {
                let reason = if valid_name {
                    "not-granted"
                } else {
                    "invalid-name"
                };
                tracing::debug!(
                    tenant = %caller.access.tenant_id,
                    reason,
                    "MCP tool set entry refused: token claim does not list requested set"
                );
                state.metrics.inc(
                    "munarium_mcp_set_refusals_total",
                    crate::metrics::labels(&[("reason", reason)]),
                );
                count(&state, "(http)", "set-not-granted");
                return problem(CustomError::mcp_set_not_granted());
            }
            Err(SetEntryError::Resolve(ResolveError::Unavailable(reason))) => {
                tracing::debug!(
                    tenant = %caller.access.tenant_id,
                    reason = reason.label(),
                    "MCP tool set unavailable"
                );
                state.metrics.inc(
                    "munarium_mcp_set_refusals_total",
                    crate::metrics::labels(&[("reason", reason.label())]),
                );
                count(&state, "(http)", "set-unavailable");
                return problem(CustomError::mcp_set_unavailable());
            }
            Err(SetEntryError::Resolve(ResolveError::Storage(err))) => {
                tracing::warn!(
                    tenant = %caller.access.tenant_id,
                    error = %err,
                    "MCP tool set resolution failed against store"
                );
                count(&state, "(http)", "storage-error");
                return api_problem(ApiError::Mesh(munarium_core::KernelError::Storage(
                    "unable to verify MCP tool set availability".into(),
                )));
            }
        };
    if !is_json_content(&headers) {
        count(&state, "(http)", "unsupported-media-type");
        return rpc_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            None,
            INVALID_REQUEST,
            "the request body must be application/json",
            None,
        );
    }
    if !accepts_json(&headers) {
        count(&state, "(http)", "not-acceptable");
        return rpc_error(
            StatusCode::NOT_ACCEPTABLE,
            None,
            INVALID_REQUEST,
            "the Accept header must allow application/json (and text/event-stream)",
            None,
        );
    }
    let limit = state.mcp.settings.input_max_bytes;
    let received = match crate::body_budget::declared(&headers, &body) {
        Ok(n) => n,
        Err(e) => return problem(e),
    };
    let id = munarium_limits::Limit::McpInput;
    if let Err(e) = crate::body_budget::check_length(received, id, limit) {
        count(&state, "(http)", "too-large");
        return rpc_error(e.status, None, INVALID_REQUEST, &e.detail, None);
    }
    if let Err(e) = crate::quotas::principal(&state, &headers).await {
        return no_store(e.into_response());
    }
    // R7 before the body is read: an ordinary REST slot (MCP fits inside the
    // REST ceiling and never takes the control reserve), then the MCP bound.
    let _permit = match state.admission.rest.admit(
        &state.metrics,
        crate::admission::WorkClass::Ordinary,
        |_| false,
    ) {
        Ok(permit) => permit,
        Err(error) => return shed(&state, "shed", error),
    };
    let Ok(_slot) = state.mcp.slots.clone().try_acquire_owned() else {
        return shed(
            &state,
            "shed-mcp",
            CustomError::at_capacity(munarium_limits::Limit::McpRequests, state.mcp.slot_capacity),
        );
    };
    let bytes = match crate::body_budget::collect(
        &state.memory,
        body,
        received,
        id,
        limit,
        state.request_idle,
    )
    .await
    {
        Ok(bytes) => bytes,
        Err(e) if e.status == StatusCode::SERVICE_UNAVAILABLE => return shed(&state, "shed", e),
        Err(e) => {
            // The body stopped, or its length is not the declared one.
            let incomplete = e.status == StatusCode::BAD_REQUEST;
            count(
                &state,
                "(http)",
                if incomplete {
                    "incomplete"
                } else {
                    "too-large"
                },
            );
            return rpc_error(e.status, None, INVALID_REQUEST, &e.detail, None);
        }
    };
    // The collected buffer and parsed request coexist. Reserve the same
    // parse allowance as REST before allocating the JSON representation.
    let _parsed = match state.memory.reserve(bytes.len()) {
        Ok(r) => r,
        Err(e) => return shed(&state, "shed", e),
    };
    let message = match serde_json::from_slice::<munarium_api_types::json::LiteralValue>(&bytes) {
        Ok(v) => v.0,
        Err(_) => {
            count(&state, "(http)", "parse-error");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                None,
                PARSE_ERROR,
                "the body is not a JSON document",
                None,
            );
        }
    };
    let Some(obj) = message.as_object() else {
        count(&state, "(http)", "invalid");
        let why = if message.is_array() {
            "batches are not supported; send one JSON-RPC message per request"
        } else {
            "a JSON-RPC message must be an object"
        };
        return rpc_error(StatusCode::BAD_REQUEST, None, INVALID_REQUEST, why, None);
    };
    let id = obj.get("id").cloned();
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        count(&state, "(http)", "invalid");
        return rpc_error(
            StatusCode::BAD_REQUEST,
            id.as_ref(),
            INVALID_REQUEST,
            "jsonrpc must be \"2.0\"",
            None,
        );
    }
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        count(&state, "(http)", "invalid");
        return rpc_error(
            StatusCode::BAD_REQUEST,
            id.as_ref(),
            INVALID_REQUEST,
            "clients send requests and notifications only; this message has no method",
            None,
        );
    };
    if let Some(i) = &id {
        if !(i.is_string() || i.is_i64() || i.is_u64()) {
            count(&state, method, "invalid");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                None,
                INVALID_REQUEST,
                "the request id must be a string or an integer",
                None,
            );
        }
    }
    let params = match obj.get("params") {
        None => Value::Object(Map::new()),
        Some(p) if p.is_object() => p.clone(),
        Some(_) => {
            count(&state, method, "invalid");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                id.as_ref(),
                INVALID_PARAMS,
                "params must be an object",
                None,
            );
        }
    };

    // Revision selection. A request whose `_meta` names a version is modern
    // and validated strictly; it can never fall through to the legacy
    // dispatch. Only `initialize`, or a request under the legacy header with
    // no modern metadata, is legacy.
    let meta_version = params.get("_meta").and_then(|m| m.get(META_VERSION));
    let header_version = header_str(&headers, "mcp-protocol-version");
    let revision = if let Some(v) = meta_version.and_then(Value::as_str) {
        if header_version != Some(v) {
            count(&state, method, "header-mismatch");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                id.as_ref(),
                HEADER_MISMATCH,
                "Header mismatch: MCP-Protocol-Version must equal the request's protocolVersion",
                None,
            );
        }
        if v != MODERN {
            count(&state, method, "unsupported-version");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                id.as_ref(),
                UNSUPPORTED_VERSION,
                "Unsupported protocol version",
                Some(json!({"supported": SUPPORTED, "requested": v})),
            );
        }
        Revision::Modern
    } else if method == "initialize" {
        // A malformed modern offer must not become a legacy handshake.
        if meta_version.is_some() {
            count(&state, method, "invalid");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                id.as_ref(),
                INVALID_PARAMS,
                "modern metadata requires a string protocolVersion",
                None,
            );
        }
        Revision::Legacy
    } else {
        match header_version {
            Some(LEGACY) => Revision::Legacy,
            Some(MODERN) => {
                count(&state, method, "invalid");
                return rpc_error(
                    StatusCode::BAD_REQUEST,
                    id.as_ref(),
                    INVALID_PARAMS,
                    "a 2026-07-28 request must carry params._meta with its protocolVersion",
                    None,
                );
            }
            other => {
                count(&state, method, "unsupported-version");
                return rpc_error(
                    StatusCode::BAD_REQUEST,
                    id.as_ref(),
                    UNSUPPORTED_VERSION,
                    "Unsupported protocol version",
                    Some(json!({"supported": SUPPORTED, "requested": other})),
                );
            }
        }
    };

    if revision == Revision::Modern {
        if header_str(&headers, "mcp-method") != Some(method) {
            count(&state, method, "header-mismatch");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                id.as_ref(),
                HEADER_MISMATCH,
                "Header mismatch: Mcp-Method must equal the request method",
                None,
            );
        }
        if id.is_some()
            && params
                .get("_meta")
                .and_then(|m| m.get(META_CLIENT_CAPS))
                .is_none()
        {
            count(&state, method, "invalid");
            return rpc_error(
                StatusCode::BAD_REQUEST,
                id.as_ref(),
                INVALID_PARAMS,
                "params._meta must carry io.modelcontextprotocol/clientCapabilities",
                None,
            );
        }
        if method == "tools/call" {
            let named = params.get("name").and_then(Value::as_str);
            let header_name = header_str(&headers, "mcp-name").and_then(decode_header_value);
            if named.is_none() || header_name.as_deref() != named {
                count(&state, method, "header-mismatch");
                return rpc_error(
                    StatusCode::BAD_REQUEST,
                    id.as_ref(),
                    HEADER_MISMATCH,
                    "Header mismatch: Mcp-Name must equal params.name",
                    None,
                );
            }
        }
    }

    // Notifications: accepted with an empty 202 (nothing to answer).
    let Some(id) = id else {
        count(&state, method, "notification");
        return no_store((StatusCode::ACCEPTED, "").into_response());
    };

    // A tool may have effects, so the room for its largest result is reserved
    // before it runs. Results within the working allowance need none.
    let most = match method {
        "tools/call" => state.mcp.settings.reserved(),
        _ => 0,
    };
    let smaller = "Lower MUNARIUM_MCP_RESULT_MAX_BYTES, or raise";
    let room = match state.memory.room(most, smaller) {
        Ok(room) => room,
        Err(e) => {
            let never = e.status == StatusCode::PAYLOAD_TOO_LARGE;
            count(&state, method, if never { "too-large" } else { "shed" });
            return problem(e);
        }
    };
    let result = match (revision, method) {
        (Revision::Modern, "server/discover") => Ok(json!({
            "supportedVersions": SUPPORTED,
            "capabilities": {"tools": {}},
        })),
        (Revision::Legacy, "initialize") => {
            let requested = params.get("protocolVersion").and_then(Value::as_str);
            // Offer our handshake revision even when the client proposes another.
            if requested.is_none() {
                count(&state, method, "invalid");
                return rpc_error(
                    StatusCode::BAD_REQUEST,
                    Some(&id),
                    INVALID_PARAMS,
                    "protocolVersion must be a string",
                    Some(json!({"supported": SUPPORTED, "requested": requested})),
                );
            }
            Ok(json!({
                "protocolVersion": LEGACY,
                "capabilities": {"tools": {}},
                "serverInfo": server_info(),
            }))
        }
        (_, "ping") => Ok(json!({})),
        (_, "tools/list") => Ok(crate::mcp_tools::list(&state, &caller, &resolved_set).await),
        (_, "tools/call") => {
            let request_id = crate::middleware::new_request_id();
            crate::mcp_tools::call(
                &service,
                &caller,
                &resolved_set,
                revision,
                &id,
                &request_id,
                &params,
            )
            .await
        }
        _ => {
            count(&state, method, "method-not-found");
            let status = if revision == Revision::Modern {
                StatusCode::NOT_FOUND
            } else {
                StatusCode::OK
            };
            return rpc_error(
                status,
                Some(&id),
                METHOD_NOT_FOUND,
                "Method not found",
                None,
            );
        }
    };
    match result {
        Ok(result) => {
            let finalized = finalize_rpc_response(&state, revision, method, &id, result);
            if finalized.too_large {
                // The tool layer bounds its own results with a typed tool
                // error. Fixed protocol responses can exceed a small bound.
                count(&state, method, "too-large");
            } else {
                count(&state, method, "ok");
            }
            let mut r = (
                finalized.status,
                Body::from(crate::body_budget::delivered(
                    &state.memory,
                    Some(room),
                    finalized.bytes.into(),
                )),
            )
                .into_response();
            r.headers_mut().insert(
                header::CONTENT_TYPE,
                HeaderValue::from_static("application/json"),
            );
            no_store(r)
        }
        Err(e) => {
            count(&state, method, "protocol-error");
            let status = if revision == Revision::Modern {
                StatusCode::BAD_REQUEST
            } else {
                StatusCode::OK
            };
            rpc_error(status, Some(&id), e.code, &e.message, None)
        }
    }
}

/// A protocol-level (JSON-RPC) error from a method body.
#[derive(Debug)]
pub struct RpcFailure {
    pub code: i64,
    pub message: String,
}

#[cfg(test)]
#[path = "mcp_tests.rs"]
mod tests;
