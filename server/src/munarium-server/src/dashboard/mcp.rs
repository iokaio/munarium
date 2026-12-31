// SPDX-License-Identifier: Apache-2.0
//! The MCP page (ClearView §9.3): read-only agent activity and the tokens
//! that can enter the endpoint, each revocable through the existing U4
//! token-revocation review (`/admin/tokens/{jti}/revoke`, typed confirmation).
//! The page adds no action of its own; the console's management actions keep
//! their native roles. Every value from the store is escaped (U9).
//!
//! The exact whole-table read totals read a tenant's whole access history, so
//! they load on their own page and never delay this one.
//!
//! Every count shown is the signed-in tenant's. The replica's process-wide
//! MCP counters cover all tenants, so they are on the replica-scoped health
//! page instead, never here.

use super::{action, admin_auth, html_table, pill, render, store_note, Tone};
use crate::charts::esc;
use crate::evidence_reads::NoTotals;
use crate::state::AppState;
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::Response;
use std::sync::Arc;

const ACTIVE: &str = "mcp";
pub(super) const WHOLE_TABLE_READS_PATH: &str = "/admin/mcp/whole-table-reads";

/// Tokens carrying `mcp`, active only, newest first.
const TOKEN_LIMIT: i64 = 100;

fn when(t: &chrono::DateTime<chrono::Utc>) -> String {
    esc(&t.format("%Y-%m-%d %H:%M:%S UTC").to_string())
}

fn outcome_pill(o: Option<&str>) -> String {
    match o {
        Some("completed") => pill("completed", Tone::Good),
        Some("receipt") => pill("receipt", Tone::Neutral),
        Some("refused") | Some("conflict") => pill(o.unwrap_or_default(), Tone::Warn),
        Some("withheld") => pill("not executed", Tone::Warn),
        Some(other) => pill(other, Tone::Bad),
        None => pill("unknown", Tone::Bad),
    }
}

/// The endpoint's state on THIS replica, stated first.
fn mode_note(state: &AppState) -> String {
    let s = &state.mcp.settings;
    let text = if s.enabled {
        format!(
            "This replica serves POST /mcp (MUNARIUM_MCP=enabled) with up to {} MCP requests in flight. Generating tools: {}. New keyed work: {}. Responses are bounded to {} bytes. Tool calls run only after a confirmed durable admission record{}.",
            state.mcp.slot_capacity,
            if s.paid_tools { "enabled under the generation policy" } else { "recovery form only (MUNARIUM_MCP_PAID_TOOLS=disabled)" },
            match s.execution {
                crate::mcp::Execution::Enabled => "enabled",
                crate::mcp::Execution::RecoveryOnly => "recovery only",
            },
            s.result_max_bytes,
            if state.pg_pool().is_some() { "" } else { "; this replica has no durable store, so every tool call is refused" },
        )
    } else {
        "This replica does not serve MCP (MUNARIUM_MCP is unset or disabled): /mcp does not exist here. Rows below were written by replicas that had it enabled.".to_string()
    };
    let named = if s.enabled && s.tool_sets_enabled {
        "Named routes are enabled on this replica."
    } else {
        "Named routes are off on this replica."
    };
    let switch = if s.tool_sets_enabled {
        "enabled"
    } else {
        "disabled"
    };
    format!(
        r#"<div class="notice">{} <code>MUNARIUM_MCP_TOOL_SETS={switch}</code>. {named} <a href="/admin/mcp/tool-sets">Tool sets</a></div>"#,
        esc(&text)
    )
}

