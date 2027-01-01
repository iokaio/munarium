// SPDX-License-Identifier: Apache-2.0
//! Matrix discovery, status, and presentation shared by the Matrix pages.

use super::super::{
    admin_auth_for_page,
    operators::matrix_failure_panel,
    path_segment, render, render_legacy_matrix, render_refreshing,
    states::{stacked_table, timestamp, Panel},
    AdminCtx, SignInKind,
};
use crate::{
    charts::esc,
    matrix_mgmt::{dto::VersionResponse, Client, Error, ResultOf},
    reports_api,
    state::AppState,
};
use axum::{
    extract::{OriginalUri, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use std::sync::Arc;

const STATUS: &str = "/admin/matrix";
const GUIDE: &str = "guides/console.md";

pub(super) struct Page<'a> {
    pub(super) admin: AdminCtx,
    pub(super) client: &'a Client,
    pub(super) request_id: String,
    version: VersionResponse,
    active: &'static str,
    title: &'static str,
    path: &'a str,
}

impl<'a> Page<'a> {
    pub(super) async fn open(
        state: &'a AppState,
        headers: &HeaderMap,
        uri: &'a axum::http::Uri,
        active: &'static str,
        title: &'static str,
    ) -> Result<Self, Response> {
        let admin = admin_auth_for_page(state, headers, uri.query()).await?;
        let path = uri.path_and_query().map_or(uri.path(), |p| p.as_str());
        let client = state
            .matrix
            .management
            .as_ref()
            .filter(|_| state.config.matrix_base_url.is_some());
        let Some(client) = client else {
            return Err(render(
                &admin,
                active,
                title,
                &failure(&Error::NotConfigured("MUNARIUM_MATRIX_BASE_URL"), path),
            ));
        };
        let request_id = crate::middleware::new_request_id();
        let version = match client.version(&request_id).await {
            Ok(version) => version,
            Err(error) => {
                let local = if uri.path() == STATUS {
                    server_reports(state, &admin.tenant.tenant_id, &request_id).await
                } else {
                    String::new()
                };
                return Err(render(
                    &admin,
                    active,
                    title,
                    &format!(
                        "{}{}{local}",
                        credential_notice(&admin, client),
                        failure(&error, path)
                    ),
                ));
            }
        };
        let page = Self {
            admin,
            client,
            request_id,
            version,
            active,
            title,
            path,
        };
        if page.version.capabilities.is_none() {
            let notice = page.failure(&Error::NotSupported {
                version: page.version.version.clone(),
                feature: "the unified console. Use mxctl, or upgrade to Matrix 1.6.0",
            });
            let content = if uri.path() == STATUS {
                format!("{}{notice}", version_panel(&page.version))
            } else {
                notice
            };
            return Err(render_legacy_matrix(
                &page.admin,
                active,
                title,
                &page.body(&content),
            ));
        }
        Ok(page)
    }

    pub(super) fn result<T>(
        &self,
        result: ResultOf<T>,
        display: impl FnOnce(T) -> String,
    ) -> String {
        match result {
            Ok(value) => display(value),
            Err(error) => self.failure(&error),
        }
    }

    pub(super) fn failure(&self, error: &Error) -> String {
        failure(error, self.path)
    }

    pub(super) fn detail<T>(&self, result: ResultOf<T>) -> Result<T, Response> {
        match result {
            Ok(resource) => Ok(resource),
            Err(Error::Refused {
                from_matrix: true,
                code,
                request_id,
                ..
            }) if code == "not-found" => {
                let panel = Panel::Error {
                    message: "Matrix resource not found.",
                    request_id: &request_id,
                }
                .render();
                let mut response = self.render(&panel, None);
                *response.status_mut() = StatusCode::NOT_FOUND;
                Err(response)
            }
            Err(error) => Err(self.render(&self.failure(&error), None)),
        }
    }

    pub(super) fn render(&self, body: &str, refresh: Option<&str>) -> Response {
        render_refreshing(
            &self.admin,
            self.active,
            self.title,
            refresh.map(|path| (10, path)),
            &self.body(body),
        )
    }

    fn body(&self, body: &str) -> String {
        let last_answer = self
            .client
            .control_last_good()
            .map_or_else(|| "unknown".into(), |time| timestamp(&time));
        let notices = credential_notice(&self.admin, self.client);
        let context = format!(
            "<p class=\"muted\">Matrix {} · last answered {last_answer}</p>{notices}",
            esc(&self.version.version)
        );
        format!("{context}{body}")
    }
}

fn server_result<T>(
    request_id: &str,
    result: munarium_core::Result<T>,
    display: impl FnOnce(T) -> String,
) -> String {
    match result {
        Ok(value) => display(value),
        Err(_) => Panel::Error {
            message: "Server could not read this report",
            request_id,
        }
        .render(),
    }
}

fn failure(error: &Error, path: &str) -> String {
    matrix_failure_panel(error, path, "Matrix", GUIDE)
}

fn credential_notice(admin: &AdminCtx, client: &Client) -> &'static str {
    if admin
        .operator
        .as_ref()
        .is_some_and(|o| o.sign_in == SignInKind::Oidc)
    {
        return super::DIRECT_NOTICE;
    }
    if admin
        .operator
        .as_ref()
        .is_some_and(|operator| operator.sign_in == SignInKind::Proxy)
    {
        if client.control_is_plaintext() {
            "<p class=\"notice\">Your sign-in token is forwarded to Matrix without TLS.</p>"
        } else {
            ""
        }
    } else {
        "<p class=\"notice\">Signed in with a shared token. Matrix records these actions against a credential, not a person. Configure proxy sign-on for per-person audit.</p>"
    }
}

