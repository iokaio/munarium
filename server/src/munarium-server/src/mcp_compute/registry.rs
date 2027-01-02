// SPDX-License-Identifier: Apache-2.0
//! Boot identity and queue recovery. Do not retain AppState or a checked-out
//! pool connection between ticks. Other owners renew independently.
use super::queue_settings::QueueSettings;
use munarium_store_pg::compute::queue::{mark_dead, recover, Claim, Owner, Reservation, Ticket};
use munarium_store_pg::compute::registry as store;
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

pub(super) const POLICY_ERROR: &str = "Code Mode queue limits differ for";
pub(crate) type ActiveOwner = tokio::sync::watch::Receiver<Option<Arc<Registry>>>;

type WorkerSamples =
    std::collections::HashMap<Uuid, (munarium_compute_wire::v2::Capacity, Instant)>;

const POOL_RETURN_TIMEOUT: Duration = Duration::from_millis(250);
// A lookup that the Server gave up keeps its place in the pool until PostgreSQL
// answers, so that the pool bounds the sessions that wait there. This limit
// frees the place of a connection whose primary is gone, which would otherwise
// stay until TCP gives up.
const LOOKUP_REPLY_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) struct LinkedWorker {
    pub(super) nonce: Uuid,
    pub(super) digest: String,
    pub(super) large: bool,
}

pub(crate) struct Registry {
    pub(super) expected: std::sync::Mutex<Option<(usize, Instant)>>,
    pub(super) gauges: super::queue_metrics::Gauges,
    pub(super) samples: std::sync::Mutex<WorkerSamples>,
    pub(super) demand: tokio::sync::watch::Sender<()>,
    pub(super) owner: Owner,
    pub(super) pool: PgPool,
    // Authorization can block on a lock. Keep it off the client for
    // claim lookups and owner renewal, and both off the request pool.
    claims: PgPool,
    // A reservation waits when commits do, as with a synchronous standby that
    // is lost. PostgreSQL goes on with one that the Server gave up, so lookups
    // hold these connections and never those of requests.
    lookups: PgPool,
    pub(super) seals: PgPool,
    pub(super) environment: String,
    pub(super) name: String,
    current: tokio::sync::watch::Sender<Option<store::CurrentPolicy>>,
    pub(super) linked: tokio::sync::Notify,
    pub(super) sessions: std::sync::Mutex<std::collections::HashMap<Uuid, LinkedWorker>>,
    pub(super) waiters: std::sync::Mutex<std::collections::HashMap<String, super::links::Waiter>>,
}

// An interrupted query can keep SQLx waiting for its reply before reuse.
// Discard that connection even if cancellation drops the entire caller.
pub(super) struct QueueClient {
    pub(super) db: sqlx::pool::PoolConnection<sqlx::Postgres>,
    pub(super) finished: bool,
    // How long an unfinished client keeps its place while PostgreSQL has not
    // answered. None closes it at once.
    reply_wait: Option<Duration>,
}

impl QueueClient {
    pub(super) async fn acquire(pool: &PgPool) -> sqlx::Result<Self> {
        Ok(Self {
            db: pool.acquire().await?,
            finished: false,
            reply_wait: None,
        })
    }

    async fn lookup(pool: &PgPool) -> sqlx::Result<Self> {
        let mut client = Self::acquire(pool).await?;
        client.reply_wait = Some(LOOKUP_REPLY_TIMEOUT);
        Ok(client)
    }
}

impl Drop for QueueClient {
    fn drop(&mut self) {
        let wait = match (self.finished, self.reply_wait) {
            (true, _) => POOL_RETURN_TIMEOUT,
            (false, Some(wait)) => wait,
            (false, None) => {
                self.db.close_on_drop();
                return;
            }
        };

        // SQLx owns the client and pool slot inside the return future, which
        // first reads the reply that is still due. A timeout drops both if that
        // reply never comes.
        let returning = self.db.return_to_pool();
        tokio::spawn(async move {
            if tokio::time::timeout(wait, returning).await.is_err() {
                tracing::warn!("Code Mode PostgreSQL client return timed out");
            }
        });
    }
}

// PostgreSQL may still hold a cancelled seal's run lock. Give recovery
// the expired claim if it cannot be returned promptly.
pub(super) async fn give_back(pool: &PgPool, claim: &Claim) -> sqlx::Result<bool> {
    let attempt = async {
        let mut client = QueueClient::acquire(pool).await?;
        let result = claim.give_back(&mut *client.db, true).await;
        client.finished = true;
        result
    };
    match tokio::time::timeout(Duration::from_millis(250), attempt).await {
        Ok(result) => result,
        Err(_) => {
            tracing::warn!("Code Mode claim return timed out, leaving it for recovery");
            Ok(false)
        }
    }
}

