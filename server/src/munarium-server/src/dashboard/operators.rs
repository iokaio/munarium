// SPDX-License-Identifier: Apache-2.0
//! Read-only operator identity and mapping information.

use crate::charts::esc;
use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::Router;
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/admin/operators", get(page))
}

pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let admin = match super::admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let body = match &state.console.proxy {
        None => r#"<section class="card"><h2>Token sign-in</h2><p>Set <code>MUNARIUM_CONSOLE_AUTH=proxy</code> and configure an identity mapping to enable proxy sign-on.</p></section>"#.to_owned(),
        Some(proxy) => {
            let (modified, failed, rules) = proxy.mapping.summary(&admin.tenant.tenant_id).await;
            let modified = modified.map(|t| chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339())
                .unwrap_or_else(|| "unavailable".into());
            let warning = if failed {
                r#"<p class="notice">The identity mapping could not be reloaded. This Server is using the last valid rules.</p>"#
            } else { "" };
            let identity = admin.operator.as_ref().map_or_else(
                || "<p>Signed in with a break-glass management token.</p>".to_owned(),
                |operator| format!(
                    "<dl><dt>Display name</dt><dd>{}</dd><dt>Subject</dt><dd><code>{}</code></dd><dt>Tenant</dt><dd>{}</dd><dt>Role</dt><dd>{}</dd></dl>",
                    esc(&operator.display), esc(&operator.subject), esc(&admin.tenant.tenant_id),
                    operator.role.as_str(),
                ),
            );
            let rows: String = rules.into_iter().map(|rule| {
                let cells: String = rule.into_iter().map(|cell| format!("<td>{}</td>", esc(&cell))).collect();
                format!("<tr>{cells}</tr>")
            }).collect();
            let rules = if rows.is_empty() {
                "<p>No mapping rules for this tenant.</p>".into()
            } else {
                format!("<table><thead><tr><th>Match</th><th>Issuer restriction</th><th>Server role</th><th>Note</th></tr></thead><tbody>{rows}</tbody></table>")
            };
            format!(
                r#"<section class="card"><h2>Proxy sign-on</h2><dl><dt>Issuer</dt><dd>{}</dd><dt>Audience</dt><dd>{}</dd></dl></section>
<section class="card"><h2>Your identity in Server</h2>{identity}</section>
<section class="card"><h2>Your identity in Matrix</h2><p>Matrix identity comparison is pending the management client.</p></section>
<section class="card"><h2>Mapping rules for this tenant</h2><p>File last modified <time>{}</time></p>{warning}{rules}</section>"#,
                esc(&proxy.verifier.issuer), esc(&proxy.verifier.audience), esc(&modified),
            )
        }
    };
    super::page(&admin, "operators", "Operators", "", &body).into_response()
}