pub(super) fn section(title: &str, body: String) -> String {
    format!(
        "<section class=\"card\"><h2>{}</h2>{body}</section>",
        esc(title)
    )
}

pub(super) fn table(
    columns: &[&str],
    rows: Vec<Vec<String>>,
    appears: &str,
    creates: &str,
) -> String {
    if rows.is_empty() {
        Panel::Empty { appears, creates }.render()
    } else {
        Panel::Ok(stacked_table(columns, &rows, "")).render()
    }
}

pub(super) fn pairs(rows: &[(&str, String)]) -> String {
    let mut html = String::from("<dl>");
    for (label, value) in rows {
        use std::fmt::Write;
        let _ = write!(html, "<dt>{}</dt><dd>{value}</dd>", esc(label));
    }
    html.push_str("</dl>");
    html
}

pub(super) fn link(path: &str, label: &str) -> String {
    format!("<a href=\"{}\">{}</a>", esc(path), esc(label))
}

pub(super) fn query_url(path: &str, query: &[(&str, &str)]) -> String {
    if query.is_empty() {
        return path.into();
    }
    let query = query
        .iter()
        .map(|(key, value)| format!("{}={}", path_segment(key), path_segment(value)))
        .collect::<Vec<_>>()
        .join("&");
    format!("{path}?{query}")
}

fn version_panel(version: &VersionResponse) -> String {
    let lockstep = match version.server_compatibility.as_deref() {
        Some("exact") => super::super::pill("exact", super::super::Tone::Good),
        Some("minor_drift" | "minor_behind") => {
            super::super::pill("version mismatch", super::super::Tone::Warn)
        }
        Some("major_mismatch") => super::super::pill("version mismatch", super::super::Tone::Bad),
        _ if version.capabilities.is_some() && !version.server_configured => {
            "<span class=\"badge\">not configured</span> Matrix has no Server configured".into()
        }
        _ => super::super::pill("unknown", super::super::Tone::Warn),
    };
    let (matrix, server) = (
        major_minor(&version.version),
        major_minor(env!("CARGO_PKG_VERSION")),
    );
    let newer = if matches!((matrix, server), (Some(matrix), Some(server)) if matrix > server) {
        format!("<p>Matrix {} is newer than this Server {}. Pages use the capabilities Matrix advertises.</p>", esc(&version.version), env!("CARGO_PKG_VERSION"))
    } else {
        String::new()
    };
    let mut fields = vec![
        ("Version", esc(&version.version)),
        ("Contract version", esc(&version.contract_version)),
        ("Lockstep", lockstep),
        (
            "Expected Server version",
            esc(&version.target_server_version),
        ),
        (
            "Observed Server version",
            esc(version.server_version.as_deref().unwrap_or("unknown")),
        ),
    ];
    if let Some(capabilities) = &version.capabilities {
        fields.extend([
            ("Role", esc(&version.role)),
            ("Uptime", format!("{} s", version.uptime_seconds)),
            ("Capabilities", esc(&capabilities.join(", "))),
        ]);
    }
    section(
        "Version and lockstep",
        Panel::Ok(format!("{}{newer}", pairs(&fields))).render(),
    )
}

fn major_minor(version: &str) -> Option<(u64, u64)> {
    let mut parts = version.trim_start_matches('v').split('.');
    Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
}

