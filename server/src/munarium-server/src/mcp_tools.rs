// SPDX-License-Identifier: Apache-2.0
//! The compiled MCP tool table and its dispatcher (MCP-RULE-3, §5–§7).
//!
//! **Closed table.** Tools with compiled handlers: allowlisted native routes
//! (with percent-encoded path values) and dedicated bounded reads. The
//! caller supplies no route, method or query. A unit test enumerates every
//! form against a separately maintained allowlist.
//!
//! **Authority (A1).** Entry needs `mcp` (checked in `mcp::entry`). Each tool
//! also needs its operation scope — `query`, or the read-only evidence grant
//! `evidence_read` (A4) — on listing AND on a direct call; the native handler
//! then applies its own tenant, clearance, compartment, resource and runbook
//! checks with the caller's own bearer. The dedicated reads apply the same
//! rules themselves, filtering before ordering, counting or paging.
//!
//! **Durable admission (A6).** After the arguments are validated and before
//! anything reads application data, one transaction commits the admission
//! record (and, for the keyed tools, claims or finds the operation key);
//! nothing runs until its commit is acknowledged.
//!
//! **Recovery (§5.3).** The three keyed tools take `operation_key` with their
//! arguments (execution) or alone (recovery). Recovery reads a bounded receipt
//! and never starts the operation.

use crate::error::CustomError;
use crate::mcp::{Caller, McpService, Revision, RpcFailure, INVALID_PARAMS};
use crate::mcp_store::{self, Admitted, Claim, Operation, OperationKey, Outcome};
use crate::mcp_tool_sets::ResolvedToolSet;
use crate::state::AppState;
use axum::body::Body;
use munarium_core::KernelError;
use serde_json::{json, Map, Value};
use std::sync::Arc;
use tower::ServiceExt;

/// The `_meta` key distinguishing native results, projections, receipts and
/// problems in BOTH representations' envelope (§5.2).
pub const RESULT_KIND: &str = "io.munarium/result";
pub const PROBLEM_SLUG: &str = "io.munarium/problem";

type Route = (&'static str, &'static str);

const SEARCH: Route = ("POST", "/v1.2/search");
const ASK_COLLECTIONS: Route = ("POST", "/v1.2/query");
const OPEN_SESSION: Route = ("POST", "/v1/runbooks/{name}/sessions");
const ASK_TURN: Route = ("POST", "/v1/sessions/{id}/turns");
const CLOSE_SESSION: Route = ("POST", "/v1/sessions/{id}/close");
const EVIDENCE_MANIFEST: Route = ("GET", "/v1/evidence/{evidence_id}");
const EVIDENCE_ROWS: Route = ("GET", "/v1/evidence/{evidence_id}/rows");

#[derive(Debug, Clone, Copy)]
enum Action {
    Audit(&'static str),
    Operator(&'static str),
    ListCollections,
    ListRunbooks,
    Search,
    AskCollections,
    OpenAndAsk,
    AskTurn,
    GetSession,
    CloseSession,
    EvidenceManifest,
    EvidenceRows,
}

impl Action {
    fn route(self) -> Option<Route> {
        match self {
            Self::Search => Some(SEARCH),
            Self::AskCollections => Some(ASK_COLLECTIONS),
            Self::OpenAndAsk | Self::AskTurn => Some(ASK_TURN),
            Self::CloseSession => Some(CLOSE_SESSION),
            Self::EvidenceManifest => Some(EVIDENCE_MANIFEST),
            Self::EvidenceRows => Some(EVIDENCE_ROWS),
            _ => None,
        }
    }

    fn audit_name(self) -> &'static str {
        match self {
            Self::Audit(name) | Self::Operator(name) => name,
            Self::ListCollections => "collections",
            Self::ListRunbooks => "runbooks",
            Self::Search => "search",
            Self::AskCollections => "collections",
            Self::OpenAndAsk => "open_and_ask",
            Self::AskTurn => "ask_turn",
            Self::GetSession => "get_session",
            Self::CloseSession => "close_session",
            Self::EvidenceManifest => "manifest",
            Self::EvidenceRows => "rows",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ToolSpec {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    /// Required operation scopes in the order a call checks them.
    pub scopes: &'static [&'static str],
    /// Takes an operation key (§5.3).
    pub keyed: bool,
    /// Can make generative model calls (A2): its execution form is listed
    /// only with `MUNARIUM_MCP_PAID_TOOLS=enabled`.
    pub paid: bool,
    pub read_only: bool,
    pub destructive: bool,
}

impl ToolSpec {
    pub(crate) fn missing_scope(
        &self,
        access: &munarium_access::AccessCtx,
    ) -> Option<&'static str> {
        self.scopes
            .iter()
            .copied()
            .find(|scope| !access.has_scope(scope))
    }
}

const Q: &str = munarium_access::SCOPE_QUERY;
const E: &str = munarium_access::SCOPE_EVIDENCE_READ;

const fn audit_tool(
    name: &'static str,
    title: &'static str,
    description: &'static str,
) -> ToolSpec {
    ToolSpec {
        name,
        title,
        description,
        scopes: &[munarium_access::SCOPE_AUDIT_READ],
        keyed: false,
        paid: false,
        read_only: true,
        destructive: false,
    }
}

const fn operator_tool(
    name: &'static str,
    title: &'static str,
    description: &'static str,
) -> ToolSpec {
    ToolSpec {
        name,
        title,
        description,
        scopes: &[munarium_access::SCOPE_OPS_READ],
        keyed: false,
        paid: false,
        read_only: true,
        destructive: false,
    }
}

#[cfg(feature = "code-mode")]
pub(crate) const COMPUTE_PROGRAM_BYTES: usize = munarium_limits::Limit::CodeProgram.max() as usize;
#[cfg(feature = "code-mode")]
pub(crate) const COMPUTE_ID_BYTES: usize = 256;

/// The compiled catalog, in fixed listing order.
pub const CATALOG: &[ToolSpec] = &[
    ToolSpec {
        name: "list",
        title: "List collections or runbooks",
        description: "List visible active collections or permitted runbooks. Select kind and pass next_cursor back as cursor for the same kind.",
        scopes: &[Q],
        keyed: false,
        paid: false,
        read_only: true,
        destructive: false,
    },
    ToolSpec {
        name: "search",
        title: "Search a collection",
        description: "Search one collection with its vocabulary and retrieval policy. Needs an operation_key; send the key alone to recover an interrupted call.",
        scopes: &[Q],
        keyed: true,
        paid: false,
        read_only: true,
        destructive: false,
    },
    ToolSpec {
        name: "ask",
        title: "Ask collections or a runbook",
        description: "Answer from collections, or ask a runbook with strict collection availability. A runbook call opens a session unless you provide session_id. May call a model under the operator's token allowances. Needs an operation_key; send the key alone to recover an interrupted call.",
        scopes: &[Q],
        keyed: true,
        paid: true,
        read_only: false,
        destructive: false,
    },
    ToolSpec {
        name: "get_session",
        title: "Read a session",
        description: "Read one turn (ordinal) or a short page of turns (after_ordinal, limit) of your session, with native field values.",
        scopes: &[Q],
        keyed: false,
        paid: false,
        read_only: true,
        destructive: false,
    },
    ToolSpec {
        name: "close_session",
        title: "Close a session",
        description: "Close your session; closing a closed session reports its state. Needs an operation_key; send the key alone to recover an interrupted call.",
        scopes: &[Q],
        keyed: true,
        paid: false,
        read_only: false,
        destructive: true,
    },
    operator_tool("status","Read readiness","Check readiness of Server, live replicas, inference endpoints and Matrix. Unreadable sources are unknown."),
    operator_tool("attention","Check tenant operations","Read tenant attention counts and unknown checks. No operator actions are available."),
    operator_tool("list_work","List work","Page runs, builds or unresolved operations by time and state. Repeat kind with the returned cursor."),
    operator_tool("report","Read an operational report","Page traffic, endpoint, inference or evidence layer statistics for a window. Repeat kind and window with the cursor."),
    operator_tool("explain_problem","Explain a problem","Look up a problem slug in the Server error registry."),
    audit_tool("audit_search","Search the interaction audit","Page tenant activity by user, time and status. Bodies are withheld. Use the same filters with next_cursor."),
    audit_tool("usage_report","Read usage, cost or budgets","Page usage by uid, session, runbook or collection, token cost by model, or today's provider budgets."),
    audit_tool("mcp_activity","Read MCP activity","Page admitted calls with their tool set, outcome and recorded links."),
    audit_tool("list_tokens","List issued credentials","Page users, scopes, set grants, expiry and revocation. No credential values."),
    audit_tool("trace_answer","Trace an answer","Read one recorded turn by session_id and ordinal. Text depends on clearance and retention."),
    ToolSpec {
        name: "get_evidence",
        title: "Read sealed evidence",
        description: "Read a sealed evidence manifest or page its canonical CSV rows with rows.limit and rows.cursor. The read is audited.",
        scopes: &[E],
        keyed: false,
        paid: false,
        read_only: true,
        destructive: false,
    },
    #[cfg(feature = "code-mode")]
    ToolSpec {
        name: "compute_evidence",
        title: "Compute over sealed evidence",
        description: r#"Compute over one sealed evidence table. If a required fact, period or weight is missing, say the table cannot answer. Never substitute a similar column or assume zero. Call with mode "describe" to get the table's hash, declarations and limits. Then call with mode "run" and a JavaScript arrow function `(rows) => result`. The function runs once, synchronously, with no imports, network, clock or randomness. Return a JSON value. Program errors include a line number when it is known. If describe returns next_column_offset, call describe again with column_offset set to that value and the same artifact_hash. Work depends on the cells you read. Get column names once from the first row. Use `Object.values(r)` for whole rows. Copying rows with `{...r}`, `Object.entries` or `JSON.stringify` costs several times more."#,
        scopes: &[munarium_access::SCOPE_MCP, E, munarium_access::SCOPE_EVIDENCE_CODE],
        keyed: false,
        paid: false,
        read_only: true,
        destructive: false,
    },
];

/// The native routes the table may dispatch to, maintained separately from
/// the dispatcher. Adding a route requires two deliberate edits.
pub const ROUTE_ALLOWLIST: &[Route] = &[
    ("POST", "/v1.2/search"),
    ("POST", "/v1.2/query"),
    ("POST", "/v1/runbooks/{name}/sessions"),
    ("POST", "/v1/sessions/{id}/turns"),
    ("POST", "/v1/sessions/{id}/close"),
    ("GET", "/v1/evidence/{evidence_id}"),
    ("GET", "/v1/evidence/{evidence_id}/rows"),
];

/// Independent of the dispatcher, like ROUTE_ALLOWLIST. Each operation
/// without a native route must also be exercised by the closed-table test.
#[cfg(test)]
const DEDICATED_OPERATIONS: &[&str] = &[
    "collections",
    "runbooks",
    "get_session",
    "status",
    "attention",
    "list_work",
    "report",
    "explain_problem",
    "audit_search",
    "usage_report",
    "mcp_activity",
    "list_tokens",
    "trace_answer",
    #[cfg(feature = "code-mode")]
    "compute_describe",
    #[cfg(feature = "code-mode")]
    "compute_run",
];

#[cfg(feature = "code-mode")]
pub(crate) fn compute_operation(mode: &str) -> Option<&'static str> {
    match mode {
        "describe" => Some("compute_describe"),
        "run" => Some("compute_run"),
        _ => None,
    }
}

pub fn find(name: &str) -> Option<&'static ToolSpec> {
    CATALOG.iter().find(|t| t.name == name)
}

// ---------------------------------------------------------------------------
// forms and schemas
// ---------------------------------------------------------------------------

/// Which argument forms of a tool this caller is offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Offer {
    /// Read tools, and keyed tools with execution enabled: every form.
    Full,
    /// Keyed tools whose execution is disabled here: the key alone.
    RecoveryOnly,
}

