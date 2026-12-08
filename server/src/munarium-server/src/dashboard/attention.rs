// SPDX-License-Identifier: Apache-2.0
//! Needs attention (`/admin/attention`): every condition an operator should
//! act on, across products.
//!
//! Until unit S-17 lands, each route serves the "not yet available"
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
    Router::new().route("/admin/attention", get(page))
}

pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "needs attention",
        "Needs attention",
        Some(("/admin", "the overview's attention summary")),
    )
    .await
}
