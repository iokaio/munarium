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
    let Ok(attempt) = state
        .console_audit
        .begin(&tenant, None, super::SignInKind::Token, None, action)
        .await
    else {
        tracing::error!("could not begin console action refusal audit");
        return Err(response);
    };
    Err(attempt
        .finish_response(
            &state.console_audit,
            Completion::Refused("forbidden"),
            response,
        )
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
            format!(r#"<code><a href="/admin/matrix/journal?request_id={request_id}">{request_id}</a></code>"#)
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

#[derive(serde::Deserialize)]
pub(super) struct PageQuery {
    #[serde(flatten)]
    report: ReportQuery,
    request_id: Option<uuid::Uuid>,
}

pub(super) async fn page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    query: Result<Query<PageQuery>, QueryRejection>,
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
    let PageQuery {
        report: query,
        request_id: filter_id,
    } = query;
    let mut body = filter_form(&query);
    if let Some(id) = filter_id {
        let _ = write!(
            body,
            r#"<p>Request <code>{id}</code> &middot; <a href="{PATH}">All console actions</a></p>"#
        );
    }
    let (status, panel) = match state
        .console_audit
        .list_matching(&admin.tenant.tenant_id, &query, filter_id)
        .await
    {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AuthMode, StoreKind};
    use crate::dashboard::SignInKind;
    use axum::{body::Body, http::Request};
    use tower::ServiceExt;

    async fn request_filter(database: Option<String>) {
        let auth = AuthMode::Static(vec![
            (
                "s10-fixture-a".into(),
                "s10-a".into(),
                crate::config::StaticRole::Mgmt,
            ),
            (
                "s10-fixture-b".into(),
                "s10-b".into(),
                crate::config::StaticRole::Mgmt,
            ),
        ]);
        let mut config = crate::providers_api::usage_tests::test_config(None, auth, false);
        if let Some(url) = database {
            config.store = StoreKind::Postgres;
            config.database_url = Some(url);
        }
        let state = AppState::new(config).await.unwrap();
        let tenant = state.authenticate(Some("s10-fixture-a")).unwrap();
        let attempt = state
            .console_audit
            .begin(
                &tenant,
                None,
                SignInKind::Token,
                None,
                ServerAction::SignOut,
            )
            .await
            .unwrap();
        attempt
            .finish(&state.console_audit, Completion::Ok)
            .await
            .unwrap();
        let id = state
            .console_audit
            .list(&tenant.tenant_id, &ReportQuery::default())
            .await
            .unwrap()
            .rows[0]
            .id;
        state
            .console_audit
            .begin(&tenant, None, SignInKind::Token, None, ServerAction::SignIn)
            .await
            .unwrap()
            .finish(&state.console_audit, Completion::Ok)
            .await
            .unwrap();

        let path = format!("{PATH}?request_id={id}");
        for (token, expected) in [("s10-fixture-a", true), ("s10-fixture-b", false)] {
            let response = crate::rest::router(state.clone())
                .oneshot(
                    Request::builder()
                        .uri(&path)
                        .header("authorization", format!("Bearer {token}"))
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            let body = std::str::from_utf8(&body).unwrap();
            assert_eq!(body.contains(">sign-out</td>"), expected);
            assert!(!body.contains(">sign-in</td>"));
            assert_eq!(
                body.contains("No console actions match these filters."),
                !expected
            );
        }
    }

    #[tokio::test]
    async fn s10_request_filter_is_tenant_scoped() {
        request_filter(None).await;
    }

    #[tokio::test]
    #[ignore = "requires a disposable PostgreSQL using MUNARIUM_TEST_DATABASE_URL"]
    async fn s10_request_filter_postgres() {
        request_filter(Some(std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap())).await;
    }
}
