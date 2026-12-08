// SPDX-License-Identifier: Apache-2.0
//! Matrix document sources, item diagnostics, and query-document publication.

use super::super::{
    path_segment,
    states::{timestamp, Panel},
};
use super::{
    operate::{self, Action},
    sources::yaml_panel,
    status::{link, pairs, query_url, section, table, Page},
};
use crate::{
    charts::esc,
    matrix_mgmt::{
        dto::{AssetListResponse, DocumentSkipPage, PendingDocumentDenials, QueryDocumentSlices},
        AssetKind,
    },
    state::AppState,
};
use axum::{
    extract::{OriginalUri, Path, Query, State},
    http::HeaderMap,
    response::Response,
};
use serde::Deserialize;
use std::sync::Arc;

const PATH: &str = "/admin/matrix/document-sources";
const ACTIVE: &str = "matrix document sources";

#[derive(Deserialize)]
pub(super) struct ListQuery {
    after: Option<String>,
    query_document: Option<String>,
}

pub(super) async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Query(query): Query<ListQuery>,
) -> Response {
    let page = match Page::open(&state, &headers, &uri, ACTIVE, "Matrix document sources").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let (client, admin, id) = (page.client, &page.admin, &page.request_id);
    let after: Vec<_> = query
        .after
        .as_deref()
        .map(|value| ("after", value))
        .into_iter()
        .collect();
    let (assets, documents, denials, slices) = tokio::join!(
        client.assets(admin, id, AssetKind::DocumentSource, false),
        client.assets(admin, id, AssetKind::QueryDocument, false),
        client.document_denials(admin, id, &after),
        async {
            match query.query_document.as_deref() {
                Some(name) => Some(client.query_document_slices(admin, id, name, &[]).await),
                None => None,
            }
        },
    );
    let slices = slices.map_or_else(String::new, |result| {
        section("Query document slices", page.result(result, slice_table))
    });
    let denial_actions = match &denials {
        Ok(report) if !report.events.is_empty() => {
            operate::controls(
                client,
                admin,
                id,
                &[Action::Acknowledge],
                false,
                |available| {
                    denial_table(report, query.query_document.as_deref(), |id| {
                        available.target(id)
                    })
                },
                |error| {
                    format!(
                        "{}{}",
                        page.failure(error),
                        denial_table(report, query.query_document.as_deref(), |_| String::new())
                    )
                },
            )
            .await
        }
        _ => String::new(),
    };
    let denial_panel = if denial_actions.is_empty() || admin.read_only() {
        page.result(denials, |report| {
            denial_table(&report, query.query_document.as_deref(), |_| String::new())
        })
    } else {
        denial_actions
    };
    let document_catalog = match documents {
        Ok(report) if !report.assets.is_empty() && !admin.read_only() => {
            match client.query_document_run_available(id).await {
                Ok(()) => {
                    operate::controls(
                        client,
                        admin,
                        id,
                        &[Action::QueryDocumentRun],
                        false,
                        |available| catalog(&report, true, Some(&|name| available.target(name))),
                        |error| format!("{}{}", page.failure(error), catalog(&report, true, None)),
                    )
                    .await
                }
                Err(error) => format!("{}{}", page.failure(&error), catalog(&report, true, None)),
            }
        }
        other => page.result(other, |report| catalog(&report, true, None)),
    };
    let body = [
        section("Document sources", page.result(assets, |report| catalog(&report, false, None))),
        section("Query documents", format!("{document_catalog}<p>Queue a slice with <code>mxctl query-documents run &lt;name&gt; --slice &lt;YYYY-MM-DD&gt;</code>.</p>")),
        slices,
        section("Pending document denials", denial_panel),
    ].concat();
    page.render(&body, None)
}

fn catalog(
    report: &AssetListResponse,
    query_document: bool,
    action: Option<&dyn Fn(&str) -> String>,
) -> String {
    let rows = report
        .assets
        .iter()
        .map(|asset| {
            let path = if query_document {
                query_url(PATH, &[("query_document", &asset.name)])
            } else {
                source_path(&asset.name)
            };
            let mut row = vec![
                link(&path, &asset.name),
                esc(&asset.kind),
                asset.version.to_string(),
                super::super::states::timestamp_text(&asset.created_at),
            ];
            if let Some(action) = action {
                row.push(action(&asset.name));
            }
            row
        })
        .collect();
    let (appears, creates) = if query_document {
        (
            "Query documents appear here.",
            "Applying a QueryDocument registers it in Matrix.",
        )
    } else {
        (
            "Document sources appear here.",
            "Applying a DocumentSource registers it in Matrix.",
        )
    };
    let mut columns = vec!["Name", "Kind", "Version", "Applied"];
    if action.is_some() {
        columns.push("Action");
    }
    table(&columns, rows, appears, creates)
}

