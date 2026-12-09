// SPDX-License-Identifier: Apache-2.0
//! Current verifiable assets and their latest recorded outcomes.

use super::{
    operate::{self, Action},
    section, MatrixPage, Panel,
};
use crate::charts::esc;
use crate::dashboard::states::{stacked_table, timestamp_text};
use crate::matrix_mgmt::{
    dto::{AssetListResponse, VerificationsReport},
    AssetKind, ResultOf,
};
use crate::state::AppState;
use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use std::sync::Arc;

const PATH: &str = "/admin/matrix/verification";

pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let page = match MatrixPage::open(
        &state,
        &headers,
        PATH,
        "matrix verification",
        "Matrix verification",
    )
    .await
    {
        Ok(page) => page,
        Err(response) => return response,
    };
    let client = match page.client().await {
        Ok(client) => client,
        Err(error) => return page.render(StatusCode::OK, page.error(&error)).await,
    };
    let (contracts, metrics, views, report) = tokio::join!(
        client.assets(&page.admin, &page.request_id, AssetKind::Contract, false),
        client.assets(&page.admin, &page.request_id, AssetKind::MetricView, false),
        client.assets(&page.admin, &page.request_id, AssetKind::DataView, false),
        client.verifications(&page.admin, &page.request_id, &[]),
    );
    let mut body = String::new();
    if let Err(error) = &report {
        body.push_str(&section("Verification results", &page.error(error)));
    }
    for (title, kind, assets, action) in [
        (
            "Contracts",
            "QueryContract",
            contracts,
            Action::VerifyContract,
        ),
        ("Metric views", "MetricView", metrics, Action::VerifyMetric),
        ("Data views", "DataView", views, Action::VerifyData),
    ] {
        let content = match assets {
            Ok(assets) if !assets.assets.is_empty() && !page.admin.read_only() => {
                operate::controls(
                    client,
                    &page.admin,
                    &page.request_id,
                    &[action],
                    true,
                    |available| rows(&assets, kind, &report, |name| available.target(name)),
                    |error| {
                        format!(
                            "{}{}",
                            page.error(error),
                            rows(&assets, kind, &report, |_| String::new())
                        )
                    },
                )
                .await
            }
            other => page.panel(other, |assets| {
                rows(&assets, kind, &report, |_| String::new())
            }),
        };
        body.push_str(&section(title, &content));
    }
    page.render(StatusCode::OK, body).await
}

fn rows(
    assets: &AssetListResponse,
    kind: &str,
    report: &ResultOf<VerificationsReport>,
    action: impl Fn(&str) -> String,
) -> String {
    if assets.assets.is_empty() {
        return Panel::Empty {
            appears: "No assets of this kind are registered.",
            creates: "Applied assets will appear here with their latest verification results.",
        }
        .render();
    }
    let rows = assets
        .assets
        .iter()
        .map(|asset| {
            let result = match report {
                Ok(report) => report
                    .verifications
                    .iter()
                    .find(|v| v.kind == kind && v.name == asset.name)
                    .map_or_else(
                        || "no verification on record".into(),
                        |v| {
                            format!(
                                "{} passed, {} failed · {} · {}",
                                v.passed,
                                v.failed,
                                timestamp_text(&v.verified_at),
                                super::registry::short_hash(&v.fingerprint)
                            )
                        },
                    ),
                Err(_) => "Verification history unavailable".into(),
            };
            vec![esc(&asset.asset_ref), result, action(&asset.name)]
        })
        .collect::<Vec<_>>();
    Panel::Ok(stacked_table(
        &["Asset", "Latest recorded verification", "Action"],
        &rows,
        "",
    ))
    .render()
}