fn offer(state: &AppState, spec: &ToolSpec) -> Offer {
    if !spec.keyed {
        return Offer::Full;
    }
    let s = &state.mcp.settings;
    if s.execution == crate::mcp::Execution::RecoveryOnly || (spec.paid && !s.paid_tools) {
        Offer::RecoveryOnly
    } else {
        Offer::Full
    }
}

fn key_schema() -> Value {
    json!({
        "type": "object",
        "description": "Chosen and retained by the client BEFORE the call. Reuse it, alone, to recover an interrupted call; never extend it or mint a new one automatically.",
        "properties": {
            "id": {"type": "string", "minLength": mcp_store::MIN_KEY_ID, "maxLength": mcp_store::MAX_KEY_ID, "pattern": "^[A-Za-z0-9_-]+$"},
            "expires_at": {"type": "string", "format": "date-time", "description": "Immutable RFC 3339 UTC expiry ending in Z, within the server's validity window."}
        },
        "required": ["id", "expires_at"],
        "additionalProperties": false
    })
}

fn string(max: usize) -> Value {
    json!({"type": "string", "minLength": 1, "maxLength": max})
}

fn integer(min: u64, max: u64) -> Value {
    json!({"type": "integer", "minimum": min, "maximum": max})
}

/// (property, schema, required) for a tool's execution arguments.
fn execution_fields(name: &str) -> Vec<(&'static str, Value, bool)> {
    match name {
        "status" | "attention" => vec![],
        "explain_problem" => vec![("slug", string(128), true)],
        "list_work" | "report" => {
            let kinds = crate::mcp_operator::kinds(name);
            let mut fields = vec![
                ("kind", json!({"type":"string","enum":kinds}), true),
                ("limit", integer(1, MAX_PAGE as u64), false),
                ("cursor", string(1024), false),
            ];
            if name == "report" {
                fields.push((
                    "window",
                    json!({"type":"string","enum":crate::mcp_operator::WINDOWS,"default":"24h"}),
                    false,
                ));
            }
            fields
        }
        "trace_answer" => vec![
            ("session_id", string(256), true),
            ("ordinal", integer(1, i32::MAX as u64), true),
        ],
        "audit_search" | "usage_report" | "mcp_activity" | "list_tokens" => {
            let mut fields = vec![
                ("cursor", string(1024), false),
                ("limit", integer(1, MAX_PAGE as u64), false),
            ];
            if matches!(name, "audit_search" | "usage_report") {
                for key in ["from", "to"] {
                    fields.push((
                        key,
                        json!({"type":"string","format":"date-time","maxLength":64}),
                        false,
                    ));
                }
            }
            if name == "usage_report" {
                fields.push((
                    "report",
                    json!({"type":"string","enum":["usage","cost","budgets"]}),
                    true,
                ));
                fields.push((
                    "group_by",
                    json!({"type":"string","enum":["uid","session","runbook","collection"]}),
                    false,
                ));
            } else {
                fields.push(("uid", string(256), false));
            }
            if name == "audit_search" {
                fields.push(("status", integer(0, 599), false));
            }
            fields
        }
        "list" => vec![
            (
                "kind",
                json!({"type": "string", "enum": ["collections", "runbooks"]}),
                true,
            ),
            ("cursor", string(512), false),
            ("limit", integer(1, MAX_PAGE as u64), false),
        ],
        "search" => vec![
            ("filter", json!({"type":"object"}), false),
            (
                "query",
                string(munarium_limits::Limit::QuestionBytes.max() as _),
                true,
            ),
            ("collection", string(256), true),
            ("top_k", integer(1, 50), false),
            ("index_version", string(256), false),
        ],
        "ask" => vec![
            ("filter", json!({"type":"object"}), false),
            (
                "question",
                string(munarium_limits::Limit::QuestionBytes.max() as _),
                false,
            ),
            (
                "collections",
                json!({"type": "array", "minItems": 1, "maxItems": MAX_COLLECTIONS, "items": string(256)}),
                false,
            ),
            (
                "effective_on",
                json!({"type": "string", "format": "date"}),
                false,
            ),
            ("multi_collection", json!({"type": "boolean"}), false),
            ("runbook", string(256), false),
            ("session_id", string(256), false),
            (
                "query",
                string(munarium_limits::Limit::QuestionBytes.max() as _),
                false,
            ),
            ("top_k", integer(1, 50), false),
            ("complete", json!({"type": "boolean"}), false),
            ("research_profile", string(256), false),
        ],
        "get_session" => vec![
            ("session_id", string(256), true),
            ("ordinal", integer(0, u32::MAX as u64), false),
            ("after_ordinal", integer(0, u32::MAX as u64), false),
            ("limit", integer(1, MAX_TURNS as u64), false),
        ],
        "close_session" => vec![("session_id", string(256), true)],
        "get_evidence" => vec![
            ("evidence_id", string(256), true),
            (
                "rows",
                json!({
                    "type": "object",
                    "properties": {
                        "cursor": integer(0, u32::MAX as u64),
                        "limit": integer(1, MAX_ROWS as u64),
                    },
                    "additionalProperties": false,
                }),
                false,
            ),
        ],
        _ => Vec::new(),
    }
}

pub const MAX_PAGE: usize = munarium_limits::Limit::McpList.max() as usize;
pub const DEFAULT_PAGE: usize = munarium_limits::Limit::McpList.default_value() as usize;
pub const MAX_TURNS: usize = munarium_limits::Limit::McpTurns.max() as usize;
pub const MAX_ROWS: usize = munarium_limits::Limit::EvidenceToolRows.max() as usize;
pub const MAX_COLLECTIONS: usize = munarium_limits::Limit::McpCollections.max() as usize;

fn input_schema(spec: &ToolSpec, offer: Offer) -> Value {
    #[cfg(feature = "code-mode")]
    if spec.name == "compute_evidence" {
        // Schema lengths count characters. The handler also checks UTF-8 bytes.
        return json!({
            "type": "object",
            "properties": {
                "mode": {"type":"string", "enum":["describe", "run"], "description":"For the first describe page send only mode and evidence_id. For run add artifact_hash and program."},
                "evidence_id": {"type":"string", "minLength":1, "maxLength":COMPUTE_ID_BYTES, "description":"1 to 256 UTF-8 bytes."},
                "column_offset":{"type":"integer","minimum":0,"description":"For another describe page send column_offset and artifact_hash together. Use next_column_offset from the previous page. Omit for run."},
                "artifact_hash": {"type":"string", "pattern":"^sha256:[0-9a-f]{64}$", "minLength":71, "maxLength":71, "description":"Required with program for run or with column_offset for another describe page. Copy the hash from describe."},
                "program": {"type":"string", "minLength":1, "maxLength":COMPUTE_PROGRAM_BYTES, "description":"Required for run only. Supply one synchronous JavaScript arrow function of 1 to 8192 UTF-8 bytes."}
            },
            "required":["mode","evidence_id"],
            "additionalProperties":false
        });
    }
    let mut properties = Map::new();
    let mut required = Vec::new();
    if spec.keyed {
        properties.insert("operation_key".into(), key_schema());
        required.push(json!("operation_key"));
    }
    if offer == Offer::Full {
        for (name, schema, req) in execution_fields(spec.name) {
            properties.insert(name.into(), schema);
            if req && !spec.keyed {
                required.push(json!(name));
            }
        }
    }
    let mut schema = json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    });
    if spec.name == "ask" {
        let fields = &mut schema["properties"];
        if offer == Offer::Full {
            for (name, detail) in [
                (
                    "collections",
                    "For a stateless answer, supply collections and question. Omit runbook and query.",
                ),
                ("question", "Required with collections only."),
                ("effective_on", "Optional with collections only."),
                (
                    "multi_collection",
                    "Optional with collections only. Set true to attribute statements and report possible conflicts between the collections. An empty list does not establish agreement.",
                ),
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
                fields[name]["description"] = json!(detail);
            }
        } else {
            fields["operation_key"]["description"] = json!(
                "Recovery only on this deployment. Send the original operation_key alone to read the receipt."
            );
        }
    } else if spec.keyed && offer == Offer::Full {
        let exec: Vec<&str> = execution_fields(spec.name)
            .into_iter()
            .filter(|(_, _, r)| *r)
            .map(|(n, _, _)| n)
            .collect();
        schema["description"] = json!(format!(
            "Execution: operation_key with {}. Recovery: operation_key alone.",
            exec.join(", ")
        ));
    } else if spec.keyed {
        schema["description"] = json!(
            "Recovery only on this deployment: operation_key alone reads the call's receipt."
        );
    }
    if spec.name == "usage_report" {
        let fields = &mut schema["properties"];
        fields["report"]["description"] = json!(
            "Choose usage, cost or budgets. For budgets supply only report and optional limit and cursor."
        );
        fields["group_by"]["description"] = json!("For usage only. Omit for cost and budgets.");
        for field in ["from", "to"] {
            fields[field]["description"] = json!("Optional for usage and cost. Omit for budgets.");
        }
    }
    schema
}

/// `tools/list`: every tool the caller's scopes open, in catalog order, with
/// the forms offered here. Independent of tenant data (MCP-RULE-7).
pub async fn list(state: &AppState, caller: &Caller, set: &ResolvedToolSet) -> Value {
    #[cfg(feature = "code-mode")]
    let compute = set.tools.contains(&"compute_evidence")
        && find("compute_evidence")
            .is_some_and(|spec| spec.missing_scope(&caller.access).is_none())
        && crate::mcp_compute_switch::available(state, &caller.access.tenant_id).await;
    let tools: Vec<Value> = CATALOG
        .iter()
        .filter(|t| {
            #[cfg(feature = "code-mode")]
            if t.name == "compute_evidence" && !compute {
                return false;
            }
            set.tools.contains(&t.name) && t.missing_scope(&caller.access).is_none()
        })
        .map(|t| {
            let entry = json!({
                "name": t.name,
                "title": t.title,
                "description": t.description,
                "inputSchema": input_schema(t, offer(state, t)),
                "annotations": {
                    "title": t.title,
                    "readOnlyHint": t.read_only,
                    "destructiveHint": t.destructive,
                    "idempotentHint": t.keyed || t.read_only,
                    "openWorldHint": false,
                },
            });
            #[cfg(feature = "code-mode")]
            if t.name == "compute_evidence" {
                let mut entry = entry;
                entry["outputSchema"] = crate::mcp_compute::output_schema(&state.mcp.settings);
                return entry;
            }
            entry
        })
        .collect();
    json!({"tools": tools})
}

// ---------------------------------------------------------------------------
// argument validation
// ---------------------------------------------------------------------------

type Args = Map<String, Value>;

fn bad(msg: impl Into<String>) -> CustomError {
    CustomError {
        slug: "invalid-input",
        status: axum::http::StatusCode::BAD_REQUEST,
        code: tonic::Code::InvalidArgument,
        title: "invalid input",
        detail: msg.into(),
    }
}

fn question(a: &Args, key: &str) -> Result<Option<String>, CustomError> {
    let limit = munarium_limits::Limit::QuestionBytes;
    if let Some(Value::String(text)) = a.get(key) {
        limit.check(text.len() as u64).map_err(bad)?;
    }
    get_str(a, key, limit.max() as usize, true)
}

pub(crate) fn page_limit(
    a: &Args,
    limit: munarium_limits::Limit,
) -> Result<Option<u64>, CustomError> {
    if let Some(n) = a.get("limit").and_then(Value::as_u64) {
        limit.check(n).map_err(bad)?;
    }
    get_u64(a, "limit", limit.definition().minimum, limit.max())
}

fn get_str(a: &Args, k: &str, max: usize, required: bool) -> Result<Option<String>, CustomError> {
    match a.get(k) {
        None if required => Err(bad(format!("{k} is required"))),
        None => Ok(None),
        Some(Value::String(s)) if !s.trim().is_empty() && s.len() <= max => Ok(Some(s.clone())),
        Some(_) => Err(bad(format!(
            "{k} must be a non-empty string of at most {max} bytes"
        ))),
    }
}