fn revocation_note(state: &AppState) -> String {
    let text = if state.config.token_revocation_check {
        "Revocation is enforced immediately: every replica checks the deny-list on each request (MUNARIUM_TOKEN_REVOCATION_CHECK=true), so a revoked token stops at its next MCP request."
    } else {
        "Revocation is recorded but NOT enforced on requests (MUNARIUM_TOKEN_REVOCATION_CHECK=false): a revoked token keeps working until it expires. Short token lifetimes bound that window."
    };
    format!(r#"<div class="notice">{}</div>"#, esc(text))
}

/// `GET /admin/mcp`.
pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let tenant = admin.tenant.tenant_id.clone();
    let activity = match crate::mcp_store::activity(&state, &tenant).await {
        Ok(a) => {
            let by_tool = html_table(
                &[
                    "tool",
                    "admitted (24 h)",
                    "completed",
                    "refused",
                    "unknown or pending",
                ],
                &a.by_tool
                    .iter()
                    .map(|(tool, n, done, refused, unknown)| {
                        vec![
                            format!("<code>{}</code>", esc(tool)),
                            esc(&n.to_string()),
                            esc(&done.to_string()),
                            esc(&refused.to_string()),
                            if *unknown > 0 {
                                pill(&unknown.to_string(), Tone::Warn)
                            } else {
                                esc("0")
                            },
                        ]
                    })
                    .collect::<Vec<_>>(),
            );
            let recent = html_table(
                &[
                    "invocation",
                    "tool",
                    "uid",
                    "form",
                    "admitted",
                    "outcome",
                    "status",
                    "recovers",
                ],
                &a.recent
                    .iter()
                    .map(|r| {
                        vec![
                            format!("<code>{}</code>", esc(&r.invocation_id)),
                            format!("<code>{}</code>", esc(&r.tool)),
                            esc(&r.uid),
                            esc(&r.form),
                            when(&r.admitted_at),
                            outcome_pill(r.outcome.as_deref()),
                            r.status
                                .map(|s| esc(&s.to_string()))
                                .unwrap_or_else(|| "—".into()),
                            r.original
                                .as_deref()
                                .map(|o| format!("<code>{}</code>", esc(o)))
                                .unwrap_or_else(|| "—".into()),
                        ]
                    })
                    .collect::<Vec<_>>(),
            );
            format!(
                r#"<div class="card"><h2>Tool calls by tool</h2>{by_tool}</div>
<div class="card"><h2>Keyed operations with an unknown outcome</h2><p>{}</p><p class="muted">An unknown outcome is never replayed. The caller recovers it with its own operation key; see the operator guide.</p></div>
<div class="card"><h2>Newest invocations</h2>{recent}<p class="muted">The newest {} admitted invocations. Arguments, results and evidence are never stored with them.</p></div>"#,
                if a.unknown > 0 {
                    pill(&a.unknown.to_string(), Tone::Warn)
                } else {
                    esc("0")
                },
                crate::mcp_store::ACTIVITY_LIMIT
            )
        }
        Err(e) => store_note(&e),
    };
    let whole_table_reads = render_whole_table_reads_link_card();
    let tokens = match mcp_tokens(&state, &tenant).await {
        Ok(rows) => render_mcp_tokens(&admin, &rows),
        Err(e) => store_note(&e),
    };
    let body = format!(
        r#"{}
<p class="muted">Every count on this page is this tenant's. This replica's MCP admission refusals, load shedding and dropped interaction records cover every tenant, so they are on the <a href="/admin/health">health</a> page.</p>
{activity}
{whole_table_reads}
<div class="card"><h2>Tokens that can enter MCP</h2>{}{tokens}<p class="muted">Unrevoked, unexpired tokens carrying the mcp scope (newest {TOKEN_LIMIT}). Revoking goes through the token review and its typed confirmation.</p></div>"#,
        mode_note(&state),
        revocation_note(&state),
    );
    render(&admin, ACTIVE, "MCP", &body)
}

