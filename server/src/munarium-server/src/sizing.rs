// SPDX-License-Identifier: Apache-2.0
//! Database connections, request slots and index builds of this process, worked
//! out at startup from the processors, the memory and what the database permits.
//! A value the deployer set is never changed, only compared.

use crate::config::{Config, StoreKind};
use munarium_limits::Limit;
use serde::Serialize;
use utoipa::ToSchema;

/// Connections per process that Server used in every earlier release.
const USUAL: u32 = Limit::DatabaseConnections.default_value() as u32;
/// Two requests at once need two connections, see `check_db_max_conns`.
const FEWEST: u32 = Limit::DatabaseConnections.definition().minimum as u32;
/// A query keeps a processor of the database busy for only part of its time.
const CONNECTIONS_PER_PROCESSOR: u32 = 4;
/// Most requests wait for the database, a provider or their client.
const REQUESTS_PER_PROCESSOR: usize = 128;
/// Audit memory that an ordinary request can hold until its record is written.
const AUDIT_BYTES_PER_REQUEST: u64 = 68 * 1024;
/// REST and gRPC, each with its own slots.
pub(crate) const PLANES: u64 = 2;

/// Connections that one part of a process can open.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct ConnectionUse {
    /// `heartbeat`, `run_leases`, `table_work`, `compute_claims`, `compute_lookups`,
    /// `compute_seals` or `audit_export`.
    pub part: &'static str,
    pub connections: u32,
}

/// Configured ceilings for the separate, lazily opened standby pool.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct StandbyPlan {
    /// Connections per Server.
    pub pool_connections: u32,
    /// All planned Servers together.
    pub planned_connections: u64,
    /// All Servers including overlap during a rolling update.
    pub update_connections: u64,
}

/// Connections of the whole installation against what the database permits.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct ConnectionPlan {
    /// Connections that PostgreSQL permits this role in this database. Null
    /// behind a transaction pooler, which shares them out, or if the value
    /// could not be read.
    pub permitted_connections: Option<u32>,
    /// Whether Server reaches the database through a transaction pooler.
    pub through_pooler: bool,
    /// Request connections after reserving the Code Mode seal clients.
    pub pool_connections: u32,
    /// `environment`, `processors`, `database` or `default`.
    pub pool_source: &'static str,
    /// Connections this process can open beside that pool.
    pub other_connections: Vec<ConnectionUse>,
    /// `MUNARIUM_REPLICA_COUNT`: the most Servers the deployer permits.
    pub planned_servers: u32,
    /// What that many Servers can open together.
    pub planned_connections: u32,
    /// The same during a rolling update, when old and new Servers overlap.
    pub update_connections: u32,
    /// Whether `update_connections` is permitted. Null if that is unknown.
    pub fits: Option<bool>,
    /// Separate from the primary totals and their fit check.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standby: Option<StandbyPlan>,
}

/// How this process was sized at startup.
#[derive(Debug, Clone, PartialEq, Serialize, ToSchema)]
pub struct Sizing {
    /// Processors this process may use.
    pub processors: u32,
    /// Requests at once on each of REST and gRPC, `requests.plane`.
    pub requests_per_plane: u64,
    /// `environment`, `processors`, `audit_memory` or `default`.
    pub requests_source: &'static str,
    /// Null on the memory store.
    pub database: Option<ConnectionPlan>,
}

#[derive(Clone)]
struct Inputs {
    processors: u32,
    servers: u32,
    /// The deployer named the number of Servers.
    servers_set: bool,
    /// The deployer set the pool.
    pool: Option<u32>,
    others: Vec<ConnectionUse>,
    permitted: Option<u32>,
    through_pooler: bool,
}

/// Servers during a rolling update: a quarter more, as Kubernetes does.
fn during_update(servers: u32) -> u32 {
    servers.saturating_add(servers.div_ceil(4).max(1))
}

pub(crate) fn standby_limit(primary: u32) -> u32 {
    std::env::var(crate::settings::REPLICA_MAX_CONNS.name)
        .map_or(primary, |v| v.parse().unwrap_or(0))
}

