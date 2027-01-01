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
    current: tokio::sync::watch::Sender<Option<(i32, i32, i32)>>,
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
        let (epoch, wait, length_db, tenant_db, token_db, allowance) = registered;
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
        if !differences.is_empty() {
            return Err(sqlx::Error::Protocol(format!(
                "{POLICY_ERROR} {}. See server/docs/ops/code-mode.md#changing-queue-policy",
                differences.join(", ")
            )));
        }
        // A links-only installation may already have registered the same
        // policy with its gate dormant. Never change a differing policy.
        store::enable_gate(&mut tx, queue, epoch).await?;
        let owner = Owner {
            queue,
            epoch,
            boot: Uuid::new_v4(),
        };
        let current = store::register_owner(&mut tx, owner).await?;
        tx.commit().await?;
        policy.current.send_replace(Some(current));
        Ok(Arc::new(Self {
            owner,
            pool: pool.clone(),
            environment,
            name: policy.name.clone(),
            current: policy.current.clone(),
            sessions: Default::default(),
            expected: Default::default(),
            gauges: Default::default(),
            samples: Default::default(),
            demand: tokio::sync::watch::channel(()).0,
            waiters: Default::default(),
        }))
    }

    pub(super) async fn renew_worker(&self, worker: Uuid, large: bool) -> sqlx::Result<()> {
        store::renew_worker(&self.pool, self.owner, worker, large).await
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
