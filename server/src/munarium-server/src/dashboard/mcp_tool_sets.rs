// SPDX-License-Identifier: Apache-2.0
//! The MCP Tool sets console page (`/admin/mcp/tool-sets`): compiled tool
//! catalog metadata, tenant-scoped sets, credential preview and reviewed saves.

use super::states::{self, stacked_table, FormRefusal, Panel, Review};
use super::{action, admin_auth, csrf_field, json_block, kv, path_segment, render, AdminCtx};
use crate::charts::esc;
use crate::console_audit::{self, Completion, McpToolSetAuditAction, ServerAction};
use crate::error::CustomError;
use crate::mcp::{self, Caller, McpSettings, SetEntryError};
#[cfg(feature = "code-mode")]
use crate::mcp_compute_switch::{self as compute, KEY as COMPUTE_KEY};
#[cfg(feature = "code-mode")]
use crate::mcp_tool_sets::EVIDENCE;
use crate::mcp_tool_sets::{
    apply_reviewed_change, audit_builtin, builtin, has_console_store, load_set_history,
    load_tenant_snapshot, operator_builtin, research_builtin, resolve_tool_list, validate_tools,
    ApplyToolSetError, ExpectedToolSetState, FileSet, OperatorToolSetRecord, ResolveError,
    ReviewedToolSetAction, ReviewedToolSetChange, TenantToolSetsSnapshot, ToolSetSource,
    ToolSetsFile, AUDIT, HISTORY_LIMIT, OPERATOR,
};
use crate::state::AppState;
use axum::body::to_bytes;
use axum::extract::{rejection::FormRejection, Form, Path, Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::Router;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
use munarium_access::{is_reserved_mcp_set_name, is_valid_mcp_set_name, DEFAULT_MCP_SET};
use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

pub(super) const PATH: &str = "/admin/mcp/tool-sets";
const PREVIEW: &str = "/admin/mcp/tool-sets/preview";
const REVIEW: &str = "/admin/mcp/tool-sets/review";
const CONFIRM: &str = "/admin/mcp/tool-sets/confirm";
const ACTIVE: &str = "tool sets";
const TITLE: &str = "Tool sets";
const MAX_DECISION_ID: usize = 128;
const MAX_REASON: usize = 512;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(PATH, get(page))
        .route(PREVIEW, post(preview))
        .route(REVIEW, get(review_page))
        .route(CONFIRM, post(confirm_change))
        .route("/admin/mcp/tool-sets/history/{name}", get(history_page))
}

fn catalog_table() -> String {
    let rows: Vec<Vec<String>> = crate::mcp_tools::CATALOG
        .iter()
        .map(|tool| {
            let operation = if tool.read_only { "read" } else { "write" };
            let scopes = tool
                .scopes
                .iter()
                .map(|scope| format!("<code>{}</code>", esc(scope)))
                .collect::<Vec<_>>()
                .join(", ");
            vec![
                format!(
                    r#"<code>{}</code><br><span class="muted">{}</span>"#,
                    esc(tool.name),
                    esc(tool.title)
                ),
                operation.to_string(),
                scopes,
                esc(tool.description),
            ]
        })
        .collect();
    stacked_table(
        &["tool", "operation", "required scope", "description"],
        &rows,
        "",
    )
}

fn set_url(name: &str) -> String {
    if name == DEFAULT_MCP_SET {
        "/mcp".to_string()
    } else {
        format!("/mcp/{name}")
    }
}

