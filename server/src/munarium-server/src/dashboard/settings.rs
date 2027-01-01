// SPDX-License-Identifier: Apache-2.0
//! Read-only effective configuration and tenant settings.

mod startup;
mod stored;

pub(crate) use startup::StartupSettings;

use super::states::{self, Panel, TlsReason};
use super::{admin_auth, render, AdminCtx};
use crate::charts::esc;
use crate::matrix_mgmt::{dto::EffectiveConfigResponse, Error};
use crate::state::AppState;
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    response::Response,
    routing::get,
    Router,
};
use munarium_core::matrix_pin::{CONTRACT_VERSION, PUBLISHER_REVISION};
use munarium_providers::outbound;
use std::{fmt::Write as _, sync::Arc};

const PAGE: &str = "/admin/settings";
const LIMITS: &str = "/admin/settings?product=limits";
const MATRIX: &str = "/admin/settings?product=matrix";
const INFERENCE: &str = "/admin/settings?product=inference";
const NOT_SET: &str = "unset";
type Rows = Vec<Vec<String>>;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route(PAGE, get(page))
}

#[derive(serde::Deserialize)]
pub(super) struct ProductQuery {
    product: Option<String>,
}

pub(super) async fn page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<ProductQuery>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(admin) => admin,
        Err(response) => return response,
    };
    let (selected, content) = match query.product.as_deref() {
        Some("limits") => (LIMITS, limits(&state, &admin.tenant.tenant_id).await),
        Some("matrix") => (MATRIX, matrix(&state, &admin).await),
        Some("inference") => (INFERENCE, stored::inference(&state, &admin).await),
        _ => {
            let mut content = state.settings.html(
                &state.config,
                &admin.tenant.tenant_id,
                state.console.proxy.as_ref(),
            );
            content.push_str(&stored::server(&state, &admin.tenant.tenant_id).await);
            (PAGE, content)
        }
    };
    let mut body = String::from(r#"<p role="group" aria-label="Settings products">"#);
    for (path, label) in [
        (PAGE, "Server"),
        (LIMITS, "Limits"),
        (MATRIX, "Matrix"),
        (INFERENCE, "Inference"),
    ] {
        let current = if path == selected {
            r#" aria-current="true""#
        } else {
            ""
        };
        let _ = write!(body, r#"<a href="{path}"{current}>{label}</a> "#);
    }
    let _ = write!(
        body,
        "</p><h2>Versions</h2>{}",
        super::kv(&[
            ("Server", esc(env!("CARGO_PKG_VERSION"))),
            ("Pinned Matrix contract", esc(CONTRACT_VERSION)),
            ("Client compatibility", format!(
                "Each client minor supports its target Server minor and the preceding minor. {}",
                super::link(
                    concat!("https://github.com/iokaio/munarium/blob/v", env!("CARGO_PKG_VERSION"), "/clients/compatibility.json"),
                    "Declared client versions and ranges",
                ),
            )),
        ])
    );
    body.push_str(&content);
    render(&admin, "settings", "Settings", &body)
}

async fn limits(state: &AppState, tenant: &str) -> String {
    let Ok(report) = crate::settings::limits::report(state, tenant).await else {
        return Panel::Error {
            message: "Could not read the current tenant limits.",
            request_id: "",
        }
        .render();
    };
    let mut content = String::from("<h2>Server limits</h2><p>Quotas show usage against the limit across replicas. Minute usage includes unused grants. Other values apply to this tenant on this replica. Request, collection, provider and runbook rows show the fallback before an individual policy is selected. Outside the range says what happens to a value outside the range. Refusals and notices count all requests on this replica since startup.</p>");
    if state.spool_limits().is_some() {
        content.push_str(&format!(
            "<p>Direct builds hold {} of {} preparation bytes on this replica. Since startup, builders waited for memory {} times, stopped for insufficient staging space {} times and continued without a free space reading {} times.</p>",
            state.memory.build_bytes.load(std::sync::atomic::Ordering::Relaxed),
            state.memory.build_limit(),
            state.metrics.counter_sum("munarium_direct_build_memory_waits_total", ""),
            state.metrics.counter_sum("munarium_direct_build_space_stops_total", ""),
            state.metrics.counter_sum("munarium_direct_build_space_unknown_total", "")
        ));
    }
    let rows: Rows = report
        .limits
        .into_iter()
        .zip(munarium_limits::Limit::ALL)
        .map(|(row, id)| {
            let value = row
                .value
                .map(|v| {
                    row.used
                        .map_or_else(|| v.to_string(), |used| format!("{used} of {v}"))
                })
                .unwrap_or_else(|| "—".into());
            let maximum = row
                .maximum
                .map(|v| v.to_string())
                .unwrap_or_else(|| "Platform bound".into());
            vec![
                format!("<code>{}</code><br>{}", esc(row.name), esc(row.description)),
                value,
                esc(row.unit),
                row.minimum.to_string(),
                row.default
                    .map(|n| n.to_string())
                    .unwrap_or_else(|| "—".into()),
                maximum,
                esc(&row.out_of_range.replace('_', " ")),
                esc(&row.source),
                esc(row.owner),
                esc(&row.class.replace('_', " ")),
                id.refusals().to_string(),
                id.notices().to_string(),
            ]
        })
        .collect();
    content.push_str(&states::stacked_table(
        &[
            "Limit",
            "Current",
            "Unit",
            "Minimum",
            "Default",
            "Maximum",
            "Outside the range",
            "Source",
            "Set by",
            "Class",
            "Refusals",
            "Notices",
        ],
        &rows,
        "No limits were reported.",
    ));
    Panel::Ok(content).render()
}

fn row(
    name: &str,
    value: String,
    default: &str,
    source: &str,
    restart_required: bool,
) -> Vec<String> {
    vec![
        format!("<code>{}</code>", esc(name)),
        value,
        esc(default),
        esc(source),
        if restart_required {
            "restart to change"
        } else {
            "live"
        }
        .into(),
    ]
}

fn table(rows: &[Vec<String>]) -> String {
    states::stacked_table(
        &["Setting", "Effective value", "Default", "Source", "Change"],
        rows,
        "No settings were reported.",
    )
}

pub(super) fn opt_out(text: &str) -> String {
    format!(r#" <strong class="notice">{}</strong>"#, esc(text))
}

async fn matrix(state: &AppState, admin: &AdminCtx) -> String {
    let Some(client) = &state.matrix.management else {
        return matrix_failure(&Error::NotConfigured("MUNARIUM_MATRIX_BASE_URL"));
    };
    let id = uuid::Uuid::new_v4().to_string();
    // The management client owns discovery and identity verification. Its
    // cached discovery also provides the version shown alongside these rows.
    let result = client.effective_config(admin, &id, &[]).await;
    let mut html = match admin.operator.as_ref() {
        Some(operator) if operator.sign_in == super::SignInKind::Oidc => String::new(),
        Some(operator) if operator.sign_in == super::SignInKind::Proxy => {
            if client.control_uses_plaintext() {
                r#"<p class="notice">Your sign-in token is forwarded to Matrix without TLS.</p>"#
                    .into()
            } else {
                String::new()
            }
        }
        _ => String::from(
            r#"<p class="notice">Matrix records reads against a shared credential. Enable proxy sign-on for per-operator attribution.</p>"#,
        ),
    };
    if matches!(result, Ok(_) | Err(Error::NotSupported { .. })) {
        if let Ok(v) = client.overview_version(&id).await {
            html.push_str(&super::kv(&[
                ("Matrix", esc(&v.version)),
                ("Matrix contract", esc(&v.contract_version)),
                ("Matrix target Server", esc(&v.target_server_version)),
            ]));
        }
    }
    html.push_str(&match result {
        Ok(cfg) => Panel::Ok(matrix_rows(cfg)).render(),
        Err(error) => matrix_failure(&error),
    });
    html
}

fn matrix_failure(error: &Error) -> String {
    let registry = format!(
        "https://github.com/iokaio/munarium-matrix/blob/{PUBLISHER_REVISION}/docs/errors.md"
    );
    match error {
        Error::NotConfigured(setting) => Panel::NotConfigured {
            feature: "Matrix settings",
            setting,
            guide: "guides/evidence-hierarchy.md",
        },
        Error::NotSupported { version, feature } => Panel::NotSupported {
            service: "Matrix",
            version,
            capability: feature,
        },
        Error::StaleSignIn => Panel::StaleSignIn { page: MATRIX },
        Error::Unreachable {
            host,
            last_good,
            tls,
            ..
        } => Panel::Unreachable {
            service: "Matrix",
            host,
            last_good: *last_good,
            reload: MATRIX,
            tls: tls.map(|reason| match reason {
                outbound::TlsReason::NotTrusted => TlsReason::NotTrusted,
                outbound::TlsReason::NameMismatch => TlsReason::NameMismatch,
                outbound::TlsReason::Expired => TlsReason::Expired,
                outbound::TlsReason::NotYetValid => TlsReason::NotYetValid,
                outbound::TlsReason::HandshakeFailed => TlsReason::HandshakeFailed,
                outbound::TlsReason::PlaintextRefused => TlsReason::PlaintextRefused,
            }),
        },
        Error::Refused {
            from_matrix,
            code,
            request_id,
            ..
        } => Panel::Refused {
            service: if *from_matrix { "Matrix" } else { "Server" },
            code,
            request_id,
            message: "The effective configuration read was refused.",
            seen_as: None,
            registry: from_matrix.then_some(registry.as_str()),
        },
        Error::Failed { request_id } => Panel::Error {
            message: "Could not read Matrix settings.",
            request_id,
        },
    }
    .render()
}

fn matrix_rows(cfg: EffectiveConfigResponse) -> String {
    let rows: Rows = cfg
        .settings
        .iter()
        .filter_map(|s| {
            let value = s.value.as_deref();
            let default = s.default.as_deref().unwrap_or(NOT_SET);
            let legacy_secret = matches!(
                s.name.as_str(),
                "STATIC_TOKENS" | "DATABASE_URL" | "SERVER_TOKEN_REF"
            );
            let (mut rendered, default) = match s.class.as_str() {
                "secret" => {
                    let present = matrix_presence(value);
                    (present.into(), NOT_SET)
                }
                "file" if !legacy_secret => {
                    let present = matrix_presence(s.detail.as_deref());
                    (
                        match value {
                            Some(path) => format!("<code>{}</code> · {present}", esc(path)),
                            None => present.into(),
                        },
                        NOT_SET,
                    )
                }
                "deploy" if !legacy_secret => {
                    let rendered = if matches!(
                        s.name.as_str(),
                        "SERVER_URL" | "OPERATOR_ISSUER" | "OPERATOR_JWKS_URL"
                    ) {
                        value.map_or_else(
                            || NOT_SET.into(),
                            |url| startup::public_address(url, s.name != "SERVER_URL"),
                        )
                    } else {
                        value.unwrap_or(NOT_SET).into()
                    };
                    (esc(&rendered), default)
                }
                _ => return None,
            };
            if matches!(
                (s.name.as_str(), value),
                ("TLS", Some("disabled")) | ("OUTBOUND_TLS", Some("optional"))
            ) {
                rendered.push_str(&opt_out("plain HTTP, by explicit setting"));
            }
            if s.name == "STATIC_TOKENS" {
                if let Some(counts) = s
                    .detail
                    .as_deref()
                    .filter(|detail| matrix_token_counts(detail))
                {
                    let _ = write!(rendered, " · {}", esc(counts));
                }
            }
            let source = match s.source.as_str() {
                "environment" => "environment",
                "default" => "default",
                _ => "not reported by Matrix",
            };
            Some(row(
                &format!("MUNARIUM_MATRIX_{}", s.name),
                rendered,
                default,
                source,
                true,
            ))
        })
        .collect();
    let mut html = table(&rows);
    html.push_str("<h3>Credential references for this tenant</h3>");
    if cfg.secret_references_unavailable.is_some() {
        html.push_str("<p>Matrix could not read references for this tenant.</p>");
    } else {
        let rows: Rows = cfg
            .secret_references
            .iter()
            .map(|secret| {
                vec![
                    esc(&secret.reference),
                    startup::presence(secret.resolves).into(),
                    esc(&secret.assets.join(", ")),
                ]
            })
            .collect();
        html.push_str(&states::stacked_table(
            &["Reference", "Resolves", "Applied assets"],
            &rows,
            "No credential references were reported.",
        ));
    }
    let rows: Rows = cfg
        .ambient_credentials
        .iter()
        .map(|credential| {
            vec![
                esc(&credential.variable),
                startup::presence(credential.present).into(),
                esc(&credential.used_by.join(", ")),
            ]
        })
        .collect();
    html.push_str("<h3>Ambient credentials</h3>");
    html.push_str(&states::stacked_table(
        &["Variable", "Presence", "Used by"],
        &rows,
        "No ambient credentials were reported.",
    ));
    if !cfg.warnings.is_empty() {
        html.push_str(r#"<p class="notice">Matrix reported deployment warnings. Review the effective configuration with <code>mxctl config effective</code>.</p>"#);
    }
    html
}

fn matrix_presence(value: Option<&str>) -> &str {
    match value {
        Some(value @ ("present" | "absent")) => value,
        _ => "not reported by Matrix",
    }
}

fn matrix_token_counts(detail: &str) -> bool {
    detail == "no tokens for this tenant"
        || detail.strip_prefix("this tenant: ").is_some_and(|counts| {
            counts.split(", ").all(|count| {
                count.split_once(' ').is_some_and(|(role, total)| {
                    crate::config::ServerRole::parse_persisted(role).is_some()
                        && total.parse::<usize>().is_ok()
                })
            })
        })
}
