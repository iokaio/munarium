// SPDX-License-Identifier: Apache-2.0
//! Servers that answer requests, and Servers that hold the search indexes.
//!
//! One Server does both unless `MUNARIUM_SERVER_ROLE` says otherwise. The
//! Server that answers a request decides every right, names the exact
//! artifacts and checks the result again before it leaves. The search Server
//! decides nothing. It answers each Server with a certificate of its authority,
//! for the artifacts that it verified on its own disk.
//!
//! Every search Server holds every index, or a list divides the artifacts over
//! groups of search Servers.
mod client;
mod holder;
mod list;
pub(crate) mod report;
mod startup;
#[cfg(test)]
mod tests;
mod wire;

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Mutex, PoisonError, Weak};

use munarium_retrieval::groups::Share;
use munarium_store_pg::search_servers::Gate;

pub(crate) use client::SearchServers;
pub(crate) use holder::listen;
pub(crate) use startup::await_search_servers;

/// A question with the longest query text and filter.
pub(crate) const REQUEST_BYTES: usize =
    munarium_limits::Limit::RequestBytes.max() as usize + 64 * 1024;
/// An answer. Its passages come from documents of at most this size.
const REPLY_BYTES: usize = crate::rest::MAX_SOURCE_BYTES + 64 * 1024;

const ROLE: &str = "MUNARIUM_SERVER_ROLE";
const ZONE: &str = "MUNARIUM_SERVER_ZONE";
const SERVERS: &str = "MUNARIUM_SEARCH_SERVERS";
const GROUPS: &str = "MUNARIUM_SEARCH_GROUPS";
const BEFORE: &str = "MUNARIUM_SEARCH_GROUPS_BEFORE";
const GROUP: &str = "MUNARIUM_SEARCH_GROUP";
const FIGURES: &str = "MUNARIUM_SEARCH_FIGURES_BYTES";
const ADDR: &str = "MUNARIUM_SEARCH_ADDR";
const CLIENT: &str = "MUNARIUM_SEARCH_CLIENT_NAME";
const FILES: [&str; 3] = [
    "MUNARIUM_SEARCH_CA_FILE",
    "MUNARIUM_SEARCH_CERT_FILE",
    "MUNARIUM_SEARCH_KEY_FILE",
];