fn format_tool_codes(tools: &[&str]) -> String {
    tools
        .iter()
        .map(|tool| format!("<code>{}</code>", esc(tool)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Render a token's optional `mcp_sets` claim for console token tables and
/// revocation review: named sets as escaped code spans, or the default
/// `research` when absent or empty.
pub(super) fn format_token_mcp_sets(sets: Option<&[String]>) -> String {
    match sets {
        Some(list) if !list.is_empty() => list
            .iter()
            .map(|name| format!("<code>{}</code>", esc(name)))
            .collect::<Vec<_>>()
            .join(", "),
        _ => format!(
            r#"<code>{}</code> <span class="muted">(default)</span>"#,
            esc(DEFAULT_MCP_SET)
        ),
    }
}

fn set_row(
    name: &str,
    version: i64,
    source: ToolSetSource,
    status: &str,
    tools: &[&str],
) -> Vec<String> {
    vec![
        format!("<code>{}</code>", esc(name)),
        format!("<code>{}</code>", esc(&set_url(name))),
        version.to_string(),
        source.as_str().to_string(),
        status.to_string(),
        format_tool_codes(tools),
    ]
}

fn file_rows(settings: &McpSettings, tenant: &str, file: &ToolSetsFile) -> Vec<Vec<String>> {
    let research = research_builtin();
    let active = settings.enabled && settings.tool_sets_enabled;
    let research_enabled = !settings.tool_sets_enabled
        || !matches!(
            file.get(tenant, DEFAULT_MCP_SET),
            Some(FileSet::Builtin { enabled: false })
        );
    let status = |serving, enabled| match (serving, enabled) {
        (false, _) => "inactive",
        (true, false) => "disabled",
        (true, true) => "enabled",
    };
    let mut rows = vec![set_row(
        &research.name,
        research.version,
        research.source,
        status(settings.enabled, research_enabled),
        &research.tools,
    )];
    for set in [
        audit_builtin(),
        operator_builtin(),
        #[cfg(feature = "code-mode")]
        crate::mcp_tool_sets::evidence_builtin(),
    ] {
        let on = file.builtin_enabled(tenant, &set.name);
        rows.push(set_row(
            &set.name,
            set.version,
            set.source,
            status(active, on),
            &set.tools,
        ));
    }
    rows.extend(file.tenant_entries(tenant).filter_map(|(name, entry)| {
        let FileSet::Operator {
            enabled,
            version,
            tools,
        } = entry
        else {
            return None;
        };
        // The file was validated at startup. Use the same catalog order as tools/list.
        let ordered = resolve_tool_list(tools).ok()?;
        Some(set_row(
            name,
            *version,
            ToolSetSource::File,
            status(active, *enabled),
            &ordered,
        ))
    }));
    rows
}

fn file_panel(settings: &McpSettings, tenant: &str) -> String {
    let Some(file) = &settings.tool_sets_file else {
        return String::new();
    };
    let rows = file_rows(settings, tenant, file);
    let table = stacked_table(
        &["set", "URL", "version", "source", "status", "tools"],
        &rows,
        "",
    );
    let inactive = if settings.enabled && settings.tool_sets_enabled {
        ""
    } else {
        "<p>File entries take effect when MCP and named tool sets are enabled.</p>"
    };
    format!(
        r#"<div class="card"><h2>Tenant tool sets</h2><p class="notice">Read-only. This replica uses <code>MUNARIUM_MCP_TOOL_SETS_FILE</code>. Change the file and increase the version when a set's tools change.</p><p>File SHA-256 <code>{}</code></p>{inactive}{table}</div>"#,
        esc(file.digest())
    )
}

fn tool_checkboxes(selected: &[&str]) -> String {
    crate::mcp_tools::CATALOG
        .iter()
        .map(|tool| {
            let checked = if selected.contains(&tool.name) {
                " checked"
            } else {
                ""
            };
            format!(
                r#"<label class="check"><input type="checkbox" name="tool_{0}" value="1"{checked}> <code>{0}</code></label>"#,
                esc(tool.name)
            )
        })
        .collect()
}

fn manage_forms(admin: &AdminCtx, snapshot: &TenantToolSetsSnapshot) -> String {
    let create = action(
        admin,
        format!(
            r#"<h3>Create a tool set</h3><form class="action stack" method="get" action="{REVIEW}">
<input type="hidden" name="action" value="create">
<label>Set name <input type="text" name="name" required placeholder="team-tools"></label>
<fieldset><legend>Tools (select one to seven)</legend>{}</fieldset>
<button type="submit">Review new set</button></form>"#,
            tool_checkboxes(&["search"]),
        ),
    );
    let mut source_options = String::from(
        r#"<option value="research">research (built-in)</option><option value="audit">audit (built-in)</option><option value="operator">operator (built-in)</option>"#,
    );
    #[cfg(feature = "code-mode")]
    source_options.push_str(r#"<option value="evidence">evidence (built-in)</option>"#);
    for set in &snapshot.operator_sets {
        source_options.push_str(&format!(
            r#"<option value="{0}">{0} (v{1})</option>"#,
            esc(&set.name),
            set.current_version
        ));
    }
    let copy = action(
        admin,
        format!(
            r#"<h3>Copy a tool set</h3><form class="action stack" method="get" action="{REVIEW}">
<input type="hidden" name="action" value="copy">
<label>Source set <select name="source">{source_options}</select></label>
<label>New set name <input type="text" name="name" required placeholder="custom-research"></label>
<button type="submit">Review copy</button></form>"#,
        ),
    );
    let mut edits = String::new();
    for set in snapshot.operator_sets.iter().filter(|s| !s.retired) {
        let selected: Vec<&str> = set.tools.iter().map(String::as_str).collect();
        edits.push_str(&action(
            admin,
            format!(
                r#"<details><summary>Edit <code>{0}</code> (v{1})</summary><form class="action stack" method="get" action="{REVIEW}">
<input type="hidden" name="action" value="edit">
<input type="hidden" name="name" value="{0}">
<fieldset><legend>Tools for <code>{0}</code> (select one to seven)</legend>{2}</fieldset>
<button type="submit">Review edit for {0}</button></form></details>"#,
                esc(&set.name),
                set.current_version,
                tool_checkboxes(&selected),
            ),
        ));
    }
    let edit_section = if edits.is_empty() {
        String::new()
    } else {
        format!("<h3>Edit a tool set</h3>{edits}")
    };
    format!("{create}{copy}{edit_section}")
}

fn managed_row_controls(admin: &AdminCtx, name: &str, enabled: bool, retired: bool) -> String {
    let enc_name = path_segment(name);
    let history = format!(r#"<a href="{PATH}/history/{enc_name}">History</a>"#);
    if admin.read_only() || retired {
        return history;
    }
    let (toggle_act, toggle_label) = if enabled {
        ("disable", "Disable…")
    } else {
        ("enable", "Enable…")
    };
    let toggle =
        format!(r#"<a href="{REVIEW}?action={toggle_act}&amp;name={enc_name}">{toggle_label}</a>"#);
    if builtin(name).is_some() {
        return format!("{history} · {toggle}");
    }
    format!(
        r#"{history} · {toggle} · <a href="{REVIEW}?action=retire&amp;name={enc_name}">Retire…</a>"#
    )
}

async fn history_page(
    State(state): State<Arc<AppState>>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let settings = &state.mcp.settings;
    if !crate::mcp_tool_sets::is_valid_setting_name(&name)
        || settings.tool_sets_file.is_some()
        || !settings.enabled
        || !settings.tool_sets_enabled
        || !has_console_store(&state)
    {
        return review_error(
            &admin,
            StatusCode::NOT_FOUND,
            "Tool set history is unavailable.",
        );
    }
    let tenant = &admin.tenant.tenant_id;
    let history = match load_set_history(&state, tenant, &name, HISTORY_LIMIT).await {
        Ok(history) => history,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                render(
                    &admin,
                    ACTIVE,
                    "Tool set history",
                    &super::store_note(&error),
                ),
            )
                .into_response();
        }
    };
    #[cfg(feature = "code-mode")]
    if name == COMPUTE_KEY {
        let rows = history
            .actions
            .iter()
            .map(|row| {
                vec![
                    esc(&row.action),
                    esc(&row.actor_uid),
                    row.decision_id.as_deref().map(esc).unwrap_or_default(),
                ]
            })
            .collect::<Vec<_>>();
        let table = stacked_table(
            &["action", "actor", "decision ID"],
            &rows,
            "<p>No changes recorded.</p>",
        );
        return render(
            &admin,
            ACTIVE,
            "Code Mode switch history",
            &format!(
                r#"<div class="card"><h2>Latest {HISTORY_LIMIT} changes</h2>{table}</div><p><a href="{PATH}">Back to Tool sets</a></p>"#
            ),
        );
    }
    let versions = if let Some(research) = builtin(&name) {
        vec![vec![
            research.version.to_string(),
            format_tool_codes(&research.tools),
        ]]
    } else {
        if history.versions.is_empty() {
            return review_error(
                &admin,
                StatusCode::NOT_FOUND,
                "Tool set history is unavailable.",
            );
        }
        history
            .versions
            .iter()
            .map(|row| {
                let tools: Vec<&str> = row.tools.iter().map(String::as_str).collect();
                vec![row.version.to_string(), format_tool_codes(&tools)]
            })
            .collect()
    };
    let actions: Vec<Vec<String>> = history
        .actions
        .iter()
        .map(|row| {
            vec![
                esc(&row.action),
                row.set_version.to_string(),
                esc(&row.actor_uid),
                row.decision_id
                    .as_deref()
                    .map(esc)
                    .unwrap_or_else(|| "—".into()),
            ]
        })
        .collect();
    let versions = stacked_table(&["version", "tools"], &versions, "");
    let actions = stacked_table(
        &["action", "version", "actor", "decision ID"],
        &actions,
        "<p>No actions have been recorded for this set.</p>",
    );
    let title = format!("Tool set history · {name}");
    let body = format!(
        r#"<div class="card"><h2>Versions</h2><p>Latest {HISTORY_LIMIT} saved versions.</p>{versions}</div>
<div class="card"><h2>Actions</h2><p>Latest {HISTORY_LIMIT} recorded actions.</p>{actions}</div>
<p><a href="{PATH}">Back to Tool sets</a></p>"#
    );
    render(&admin, ACTIVE, &title, &body)
}

async fn store_panel(state: &AppState, admin: &AdminCtx) -> String {
    let settings = &state.mcp.settings;
    if !settings.enabled || !settings.tool_sets_enabled {
        let research = research_builtin();
        let status = if settings.enabled {
            "enabled"
        } else {
            "inactive"
        };
        let rows = vec![set_row(
            &research.name,
            research.version,
            research.source,
            status,
            &research.tools,
        )];
        let table = stacked_table(
            &["set", "URL", "version", "source", "status", "tools"],
            &rows,
            "",
        );
        return format!(
            r#"<div class="card"><h2>Tenant tool sets</h2><p class="notice">Named tool sets are off on this replica (<code>MUNARIUM_MCP</code> and <code>MUNARIUM_MCP_TOOL_SETS</code> must both be <code>enabled</code> to manage sets). Deploy Server 1.7 or later on every MCP replica before enabling tool sets or issuing <code>mcp_sets</code> tokens; rolling back requires revoking those tokens or waiting 24 hours and 30 seconds.</p>{table}</div>"#
        );
    }
    if !has_console_store(state) {
        let rows = [
            DEFAULT_MCP_SET,
            AUDIT,
            OPERATOR,
            #[cfg(feature = "code-mode")]
            EVIDENCE,
        ]
        .into_iter()
        .filter_map(builtin)
        .map(|set| {
            set_row(
                &set.name,
                set.version,
                set.source,
                if crate::mcp_tool_sets::builtin_default_enabled(&set.name) {
                    "enabled"
                } else {
                    "disabled"
                },
                &set.tools,
            )
        })
        .collect::<Vec<_>>();
        let table = stacked_table(
            &["set", "URL", "version", "source", "status", "tools"],
            &rows,
            "",
        );
        return format!(
            r#"<div class="card"><h2>Tenant tool sets</h2><p class="notice">Read-only on the memory store. Configure PostgreSQL (<code>MUNARIUM_STORE=postgres</code>) to save tenant tool sets or <code>MUNARIUM_MCP_TOOL_SETS_FILE</code> for file-based configuration.</p>{table}</div>"#
        );
    }
    let snapshot = match load_tenant_snapshot(state, &admin.tenant.tenant_id).await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return format!(
                r#"<div class="card"><h2>Tenant tool sets</h2>{}</div>"#,
                super::store_note(&error)
            );
        }
    };
    let mut rows = Vec::new();
    for (set, on) in [
        (research_builtin(), snapshot.research_enabled),
        (audit_builtin(), snapshot.audit_enabled),
        (operator_builtin(), snapshot.operator_enabled),
        #[cfg(feature = "code-mode")]
        (
            crate::mcp_tool_sets::evidence_builtin(),
            snapshot.evidence_enabled,
        ),
    ] {
        let name = set.name.as_str();
        let mut row = set_row(
            name,
            set.version,
            set.source,
            if on { "enabled" } else { "disabled" },
            &set.tools,
        );
        row.push(managed_row_controls(admin, name, on, false));
        rows.push(row);
    }
    for set in &snapshot.operator_sets {
        let ordered = resolve_tool_list(&set.tools).unwrap_or_default();
        let status = if set.retired {
            "retired"
        } else if set.enabled {
            "enabled"
        } else {
            "disabled"
        };
        let mut row = set_row(
            &set.name,
            set.current_version,
            ToolSetSource::Console,
            status,
            &ordered,
        );
        row.push(managed_row_controls(
            admin,
            &set.name,
            set.enabled,
            set.retired,
        ));
        rows.push(row);
    }
    let table = stacked_table(
        &[
            "set", "URL", "version", "source", "status", "tools", "actions",
        ],
        &rows,
        "",
    );
    let forms = manage_forms(admin, &snapshot);
    format!(
        r#"<div class="card"><h2>Tenant tool sets</h2><p class="muted">Built-in sets cannot be edited or retired. Copy a set to customize it. Saved tool lists are immutable versions and take effect without restart. Deploy Server 1.7 or later on every MCP replica before enabling sets or issuing <code>mcp_sets</code> tokens.</p>{table}{forms}</div>"#
    )
}

fn preview_form(admin: &AdminCtx) -> String {
    preview_form_selected(admin, mcp::Revision::Modern)
}

fn preview_form_selected(admin: &AdminCtx, selected: mcp::Revision) -> String {
    let fields = csrf_field(admin);
    let modern_selected = if selected == mcp::Revision::Modern {
        " selected"
    } else {
        ""
    };
    let legacy_selected = if selected == mcp::Revision::Legacy {
        " selected"
    } else {
        ""
    };
    let form = format!(
        r#"<form class="action stack" method="post" action="{PREVIEW}">{fields}
<label>Capability token <input type="password" name="credential" autocomplete="off" required></label>
<label>MCP protocol version <select name="protocol_version"><option value="{modern}"{modern_selected}>{modern} (modern)</option><option value="{legacy}"{legacy_selected}>{legacy} (legacy)</option></select></label>
<button type="submit">Preview tool listings</button></form>"#,
        modern = mcp::MODERN,
        legacy = mcp::LEGACY,
    );
    format!(
        r#"<div class="card"><h2>Credential preview</h2><p>See the exact <code>tools/list</code> response (request <code>id: 1</code>) this token receives on this replica. Preview does not call tools.</p>{}</div>"#,
        action(admin, form)
    )
}

#[derive(serde::Deserialize)]
struct PreviewForm {
    #[serde(default)]
    _csrf: String,
    credential: String,
    #[serde(default)]
    protocol_version: String,
}

fn parse_preview_revision(raw: &str) -> Result<mcp::Revision, &'static str> {
    match raw.trim() {
        "" | mcp::MODERN => Ok(mcp::Revision::Modern),
        mcp::LEGACY => Ok(mcp::Revision::Legacy),
        _ => Err("Unsupported MCP protocol version; choose 2026-07-28 or 2025-11-25."),
    }
}

struct PreviewResult {
    status: StatusCode,
    slug: Option<String>,
    response: Option<serde_json::Value>,
    too_large: bool,
}

impl PreviewResult {
    fn status(status: StatusCode, slug: Option<&str>) -> Self {
        Self {
            status,
            slug: slug.map(str::to_owned),
            response: None,
            too_large: false,
        }
    }

    async fn from_problem(response: Response) -> Self {
        let status = response.status();
        let slug = match to_bytes(response.into_body(), 64 * 1024).await {
            Ok(bytes) => serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .and_then(|problem| {
                    problem["type"]
                        .as_str()
                        .and_then(|uri| uri.rsplit('/').next())
                        .map(str::to_owned)
                }),
            Err(_) => None,
        };
        Self {
            status,
            slug,
            response: None,
            too_large: false,
        }
    }

    fn row(&self, url: &str) -> Vec<String> {
        let tools = match &self.response {
            Some(body) if self.too_large => {
                let code = body["error"]["code"].as_i64().unwrap_or(-32600);
                format!(
                    "JSON-RPC error <code>{code}</code> (response exceeds <code>MUNARIUM_MCP_RESULT_MAX_BYTES</code>)<details><summary>Response JSON</summary>{}</details>",
                    json_block(body)
                )
            }
            Some(body) => {
                let names = body["result"]["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|tool| tool["name"].as_str())
                    .map(|name| format!("<code>{}</code>", esc(name)))
                    .collect::<Vec<_>>()
                    .join(", ");
                let summary = if names.is_empty() { "No tools" } else { &names };
                format!(
                    "{summary}<details><summary>Listing JSON</summary>{}</details>",
                    json_block(body)
                )
            }
            None => "—".into(),
        };
        let status = match &self.slug {
            Some(slug) => format!("{} <code>{}</code>", self.status.as_u16(), esc(slug)),
            None => self.status.as_u16().to_string(),
        };
        vec![format!("<code>{}</code>", esc(url)), status, tools]
    }
}

async fn preview_names(
    state: &AppState,
    tenant: &str,
    claimed_names: &[String],
) -> (BTreeSet<String>, bool) {
    let settings = &state.mcp.settings;
    let mut names: BTreeSet<_> = claimed_names
        .iter()
        .filter(|name| is_valid_mcp_set_name(name))
        .cloned()
        .collect();
    let mut inventory_unavailable = false;
    if let Some(file) = &settings.tool_sets_file {
        names.extend(
            file.tenant_entries(tenant)
                .map(|(name, _)| name.to_string()),
        );
    } else if settings.enabled && settings.tool_sets_enabled && has_console_store(state) {
        match load_tenant_snapshot(state, tenant).await {
            Ok(snapshot) => names.extend(snapshot.operator_sets.into_iter().map(|s| s.name)),
            Err(_) => inventory_unavailable = true,
        }
    }
    names.insert(AUDIT.into());
    names.insert(OPERATOR.into());
    #[cfg(feature = "code-mode")]
    names.insert(EVIDENCE.into());
    names.remove(DEFAULT_MCP_SET);
    (names, inventory_unavailable)
}

/// Does this listing contain one of these tools?
fn lists(listing: &serde_json::Value, names: &[&str]) -> bool {
    listing["tools"].as_array().is_some_and(|tools| {
        tools
            .iter()
            .any(|t| t["name"].as_str().is_some_and(|name| names.contains(&name)))
    })
}

async fn preview_listing(
    state: &AppState,
    entry: &Result<Caller, PreviewResult>,
    revision: mcp::Revision,
    name: &str,
    named: bool,
) -> Vec<String> {
    let url = if named {
        format!("/mcp/{name}")
    } else {
        "/mcp".to_string()
    };
    let settings = &state.mcp.settings;
    if !settings.enabled || (named && !settings.tool_sets_enabled) {
        return PreviewResult::status(StatusCode::NOT_FOUND, None).row(&url);
    }
    let caller = match entry {
        Ok(caller) => caller,
        Err(refusal) => return refusal.row(&url),
    };
    let mut visibility = None;
    let mut lineages = None;
    let result = match mcp::resolve_granted_set(state, caller, name, named).await {
        Ok(set) => {
            let raw = crate::mcp_tools::list(state, caller, &set).await;
            if lists(&raw, &["ask", "get_session", "trace_answer"]) {
                let tenant = &caller.access.tenant_id;
                lineages = crate::mcp_set_policy::readable_lineages(state, &set, tenant)
                    .await
                    .map(|result| {
                        let Ok(ids) = result else {
                            return "unknown".to_string();
                        };
                        let ids = ids.iter().map(|id| esc(id)).collect::<Vec<_>>().join(", ");
                        match (set.name == DEFAULT_MCP_SET, ids.is_empty()) {
                            (true, true) => "every lineage without a rule".to_string(),
                            (true, false) => format!("{ids}, every lineage without a rule"),
                            (false, true) => "none".to_string(),
                            (false, false) => ids,
                        }
                    });
            }
            if set.policy.is_some()
                && lists(
                    &raw,
                    &["list", "search", "ask", "trace_answer", "usage_report"],
                )
            {
                let access = &caller.access;
                let result = crate::mcp_set_policy::scope(&set, &access.tenant_id, async {
                    state
                        .retrieval_for(&access.tenant_id)?
                        .list_collections()
                        .await
                })
                .await;
                visibility = Some(match result {
                    Ok(rows) => {
                        let names = rows
                            .iter()
                            .filter(|c| {
                                c.status == "active"
                                    && access.permits(c.access_level, &c.compartments)
                            })
                            .map(|c| esc(&c.name))
                            .collect::<Vec<_>>();
                        if names.is_empty() {
                            "none".into()
                        } else {
                            names.join(", ")
                        }
                    }
                    Err(_) => "unknown".into(),
                });
            }
            let finalized = mcp::finalize_rpc_response(
                state,
                revision,
                "tools/list",
                &serde_json::json!(1),
                raw,
            );
            PreviewResult {
                status: finalized.status,
                slug: None,
                response: Some(finalized.body),
                too_large: finalized.too_large,
            }
        }
        Err(SetEntryError::NotGranted { .. }) => {
            let error = CustomError::mcp_set_not_granted();
            PreviewResult::status(error.status, Some(error.slug))
        }
        Err(SetEntryError::Resolve(ResolveError::Unavailable(_))) => {
            let error = CustomError::mcp_set_unavailable();
            PreviewResult::status(error.status, Some(error.slug))
        }
        Err(SetEntryError::Resolve(ResolveError::Storage(_))) => {
            PreviewResult::status(StatusCode::INTERNAL_SERVER_ERROR, Some("storage-error"))
        }
    };
    let mut row = result.row(&url);
    if let Some(names) = visibility {
        row[2].push_str(&format!(
            "<p>Collections allowed by policy and clearance: {names}</p>"
        ));
    }
    if let Some(names) = lineages {
        row[2].push_str(&format!("<p>Lineages allowed by policy, with every branch that no other rule closes: {names}</p>"));
    }
    row
}

fn private_preview(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

async fn preview(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    form: Result<Form<PreviewForm>, FormRejection>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return private_preview(response),
    };
    if !admin.custom_action_allowed("mcp.tool-set.preview") {
        return private_preview(StatusCode::FORBIDDEN.into_response());
    }
    let Form(form) = match form {
        Ok(form) => form,
        Err(_) => return private_preview(StatusCode::BAD_REQUEST.into_response()),
    };
    if let Err(refusal) = states::check_tier_a(&admin, &form._csrf) {
        return private_preview(states::refusal_page(
            &admin,
            ACTIVE,
            "Credential preview",
            refusal,
            (PATH, "Back to Tool sets"),
        ));
    }
    let revision = match parse_preview_revision(&form.protocol_version) {
        Ok(revision) => revision,
        Err(message) => {
            let body = format!(
                r#"<div class="notice">{}</div><p><a href="{PATH}">Back to Tool sets</a></p>{}"#,
                esc(message),
                preview_form(&admin)
            );
            return private_preview(
                (
                    StatusCode::UNPROCESSABLE_ENTITY,
                    render(&admin, ACTIVE, "Credential preview", &body),
                )
                    .into_response(),
            );
        }
    };
    let mut credential = HeaderMap::new();
    if let Ok(mut value) = HeaderValue::from_str(&format!("Bearer {}", form.credential.trim())) {
        value.set_sensitive(true);
        credential.insert(header::AUTHORIZATION, value);
    }
    let tenant = &admin.tenant.tenant_id;
    let mut claimed_names = Vec::new();
    let entry = match mcp::authenticate_caller(&state, &credential) {
        Ok(caller) if caller.access.tenant_id == *tenant => {
            if let Some(names) = &caller.access.mcp_sets {
                claimed_names.clone_from(names);
            }
            match mcp::authorize_caller(&state, &credential, &caller).await {
                Ok(()) => Ok(caller),
                Err(response) => Err(PreviewResult::from_problem(response).await),
            }
        }
        Ok(_) => {
            let body = r#"<p class="notice">Use a capability token issued for this tenant.</p><p><a href="/admin/mcp/tool-sets">Back to Tool sets</a></p>"#;
            return private_preview(
                (
                    StatusCode::FORBIDDEN,
                    render(&admin, ACTIVE, "Credential preview", body),
                )
                    .into_response(),
            );
        }
        Err(response) => Err(PreviewResult::from_problem(response).await),
    };
    let (names, inventory_unavailable) = preview_names(&state, tenant, &claimed_names).await;
    let inventory_notice = if inventory_unavailable {
        r#"<p class="notice">Tenant tool set inventory unavailable. Preview shows the default URL and any named URLs in the supplied credential.</p>"#
    } else {
        ""
    };
    let mut rows = vec![preview_listing(&state, &entry, revision, DEFAULT_MCP_SET, false).await];
    for name in names {
        rows.push(preview_listing(&state, &entry, revision, &name, true).await);
    }
    let table = stacked_table(&["URL", "HTTP status", "tools"], &rows, "");
    let body = format!(
        r#"{inventory_notice}<div class="card"><p>Results for a valid <code>tools/list</code> request (<code>id: 1</code>, protocol revision <code>{}</code>, limit <code>{}</code> bytes) to this replica.</p>{table}</div>
<p><a href="{PATH}">Back to Tool sets</a></p>{}"#,
        esc(revision.as_str()),
        state.mcp.settings.result_max_bytes,
        preview_form_selected(&admin, revision)
    );
    private_preview(render(&admin, ACTIVE, "Credential preview", &body))
}

// ---------------------------------------------------------------------------
// Reviewed and audited tool-set changes (Tier C + decision ID)
// ---------------------------------------------------------------------------

fn audit_action(action: ReviewedToolSetAction) -> McpToolSetAuditAction {
    match action {
        ReviewedToolSetAction::Create => McpToolSetAuditAction::Create,
        ReviewedToolSetAction::Edit => McpToolSetAuditAction::Update,
        ReviewedToolSetAction::Enable => McpToolSetAuditAction::Enable,
        ReviewedToolSetAction::Disable => McpToolSetAuditAction::Disable,
        ReviewedToolSetAction::Retire => McpToolSetAuditAction::Retire,
    }
}

fn action_title(action: ReviewedToolSetAction) -> &'static str {
    match action {
        ReviewedToolSetAction::Create => "Create tool set",
        ReviewedToolSetAction::Edit => "Edit tool set",
        ReviewedToolSetAction::Enable => "Enable tool set",
        ReviewedToolSetAction::Disable => "Disable tool set",
        ReviewedToolSetAction::Retire => "Retire tool set",
    }
}

fn change_revision(encoded_change: &str) -> String {
    crate::state::request_hash(encoded_change.as_bytes())
}

fn parse_tools_query(query: &HashMap<String, String>) -> Vec<String> {
    let mut tools = Vec::new();
    if let Some(raw) = query.get("tools") {
        tools.extend(
            raw.split(',')
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned),
        );
    }
    let mut checkboxes: Vec<&str> = query
        .keys()
        .filter_map(|key| key.strip_prefix("tool_"))
        .collect();
    checkboxes.sort_unstable();
    tools.extend(checkboxes.into_iter().map(str::to_owned));
    tools
}