/// `GET /admin/mcp/whole-table-reads`.
pub(super) async fn whole_table_reads_page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(c) => c,
        Err(r) => return r,
    };
    let totals = crate::evidence_reads::exact_totals(&state, &admin.tenant.tenant_id).await;
    let whole_table_reads = match &totals {
        Ok(summary) => render_whole_table_reads_card(summary),
        Err(NoTotals::Failed(e)) => format!(
            r#"<div class="card"><h2>Whole-table evidence reads</h2>{}</div>"#,
            store_note(e),
        ),
        Err(reason) => render_totals_unavailable_card(reason),
    };
    let body = format!(
        r#"<p class="muted">Every count on this page is this tenant's.</p>
{whole_table_reads}
<p><a href="/admin/mcp">Back to MCP</a></p>"#,
    );
    let mut response = render(&admin, ACTIVE, "MCP whole-table evidence reads", &body);
    if !matches!(totals, Ok(_) | Err(NoTotals::Failed(_))) {
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        response
            .headers_mut()
            .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    }
    response
}

/// The totals page without totals: why there are none and how to retry. It
/// shows no count, because a partial or older one would read as current.
fn render_totals_unavailable_card(reason: &NoTotals) -> String {
    let why = match reason {
        NoTotals::NoConnection => {
            "The shared database connections are in use. Try again in a few seconds."
        }
        NoTotals::TimeLimit => {
            "The query was stopped at its time limit. Try again when the database is less busy. If this repeats, an administrator can raise MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS."
        }
        _ => {
            "A query for exact totals is already running on this server, which runs one at a time. Try again in a few seconds."
        }
    };
    format!(
        r#"<div class="card"><h2>Whole-table evidence reads</h2><div class="notice">Exact totals are unavailable. {why}</div><p><a href="{WHOLE_TABLE_READS_PATH}">Load exact whole-table evidence read totals</a></p></div>"#,
    )
}

fn render_whole_table_reads_link_card() -> String {
    format!(
        r#"<div class="card"><h2>Whole-table evidence reads</h2><p>Exact tenant totals are not loaded on this page because computing them scans all retained row accesses for this tenant.</p><p><a href="{WHOLE_TABLE_READS_PATH}">Load exact whole-table evidence read totals</a></p></div>"#,
    )
}

#[derive(sqlx::FromRow)]
pub(super) struct McpTokenRow {
    pub(super) jti: String,
    pub(super) uid: String,
    pub(super) scopes: Vec<String>,
    pub(super) runbook_refs: Option<Vec<String>>,
    pub(super) mcp_sets: Option<Vec<String>>,
    pub(super) expires_at: chrono::DateTime<chrono::Utc>,
}

pub(super) fn render_mcp_tokens(admin: &super::AdminCtx, tokens: &[McpTokenRow]) -> String {
    let rows: Vec<Vec<String>> = tokens.iter().map(|row| {
        vec![
            format!("<code>{}</code>", esc(&row.jti)),
            esc(&row.uid),
            esc(&row.scopes.join(", ")),
            row.runbook_refs.as_ref().map(|refs| esc(&refs.join(", "))).unwrap_or_else(|| "any".into()),
            super::mcp_tool_sets::format_token_mcp_sets(row.mcp_sets.as_deref()),
            when(&row.expires_at),
            action(
                admin,
                format!(
                    r#"<form class="action" method="get" action="/admin/tokens/{}/revoke"><button type="submit" class="danger" aria-label="review revoking token {}">revoke…</button></form>"#,
                    esc(&super::path_segment(&row.jti)),
                    esc(&row.jti),
                ),
            ),
        ]
    }).collect();
    html_table(
        &[
            "jti",
            "uid",
            "scopes",
            "runbooks",
            "MCP tool sets",
            "expires",
            "action",
        ],
        &rows,
    )
}

async fn mcp_tokens(state: &AppState, tenant: &str) -> munarium_core::Result<Vec<McpTokenRow>> {
    let pool = crate::runbooks_api::pool(state)?;
    sqlx::query_as(
        "SELECT jti, uid, scopes, runbook_refs, mcp_sets, expires_at FROM access_tokens
          WHERE tenant_id = $1 AND 'mcp' = ANY(scopes) AND revoked_at IS NULL
            AND expires_at > now()
          ORDER BY issued_at DESC LIMIT $2",
    )
    .bind(tenant)
    .bind(TOKEN_LIMIT)
    .fetch_all(pool)
    .await
    .map_err(|e| munarium_core::KernelError::Storage(e.to_string()))
}

