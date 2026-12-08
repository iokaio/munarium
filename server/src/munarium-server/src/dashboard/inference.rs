// SPDX-License-Identifier: Apache-2.0
//! The inference group: endpoints (`/admin/inference`) and bindings
//! (`/admin/inference/bindings`).
//!
//! Until unit S-14 lands, each route serves the "not yet available"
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
    Router::new()
        .route("/admin/inference", get(endpoints))
        .route("/admin/inference/bindings", get(bindings))
}

pub(super) async fn endpoints(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "inference endpoints",
        "Inference endpoints",
        Some(("/admin/providers", "providers")),
    )
    .await
}

pub(super) async fn bindings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "inference bindings",
        "Inference bindings",
        Some(("/admin/collections", "collections")),
    )
    .await
}
