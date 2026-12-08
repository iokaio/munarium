// SPDX-License-Identifier: Apache-2.0
//! Settings (`/admin/settings`): the effective configuration of Server,
//! Matrix and inference endpoints, read-only.
//!
//! Until unit S-16 lands, each route serves the "not yet available"
//! panel under its registered navigation entry (unit S-01). The owning unit
//! replaces the handlers and adds its detail and action routes to
//! [`routes`], so the console's route table in `dashboard/mod.rs` does not
//! change.

use crate::state::AppState;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::get;
use axum::Router;
use std::sync::Arc;

/// This module's console routes, merged into the console router.
pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new().route("/admin/settings", get(page))
}

pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "settings",
        "Settings",
        Some(("/admin/health", "the health page's configuration")),
    )
    .await
}