fn denial_table(
    report: &PendingDocumentDenials,
    selected: Option<&str>,
    action: impl Fn(&str) -> String,
) -> String {
    let next = report.next.as_deref().map_or_else(String::new, |after| {
        let mut query = vec![("after", after)];
        query.extend(selected.map(|name| ("query_document", name)));
        format!("<p>{}</p>", link(&query_url(PATH, &query), "More denials"))
    });
    let rows = report
        .events
        .iter()
        .map(|row| {
            vec![
                esc(&row.id),
                esc(&row.asset_ref),
                esc(&row.item_id),
                esc(&row.reason),
                esc(row.mapped_class.as_deref().unwrap_or("—")),
                esc(row.server_path.as_deref().unwrap_or("—")),
                timestamp(&row.observed_at),
                action(&row.id),
            ]
        })
        .collect();
    format!(
        "{}{next}",
        table(
            &[
                "Denial",
                "Source",
                "Item",
                "Reason",
                "Mapped class",
                "Server path",
                "Observed",
                "Action"
            ],
            rows,
            "Pending denials appear here.",
            "Document sync records them when an item cannot be admitted."
        )
    )
}

fn slice_table(report: QueryDocumentSlices) -> String {
    table(
        &[
            "Slice",
            "State",
            "Published",
            "Job",
            "Server path",
            "Refusal",
        ],
        report
            .slices
            .into_iter()
            .map(|row| {
                let job = row.job_id.as_deref().map_or_else(
                    || "—".into(),
                    |id| link(&format!("{}/{}", super::jobs::PATH, path_segment(id)), id),
                );
                let refusal = row.refusal.as_ref().map_or_else(
                    || "—".into(),
                    |value| {
                        let code = value
                            .get("code")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or("refused");
                        let message = value
                            .get("message")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        format!("<code>{}</code> {}", esc(code), esc(message))
                    },
                );
                vec![
                    esc(&row.slice),
                    esc(&row.state),
                    if row.published {
                        "yes".into()
                    } else {
                        "no".into()
                    },
                    job,
                    esc(row.path.as_deref().unwrap_or("—")),
                    refusal,
                ]
            })
            .collect(),
        "Declared slices appear here.",
        "The applied query document defines its slices.",
    )
}

#[derive(Deserialize)]
pub(super) struct DetailQuery {
    after: Option<String>,
    item: Option<String>,
}

pub(super) async fn detail(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(name): Path<String>,
    Query(query): Query<DetailQuery>,
) -> Response {
    let page = match Page::open(&state, &headers, &uri, ACTIVE, "Matrix document source").await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let (client, admin, id) = (page.client, &page.admin, &page.request_id);
    let asset = match page.detail(
        client
            .asset_yaml(admin, id, AssetKind::DocumentSource, &name)
            .await,
    ) {
        Ok(asset) => asset,
        Err(response) => return response,
    };
    let after: Vec<_> = query
        .after
        .as_deref()
        .map(|value| ("after", value))
        .into_iter()
        .collect();
    let item = query.item.as_deref().filter(|item| !item.is_empty());
    let (skips, status) = tokio::join!(client.document_skips(admin, id, &name, &after), async {
        match item {
            Some(item) => Some(
                client
                    .document_status(admin, id, &name, &[("itemId", item)])
                    .await,
            ),
            None => None,
        }
    },);
    let path = source_path(&name);
    let lookup = format!(
        r#"<form class="action" action="{}" method="get"><label>Vendor item ID <input type="text" name="item" value="{}" required></label><button type="submit">Look up item</button></form>"#,
        esc(&path),
        esc(item.unwrap_or_default())
    );
    let status = status.map_or_else(String::new, |result| {
        page.result(result, |status| {
            Panel::Ok(pairs(&[
                ("Source", esc(&status.asset_ref)),
                ("Item", esc(&status.item_id)),
                ("Server path", esc(&status.server_path)),
            ]))
            .render()
        })
    });
    let controls = operate::controls(
        client,
        admin,
        id,
        &[Action::DocumentSync, Action::ResetPass],
        false,
        |available| available.target(&name),
        |error| page.failure(error),
    )
    .await;
    let body = [
        format!(
            "<p>{}</p><p>Document source <code>{}</code></p>",
            link(PATH, "All Matrix document sources"),
            esc(&name)
        ),
        section("Committed item status", format!("{lookup}{status}")),
        section("Document source actions", controls),
        section(
            "Document skips",
            page.result(skips, |report| skip_table(report, &path, item)),
        ),
        yaml_panel(asset),
    ]
    .concat();
    page.render(&body, None)
}

fn source_path(name: &str) -> String {
    format!("{PATH}/{}", path_segment(name))
}

fn skip_table(report: DocumentSkipPage, path: &str, item: Option<&str>) -> String {
    let next = report.next.as_deref().map_or_else(String::new, |after| {
        let mut query = vec![("after", after)];
        query.extend(item.map(|item| ("item", item)));
        format!("<p>{}</p>", link(&query_url(path, &query), "More skips"))
    });
    format!(
        "{}{next}",
        table(
            &["Item", "Reason", "Observed"],
            report
                .items
                .into_iter()
                .map(|row| vec![
                    esc(&row.item_id),
                    esc(&row.reason),
                    timestamp(&row.observed_at)
                ])
                .collect(),
            "Skipped items appear here.",
            "Document sync records the items it skips."
        )
    )
}
