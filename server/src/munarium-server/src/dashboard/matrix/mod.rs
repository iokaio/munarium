// SPDX-License-Identifier: Apache-2.0
//! Routes for the unified Matrix console.

mod document_sources;
mod jobs;
mod sources;
pub(super) mod status;

use super::states::stub;
use crate::state::AppState;
use axum::{extract::State, http::HeaderMap, routing::get, Router};
use std::sync::Arc;

pub(super) fn routes() -> Router<Arc<AppState>> {
    let router = Router::new()
        .route("/admin/matrix", get(status::get))
        .route("/admin/matrix/sources", get(sources::list))
        .route("/admin/matrix/sources/{name}", get(sources::detail))
        .route(
            "/admin/matrix/document-sources",
            get(document_sources::list),
        )
        .route(
            "/admin/matrix/document-sources/{name}",
            get(document_sources::detail),
        )
        .route("/admin/matrix/jobs", get(jobs::list))
        .route("/admin/matrix/jobs/{id}", get(jobs::detail));

    // The units that own these pages replace their stub routes.
    [
        ("/admin/matrix/journal", "matrix journal", "Matrix journal"),
        (
            "/admin/matrix/verification",
            "matrix verification",
            "Matrix verification",
        ),
        (
            "/admin/matrix/mappings",
            "matrix mappings",
            "Matrix mappings",
        ),
        (
            "/admin/matrix/registry",
            "matrix registry",
            "Matrix registry",
        ),
        ("/admin/matrix/author", "matrix author", "Matrix author"),
    ]
    .into_iter()
    .fold(router, |router, (path, active, title)| {
        router.route(
            path,
            get(
                move |State(state): State<Arc<AppState>>, headers: HeaderMap| async move {
                    stub(
                        &state,
                        &headers,
                        active,
                        title,
                        Some(("/admin/matrix", "Matrix status")),
                    )
                    .await
                },
            ),
        )
    })
}