/// The failure domain of this process, as the operator names it.
pub(crate) fn zone() -> Option<String> {
    std::env::var(ZONE)
        .ok()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// What this process does.
#[derive(Clone, Debug, Default)]
pub(crate) enum Role {
    /// Requests and indexes.
    #[default]
    Combined,
    /// Requests. Others hold the indexes.
    Serving(Calls),
    /// Indexes for the Servers that answer requests.
    Search(Listener),
}

#[derive(Clone, Debug)]
pub(crate) struct Calls {
    /// One HTTPS origin for each search Server.
    servers: Vec<String>,
    /// The list of groups, and after it the one that it replaces.
    lists: Vec<list::List>,
    /// Those of `servers` that hold every index. With a list, it replaces them.
    whole: Vec<String>,
    /// The groups of the first list have all parts open. Until then those that
    /// it replaces answer.
    complete: Arc<AtomicBool>,
    /// As [`SearchServers::ready`] said last. Empty before.
    ready: Arc<Mutex<Vec<Vec<usize>>>>,
    /// The memory for word figures of indexes that are in several groups.
    figures_bytes: usize,
    files: Files,
}

#[derive(Clone, Debug)]
pub(crate) struct Listener {
    addr: SocketAddr,
    /// The name in the certificate of a Server that may ask.
    client: tokio_rustls::rustls::pki_types::ServerName<'static>,
    files: Files,
    group: Option<Member>,
}

/// The group of a search Server, and the lists as in [`Calls`]. One of them can
/// lack the group.
#[derive(Clone, Debug)]
struct Member {
    group: String,
    lists: Vec<list::List>,
}

/// Read again for each new connection, so that a replaced certificate needs no
/// restart.
#[derive(Clone, Debug)]
struct Files {
    ca: String,
    cert: String,
    key: String,
}

impl Role {
    pub(crate) fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let get = |key: &str| {
            get(key)
                .map(|v| v.trim().to_owned())
                .filter(|v| !v.is_empty())
        };
        let need =
            |key: &str, role: &str| get(key).ok_or_else(|| format!("{ROLE}={role} needs {key}"));
        let files = |role: &str| {
            let [ca, cert, key] = FILES;
            Ok::<_, String>(Files {
                ca: need(ca, role)?,
                cert: need(cert, role)?,
                key: need(key, role)?,
            })
        };
        let mut lists = Vec::new();
        for key in [GROUPS, BEFORE] {
            if let Some(text) = get(key) {
                lists.push(list::List::parse(&text).map_err(|e| format!("{key}: {e}"))?);
            }
        }
        if get(BEFORE).is_some() {
            let [now, before] = lists.as_slice() else {
                return Err(format!("{BEFORE} needs {GROUPS}"));
            };
            let name = now.division.name();
            if name == before.division.name() {
                return Err(format!(
                    "{GROUPS} and {BEFORE} both have the name {name}; give a changed list a new one"
                ));
            }
        }
        match get(ROLE).as_deref() {
            None | Some("combined") => {
                for (key, role) in [(SERVERS, "serving"), (GROUPS, "serving or search")] {
                    if get(key).is_some() {
                        return Err(format!("{key} needs {ROLE}={role}"));
                    }
                }
                Ok(Self::Combined)
            }
            Some(role @ "serving") => {
                let mut whole: Vec<String> = Vec::new();
                let named = get(SERVERS).unwrap_or_default();
                for origin in named.split(',').map(str::trim).filter(|o| !o.is_empty()) {
                    if whole.iter().any(|known| known == origin) {
                        return Err(format!("{SERVERS} names {origin} twice"));
                    }
                    whole.push(origin.to_owned());
                }
                let mut servers = whole.clone();
                for server in lists.iter().flat_map(list::List::servers) {
                    if whole.contains(&server.origin) {
                        return Err(format!(
                            "{} is in {SERVERS} and in a group. It can hold every index or the \
                             parts of a group, not both",
                            server.origin
                        ));
                    }
                    if !servers.contains(&server.origin) {
                        servers.push(server.origin.clone());
                    }
                }
                if servers.is_empty() {
                    return Err(format!("{ROLE}={role} needs {SERVERS} or {GROUPS}"));
                }
                if lists.len() > 1 && !whole.is_empty() {
                    return Err(format!("set {SERVERS} or {BEFORE}, not both"));
                }
                let figures_bytes = match get(FIGURES) {
                    None => 64 * 1024 * 1024,
                    Some(n) => n
                        .parse()
                        .map_err(|_| format!("{FIGURES} must be a number of bytes, not '{n}'"))?,
                };
                let calls = Calls {
                    servers,
                    complete: Arc::default(),
                    ready: Arc::default(),
                    lists,
                    whole,
                    figures_bytes,
                    files: files(role)?,
                };
                client::check(&calls)?;
                Ok(Self::Serving(calls))
            }
            Some(role @ "search") => {
                let addr = get(ADDR).unwrap_or_else(|| "0.0.0.0:50053".into());
                let client = need(CLIENT, role)?;
                let group = match get(GROUP) {
                    None if lists.is_empty() => None,
                    None => return Err(format!("{GROUPS} needs {GROUP} for {role}")),
                    Some(_) if lists.is_empty() => return Err(format!("{GROUP} needs {GROUPS}")),
                    Some(group) if lists.iter().any(|list| list.has(&group)) => {
                        Some(Member { group, lists })
                    }
                    Some(group) => {
                        return Err(format!("{GROUPS} has no group '{group}' ({GROUP})"))
                    }
                };
                let listener = Listener {
                    addr: addr
                        .parse()
                        .map_err(|e| format!("{ADDR} '{addr}' does not parse: {e}"))?,
                    client: client
                        .clone()
                        .try_into()
                        .map_err(|_| format!("{CLIENT} '{client}' is not a DNS name or address"))?,
                    files: files(role)?,
                    group,
                };
                holder::check(&listener)?;
                Ok(Self::Search(listener))
            }
            Some(other) => Err(format!(
                "{ROLE} must be combined, serving or search, not '{other}'"
            )),
        }
    }

    pub(crate) fn as_str(&self) -> &'static str {
        match self {
            Self::Combined => "combined",
            Self::Serving(_) => "serving",
            Self::Search(_) => "search",
        }
    }

    /// What a new index version needs before it becomes active.
    pub(crate) fn gate(&self, environment: String) -> Gate {
        let listed = match self {
            Self::Serving(calls) => calls.servers.len(),
            Self::Combined | Self::Search(_) => 0,
        };
        Gate {
            environment,
            stale_after: crate::storage_api::STALE_AFTER_SECS as f64,
            listed: u32::try_from(listed).unwrap_or(u32::MAX),
            whole: matches!(self, Self::Serving(calls) if !calls.whole.is_empty()),
            lists: self.lists().iter().map(list::List::to_report).collect(),
        }
    }

    /// The list of groups, and after it the one that it replaces.
    fn lists(&self) -> &[list::List] {
        match self {
            Self::Combined => &[],
            Self::Serving(calls) => &calls.lists,
            Self::Search(listener) => match &listener.group {
                Some(member) => &member.lists,
                None => &[],
            },
        }
    }

    /// The group of this search Server, and the lists that have it.
    pub(crate) fn membership(&self) -> Option<(&str, Vec<String>)> {
        let Self::Search(listener) = self else {
            return None;
        };
        let member = listener.group.as_ref()?;
        let lists = member.lists.iter().filter(|list| list.has(&member.group));
        Some((&member.group, lists.map(|l| l.to_report().id()).collect()))
    }

    /// The parts of each index that this process holds. `None`: all.
    pub(crate) fn share(&self) -> Option<Share> {
        match self {
            Self::Combined | Self::Serving(_) => None,
            Self::Search(listener) => listener.group.as_ref().map(|member| Share {
                group: member.group.clone(),
                divisions: member.lists.iter().map(|l| l.division.clone()).collect(),
            }),
        }
    }

    /// What in the list of groups needs attention, in plain words.
    pub(crate) fn list_warnings(&self) -> Vec<String> {
        let first = self.lists().first();
        first.map(list::List::warnings).unwrap_or_default()
    }

    /// What the list of groups replaces, and the setting that names it.
    fn replaced(&self) -> Option<(&str, &'static str)> {
        match (self, self.lists()) {
            (_, [_, before, ..]) => Some((before.division.name(), BEFORE)),
            (Self::Serving(calls), [_]) if !calls.whole.is_empty() => {
                Some(("the search Servers that hold every index", SERVERS))
            }
            _ => None,
        }
    }

    /// What a Server that asks search Servers needs to reach them.
    pub(crate) fn calls(&self) -> Option<&Calls> {
        match self {
            Self::Serving(calls) => Some(calls),
            Self::Combined | Self::Search(_) => None,
        }
    }

    /// Whether this Server asks groups of search Servers.
    pub(crate) fn asks_groups(&self) -> bool {
        matches!(self, Self::Serving(calls) if !calls.lists.is_empty())
    }

    /// For each list and each of its groups, how many of the named search
    /// Servers this Server found ready. Empty before it has asked them.
    fn ready(&self) -> Vec<Vec<usize>> {
        match self {
            Self::Serving(calls) => {
                let ready = calls.ready.lock();
                ready.unwrap_or_else(PoisonError::into_inner).clone()
            }
            Self::Combined | Self::Search(_) => Vec::new(),
        }
    }

    /// Whether other processes open the indexes of this one.
    pub(crate) fn searches_elsewhere(&self) -> bool {
        matches!(self, Self::Serving(_))
    }
}

/// Asks the named search Servers again and again whether they are ready, and
/// answers with the new list of groups as soon as every part of it is open on
/// two of them. That does not change back: if a group has no answer later,
/// those before are asked.
///
/// Each serving Server asks for itself. So a name, a certificate or a network
/// rule that is missing for a new search Server holds the change up too.
pub(crate) async fn watch_groups(state: Weak<crate::state::AppState>) {
    let every = crate::datastore_serving::refresh_interval();
    let mut servers = None;
    loop {
        let Some(state) = state.upgrade() else { return };
        let Role::Serving(calls) = state.server_role() else {
            return;
        };
        // Connections of its own: no search waits for one of these questions.
        let servers = servers.get_or_insert_with(|| Arc::new(SearchServers::new(calls.clone())));
        let ready = servers.ready().await;
        if let (Some(new), Some(first)) = (calls.lists.first(), ready.first()) {
            if new.complete(first) && !calls.complete.swap(true, Relaxed) {
                tracing::info!(
                    list = new.division.name(),
                    "the groups of search Servers are ready and answer now"
                );
            }
        }
        *calls.ready.lock().unwrap_or_else(PoisonError::into_inner) = ready;
        drop(state);
        tokio::time::sleep(every).await;
    }
}
