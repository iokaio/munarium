// SPDX-License-Identifier: Apache-2.0
//! Matrix job filters, details, and sync history.

use super::super::{
    path_segment, refresh_url,
    states::{timestamp_text, Panel},
};
use super::status::{link, pairs, query_url, section, table, Page};
use crate::{
    charts::esc,
    matrix_mgmt::dto::{CheckpointsReport, JobListResponse, JobRow, SyncRunsReport},
    state::AppState,
};
use axum::{
    extract::{OriginalUri, Path, Query, State},
    http::HeaderMap,
    response::Response,
};
use serde::Deserialize;
use std::sync::Arc;

pub(super) const PATH: &str = "/admin/matrix/jobs";
const ACTIVE: &str = "matrix jobs";
const FILTERS: [(&str, &str); 3] = [("queue", "Queue"), ("state", "State"), ("source", "Source")];

#[derive(Default, Deserialize)]
pub(super) struct Filters {
    queue: Option<String>,
    state: Option<String>,
    source: Option<String>,
    cursor: Option<String>,
}

impl Filters {
    fn fields(&self) -> [Option<&str>; 3] {
        [
            self.queue.as_deref(),
            self.state.as_deref(),
            self.source.as_deref(),
        ]
    }

    fn query(&self) -> Vec<(&str, &str)> {
        FILTERS
            .into_iter()
            .zip(self.fields())
            .filter_map(|((key, _), value)| value.filter(|v| !v.is_empty()).map(|v| (key, v)))
            .collect()
    }

    fn form(&self) -> String {
        let controls: String = FILTERS
            .into_iter()
            .zip(self.fields())
            .map(|((key, label), value)| {
                format!(
                    r#"<label>{label} <input type="text" name="{key}" value="{}"></label>"#,
                    esc(value.unwrap_or_default())
                )
            })
            .collect();
        format!(
            r#"<form class="action" action="{PATH}" method="get">{controls}<button type="submit">Filter jobs</button></form>"#
        )
    }
}

pub(super) async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Query(filters): Query<Filters>,
) -> Response {
    let page = match Page::open(&state, &headers, &uri, ACTIVE, "Matrix jobs").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let (client, admin, id) = (page.client, &page.admin, &page.request_id);
    let query = filters.query();
    let mut matrix_query = query.clone();
    if let Some(cursor) = &filters.cursor {
        matrix_query.push(("cursor", cursor));
    }
    let (jobs, runs, checkpoints) = tokio::join!(
        client.jobs(admin, id, &matrix_query),
        client.sync_runs(admin, id, &[]),
        client.checkpoints(admin, id, &[]),
    );
    let results = page.result(jobs, |result| {
        let paging = result
            .next_cursor
            .as_deref()
            .map_or_else(String::new, |next| {
                let mut query = query.clone();
                query.push(("cursor", next));
                format!("<p>{}</p>", link(&query_url(PATH, &query), "Older jobs"))
            });
        format!("{}{paging}", job_table(result))
    });
    let refreshing = uri.query() == Some("refresh=1");
    let body = format!(
        "{}{}{}{}{}",
        filters.form(),
        refresh_link(PATH, refreshing, !matrix_query.is_empty()),
        section("Jobs", results),
        section("Sync runs", page.result(runs, sync_runs)),
        section("Checkpoints", page.result(checkpoints, checkpoint_table))
    );
    page.render(&body, refreshing.then_some(PATH))
}

pub(super) async fn detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(job_id): Path<String>,
) -> Response {
    let page = match Page::open(&state, &headers, &uri, ACTIVE, "Matrix job").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let job = page
        .client
        .job(&page.admin, &page.request_id, &job_id, &[])
        .await;
    let job = match page.detail(job) {
        Ok(job) => job,
        Err(response) => return response,
    };
    let path = job_path(&job_id);
    let refreshing = uri.query() == Some("refresh=1");
    let body = format!(
        "<p>{}</p>{}{}",
        link(PATH, "All Matrix jobs"),
        refresh_link(&path, refreshing, false),
        section("Job", job_detail(job))
    );
    page.render(&body, refreshing.then_some(&path))
}