fn get_u64(a: &Args, k: &str, min: u64, max: u64) -> Result<Option<u64>, CustomError> {
    match a.get(k) {
        None => Ok(None),
        Some(v) => match v.as_u64() {
            Some(n) if n >= min && n <= max => Ok(Some(n)),
            _ => Err(bad(format!("{k} must be an integer from {min} to {max}"))),
        },
    }
}

fn get_date(a: &Args, k: &str) -> Result<Option<String>, CustomError> {
    match get_str(a, k, 10, false)? {
        None => Ok(None),
        Some(d) => chrono::NaiveDate::parse_from_str(&d, "%Y-%m-%d")
            .map(|_| Some(d))
            .map_err(|_| bad(format!("{k} must be a YYYY-MM-DD date"))),
    }
}

/// A validated call: what to dispatch and what it touches.
#[derive(Debug)]
struct Plan {
    action: Action,
    path: Vec<(&'static str, String)>,
    query: Vec<(&'static str, String)>,
    body: Option<Value>,
    /// What the receipt's authority recheck needs (§5.3); never a body.
    resources: Value,
    /// Canonical execution arguments (without the key), for the digest.
    canonical: Value,
}

fn plan(spec: &ToolSpec, a: &Args) -> Result<Plan, CustomError> {
    let allowed: Vec<&str> = execution_fields(spec.name)
        .into_iter()
        .map(|(n, _, _)| n)
        .chain(spec.keyed.then_some("operation_key"))
        .collect();
    if let Some(k) = a.keys().find(|k| !allowed.contains(&k.as_str())) {
        if crate::mcp_tool_sets::OPERATOR_TOOLS.contains(&spec.name) {
            return Err(bad("unexpected operations argument"));
        }
        return Err(bad(format!("{} does not take '{k}'", spec.name)));
    }
    let mut canonical = a.clone();
    canonical.remove("operation_key");
    let mut path = Vec::new();
    let mut query = Vec::new();
    let mut body = None;
    let mut resources = json!({});
    let action = match spec.name {
        "status" | "attention" => Action::Operator(spec.name),
        "explain_problem" => {
            get_str(a, "slug", 128, true)?;
            Action::Operator(spec.name)
        }
        "list_work" | "report" => {
            let kind = get_str(a, "kind", 32, true)?.unwrap_or_default();
            if !crate::mcp_operator::kinds(spec.name).contains(&kind.as_str()) {
                return Err(bad("unknown kind"));
            }
            if let Some(window) = get_str(a, "window", 8, false)? {
                if !crate::mcp_operator::WINDOWS.contains(&window.as_str()) {
                    return Err(bad("unknown window"));
                }
            }
            get_str(a, "cursor", 1024, false)?;
            page_limit(a, munarium_limits::Limit::McpList)?;
            Action::Operator(spec.name)
        }
        "trace_answer" => {
            get_str(a, "session_id", 256, true)?;
            get_u64(a, "ordinal", 1, i32::MAX as u64)?.ok_or_else(|| bad("ordinal is required"))?;
            Action::Audit(spec.name)
        }
        "audit_search" | "usage_report" | "mcp_activity" | "list_tokens" => {
            get_str(a, "cursor", 1024, false)?;
            get_u64(a, "limit", 1, MAX_PAGE as u64)?;
            get_str(a, "uid", 256, false)?;
            get_u64(a, "status", 0, 599)?;
            for key in ["from", "to"] {
                if let Some(v) = get_str(a, key, 64, false)? {
                    chrono::DateTime::parse_from_rfc3339(&v)
                        .map_err(|_| bad("expected an RFC 3339 timestamp"))?;
                }
            }
            if spec.name == "usage_report" {
                match a.get("report").and_then(Value::as_str) {
                    Some("usage") => {
                        if let Some(group) = a.get("group_by") {
                            if !matches!(
                                group.as_str(),
                                Some("uid" | "session" | "runbook" | "collection")
                            ) {
                                return Err(bad("unknown group_by"));
                            }
                        }
                    }
                    Some("cost") => {
                        reject_fields(a, &["group_by"], "usage_report with report cost")?
                    }
                    Some("budgets") => reject_fields(
                        a,
                        &["group_by", "from", "to"],
                        "usage_report with report budgets",
                    )?,
                    _ => return Err(bad("report must be usage, cost or budgets")),
                }
            }
            Action::Audit(spec.name)
        }
        "list" => {
            get_str(a, "cursor", 512, false)?;
            page_limit(a, munarium_limits::Limit::McpList)?;
            match a.get("kind").and_then(Value::as_str) {
                Some("collections") => Action::ListCollections,
                Some("runbooks") => Action::ListRunbooks,
                _ => return Err(bad("kind must be collections or runbooks")),
            }
        }
        "search" => {
            let search = question(a, "query")?;
            let collection = get_str(a, "collection", 256, true)?;
            let mut request = json!({"query": search, "collection": collection});
            if let Some(k) = get_u64(a, "top_k", 1, 50)? {
                request["top_k"] = json!(k);
            }
            if let Some(iv) = get_str(a, "index_version", 256, false)? {
                request["index_version"] = json!(iv);
            }
            resources = json!({"collections": [collection]});
            body = Some(request);
            Action::Search
        }
        "ask" if a.contains_key("collections") == a.contains_key("runbook") => {
            return Err(bad("Supply collections and question or runbook and query. To recover, send operation_key alone."));
        }
        "ask" if a.contains_key("collections") => {
            reject_fields(
                a,
                &[
                    "query",
                    "session_id",
                    "top_k",
                    "complete",
                    "research_profile",
                ],
                "ask with collections",
            )?;
            let question = question(a, "question")?;
            let list = a
                .get("collections")
                .and_then(Value::as_array)
                .ok_or_else(|| bad("collections must be an array"))?;
            munarium_limits::Limit::McpCollections
                .check(list.len() as u64)
                .map_err(bad)?;
            let mut names = Vec::new();
            for c in list {
                match c.as_str() {
                    Some(s) if !s.trim().is_empty() && s.len() <= 256 => names.push(s.to_string()),
                    _ => return Err(bad("each collection is a non-empty string")),
                }
            }
            let mut request = json!({"question": question, "collections": names});
            if let Some(d) = get_date(a, "effective_on")? {
                request["effective_on"] = json!(d);
            }
            match a.get("multi_collection") {
                None => {}
                Some(Value::Bool(b)) => request["multi_collection"] = json!(b),
                Some(_) => return Err(bad("multi_collection must be a boolean")),
            }
            resources = json!({"collections": names});
            body = Some(request);
            Action::AskCollections
        }
        "ask" => {
            reject_fields(
                a,
                &["question", "effective_on", "multi_collection"],
                "ask with runbook",
            )?;
            let runbook = get_str(a, "runbook", 256, true)?.unwrap_or_default();
            let id = get_str(a, "session_id", 256, false)?;
            let turn = question(a, "query")?;
            let mut request = json!({"query": turn, "collection_availability": "require"});
            if let Some(k) = get_u64(a, "top_k", 1, 50)? {
                request["top_k"] = json!(k);
            }
            match a.get("complete") {
                None => {}
                Some(Value::Bool(b)) => request["complete"] = json!(b),
                Some(_) => return Err(bad("complete must be a boolean")),
            }
            if let Some(rp) = get_str(a, "research_profile", 256, false)? {
                request["research_profile"] = json!(rp);
            }
            body = Some(request);
            if let Some(id) = id {
                resources = json!({"session_id": id});
                path.push(("id", id));
                Action::AskTurn
            } else {
                resources = json!({"runbook": runbook.split('@').next().unwrap_or_default()});
                path.push(("name", runbook));
                Action::OpenAndAsk
            }
        }
        "get_session" => {
            get_str(a, "session_id", 256, true)?;
            let ordinal = get_u64(a, "ordinal", 0, u32::MAX as u64)?;
            let after = get_u64(a, "after_ordinal", 0, u32::MAX as u64)?;
            let limit = page_limit(a, munarium_limits::Limit::McpTurns)?;
            if ordinal.is_some() && (after.is_some() || limit.is_some()) {
                return Err(bad("pass ordinal alone, or after_ordinal and limit"));
            }
            Action::GetSession
        }
        "close_session" => {
            let id = get_str(a, "session_id", 256, true)?.unwrap_or_default();
            resources = json!({"session_id": id});
            path.push(("id", id));
            Action::CloseSession
        }
        "get_evidence" => {
            let id = get_str(a, "evidence_id", 256, true)?.unwrap_or_default();
            path.push(("evidence_id", id));
            if let Some(rows) = a.get("rows") {
                let rows = rows
                    .as_object()
                    .ok_or_else(|| bad("rows must be an object"))?;
                if rows.keys().any(|k| k != "cursor" && k != "limit") {
                    return Err(bad("rows takes only cursor and limit"));
                }
                if let Some(cursor) = get_u64(rows, "cursor", 0, u32::MAX as u64)? {
                    query.push(("from", cursor.to_string()));
                }
                let limit = page_limit(rows, munarium_limits::Limit::EvidenceToolRows)?
                    .unwrap_or(munarium_core::evidence::DEFAULT_ROW_LIMIT as u64);
                query.push(("limit", limit.to_string()));
                Action::EvidenceRows
            } else {
                Action::EvidenceManifest
            }
        }
        _ => return Err(bad("unknown tool")),
    };
    if let (Some(filter), Some(request)) = (a.get("filter"), &mut body) {
        let scope = if matches!(action, Action::AskCollections) {
            crate::metadata_filter::Scope::Governed
        } else {
            crate::metadata_filter::Scope::Documents
        };
        crate::metadata_filter::parse(Some(filter), scope).map_err(|e| bad(e.to_string()))?;
        request["filter"] = filter.clone();
    }
    Ok(Plan {
        action,
        path,
        query,
        body,
        resources,
        canonical: canonicalize(&Value::Object(canonical)),
    })
}

fn reject_fields(args: &Args, fields: &[&str], form: &str) -> Result<(), CustomError> {
    if let Some(field) = fields.iter().find(|field| args.contains_key(**field)) {
        return Err(bad(format!("Omit '{field}' for {form}.")));
    }
    Ok(())
}

#[test]
fn evidence_mcp_plan_accepts_the_larger_explicit_row_limit() {
    let spec = find("get_evidence").unwrap();
    for (rows, expected) in [(json!({}), "100"), (json!({"limit": 10_000}), "10000")] {
        let args = json!({"evidence_id": "ev-fixture", "rows": rows});
        let plan = plan(spec, args.as_object().unwrap()).unwrap();
        assert_eq!(plan.query, [("limit", expected.to_string())]);
    }
    let invalid = json!({"evidence_id": "ev-fixture", "rows": {"limit": 10_001}});
    assert!(plan(spec, invalid.as_object().unwrap()).is_err());
}

/// Dispatch and finish `get_evidence` in memory under a chosen invocation id
/// and return the recorded outcome and final reply. Durable admission needs the
/// PostgreSQL tests.
#[cfg(test)]
pub(crate) async fn evidence_dispatch_for_test(
    state: Arc<AppState>,
    headers: &axum::http::HeaderMap,
    invocation_id: &str,
    input: Value,
    revision: Revision,
    rpc_id: &Value,
) -> (crate::mcp_store::Outcome, crate::mcp::FinalizedRpc) {
    let caller = crate::mcp::entry(&state, headers).await.unwrap();
    let service = McpService {
        inner: crate::rest::router_without_mcp(state.clone()),
        state: state.clone(),
    };
    let args = input.as_object().unwrap();
    let spec = find("get_evidence").unwrap();
    let plan = plan(spec, args).unwrap();
    let mut session = None;
    let outcome =
        dispatch_action(&service, &caller, invocation_id, &plan, args, &mut session).await;
    let rec = Record {
        audit: Default::default(),
        state: &state,
        caller: &caller,
        tool: spec.name,
        action: plan.action.audit_name(),
        request_id: "request",
        revision,
        rpc_id,
        started: std::time::Instant::now(),
    };
    let result = finish_execution(&state, spec, invocation_id, false, session, outcome, &rec).await;
    let recorded = state.mcp.faults.last_outcome.lock().unwrap().take();
    let reply = crate::mcp::finalize_rpc_response(&state, revision, "tools/call", rpc_id, result);
    (recorded.expect("get_evidence recorded no outcome"), reply)
}

/// Exercise the MCP evidence route and projection in memory. Durable
/// admission is covered separately by the PostgreSQL tests.
#[cfg(test)]
pub(crate) async fn evidence_projection_for_test(
    state: Arc<AppState>,
    headers: &axum::http::HeaderMap,
    evidence_id: &str,
    cursor: usize,
) -> Value {
    let caller = crate::mcp::entry(&state, headers).await.unwrap();
    let service = McpService {
        inner: crate::rest::router_without_mcp(state.clone()),
        state,
    };
    let input = json!({"evidence_id": evidence_id, "rows": {"cursor": cursor, "limit": 2}});
    let args = input.as_object().unwrap();
    let plan = plan(find("get_evidence").unwrap(), args).unwrap();
    let mut session = None;
    let outcome = dispatch_action(&service, &caller, "invocation", &plan, args, &mut session).await;
    let Dispatched::Projection { value: page, .. } = outcome else {
        panic!("expected an MCP row projection");
    };
    page
}

#[cfg(test)]
pub(crate) fn tested_routes() -> std::collections::BTreeSet<Route> {
    let mut routes = std::collections::BTreeSet::new();
    let mut dedicated = std::collections::BTreeSet::new();
    let mut exercised = std::collections::BTreeSet::new();
    for (name, args) in [
        ("status", json!({})),
        ("attention", json!({})),
        ("list_work", json!({"kind":"runs"})),
        ("report", json!({"kind":"traffic"})),
        ("explain_problem", json!({"slug":"invalid-input"})),
        ("audit_search", json!({})),
        ("usage_report", json!({"report":"usage"})),
        ("mcp_activity", json!({})),
        ("list_tokens", json!({})),
        ("trace_answer", json!({"session_id":"s","ordinal":1})),
        ("list", json!({"kind": "collections"})),
        ("list", json!({"kind": "runbooks"})),
        ("search", json!({"query": "q", "collection": "c"})),
        ("ask", json!({"question": "q", "collections": ["c"]})),
        ("ask", json!({"query": "q", "runbook": "r"})),
        (
            "ask",
            json!({"query": "q", "runbook": "r", "session_id": "s"}),
        ),
        ("get_session", json!({"session_id": "s"})),
        ("close_session", json!({"session_id": "s"})),
        ("get_evidence", json!({"evidence_id": "ev"})),
        ("get_evidence", json!({"evidence_id": "ev", "rows": {}})),
    ] {
        let action = plan(find(name).unwrap(), args.as_object().unwrap())
            .unwrap()
            .action;
        exercised.insert(name);
        if action.route().is_none() {
            dedicated.insert(action.audit_name());
        }
        routes.extend(action.route());
        if matches!(action, Action::OpenAndAsk) {
            routes.insert(OPEN_SESSION);
        }
    }
    #[cfg(feature = "code-mode")]
    {
        exercised.insert("compute_evidence");
        for mode in ["describe", "run"] {
            dedicated.insert(compute_operation(mode).unwrap());
        }
    }
    assert_eq!(exercised, CATALOG.iter().map(|t| t.name).collect());
    assert_eq!(dedicated, DEDICATED_OPERATIONS.iter().copied().collect());
    routes
}

/// Keys sorted at every level, independent of serde_json's map feature.
fn canonicalize(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            let mut out = Map::new();
            for k in keys {
                out.insert(k.clone(), canonicalize(&m[k]));
            }
            Value::Object(out)
        }
        Value::Array(a) => Value::Array(a.iter().map(canonicalize).collect()),
        other => other.clone(),
    }
}

