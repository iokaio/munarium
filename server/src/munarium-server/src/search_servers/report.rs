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
    /// The list of groups on the Server that answered, and the one that it
    /// replaces. Empty if every search Server holds every index.
    pub lists: Vec<SearchGroupList>,
    /// The groups of those lists.
    pub groups: Vec<SearchGroup>,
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
    /// Whether it has every index that searches need open. With groups, its
    /// parts of them.
    pub ready: bool,
    /// Its `MUNARIUM_SEARCH_GROUP`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
}

/// A named list that divides the parts of every index over groups.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SearchGroupList {
    pub name: String,
    /// The same on two Servers only if their lists are the same.
    pub digest: String,
    /// The Server that answered found every part open on two of the search
    /// Servers that the list names, or on the only one. Only then does it ask
    /// them in place of others.
    pub complete: bool,
}

/// Search Servers that hold the same parts of every index.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct SearchGroup {
    pub name: String,
    /// How many the newest list names. Zero if the group leaves.
    pub listed: u32,
    /// How many of the search Servers that the list names said so to the
    /// Server that answered.
    pub ready: u32,
    /// The bytes on the fullest of its disks.
    pub bytes: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub largest_part_bytes: Option<i64>,
    /// On the disk with the least room.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_disk_bytes: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct WaitingVersion {
    /// `collection` or `shape`.
    pub scope_kind: String,
    pub scope_id: String,
    pub index_version_id: String,
    /// It becomes active by itself. If false, it is only opened.
    pub activates: bool,
    /// Why the wait has ended without a change.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_because: Option<String>,
    pub seconds: f64,
}

/// `None` if this environment has no search Servers.
pub(crate) async fn read(state: &AppState, tenant: &str) -> Option<SearchServersReport> {
    let pool = state.pg_pool()?;
    let gate = state.server_role().gate(state.deployment_environment_id());
    let listed = (gate.listed > 0).then_some(gate.listed);
    let read = async { Result::Ok((gate.live(pool).await?, store::waiting(pool, tenant).await?)) };
    let (role, ready) = (state.server_role(), state.server_role().ready());
    let complete = |at: usize| {
        let (list, ready) = (role.lists().get(at), ready.get(at));
        list.zip(ready)
            .is_some_and(|(list, ready)| list.complete(ready))
    };
    match read.await {
        Ok((live, waiting)) if live.is_empty() && waiting.is_empty() && listed.is_none() => None,
        Ok((live, waiting)) => Some(SearchServersReport {
            status: "observed".into(),
            warnings: [
                role.list_warnings(),
                list_warnings(&gate.lists, role.replaced(), complete(0), &live),
                warnings(listed, &live),
            ]
            .concat(),
            listed,
            lists: gate
                .lists
                .iter()
                .enumerate()
                .map(|(at, list)| SearchGroupList {
                    name: list.name.clone(),
                    digest: list.digest.clone(),
                    complete: complete(at),
                })
                .collect(),
            groups: groups(&gate.lists, &ready, &live),
            live: live
                .into_iter()
                .map(|s| LiveSearchServer {
                    instance_id: s.node_id,
                    zone: s.zone,
                    ready: s.ready,
                    group: s.group,
                })
                .collect(),
            waiting: waiting
                .into_iter()
                .map(|w| WaitingVersion {
                    scope_kind: w.scope_kind,
                    scope_id: w.scope_id,
                    index_version_id: w.index_version_id,
                    activates: w.activate,
                    ended_because: w.ended_because,
                    seconds: w.seconds,
                })
                .collect(),
        }),
        Err(e) => {
            tracing::warn!(error = %e, "the search Servers were not read");
            Some(SearchServersReport {
                status: "unavailable".into(),
                listed,
                lists: Vec::new(),
                groups: Vec::new(),
                live: Vec::new(),
                waiting: Vec::new(),
                warnings: vec!["the search Servers could not be read".into()],
            })
        }
    }
}