fn review_error(admin: &AdminCtx, status: StatusCode, message: &str) -> Response {
    let body = format!(
        r#"<div class="notice">{}</div><p><a href="{PATH}">Back to Tool sets</a></p>"#,
        esc(message)
    );
    (
        status,
        render(admin, ACTIVE, "Review tool set change", &body),
    )
        .into_response()
}

fn find_operator<'a>(
    snapshot: &'a TenantToolSetsSnapshot,
    name: &str,
) -> Option<&'a OperatorToolSetRecord> {
    snapshot.operator_sets.iter().find(|set| set.name == name)
}

struct PreparedReview {
    change: ReviewedToolSetChange,
    summary_rows: Vec<(&'static str, String)>,
    consequence: String,
    button: &'static str,
}

fn prepare_review(
    snapshot: &TenantToolSetsSnapshot,
    query: &HashMap<String, String>,
) -> Result<PreparedReview, (StatusCode, String)> {
    let action_raw = query.get("action").map(String::as_str).unwrap_or("").trim();
    let name = query.get("name").map(String::as_str).unwrap_or("").trim();
    if !is_valid_mcp_set_name(name) {
        return Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Enter a valid set name (1 to 32 lowercase ASCII letters, digits and internal hyphens)."
                .into(),
        ));
    }

    match action_raw {
        "create" | "copy" => {
            if is_reserved_mcp_set_name(name) {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!("'{name}' is reserved for built-in sets and cannot be created."),
                ));
            }
            if let Some(existing) = find_operator(snapshot, name) {
                let reason = if existing.retired {
                    format!("Tool set '{name}' is retired; retired names cannot be reused.")
                } else {
                    format!("Tool set '{name}' already exists for this tenant.")
                };
                return Err((StatusCode::CONFLICT, reason));
            }
            let (raw_tools, origin_note) = if action_raw == "copy" {
                let source = query.get("source").map(String::as_str).unwrap_or("").trim();
                if let Some(set) = builtin(source) {
                    (
                        set.tools
                            .iter()
                            .map(|t| (*t).to_string())
                            .collect::<Vec<_>>(),
                        Some(format!("{source} (built-in v{})", set.version)),
                    )
                } else if let Some(src) = find_operator(snapshot, source) {
                    (
                        src.tools.clone(),
                        Some(format!("{} (v{})", src.name, src.current_version)),
                    )
                } else {
                    return Err((
                        StatusCode::NOT_FOUND,
                        format!("Source tool set '{source}' was not found for this tenant."),
                    ));
                }
            } else {
                (parse_tools_query(query), None)
            };
            validate_tools(&raw_tools).map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))?;
            let ordered: Vec<String> = resolve_tool_list(&raw_tools)
                .map_err(|_| (StatusCode::UNPROCESSABLE_ENTITY, "invalid tool list".into()))?
                .into_iter()
                .map(str::to_owned)
                .collect();
            let ordered_refs: Vec<&str> = ordered.iter().map(String::as_str).collect();
            let mut summary_rows = vec![
                ("action", action_raw.to_string()),
                ("set", format!("<code>{}</code>", esc(name))),
                ("URL", format!("<code>{}</code>", esc(&set_url(name)))),
                ("proposed version", "1 (disabled until enabled)".into()),
                ("proposed tools", format_tool_codes(&ordered_refs)),
            ];
            if let Some(origin) = origin_note {
                summary_rows.push(("copied from", esc(&origin)));
            }
            Ok(PreparedReview {
                change: ReviewedToolSetChange {
                    action: ReviewedToolSetAction::Create,
                    name: name.to_string(),
                    tools: ordered,
                    expected: ExpectedToolSetState::Absent,
                },
                summary_rows,
                consequence: "Creates immutable version 1 in a disabled state. Tokens listing this set receive 404 mcp-set-unavailable until it is enabled.".into(),
                button: "Create tool set",
            })
        }
        "edit" => {
            if is_reserved_mcp_set_name(name) {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!(
                        "Built-in tool set '{name}' cannot be edited; copy it under a new name."
                    ),
                ));
            }
            let Some(existing) = find_operator(snapshot, name) else {
                return Err((
                    StatusCode::NOT_FOUND,
                    format!("Tool set '{name}' was not found for this tenant."),
                ));
            };
            if existing.retired {
                return Err((
                    StatusCode::CONFLICT,
                    format!("Tool set '{name}' is retired and cannot be edited."),
                ));
            }
            let raw_tools = parse_tools_query(query);
            validate_tools(&raw_tools).map_err(|e| (StatusCode::UNPROCESSABLE_ENTITY, e))?;
            let ordered: Vec<String> = resolve_tool_list(&raw_tools)
                .map_err(|_| (StatusCode::UNPROCESSABLE_ENTITY, "invalid tool list".into()))?
                .into_iter()
                .map(str::to_owned)
                .collect();
            let saved_membership: BTreeSet<&str> =
                existing.tools.iter().map(String::as_str).collect();
            let proposed_membership: BTreeSet<&str> = ordered.iter().map(String::as_str).collect();
            if saved_membership == proposed_membership && existing.tools.len() == ordered.len() {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    "Select a different tool list to save a new version.".into(),
                ));
            }
            let cur_refs: Vec<&str> = existing.tools.iter().map(String::as_str).collect();
            let new_refs: Vec<&str> = ordered.iter().map(String::as_str).collect();
            let current_tools_html = format_tool_codes(&cur_refs);
            let proposed_tools_html = format_tool_codes(&new_refs);
            let next_version = existing.current_version + 1;
            Ok(PreparedReview {
                change: ReviewedToolSetChange {
                    action: ReviewedToolSetAction::Edit,
                    name: name.to_string(),
                    tools: ordered,
                    expected: ExpectedToolSetState::Operator {
                        version: existing.current_version,
                        enabled: existing.enabled,
                        retired: false,
                    },
                },
                summary_rows: vec![
                    ("action", "edit".into()),
                    ("set", format!("<code>{}</code>", esc(name))),
                    ("URL", format!("<code>{}</code>", esc(&set_url(name)))),
                    (
                        "version",
                        format!("{} -> {}", existing.current_version, next_version),
                    ),
                    (
                        "status",
                        if existing.enabled {
                            "enabled (unchanged)"
                        } else {
                            "disabled (unchanged)"
                        }
                        .into(),
                    ),
                    ("current tools", current_tools_html),
                    ("proposed tools", proposed_tools_html),
                ],
                consequence: "Saves a new immutable version without changing enablement. Adding a tool widens what tokens already issued for this set can list and call within their scopes.".into(),
                button: "Save new version",
            })
        }
        "enable" | "disable" => {
            let target_enabled = action_raw == "enable";
            let action_enum = if target_enabled {
                ReviewedToolSetAction::Enable
            } else {
                ReviewedToolSetAction::Disable
            };
            if let Some(set) = builtin(name) {
                let on = match name {
                    OPERATOR => snapshot.operator_enabled,
                    AUDIT => snapshot.audit_enabled,
                    #[cfg(feature = "code-mode")]
                    EVIDENCE => snapshot.evidence_enabled,
                    _ => snapshot.research_enabled,
                };
                if on == target_enabled {
                    return Err((
                        StatusCode::CONFLICT,
                        format!("Built-in set '{name}' is already {action_raw}d."),
                    ));
                }
                return Ok(PreparedReview {
                    change: ReviewedToolSetChange {
                        action: action_enum,
                        name: name.to_string(),
                        tools: Vec::new(),
                        expected: ExpectedToolSetState::Builtin {
                            enabled: on,
                        },
                    },
                    summary_rows: vec![
                        ("action", action_raw.to_string()),
                        ("set", format!("<code>{name}</code> (built-in)")),
                        ("URL", format!("<code>{}</code>",set_url(name))),
                        ("version", format!("{} (unchanged)",set.version)),
                        (
                            "status",
                            format!(
                                "{} -> {}",
                                if on {
                                    "enabled"
                                } else {
                                    "disabled"
                                },
                                if target_enabled { "enabled" } else { "disabled" }
                            ),
                        ),
                    ],
                    consequence: if name == "evidence" {
                        if target_enabled { "Enables POST /mcp/evidence. The compute switch is separate." }
                        else { "Disables POST /mcp/evidence. Other sets are unchanged." }
                    } else if name == OPERATOR {
                        if target_enabled {
                            "Enables the operator set at POST /mcp/operator."
                        } else {
                            "Disables the operator set at POST /mcp/operator."
                        }
                    } else if name == AUDIT {
                        if target_enabled {
                            "Enables the audit set at POST /mcp/audit."
                        } else {
                            "Disables the audit set at POST /mcp/audit."
                        }
                    } else if target_enabled {
                        "Re-enables built-in research at POST /mcp without changing its compiled version."
                    } else {
                        "Disables built-in research at POST /mcp (callers with the grant receive 404 mcp-set-unavailable). Other enabled sets continue serving."
                    }
                    .into(),
                    button: if name == "evidence" {
                        if target_enabled { "Enable evidence" } else { "Disable evidence" }
                    } else if name == OPERATOR {
                        if target_enabled { "Enable operator" } else { "Disable operator" }
                    } else if name == AUDIT {
                        if target_enabled { "Enable audit" } else { "Disable audit" }
                    } else if target_enabled {
                        "Enable research"
                    } else {
                        "Disable research"
                    },
                });
            }
            if is_reserved_mcp_set_name(name) {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!("Built-in tool set '{name}' is not available in this Server version."),
                ));
            }
            let Some(existing) = find_operator(snapshot, name) else {
                return Err((
                    StatusCode::NOT_FOUND,
                    format!("Tool set '{name}' was not found for this tenant."),
                ));
            };
            if existing.retired {
                return Err((
                    StatusCode::CONFLICT,
                    format!("Tool set '{name}' is retired and cannot be enabled or disabled."),
                ));
            }
            if existing.enabled == target_enabled {
                return Err((
                    StatusCode::CONFLICT,
                    format!("Tool set '{name}' is already {action_raw}d."),
                ));
            }
            Ok(PreparedReview {
                change: ReviewedToolSetChange {
                    action: action_enum,
                    name: name.to_string(),
                    tools: Vec::new(),
                    expected: ExpectedToolSetState::Operator {
                        version: existing.current_version,
                        enabled: existing.enabled,
                        retired: false,
                    },
                },
                summary_rows: vec![
                    ("action", action_raw.to_string()),
                    ("set", format!("<code>{}</code>", esc(name))),
                    ("URL", format!("<code>{}</code>", esc(&set_url(name)))),
                    ("version", format!("{} (unchanged)", existing.current_version)),
                    (
                        "status",
                        format!(
                            "{} -> {}",
                            if existing.enabled {
                                "enabled"
                            } else {
                                "disabled"
                            },
                            if target_enabled { "enabled" } else { "disabled" }
                        ),
                    ),
                ],
                consequence: if target_enabled {
                    "Enables this set at its URL on the next request without restart or version change."
                } else {
                    "Disables this set at its URL without changing its version. Callers with the grant receive 404 mcp-set-unavailable."
                }
                .into(),
                button: if target_enabled {
                    "Enable tool set"
                } else {
                    "Disable tool set"
                },
            })
        }
        "retire" => {
            if is_reserved_mcp_set_name(name) {
                return Err((
                    StatusCode::UNPROCESSABLE_ENTITY,
                    format!("Built-in tool set '{name}' cannot be retired."),
                ));
            }
            let Some(existing) = find_operator(snapshot, name) else {
                return Err((
                    StatusCode::NOT_FOUND,
                    format!("Tool set '{name}' was not found for this tenant."),
                ));
            };
            if existing.retired {
                return Err((
                    StatusCode::CONFLICT,
                    format!("Tool set '{name}' is already retired."),
                ));
            }
            Ok(PreparedReview {
                change: ReviewedToolSetChange {
                    action: ReviewedToolSetAction::Retire,
                    name: name.to_string(),
                    tools: Vec::new(),
                    expected: ExpectedToolSetState::Operator {
                        version: existing.current_version,
                        enabled: existing.enabled,
                        retired: false,
                    },
                },
                summary_rows: vec![
                    ("action", "retire".into()),
                    ("set", format!("<code>{}</code>", esc(name))),
                    ("URL", format!("<code>{}</code>", esc(&set_url(name)))),
                    ("version", format!("{} (unchanged)", existing.current_version)),
                    ("status", "retired (permanent)".into()),
                ],
                consequence: "Retiring is permanent: this set is disabled, cannot be edited or re-enabled, and its name cannot be reused in this tenant.".into(),
                button: "Retire tool set",
            })
        }
        _ => Err((
            StatusCode::UNPROCESSABLE_ENTITY,
            "Choose a supported action: create, copy, edit, enable, disable or retire.".into(),
        )),
    }
}