fn digest(tool: &str, canonical: &Value) -> String {
    use sha2::Digest as _;
    // serde_json writes an object's keys in map order; `canonicalize` sorted
    // them, and the sorted order is preserved under either map feature.
    let mut text = String::from(tool);
    text.push('\n');
    write_canonical(canonical, &mut text);
    hex::encode(sha2::Sha256::digest(text.as_bytes()))
}

fn write_canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(m) => {
            let mut keys: Vec<&String> = m.keys().collect();
            keys.sort();
            out.push('{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&Value::String((*k).clone()).to_string());
                out.push(':');
                write_canonical(&m[*k], out);
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for (i, x) in a.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(x, out);
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}

/// Which form a call uses.
#[derive(Debug)]
pub enum Form {
    Read,
    Execute(OperationKey),
    Recover(OperationKey),
}

fn classify(spec: &ToolSpec, a: &Args) -> Result<Form, CustomError> {
    if !spec.keyed {
        if a.contains_key("operation_key") {
            return Err(bad(format!("{} does not take an operation_key", spec.name)));
        }
        return Ok(Form::Read);
    }
    let key = a.get("operation_key").ok_or_else(|| {
        bad(format!(
            "{} needs an operation_key chosen before the call (see the tool's input schema)",
            spec.name
        ))
    })?;
    let key = mcp_store::parse_key(key).map_err(bad)?;
    if a.len() == 1 {
        Ok(Form::Recover(key))
    } else {
        Ok(Form::Execute(key))
    }
}

// ---------------------------------------------------------------------------
// results
// ---------------------------------------------------------------------------

fn text_block(text: String) -> Value {
    json!([{"type": "text", "text": text}])
}

/// A native result: the native JSON unchanged in `structuredContent`, and the
/// native body's own bytes as the text block (exact parity, §5.2).
fn native_result(raw: &[u8], parsed: Value) -> Value {
    json!({
        "content": text_block(String::from_utf8_lossy(raw).into_owned()),
        "structuredContent": parsed,
        "isError": false,
        "_meta": {RESULT_KIND: "native"},
    })
}

pub(crate) fn structured_result(kind: &str, v: Value) -> Value {
    json!({
        "content": text_block(v.to_string()),
        "structuredContent": v,
        "isError": false,
        "_meta": {RESULT_KIND: kind},
    })
}

/// A tool error carrying a native public problem (type URI, status, R11
/// guidance) plus its short slug.
pub(crate) fn problem_result(problem: Value) -> Value {
    let slug = problem
        .get("type")
        .and_then(Value::as_str)
        .and_then(|t| t.rsplit('/').next())
        .unwrap_or("error")
        .to_string();
    json!({
        "content": text_block(problem.to_string()),
        "structuredContent": problem,
        "isError": true,
        "_meta": {RESULT_KIND: "problem", PROBLEM_SLUG: slug},
    })
}

pub(crate) fn custom_problem(e: CustomError) -> Value {
    let (_, p) = e.to_problem();
    serde_json::to_value(p).unwrap_or_else(|_| json!({"type": "error"}))
}

pub(crate) fn kernel_problem(e: &KernelError) -> Value {
    let (_, p) = crate::error::to_problem(e);
    serde_json::to_value(p).unwrap_or_else(|_| json!({"type": "error"}))
}

pub(crate) fn api_problem(e: crate::error::ApiError) -> Value {
    match e {
        crate::error::ApiError::Mesh(k) => kernel_problem(&k),
        crate::error::ApiError::Custom(c) => custom_problem(c),
    }
}

pub(crate) fn client_name(params: &Value) -> Option<String> {
    params
        .get("_meta")
        .and_then(|m| m.get("io.modelcontextprotocol/clientInfo"))
        .and_then(|v| v.get("name"))
        .and_then(Value::as_str)
        .filter(|n| {
            !n.is_empty()
                && n.len() <= 128
                && n.chars()
                    .all(|c| c.is_ascii_alphanumeric() || " ._-".contains(c))
        })
        .map(str::to_owned)
}

fn status_of(problem: &Value) -> Option<i32> {
    problem
        .get("status")
        .and_then(Value::as_i64)
        .map(|s| s as i32)
}

// ---------------------------------------------------------------------------
// the call
// ---------------------------------------------------------------------------

/// Everything recorded about one call, for the interaction row and metrics.
pub(crate) struct Record<'a> {
    pub(crate) audit: Arc<std::sync::Mutex<Option<crate::interactions::Ticket>>>,
    state: &'a AppState,
    caller: &'a Caller,
    tool: &'static str,
    action: &'static str,
    request_id: &'a str,
    revision: Revision,
    // The caller's JSON-RPC id is distinct from our internal request id.
    rpc_id: &'a Value,
    started: std::time::Instant,
}

impl<'a> Record<'a> {
    #[cfg(feature = "code-mode")]
    pub(crate) fn compute(
        state: &'a AppState,
        caller: &'a Caller,
        action: &'static str,
        request_id: &'a str,
        revision: Revision,
        rpc_id: &'a Value,
        started: std::time::Instant,
    ) -> Self {
        Self {
            state,
            caller,
            tool: "compute_evidence",
            audit: Default::default(),
            action,
            request_id,
            revision,
            rpc_id,
            started,
        }
    }

    /// One interaction row per ADMITTED call, plane `mcp`. Content-free on
    /// purpose: the tool name and outcome, never arguments or results.
    fn row(
        &self,
        invocation_id: &str,
        status: i32,
        session_id: Option<String>,
    ) -> crate::interactions::InteractionRecord {
        let access = &self.caller.access;
        crate::interactions::InteractionRecord {
            tenant_id: self.caller.access.tenant_id.clone(),
            uid: self.caller.access.uid.clone(),
            session_id,
            request_id: self.request_id.to_string(),
            plane: "mcp",
            method: format!("tools/call {}", self.tool),
            route_template: None,
            runbook_ref: None,
            collection_ids: None,
            token_jti: Some(access.jti.clone()).filter(|j| !j.is_empty()),
            owner: crate::interactions::client::owner(Some(&access.jti), &access.uid),
            request: Some(
                json!({"tool": self.tool, "action": self.action, "invocation_id": invocation_id}),
            ),
            response: Some(json!({"status": status})),
            status: Some(status),
            latency_ms: self.started.elapsed().as_millis().min(i32::MAX as u128) as i32,
        }
    }

    pub(crate) async fn reserve(
        &self,
        invocation_id: &str,
        effect: bool,
    ) -> Result<(), CustomError> {
        if self.state.pg_pool().is_some() {
            let row = self.row(invocation_id, 0, None);
            let ticket =
                crate::interactions::Ticket::begin(&self.state.interactions_tx, row, effect)
                    .await?;
            *self.audit.lock().unwrap_or_else(|e| e.into_inner()) = Some(ticket);
        }
        Ok(())
    }

    pub(crate) async fn interaction(
        &self,
        invocation_id: &str,
        status: i32,
        session_id: Option<String>,
    ) -> bool {
        let status = if crate::interactions::client::cancelled() {
            499
        } else {
            status
        };
        let row = self.row(invocation_id, status, session_id);
        let ticket = self.audit.lock().unwrap_or_else(|e| e.into_inner()).take();
        match ticket {
            Some(ticket) => ticket.complete(row).await,
            None if self.state.pg_pool().is_none() => {
                self.state.interactions_tx.record(row);
                true
            }
            None => false,
        }
    }

    pub(crate) fn metric(&self, outcome: &str) {
        self.state.metrics.inc(
            "munarium_mcp_tool_calls_total",
            crate::metrics::labels(&[("tool", self.tool), ("outcome", outcome)]),
        );
    }
}

fn withheld() -> Value {
    let mut error = CustomError::mcp_audit_unavailable();
    error.title = "MCP completion unavailable";
    error.detail = "The audit completion could not be confirmed. The result is withheld.".into();
    problem_result(custom_problem(error))
}

fn ok(v: Value) -> Result<Value, RpcFailure> {
    Ok(v)
}