impl Registry {
    /// Registering the queue enables the transport. Installation,
    /// tool-set and tenant authorization still guard each invocation.
    pub(super) async fn register(
        pool: &PgPool,
        environment: String,
        policy: &QueueSettings,
    ) -> sqlx::Result<Arc<Self>> {
        let beside = |limit| munarium_store_pg::session::beside(pool, limit).min_connections(0);
        let options = pool.connect_options();
        let claims = beside(super::CLAIM_CONNECTIONS)
            .connect_with((*options).clone())
            .await?;
        let lookups = beside(super::LOOKUP_CONNECTIONS).connect_lazy_with((*options).clone());
        let seals = beside(policy.seals).connect_lazy_with((*options).clone());
        Self::join(pool, claims, lookups, seals, environment, policy).await
    }

    // Retired owners can still have transfers in flight. Reuse their
    // existing pools for the new identity as well.
    async fn join(
        pool: &PgPool,
        claims: PgPool,
        lookups: PgPool,
        seals: PgPool,
        environment: String,
        policy: &QueueSettings,
    ) -> sqlx::Result<Arc<Self>> {
        let mut tx = pool.begin().await?;
        let (queue, registered) = store::register_policy(
            &mut tx,
            &environment,
            store::Policy {
                name: &policy.name,
                revision: policy.revision,
                waiting: policy.waiting,
                tenant: policy.tenant,
                token: policy.token,
                wait_ms: policy.wait_ms,
                configured: policy.inputs,
                per_server: policy.per_server,
            },
        )
        .await?;
        let [length, tenant, token] = policy.inputs;
        let (revision, epoch, wait, length_db, tenant_db, token_db, allowance) = registered;
        let differences: Vec<_> = [
            (wait != policy.wait_ms, "MUNARIUM_COMPUTE_WAIT_MS"),
            (length_db != Some(length), "MUNARIUM_COMPUTE_QUEUE_LENGTH"),
            (tenant_db != Some(tenant), "MUNARIUM_COMPUTE_QUEUE_TENANT"),
            (token_db != Some(token), "MUNARIUM_COMPUTE_TOKEN_RUNS"),
            (
                allowance != Some(policy.per_server),
                "MUNARIUM_MCP_MAX_CONCURRENCY",
            ),
        ]
        .into_iter()
        .filter_map(|(different, name)| different.then_some(name))
        .collect();
        if policy.revision == revision && !differences.is_empty() {
            return Err(sqlx::Error::Protocol(format!(
                "{POLICY_ERROR} {}. Raise MUNARIUM_COMPUTE_POLICY_REVISION to change them. See server/docs/ops/code-mode.md#changing-queue-policy",
                differences.join(", ")
            )));
        }
        store::enable_gate(&mut tx, queue, epoch).await?;
        let owner = Owner {
            queue,
            epoch,
            boot: Uuid::new_v4(),
        };
        let current = store::register_owner(&mut tx, owner).await?;
        tx.commit().await?;
        if policy.revision < revision {
            tracing::warn!(
                configured_revision = policy.revision,
                database_revision = revision,
                "Following the newer Code Mode queue policy in PostgreSQL"
            );
        }
        policy.current.send_replace(Some(current));
        Ok(Arc::new(Self {
            owner,
            pool: pool.clone(),
            claims,
            lookups,
            seals,
            environment,
            name: policy.name.clone(),
            current: policy.current.clone(),
            linked: Default::default(),
            sessions: Default::default(),
            expected: Default::default(),
            gauges: Default::default(),
            samples: Default::default(),
            demand: tokio::sync::watch::channel(()).0,
            waiters: Default::default(),
        }))
    }

    /// The reservation for one offer. None after `expires`, also while it
    /// still waits for a connection, and the worker then asks again.
    pub(super) async fn reserve(
        &self,
        ticket: &Ticket<'_>,
        expires: Instant,
        max_unsealed: i64,
    ) -> Option<Reservation> {
        let lookup = async {
            let mut client = QueueClient::lookup(&self.lookups).await?;
            let result = self
                .owner
                .reserve(&mut *client.db, ticket, max_unsealed)
                .await;
            client.finished = true;
            result
        };
        tokio::time::timeout_at(expires, lookup).await.ok()?.ok()
    }

    /// Whether this worker may now drain for a large job.
    pub(super) async fn drain(&self, worker: Uuid, connected: &[Uuid]) -> bool {
        let lookup = async {
            let mut client = QueueClient::lookup(&self.lookups).await?;
            let result = self.owner.drain(&mut *client.db, worker, connected).await;
            client.finished = true;
            result
        };
        matches!(
            tokio::time::timeout(Duration::from_millis(450), lookup).await,
            Ok(Ok(true))
        )
    }

