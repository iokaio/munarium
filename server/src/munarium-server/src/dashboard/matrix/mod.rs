// SPDX-License-Identifier: Apache-2.0
//! Matrix console routes after the status page and their shared read context.

use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use std::sync::Arc;

/// This module's console routes, merged into the console router.
pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/admin/matrix/sources", get(sources))
        .route("/admin/matrix/document-sources", get(document_sources))
        .route("/admin/matrix/jobs", get(jobs))
        .route("/admin/matrix/journal", get(journal::page))
        .route("/admin/matrix/verification", get(verification::page))
        .route("/admin/matrix/mappings", get(mappings::page))
        .route("/admin/matrix/registry", get(registry::page))
        .route("/admin/matrix/mappings/{name}", get(mappings::detail))
        .route(
            "/admin/matrix/registry/{kind}/{name}",
            get(registry::detail),
        )
        .route("/admin/matrix/author", get(author))
}

pub(super) async fn sources(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "matrix sources",
        "Matrix sources",
        Some(("/admin/matrix", "Matrix status")),
    )
    .await
}

pub(super) async fn document_sources(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    super::states::stub(
        &state,
        &headers,
        "matrix document sources",
        "Matrix document sources",
        Some(("/admin/matrix", "Matrix status")),
    )
    .await
}

pub(super) async fn jobs(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "matrix jobs",
        "Matrix jobs",
        Some(("/admin/matrix", "Matrix status")),
    )
    .await
}

pub(super) async fn author(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "matrix author",
        "Matrix author",
        Some(("/admin/matrix", "Matrix status")),
    )
    .await
}

use super::states::{self, Panel, TlsReason};
use super::{AdminCtx, SignInKind};
use crate::charts::esc;
use crate::matrix_mgmt::{Client, Error, ResultOf};
use axum::response::IntoResponse;
use munarium_providers::outbound;

mod journal;
mod mappings;
mod registry;
mod verification;

const GUIDE: &str = "guides/evidence-hierarchy.md";

struct MatrixPage<'a> {
    admin: AdminCtx,
    client: Option<&'a Client>,
    request_id: String,
    path: &'a str,
    active: &'static str,
    title: &'static str,
}

impl<'a> MatrixPage<'a> {
    async fn open(
        state: &'a AppState,
        headers: &HeaderMap,
        path: &'a str,
        active: &'static str,
        title: &'static str,
    ) -> Result<Self, Response> {
        Ok(Self {
            admin: super::admin_auth(state, headers).await?,
            client: state.matrix_management.as_ref(),
            request_id: crate::middleware::new_request_id(),
            path,
            active,
            title,
        })
    }

    async fn client(&self) -> ResultOf<&Client> {
        let client = self
            .client
            .ok_or(Error::NotConfigured("MUNARIUM_MATRIX_BASE_URL"))?;
        // Discover once before starting the panel reads. Following a failed
        // discovery, each queued read would otherwise retry it in turn.
        client.version(&self.request_id).await?;
        Ok(client)
    }

    async fn render(&self, status: axum::http::StatusCode, body: String) -> Response {
        let mut header = String::new();
        let proxy = self
            .admin
            .operator
            .as_ref()
            .is_some_and(|o| o.sign_in == SignInKind::Proxy);
        if !proxy {
            header.push_str(r#"<p class="notice">Signed in with a shared token. Matrix records these actions against a credential, not a person. Configure proxy sign-on for per-person audit.</p>"#);
        }
        if let Some(client) = self.client {
            let (version, last_good, plaintext) = client.control_page_context().await;
            if proxy && plaintext {
                header.push_str(r#"<p class="notice">Your sign-in token is forwarded to Matrix without TLS.</p>"#);
            }
            if let Some(version) = version {
                let answered = last_good
                    .as_ref()
                    .map(states::timestamp)
                    .unwrap_or_else(|| "unavailable".into());
                header.push_str(&format!(
                    "<p>Matrix {} &middot; Last answered {answered}</p>",
                    esc(&version)
                ));
            }
        }
        header.push_str(&body);
        (
            status,
            super::page(&self.admin, self.active, self.title, "", &header),
        )
            .into_response()
    }

    fn error(&self, error: &Error) -> String {
        let registry = format!(
            "https://github.com/iokaio/munarium-matrix/blob/{}/docs/errors.md",
            munarium_core::matrix_pin::PUBLISHER_REVISION
        );
        let mut html = match error {
            Error::NotConfigured(setting) => Panel::NotConfigured {
                feature: "Matrix",
                setting,
                guide: GUIDE,
            },
            Error::StaleSignIn => Panel::StaleSignIn { page: self.path },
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
                reload: self.path,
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
                registry: from_matrix.then_some(registry.as_str()),
            },
            Error::Failed { request_id } => Panel::Error {
                message: "Matrix could not complete this read.",
                request_id,
            },
        }
        .render();
        if matches!(
            error,
            Error::NotSupported {
                feature: "unified console",
                ..
            }
        ) {
            html.push_str("<p>The unified console needs Matrix 1.6.0. Use <code>mxctl</code>, or upgrade Matrix.</p>");
        }
        html
    }

    fn panel<T>(&self, result: ResultOf<T>, format: impl FnOnce(T) -> String) -> String {
        match result {
            Ok(value) => format(value),
            Err(error) => self.error(&error),
        }
    }
}

fn section(title: &str, body: &str) -> String {
    format!(
        r#"<section class="card"><h2>{}</h2>{body}</section>"#,
        esc(title)
    )
}

fn numbered_yaml(yaml: &str) -> String {
    let lines: String = yaml
        .split_inclusive('\n')
        .enumerate()
        .map(|(i, line)| format!("{:>4}  {}", i + 1, esc(line)))
        .collect();
    format!("<pre><code>{lines}</code></pre>")
}