/// Render the tenant-scoped UX13 whole-table evidence read measurement card.
/// Shows the total, the seven row-size classes, and row accesses with no recorded
/// MCP call across all retained records; omits token ids, uids, evidence ids,
/// credentials and row content.
pub(super) fn render_whole_table_reads_card(
    summary: &crate::evidence_reads::WholeTableReadSummary,
) -> String {
    let by_size = html_table(
        &["rows in the table", "whole-table reads"],
        &crate::evidence_reads::TableSizeClass::ALL
            .iter()
            .map(|class| {
                vec![
                    esc(class.label()),
                    esc(&summary.count_for(*class).to_string()),
                ]
            })
            .collect::<Vec<_>>(),
    );
    format!(
        r#"<div class="card"><h2>Whole-table evidence reads</h2><p>{}</p>{by_size}
<p class="muted">All retained records of this tenant. Each token and table pair counts once when get_evidence replies cover every row. An empty table counts only after a page from row 0. Replies must fit the final size limit. Client receipt is unknown.</p>
<p>Row accesses with no recorded MCP call: {}</p>
<p class="muted">These records show that access was allowed for any kind of evidence. The request may still have failed before returning rows. These accesses do not count toward whole-table reads.</p></div>"#,
        summary.total, summary.unlinked_row_reads,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence_reads::{TableSizeClass, WholeTableReadSummary};

    /// UX13 console card check: verifies the card renders the total, all seven
    /// row-size classes with exact counts, row accesses with no recorded MCP call,
    /// the all-retained-records period statement, zero-state rendering, and no
    /// token, uid or evidence-id columns or values.
    #[test]
    fn whole_table_reads_card_renders_totals_size_classes_and_scope() {
        let summary = WholeTableReadSummary {
            total: 28,
            by_size: [1, 2, 3, 4, 5, 6, 7],
            unlinked_row_reads: 9,
        };
        let html = render_whole_table_reads_card(&summary);

        assert!(
            html.contains(r#"<div class="card">"#) && html.contains("Whole-table evidence reads"),
            "missing card heading: {html}"
        );
        assert!(
            html.contains(">28<") || html.contains("28"),
            "missing total count 28: {html}"
        );
        for (idx, class) in TableSizeClass::ALL.iter().enumerate() {
            let expected_row = format!("<td>{}</td><td>{}</td>", class.label(), idx + 1);
            assert!(
                html.contains(&expected_row),
                "missing size class row {expected_row}: {html}"
            );
        }
        let lower = html.to_ascii_lowercase();
        assert!(
            lower.contains("row accesses with no recorded mcp call: 9")
                && lower.contains("empty table counts only after a page from row 0")
                && lower.contains("failed before returning rows"),
            "missing unattributed row-read count and label: {html}"
        );
        assert!(
            lower.contains("all retained records"),
            "missing period statement (all retained records): {html}"
        );
        for forbidden in [
            "<th>jti</th>",
            "<th>uid</th>",
            "<th>evidence_id</th>",
            "<th>token</th>",
        ] {
            assert!(
                !lower.contains(forbidden),
                "card must not include identifier column {forbidden}: {html}"
            );
        }

        // Zero state still renders the card, zero total, all seven classes and scope.
        let empty = render_whole_table_reads_card(&WholeTableReadSummary::default());
        assert!(
            empty.contains("Whole-table evidence reads")
                && empty.to_ascii_lowercase().contains("all retained records"),
            "zero-state card must render heading and period: {empty}"
        );
        for class in TableSizeClass::ALL {
            let expected_row = format!("<td>{}</td><td>0</td>", class.label());
            assert!(
                empty.contains(&expected_row),
                "zero-state card missing {expected_row}: {empty}"
            );
        }
    }
}