    // SQLx checks an idle connection before handing it out and replaces a
    // broken one. Never retry a missed ticket on the general pool.
    pub(super) async fn claim(&self, ticket: &Ticket<'_>, expires: Instant) -> Option<Claim> {
        let lookup = async {
            let mut client = QueueClient::acquire(&self.claims).await?;
            let result = self.owner.claim(&mut *client.db, ticket).await;
            client.finished = true;
            result
        };
        match tokio::time::timeout_at(expires, lookup).await {
            Ok(Ok(claim)) => return claim,
            Ok(Err(_)) => tracing::warn!("Code Mode claim lookup failed in PostgreSQL"),
            Err(_) => tracing::warn!("Code Mode claim lookup timed out"),
        }
        None
    }

    async fn heartbeat(&self) -> sqlx::Result<bool> {
        loop {
            let mut client = QueueClient::acquire(&self.claims).await?;
            let result = self.owner.try_heartbeat(&mut client.db).await;
            client.finished = true;
            drop(client);
            match result {
                Err(sqlx::Error::Database(e)) if e.code().as_deref() == Some("55P03") => {
                    // A seal can hold the owner row briefly. Let lookups
                    // use this connection between renewal attempts.
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                other => return other,
            }
        }
    }

    // Only the first link needs to wake an idle supervisor. While links
    // exist, each tick takes one snapshot and makes one round trip.
    async fn renew_workers(&self) {
        loop {
            let workers: Vec<_> = match self.sessions.lock() {
                Ok(links) => links.iter().map(|(&id, link)| (id, link.large)).collect(),
                Err(_) => return,
            };
            if workers.is_empty() {
                self.linked.notified().await;
                continue;
            }
            let next = Instant::now() + Duration::from_secs(1);
            let batch = store::renew_workers(&self.pool, self.owner, &workers);
            if !matches!(
                tokio::time::timeout(Duration::from_secs(2), batch).await,
                Ok(Ok(()))
            ) {
                tracing::warn!("Code Mode worker renewal unavailable");
            }
            tokio::time::sleep_until(next).await;
        }
    }

    async fn sweep(&self, stable: bool) -> sqlx::Result<()> {
        let q = self.owner.queue;
        if stable {
            let candidates = store::expired_peers(&self.pool, self.owner).await?;
            for id in candidates {
                mark_dead(&self.pool, q, id).await?;
            }
        }
        recover(&self.pool, q, 64).await?;
        let current = store::resize(&self.pool, q).await?;
        self.current.send_replace(Some(current));
        Ok(())
    }
}

type Primary = (String, chrono::DateTime<chrono::Utc>);

#[derive(Default)]
struct Observer {
    window: Option<(Primary, Instant, Instant)>,
}

impl Observer {
    fn stable(&mut self, primary: Primary, now: Instant) -> bool {
        let since = match self.window.take() {
            Some((id, since, last))
                if id == primary && now.duration_since(last) < Duration::from_secs(2) =>
            {
                since
            }
            _ => now,
        };
        self.window = Some((primary, since, now));
        now.duration_since(since) >= Duration::from_secs(3)
    }
}

impl Registry {
    /// A boot owns its streams, waiters and recovery loop. Never carry a
    /// ticket across a change of identity, even if the endpoint is unchanged.
    pub(super) async fn supervise(
        mut self: Arc<Self>,
        connection: super::Connection,
        current: tokio::sync::watch::Sender<Option<Arc<Self>>>,
    ) {
        loop {
            tokio::select! {
                _ = self.clone().renew() => {}
                _ = self.renew_workers() => return,
                _ = super::queue_metrics::refresh(self.clone()) => return,
                _ = self.clone().recover() => return,
                _ = super::links::discover(self.clone(),connection.clone()) => return,
            }
            current.send_replace(None);
            if let Ok(mut waiters) = self.waiters.lock() {
                waiters.clear();
            }
            self.current.send_replace(None);
            let mut delay = Duration::from_millis(250);
            loop {
                tokio::time::sleep(delay).await;
                let join = Self::join(
                    &self.pool,
                    self.claims.clone(),
                    self.lookups.clone(),
                    self.seals.clone(),
                    self.environment.clone(),
                    &connection.queue,
                );
                match tokio::time::timeout(Duration::from_secs(2), join).await {
                    Ok(Ok(next)) => {
                        self = next;
                        current.send_replace(Some(self.clone()));
                        break;
                    }
                    Ok(Err(sqlx::Error::Protocol(msg))) if msg.starts_with(POLICY_ERROR) => {
                        tracing::warn!("{msg}")
                    }
                    Ok(Err(_)) => tracing::warn!("Code Mode registration failed in PostgreSQL"),
                    Err(_) => tracing::warn!("Code Mode registration timed out"),
                }
                delay = (delay * 2).min(Duration::from_secs(10));
            }
        }
    }

