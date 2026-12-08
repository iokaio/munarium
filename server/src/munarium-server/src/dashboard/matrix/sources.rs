// SPDX-License-Identifier: Apache-2.0
//! Matrix data sources, their operational status, and applied YAML.

use super::super::{
    path_segment,
    states::{timestamp_text, Panel},
};
use super::{
    jobs::{checkpoint_table, job_table, sync_runs},
    operate::{self, Action},
    status::{link, section, table, Page},
};
use crate::{
    charts::esc,
    matrix_mgmt::{dto::AssetSummary, AssetKind, JournalFilters},
    state::AppState,
};
use axum::{
    extract::{OriginalUri, Path, State},
    http::HeaderMap,
    response::Response,
};
use serde::Deserialize;
use std::sync::Arc;

const PATH: &str = "/admin/matrix/sources";
const ACTIVE: &str = "matrix sources";

pub(super) async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
) -> Response {
    let page = match Page::open(&state, &headers, &uri, ACTIVE, "Matrix sources").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let assets = page
        .client
        .assets(&page.admin, &page.request_id, AssetKind::DataSource, false)
        .await;
    let body = match assets {
        Err(error) => page.failure(&error),
        Ok(assets) => {
            let mut rows = Vec::new();
            // Bound fan-out while retaining Matrix's per-source history filters.
            for batch in assets.assets.chunks(4) {
                let (first, second, third, fourth) = tokio::join!(
                    source_row(&page, batch.first()),
                    source_row(&page, batch.get(1)),
                    source_row(&page, batch.get(2)),
                    source_row(&page, batch.get(3)),
                );
                rows.extend([first, second, third, fourth].into_iter().flatten());
            }
            table(
                &[
                    "Source",
                    "Asset",
                    "Last sync",
                    "Outcome",
                    "Latest checkpoint",
                    "Last probe",
                ],
                rows,
                "Matrix data sources appear here.",
                "Applying a DataSource registers it in Matrix.",
            )
        }
    };
    page.render(&section("Data sources", body), None)
}

async fn source_row(page: &Page<'_>, asset: Option<&AssetSummary>) -> Option<Vec<String>> {
    let asset = asset?;
    let (client, admin, id) = (page.client, &page.admin, &page.request_id);
    let query = [("source", asset.name.as_str())];
    let latest = [query[0], ("limit", "1")];
    let probes = JournalFilters {
        kind: Some("probe"),
        source: Some(&asset.name),
        ..Default::default()
    };
    let (runs, checkpoints, probe) = tokio::join!(
        client.sync_runs(admin, id, &latest),
        client.checkpoints(admin, id, &query),
        client.journal(admin, id, &probes),
    );
    let (last_sync, outcome) = match runs {
        Ok(report) => report.runs.first().map_or_else(
            || ("No sync runs yet".into(), "—".into()),
            |row| (timestamp_text(&row.started_at), esc(&row.state)),
        ),
        Err(error) => (page.failure(&error), "—".into()),
    };
    let checkpoint = page.result(checkpoints, |report| {
        report
            .checkpoints
            .iter()
            .map(|row| row.updated_at.as_str())
            .max_by_key(|raw| super::super::states::parse_stored(raw))
            .map_or_else(|| "No checkpoint yet".into(), checkpoint_age)
    });
    let probe = page.result(probe, |report| {
        report.entries.first().map_or_else(
            || "No probe has run yet".into(),
            |row| {
                format!(
                    "{} · {}",
                    esc(&row.outcome),
                    timestamp_text(&row.created_at)
                )
            },
        )
    });
    Some(vec![
        link(&source_path(&asset.name), &asset.name),
        esc(&asset.asset_ref),
        last_sync,
        outcome,
        checkpoint,
        probe,
    ])
}

fn checkpoint_age(raw: &str) -> String {
    let time = timestamp_text(raw);
    super::super::states::parse_stored(raw).map_or(time.clone(), |date| {
        let age = (chrono::Utc::now() - date).num_seconds().max(0);
        format!("{age} s ago · {time}")
    })
}

fn source_path(name: &str) -> String {
    format!("{PATH}/{}", path_segment(name))
}

pub(super) async fn detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
) -> Response {
    let page = match Page::open(&state, &headers, &uri, ACTIVE, "Matrix source").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let (client, admin, id) = (page.client, &page.admin, &page.request_id);
    let yaml = match page.detail(
        client
            .asset_yaml(admin, id, AssetKind::DataSource, &name)
            .await,
    ) {
        Ok(yaml) => yaml,
        Err(response) => return response,
    };
    let query = [("source", name.as_str())];
    let sync_jobs = [query[0], ("kind", "sync")];
    let (checkpoints, runs, jobs, drift) = tokio::join!(
        client.checkpoints(admin, id, &query),
        client.sync_runs(admin, id, &query),
        client.jobs(admin, id, &sync_jobs),
        client.drift(admin, id, &[]),
    );
    let actions = if yaml.is_ok() {
        let controls = operate::controls(
            client,
            admin,
            id,
            &[Action::Probe, Action::Introspect, Action::Sync],
            false,
            |available| available.target(&name),
            |error| page.failure(error),
        )
        .await;
        section("Source actions", controls)
    } else {
        String::new()
    };
    let body = [
        format!(
            "<p>{}</p><p>Source <code>{}</code></p>",
            link(PATH, "All Matrix sources"),
            esc(&name)
        ),
        section("Checkpoints", page.result(checkpoints, checkpoint_table)),
        section("Recent sync runs", page.result(runs, sync_runs)),
        section("Recent jobs", page.result(jobs, job_table)),
        actions,
        section(
            "Registry drift",
            page.result(drift, |r| {
                let Some(reference) = asset_reference(&yaml) else {
                    return Panel::Error {
                        message: "Matrix did not supply the applied source version",
                        request_id: id,
                    }
                    .render();
                };
                let mut rows = r.assets.iter().filter(|row| row.asset_ref == reference);
                let content = if rows
                    .clone()
                    .any(|row| row.kind.as_deref() == Some("DataSource"))
                {
                    "Drifted: applied in place.".into()
                } else if rows.any(|row| row.kind.is_none()) {
                    format!(
                        "drift reported for {}; Matrix did not report the kind",
                        esc(&reference)
                    )
                } else {
                    "No in-place drift recorded.".into()
                };
                Panel::Ok(format!("<p>{content}</p>")).render()
            }),
        ),
        yaml_panel(yaml),
    ]
    .concat();
    page.render(&body, None)
}

pub(super) fn asset_reference(yaml: &str) -> Option<String> {
    #[derive(Deserialize)]
    struct AppliedAsset {
        metadata: Metadata,
    }
    #[derive(Deserialize)]
    struct Metadata {
        name: String,
        version: u32,
    }
    let asset: AppliedAsset = serde_saphyr::from_str(yaml).ok()?;
    Some(format!(
        "{}@{}",
        asset.metadata.name, asset.metadata.version
    ))
}

pub(super) fn yaml_panel(yaml: String) -> String {
    Panel::Ok(format!(
        "<details class=\"card\"><summary>Applied YAML</summary><pre>{}</pre></details>",
        esc(&yaml)
    ))
    .render()
}
