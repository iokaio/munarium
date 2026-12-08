// SPDX-License-Identifier: Apache-2.0
//! Tenant-scoped operator history.

use std::{fmt::Write as _, sync::Arc};

use axum::{
    extract::{rejection::QueryRejection, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Router,
};

use super::{
    inventory::urlencode,
    states::{stacked_table, Panel},
};
use crate::{
    charts::esc,
    console_audit::{self, Completion, ReportQuery, ServerAction},
    state::AppState,
};

const PATH: &str = "/admin/console-actions";
const ACTIVE: &str = "console actions";
const TITLE: &str = "Console actions";

pub(super) fn view_refusal(
    admin: &super::AdminCtx,
    active: &str,
    title: &str,
    passthrough: &str,
) -> (Completion, Response) {
    let response = if admin
        .operator
        .as_ref()
        .is_some_and(|o| o.role == super::ConsoleRole::View)
    {
        (
            StatusCode::FORBIDDEN,
            super::notice(
                admin,
                active,
                title,
                "Your console role is view. This action requires mgmt.",
            ),
        )
            .into_response()
    } else {
        super::notice(admin, active, title, passthrough)
    };
    Completion::Refused("view-only").respond(response)
}

/// Preserve the normal console authorization result. A valid static
/// credential with the wrong role still supplies a verified audit tenant.
pub(super) async fn action_auth(
    state: &AppState,
    headers: &HeaderMap,
    action: ServerAction<'_>,
) -> Result<super::AdminCtx, Response> {
    let response = match super::admin_auth(state, headers).await {
        Ok(admin) => return Ok(admin),
        Err(response) => response,
    };
    let credential = crate::rest::bearer(headers).map(String::from).or_else(|| {
        (!state.console.settings.sessions())
            .then(|| super::cookie_token(state, headers))
            .flatten()
    });
    let Ok(tenant) = state.authenticate(credential.as_deref()) else {
        return Err(response);
    };
    if tenant.require_mgmt().is_ok() {
        return Err(response);
    }
    let Ok(attempt) =
        console_audit::begin(state, &tenant, None, super::SignInKind::Token, None, action).await
    else {
        tracing::error!("could not begin console action refusal audit");
        return Err(response);
    };
    Err(attempt
        .finish_response(state, Completion::Refused("forbidden"), response)
        .await)
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(PATH, get(page))
}

fn filters(q: &ReportQuery) -> [(&str, &str, Option<String>); 6] {
    [
        ("operator", "operator subject", q.operator.clone()),
        ("product", "product", q.product.clone()),
        ("action", "action", q.action.clone()),
        ("outcome", "outcome", q.outcome.clone()),
        ("from", "from (RFC 3339)", q.from.map(|t| t.to_rfc3339())),
        ("to", "to (RFC 3339)", q.to.map(|t| t.to_rfc3339())),
    ]
}

fn filter_form(query: &ReportQuery) -> String {
    let mut html = format!(r#"<form class="action" method="get" action="{PATH}">"#);
    for (name, label, value) in filters(query) {
        let value = esc(value.as_deref().unwrap_or_default());
        let _ = write!(
            html,
            r#"<label>{label} <input type="text" name="{name}" value="{value}"></label>"#
        );
    }
    html.push_str(r#"<button type="submit">filter</button></form>"#);
    html
}

fn older_link(query: &ReportQuery, cursor: &str) -> String {
    let mut href = format!("{PATH}?cursor={}", urlencode(cursor));
    for (name, _, value) in filters(query) {
        if let Some(value) = value {
            let _ = write!(href, "&{name}={}", urlencode(&value));
        }
    }
    if let Some(limit) = query.limit {
        let _ = write!(href, "&limit={limit}");
    }
    format!(r#"<p><a href="{}">older actions →</a></p>"#, esc(&href))
}

fn render_rows(rows: &[console_audit::ConsoleAction]) -> String {
    let rows = rows.iter().map(|r| {
        let request_id = r.id.to_string();
        let request = if r.product == "matrix" {
            format!(r#"<a href="/admin/matrix/journal?request_id={request_id}"><code>{request_id}</code></a>"#)
        } else {
            format!("<code>{request_id}</code>")
        };
        vec![
            r.at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            esc(r.display_name.as_deref().or(r.subject.as_deref()).unwrap_or("shared credential")),
            esc(&r.auth_kind),
            esc(&r.product),
            esc(&r.action),
            esc(r.target.as_deref().unwrap_or("—")),
            esc(&r.outcome),
            esc(r.refusal_code.as_deref().unwrap_or("—")),
            request,
        ]
    }).collect::<Vec<_>>();
    stacked_table(
        &[
            "time",
            "operator",
            "sign-in kind",
            "product",
            "action",
            "target",
            "outcome",
            "code",
            "request id",
        ],
        &rows,
        "",
    )
}

pub(super) async fn page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    query: Result<Query<ReportQuery>, QueryRejection>,
) -> Response {
    let admin = match super::admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let request_id = crate::middleware::new_request_id();
    let query = match query {
        Ok(Query(query)) => query,
        Err(_) => {
            let panel = Panel::Error {
                message: "Check the filters and use RFC 3339 for timestamps.",
                request_id: &request_id,
            };
            return (
                StatusCode::BAD_REQUEST,
                super::render(&admin, ACTIVE, TITLE, &panel.render()),
            )
                .into_response();
        }
    };
    let mut body = filter_form(&query);
    let (status, panel) = match console_audit::list(&state, &admin.tenant.tenant_id, &query).await {
        Ok(report) if report.rows.is_empty() => (
            StatusCode::OK,
            Panel::Empty {
                appears: "No console actions match these filters.",
                creates: "Token issues, revocations and step approvals appear here when attempted.",
            },
        ),
        Ok(report) => {
            let mut table = render_rows(&report.rows);
            if let Some(cursor) = report.next_cursor {
                table.push_str(&older_link(&query, &cursor));
            }
            (StatusCode::OK, Panel::Ok(table))
        }
        Err(munarium_core::KernelError::InvalidInput(_)) => (
            StatusCode::BAD_REQUEST,
            Panel::Error {
                message: "Check that the start precedes the end and the paging values are valid.",
                request_id: &request_id,
            },
        ),
        Err(_) => {
            tracing::error!(%request_id, "could not read console action audit");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Panel::Error {
                    message: "Console actions could not be loaded. Try again.",
                    request_id: &request_id,
                },
            )
        }
    };
    body.push_str(&panel.render());
    (status, super::render(&admin, ACTIVE, TITLE, &body)).into_response()
}