/// `tools/call`. Protocol errors (unknown tool) are `Err`; everything that
/// reaches a recognized tool is a tool result, `isError` when refused.
pub async fn call(
    service: &Arc<McpService>,
    caller: &Caller,
    set: &ResolvedToolSet,
    revision: Revision,
    rpc_id: &Value,
    request_id: &str,
    params: &Value,
) -> Result<Value, RpcFailure> {
    // A call is a large future. On the heap, each scope around it moves a pointer
    // and not the call, which would not fit the stack of a thread.
    // The Code Mode task already owns its deadline and observes disconnect.
    if service.state.pg_pool().is_some()
        && params.get("name").and_then(Value::as_str) != Some("compute_evidence")
    {
        let (service, caller, set) = (service.clone(), caller.clone(), set.clone());
        let (rpc_id, request_id, params) = (rpc_id.clone(), request_id.to_owned(), params.clone());
        let (_client, watcher) = crate::interactions::client::for_tool();
        return tokio::spawn(munarium_providers::request_context::inherit(
            crate::limit_notice::inherit(watcher.scope(async move {
                crate::mcp_set_policy::scope(
                    &set,
                    &caller.access.tenant_id,
                    Box::pin(call_in_scope(
                        &service,
                        &caller,
                        &set,
                        revision,
                        &rpc_id,
                        &request_id,
                        &params,
                    )),
                )
                .await
            })),
        ))
        .await
        .unwrap_or_else(|_| Ok(withheld()));
    }
    crate::mcp_set_policy::scope(
        set,
        &caller.access.tenant_id,
        Box::pin(call_in_scope(
            service, caller, set, revision, rpc_id, request_id, params,
        )),
    )
    .await
}

async fn call_in_scope(
    service: &Arc<McpService>,
    caller: &Caller,
    set: &ResolvedToolSet,
    revision: Revision,
    rpc_id: &Value,
    request_id: &str,
    params: &Value,
) -> Result<Value, RpcFailure> {
    let state = &service.state;
    let Some(name) = params.get("name").and_then(Value::as_str) else {
        return Err(RpcFailure {
            code: INVALID_PARAMS,
            message: "params.name is required".into(),
        });
    };
    let Some(spec) = find(name).filter(|spec| set.tools.contains(&spec.name)) else {
        return Err(RpcFailure {
            code: INVALID_PARAMS,
            message: format!(
                "Unknown tool: {}",
                name.chars().take(64).collect::<String>()
            ),
        });
    };
    let mut rec = Record {
        audit: Default::default(),
        state,
        caller,
        tool: spec.name,
        action: "recover",
        request_id,
        revision,
        rpc_id,
        started: std::time::Instant::now(),
    };
    let args: Args = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(m)) => m.clone(),
        Some(_) => {
            rec.metric("invalid");
            return ok(problem_result(custom_problem(bad(
                "arguments must be an object",
            ))));
        }
    };
    if let Some(scope) = spec.missing_scope(&caller.access) {
        rec.metric("scope-missing");
        return ok(problem_result(custom_problem(CustomError::scope_missing(
            scope,
        ))));
    }
    #[cfg(feature = "code-mode")]
    if spec.name == "compute_evidence" {
        return crate::mcp_compute::call(
            service, caller, set, revision, rpc_id, request_id, params,
        )
        .await;
    }
    // Bounded arguments and the form, before any admission or work.
    let form = match classify(spec, &args) {
        Ok(f) => f,
        Err(e) => {
            rec.metric("invalid");
            return ok(problem_result(custom_problem(e)));
        }
    };
    let mut plan = match &form {
        Form::Recover(_) => None,
        _ => match plan(spec, &args) {
            Ok(p) => Some(p),
            Err(e) => {
                rec.metric("invalid");
                return ok(problem_result(custom_problem(e)));
            }
        },
    };
    if matches!(form, Form::Execute(_)) && offer(state, spec) == Offer::RecoveryOnly {
        rec.metric("form-unavailable");
        let why = if spec.paid && !state.mcp.settings.paid_tools {
            "this tool can call a model and MCP generation is disabled on this deployment \
             (MUNARIUM_MCP_PAID_TOOLS); only its recovery form (operation_key alone) is offered"
        } else {
            "new work is disabled on this deployment (MUNARIUM_MCP_EXECUTION=recovery-only); \
             only the recovery form (operation_key alone) is offered"
        };
        return ok(problem_result(custom_problem(
            CustomError::mcp_tool_unavailable(why),
        )));
    }
    if let Some(plan) = &mut plan {
        rec.action = plan.action.audit_name();
        if matches!(plan.action, Action::OpenAndAsk) {
            plan.resources["opening_clearance"] = json!(caller.access.level);
            plan.resources["opening_compartments"] = json!(caller.access.compartments);
        }
    }
    // R7 uses the native work class, including the turn in a combined ask.
    let route = plan.as_ref().and_then(|p| p.action.route());
    let _heavy =
        match route.map(|(method, template)| crate::admission::rest_class(method, template)) {
            Some(crate::admission::WorkClass::Heavy) => match state.admission.rest.try_heavy() {
                Some(permit) => Some(permit),
                None => {
                    rec.metric("shed");
                    state.metrics.inc(
                        "munarium_admission_shed_total",
                        crate::metrics::labels(&[("plane", "rest"), ("class", "heavy")]),
                    );
                    return ok(problem_result(custom_problem(CustomError::at_capacity(
                        munarium_limits::Limit::HeavyRequests,
                        state.admission.rest.config.heavy_limit,
                    ))));
                }
            },
            _ => None,
        };

    // A6: the durable admission, confirmed before anything else happens.
    let invocation_id = format!("mci-{}", uuid::Uuid::now_v7().simple());
    let admission = mcp_store::Admission {
        client_name: client_name(params),
        invocation_id: invocation_id.clone(),
        tenant_id: caller.access.tenant_id.clone(),
        uid: caller.access.uid.clone(),
        token_jti: caller.access.jti.clone(),
        request_id: request_id.to_string(),
        tool: spec.name,
        protocol_version: revision.as_str(),
        form: match form {
            Form::Read => "read",
            Form::Execute(_) => "execute",
            Form::Recover(_) => "recover",
        },
        instance_id: state.config.instance_id.clone(),
        tool_set: set.name.clone(),
        tool_set_version: set.version,
        tool_set_source: set.source.as_str(),
    };
    let s = &state.mcp.settings;
    let exec_digest = plan.as_ref().map(|p| digest(spec.name, &p.canonical));
    let keyed = match (&form, &plan) {
        (Form::Execute(k), Some(p)) => Some(mcp_store::KeyedRequest {
            key: k,
            execute: Some((exec_digest.as_deref().unwrap_or_default(), &p.resources)),
            max_validity_secs: s.key_max_validity_secs,
            deadline_secs: s.call_deadline_secs,
        }),
        (Form::Recover(k), _) => Some(mcp_store::KeyedRequest {
            key: k,
            execute: None,
            max_validity_secs: s.key_max_validity_secs,
            deadline_secs: s.call_deadline_secs,
        }),
        _ => None,
    };
    if let Err(error) = rec
        .reserve(
            &invocation_id,
            !matches!(form, Form::Recover(_)) && (spec.paid || !spec.read_only),
        )
        .await
    {
        rec.metric("audit-refused");
        let mut problem = custom_problem(error);
        problem["executed"] = json!(false);
        return ok(problem_result(problem));
    }
    let admitted = match mcp_store::admit(state, &admission, keyed).await {
        Ok(a) => a,
        Err(failure) => {
            let detail = match &failure {
                mcp_store::AdmissionFailure::Store(d) => d.as_str(),
                _ => "",
            };
            tracing::warn!(
                tool = spec.name,
                reason = failure.label(),
                detail,
                "MCP admission not confirmed; the tool did not run"
            );
            state.metrics.inc(
                "munarium_mcp_audit_refusals_total",
                crate::metrics::labels(&[("reason", failure.label())]),
            );
            rec.metric("audit-refused");
            if matches!(
                failure,
                mcp_store::AdmissionFailure::Deadline | mcp_store::AdmissionFailure::LostAck
            ) && matches!(form, Form::Execute(_))
            {
                // The claim may have committed. Say on the receipt, if the
                // store comes back, that this invocation never ran.
                let state = service.state.clone();
                let id = invocation_id.clone();
                tokio::spawn(async move { mcp_store::mark_withheld(&state, &id).await });
            }
            let mut problem = custom_problem(CustomError::mcp_audit_unavailable());
            problem["executed"] = json!(false);
            rec.interaction(&invocation_id, 503, None).await;
            return ok(problem_result(problem));
        }
    };
    state.metrics.inc(
        "munarium_mcp_admissions_total",
        crate::metrics::labels(&[("tool", spec.name), ("form", admission.form)]),
    );

    let execution_key = match &form {
        Form::Execute(k) => Some(k),
        _ => None,
    };
    let result = match admitted {
        Admitted::Read | Admitted::Execute(Claim::Claimed) => {
            let Some(plan) = plan.as_ref() else {
                let problem = kernel_problem(&KernelError::Storage(
                    "the admitted tool call has no validated plan".into(),
                ));
                return ok(finish_execution(
                    state,
                    spec,
                    &invocation_id,
                    execution_key.is_some(),
                    None,
                    Dispatched::Problem(problem),
                    &rec,
                )
                .await);
            };
            execute(
                service,
                caller,
                spec,
                &invocation_id,
                execution_key,
                plan,
                &args,
                &rec,
            )
            .await
        }
        Admitted::Execute(Claim::Invalid(problem)) => {
            mcp_store::record_outcome(
                state,
                &invocation_id,
                false,
                &Outcome {
                    outcome: "refused",
                    http_status: Some(400),
                    ..Default::default()
                },
            )
            .await;
            rec.metric("key-invalid");
            rec.interaction(&invocation_id, 400, None).await;
            problem_result(custom_problem(CustomError::mcp_operation_key_invalid(
                mcp_store::key_problem(problem),
            )))
        }
        Admitted::Execute(Claim::Existing(row)) => {
            // A duplicate: never a second execution. Recheck authority before
            // revealing existence, a conflict or an outcome.
            let digest_now = exec_digest.clone().unwrap_or_default();
            let visible = recheck(state, caller, &row).await;
            let (outcome, value) = if !visible {
                ("receipt", receipt_absent(spec, &row.key_id))
            } else if row.args_digest != digest_now {
                (
                    "conflict",
                    problem_result(custom_problem(CustomError::mcp_operation_conflict())),
                )
            } else {
                ("receipt", receipt(state, caller, &row).await)
            };
            if !finish_lookup(state, &invocation_id, outcome, &rec).await {
                return ok(withheld());
            }
            value
        }
        Admitted::Recover(row) => {
            let key_id = match &form {
                Form::Recover(k) => k.id.clone(),
                _ => String::new(),
            };
            let value = match row {
                Some(row) if recheck(state, caller, &row).await => {
                    receipt(state, caller, &row).await
                }
                _ => receipt_absent(spec, &key_id),
            };
            if !finish_lookup(state, &invocation_id, "receipt", &rec).await {
                return ok(withheld());
            }
            value
        }
    };
    Ok(bound_result(state, spec, result))
}

async fn finish_lookup(
    state: &AppState,
    invocation_id: &str,
    outcome: &'static str,
    rec: &Record<'_>,
) -> bool {
    mcp_store::record_outcome(
        state,
        invocation_id,
        false,
        &Outcome {
            outcome,
            http_status: Some(200),
            ..Default::default()
        },
    )
    .await;
    rec.metric(outcome);
    rec.interaction(invocation_id, 200, None).await
}

/// Headroom for the JSON-RPC wrapper and the revision's `_meta`.
const ENVELOPE: usize = 1024;

fn serialized_len(v: &Value) -> usize {
    serde_json::to_vec(v).map(|b| b.len()).unwrap_or(usize::MAX)
}

/// Enforce the response bound on a finished tool result (the whole
/// serialized envelope, with headroom for the JSON-RPC wrapper and `_meta`).
fn bound_result(state: &AppState, spec: &ToolSpec, result: Value) -> Value {
    let size = serialized_len(&result);
    if size.saturating_add(ENVELOPE) <= state.mcp.settings.result_max_bytes {
        return result;
    }
    too_large(state, spec, size)
}

