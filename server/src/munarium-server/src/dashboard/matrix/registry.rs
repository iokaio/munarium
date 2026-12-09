// SPDX-License-Identifier: Apache-2.0
//! Matrix asset versions, applied YAML, and drift reported by Matrix.

use super::{numbered_yaml, section, MatrixPage, Panel};
use crate::charts::esc;
use crate::dashboard::{
    inventory::urlencode,
    states::{stacked_table, timestamp_text},
};
use crate::matrix_mgmt::{
    dto::{AssetListResponse, AssetSummary, DriftReport},
    AssetKind, ResultOf,
};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;

const PATH: &str = "/admin/matrix/registry";
const ACTIVE: &str = "matrix registry";

#[derive(Clone, Copy)]
struct Kind(AssetKind, &'static str, &'static str, &'static str);

const DATA_SOURCES: Kind = Kind(
    AssetKind::DataSource,
    "datasources",
    "DataSource",
    "Data sources",
);
const DOCUMENT_SOURCES: Kind = Kind(
    AssetKind::DocumentSource,
    "document-sources",
    "DocumentSource",
    "Document sources",
);
const CONTRACTS: Kind = Kind(
    AssetKind::Contract,
    "contracts",
    "QueryContract",
    "Contracts",
);
const DOCUMENTS: Kind = Kind(
    AssetKind::QueryDocument,
    "query-documents",
    "QueryDocument",
    "Query documents",
);
const METRICS: Kind = Kind(
    AssetKind::MetricView,
    "metricviews",
    "MetricView",
    "Metric views",
);
const VIEWS: Kind = Kind(AssetKind::DataView, "dataviews", "DataView", "Data views");
const MAPPINGS: Kind = Kind(AssetKind::Mapping, "mappings", "ClaimMapping", "Mappings");
const KINDS: [Kind; 7] = [
    DATA_SOURCES,
    DOCUMENT_SOURCES,
    CONTRACTS,
    DOCUMENTS,
    METRICS,
    VIEWS,
    MAPPINGS,
];

pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let page = match MatrixPage::open(&state, &headers, PATH, ACTIVE, "Matrix registry").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let client = match page.client().await {
        Ok(client) => client,
        Err(error) => return page.render(StatusCode::OK, page.error(&error)).await,
    };
    let list = |kind: Kind| client.assets(&page.admin, &page.request_id, kind.0, true);
    let (sources, document_sources, contracts, documents, metrics, views, mappings, drift) = tokio::join!(
        list(DATA_SOURCES),
        list(DOCUMENT_SOURCES),
        list(CONTRACTS),
        list(DOCUMENTS),
        list(METRICS),
        list(VIEWS),
        list(MAPPINGS),
        client.drift(&page.admin, &page.request_id, &[]),
    );
    let mut body = String::new();
    if let Err(error) = &drift {
        body.push_str(&section("Drift from git", &page.error(error)));
    }
    for (kind, assets) in KINDS.into_iter().zip([
        sources,
        document_sources,
        contracts,
        documents,
        metrics,
        views,
        mappings,
    ]) {
        body.push_str(&section(
            kind.3,
            &page.panel(assets, |assets| versions(kind, &assets.assets, &drift)),
        ));
    }
    page.render(StatusCode::OK, body).await
}

fn drift_for(kind: Kind, asset_ref: &str, report: &ResultOf<DriftReport>) -> String {
    let Ok(report) = report else {
        return "Unavailable".into();
    };
    let escaped_ref = esc(asset_ref);
    let flags = report
        .assets
        .iter()
        .filter(|row| {
            row.asset_ref == asset_ref && row.kind.as_deref().is_none_or(|key| key == kind.2)
        })
        .map(|row| {
            if row.kind.is_none() {
                format!("<p>drift reported for {escaped_ref}; Matrix did not report the kind</p>")
            } else {
                format!(
                    "<p>Drifted from git · {}</p>",
                    timestamp_text(&row.applied_at)
                )
            }
        })
        .collect::<String>();
    if flags.is_empty() {
        "—".into()
    } else {
        flags
    }
}

fn versions(kind: Kind, assets: &[AssetSummary], drift: &ResultOf<DriftReport>) -> String {
    if assets.is_empty() {
        return Panel::Empty {
            appears: "No assets of this kind are registered.",
            creates: "Applied asset versions appear here.",
        }
        .render();
    }
    let rows = assets
        .iter()
        .map(|asset| {
            vec![
                format!(
                    r#"<a href="{PATH}/{}/{}">{}</a>"#,
                    kind.1,
                    urlencode(&asset.asset_ref),
                    esc(&asset.asset_ref)
                ),
                timestamp_text(&asset.created_at),
                drift_for(kind, &asset.asset_ref, drift),
            ]
        })
        .collect::<Vec<_>>();
    Panel::Ok(stacked_table(
        &["Asset version", "Applied", "Git drift"],
        &rows,
        "",
    ))
    .render()
}