fn refresh_link(path: &str, refreshing: bool, filtered: bool) -> String {
    let link = if refreshing {
        link(path, "Stop refreshing")
    } else {
        let label = if filtered {
            "Refresh all jobs every 10 s"
        } else {
            "Refresh every 10 s"
        };
        link(&refresh_url(path), label)
    };
    format!("<p>{link}</p>")
}

fn job_path(id: &str) -> String {
    format!("{PATH}/{}", path_segment(id))
}

fn reason(job: &JobRow) -> String {
    match (&job.error_code, &job.error_message) {
        (Some(code), Some(message)) => format!("<code>{}</code> {}", esc(code), esc(message)),
        (Some(code), None) => format!("<code>{}</code>", esc(code)),
        (None, Some(message)) => esc(message),
        (None, None) => "—".into(),
    }
}

pub(super) fn job_table(report: JobListResponse) -> String {
    table(
        &[
            "Job", "Queue", "Kind", "Target", "State", "Created", "Reason",
        ],
        report
            .jobs
            .into_iter()
            .map(|job| {
                vec![
                    link(&job_path(&job.id), &job.id),
                    esc(&job.queue),
                    esc(&job.kind),
                    esc(&job.target),
                    esc(&job.state),
                    timestamp_text(&job.created_at),
                    reason(&job),
                ]
            })
            .collect(),
        "Matching jobs appear here.",
        "Scheduling sync or reconciliation creates a job.",
    )
}

fn job_detail(job: JobRow) -> String {
    let reason = if job.error_code.is_some() || job.error_message.is_some() {
        Panel::Ok(format!("<p>{}</p>", reason(&job)))
    } else {
        Panel::Empty {
            appears: "A failure or refusal reason appears here when Matrix records one.",
            creates: "A worker records the reason when it fails or refuses the job.",
        }
    };
    let details = Panel::Ok(pairs(&[
        ("Job", esc(&job.id)),
        ("Queue", esc(&job.queue)),
        ("Kind", esc(&job.kind)),
        ("Target", esc(&job.target)),
        ("Entity", esc(&job.entity)),
        ("State", esc(&job.state)),
        ("Attempts", job.attempts.to_string()),
        ("Worker", esc(job.claimed_by.as_deref().unwrap_or("—"))),
        ("Run", esc(job.run_id.as_deref().unwrap_or("—"))),
        ("Created", timestamp_text(&job.created_at)),
        ("Updated", timestamp_text(&job.updated_at)),
        ("Scheduled", timestamp_text(&job.scheduled_at)),
        ("Age", format!("{} s", job.age_seconds)),
    ]))
    .render();
    format!(
        "{details}{}",
        section("Failure or refusal", reason.render())
    )
}

pub(super) fn sync_runs(report: SyncRunsReport) -> String {
    table(
        &[
            "Run",
            "Source",
            "Entity",
            "State",
            "Records read",
            "Started",
            "Ended",
            "Refusal",
        ],
        report
            .runs
            .into_iter()
            .map(|row| {
                vec![
                    esc(&row.id),
                    esc(&row.source),
                    esc(&row.entity),
                    esc(&row.state),
                    row.records_read.to_string(),
                    timestamp_text(&row.started_at),
                    row.ended_at
                        .as_deref()
                        .map_or_else(|| "—".into(), timestamp_text),
                    esc(row.refusal.as_deref().unwrap_or("—")),
                ]
            })
            .collect(),
        "Recent sync runs appear here.",
        "A worker records a run when it processes a sync job.",
    )
}

pub(super) fn checkpoint_table(report: CheckpointsReport) -> String {
    table(
        &[
            "Source",
            "Entity",
            "Version",
            "Watermark",
            "Event position",
            "Updated",
        ],
        report
            .checkpoints
            .into_iter()
            .map(|row| {
                vec![
                    esc(&row.source),
                    esc(&row.entity),
                    esc(&row.version),
                    esc(row.watermark.as_deref().unwrap_or("—")),
                    esc(row.event_position.as_deref().unwrap_or("—")),
                    timestamp_text(&row.updated_at),
                ]
            })
            .collect(),
        "Checkpoints appear here.",
        "A sync records its progress for the next run.",
    )
}