#[cfg(test)]
#[tokio::test]
async fn limits_include_the_reserved_wrapper_in_mcp_output() {
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        None,
        crate::config::AuthMode::Disabled,
    )
    .await;
    let spec = find("list").unwrap();
    let max = state.mcp.settings.result_max_bytes;
    for size in [max - 1, max, max + 1] {
        let value = Value::String("x".repeat(size - ENVELOPE - 2));
        let result = bound_result(&state, spec, value.clone());
        if size <= max {
            assert_eq!(result, value);
        } else {
            let msg = result.to_string();
            assert!(
                msg.contains(&format!(
                    "mcp.output_bytes limit {max} bytes, received {size}"
                )),
                "{msg}"
            );
        }
    }
}

/// The typed refusal for a result over the bound: it names a smaller limit or
/// cursor for a read, and the recovery read for an operation that ran.
fn too_large(state: &AppState, spec: &ToolSpec, size: usize) -> Value {
    let max = state.mcp.settings.result_max_bytes;
    let hint = match spec.name {
        "list" => "request a smaller limit and follow next_cursor",
        "get_session" => "read one turn by ordinal, or a smaller limit",
        "get_evidence" => "for rows, request a smaller rows.limit and follow next_cursor",
        _ if spec.keyed => {
            "the operation ran; recover its receipt with the same operation_key (and read a \
             session turn with get_session by ordinal)"
        }
        _ => "the result cannot be returned over MCP",
    };
    let detail = munarium_limits::Limit::McpOutput
        .refusal(max as u64, size.checked_add(ENVELOPE).map(|n| n as u64));
    let size = if size == usize::MAX {
        "over the bound".to_string()
    } else {
        format!("{size} bytes")
    };
    problem_result(custom_problem(CustomError::mcp_result_too_large(format!(
        "the {} result is {size} before reserving {ENVELOPE} bytes for the JSON-RPC wrapper. \
         {detail} (MUNARIUM_MCP_RESULT_MAX_BYTES). {hint}",
        spec.name
    ))))
}

/// Run an admitted read or a claimed execution.
#[allow(clippy::too_many_arguments)]
async fn execute(
    service: &Arc<McpService>,
    caller: &Caller,
    spec: &'static ToolSpec,
    invocation_id: &str,
    key: Option<&OperationKey>,
    plan: &Plan,
    args: &Args,
    rec: &Record<'_>,
) -> Value {
    let state = &service.state;
    let keyed = key.is_some();
    let deadline = tokio::time::Instant::now()
        + std::time::Duration::from_secs(state.mcp.settings.call_deadline_secs);
    // Check the live credential before dispatch. A mismatched runbook uses
    // the same refusal as a session the caller cannot see.
    if let Some(session_id) = args
        .get("session_id")
        .and_then(Value::as_str)
        .filter(|_| !matches!(plan.action, Action::Audit(_)))
    {
        let runbook = args.get("runbook").and_then(Value::as_str);
        let checked = tokio::time::timeout_at(
            deadline,
            session_authority(state, &caller.access, session_id, runbook),
        )
        .await;
        let refusal = match checked {
            Ok(Ok(())) => None,
            Ok(Err(problem)) => Some(Dispatched::Problem(problem)),
            Err(_) => Some(Dispatched::Unknown),
        };
        if let Some(outcome) = refusal {
            // Do not attribute a refused invocation to an inaccessible session.
            return finish_execution(state, spec, invocation_id, keyed, None, outcome, rec).await;
        }
    }
    match mcp_store::begin_dispatch(state, invocation_id, key).await {
        Ok(true) => {}
        Ok(false) => {
            mcp_store::record_outcome(
                state,
                invocation_id,
                keyed,
                &Outcome {
                    outcome: "refused",
                    http_status: Some(400),
                    ..Default::default()
                },
            )
            .await;
            rec.metric("key-invalid");
            rec.interaction(invocation_id, 400, None).await;
            return problem_result(custom_problem(CustomError::mcp_operation_key_invalid(
                "the operation key expired before dispatch; nothing ran",
            )));
        }
        Err(e) => {
            rec.metric("audit-refused");
            tracing::warn!(error = %e, "MCP dispatch stamp failed; the tool did not run");
            let mut problem = custom_problem(CustomError::mcp_audit_unavailable());
            problem["executed"] = json!(false);
            mcp_store::record_outcome(
                state,
                invocation_id,
                keyed,
                &Outcome {
                    outcome: "withheld",
                    http_status: Some(503),
                    ..Default::default()
                },
            )
            .await;
            rec.interaction(invocation_id, 503, None).await;
            return problem_result(problem);
        }
    }
    state.metrics.inc(
        "munarium_mcp_dispatches_total",
        crate::metrics::labels(&[("tool", spec.name)]),
    );
    let mut session = args
        .get("session_id")
        .filter(|_| !matches!(plan.action, Action::Audit(_)))
        .and_then(Value::as_str)
        .map(String::from);
    let dispatch = dispatch_action(service, caller, invocation_id, plan, args, &mut session);
    let execution = tokio::time::timeout_at(deadline, dispatch);
    let outcome = if spec.read_only && !spec.paid {
        crate::interactions::client::read(execution)
            .await
            .and_then(Result::ok)
    } else {
        execution.await.ok()
    }
    .unwrap_or(Dispatched::Unknown);
    finish_execution(state, spec, invocation_id, keyed, session, outcome, rec).await
}

async fn dispatch_action(
    service: &McpService,
    caller: &Caller,
    invocation_id: &str,
    plan: &Plan,
    args: &Args,
    session: &mut Option<String>,
) -> Dispatched {
    let state = &service.state;
    let access = &caller.access;
    let action = plan.action;
    let Some(route) = action.route() else {
        return match action {
            Action::Operator(name) => {
                dedicated(crate::mcp_operator::read(state, access, name, args).await)
            }
            Action::Audit(name) => dedicated(crate::audit::read(state, access, name, args).await),
            Action::ListCollections => dedicated(list_collections(state, access, args).await),
            Action::ListRunbooks => dedicated(list_runbooks(state, access, args).await),
            Action::GetSession => dedicated(session_projection(state, access, args).await),
            _ => Dispatched::Unknown,
        };
    };

    let turn_path;
    let mut path = plan.path.as_slice();
    if matches!(action, Action::OpenAndAsk) {
        let response = match native_response(
            service,
            caller,
            invocation_id,
            OPEN_SESSION,
            path,
            &[],
            None,
        )
        .await
        {
            Ok(response) => response,
            Err(outcome) => return outcome,
        };
        if !response.status().is_success() {
            return collect_native(service, response).await;
        }
        let Some(id) = response
            .extensions()
            .get::<crate::interactions::InteractionMeta>()
            .and_then(|meta| meta.session_id.clone())
        else {
            return Dispatched::Unknown;
        };
        *session = Some(id.clone());
        // Checkpoint the session before starting the turn. An interruption
        // in the turn leaves the original key claimed and the session recoverable.
        if let Err(e) = mcp_store::record_opened_session(state, invocation_id, &id).await {
            tracing::warn!(error = %e, "MCP opened session could not be recorded; first turn withheld");
            return Dispatched::Unknown;
        }
        #[cfg(test)]
        state.mcp.faults.before_first_turn.pause_if_enabled().await;
        turn_path = [("id", id)];
        path = &turn_path;
    }

    let paid = matches!(
        action,
        Action::AskCollections | Action::AskTurn | Action::OpenAndAsk
    ) && state.mcp.settings.paid_tools;
    let policy = if paid {
        contributors(state, access, args, session.as_deref())
            .await
            .and_then(|collections| {
                crate::mcp_generation::resolve(
                    &state.mcp.settings.generation,
                    &access.tenant_id,
                    &collections,
                )
            })
    } else {
        Err("this tool does not generate".into())
    };
    let ctx = Arc::new(crate::mcp_generation::CallContext {
        tenant: access.tenant_id.clone(),
        invocation_id: invocation_id.to_string(),
        paid_enabled: paid,
        policy,
        admitted: Default::default(),
        settlement_failed: Default::default(),
    });
    let response = crate::mcp_generation::scope(
        ctx,
        native_response(
            service,
            caller,
            invocation_id,
            route,
            path,
            &plan.query,
            plan.body.as_ref(),
        ),
    )
    .await;
    let result = match response {
        Ok(response) => collect_native(service, response).await,
        Err(outcome) => return outcome,
    };
    if let (Action::EvidenceRows, Dispatched::Http(200, bytes)) = (action, &result) {
        if let Ok(page) = serde_json::from_slice::<munarium_api_types::EvidenceRowsResponse>(bytes)
        {
            let evidence_table_rows = page.total.and_then(|total| i64::try_from(total).ok());
            let cursor = page.has_more.then(|| page.from + page.rows.len());
            let mut value = json!(page);
            value["next_cursor"] = json!(cursor);
            return Dispatched::Projection {
                value,
                evidence_table_rows,
            };
        }
    }
    result
}

async fn native_response(
    service: &McpService,
    caller: &Caller,
    invocation_id: &str,
    route: Route,
    path: &[(&str, String)],
    query: &[(&str, String)],
    body: Option<&Value>,
) -> Result<axum::response::Response, Dispatched> {
    let request = build_request(caller, invocation_id, route, path, query, body)
        .map_err(|e| Dispatched::Problem(custom_problem(bad(e))))?;
    service
        .inner
        .clone()
        .oneshot(request)
        .await
        .map_err(|_| Dispatched::Unknown)
}

async fn collect_native(service: &McpService, response: axum::response::Response) -> Dispatched {
    let status = response.status().as_u16() as i32;
    let limit = service.state.mcp.settings.result_max_bytes;
    match axum::body::to_bytes(response.into_body(), limit).await {
        Ok(bytes) => Dispatched::Http(status, bytes),
        Err(_) => Dispatched::TooLarge(status),
    }
}

enum Dispatched {
    Http(i32, bytes::Bytes),
    Projection {
        value: Value,
        evidence_table_rows: Option<i64>,
    },
    Problem(Value),
    TooLarge(i32),
    Unknown,
}

fn dedicated(r: Result<Value, crate::error::ApiError>) -> Dispatched {
    match r {
        Ok(value) => Dispatched::Projection {
            value,
            evidence_table_rows: None,
        },
        Err(e) => Dispatched::Problem(api_problem(e)),
    }
}

