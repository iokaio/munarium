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
#[cfg(test)]
mod tests;
mod wire;

use std::net::SocketAddr;

use munarium_retrieval::groups::Share;
use munarium_store_pg::search_servers::Gate;

pub(crate) use client::SearchServers;
pub(crate) use holder::listen;

/// A question with the longest query text and filter.
pub(crate) const REQUEST_BYTES: usize =
    munarium_limits::Limit::RequestBytes.max() as usize + 64 * 1024;
/// An answer. Its passages come from documents of at most this size.
const REPLY_BYTES: usize = crate::rest::MAX_SOURCE_BYTES + 64 * 1024;

const ROLE: &str = "MUNARIUM_SERVER_ROLE";
const ZONE: &str = "MUNARIUM_SERVER_ZONE";
const SERVERS: &str = "MUNARIUM_SEARCH_SERVERS";
const GROUPS: &str = "MUNARIUM_SEARCH_GROUPS";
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
    /// One HTTPS origin for each search Server, in the order of the groups.
    servers: Vec<String>,
    /// `None`: every search Server holds every index.
    list: Option<list::List>,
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

/// The group of a search Server and the list that has it.
#[derive(Clone, Debug)]
struct Member {
    group: String,
    list: list::List,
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
        let list = get(GROUPS)
            .map(|text| list::List::parse(&text).map_err(|e| format!("{GROUPS}: {e}")))
            .transpose()?;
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
                let mut servers: Vec<String> = Vec::new();
                if let Some(list) = &list {
                    if get(SERVERS).is_some() {
                        return Err(format!("set {SERVERS} or {GROUPS}, not both"));
                    }
                    let all = list.groups.iter().flat_map(|group| &group.servers);
                    servers.extend(all.map(|server| server.origin.clone()));
                } else {
                    for origin in need(SERVERS, role)?.split(',').map(str::trim) {
                        if origin.is_empty() {
                            continue;
                        }
                        if servers.iter().any(|known| known == origin) {
                            return Err(format!("{SERVERS} names {origin} twice"));
                        }
                        servers.push(origin.to_owned());
                    }
                }
                if servers.is_empty() {
                    return Err(format!("{ROLE}={role} needs {SERVERS}"));
                }
                let figures_bytes = match get(FIGURES) {
                    None => 64 * 1024 * 1024,
                    Some(n) => n
                        .parse()
                        .map_err(|_| format!("{FIGURES} must be a number of bytes, not '{n}'"))?,
                };
                let calls = Calls {
                    servers,
                    list,
                    figures_bytes,
                    files: files(role)?,
                };
                client::check(&calls)?;
                Ok(Self::Serving(calls))
            }
            Some(role @ "search") => {
                let addr = get(ADDR).unwrap_or_else(|| "0.0.0.0:50053".into());
                let client = need(CLIENT, role)?;
                let group = match (list, get(GROUP)) {
                    (None, None) => None,
                    (Some(list), Some(group)) if list.has(&group) => Some(Member { group, list }),
                    (Some(_), Some(group)) => {
                        return Err(format!("{GROUPS} has no group '{group}' ({GROUP})"));
                    }
                    (None, Some(_)) => return Err(format!("{GROUP} needs {GROUPS}")),
                    (Some(_), None) => return Err(format!("{GROUPS} needs {GROUP} for {role}")),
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
        }
    }

    fn list(&self) -> Option<&list::List> {
        match self {
            Self::Combined => None,
            Self::Serving(calls) => calls.list.as_ref(),
            Self::Search(listener) => Some(&listener.group.as_ref()?.list),
        }
    }

    /// The parts of each index that this process holds. `None`: all.
    pub(crate) fn share(&self) -> Option<Share> {
        match self {
            Self::Combined | Self::Serving(_) => None,
            Self::Search(listener) => listener.group.as_ref().map(|member| Share {
                group: member.group.clone(),
                divisions: vec![member.list.division.clone()],
            }),
        }
    }

    /// What in the list of groups needs attention, in plain words.
    pub(crate) fn list_warnings(&self) -> Vec<String> {
        self.list().map(list::List::warnings).unwrap_or_default()
    }

    /// Whether other processes open the indexes of this one.
    pub(crate) fn searches_elsewhere(&self) -> bool {
        matches!(self, Self::Serving(_))
    }
}
