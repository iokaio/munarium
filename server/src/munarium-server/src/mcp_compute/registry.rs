// SPDX-License-Identifier: Apache-2.0
//! Boot identity and queue recovery. Do not retain AppState or a checked-out
//! pool connection between ticks. Other owners renew independently.
use super::queue_settings::QueueSettings;
use munarium_store_pg::compute::queue::{mark_dead, recover, Owner};
use munarium_store_pg::compute::registry as store;
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

pub(super) const POLICY_ERROR: &str = "Code Mode queue limits differ for";
pub(crate) type ActiveOwner = tokio::sync::watch::Receiver<Option<Arc<Registry>>>;

type WorkerSamples =
    std::collections::HashMap<Uuid, (munarium_compute_wire::v2::Capacity, Instant)>;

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
    pub(super) environment: String,
    pub(super) name: String,
    current: tokio::sync::watch::Sender<Option<store::CurrentPolicy>>,
    pub(super) linked: tokio::sync::Notify,
    pub(super) sessions: std::sync::Mutex<std::collections::HashMap<Uuid, LinkedWorker>>,
    pub(super) waiters: std::sync::Mutex<std::collections::HashMap<String, super::links::Waiter>>,
}

impl Registry {
    /// Registering the queue enables the transport. Installation,
    /// tool-set and tenant authorization still guard each invocation.
    pub(super) async fn register(
        pool: &PgPool,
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
                let join = Self::register(&self.pool, self.environment.clone(), &connection.queue);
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
            match tokio::time::timeout(Duration::from_secs(2), self.owner.heartbeat(&self.pool))
                .await
            {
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
            token: "token",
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
            release: false,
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