async fn finish_execution(
    state: &AppState,
    spec: &'static ToolSpec,
    invocation_id: &str,
    keyed: bool,
    arg_session: Option<String>,
    outcome: Dispatched,
    rec: &Record<'_>,
) -> Value {
    let (record, value) = match outcome {
        Dispatched::Unknown => {
            let mut problem = kernel_problem(&KernelError::Storage(
                "the tool did not finish within its deadline".into(),
            ));
            problem["detail"] = json!(
                "the tool did not report an outcome within MUNARIUM_MCP_CALL_DEADLINE_SECS; \
                 its effects are unknown. Recover the receipt with the same operation_key; \
                 never repeat the call with a new key automatically"
            );
            (
                Outcome {
                    outcome: "unknown",
                    session_id: arg_session,
                    ..Default::default()
                },
                problem_result(problem),
            )
        }
        Dispatched::TooLarge(status) => (
            Outcome {
                outcome: if (200..300).contains(&status) {
                    "completed"
                } else {
                    "refused"
                },
                http_status: Some(status),
                session_id: arg_session,
                result_too_large: true,
                ..Default::default()
            },
            Value::Null,
        ),
        Dispatched::Projection {
            value: v,
            evidence_table_rows,
        } => (
            Outcome {
                outcome: "completed",
                http_status: Some(200),
                session_id: arg_session,
                evidence_table_rows,
                ..Default::default()
            },
            structured_result("projection", v),
        ),
        Dispatched::Problem(p) => (
            Outcome {
                outcome: "refused",
                http_status: status_of(&p),
                problem_type: p.get("type").and_then(Value::as_str).map(String::from),
                session_id: arg_session,
                ..Default::default()
            },
            problem_result(p),
        ),
        Dispatched::Http(status, bytes) => {
            let parsed = serde_json::from_slice::<munarium_api_types::json::LiteralValue>(&bytes)
                .map(|value| value.0)
                .unwrap_or(Value::Null);
            if (200..300).contains(&status) {
                let session_id = parsed
                    .get("session_id")
                    .and_then(Value::as_str)
                    .map(String::from)
                    .or(arg_session);
                let turn_ordinal = if spec.name == "ask" {
                    parsed
                        .get("ordinal")
                        .and_then(Value::as_i64)
                        .map(|o| o as i32)
                } else {
                    None
                };
                (
                    Outcome {
                        outcome: "completed",
                        http_status: Some(status),
                        session_id,
                        turn_ordinal,
                        result_bytes: Some(bytes.len() as i64),
                        ..Default::default()
                    },
                    native_result(&bytes, parsed),
                )
            } else {
                let problem = if parsed.is_object() {
                    parsed
                } else {
                    kernel_problem(&KernelError::Storage(format!(
                        "the native handler answered {status} without a problem body"
                    )))
                };
                (
                    Outcome {
                        outcome: "refused",
                        http_status: Some(status),
                        problem_type: problem
                            .get("type")
                            .and_then(Value::as_str)
                            .map(String::from),
                        session_id: arg_session,
                        ..Default::default()
                    },
                    problem_result(problem),
                )
            }
        }
    };
    // Bound check BEFORE recording, so a too-large completion is recorded as
    // such and its receipt can say so.
    let size = if value.is_null() {
        usize::MAX
    } else {
        serialized_len(&value)
    };
    let oversized = size.saturating_add(ENVELOPE) > state.mcp.settings.result_max_bytes;
    // The encoded id and revision metadata can exceed the fixed headroom.
    // Exclude such pages from coverage without changing the handler's
    // JSON-RPC error into a tool error.
    let page_over_limit = !oversized
        && record.evidence_table_rows.is_some()
        && crate::mcp::finalize_rpc_response(
            state,
            rec.revision,
            "tools/call",
            rec.rpc_id,
            value.clone(),
        )
        .too_large;
    let mut record = record;
    if oversized || page_over_limit {
        record.result_too_large = true;
        record.evidence_table_rows = None;
    }
    mcp_store::record_outcome(state, invocation_id, keyed, &record).await;
    rec.metric(record.outcome);
    if !rec
        .interaction(
            invocation_id,
            record
                .http_status
                .unwrap_or(if record.outcome == "unknown" {
                    504
                } else {
                    200
                }),
            record.session_id.clone(),
        )
        .await
    {
        return withheld();
    }
    if oversized {
        return too_large(state, spec, size);
    }
    value
}

fn build_request(
    caller: &Caller,
    invocation_id: &str,
    (method, template): Route,
    path: &[(&str, String)],
    query: &[(&str, String)],
    body: Option<&Value>,
) -> Result<axum::http::Request<Body>, String> {
    // Defense in depth for the closed table (§6): the compiled handler must
    // be on the separately maintained allowlist.
    if !ROUTE_ALLOWLIST.contains(&(method, template)) {
        return Err("internal: route is not on the MCP allowlist".into());
    }
    let mut uri = template.to_string();
    for (name, value) in path {
        let placeholder = format!("{{{name}}}");
        if !uri.contains(&placeholder) {
            return Err("internal: path parameter does not belong to this route".into());
        }
        uri = uri.replace(&placeholder, &crate::grpc_api::component(value));
    }
    if uri.contains('{') {
        return Err("internal: unfilled path parameter".into());
    }
    if !query.is_empty() {
        let q: Vec<String> = query
            .iter()
            .map(|(k, v)| format!("{k}={}", crate::grpc_api::component(v)))
            .collect();
        uri.push('?');
        uri.push_str(&q.join("&"));
    }
    let body = match body {
        Some(b) => Body::from(b.to_string()),
        None => Body::empty(),
    };
    axum::http::Request::builder()
        .method(method)
        .uri(uri)
        .header("authorization", format!("Bearer {}", caller.bearer))
        .header("x-munarium-uid", &caller.access.uid)
        .header("content-type", "application/json")
        .extension(crate::mcp::McpInner {
            invocation_id: invocation_id.to_string(),
        })
        .body(body)
        .map_err(|_| "internal: request build failed".to_string())
}

// ---------------------------------------------------------------------------
// authority helpers
// ---------------------------------------------------------------------------

struct SessionRow {
    uid: String,
    runbook_ref: String,
    access_level: i32,
    compartments: Vec<String>,
}

async fn load_session(state: &AppState, tenant: &str, id: &str) -> Option<SessionRow> {
    let pool = state.pg_pool()?;
    let row: Option<(String, String, i32, Vec<String>)> = sqlx::query_as(
        "SELECT uid, runbook_ref, access_level, compartments FROM sessions
          WHERE tenant_id = $1 AND id = $2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_optional(pool)
    .await
    .ok()?;
    row.map(
        |(uid, runbook_ref, access_level, compartments)| SessionRow {
            uid,
            runbook_ref,
            access_level,
            compartments,
        },
    )
}

/// The live token must still own and cover the session (MCP is stricter
/// than native here by design: a narrower same-uid token cannot reach a
/// session opened under wider authority). Refusals never say which check
/// failed or whether the session exists.
pub(super) async fn session_authority(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    session_id: &str,
    expected_runbook: Option<&str>,
) -> Result<(), Value> {
    let hidden = || {
        custom_problem(CustomError {
            slug: "forbidden",
            status: axum::http::StatusCode::FORBIDDEN,
            code: tonic::Code::PermissionDenied,
            title: "forbidden",
            detail: "the session is not available to this credential".into(),
        })
    };
    let Some(s) = load_session(state, &access.tenant_id, session_id).await else {
        return Err(hidden());
    };
    let runbook = s.runbook_ref.split('@').next().unwrap_or_default();
    if s.uid != access.uid
        || expected_runbook.is_some_and(|expected| expected != runbook && expected != s.runbook_ref)
        || !access.permits_runbook(runbook)
        || !access.permits(s.access_level, &s.compartments)
        || !crate::mcp_set_policy::session_visible(state, access, session_id, &s.runbook_ref).await
    {
        return Err(hidden());
    }
    if let Some(pool) = state.pg_pool() {
        if let Err(e) =
            munarium_store_pg::source_retention::assert_session(pool, &access.tenant_id, session_id)
                .await
        {
            return Err(kernel_problem(&e));
        }
    }
    Ok(())
}

/// Resolve a collection reference (id first, then name) the caller may use.
async fn permitted_collection(
    retrieval: &munarium_retrieval::Retrieval,
    access: &munarium_access::AccessCtx,
    reference: &str,
) -> Option<munarium_core::retrieval::CollectionInfo> {
    let info = match retrieval.collection_by_id(reference).await {
        Ok(c) => c,
        Err(_) => retrieval.collection_by_name(reference).await.ok()?,
    };
    (info.status == "active" && access.permits(info.access_level, &info.compartments))
        .then_some(info)
}

/// The authorized collections named by a stateless ask or by the session's
/// pinned runbook at its saved clearance, each with its active index (A9).
async fn contributors(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    args: &Args,
    session_id: Option<&str>,
) -> Result<Vec<crate::mcp_generation::Contributor>, String> {
    let retrieval = state
        .retrieval_for(&access.tenant_id)
        .map_err(|_| "retrieval is unavailable".to_string())?;
    let mut infos = Vec::new();
    if let Some(id) = session_id {
        let s = load_session(state, &access.tenant_id, id)
            .await
            .ok_or("the session is not available")?;
        let (doc, _) = crate::runbooks_api::load_runbook_with_status(
            state,
            &access.tenant_id,
            &s.runbook_ref,
            true,
        )
        .await
        .map_err(|_| "the session's runbook is not available".to_string())?;
        let session_view = munarium_access::AccessCtx {
            level: s.access_level,
            compartments: s.compartments,
            ..access.clone()
        };
        for spec in doc.spec.effective_collections() {
            if let Some(info) = permitted_collection(&retrieval, &session_view, &spec.name).await {
                infos.push(info);
            }
        }
    } else {
        for c in args
            .get("collections")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some(info) = permitted_collection(&retrieval, access, c).await {
                infos.push(info);
            }
        }
    }
    let mut out = Vec::new();
    for info in infos {
        let index_version = retrieval
            .active_collection_index(&info.id)
            .await
            .ok()
            .flatten();
        out.push(crate::mcp_generation::Contributor {
            collection_id: info.id,
            collection_name: info.name,
            index_version,
        });
    }
    Ok(out)
}

/// Before revealing a receipt's existence, a conflict or an outcome: the
/// current credential must still hold the original resource authority, and
/// retention must still allow it (§5.3).
async fn recheck(state: &AppState, caller: &Caller, row: &Operation) -> bool {
    let access = &caller.access;
    let res = &row.resources;
    if let Some(session) = res.get("session_id").and_then(Value::as_str) {
        if session_authority(state, access, session, None)
            .await
            .is_err()
        {
            return false;
        }
    }
    if let Some(runbook) = res.get("runbook").and_then(Value::as_str) {
        if !access.permits_runbook(runbook) {
            return false;
        }
    }
    if let Some(level) = res.get("opening_clearance").and_then(Value::as_i64) {
        let compartments =
            serde_json::from_value::<Vec<String>>(res["opening_compartments"].clone());
        if !compartments.is_ok_and(|compartments| access.permits(level as i32, &compartments)) {
            return false;
        }
    }
    if let Some(list) = res.get("collections").and_then(Value::as_array) {
        let Ok(retrieval) = state.retrieval_for(&access.tenant_id) else {
            return false;
        };
        for c in list.iter().filter_map(Value::as_str) {
            if permitted_collection(&retrieval, access, c).await.is_none() {
                return false;
            }
        }
    }
    if let Some(session) = &row.session_id {
        if res.get("session_id").is_none()
            && session_authority(state, access, session, None)
                .await
                .is_err()
        {
            return false;
        }
    }
    true
}

/// The bounded receipt (§5.3). No request body, transcript, answer or
/// evidence: identifiers, status and spend only.
async fn receipt(state: &AppState, caller: &Caller, row: &Operation) -> Value {
    let status = match row.state.as_str() {
        "pending" if row.past_deadline => "unknown",
        "pending" => "pending",
        "completed" => "completed",
        "refused" => "refused",
        "withheld" => "not_executed",
        _ => "unknown",
    };
    let mut r = json!({
        "kind": "operation_receipt",
        "tool": row.tool,
        "operation_key": row.key_id,
        "expires_at": row.expires_at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
        "status": status,
        "invocation_id": row.invocation_id,
        "outcome": {
            "http_status": row.http_status,
            "problem_type": row.problem_type,
            "session_id": row.session_id,
            "turn_ordinal": row.turn_ordinal,
            "result_bytes": row.result_bytes,
            "result_too_large": row.result_too_large,
            "content": "not_retained",
        },
    });
    match row.tool.as_str() {
        "ask" => {
            r["spend"] = mcp_store::spend(state, &caller.access.tenant_id, &row.invocation_id)
                .await
                .unwrap_or_else(|_| json!({"status": "unavailable"}));
        }
        "search" => {
            r["inference"] = json!({
                "generation": mcp_store::spend(state, &caller.access.tenant_id, &row.invocation_id)
                    .await
                    .unwrap_or_else(|_| json!({"status": "unavailable"})),
                "enrolled_inference": "not_correlated",
            });
        }
        _ => {}
    }
    structured_result("receipt", r)
}

/// Absent and inaccessible receipts look the same (§5.3).
fn receipt_absent(spec: &ToolSpec, key_id: &str) -> Value {
    structured_result(
        "receipt",
        json!({
            "kind": "operation_receipt",
            "tool": spec.name,
            "operation_key": key_id,
            "status": "not_found",
        }),
    )
}