pub(super) async fn detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((kind, name)): Path<(String, String)>,
) -> Response {
    let path = format!("{PATH}/{}/{}", urlencode(&kind), urlencode(&name));
    let page =
        match MatrixPage::open(&state, &headers, &path, ACTIVE, "Matrix registry asset").await {
            Ok(page) => page,
            Err(response) => return response,
        };
    let Some(kind) = KINDS.into_iter().find(|k| k.1 == kind) else {
        return missing(&page).await;
    };
    let client = match page.client().await {
        Ok(client) => client,
        Err(error) => return page.render(StatusCode::OK, page.error(&error)).await,
    };
    let (assets, drift) = tokio::join!(
        client.assets(&page.admin, &page.request_id, kind.0, true),
        client.drift(&page.admin, &page.request_id, &[]),
    );
    let AssetListResponse { assets } = match assets {
        Ok(assets) => assets,
        Err(error) => return page.render(StatusCode::OK, page.error(&error)).await,
    };
    let base = name.split_once('@').map_or(name.as_str(), |(base, _)| base);
    let mut history: Vec<_> = assets.into_iter().filter(|row| row.name == base).collect();
    history.sort_by_key(|row| std::cmp::Reverse(row.version));
    let Some(index) = history
        .iter()
        .position(|asset| name == asset.name || name == asset.asset_ref)
    else {
        return missing(&page).await;
    };
    let current = &history[index];
    let previous = history.get(index + 1);
    let fetch = |asset: &AssetSummary| {
        let asset_ref = asset.asset_ref.clone();
        let admin = &page.admin;
        let id = &page.request_id;
        async move { client.asset_yaml(admin, id, kind.0, &asset_ref).await }
    };
    let (yaml, old) = tokio::join!(fetch(current), async {
        match previous {
            Some(asset) => Some(fetch(asset).await),
            None => None,
        }
    });
    let mut body = format!(r#"<p><a href="{PATH}">Back to Matrix registry</a></p>"#);
    if let Err(error) = &drift {
        body.push_str(&section("Drift from git", &page.error(error)));
    }
    let applied = match &yaml {
        Ok(yaml) => {
            let hash = short_hash(&format!("{:x}", Sha256::digest(yaml.as_bytes())));
            Panel::Ok(format!(r#"<p>SHA-256 {hash}</p><p><a href="/admin/matrix/author?kind={}&amp;name={}">Edit as a draft</a></p>{}"#,
                kind.1, urlencode(&current.asset_ref), numbered_yaml(yaml))).render()
        }
        Err(error) => page.error(error),
    };
    body.push_str(&section(&current.asset_ref, &applied));
    body.push_str(&section("Versions", &versions(kind, &history, &drift)));
    if let Ok(yaml) = &yaml {
        let diff = match old {
            Some(Ok(old)) => {
                let diff = crate::textdiff::unified(&old, yaml);
                if diff.is_empty() {
                    Panel::Empty {
                        appears: "These versions have identical YAML.",
                        creates: "Changed lines appear here when the versions differ.",
                    }
                    .render()
                } else {
                    Panel::Ok(format!("<pre><code>{}</code></pre>", esc(&diff))).render()
                }
            }
            Some(Err(error)) => page.error(&error),
            None => Panel::Empty {
                appears: "There is no previous version.",
                creates: "A comparison appears after another version is applied.",
            }
            .render(),
        };
        body.push_str(&section("Changes from the previous version", &diff));
    }
    page.render(StatusCode::OK, body).await
}

async fn missing(page: &MatrixPage<'_>) -> Response {
    page.render(
        StatusCode::NOT_FOUND,
        Panel::Error {
            message: "Matrix registry asset not found.",
            request_id: &page.request_id,
        }
        .render(),
    )
    .await
}

pub(super) fn short_hash(hash: &str) -> String {
    let short: String = hash.chars().take(16).collect();
    let tail = if short.len() < hash.len() { "…" } else { "" };
    format!(
        r#"<code title="{}">{}{tail}</code>"#,
        esc(hash),
        esc(&short)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kind_aware_and_legacy_drift_rows() {
        for kind in [r#","kind":null"#, ""] {
            let json = format!(
                r#"{{"assets":[{{"asset_ref":"sample@1","applied_at":"2026-12-08T00:00:00Z"{kind}}}]}}"#
            );
            let report = Ok(serde_json::from_str(&json).unwrap());
            for asset_kind in KINDS {
                assert!(drift_for(asset_kind, "sample@1", &report)
                    .contains("drift reported for sample@1; Matrix did not report the kind"));
                assert_eq!(drift_for(asset_kind, "sample@2", &report), "—");
            }
        }
        let report = Ok(serde_json::from_str(r#"{"assets":[{"asset_ref":"sample@1","kind":"QueryDocument","applied_at":"2026-12-08T00:00:00Z"}]}"#).unwrap());
        assert!(drift_for(DOCUMENTS, "sample@1", &report).contains("Drifted from git"));
        assert_eq!(drift_for(DOCUMENT_SOURCES, "sample@1", &report), "—");
    }
}
