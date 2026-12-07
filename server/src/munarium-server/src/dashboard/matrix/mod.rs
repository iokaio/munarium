// SPDX-License-Identifier: Apache-2.0
//! The Matrix group's pages after Matrix status. `/admin/matrix` itself
//! keeps its 1.5.3 handler (`inventory::matrix`) until S-09 replaces it.
//!
//! Until unit S-09, S-10, S-11 or S-12 lands, each route serves the "not yet available"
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
        .route("/admin/matrix/sources", get(sources))
        .route("/admin/matrix/document-sources", get(document_sources))
        .route("/admin/matrix/jobs", get(jobs))
        .route("/admin/matrix/journal", get(journal))
        .route("/admin/matrix/verification", get(verification))
        .route("/admin/matrix/mappings", get(mappings))
        .route("/admin/matrix/registry", get(registry))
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

pub(super) async fn journal(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "matrix journal",
        "Matrix journal",
        Some(("/admin/matrix", "Matrix status")),
    )
    .await
}

pub(super) async fn verification(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    super::states::stub(
        &state,
        &headers,
        "matrix verification",
        "Matrix verification",
        Some(("/admin/matrix", "Matrix status")),
    )
    .await
}

pub(super) async fn mappings(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "matrix mappings",
        "Matrix mappings",
        Some(("/admin/matrix", "Matrix status")),
    )
    .await
}

pub(super) async fn registry(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    super::states::stub(
        &state,
        &headers,
        "matrix registry",
        "Matrix registry",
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
