// SPDX-License-Identifier: Apache-2.0
//! Read-only operator identity and mapping information.

use super::states::{stacked_table, Panel, TlsReason};
use super::{AdminCtx, SignInKind};
use crate::charts::esc;
use crate::matrix_mgmt::Error;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use munarium_core::matrix_pin::PUBLISHER_REVISION;
use munarium_providers::outbound;
use std::sync::Arc;

const PAGE: &str = "/admin/operators";
const GUIDE: &str = "guides/evidence-hierarchy.md";

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(PAGE, get(page))
}

pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match super::admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let matrix = comparison(&state, &admin).await;
    let body = match &state.console.proxy {
        None => format!(
            r#"<section class="card"><h2>Token sign-in</h2><p>Set <code>MUNARIUM_CONSOLE_AUTH=proxy</code> and configure an identity mapping to enable proxy sign-on.</p></section>{matrix}"#
        ),
        Some(proxy) => {
            let approved = match state.pg_pool() {
                Some(pool) => crate::sign_in_settings::approved(&state, pool)
                    .await
                    .ok()
                    .flatten(),
                None => None,
            };
            let (modified, failed, rules) = proxy
                .mapping
                .summary(&admin.tenant.tenant_id, approved.as_deref())
                .await;
            let modified = modified
                .map(|t| super::states::timestamp(&t.into()))
                .unwrap_or_else(|| "unavailable".into());
            let warning = if failed {
                r#"<p class="notice">The identity mapping could not be reloaded. This Server is using the last valid rules.</p>"#
            } else {
                ""
            };
            let identity = admin.operator.as_ref().map_or_else(
                || "<p>Signed in with a break-glass management token.</p>".to_owned(),
                |operator| format!(
                    "<dl><dt>Display name</dt><dd>{}</dd><dt>Subject</dt><dd><code>{}</code></dd><dt>Tenant</dt><dd>{}</dd><dt>Role</dt><dd>{}</dd></dl>",
                    esc(&operator.display), esc(&operator.subject), esc(&admin.tenant.tenant_id),
                    operator.role.as_str(),
                ),
            );
            let rows: String = rules
                .into_iter()
                .map(|rule| {
                    let cells: String = rule
                        .into_iter()
                        .map(|cell| format!("<td>{}</td>", esc(&cell)))
                        .collect();
                    format!("<tr>{cells}</tr>")
                })
                .collect();
            let rules = if rows.is_empty() {
                "<p>No mapping rules for this tenant.</p>".into()
            } else {
                format!("<table><thead><tr><th>Match</th><th>Issuer restriction</th><th>Server role</th><th>Note</th></tr></thead><tbody>{rows}</tbody></table>")
            };
            format!(
                r#"<section class="card"><h2>{}</h2><dl><dt>Issuer</dt><dd>{}</dd><dt>Audience</dt><dd>{}</dd></dl></section>
<section class="card"><h2>Your identity in Server</h2>{identity}</section>
{matrix}
<section class="card"><h2>Mapping rules for this tenant</h2><p>File last modified {modified}</p>{warning}{rules}</section>"#,
                if proxy.direct.is_some() {
                    "Direct OIDC sign-in"
                } else {
                    "Proxy sign-on"
                },
                esc(&proxy.verifier.issuer),
                esc(&proxy.verifier.audience),
            )
        }
    };
    super::page(&admin, "operators", "Operators", "", &body).into_response()
}

pub(super) async fn comparison(state: &AppState, admin: &AdminCtx) -> String {
    let request_id = uuid::Uuid::new_v4().to_string();
    let identity = match &state.matrix.management {
        Some(client) => client.whoami(admin, &request_id).await,
        None => Err(Error::NotConfigured("MUNARIUM_MATRIX_BASE_URL")),
    };
    comparison_html(admin, &identity)
}

fn comparison_html(
    admin: &AdminCtx,
    identity: &crate::matrix_mgmt::ResultOf<crate::matrix_mgmt::dto::WhoAmIResponse>,
) -> String {
    let operator = admin.operator.as_ref();
    let mode = if operator.is_some_and(|op| op.sign_in == SignInKind::Oidc) {
        "Direct OIDC sign-in. Server does not retain the provider token required by Matrix."
    } else if operator.is_some() {
        "Proxy sign-on"
    } else {
        "Signed in with a shared token. Matrix records these actions against a credential, not a person. Configure proxy sign-on for per-person audit."
    };
    let server = match operator {
        Some(person) => [
            admin.tenant.tenant_id.as_str(),
            &person.issuer,
            &person.subject,
            &person.display,
            person.role.as_str(),
        ],
        None => [
            admin.tenant.tenant_id.as_str(),
            "—",
            "—",
            "Shared credential",
            admin.tenant.role.as_str(),
        ],
    };
    let matrix = match identity {
        Ok(matrix) => [
            matrix.tenant.as_str(),
            matrix.issuer.as_deref().unwrap_or("—"),
            matrix.subject.as_deref().unwrap_or("—"),
            matrix.display_name.as_deref().unwrap_or(&matrix.actor),
            "",
        ],
        Err(_) => ["—"; 5],
    };
    let matrix_roles = identity
        .as_ref()
        .map_or_else(|_| "—".into(), |caller| caller.roles.join(", "));
    let fields = ["Tenant", "Issuer", "Subject", "Display name", "Roles"];
    let rows: Vec<_> = fields
        .iter()
        .enumerate()
        .map(|(i, field)| {
            vec![
                esc(field),
                esc(server[i]),
                esc(if i == 4 { &matrix_roles } else { matrix[i] }),
            ]
        })
        .collect();
    let table = stacked_table(&["Identity", "Server", "Matrix"], &rows, "");
    let content = match identity {
        Ok(_) => Panel::Ok(table).render(),
        Err(error) => format!("{}{table}", failure_panel(error)),
    };
    format!(
        "<section class=\"card\"><h2>Your identity in Matrix</h2><p>{}</p>{content}</section>",
        esc(mode)
    )
}