    /// Renewal is separate so slow recovery never causes its own death.
    pub(super) async fn renew(self: Arc<Self>) {
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            // Bound network waits as well as avoiding owner row lock waits.
            match tokio::time::timeout(Duration::from_secs(1), self.heartbeat()).await {
                Ok(Ok(true)) => {}
                Ok(Ok(false)) => {
                    tracing::warn!("Code Mode owner retired, reconnecting under a new identity");
                    return;
                }
                Ok(Err(_)) | Err(_) => tracing::warn!("Code Mode owner renewal unavailable"),
            }
        }
    }

    pub(super) async fn recover(self: Arc<Self>) {
        let mut observer = Observer::default();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let sample = store::primary(&self.pool, self.owner).await;
            if let Ok(primary) = sample {
                let stable = observer.stable(primary, Instant::now());
                if self.sweep(stable).await.is_ok() {
                    continue;
                }
            }
            observer = Observer::default();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "requires PostgreSQL")]
    async fn finished_client_releases_pool_slot_when_return_stalls() -> sqlx::Result<()> {
        use std::sync::atomic::{AtomicBool, Ordering};

        let (_guard, url) = crate::quota_tests::isolated_database()
            .await
            .expect("isolated PostgreSQL");
        let first_return = AtomicBool::new(true);
        let return_started = Arc::new(tokio::sync::Notify::new());
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_release({
                let return_started = return_started.clone();
                move |_, _| {
                    let stalls = first_return.swap(false, Ordering::Relaxed);
                    let return_started = return_started.clone();
                    Box::pin(async move {
                        if stalls {
                            return_started.notify_one();
                            // Hold the return at SQLx's release hook, before
                            // it can put the client back on the idle list.
                            std::future::pending::<()>().await;
                        }
                        Ok(true)
                    })
                }
            })
            .connect_lazy(&url)?;

        let mut client = QueueClient::acquire(&pool).await?;
        let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *client.db)
            .await?;
        client.finished = true;
        drop(client);

        let deadline = Instant::now() + Duration::from_secs(2);
        tokio::time::timeout_at(deadline, return_started.notified())
            .await
            .expect("the finished client began returning to its pool");
        let mut replacement = tokio::time::timeout_at(deadline, QueueClient::acquire(&pool))
            .await
            .expect("the unfinished return released the only pool slot")?;
        let replacement_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *replacement.db)
            .await?;
        assert_ne!(pid, replacement_pid);
        replacement.finished = true;
        drop(replacement);

        let mut reused = tokio::time::timeout(Duration::from_secs(2), QueueClient::acquire(&pool))
            .await
            .expect("the healthy return released the pool slot")?;
        let reused_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *reused.db)
            .await?;
        assert_eq!(replacement_pid, reused_pid);
        reused.finished = true;
        drop(reused);
        pool.close().await;
        Ok(())
    }

    async fn claim_with_busy_pool(pool: &PgPool, replace: bool) -> sqlx::Result<()> {
        use munarium_store_pg::compute::queue::{Admission, Enqueue};

        let mut policy = QueueSettings::read(&|_| None).unwrap();
        policy.resolve(1, 16).unwrap();
        let id = Uuid::new_v4().to_string();
        let reg = Registry::register(pool, id.clone(), &policy).await?;
        assert_eq!(reg.claims.options().get_max_connections(), 1);
        let owner = reg.owner;
        let worker = Uuid::new_v4();
        let ticket = Ticket {
            worker,
            number: 1,
            connected: &[owner.boot],
            fits: &["standard".to_owned()],
        };
        let mut tx = pool.begin().await?;
        sqlx::query("INSERT INTO mcp_invocations
            (invocation_id,tenant_id,uid,token_jti,request_id,tool,protocol_version,form,instance_id)
            VALUES ($1,'claim-test','reader','token','req','compute_evidence','v2','compute_run','test')")
            .bind(&id).execute(&mut *tx).await?;
        owner
            .prepare(
                &mut tx,
                Admission {
                    invocation: &id,
                    evidence: "e",
                    artifact_hash: "a",
                    program_sha256: "p",
                    program_bytes: 10,
                    remaining_ms: 30000,
                },
            )
            .await?;
        tx.commit().await?;
        assert_eq!(
            owner
                .enqueue(pool, &id, "standard", 64, true, 30000)
                .await?,
            Enqueue::Waiting
        );
        store::renew_workers(pool, owner, &[(worker, false)]).await?;
        assert_eq!(
            owner.reserve(pool, &ticket, 1).await?,
            Reservation::Reserved(owner.boot)
        );

        let mut held = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            held.push(pool.acquire().await?);
        }
        let expires = Instant::now() + Duration::from_secs(2);
        let claim = reg
            .claim(&ticket, expires)
            .await
            .expect("claim while all request connections are held");
        assert_eq!(claim.invocation, id);
        if replace {
            // Only the direct, isolated database has a stable backend PID.
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&reg.claims)
                .await?;
            let ended: bool = sqlx::query_scalar("SELECT pg_terminate_backend($1, 1000)")
                .bind(pid)
                .fetch_one(&mut *held[0])
                .await?;
            assert!(ended);
            let again = reg
                .claim(&ticket, expires)
                .await
                .expect("claim after reconnect");
            assert_eq!(again.invocation, id);
            assert_eq!(again.generation, claim.generation);
            let new_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&reg.claims)
                .await?;
            assert_ne!(new_pid, pid);
            use sqlx::Connection;
            let mut locked = held[0].begin().await?;
            sqlx::query("SELECT 1 FROM cq_owner WHERE queue_id=$1 AND owner=$2 FOR UPDATE")
                .bind(owner.queue)
                .bind(owner.boot)
                .fetch_one(&mut *locked)
                .await?;
            let release = async {
                tokio::time::sleep(Duration::from_millis(75)).await;
                assert!(reg.claim(&ticket, expires).await.is_some());
                locked.rollback().await
            };
            let (renewed, released) =
                tokio::time::timeout_at(expires, async { tokio::join!(reg.heartbeat(), release) })
                    .await
                    .expect("renew in the same tick while allowing lookups");
            released?;
            assert!(renewed?);

            // Block one seal client on a row. A concurrent claim lookup
            // and its seal must still fit before the reservation expires.
            let mut locked = held[0].begin().await?;
            let lock = "SELECT 1 FROM mcp_invocations WHERE invocation_id=$1 FOR UPDATE";
            sqlx::query(lock).bind(&id).fetch_one(&mut *locked).await?;
            let mut blocked = QueueClient::acquire(&reg.seals).await?;
            let blocked_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut *blocked.db)
                .await?;
            let other = async {
                while !sqlx::query_scalar::<_, bool>("SELECT cardinality(pg_blocking_pids($1)) > 0")
                    .bind(blocked_pid)
                    .fetch_one(&mut *locked)
                    .await?
                {
                    tokio::task::yield_now().await;
                }
                let next = reg
                    .claim(&ticket, expires)
                    .await
                    .expect("lookup while a seal waits");
                let mut tx = reg.seals.begin().await?;
                assert!(next.seal(&mut tx, 500).await?.is_some());
                tx.rollback().await
            };
            tokio::select! {
                result = sqlx::query(lock).bind(&id).fetch_one(&mut *blocked.db) =>
                    panic!("expected a blocked statement, got {result:?}"),
                result = tokio::time::timeout_at(expires, other) =>
                    result.expect("a second seal must progress")?,
            }
            drop(blocked);
            // Simulate a cancelled backend still holding the run lock.
            sqlx::query("SELECT 1 FROM cq_run WHERE invocation_id=$1 FOR UPDATE")
                .bind(&id)
                .fetch_one(&mut *locked)
                .await?;
            assert!(
                !tokio::time::timeout_at(expires, give_back(&reg.seals, &claim))
                    .await
                    .expect("a blocked return must yield to recovery")?
            );
            let _first = tokio::time::timeout_at(expires, reg.seals.acquire())
                .await
                .expect("replace a cancelled client")?;
            let _second = tokio::time::timeout_at(expires, reg.seals.acquire())
                .await
                .expect("replace a cancelled client before releasing its lock")?;
            locked.rollback().await?;
        }
        drop(held);
        // The interrupted return can still complete on the server.
        // Either it or this call returns the grant, exactly once.
        claim.give_back(pool, true).await?;
        let (state, generation): (String, i64) =
            sqlx::query_as("SELECT state,gen FROM cq_run WHERE invocation_id=$1")
                .bind(&id)
                .fetch_one(pool)
                .await?;
        assert_eq!(state, "waiting");
        assert_eq!(generation, claim.generation + 1);
        reg.claims.close().await;
        reg.seals.close().await;
        Ok(())
    }

    // The row that a reservation writes is held by another transaction, as by
    // one whose commit waits for a lost standby.
    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "requires PostgreSQL")]
    async fn held_reservations_leave_the_request_pool_free() -> sqlx::Result<()> {
        use sqlx::Connection;

        let (_guard, url) = crate::quota_tests::isolated_database()
            .await
            .expect("isolated PostgreSQL");
        let store = munarium_store_pg::PgStore::connect_with_pool_size(&url, "lookup-test", 3)
            .await
            .unwrap();
        let pool = store.pool();
        let mut policy = QueueSettings::read(&|_| None).unwrap();
        policy.resolve(1, 16).unwrap();
        let reg = Registry::register(pool, Uuid::new_v4().to_string(), &policy).await?;
        let (owner, worker) = (reg.owner, Uuid::new_v4());
        store::renew_workers(pool, owner, &[(worker, false)]).await?;
        let mut holder = sqlx::PgConnection::connect_with(&pool.connect_options()).await?;
        let mut tx = holder.begin().await?;
        sqlx::query("SELECT 1 FROM cq_worker WHERE queue_id=$1 AND worker=$2 FOR UPDATE")
            .bind(owner.queue)
            .bind(worker)
            .execute(&mut *tx)
            .await?;
        let waiting = "SELECT count(*) FROM pg_stat_activity
             WHERE datname=current_database() AND wait_event_type='Lock'
               AND query LIKE '%cq_reserve_v2%' AND pid<>pg_backend_pid()";

        let mut lookups = tokio::task::JoinSet::new();
        for number in 1..=8 {
            let reg = reg.clone();
            lookups.spawn(async move {
                let ticket = Ticket {
                    worker,
                    number,
                    connected: &[reg.owner.boot],
                    fits: &["standard".to_owned()],
                };
                let expires = Instant::now() + Duration::from_secs(1);
                reg.reserve(&ticket, expires, 1).await
            });
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        let mut free = Vec::new();
        for _ in 0..pool.options().get_max_connections() {
            let one = tokio::time::timeout(Duration::from_millis(100), pool.acquire()).await;
            free.push(one.expect("a lookup holds a request connection")?);
        }
        let held: i64 = sqlx::query_scalar(waiting).fetch_one(&mut *free[0]).await?;
        assert!(
            (1..=i64::from(super::super::LOOKUP_CONNECTIONS)).contains(&held),
            "{held}"
        );
        while let Some(answer) = lookups.join_next().await {
            assert_eq!(answer.unwrap(), None);
        }
        // PostgreSQL ended the waits itself.
        tokio::time::sleep(Duration::from_millis(500)).await;
        let left: i64 = sqlx::query_scalar(waiting).fetch_one(&mut *free[0]).await?;
        assert_eq!(left, 0);
        tx.rollback().await?;
        let ticket = Ticket {
            worker,
            number: 9,
            connected: &[owner.boot],
            fits: &["standard".to_owned()],
        };
        let expires = Instant::now() + Duration::from_secs(2);
        assert_eq!(
            reg.reserve(&ticket, expires, 1).await,
            Some(Reservation::Empty)
        );
        drop(free);
        reg.lookups.close().await;
        reg.claims.close().await;
        reg.seals.close().await;
        pool.close().await;
        Ok(())
    }

    // A wait that `lock_timeout` does not end, as a commit that waits for a lost
    // standby: the Server gives up and the session stays in PostgreSQL.
    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "requires PostgreSQL")]
    async fn given_up_lookups_stay_within_their_pool() -> sqlx::Result<()> {
        let (_guard, url) = crate::quota_tests::isolated_database()
            .await
            .expect("isolated PostgreSQL");
        let store = munarium_store_pg::PgStore::connect_with_pool_size(&url, "lookup-test", 3)
            .await
            .unwrap();
        let pool = store.pool();
        let mut policy = QueueSettings::read(&|_| None).unwrap();
        policy.resolve(1, 16).unwrap();
        let reg = Registry::register(pool, Uuid::new_v4().to_string(), &policy).await?;
        let owner = reg.owner;
        let workers: Vec<(Uuid, bool)> = (0..4).map(|_| (Uuid::new_v4(), false)).collect();
        store::renew_workers(pool, owner, &workers).await?;
        sqlx::raw_sql(
            "CREATE FUNCTION slow_offer() RETURNS trigger LANGUAGE plpgsql
               AS $$ BEGIN PERFORM pg_sleep(3); RETURN NEW; END $$;
             CREATE TRIGGER slow_offer BEFORE UPDATE OF spent ON cq_worker
               FOR EACH ROW EXECUTE FUNCTION slow_offer()",
        )
        .execute(pool)
        .await?;
        let reserve = |worker, number, wait| {
            let reg = reg.clone();
            async move {
                let ticket = Ticket {
                    worker,
                    number,
                    connected: &[reg.owner.boot],
                    fits: &["standard".to_owned()],
                };
                let expires = Instant::now() + Duration::from_millis(wait);
                reg.reserve(&ticket, expires, 1).await
            }
        };
        for (worker, _) in &workers {
            assert_eq!(reserve(*worker, 1, 300).await, None);
        }
        let held: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pg_stat_activity
              WHERE datname=current_database() AND wait_event='PgSleep'",
        )
        .fetch_one(pool)
        .await?;
        assert_eq!(held, i64::from(super::super::LOOKUP_CONNECTIONS));
        // The replies arrive and the same connections serve again.
        tokio::time::sleep(Duration::from_secs(4)).await;
        sqlx::raw_sql("DROP TRIGGER slow_offer ON cq_worker")
            .execute(pool)
            .await?;
        store::renew_workers(pool, owner, &workers).await?;
        assert_eq!(
            reserve(workers[0].0, 2, 2000).await,
            Some(Reservation::Empty)
        );
        reg.lookups.close().await;
        reg.claims.close().await;
        reg.seals.close().await;
        pool.close().await;
        Ok(())
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "requires PostgreSQL")]
    async fn claim_survives_a_full_pool_and_reconnects() -> sqlx::Result<()> {
        let (_guard, url) = crate::quota_tests::isolated_database()
            .await
            .expect("isolated PostgreSQL");
        let store = munarium_store_pg::PgStore::connect_with_pool_size(&url, "claim-test", 2)
            .await
            .unwrap();
        claim_with_busy_pool(store.pool(), true).await?;
        store.pool().close().await;
        Ok(())
    }

    /// `MUNARIUM_TEST_POOLER_URL` is a PgBouncer in transaction mode in front
    /// of `MUNARIUM_TEST_DATABASE_URL`, a disposable database.
    #[tokio::test]
    async fn claim_through_a_busy_transaction_pooler() -> sqlx::Result<()> {
        let read = |name| std::env::var(name).ok();
        let Some((pooler, direct)) =
            read("MUNARIUM_TEST_POOLER_URL").zip(read("MUNARIUM_TEST_DATABASE_URL"))
        else {
            eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_POOLER_URL and its database");
            return Ok(());
        };
        let store =
            munarium_store_pg::PgStore::connect_through_pooler(&pooler, &direct, "claim-test", 2)
                .await
                .unwrap();
        claim_with_busy_pool(store.pool(), false).await?;
        store.pool().close().await;
        Ok(())
    }

    #[tokio::test]
    async fn a_new_policy_keeps_the_old_owner_and_its_occupied_place() -> sqlx::Result<()> {
        use munarium_store_pg::compute::{
            queue::{Admission, Enqueue, LockedRun},
            Completion,
        };
        let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
            return Ok(());
        };
        let store = munarium_store_pg::PgStore::connect(&url, "first")
            .await
            .unwrap();
        let pool = store.pool().clone();
        sqlx::query("INSERT INTO tenants(id,slug) VALUES ('second','second'),('third','third')")
            .execute(&pool)
            .await?;
        let mut policy = QueueSettings::read(&|_| None).unwrap();
        policy.resolve(1, 16).unwrap();
        let env = "rolling".to_owned();
        let first = Registry::register(&pool, env.clone(), &policy).await?;
        let prepare = async |owner: Owner, id: &str| {
            let mut tx = pool.begin().await?;
            sqlx::query("INSERT INTO mcp_invocations
                (invocation_id,tenant_id,uid,token_jti,request_id,tool,protocol_version,form,instance_id)
                VALUES ($1,$1,'reader','token','req','compute_evidence','v2','compute_run','test')")
                .bind(id).execute(&mut *tx).await?;
            let wait = owner
                .prepare(
                    &mut tx,
                    Admission {
                        invocation: id,
                        evidence: "e",
                        artifact_hash: "a",
                        program_sha256: "p",
                        program_bytes: 10,
                        remaining_ms: 30000,
                    },
                )
                .await?;
            tx.commit().await?;
            Ok::<_, sqlx::Error>(wait)
        };
        let enqueue = async |owner: Owner, id: &str| {
            owner.enqueue(&pool, id, "standard", 64, true, 30000).await
        };
        assert_eq!(prepare(first.owner, "first").await?, 30000);
        assert_eq!(enqueue(first.owner, "first").await?, Enqueue::Waiting);

        let mut smaller = QueueSettings::read(&|_| None).unwrap();
        smaller.wait_ms = 5000;
        smaller.resolve(1, 4).unwrap();
        assert!(
            matches!(Registry::register(&pool, env.clone(), &smaller).await,
            Err(sqlx::Error::Protocol(msg)) if msg.contains("MUNARIUM_COMPUTE_WAIT_MS")
                && msg.contains("MUNARIUM_MCP_MAX_CONCURRENCY")
                && msg.contains("MUNARIUM_COMPUTE_POLICY_REVISION"))
        );
        smaller.revision = 2;
        let second = Registry::register(&pool, env.clone(), &smaller).await?;
        assert_eq!(prepare(second.owner, "second").await?, 5000);
        assert_eq!(enqueue(second.owner, "second").await?, Enqueue::QueueFull);
        let mut tx = pool.begin().await?;
        let pending = LockedRun::lock(&mut tx, first.owner, "first").await?;
        Completion {
            invocation: "first",
            tenant: "first",
            evidence: "e",
            artifact_hash: "a",
            program_sha256: "p",
            result_sha256: None,
            worker: None,
            fuel: None,
            peak: None,
            rows: None,
            worker_ms: None,
            elapsed_ms: 1,
            outcome: "refused",
            status: 503,
            program: None,
        }
        .save(&mut tx)
        .await?;
        pending.finish(&mut tx, false).await?;
        tx.commit().await?;
        assert!(first.owner.heartbeat(&pool).await?);
        assert_eq!(prepare(first.owner, "third").await?, 5000);
        assert_eq!(enqueue(first.owner, "third").await?, Enqueue::Waiting);
        let restarted = Registry::register(&pool, env, &policy).await?;
        assert_eq!(*restarted.current.borrow(), Some((1, 1, 1, 5000)));
        check_worker_renewal(&pool, &first).await?;
        pool.close().await;
        Ok(())
    }

    async fn check_worker_renewal(pool: &PgPool, reg: &Registry) -> sqlx::Result<()> {
        let a = Uuid::new_v4();
        let b = Uuid::new_v4();
        let gone = Uuid::new_v4();
        store::renew_workers(pool, reg.owner, &[(a, false), (gone, false)]).await?;
        sqlx::query(
            "UPDATE cq_worker SET spent=7,alive_until=now()-interval '1 second' WHERE queue_id=$1",
        )
        .bind(reg.owner.queue)
        .execute(pool)
        .await?;
        store::renew_workers(pool, reg.owner, &[(a, true), (b, false)]).await?;
        let read = async |id: Uuid| {
            sqlx::query_as::<_,(i64,bool,bool)>(
            "SELECT spent,alive_until>now(),large_capable FROM cq_worker WHERE queue_id=$1 AND worker=$2")
            .bind(reg.owner.queue).bind(id).fetch_one(pool).await
        };
        assert_eq!(read(a).await?, (7, true, true));
        assert_eq!(read(b).await?, (0, true, false));
        assert_eq!(read(gone).await?, (7, false, false));
        Ok(())
    }

    #[tokio::test]
    #[cfg_attr(
        not(munarium_test_database),
        ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
    )]
    async fn retired_owner_closes_waiters_and_rejoins() -> sqlx::Result<()> {
        let pool = PgPool::connect(&std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap()).await?;
        let mut connection = super::super::test_config();
        connection.files[0] = "https://127.0.0.1:1".into();
        connection.queue.resolve(1, 8).unwrap();
        let environment = Uuid::new_v4().to_string();
        let first = Registry::register(&pool, environment.clone(), &connection.queue).await?;
        let mut different = connection.queue.clone();
        different.wait_ms += 1;
        assert!(
            matches!(Registry::register(&pool,environment,&different).await,
            Err(sqlx::Error::Protocol(s)) if s.contains("MUNARIUM_COMPUTE_WAIT_MS"))
        );
        let old = first.owner;
        let (tx, mut waiting) = tokio::sync::mpsc::channel(1);
        first.waiters.lock().unwrap().insert(
            "test".to_owned(),
            super::super::links::Waiter {
                tx,
                large_since: None,
            },
        );
        let (current, mut handle) = tokio::sync::watch::channel(Some(first.clone()));
        sqlx::query("UPDATE cq_owner SET dead_at=clock_timestamp() WHERE queue_id=$1 AND owner=$2")
            .bind(old.queue)
            .bind(old.boot)
            .execute(&pool)
            .await?;
        let join = tokio::spawn(first.supervise(connection, current));
        let second = tokio::time::timeout(Duration::from_secs(5), async {
            handle
                .wait_for(|r| r.as_ref().is_some_and(|r| r.owner.boot != old.boot))
                .await
                .unwrap()
                .as_ref()
                .unwrap()
                .clone()
        })
        .await
        .unwrap();
        assert!(waiting.recv().await.is_none());
        assert_eq!(second.owner.queue, old.queue);
        assert!(second.owner.heartbeat(&pool).await?);
        assert!(second.sessions.lock().unwrap().is_empty());
        join.abort();
        let _ = join.await;
        for sql in [
            "DELETE FROM cq_owner WHERE queue_id=$1",
            "DELETE FROM cq_place WHERE queue_id=$1",
            "DELETE FROM cq_progress WHERE queue_id=$1",
            "DELETE FROM cq_gate WHERE queue_id=$1",
            "DELETE FROM cq_queue WHERE queue_id=$1",
        ] {
            sqlx::query(sql).bind(old.queue).execute(&pool).await?;
        }
        Ok(())
    }

    #[test]
    fn missed_observations_or_primary_change_reset_grace() {
        let mut observer = Observer::default();
        let start = Instant::now();
        let first = ("a".to_owned(), chrono::Utc::now());
        for n in [0, 1, 2, 3, 6, 7, 8, 9] {
            assert_eq!(
                observer.stable(first.clone(), start + Duration::from_secs(n)),
                n == 3 || n == 9
            );
        }
        assert!(!observer.stable(("b".into(), first.1), start + Duration::from_secs(10)));
    }
}