/// Split the configured budget only for Servers participating in the queue.
#[cfg(feature = "code-mode")]
pub(crate) fn queue_pools(total: u32) -> Result<(u32, u32), String> {
    let seals = total.div_ceil(8).max(2);
    let requests = total.saturating_sub(seals);
    if requests < FEWEST {
        return Err(format!("MUNARIUM_DB_MAX_CONNS={total} is too small for Code Mode. Check the database limit if sized automatically. Allow at least {FEWEST} request connections and {seals} seal connections."));
    }
    Ok((requests, seals))
}

impl ConnectionPlan {
    fn new(inputs: Inputs) -> Self {
        let others: u32 = inputs.others.iter().map(|other| other.connections).sum();
        let updating = during_update(inputs.servers);
        let each = |pool: u32| pool.saturating_add(others);
        let (pool, source) = match (inputs.pool, inputs.permitted) {
            (Some(set), _) => (set, "environment"),
            (None, permitted) => {
                // Without a number of Servers others may share the database
                // unseen, so Server stays with the usual pool.
                let wanted = if inputs.servers_set {
                    USUAL.max(inputs.processors.saturating_mul(CONNECTIONS_PER_PROCESSOR))
                } else {
                    USUAL
                };
                // A fifth stays free for tools, migrations and other programs.
                let share = permitted.map_or(u32::MAX, |permitted| {
                    (permitted / 5 * 4 / updating).saturating_sub(others)
                });
                let usual_fits = permitted.is_none_or(|permitted| {
                    inputs.servers.saturating_mul(each(USUAL)) <= permitted
                });
                if wanted <= share {
                    (
                        wanted,
                        if wanted > USUAL {
                            "processors"
                        } else {
                            "default"
                        },
                    )
                } else if share >= USUAL {
                    (share, "database")
                } else if usual_fits {
                    (USUAL, "default")
                } else {
                    let all = permitted.map_or(USUAL, |permitted| permitted / updating);
                    (all.saturating_sub(others).clamp(FEWEST, USUAL), "database")
                }
            }
        };
        let update_connections = updating.saturating_mul(each(pool));
        Self {
            permitted_connections: inputs.permitted,
            through_pooler: inputs.through_pooler,
            pool_connections: pool,
            pool_source: source,
            standby: None,
            other_connections: inputs.others,
            planned_servers: inputs.servers,
            planned_connections: inputs.servers.saturating_mul(each(pool)),
            update_connections,
            fits: inputs
                .permitted
                .map(|permitted| update_connections <= permitted),
        }
    }

    fn plan_standby(&mut self, pool: u32, url: &str, receiver: &str) {
        if munarium_store_pg::position::ReplicaReads::valid_settings(url, receiver, pool) {
            let total = |servers: u32| u64::from(servers) * u64::from(pool);
            self.standby = Some(StandbyPlan {
                pool_connections: pool,
                planned_connections: total(self.planned_servers),
                update_connections: total(during_update(self.planned_servers)),
            });
        }
    }

    /// Pooler clients and PostgreSQL sessions have different ceilings. The
    /// startup log and the scaling page must not imply that either fits.
    pub(crate) fn connection_summary(&self) -> String {
        let kind = if self.through_pooler {
            "pooler clients"
        } else {
            "primary connections"
        };
        let mut text = format!(
            "{} Servers can open {} {kind}, {} during an update. ",
            self.planned_servers, self.planned_connections, self.update_connections
        );
        if self.through_pooler {
            text.push_str(
                "Fit unknown. Compare clients with PgBouncer max_client_conn and SHOW POOLS. \
                 Check backend pools, and the direct sessions of startup and of table_work, against \
                 PostgreSQL max_connections, reservations, role and database limits.",
            );
        } else if let Some(limit) = self.permitted_connections {
            let fit = if self.fits == Some(true) {
                "fits"
            } else {
                "does not fit"
            };
            text.push_str(&format!(
                "The update {fit} within the primary limit of {limit}."
            ));
        } else {
            text.push_str("Fit unknown. Check PostgreSQL max_connections, reservations, role and database limits.");
        }
        if let Some(standby) = &self.standby {
            text.push_str(&format!(
                " Standby clients separately: {} per Server, {} planned, {} during an update. \
                 Fit unknown. Check the standby and read role limits and any reader pooler.",
                standby.pool_connections, standby.planned_connections, standby.update_connections
            ));
        }
        text
    }