fn failure_panel(error: &Error) -> String {
    matrix_failure_panel(error, PAGE, "Matrix identity comparison", GUIDE)
}

pub(super) fn matrix_failure_panel(error: &Error, page: &str, label: &str, guide: &str) -> String {
    let matrix_registry = format!(
        "https://github.com/iokaio/munarium-matrix/blob/{PUBLISHER_REVISION}/docs/errors.md"
    );
    let panel = match error {
        Error::NotConfigured(setting) => Panel::NotConfigured {
            feature: label,
            setting,
            guide,
        },
        Error::StaleSignIn => Panel::StaleSignIn { page },
        Error::NotSupported { version, feature } => Panel::NotSupported {
            service: "Matrix",
            version,
            capability: feature,
        },
        Error::Unreachable {
            host,
            last_good,
            tls,
            ..
        } => Panel::Unreachable {
            service: "Matrix",
            host,
            last_good: *last_good,
            reload: page,
            tls: tls.map(panel_tls),
        },
        Error::Refused {
            from_matrix,
            code,
            message,
            seen_as,
            request_id,
            ..
        } => Panel::Refused {
            service: if *from_matrix { "Matrix" } else { "Server" },
            code,
            message,
            seen_as: seen_as.as_deref(),
            request_id,
            registry: from_matrix.then_some(matrix_registry.as_str()),
        },
        Error::Failed { request_id } => Panel::Error {
            message: "Matrix reported an error",
            request_id,
        },
    };
    panel.render()
}

fn panel_tls(reason: outbound::TlsReason) -> TlsReason {
    match reason {
        outbound::TlsReason::NotTrusted => TlsReason::NotTrusted,
        outbound::TlsReason::NameMismatch => TlsReason::NameMismatch,
        outbound::TlsReason::Expired => TlsReason::Expired,
        outbound::TlsReason::NotYetValid => TlsReason::NotYetValid,
        outbound::TlsReason::HandshakeFailed => TlsReason::HandshakeFailed,
        outbound::TlsReason::PlaintextRefused => TlsReason::PlaintextRefused,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dashboard::{ConsoleRole, Operator};
    use crate::state::TenantCtx;

    #[test]
    fn comparison_escapes_matrix_identity_and_preserves_server_context_on_refusal() {
        let admin = AdminCtx {
            tenant: TenantCtx {
                tenant_id: "tenant-a".into(),
                role: crate::config::ServerRole::Mgmt,
                disabled_mode: false,
            },
            view_only: false,
            csrf: String::new(),
            binding: String::new(),
            session: None,
            bootstrap: false,
            instance: "test".into(),
            store: "memory",
            operator: Some(Operator {
                issuer: "https://issuer.example.invalid".into(),
                subject: "operator-a".into(),
                display: "Server display name".into(),
                role: ConsoleRole::Mgmt,
                sign_in: SignInKind::Proxy,
            }),
            operator_token: None,
        };
        let fixture = include_str!("../../../../tests/fixtures/matrix-management/whoami.json");
        let mut matrix: crate::matrix_mgmt::dto::WhoAmIResponse =
            serde_json::from_str(fixture).unwrap();
        matrix.display_name = Some("<script>Matrix display</script>".into());
        let html = comparison_html(&admin, &Ok(matrix));
        assert!(html.contains("Server display name"));
        assert!(html.contains("data-state=\"ok\""));
        assert!(html.contains("&lt;script&gt;Matrix display&lt;/script&gt;"));
        assert!(!html.contains("<script>"));

        let html = comparison_html(
            &admin,
            &Err(Error::Refused {
                from_matrix: false,
                code: "operator_tenant_mismatch".into(),
                class: None,
                message: "Server and Matrix resolved different tenants.".into(),
                seen_as: None,
                request_id: "comparison-1".into(),
            }),
        );
        assert!(html.contains("Server display name"));
        assert!(html.contains("operator_tenant_mismatch"));
        assert!(html.contains("comparison-1"));
        assert!(html.contains("Server refused this"));
        assert!(!html.contains("/docs/errors.md"));
    }
}