#[cfg(feature = "code-mode")]
async fn prepare_compute_review(
    state: &AppState,
    admin: &AdminCtx,
    action: &str,
) -> Result<PreparedReview, (StatusCode, String)> {
    let previous = compute::read(state, &admin.tenant.tenant_id)
        .await
        .map_err(|_| {
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Cannot read the Code Mode switch.".into(),
            )
        })?;
    let on = action == "compute-on";
    if previous.enabled == on {
        return Err((
            StatusCode::CONFLICT,
            "The switch has changed. Review its current state.".into(),
        ));
    }
    Ok(PreparedReview {
        change: ReviewedToolSetChange {
            name: COMPUTE_KEY.into(),
            action: if on { ReviewedToolSetAction::Enable } else { ReviewedToolSetAction::Disable },
            expected: ExpectedToolSetState::Compute{enabled:previous.enabled},
            tools: Vec::new(),
        },
        summary_rows: vec![
            ("tool","<code>compute_evidence</code>".into()),
            ("tenant",esc(&admin.tenant.tenant_id)),
            ("switch",if on {"off to on"} else {"on to off"}.into()),
        ],
        consequence: if on {
            "Allows describe and run in every enabled set containing compute_evidence for this tenant. Each call still needs a configured worker, set grant, scopes and evidence access."
        } else {
            "Stops describe and run for this tenant across every tool set. Server checks the switch again before releasing results."
        }.into(),
        button: if on {"Turn Code Mode on"} else {"Turn Code Mode off"},
    })
}