    /// The sentence for the log and the console, when the plan does not fit.
    pub(crate) fn warning(&self) -> Option<String> {
        let permitted = self
            .permitted_connections
            .filter(|_| self.fits == Some(false))?;
        let next = if self.planned_connections > permitted {
            format!(
                ". Server {} refuses to start with such a configuration",
                munarium_limits::REFUSED_FROM
            )
        } else {
            String::new()
        };
        Some(format!(
            "{} Servers can open {} database connections, and {} during a rolling update, but the \
             database permits {permitted}. Raise max_connections or the limit of the role, lower \
             MUNARIUM_DB_MAX_CONNS or MUNARIUM_REPLICA_COUNT, or put a transaction pooler in \
             front{next}",
            self.planned_servers, self.planned_connections, self.update_connections
        ))
    }
}

/// Connections that a process can open beside its request pool. `queue` says
/// that it takes part in the Code Mode queue.
fn beside_the_pool(table_work: u32, queue: bool, export: u32) -> Vec<ConnectionUse> {
    let mut all = vec![
        ("table_work", table_work),
        ("heartbeat", munarium_store_pg::upkeep::CONNECTIONS),
        ("run_leases", crate::runbooks_api::runs::CONNECTIONS),
    ];
    #[cfg(feature = "code-mode")]
    if queue {
        all.push(("compute_claims", crate::mcp_compute::CLAIM_CONNECTIONS));
        all.push(("compute_lookups", crate::mcp_compute::LOOKUP_CONNECTIONS));
    }
    #[cfg(not(feature = "code-mode"))]
    let _ = queue;
    all.push(("audit_export", export));
    all.into_iter()
        .filter(|&(_, connections)| connections > 0)
        .map(|(part, connections)| ConnectionUse { part, connections })
        .collect()
}

/// What one direct index build may use on this machine.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Builder {
    pub processors: u32,
    /// The part of the request memory that all builds may hold together.
    pub memory: u64,
}

impl Builder {
    pub(crate) fn new(memory: &crate::body_budget::Budget) -> Self {
        Self {
            processors: processors(),
            memory: memory.build_limit(),
        }
    }

    /// Bytes for preparation and where the number comes from. Two builds fit
    /// side by side, except where that leaves one less than it usually has.
    pub(crate) fn memory(self) -> (usize, &'static str) {
        let usual = Limit::BuildMemory.default_value();
        let bytes = (self.memory / 2)
            .max(usual.min(self.memory))
            .clamp(1, Limit::BuildMemory.max());
        let source = if bytes == usual {
            "default"
        } else {
            "request_memory"
        };
        (bytes as usize, source)
    }

    /// Sources prepared at once. Each keeps the memory that a source usually
    /// has, because that also decides how large a document may be. The usual
    /// number stays if the deployer set the memory.
    pub(crate) fn sources(self, memory_set: bool) -> (usize, &'static str) {
        let usual = Limit::BuildSources.default_value() as usize;
        if memory_set {
            return (usual, "default");
        }
        let each = Limit::BuildMemory.default_value() as usize / usual;
        let by_memory = (self.memory().0 / each).max(1);
        let by_processors = (self.processors as usize).max(usual);
        let most = Limit::BuildSources.max() as usize;
        let sources = by_memory.min(by_processors).min(most);
        let source = if sources == usual {
            "default"
        } else if by_memory <= by_processors {
            "request_memory"
        } else {
            "processors"
        };
        (sources, source)
    }
}

fn processors() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| u32::try_from(n.get()).unwrap_or(u32::MAX))
}

fn requests(processors: u32, audit_memory: u64) -> (usize, &'static str) {
    let usual = Limit::PlaneRequests.default_value() as usize;
    let by_processors = REQUESTS_PER_PROCESSOR.saturating_mul(processors as usize);
    let by_memory = usize::try_from(audit_memory / AUDIT_BYTES_PER_REQUEST / PLANES);
    let by_memory = by_memory.unwrap_or(usize::MAX);
    if by_processors.min(by_memory) <= usual {
        (usual, "default")
    } else if by_processors <= by_memory {
        (by_processors, "processors")
    } else {
        (by_memory, "audit_memory")
    }
}