pub(super) async fn get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let page = match Page::open(&state, &headers, &uri, "matrix", "Matrix status").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let (client, admin, id) = (page.client, &page.admin, &page.request_id);
    let tenant = &admin.tenant.tenant_id;
    let (ready, identity, queues, activity, refusals, budgets, local) = tokio::join!(
        client.readiness(id),
        client.whoami(admin, id),
        client.queues(admin, id, &[]),
        client.activity(admin, id, &[("hours", "24")]),
        client.refusals(admin, id, &[("hours", "24")]),
        client.budgets(admin, id, &[]),
        server_reports(&state, tenant, id),
    );
    let body = [
        version_panel(&page.version),
        section(
            "Readiness",
            page.result(ready, |r| {
                if r.ok {
                    Panel::Ok("<p>Ready</p>".into()).render()
                } else {
                    Panel::Error {
                        message: "Matrix is not ready",
                        request_id: id,
                    }
                    .render()
                }
            }),
        ),
        section(
            "Your Matrix identity",
            page.result(identity, |r| {
                Panel::Ok(pairs(&[
                    ("Tenant", esc(&r.tenant)),
                    ("Actor", esc(&r.actor)),
                    ("Roles", esc(&r.roles.join(", "))),
                ]))
                .render()
            }),
        ),
        section(
            "Queues",
            page.result(queues, |r| {
                table(
                    &["Queue", "State", "Jobs", "Oldest job age"],
                    r.queues
                        .into_iter()
                        .map(|row| {
                            vec![
                                esc(&row.queue),
                                esc(&row.state),
                                row.count.to_string(),
                                row.oldest_age_seconds
                                    .map_or_else(|| "—".into(), |age| format!("{age} s")),
                            ]
                        })
                        .collect(),
                    "Queue depths appear here.",
                    "Scheduling sync or reconciliation creates jobs.",
                )
            }),
        ),
        section(
            "Activity over 24 hours",
            page.result(activity, |r| {
                table(
                    &["Kind", "Operations", "Refusals"],
                    r.kinds
                        .into_iter()
                        .map(|row| {
                            vec![
                                esc(&row.kind),
                                row.total.to_string(),
                                row.refused.to_string(),
                            ]
                        })
                        .collect(),
                    "Matrix activity appears here.",
                    "Running an operation creates activity.",
                )
            }),
        ),
        section(
            "Refusals over 24 hours",
            page.result(refusals, |r| {
                table(
                    &["Code", "Kind", "Refusals"],
                    r.refusals
                        .into_iter()
                        .map(|row| vec![esc(&row.code), esc(&row.kind), row.count.to_string()])
                        .collect(),
                    "Matrix refusals appear here.",
                    "A denied operation records a refusal.",
                )
            }),
        ),
        section(
            "Budget ledger",
            page.result(budgets, |r| {
                table(
                    &["Source", "Held", "Settled", "Released"],
                    r.sources
                        .into_iter()
                        .map(|row| {
                            vec![
                                esc(&row.source),
                                row.held.to_string(),
                                row.settled.to_string(),
                                row.released.to_string(),
                            ]
                        })
                        .collect(),
                    "Budget totals by source appear here.",
                    "Metered operations create budget reservations.",
                )
            }),
        ),
        local,
    ]
    .concat();
    page.render(&body, None)
}

async fn server_reports(state: &AppState, tenant: &str, id: &str) -> String {
    let (plane, evidence) = tokio::join!(
        reports_api::op_matrix_report(state, tenant),
        reports_api::op_evidence_report(state, tenant, "24h"),
    );
    [
        section("Server data plane", server_result(id, plane, |r| {
            let tone = if r.circuit_open { "open" } else { "closed" };
            format!("<p>Instance circuit breaker {tone} · {} consecutive failures</p>{}", r.consecutive_failures,
                table(&["Runbook", "Data view", "Contract", "Access level"],
                    r.data_views.into_iter().map(|v| vec![esc(&v.runbook_ref), esc(&v.name), esc(&v.contract), v.access_level.to_string()]).collect(),
                    "Active runbook data views appear here.", "Applying a runbook that declares data views adds them."))
        })),
        section("Server evidence over 24 hours", server_result(id, evidence, |r| {
            format!("<p>{} hierarchy turns · {} legacy turns · {} could support a completeness claim</p>{}", r.hierarchy_turns, r.legacy_turns, r.completeness_available,
                table(&["Profile", "Layer", "Turns", "Refused", "Complete", "Refusal codes", "p50 ms", "p95 ms"],
                    r.layers.into_iter().map(|layer| {
                        let percent = 100.0 * layer.refusals as f64 / layer.turns.max(1) as f64;
                        let refused = if percent >= 50.0 {
                            super::super::pill(&format!("{} ({percent:.0}%)", layer.refusals), super::super::Tone::Bad)
                        } else {
                            layer.refusals.to_string()
                        };
                        vec![esc(&layer.profile), esc(&layer.layer), layer.turns.to_string(), refused,
                            layer.complete.to_string(), esc(&layer.refusal_codes.join(", ")),
                            layer.p50_ms.to_string(), layer.p95_ms.to_string()]
                    }).collect(),
                        "Evidence layers appear here.", "Running a hierarchy question records layer activity."))
        })),
    ].concat()
}