/// `GET /admin/mcp/tool-sets/review`.
async fn review_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    if admin.read_only() {
        return states::refusal_page(
            &admin,
            ACTIVE,
            "Review tool set change",
            FormRefusal::ReadOnly,
            (PATH, "Back to Tool sets"),
        );
    }
    if state.mcp.settings.tool_sets_file.is_some() {
        return review_error(
            &admin,
            StatusCode::FORBIDDEN,
            "Tool sets are read-only while MUNARIUM_MCP_TOOL_SETS_FILE is configured.",
        );
    }
    if !state.mcp.settings.enabled || !state.mcp.settings.tool_sets_enabled {
        return review_error(
            &admin,
            StatusCode::FORBIDDEN,
            "Enable MUNARIUM_MCP and MUNARIUM_MCP_TOOL_SETS before changing tool sets.",
        );
    }
    if !has_console_store(&state) {
        return review_error(
            &admin,
            StatusCode::CONFLICT,
            "Saving tool sets requires the PostgreSQL store.",
        );
    }
    let snapshot = match load_tenant_snapshot(&state, &admin.tenant.tenant_id).await {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                render(
                    &admin,
                    ACTIVE,
                    "Review tool set change",
                    &super::store_note(&error),
                ),
            )
                .into_response();
        }
    };
    #[cfg(not(feature = "code-mode"))]
    let review = prepare_review(&snapshot, &query);
    #[cfg(feature = "code-mode")]
    let review = match query.get("action").map(String::as_str) {
        Some(action @ ("compute-on" | "compute-off")) => {
            prepare_compute_review(&state, &admin, action).await
        }
        _ => prepare_review(&snapshot, &query),
    };
    let prepared = match review {
        Ok(prepared) => prepared,
        Err((status, message)) => return review_error(&admin, status, &message),
    };
    let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&prepared.change).unwrap_or_default());
    let revision = change_revision(&encoded);
    let action_key = audit_action(prepared.change.action).key();
    let fields = format!(
        r#"<input type="hidden" name="change" value="{}">
<label>Decision ID <input type="text" name="decision_id" maxlength="{MAX_DECISION_ID}" autocomplete="off" required></label>
<label>Reason (optional) <input type="text" name="reason" maxlength="{MAX_REASON}" autocomplete="off"></label>"#,
        esc(&encoded),
    );
    let (title, target_label) = (action_title(prepared.change.action), "the set name");
    #[cfg(feature = "code-mode")]
    let (title, target_label) = match &prepared.change.expected {
        ExpectedToolSetState::Compute { .. } => ("Review Code Mode switch", "the switch name"),
        _ => (title, target_label),
    };
    let confirm_form = states::tier_c_review(
        &admin,
        &Review {
            action: action_key,
            target: &prepared.change.name,
            revision: &revision,
            confirm_path: CONFIRM,
            button: prepared.button,
            back: (PATH, "Back to Tool sets (nothing changes)"),
            fields: &fields,
        },
        target_label,
    );
    let body = format!(
        r#"<div class="card">{}</div>
<div class="notice">{}</div>
{confirm_form}"#,
        kv(&prepared.summary_rows),
        esc(&prepared.consequence),
    );
    render(&admin, ACTIVE, title, &body)
}

