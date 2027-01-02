// SPDX-License-Identifier: Apache-2.0
//! The named list of groups of search Servers, as the operator writes it:
//!
//! `2027-02: a=https://a1:50053 eu-1, https://a2:50053 eu-2; b=https://b1:50053 eu-1, …`
use std::collections::BTreeSet;
use std::fmt::Write as _;

use munarium_retrieval::groups::Division;
use munarium_store_pg::search_servers::GroupList;
use sha2::{Digest as _, Sha256};

#[derive(Clone, Debug)]
pub(crate) struct List {
    pub(super) division: Division,
    pub(super) groups: Vec<Group>,
}

/// Search Servers that hold the same parts.
#[derive(Clone, Debug)]
pub(super) struct Group {
    pub name: String,
    pub servers: Vec<Server>,
}

#[derive(Clone, Debug)]
pub(super) struct Server {
    pub origin: String,
    pub zone: Option<String>,
}

/// Names go into the names of Pods and into messages.
fn named(name: &str) -> Result<String, String> {
    let ok = |c: char| c.is_ascii_alphanumeric() || "-_.".contains(c);
    match !name.is_empty() && name.chars().all(ok) {
        true => Ok(name.to_owned()),
        false => Err(format!(
            "'{name}' is not a name of letters, digits, '-', '_' and '.'"
        )),
    }
}

impl List {
    pub(super) fn parse(text: &str) -> Result<Self, String> {
        let (name, groups) = text
            .split_once(':')
            .filter(|(name, _)| !name.contains('='))
            .ok_or("the list has no name; write it as 'name: group=origin zone, origin zone'")?;
        let name = named(name.trim())?;
        let mut list: Vec<Group> = Vec::new();
        let (mut names, mut origins) = (BTreeSet::new(), BTreeSet::new());
        let entries = groups.split(';').map(str::trim).filter(|g| !g.is_empty());
        for entry in entries {
            let (group, servers) = entry
                .split_once('=')
                .ok_or_else(|| format!("'{entry}' is not 'group=origin zone, origin zone'"))?;
            let group = named(group.trim())?;
            if !names.insert(group.clone()) {
                return Err(format!("the group {group} is there twice"));
            }
            let mut all = Vec::new();
            for server in servers.split(',').map(str::trim).filter(|s| !s.is_empty()) {
                let mut words = server.split_whitespace();
                let (origin, zone) = (words.next().unwrap_or_default(), words.next());
                if words.next().is_some() {
                    return Err(format!("'{server}' is more than an origin and a zone"));
                }
                if !origins.insert(origin.to_owned()) {
                    return Err(format!("{origin} is there twice"));
                }
                all.push(Server {
                    origin: origin.to_owned(),
                    zone: zone.map(str::to_owned),
                });
            }
            if all.is_empty() {
                return Err(format!("the group {group} has no search Server"));
            }
            list.push(Group {
                name: group,
                servers: all,
            });
        }
        if list.is_empty() {
            return Err("the list has no group".into());
        }
        let names = list.iter().map(|group| group.name.clone()).collect();
        Ok(Self {
            division: Division::new(name.clone(), names, digest(&name, &list)),
            groups: list,
        })
    }

    pub(super) fn servers(&self) -> impl Iterator<Item = &Server> {
        self.groups.iter().flat_map(|group| &group.servers)
    }

    pub(super) fn to_report(&self) -> GroupList {
        let groups = self.groups.iter();
        GroupList {
            name: self.division.name().into(),
            digest: self.division.digest().into(),
            groups: groups.map(|g| (g.name.clone(), g.servers.len())).collect(),
        }
    }

    /// Every part is open on two of the search Servers that this list names, or
    /// on the only one. `ready` is the number of them for each group.
    pub(super) fn complete(&self, ready: &[usize]) -> bool {
        let needed = self.groups.iter().map(|group| group.servers.len().min(2));
        ready.len() == self.groups.len() && needed.zip(ready).all(|(needed, n)| *n >= needed)
    }

    pub(super) fn has(&self, group: &str) -> bool {
        self.groups.iter().any(|g| g.name == group)
    }

    /// Where the loss of one machine or of one zone stops searches.
    pub(super) fn warnings(&self) -> Vec<String> {
        let mut all = Vec::new();
        let names_zones = self.servers().any(|server| server.zone.is_some());
        for Group { name, servers } in &self.groups {
            if let [only] = servers.as_slice() {
                all.push(format!(
                    "search group {name} has only {}, so the loss of it stops every search of \
                     its parts",
                    only.origin
                ));
                continue;
            }
            let zones: BTreeSet<_> = servers.iter().flat_map(|s| &s.zone).collect();
            if names_zones && zones.len() < 2 {
                all.push(format!(
                    "search group {name} names no two zones, so the loss of one zone can stop \
                     every search of its parts"
                ));
            }
        }
        all
    }
}

/// The same for two lists with the same groups, Servers and zones, in any
/// order.
fn digest(name: &str, groups: &[Group]) -> String {
    let mut groups: Vec<_> = groups.iter().collect();
    groups.sort_by_key(|group| &group.name);
    let mut text = format!("{name}\n");
    for group in groups {
        let mut servers: Vec<_> = group
            .servers
            .iter()
            .map(|s| (&s.origin, s.zone.as_deref().unwrap_or_default()))
            .collect();
        servers.sort();
        let _ = writeln!(text, "{}", group.name);
        for (origin, zone) in servers {
            let _ = writeln!(text, " {origin} {zone}");
        }
    }
    hex::encode(Sha256::digest(text))
}
