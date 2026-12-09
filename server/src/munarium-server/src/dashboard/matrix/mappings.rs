// SPDX-License-Identifier: Apache-2.0
//! Mapping definitions, promotion gates, reconcile jobs and action controls.

use super::{
    numbered_yaml,
    operate::{self, Action},
    section, MatrixPage, Panel,
};
use crate::charts::esc;
use crate::dashboard::{
    inventory::urlencode,
    states::{stacked_table, timestamp_text},
};
use crate::matrix_mgmt::{
    dto::{EffectiveConfigResponse, GateHistory, JobRow, PromotionStatus},
    AssetKind, Client, Error, ResultOf,
};
use crate::state::AppState;
use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use std::sync::Arc;

const PATH: &str = "/admin/matrix/mappings";
const ACTIVE: &str = "matrix mappings";
const JOB_PAGE_LIMIT: usize = 3;
const JOB_PAGE_SIZE: usize = 50;
const MAPPING_JOB_LIMIT: usize = 20;

pub(super) async fn page(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let page = match MatrixPage::open(&state, &headers, PATH, ACTIVE, "Matrix mappings").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let result = match page.client().await {
        Ok(client) => {
            client
                .assets(&page.admin, &page.request_id, AssetKind::Mapping, false)
                .await
        }
        Err(error) => Err(error),
    };
    let body = page.panel(result, |list| {
        if list.assets.is_empty() {
            return Panel::Empty {
                appears: "No mappings are registered.",
                creates: "Apply a claim mapping to list it here.",
            }
            .render();
        }
        let rows = list
            .assets
            .into_iter()
            .map(|asset| {
                vec![
                    format!(
                        r#"<a href="{PATH}/{}">{}</a>"#,
                        urlencode(&asset.name),
                        esc(&asset.asset_ref)
                    ),
                    esc(asset.source.as_deref().unwrap_or("—")),
                    timestamp_text(&asset.created_at),
                ]
            })
            .collect::<Vec<_>>();
        Panel::Ok(stacked_table(&["Mapping", "Source", "Applied"], &rows, "")).render()
    });
    page.render(StatusCode::OK, body).await
}