#[derive(Default, serde::Deserialize)]
struct ConfirmForm {
    #[serde(default)]
    _csrf: String,
    #[serde(default)]
    plan: String,
    #[serde(default)]
    change: String,
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    decision_id: String,
    #[serde(default)]
    reason: String,
}

fn decode_change(raw: &str) -> Option<ReviewedToolSetChange> {
    if raw.len() > 8192 {
        return None;
    }
    let bytes = URL_SAFE_NO_PAD.decode(raw).ok()?;
    serde_json::from_slice(&bytes).ok()
}

struct ConfirmedChange<'a> {
    change: ReviewedToolSetChange,
    decision_id: &'a str,
    reason: Option<&'a str>,
}

fn validate_confirmation<'a>(
    state: &AppState,
    admin: &AdminCtx,
    form: Option<&'a ConfirmForm>,
) -> Result<ConfirmedChange<'a>, (Completion, Response)> {
    if admin.read_only() {
        return Err(super::console_actions::view_refusal(
            admin,
            ACTIVE,
            TITLE,
            "view-only passthrough — tool set changes require the mgmt role on /admin",
        ));
    }
    let Some(form) = form else {
        return Err(Completion::Refused("invalid-form").respond(review_error(
            admin,
            StatusCode::BAD_REQUEST,
            "Invalid confirmation form.",
        )));
    };
    if let Err(refusal) = states::check_tier_a(admin, &form._csrf) {
        return Err(Completion::Refused("csrf").respond(states::refusal_page(
            admin,
            ACTIVE,
            TITLE,
            refusal,
            (PATH, "Back to Tool sets"),
        )));
    }
    if state.mcp.settings.tool_sets_file.is_some() {
        return Err(Completion::Refused("file-mode-read-only").respond(review_error(
            admin,
            StatusCode::FORBIDDEN,
            "Tool sets are read-only while MUNARIUM_MCP_TOOL_SETS_FILE is configured. Nothing changed.",
        )));
    }
    if !state.mcp.settings.enabled || !state.mcp.settings.tool_sets_enabled {
        return Err(Completion::Refused("tool-sets-disabled").respond(review_error(
            admin,
            StatusCode::FORBIDDEN,
            "Enable MUNARIUM_MCP and MUNARIUM_MCP_TOOL_SETS before changing tool sets. Nothing changed.",
        )));
    }
    let Some(change) = decode_change(&form.change) else {
        return Err(Completion::Refused("invalid-form").respond(review_error(
            admin,
            StatusCode::UNPROCESSABLE_ENTITY,
            "The reviewed change data is invalid. Review the change again.",
        )));
    };
    let decision_id = form.decision_id.trim();
    if decision_id.is_empty() || decision_id.len() > MAX_DECISION_ID || decision_id.contains('\0') {
        return Err(
            Completion::Refused("decision-id-required").respond(review_error(
                admin,
                StatusCode::UNPROCESSABLE_ENTITY,
                "Enter a decision ID (1 to 128 bytes, without NUL). Nothing changed.",
            )),
        );
    }
    let reason = form.reason.trim();
    if reason.len() > MAX_REASON || reason.contains('\0') {
        return Err(Completion::Refused("invalid-form").respond(review_error(
            admin,
            StatusCode::UNPROCESSABLE_ENTITY,
            "Enter a reason of at most 512 bytes, without NUL. Nothing changed.",
        )));
    }
    if let Err(refusal) = states::check_tier_c(
        admin,
        &form._csrf,
        audit_action(change.action).key(),
        &change.name,
        &change_revision(&form.change),
        &form.plan,
        &form.confirm,
    ) {
        let code = match refusal {
            FormRefusal::TypedMismatch => "confirmation-mismatch",
            FormRefusal::StalePlan => "stale-plan",
            FormRefusal::Csrf => "csrf",
            FormRefusal::ReadOnly => "view-only",
        };
        return Err(Completion::Refused(code).respond(states::refusal_page(
            admin,
            ACTIVE,
            action_title(change.action),
            refusal,
            (PATH, "Back to Tool sets"),
        )));
    }
    Ok(ConfirmedChange {
        change,
        decision_id,
        reason: (!reason.is_empty()).then_some(reason),
    })
}