pub(super) fn groups(
    lists: &[store::GroupList],
    ready: &[Vec<usize>],
    live: &[store::SearchServer],
) -> Vec<SearchGroup> {
    let mut all: Vec<SearchGroup> = Vec::new();
    for (at, list) in lists.iter().enumerate() {
        for (place, (name, servers)) in list.groups.iter().enumerate() {
            if all.iter().any(|group| group.name == *name) {
                continue;
            }
            let members = || live.iter().filter(|s| s.group.as_ref() == Some(name));
            let count = |n: usize| u32::try_from(n).unwrap_or(u32::MAX);
            all.push(SearchGroup {
                name: name.clone(),
                listed: if at == 0 { count(*servers) } else { 0 },
                ready: count(
                    ready
                        .get(at)
                        .and_then(|r| r.get(place))
                        .copied()
                        .unwrap_or(0),
                ),
                bytes: members().map(|s| s.bytes).max().unwrap_or(0),
                largest_part_bytes: members().filter_map(|s| s.largest).max(),
                free_disk_bytes: members().filter_map(|s| s.free).min(),
            });
        }
    }
    all
}

/// Where the lists of this Server and those of the search Servers differ.
pub(super) fn list_warnings(
    lists: &[store::GroupList],
    replaced: Option<(&str, &str)>,
    complete: bool,
    live: &[store::SearchServer],
) -> Vec<String> {
    let names = |servers: &mut dyn Iterator<Item = &store::SearchServer>| {
        let names: Vec<&str> = servers.map(|s| s.node_id.as_str()).collect();
        (!names.is_empty()).then(|| names.join(", "))
    };
    let mut all = Vec::new();
    for list in lists {
        let named = format!("{}:", list.name);
        let other = |id: &String| id.starts_with(&named) && *id != list.id();
        let others = &mut live.iter().filter(|s| s.lists.iter().any(other));
        all.extend(names(others).map(|others| {
            format!(
                "another list with the name {} is on {others}. They refuse searches with the \
                 list of this Server. Correct it, or give one of them a new name",
                list.name
            )
        }));
    }
    if let Some(first) = lists.first() {
        for (group, _) in &first.groups {
            let mut zones = live
                .iter()
                .filter(|s| s.group.as_ref() == Some(group))
                .filter_map(|s| s.zone.as_ref());
            if let (Some(zone), Some(second)) = (zones.next(), zones.next()) {
                if zone == second && zones.all(|other| other == zone) {
                    all.push(format!(
                        "the search Servers of group {group} are in {zone}, so the loss of it \
                         stops every search of its parts"
                    ));
                }
            }
        }
        let known = |id: &String| lists.iter().any(|list| *id == list.id());
        let whole = replaced.is_some() && lists.len() == 1;
        let strangers = &mut live
            .iter()
            .filter(|s| !(s.lists.iter().any(known) || whole && s.group.is_none()));
        all.extend(
            names(strangers)
                .map(|strangers| format!("no list of groups of this Server is on {strangers}")),
        );
        if let Some((before, setting)) = replaced {
            all.push(match complete {
                true if whole => format!(
                    "the groups of {} have every part open. When all serving Servers say so, \
                     remove {setting} from them and then stop {before}",
                    first.name
                ),
                true => format!(
                    "the groups of {} have every part open. When all serving Servers say so, \
                     remove {setting}, first from them and then from the search Servers",
                    first.name
                ),
                false => format!(
                    "the groups of {} do not have every part open twice yet, so searches still \
                     go to {before}",
                    first.name
                ),
            });
        }
    }
    all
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
                esc(s.group.as_deref().unwrap_or("all indexes")),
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
                match (&w.ended_because, w.activates) {
                    (Some(why), _) => format!("cannot become active: {}", esc(why)),
                    (None, true) => "becomes active by itself".into(),
                    (None, false) => "is only opened".into(),
                },
                format!("{:.0} s", w.seconds),
            ]
        })
        .collect();
    out.push_str(&format!(
        r#"<div class="card">{}</div>"#,
        crate::dashboard::states::stacked_table(
            &["search Server", "group", "zone", "state"],
            &live,
            "No search Server has reported lately."
        )
    ));
    if !report.groups.is_empty() {
        let bytes =
            |n: Option<i64>| n.map_or("not known".into(), crate::dashboard::storage::human_bytes);
        let row = |g: &SearchGroup| {
            vec![
                esc(&g.name),
                format!("{} of {}", g.ready, g.listed),
                bytes(Some(g.bytes)),
                bytes(g.largest_part_bytes),
                bytes(g.free_disk_bytes),
            ]
        };
        let groups: Vec<_> = report.groups.iter().map(row).collect();
        out.push_str(&format!(
            r#"<div class="card">{}</div>"#,
            crate::dashboard::states::stacked_table(
                &["group", "ready", "on disk", "largest part", "free disk"],
                &groups,
                ""
            )
        ));
    }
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
