// SPDX-License-Identifier: Apache-2.0
//! The wait of a Server that starts. A network can refuse a new pod on the
//! search port for some seconds, until it knows the address of the pod, and
//! each search Server separately. So a Server that asks search Servers becomes
//! ready once every search Server of each group has answered it. It does not
//! become unready by this again.
use std::collections::BTreeSet;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use munarium_store_pg::search_servers::{Gate, SearchServer};

use super::{Calls, SearchServers};
use crate::datastore_serving::DatastoreReadiness;

/// A search Server that has not answered after this time does not hold the
/// Server back.
const WAIT: Duration = Duration::from_secs(60);
const AGAIN: Duration = Duration::from_secs(1);

/// A search Server that has not answered, in a group that the Server waits for.
#[derive(Debug)]
pub(super) struct Silent {
    pub(super) group: String,
    pub(super) server: String,
    pub(super) why: String,
}

impl Silent {
    fn unread(why: String) -> Self {
        Self {
            group: "not yet known".into(),
            server: "not yet known".into(),
            why,
        }
    }
}

/// Holds `readiness` until every listed search Server of each group with a live
/// one has answered once.
pub(crate) async fn await_search_servers(
    calls: Calls,
    gate: Gate,
    pool: sqlx::PgPool,
    readiness: Arc<DatastoreReadiness>,
) {
    let gate = Arc::new(gate);
    let live = move || {
        let (gate, pool) = (Arc::clone(&gate), pool.clone());
        async move { gate.live(&pool).await.map_err(|e| e.to_string()) }
    };
    let servers = Arc::new(SearchServers::new(calls));
    first_answers(servers, live, &readiness, WAIT).await;
}

/// `live` reads the search Servers that are live. Answers with those that did
/// not answer within `wait`, each with the cause.
pub(super) async fn first_answers<F>(
    servers: Arc<SearchServers>,
    live: impl Fn() -> F,
    readiness: &DatastoreReadiness,
    wait: Duration,
) -> Vec<Silent>
where
    F: Future<Output = Result<Vec<SearchServer>, String>>,
{
    let started = Instant::now();
    readiness.wait_for_search_servers("");
    let mut silent = vec![Silent::unread(
        "the list of live search Servers was not read".into(),
    )];
    let mut answered = BTreeSet::new();
    let all = async {
        loop {
            match live().await {
                Ok(live) => {
                    let groups = servers.awaited(&live);
                    let members = groups.iter().flat_map(|(_, members)| members);
                    let asked: BTreeSet<usize> = members
                        .filter(|at| !answered.contains(*at))
                        .copied()
                        .collect();
                    let failed = servers.silent(&asked).await;
                    answered.extend(asked.into_iter().filter(|at| !failed.contains_key(at)));
                    silent.clear();
                    for (group, members) in &groups {
                        for at in members {
                            if let Some(why) = failed.get(at) {
                                silent.push(Silent {
                                    group: group.clone(),
                                    server: servers.origin(*at).to_owned(),
                                    why: why.clone(),
                                });
                            }
                        }
                    }
                }
                Err(why) => silent = vec![Silent::unread(why)],
            }
            if silent.is_empty() {
                return;
            }
            let groups: BTreeSet<&str> = silent.iter().map(|one| one.group.as_str()).collect();
            readiness.wait_for_search_servers(&Vec::from_iter(groups).join(", "));
            tokio::time::sleep(AGAIN).await;
        }
    };
    if tokio::time::timeout(wait, all).await.is_ok() {
        silent.clear();
    }
    for one in &silent {
        tracing::warn!(
            group = %one.group,
            server = %one.server,
            error = %one.why,
            "a search Server did not answer in time; this Server is ready without it"
        );
    }
    tracing::info!(
        seconds = started.elapsed().as_secs_f32(),
        "the start wait for the search Servers is over"
    );
    readiness.end_search_wait();
    silent
}