impl Sizing {
    /// Work out what the deployer left open and write it into `config`.
    /// `export_connections` are those of the audit export.
    pub(crate) async fn resolve(
        config: &mut Config,
        export_connections: u32,
    ) -> Result<Self, String> {
        let set = |setting: crate::settings::Spec| {
            std::env::var(setting.name).is_ok_and(|value| !value.trim().is_empty())
        };
        let processors = processors();
        let requests_source = if set(crate::settings::MAX_CONCURRENCY) {
            "environment"
        } else {
            let memory = crate::body_budget::Budget::from_env()?;
            let audit = crate::memory_plan::audit_pool(memory.limit)?;
            let (requests, source) = requests(processors, audit.limit);
            config.max_concurrency = requests;
            source
        };
        let database = match config.store {
            StoreKind::Memory => None,
            StoreKind::Postgres => {
                let direct = crate::settings::direct_database_url();
                let through_pooler = direct.as_deref().is_some_and(|direct| {
                    config
                        .database_url
                        .as_deref()
                        .is_none_or(|url| crate::settings::through_pooler(url, direct))
                });
                // Connections of a Server's own for work on tables, at most at once:
                // one for the claims and their indexes and one for the session turns.
                // With the owner's address also the daily sweep, and the audit
                // archive beside it.
                let table_work = 2 + direct.as_ref().map_or(0, |_| {
                    1 + u32::from(set(crate::settings::INTERACTION_ARCHIVE))
                });
                // Without a pooler, requests come with the role of their own address.
                let asked = if through_pooler {
                    direct
                } else {
                    config.database_url.clone()
                };
                let permitted = match asked {
                    Some(url) => permitted(&url).await?,
                    None => None,
                };
                if through_pooler {
                    tracing::info!(direct_primary_permits = permitted,
                        "direct PostgreSQL session limit for the startup role, separate from pooler clients");
                }
                #[cfg(feature = "code-mode")]
                let queue = set(crate::settings::COMPUTE_URL)
                    && std::env::var(crate::settings::MCP.name)
                        .is_ok_and(|s| s.trim() == "enabled");
                #[cfg(not(feature = "code-mode"))]
                let queue = false;
                let others = beside_the_pool(table_work, queue, export_connections);
                let mut plan = ConnectionPlan::new(Inputs {
                    processors,
                    servers: config.replica_count,
                    servers_set: set(crate::settings::REPLICA_COUNT),
                    pool: set(crate::settings::DB_MAX_CONNS).then_some(config.db_max_conns),
                    others,
                    permitted: permitted.filter(|_| !through_pooler),
                    through_pooler,
                });
                config.db_max_conns = plan.pool_connections;
                if let Ok(url) = std::env::var(crate::settings::REPLICA_URL.name) {
                    plan.plan_standby(
                        standby_limit(plan.pool_connections),
                        &url,
                        &crate::settings::REPLICA_RECEIVER.text(),
                    );
                }
                // A seal uses part of the existing budget. Keep the total
                // and the default standby limit independent of this split.
                #[cfg(feature = "code-mode")]
                if queue {
                    let (requests, seals) = queue_pools(config.db_max_conns)?;
                    plan.pool_connections = requests;
                    plan.other_connections.push(ConnectionUse {
                        part: "compute_seals",
                        connections: seals,
                    });
                }
                Some(plan)
            }
        };
        let sizing = Self {
            processors,
            requests_per_plane: config.max_concurrency as u64,
            requests_source,
            database,
        };
        tracing::info!(
            processors,
            requests_per_plane = sizing.requests_per_plane,
            requests_source,
            database_connections = sizing.database.as_ref().map(|d| d.pool_connections),
            database_source = sizing.database.as_ref().map(|d| d.pool_source),
            database_permits = sizing
                .database
                .as_ref()
                .and_then(|d| d.permitted_connections),
            "sized for this machine and database"
        );
        if let Some(plan) = &sizing.database {
            tracing::info!("{}", plan.connection_summary());
        }
        if let Some(standby) = sizing.database.as_ref().and_then(|d| d.standby.as_ref()) {
            tracing::info!(
                standby_pool_connections = standby.pool_connections,
                standby_planned_connections = standby.planned_connections,
                standby_update_connections = standby.update_connections,
                "standby connection budget, check separately against the standby or pooler limit"
            );
        }
        if let Some(warning) = sizing.database.as_ref().and_then(ConnectionPlan::warning) {
            tracing::warn!("{warning}");
        }
        Ok(sizing)
    }
}