pub(super) async fn detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> Response {
    let path = format!("{PATH}/{}", urlencode(&name));
    let page = match MatrixPage::open(&state, &headers, &path, ACTIVE, "Matrix mapping").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let client = match page.client().await {
        Ok(client) => client,
        Err(error) => return page.render(StatusCode::OK, page.error(&error)).await,
    };
    let (admin, id) = (&page.admin, &page.request_id);
    let (yaml, promotion, history, config, jobs) = tokio::join!(
        client.asset_yaml(admin, id, AssetKind::Mapping, &name),
        client.promotion(admin, id, &name, &[]),
        client.gate_history(admin, id, &name, &[]),
        client.effective_config(admin, id, &[]),
        mapping_jobs(client, &page, &name),
    );
    let actions = if yaml.is_ok() {
        let controls = operate::controls(
            client,
            admin,
            id,
            &[
                Action::MappingRun,
                Action::Promote,
                Action::Demote,
                Action::Rollback,
            ],
            false,
            |available| available.target(&name),
            |error| page.error(error),
        )
        .await;
        section("Mapping actions", &controls)
    } else {
        String::new()
    };
    if let Err(
        error @ Error::Refused {
            from_matrix: true,
            code,
            ..
        },
    ) = &yaml
    {
        if code == "not-found" {
            return page.render(StatusCode::NOT_FOUND, page.error(error)).await;
        }
    }
    let mut body = format!(r#"<p><a href="{PATH}">Back to Matrix mappings</a></p>"#);
    body.push_str(&section(
        "Promotion",
        &page.panel(promotion, promotion_panel),
    ));
    body.push_str(&section(
        "Promotion thresholds",
        &page.panel(config, thresholds),
    ));
    body.push_str(&section("Gate history", &page.panel(history, gate_history)));
    body.push_str(&section(
        "Recent mapping jobs",
        &page.panel(jobs, |(jobs, scan_limited)| recent_jobs(jobs, scan_limited)),
    ));
    body.push_str(&section(
        &name,
        &page.panel(yaml, |yaml| Panel::Ok(numbered_yaml(&yaml)).render()),
    ));
    page.render(StatusCode::OK, body + &actions).await
}

fn promotion_panel(status: PromotionStatus) -> String {
    let mut body = format!(
        "<p>Mode {} · {} · {} authority scopes</p>",
        esc(&status.mode),
        if status.promoted {
            "promoted"
        } else {
            "not promoted"
        },
        status.authority_scopes
    );
    if let Some(version) = status.promoted_version {
        body.push_str(&format!("<p>Promoted version {version}</p>"));
    }
    if let Some(decision) = status.decision_id {
        body.push_str(&format!("<p>Decision <code>{}</code></p>", esc(&decision)));
    }
    if let Some(at) = status.promoted_at {
        body.push_str(&format!("<p>Promoted {}</p>", timestamp_text(&at)));
    }
    if let Some(gates) = status.gates {
        body.push_str(&format!(
            "<p>Identity precision {:.2}% · Value conformance {:.2}% · {} observations</p>",
            gates.identity_precision * 100.0,
            gates.value_conformance * 100.0,
            gates.observations
        ));
    }
    if let Some(run) = status.latest_run {
        body.push_str(&format!(
            "<p>Latest run <code>{}</code> · {}</p>",
            esc(&run.run_id),
            esc(&run.state)
        ));
    }
    Panel::Ok(body).render()
}

fn thresholds(config: EffectiveConfigResponse) -> String {
    let rows: Vec<_> = [
        (
            "PROMOTION_MIN_IDENTITY_PRECISION",
            "Minimum identity precision",
        ),
        (
            "PROMOTION_MIN_VALUE_CONFORMANCE",
            "Minimum value conformance",
        ),
    ]
    .into_iter()
    .filter_map(|(name, label)| {
        let value = config
            .settings
            .iter()
            .find(|s| s.name == name && s.class == "deploy")?
            .value
            .as_deref()?
            .parse::<f64>()
            .ok()
            .filter(|val| (0.0..=1.0).contains(val))?;
        Some(vec![label.into(), format!("{:.2}%", value * 100.0)])
    })
    .collect();
    if rows.len() != 2 {
        return Panel::Empty {
            appears: "Matrix did not report both promotion thresholds.",
            creates: "The effective configuration supplies the thresholds.",
        }
        .render();
    }
    Panel::Ok(stacked_table(&["Threshold", "Effective value"], &rows, "")).render()
}

fn gate_history(history: GateHistory) -> String {
    if history.runs.is_empty() {
        return Panel::Empty {
            appears: "no completed run to measure — run it in shadow first",
            creates: "Completed runs provide observations for the promotion gates.",
        }
        .render();
    }
    let rows = history
        .runs
        .into_iter()
        .map(|run| {
            vec![
                esc(&run.run_id),
                run.ended_at
                    .as_deref()
                    .map_or_else(|| "—".into(), timestamp_text),
                esc(&run.state),
                run.observations.to_string(),
                format!(
                    "{:.2}% ({:+.2} pp)",
                    run.identity_precision * 100.0,
                    run.identity_margin * 100.0
                ),
                format!(
                    "{:.2}% ({:+.2} pp)",
                    run.value_conformance * 100.0,
                    run.value_margin * 100.0
                ),
                if run.would_pass {
                    "pass".into()
                } else {
                    "fail".into()
                },
            ]
        })
        .collect::<Vec<_>>();
    Panel::Ok(stacked_table(
        &[
            "Run",
            "Ended",
            "State",
            "Observations",
            "Identity precision (margin)",
            "Value conformance (margin)",
            "Current gates",
        ],
        &rows,
        "",
    ))
    .render()
}

async fn mapping_jobs(
    client: &Client,
    page: &MatrixPage<'_>,
    name: &str,
) -> ResultOf<(Vec<JobRow>, bool)> {
    // Matrix has no dedicated target parameter. Scan newest-first reconcile
    // jobs and match the mapping target exactly.
    let limit = JOB_PAGE_SIZE.to_string();
    let mut matching = Vec::new();
    let mut cursor = None;
    for _ in 0..JOB_PAGE_LIMIT {
        let mut query = vec![
            ("queue", "reconcile"),
            ("kind", "mapping"),
            ("limit", limit.as_str()),
        ];
        if let Some(cursor) = cursor.as_deref() {
            query.push(("cursor", cursor));
        }
        let jobs = client.jobs(&page.admin, &page.request_id, &query).await?;
        matching.extend(
            jobs.jobs
                .into_iter()
                .filter(|job| job.kind == "mapping" && job.target == name)
                .take(MAPPING_JOB_LIMIT - matching.len()),
        );
        cursor = jobs.next_cursor;
        if matching.len() == MAPPING_JOB_LIMIT || cursor.is_none() {
            return Ok((matching, false));
        }
    }
    Ok((matching, true))
}

fn recent_jobs(jobs: Vec<JobRow>, scan_limited: bool) -> String {
    let rows = jobs
        .into_iter()
        .map(|job| {
            vec![
                esc(&job.id),
                esc(&job.state),
                job.attempts.to_string(),
                timestamp_text(&job.created_at),
                esc(job.error_code.as_deref().unwrap_or("—")),
            ]
        })
        .collect::<Vec<_>>();
    let panel = if rows.is_empty() {
        Panel::Empty {
            appears: if scan_limited {
                "No jobs for this mapping in the queue pages checked."
            } else {
                "No recent mapping jobs."
            },
            creates: "Reconcile jobs appear here after Matrix queues them.",
        }
    } else {
        Panel::Ok(stacked_table(
            &["Job", "State", "Attempts", "Created", "Refusal code"],
            &rows,
            "",
        ))
    };
    let mut body = panel.render();
    if scan_limited {
        body.push_str(&format!(
            "<p>Search stopped after {JOB_PAGE_LIMIT} pages of up to {JOB_PAGE_SIZE} reconcile jobs. Older jobs may exist.</p>",
        ));
    }
    body
}