/// `POST /admin/mcp/tool-sets/confirm`.
async fn confirm_change(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    form: Result<Form<ConfirmForm>, FormRejection>,
) -> Response {
    let attempt = ServerAction::McpToolSetAttempt;
    let admin = match super::console_actions::action_auth(&state, &headers, attempt).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let form = form.as_ref().ok().map(|Form(form)| form);
    let ConfirmedChange {
        change,
        decision_id,
        reason,
    } = match validate_confirmation(&state, &admin, form) {
        Ok(confirmed) => confirmed,
        Err(refusal) => {
            return console_audit::record_action(
                &state,
                &admin,
                attempt,
                std::future::ready(refusal),
            )
            .await;
        }
    };
    let server_action = ServerAction::McpToolSet {
        action: audit_action(change.action),
        target: Some(&change.name),
        decision: Some((decision_id, reason)),
    };
    console_audit::record_action(&state, &admin, server_action, async {
        let actor_uid = admin
            .operator
            .as_ref()
            .map_or("admin-console", |operator| operator.subject.as_str());
        match apply_reviewed_change(
            &state,
            &admin.tenant.tenant_id,
            &change,
            actor_uid,
            decision_id,
        )
        .await
        {
            Ok(_) => Completion::Ok.respond(Redirect::to(PATH).into_response()),
            Err(ApplyToolSetError::ReadOnlyFile) => Completion::Refused("file-mode-read-only")
                .respond(review_error(
                    &admin,
                    StatusCode::FORBIDDEN,
                    "Tool sets are read-only while MUNARIUM_MCP_TOOL_SETS_FILE is configured.",
                )),
            Err(ApplyToolSetError::Disabled) => {
                Completion::Refused("tool-sets-disabled").respond(review_error(
                    &admin,
                    StatusCode::FORBIDDEN,
                    "Tool sets are disabled on this replica.",
                ))
            }
            Err(ApplyToolSetError::StoreUnavailable(msg)) => Completion::Refused(
                "store-unavailable",
            )
            .respond(review_error(&admin, StatusCode::CONFLICT, &msg)),
            Err(ApplyToolSetError::NotFound(name)) => {
                Completion::Refused("not-found").respond(review_error(
                    &admin,
                    StatusCode::NOT_FOUND,
                    &format!("Tool set '{name}' was not found for this tenant."),
                ))
            }
            Err(ApplyToolSetError::Invalid(msg)) => Completion::Refused("invalid-input")
                .respond(review_error(&admin, StatusCode::UNPROCESSABLE_ENTITY, &msg)),
            Err(ApplyToolSetError::Stale(msg)) => Completion::Refused("stale-state")
                .respond(review_error(&admin, StatusCode::CONFLICT, &msg)),
            Err(ApplyToolSetError::Storage(error)) => Completion::Failed.respond(
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    render(&admin, ACTIVE, TITLE, &super::store_note(&error)),
                )
                    .into_response(),
            ),
        }
    })
    .await
}

