// SPDX-License-Identifier: Apache-2.0
//! The Matrix journal and its cursor-preserving filter form.

use super::{MatrixPage, Panel};
use crate::charts::esc;
use crate::dashboard::{
    inventory::urlencode,
    states::{stacked_table, timestamp_text},
};
use crate::matrix_mgmt::{dto::JournalListResponse, JournalFilters};
use crate::state::AppState;
use axum::extract::{rejection::QueryRejection, OriginalUri, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use serde::Deserialize;
use std::{fmt::Write, sync::Arc};

const PATH: &str = "/admin/matrix/journal";

#[derive(Default, Deserialize)]
pub(super) struct Filters {
    kind: Option<String>,
    source: Option<String>,
    asset: Option<String>,
    from: Option<String>,
    to: Option<String>,
    request_id: Option<String>,
    #[serde(default)]
    refusals: bool,
    cursor: Option<String>,
}

impl Filters {
    fn inputs(&self) -> [(&str, &str, Option<&str>); 6] {
        [
            ("kind", "Operation kind", value(&self.kind)),
            ("source", "Source", value(&self.source)),
            ("asset", "Asset reference", value(&self.asset)),
            ("from", "From (RFC 3339)", value(&self.from)),
            ("to", "To (RFC 3339)", value(&self.to)),
            ("request_id", "Request id", value(&self.request_id)),
        ]
    }

    fn form(&self) -> String {
        let mut html = format!(r#"<form class="action" method="get" action="{PATH}">"#);
        for (name, label, value) in self.inputs() {
            let _ = write!(
                html,
                r#"<label>{label} <input type="text" name="{name}" value="{}"></label>"#,
                esc(value.unwrap_or_default())
            );
        }
        let checked = if self.refusals { " checked" } else { "" };
        let _ = write!(
            html,
            r#"<label><input type="checkbox" name="refusals" value="true"{checked}> Refusals only</label><button type="submit">filter</button></form>"#
        );
        html
    }

    fn older(&self, cursor: &str) -> String {
        let mut href = format!("{PATH}?cursor={}", urlencode(cursor));
        for (name, _, value) in self.inputs() {
            if let Some(value) = value {
                let _ = write!(href, "&{name}={}", urlencode(value));
            }
        }
        if self.refusals {
            href.push_str("&refusals=true");
        }
        format!(
            r#"<p><a href="{}">older journal entries →</a></p>"#,
            esc(&href)
        )
    }
}

fn value(input: &Option<String>) -> Option<&str> {
    input.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

pub(super) async fn page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    query: Result<Query<Filters>, QueryRejection>,
) -> Response {
    let path = uri.path_and_query().map_or(PATH, |p| p.as_str());
    let page =
        match MatrixPage::open(&state, &headers, path, "matrix journal", "Matrix journal").await {
            Ok(page) => page,
            Err(response) => return response,
        };
    let Ok(Query(query)) = query else {
        return page
            .render(
                StatusCode::BAD_REQUEST,
                Panel::Error {
                    message: "Check the journal filters.",
                    request_id: &page.request_id,
                }
                .render(),
            )
            .await;
    };
    let mut body = query.form();
    let result = match page.client().await {
        Ok(client) => {
            client
                .journal(
                    &page.admin,
                    &page.request_id,
                    &JournalFilters {
                        kind: value(&query.kind),
                        source: value(&query.source),
                        asset: value(&query.asset),
                        refusals: query.refusals,
                        from: value(&query.from),
                        to: value(&query.to),
                        request_id: value(&query.request_id),
                        cursor: value(&query.cursor),
                    },
                )
                .await
        }
        Err(error) => Err(error),
    };
    body.push_str(&page.panel(result, |data| entries(data, &query)));
    page.render(StatusCode::OK, body).await
}

fn entries(data: JournalListResponse, query: &Filters) -> String {
    if data.entries.is_empty() {
        return Panel::Empty {
            appears: "No Matrix journal entries match these filters.",
            creates: "Matrix records operations and refusals as they occur.",
        }
        .render();
    }
    let include_duration = data.entries.iter().any(|row| row.duration_ms.is_some());
    let mut labels = vec![
        "Time",
        "Operation",
        "Source",
        "Asset",
        "Operator",
        "Outcome",
        "Request id",
    ];
    if include_duration {
        labels.push("Took");
    }
    let rows = data.entries.into_iter().map(|row| {
        let actor = match (&row.actor_display, &row.actor) {
            (Some(name), Some(actor)) => format!("{} <code>{}</code>", esc(name), esc(actor)),
            (Some(actor), None) | (None, Some(actor)) => esc(actor),
            (None, None) => "—".into(),
        };
        let mut outcome = esc(&row.outcome);
        if let Some(code) = row.refusal_code {
            let _ = write!(outcome, " <code>{}</code>", esc(&code));
        }
        let request = row.request_id.map_or_else(|| "—".into(), |id| {
            if matches!(row.via.as_deref(), Some("server-console" | "server-console-shared")) {
                if let Ok(uuid) = uuid::Uuid::parse_str(&id) {
                    return format!(r#"<code><a href="/admin/console-actions?request_id={uuid}">{uuid}</a></code>"#);
                }
            }
            format!("<code>{}</code>", esc(&id))
        });
        let mut cells = vec![
            timestamp_text(&row.created_at), esc(&row.kind),
            esc(row.source.as_deref().unwrap_or("—")), esc(row.asset_ref.as_deref().unwrap_or("—")),
            actor, outcome, request,
        ];
        if include_duration {
            cells.push(row.duration_ms.map_or_else(String::new, |ms| format!("{ms} ms")));
        }
        cells
    }).collect::<Vec<_>>();
    let mut body = stacked_table(&labels, &rows, "");
    if let Some(cursor) = data.next_before {
        body.push_str(&query.older(&cursor));
    }
    Panel::Ok(body).render()
}