// ---------------------------------------------------------------------------
// dedicated reads
// ---------------------------------------------------------------------------

/// A cursor bound to the caller's authority and the listing's ordering. A
/// forged or foreign cursor only positions a list that is already filtered
/// by the live token, so it can disclose nothing; the binding makes misuse
/// an explicit error rather than a silently different page.
fn fingerprint(access: &munarium_access::AccessCtx, listing: &str) -> String {
    use sha2::Digest as _;
    let mut cmp = access.compartments.clone();
    cmp.sort();
    let text = format!(
        "{listing}\n{}\n{}\n{}\n{}\n{:?}",
        access.tenant_id,
        access.uid,
        access.level,
        cmp.join(","),
        access.runbooks
    );
    let text = text + &crate::mcp_set_policy::cursor_binding().unwrap_or_default();
    hex::encode(&sha2::Sha256::digest(text.as_bytes())[..8])
}

pub(crate) fn encode_cursor(fp: &str, after: &(String, String)) -> String {
    use base64::Engine as _;
    let v = json!([fp, after.0, after.1]).to_string();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v)
}

pub(crate) fn decode_cursor(
    fp: &str,
    cursor: Option<&str>,
) -> Result<Option<(String, String)>, crate::error::ApiError> {
    use base64::Engine as _;
    let Some(c) = cursor else { return Ok(None) };
    let invalid = || {
        crate::error::ApiError::Custom(bad(
            "the cursor is not valid for this listing and credential",
        ))
    };
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(c)
        .map_err(|_| invalid())?;
    let v: Value = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    match v.as_array().map(|a| a.as_slice()) {
        Some([Value::String(f), Value::String(a), Value::String(b)]) if f == fp => {
            Ok(Some((a.clone(), b.clone())))
        }
        _ => Err(invalid()),
    }
}

fn page<T>(
    mut items: Vec<((String, String), T)>,
    after: Option<(String, String)>,
    limit: usize,
) -> (Vec<T>, Option<(String, String)>, usize) {
    items.sort_by(|a, b| a.0.cmp(&b.0));
    let total = items.len();
    let start = match &after {
        Some(a) => items.iter().position(|(k, _)| k > a).unwrap_or(items.len()),
        None => 0,
    };
    let rest: Vec<((String, String), T)> = items.into_iter().skip(start).collect();
    let more = rest.len() > limit;
    let mut out = Vec::new();
    let mut last = None;
    for (k, v) in rest.into_iter().take(limit) {
        last = Some(k);
        out.push(v);
    }
    (out, if more { last } else { None }, total)
}

/// `list_collections`: active collections the caller's clearance and
/// compartments permit, authorized BEFORE ordering, counting and paging.
async fn list_collections(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    args: &Args,
) -> Result<Value, crate::error::ApiError> {
    let fp = fingerprint(access, "collections");
    let after = decode_cursor(&fp, args.get("cursor").and_then(Value::as_str))?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|l| l as usize)
        .unwrap_or(DEFAULT_PAGE);
    let retrieval = state.retrieval_for(&access.tenant_id)?;
    let visible: Vec<((String, String), munarium_core::retrieval::CollectionInfo)> = retrieval
        .list_collections()
        .await?
        .into_iter()
        .filter(|c| c.status == "active" && access.permits(c.access_level, &c.compartments))
        .map(|c| ((c.name.clone(), c.id.clone()), c))
        .collect();
    let (items, next, total) = page(visible, after, limit);
    let ids: Vec<&str> = items.iter().map(|c| c.id.as_str()).collect();
    let active = retrieval.active_collection_indexes(&ids).await?;
    let mut out = Vec::new();
    for c in items {
        let active_index = active.get(&c.id);
        out.push(json!({
            "id": c.id,
            "name": c.name,
            "description": c.description,
            "shape_ref": c.shape_ref,
            "active_index": active_index,
        }));
    }
    Ok(json!({
        "collections": out,
        "total": total,
        "next_cursor": next.map(|n| encode_cursor(&fp, &n)),
    }))
}

/// `list_runbooks`: the latest active version of each runbook the token's
/// allowlist names, listed only when at least one of its collections is
/// visible to the caller, with ONLY those collection names. No YAML, no
/// description of a hidden resource.
async fn list_runbooks(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    args: &Args,
) -> Result<Value, crate::error::ApiError> {
    let fp = fingerprint(access, "runbooks");
    let after = decode_cursor(&fp, args.get("cursor").and_then(Value::as_str))?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map(|l| l as usize)
        .unwrap_or(DEFAULT_PAGE);
    let pool = crate::runbooks_api::pool(state)?;
    let rows = munarium_store_pg::runbooks::available(pool, &access.tenant_id).await?;
    let mut latest: std::collections::BTreeMap<
        String,
        (u32, String, munarium_runbooks::RunbookDoc),
    > = Default::default();
    for (runbook_ref, yaml) in rows {
        let Ok(doc) = munarium_runbooks::parse_runbook(&yaml) else {
            continue;
        };
        let name = doc.metadata.name.clone();
        if !access.permits_runbook(&name) {
            continue;
        }
        let version = doc.metadata.version;
        if latest
            .get(&name)
            .map(|(v, _, _)| *v < version)
            .unwrap_or(true)
        {
            latest.insert(name, (version, runbook_ref, doc));
        }
    }
    let collections: std::collections::HashMap<String, munarium_core::retrieval::CollectionInfo> =
        state
            .retrieval_for(&access.tenant_id)?
            .list_collections()
            .await?
            .into_iter()
            .map(|c| (c.name.clone(), c))
            .collect();
    let mut visible = Vec::new();
    for (name, (version, runbook_ref, doc)) in latest {
        let mut names = Vec::new();
        for spec in doc.spec.effective_collections() {
            if let Some(info) = collections.get(&spec.name) {
                if info.status == "active" && access.permits(info.access_level, &info.compartments)
                {
                    names.push(info.name.clone());
                }
            }
        }
        if names.is_empty() {
            continue;
        }
        visible.push((
            (name.clone(), runbook_ref.clone()),
            json!({"name": name, "runbook_ref": runbook_ref, "version": version, "collections": names}),
        ));
    }
    let (items, next, total) = page(visible, after, limit);
    Ok(json!({
        "runbooks": items,
        "total": total,
        "next_cursor": next.map(|n| encode_cursor(&fp, &n)),
    }))
}

/// `get_session`: the session header and one turn or a short page of turns,
/// with the native field values of `GET /v1/sessions/{id}`, read with a
/// bounded store query. Authority was checked before dispatch.
pub(crate) async fn session_projection(
    state: &AppState,
    access: &munarium_access::AccessCtx,
    args: &Args,
) -> Result<Value, crate::error::ApiError> {
    let id = args
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let pool = crate::runbooks_api::pool(state)?;
    let header: Option<(String, String, i32, Vec<String>, String, String)> = sqlx::query_as(
        "SELECT uid, runbook_ref, access_level, compartments, state, created_at::text
           FROM sessions WHERE tenant_id = $1 AND id = $2",
    )
    .bind(&access.tenant_id)
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let (uid, runbook_ref, access_level, compartments, session_state, created_at) = header
        .ok_or_else(|| KernelError::NotFound {
            kind: "session",
            id: id.to_string(),
        })?;
    let (low, limit): (i64, i64) = match (
        args.get("ordinal").and_then(Value::as_u64),
        args.get("after_ordinal").and_then(Value::as_u64),
    ) {
        (Some(o), _) => (o as i64, 1),
        (None, after) => (
            after.map(|a| a as i64 + 1).unwrap_or(0),
            args.get("limit")
                .and_then(Value::as_u64)
                .unwrap_or(munarium_limits::Limit::McpTurns.default_value()) as i64,
        ),
    };
    let exact = args.get("ordinal").is_some();
    #[allow(clippy::type_complexity)]
    let turns: Vec<(
        i32,
        String,
        Vec<String>,
        sqlx::types::Json<munarium_api_types::json::LiteralValue>,
        sqlx::types::Json<munarium_api_types::json::LiteralValue>,
        Option<sqlx::types::Json<munarium_api_types::json::LiteralValue>>,
        String,
        Option<sqlx::types::Json<Vec<munarium_api_types::SkippedCollectionDto>>>,
    )> = sqlx::query_as(
        "SELECT ordinal, query, collections_searched, hits, envelope, completion, created_at::text,
                skipped
           FROM session_turns
          WHERE tenant_id = $1 AND session_id = $2 AND ordinal >= $3
            AND ($5 = false OR ordinal = $3)
          ORDER BY ordinal LIMIT $4",
    )
    .bind(&access.tenant_id)
    .bind(id)
    .bind(low.min(i32::MAX as i64) as i32)
    .bind(limit + 1)
    .bind(exact)
    .fetch_all(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    // A native turn may have committed between the authority check and
    // this read. Check again after fetching before exposing the snapshot.
    if !crate::mcp_set_policy::session_visible(state, access, id, &runbook_ref).await {
        return Err(KernelError::Forbidden(
            "the session is not available to this credential".into(),
        )
        .into());
    }
    let more = !exact && turns.len() as i64 > limit;
    let selected: Vec<munarium_api_types::SessionTurnDto> = turns
        .into_iter()
        .take(limit as usize)
        .map(
            |(ordinal, query, searched, hits, envelope, completion, created_at, skipped)| {
                munarium_api_types::SessionTurnDto {
                    ordinal: ordinal as u32,
                    query,
                    collections_searched: searched,
                    hits: hits.0 .0,
                    envelope: envelope.0 .0,
                    completion: completion.map(|v| v.0 .0),
                    created_at,
                    skipped: skipped.map(|v| v.0),
                }
            },
        )
        .collect();
    if exact && selected.is_empty() {
        return Err(KernelError::NotFound {
            kind: "turn",
            id: format!("{id}#{low}"),
        }
        .into());
    }
    let next = if more {
        selected.last().map(|t| t.ordinal)
    } else {
        None
    };
    crate::statement_support::check_report_access(state, access, &selected).await?;
    let turns = serde_json::to_value(&selected).map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(json!({
        "session_id": id,
        "uid": uid,
        "runbook_ref": runbook_ref,
        "access_level": access_level,
        "compartments": compartments,
        "state": session_state,
        "created_at": created_at,
        "turns": turns,
        "page": {"next_after_ordinal": next},
    }))
}

#[test]
fn metadata_filter_is_preserved_by_search_and_both_ask_forms() {
    let filter = json!({"media_types":["text/plain"]});
    for (name, args) in [
        (
            "search",
            json!({"collection":"a","query":"q","filter":filter}),
        ),
        (
            "ask",
            json!({"collections":["a"],"question":"q","filter":filter}),
        ),
        ("ask", json!({"runbook":"r","query":"q","filter":filter})),
    ] {
        let p = plan(find(name).unwrap(), args.as_object().unwrap()).unwrap();
        assert_eq!(p.body.unwrap()["filter"], filter);
    }
}

#[cfg(test)]
mod ask_limits {
    use super::*;

    #[test]
    fn ask_accepts_larger_scopes_and_counts_utf8_bytes() {
        let ask = find("ask").unwrap();
        for (count, extra, accepted) in [(64, "", true), (65, "", false), (64, "a", false)] {
            let names: Vec<_> = (0..count).map(|i| format!("docs{i}")).collect();
            let args = json!({"collections": names, "question": "é".repeat(16_000) + extra});
            let outcome = plan(ask, args.as_object().unwrap());
            assert_eq!(outcome.is_ok(), accepted);
            if let Err(error) = outcome {
                let (limit, bound) = if count > 64 {
                    ("mcp.collections", "64")
                } else {
                    ("question.bytes", "32000")
                };
                for expected in [limit, bound, "fixed in Server"] {
                    assert!(error.detail.contains(expected), "{}", error.detail);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "mcp_input_schema_tests.rs"]
mod input_schema_tests;