#[cfg(feature = "code-mode")]
async fn compute_panel(state: &AppState, admin: &AdminCtx) -> String {
    let settings = &state.mcp.settings;
    let tenant = &admin.tenant.tenant_id;
    let active = settings.enabled && settings.tool_sets_enabled;
    let switch = if active {
        Some(compute::read(state, tenant).await)
    } else {
        None
    };
    let current = switch.as_ref().and_then(|result| result.as_ref().ok());
    let mut rows = vec![
        ("MCP", if settings.enabled { "on" } else { "off" }.into()),
        (
            "Named sets",
            if settings.tool_sets_enabled {
                "on"
            } else {
                "off"
            }
            .into(),
        ),
        (
            "Code Mode switch",
            match &switch {
                None => "inactive".into(),
                Some(Err(reason)) => format!("{} (treated as off)", esc(reason)),
                Some(Ok(s)) if s.enabled => "on".into(),
                Some(Ok(_)) => "off".into(),
            },
        ),
        (
            "Changed by",
            current
                .and_then(|s| s.changed_by.as_deref())
                .map(esc)
                .unwrap_or_else(|| "—".into()),
        ),
    ];
    if let Some(id) = current.and_then(|s| s.decision_id.as_deref()) {
        rows.push(("File decision", esc(id)));
    }
    let worker = if settings.compute.is_none() {
        "not configured".to_string()
    } else if !active {
        "configured, probe inactive".to_string()
    } else if let Some(version) = crate::mcp_compute::worker_version(state).await {
        format!("reachable · <code>{}</code>", esc(&version))
    } else {
        "configured but unreachable. Calls can fail even while the tool is listed.".into()
    };
    rows.push(("Compute worker", worker));
    let set = if !active {
        "inactive"
    } else {
        match crate::mcp_tool_sets::resolve_for_request(state, tenant, EVIDENCE, true).await {
            Ok(_) => "enabled",
            Err(ResolveError::Unavailable(reason)) => reason.label(),
            Err(ResolveError::Storage(_)) => "unknown",
        }
    };
    rows.push(("Evidence set", set.into()));
    let controls = if settings.tool_sets_file.is_some() {
        "<p>Read-only. Change the switch and its operator and decision ID in the tool sets file.</p>".into()
    } else if active && has_console_store(state) {
        let mut links = format!(r#"<a href="{PATH}/history/{COMPUTE_KEY}">Switch history</a>"#);
        if let Some(s) = current.filter(|_| !admin.read_only()) {
            let next = if s.enabled { "off" } else { "on" };
            links.push_str(&format!(
                r#" · <a href="{REVIEW}?action=compute-{next}">Review turning Code Mode {next}</a>"#
            ));
        }
        links
    } else {
        "<p>Managing the switch requires PostgreSQL, MCP and named tool sets.</p>".into()
    };
    let details = kv(&rows);
    format!(
        r#"<div class="card"><h2>Code Mode</h2><p>The switch controls <code>compute_evidence</code> in every set for this tenant. The evidence set has its own enablement. A worker and a set containing the tool are required. Preview a credential below to check its grants.</p>{details}{controls}</div>"#
    )
}

/// `GET /admin/mcp/tool-sets`.
async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let catalog = Panel::Ok(catalog_table()).render();
    let sets = if state.mcp.settings.tool_sets_file.is_some() {
        file_panel(&state.mcp.settings, &admin.tenant.tenant_id)
    } else {
        store_panel(&state, &admin).await
    };
    #[cfg(feature = "code-mode")]
    let sets = format!("{}{}", compute_panel(&state, &admin).await, sets);
    let preview = preview_form(&admin);
    let body = format!(
        r#"<div class="card"><h2>Compiled tool catalog</h2><p class="muted">Every MCP tool is compiled into Server with a fixed description and schema. Entry also requires the <code>mcp</code> scope; a set selects one to seven tools.</p>{catalog}</div>{sets}{preview}"#
    );
    render(&admin, ACTIVE, TITLE, &body)
}

#[cfg(test)]
mod correction_tests {
    use super::*;

    #[cfg(feature = "code-mode")]
    #[test]
    fn evidence_review_uses_its_own_state_and_route() {
        let snapshot = TenantToolSetsSnapshot {
            research_enabled: true,
            audit_enabled: true,
            operator_enabled: true,
            evidence_enabled: false,
            operator_sets: Vec::new(),
        };
        let query = HashMap::from([
            ("name".into(), "evidence".into()),
            ("action".into(), "enable".into()),
        ]);
        let review = prepare_review(&snapshot, &query).unwrap();
        assert_eq!(review.button, "Enable evidence");
        assert!(review.consequence.contains("POST /mcp/evidence"));
        assert_eq!(
            review.change.expected,
            ExpectedToolSetState::Builtin { enabled: false }
        );
    }

    #[test]
    fn a3_review_saves_removal_of_an_absent_tool_and_refuses_unchanged_membership() {
        let mut snapshot = TenantToolSetsSnapshot {
            research_enabled: true,
            audit_enabled: true,
            operator_enabled: true,
            #[cfg(feature = "code-mode")]
            evidence_enabled: false,
            operator_sets: vec![OperatorToolSetRecord {
                name: "support-desk".into(),
                current_version: 3,
                enabled: false,
                retired: false,
                updated_by: "library-operator".into(),
                tools: vec!["search".into(), "older-catalog-choice".into()],
            }],
        };
        let query = HashMap::from([
            ("action".into(), "edit".into()),
            ("name".into(), "support-desk".into()),
            ("tool_search".into(), "on".into()),
        ]);
        let prepared =
            prepare_review(&snapshot, &query).expect("removing a saved tool needs review");
        assert_eq!(prepared.change.tools, ["search"]);
        assert_eq!(
            prepared.change.expected,
            ExpectedToolSetState::Operator {
                version: 3,
                enabled: false,
                retired: false
            }
        );
        assert!(prepared
            .summary_rows
            .iter()
            .any(|(_, value)| value.contains("older-catalog-choice")));

        snapshot.operator_sets[0].tools = vec!["get_evidence".into(), "search".into()];
        let mut reordered = query.clone();
        reordered.insert("tool_get_evidence".into(), "on".into());
        assert!(matches!(
            prepare_review(&snapshot, &reordered),
            Err((StatusCode::UNPROCESSABLE_ENTITY, _))
        ));
    }

    #[test]
    fn a3_review_refuses_unknown_checkbox_choices() {
        let snapshot = TenantToolSetsSnapshot {
            research_enabled: true,
            audit_enabled: true,
            operator_enabled: true,
            #[cfg(feature = "code-mode")]
            evidence_enabled: false,
            operator_sets: vec![],
        };
        let known = HashMap::from([
            ("action".into(), "create".into()),
            ("name".into(), "support-desk".into()),
            ("tool_search".into(), "on".into()),
        ]);
        assert!(prepare_review(&snapshot, &known).is_ok());

        let mut unknown = known.clone();
        unknown.insert("tool_older-catalog-choice".into(), "on".into());
        let mut mixed = HashMap::from([
            ("action".into(), "create".into()),
            ("name".into(), "support-desk".into()),
            ("tools".into(), "search".into()),
        ]);
        mixed.insert("tool_older-catalog-choice".into(), "on".into());
        let refusals = [&unknown, &mixed].map(|query| {
            matches!(
                prepare_review(&snapshot, query),
                Err((StatusCode::UNPROCESSABLE_ENTITY, ref message)) if message.contains("older-catalog-choice")
            )
        });
        assert_eq!(
            refusals,
            [true, true],
            "unknown checkbox alone or with a CSV choice"
        );
    }
}
