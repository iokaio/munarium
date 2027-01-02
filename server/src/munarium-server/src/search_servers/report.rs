// SPDX-License-Identifier: Apache-2.0
//! The search Servers in the scale report and on the Health page.
use munarium_core::Result;
use munarium_store_pg::search_servers as store;
use serde::Serialize;
use utoipa::ToSchema;

use crate::state::AppState;

/// The search Servers of this environment.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SearchServersReport {
    /// `observed`, or `unavailable` when they could not be read.
    pub status: String,
    /// How many `MUNARIUM_SEARCH_SERVERS` names on the Server that answered.
    /// Omitted if that Server holds the indexes itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listed: Option<u32>,
    /// Those that have reported lately.
    pub live: Vec<LiveSearchServer>,
    /// Index versions of this tenant that the search Servers open now.
    pub waiting: Vec<WaitingVersion>,
    /// What needs attention, in plain words.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct LiveSearchServer {
    /// Its `MUNARIUM_INSTANCE_ID`, else its host name.
    pub instance_id: String,
    /// Its `MUNARIUM_SERVER_ZONE`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    /// Whether it has every index that searches need open.
    pub ready: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct WaitingVersion {
    /// `collection` or `shape`.
    pub scope_kind: String,
    pub scope_id: String,
    pub index_version_id: String,
    /// It becomes active by itself. If false, it is only opened.
    pub activates: bool,
    pub seconds: f64,
}

/// `None` if this environment has no search Servers.
pub(crate) async fn read(state: &AppState, tenant: &str) -> Option<SearchServersReport> {
    let pool = state.pg_pool()?;
    let gate = state.server_role().gate(state.deployment_environment_id());
    let listed = (gate.listed > 0).then_some(gate.listed);
    let read = async { Result::Ok((gate.live(pool).await?, store::waiting(pool, tenant).await?)) };
    match read.await {
        Ok((live, waiting)) if live.is_empty() && waiting.is_empty() && listed.is_none() => None,
        Ok((live, waiting)) => Some(SearchServersReport {
            status: "observed".into(),
            warnings: [state.server_role().list_warnings(), warnings(listed, &live)].concat(),
            listed,
            live: live
                .into_iter()
                .map(|s| LiveSearchServer {
                    instance_id: s.node_id,
                    zone: s.zone,
                    ready: s.ready,
                })
                .collect(),
            waiting: waiting
                .into_iter()
                .map(|w| WaitingVersion {
                    scope_kind: w.scope_kind,
                    scope_id: w.scope_id,
                    index_version_id: w.index_version_id,
                    activates: w.activate,
                    seconds: w.seconds,
                })
                .collect(),
        }),
        Err(e) => {
            tracing::warn!(error = %e, "the search Servers were not read");
            Some(SearchServersReport {
                status: "unavailable".into(),
                listed,
                live: Vec::new(),
                waiting: Vec::new(),
                warnings: vec!["the search Servers could not be read".into()],
            })
        }
    }
}

pub(super) fn warnings(listed: Option<u32>, live: &[store::SearchServer]) -> Vec<String> {
    let mut all = Vec::new();
    if let Some(listed) = listed.filter(|n| (live.len() as u64) < u64::from(*n)) {
        all.push(format!(
            "{} of {listed} search Servers report. A new index version can become active without the others",
            live.len()
        ));
    }
    let late: Vec<&str> = live
        .iter()
        .filter(|s| !s.ready)
        .map(|s| s.node_id.as_str())
        .collect();
    if !late.is_empty() {
        all.push(format!("not ready for searches: {}", late.join(", ")));
    }
    if let [first, rest @ ..] = live {
        if let Some(zone) = first.zone.as_ref().filter(|_| !rest.is_empty()) {
            if rest.iter().all(|s| s.zone.as_ref() == Some(zone)) {
                all.push(format!(
                    "all search Servers are in {zone}, so the loss of it stops every search"
                ));
            }
        }
    }
    all
}

pub(crate) fn health_section(report: &SearchServersReport) -> String {
    use crate::charts::esc;
    let mut out = String::from("<h2>search Servers</h2>");
    for warning in &report.warnings {
        out.push_str(&format!(
            r#"<div class="notice" role="alert">warning: {}.</div>"#,
            esc(warning)
        ));
    }
    let live: Vec<Vec<String>> = report
        .live
        .iter()
        .map(|s| {
            vec![
                esc(&s.instance_id),
                esc(s.zone.as_deref().unwrap_or("not set")),
                if s.ready {
                    "ready"
                } else {
                    "opens its indexes"
                }
                .to_owned(),
            ]
        })
        .collect();
    let waiting: Vec<Vec<String>> = report
        .waiting
        .iter()
        .map(|w| {
            vec![
                esc(&w.index_version_id),
                format!("{} {}", esc(&w.scope_kind), esc(&w.scope_id)),
                if w.activates {
                    "becomes active by itself"
                } else {
                    "is only opened"
                }
                .to_owned(),
                format!("{:.0} s", w.seconds),
            ]
        })
        .collect();
    out.push_str(&format!(
        r#"<div class="card">{}</div>"#,
        crate::dashboard::states::stacked_table(
            &["search Server", "zone", "state"],
            &live,
            "No search Server has reported lately."
        )
    ));
    if !waiting.is_empty() {
        out.push_str(&format!(
            r#"<div class="card">{}</div>"#,
            crate::dashboard::states::stacked_table(
                &["waiting version", "of", "then", "since"],
                &waiting,
                ""
            )
        ));
    }
    out
}