/// What the database permits, if it can be read. An address that does not
/// answer is reported when the store opens, as before.
async fn permitted(url: &str) -> Result<Option<u32>, String> {
    let read = munarium_store_pg::capacity::permitted_connections(url);
    match tokio::time::timeout(std::time::Duration::from_secs(10), read).await {
        Ok(Ok(permitted)) if permitted < FEWEST => Err(format!(
            "the database permits this role {permitted} connections, but one Server needs at \
             least {FEWEST}. Raise max_connections, or the connection limit of the role or the \
             database"
        )),
        Ok(Ok(permitted)) => Ok(Some(permitted)),
        _ => {
            tracing::warn!(
                "the number of connections that the database permits could not be read, so the \
                 default pool is not compared with it"
            );
            Ok(None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plan(change: impl FnOnce(&mut Inputs)) -> ConnectionPlan {
        let mut inputs = Inputs {
            processors: 8,
            servers: 1,
            servers_set: false,
            pool: None,
            others: ["heartbeat", "run_leases"]
                .map(|part| ConnectionUse {
                    part,
                    connections: 1,
                })
                .into(),
            permitted: Some(97),
            through_pooler: false,
        };
        change(&mut inputs);
        ConnectionPlan::new(inputs)
    }

    fn pool(plan: &ConnectionPlan) -> (u32, &'static str, Option<bool>) {
        (plan.pool_connections, plan.pool_source, plan.fits)
    }

    #[test]
    fn the_pool_follows_the_machine_and_what_the_database_permits() {
        let fleet = |servers, permitted| {
            plan(move |i| {
                (i.servers, i.servers_set, i.permitted) = (servers, true, Some(permitted));
            })
        };
        // An installation that names nothing keeps the pool of 1.6.
        assert_eq!(pool(&plan(|_| ())), (10, "default", Some(true)));
        assert_eq!(pool(&fleet(1, 97)), (32, "processors", Some(true)));
        assert_eq!(pool(&fleet(3, 97)), (17, "database", Some(true)));
        // Ten each still fit, but not during an update: kept, with a warning.
        assert_eq!(pool(&fleet(8, 97)), (10, "default", Some(false)));
        assert_eq!(pool(&fleet(50, 497)), (5, "database", Some(true)));
        // 1.6 starts under a role limit of 5 with three Servers, so this does.
        let tight = fleet(3, 5);
        assert_eq!(pool(&tight), (2, "database", Some(false)));
        assert!(tight.warning().unwrap().contains("Server 1.8 refuses"));
        // Behind a pooler, or if the value is unknown, nothing is compared.
        let pooled = plan(|i| (i.servers, i.servers_set, i.permitted) = (50, true, None));
        assert_eq!(pool(&pooled), (32, "processors", None));
        assert_eq!(pooled.warning(), None);
    }

    #[test]
    fn a_pool_that_was_set_is_compared_but_never_changed() {
        let set = plan(|i| (i.servers, i.pool) = (4, Some(40)));
        assert_eq!(pool(&set), (40, "environment", Some(false)));
        assert_eq!(
            (set.planned_connections, set.update_connections),
            (168, 210)
        );
        let warning = set.warning().unwrap();
        for part in ["168", "210", "permits 97", "MUNARIUM_DB_MAX_CONNS", "1.8"] {
            assert!(warning.contains(part), "{part}: {warning}");
        }
    }

    #[test]
    fn standby_connections_are_budgeted_separately() {
        let mut db = plan(|i| (i.servers, i.pool) = (4, Some(10)));
        assert_eq!(db.standby, None);
        let url = "postgres://localhost/example";
        let receiver = "replica_ops.receiver";
        for (address, function) in [("postgres://[", receiver), (url, "invalid"), (url, "")] {
            db.plan_standby(20, address, function);
            assert_eq!(db.standby, None);
        }
        db.plan_standby(20, url, receiver);
        assert_eq!(
            db.standby,
            Some(StandbyPlan {
                pool_connections: 20,
                planned_connections: 80,
                update_connections: 100,
            })
        );
        assert_eq!(
            (db.planned_connections, db.update_connections, db.fits),
            (48, 60, Some(true))
        );
        let mut pooled = plan(|i| {
            i.through_pooler = true;
            i.permitted = None;
            i.servers = 4;
            i.pool = Some(10);
        });
        pooled.plan_standby(20, url, receiver);
        assert_eq!(pooled.standby, db.standby);
        assert_eq!(
            (
                pooled.planned_connections,
                pooled.update_connections,
                pooled.fits
            ),
            (48, 60, None)
        );
        let summary = pooled.connection_summary();
        for part in [
            "48 pooler clients",
            "60 during",
            "max_client_conn",
            "80 planned",
            "100 during",
            "Fit unknown",
        ] {
            assert!(summary.contains(part), "{summary}");
        }
    }

    #[test]
    fn request_slots_follow_processors_within_the_audit_memory() {
        const GIB: u64 = 1 << 30;
        assert_eq!(requests(2, GIB), (512, "default"));
        assert_eq!(requests(16, GIB), (2048, "processors"));
        assert_eq!(requests(16, GIB / 8), (963, "audit_memory"));
        assert_eq!(requests(64, 16 << 20), (512, "default"));
    }

    /// Every pool, every use of the pool options, every `.connect()` and every
    /// connection taken out of a pool is counted above or named here with its
    /// reason. Add a new one to [`Sizing::resolve`] before it is added here.
    ///
    /// Counted: `beside` opens the other pools. In the store, `lib` opens the
    /// pool of the requests with the options that `position` gives it.
    ///
    /// Counted as `table_work`: the pools of `table_work`, for the daily sweep
    /// and the audit archive, and the connections of two background tasks. One
    /// task looks at the claims (`claim_values`, then `claim_parts`, then
    /// `gate_reads`), the other at the session turns (`session_ranges`, then
    /// `session_removal`); each has one connection at a time. `open_own` in the
    /// store's `session_ranges` is the helper for such a connection.
    ///
    /// Open only while a Server starts, and closed before it serves, so not
    /// counted: the two other uses in the store's `lib`, which migrate under the
    /// owner's address, beside an owner or through a pooler, and the removal of
    /// an old check by `session_ranges`. `capacity` is this module's read.
    ///
    /// Not database connections: syntax does not tell what `.connect()` is
    /// called on; in `mcp_compute/links` and `mcp_compute/worker` it opens a
    /// gRPC channel.
    ///
    /// Commands of their own process, which no serving process runs:
    /// `document_adoption`, `migrate`, `original_move`, `operator`, `audit-bodies`
    /// in `interactions/bodies/settings`, the store's `object_check`, and
    /// `connect_current` in the store's `lib`, which commands alone call.
    ///
    /// The two detached connections are closed at once.
    #[test]
    fn no_other_code_opens_database_connections() {
        let found = connections::found(&[
            "munarium-server",
            "munarium-store-pg",
            "munarium-retrieval-pg",
        ]);
        assert_eq!(
            found,
            [
                "munarium-server/audit_export.rs session::beside",
                "munarium-server/document_adoption.rs session::pool_options",
                "munarium-server/evidence_reads.rs detach",
                "munarium-server/interactions/bodies/settings.rs PgPool::connect",
                "munarium-server/mcp_compute/links.rs .connect()",
                "munarium-server/mcp_compute/registry.rs session::beside",
                "munarium-server/mcp_compute/worker.rs .connect()",
                "munarium-server/migrate.rs session::pool_options",
                "munarium-server/original_move.rs session::pool_options",
                "munarium-server/replica_fleet/operator.rs PgPoolOptions::new",
                "munarium-server/runbooks_api/runs.rs session::beside",
                "munarium-server/table_work.rs session::pool_options",
                "munarium-store-pg/capacity.rs PgConnection::connect_with",
                "munarium-store-pg/claim_parts.rs open_own",
                "munarium-store-pg/claim_values.rs .connect()",
                "munarium-store-pg/gate_reads.rs .connect()",
                "munarium-store-pg/lib.rs session::pool_options",
                "munarium-store-pg/lib.rs session::pool_options",
                "munarium-store-pg/lib.rs session::pool_options",
                "munarium-store-pg/lib.rs session::pool_options",
                "munarium-store-pg/object_check.rs PgPoolOptions::new",
                // The lazy read pool counts against the standby alone.
                "munarium-store-pg/position.rs PgPoolOptions::new",
                "munarium-store-pg/position.rs session::pool_options",
                "munarium-store-pg/session.rs PgPoolOptions::new",
                "munarium-store-pg/session.rs PgPoolOptions::new",
                "munarium-store-pg/session_ranges.rs .connect()",
                "munarium-store-pg/session_ranges.rs open_own",
                "munarium-store-pg/session_removal.rs open_own",
                "munarium-store-pg/sources/original.rs detach",
                "munarium-store-pg/upkeep.rs PgPoolOptions::new",
            ]
        );
    }

    #[cfg(feature = "code-mode")]
    #[test]
    fn a_queue_adds_its_claim_and_lookup_connections_to_the_sum() {
        let sum = |queue| {
            plan(|i| {
                (i.servers, i.pool, i.others) = (3, Some(10), beside_the_pool(2, queue, 0));
            })
            .planned_connections
        };
        // Seals are a share of the ten; claims and lookups come on top.
        assert_eq!((sum(false), sum(true)), (3 * 14, 3 * 17));
    }

    #[cfg(feature = "code-mode")]
    #[test]
    fn queue_leaves_two_requests_and_rounds_seals_up() {
        assert!(queue_pools(3)
            .unwrap_err()
            .contains("MUNARIUM_DB_MAX_CONNS=3"));
        assert_eq!(queue_pools(4), Ok((2, 2)));
        assert_eq!(queue_pools(10), Ok((8, 2)));
        assert_eq!(queue_pools(17), Ok((14, 3)));
    }

    /// The places in production code that open or keep a connection.
    mod connections {
        use crate::test_support::rust_sources::{is_cfg_test, production_files};
        use syn::visit::{self, Visit};

        #[derive(Default)]
        struct Places(Vec<String>);

        impl<'ast> Visit<'ast> for Places {
            fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
                if !is_cfg_test(&item.attrs) {
                    visit::visit_item_mod(self, item);
                }
            }

            fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
                if !is_cfg_test(&item.attrs) {
                    visit::visit_item_fn(self, item);
                }
            }

            fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
                if !is_cfg_test(&item.attrs) {
                    visit::visit_impl_item_fn(self, item);
                }
            }

            fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
                if call.method == "detach" {
                    self.0.push("detach".into());
                }
                if call.method == "connect" && call.args.is_empty() {
                    self.0.push(".connect()".into());
                }
                visit::visit_expr_method_call(self, call);
            }

            fn visit_path(&mut self, path: &'ast syn::Path) {
                let names: Vec<_> = path.segments.iter().map(|s| s.ident.to_string()).collect();
                if names.last().is_some_and(|name| name == "open_own") {
                    self.0.push("open_own".into());
                }
                if let [.., owner, name] = names.as_slice() {
                    let opens = match owner.as_str() {
                        "PgPoolOptions" => name == "new",
                        "PgPool" | "PgConnection" | "PgListener" => name.starts_with("connect"),
                        "session" => name == "beside" || name == "pool_options",
                        _ => false,
                    };
                    if opens {
                        self.0.push(format!("{owner}::{name}"));
                    }
                }
                visit::visit_path(self, path);
            }
        }

        pub(super) fn found(crates: &[&str]) -> Vec<String> {
            let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
            let mut all = Vec::new();
            for name in crates {
                let root = source.join(name).join("src");
                for file in production_files(&root.join("lib.rs")) {
                    let mut places = Places::default();
                    let text = std::fs::read_to_string(&file).unwrap();
                    places.visit_file(&syn::parse_file(&text).unwrap());
                    let path = file.strip_prefix(&root).unwrap().to_string_lossy();
                    let path = path.replace(std::path::MAIN_SEPARATOR, "/");
                    all.extend(places.0.iter().map(|p| format!("{name}/{path} {p}")));
                }
            }
            all.sort();
            all
        }
    }
}
