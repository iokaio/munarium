// SPDX-License-Identifier: Apache-2.0
//! Boot identity and queue recovery. Do not retain AppState or a checked-out
//! pool connection between ticks. Other owners renew independently.
use super::queue_settings::QueueSettings;
use munarium_store_pg::compute::queue::{mark_dead, recover, Owner};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};
use tokio::time::{Instant, MissedTickBehavior};
use uuid::Uuid;

pub(super) const POLICY_ERROR: &str = "Code Mode queue limits differ for";
pub(crate) type ActiveOwner = tokio::sync::watch::Receiver<Option<Arc<Registry>>>;

pub(crate) struct Registry {
    pub(super) owner: Owner,
    pub(super) pool: PgPool,
    pub(super) environment: String,
    pub(super) name: String,
    current: tokio::sync::watch::Sender<Option<(i32, i32, i32)>>,
    pub(super) sessions: std::sync::Mutex<std::collections::HashMap<Uuid, (Uuid, String)>>,
    pub(super) waiters: std::sync::Mutex<
        std::collections::HashMap<String, tokio::sync::mpsc::Sender<super::links::Grant>>,
    >,
}

impl Registry {
    /// A fresh migration has no enabled gate. Only an operator can activate
    /// a queue. Never overwrite another replica's policy on startup.
    pub(super) async fn register(
        pool: &PgPool,
        environment: String,
        policy: &QueueSettings,
    ) -> sqlx::Result<Arc<Self>> {
        let mut tx = pool.begin().await?;
        sqlx::query(
            "INSERT INTO cq_queue(environment_id,queue_name) VALUES ($1,$2)
            ON CONFLICT (environment_id,queue_name) DO NOTHING",
        )
        .bind(&environment)
        .bind(&policy.name)
        .execute(&mut *tx)
        .await?;
        let queue: i64 = sqlx::query_scalar(
            "SELECT queue_id FROM cq_queue WHERE environment_id=$1 AND queue_name=$2",
        )
        .bind(&environment)
        .bind(&policy.name)
        .fetch_one(&mut *tx)
        .await?;
        let [length, tenant, token] = policy.inputs;
        sqlx::query(
            "INSERT INTO cq_gate(queue_id,max_waiting,tenant_max,token_max,wait_ms,
                     configured_length,configured_tenant,configured_token,per_server,
                     waiting_target,tenant_target,token_target)
                     VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,$2,$3,$4) ON CONFLICT(queue_id) DO NOTHING",
        )
        .bind(queue)
        .bind(policy.waiting)
        .bind(policy.tenant)
        .bind(policy.token)
        .bind(policy.wait_ms)
        .bind(length)
        .bind(tenant)
        .bind(token)
        .bind(policy.per_server)
        .execute(&mut *tx)
        .await?;
        let registered: (i64, i32, Option<i32>, Option<i32>, Option<i32>, Option<i32>) =
            sqlx::query_as(
                "SELECT policy_epoch,wait_ms,configured_length,configured_tenant,
                            configured_token,per_server FROM cq_gate WHERE queue_id=$1",
            )
            .bind(queue)
            .fetch_one(&mut *tx)
            .await?;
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
        let owner = Owner {
            queue,
            epoch,
            boot: Uuid::new_v4(),
        };
        sqlx::query(
            "INSERT INTO cq_owner(queue_id,owner,alive_until)
            VALUES ($1,$2,clock_timestamp()+interval '3 seconds')",
        )
        .bind(queue)
        .bind(owner.boot)
        .execute(&mut *tx)
        .await?;
        let current = sqlx::query_as("SELECT waiting,tenant,token FROM cq_resize_v3($1)")
            .bind(queue)
            .fetch_one(&mut *tx)
            .await?;
        tx.commit().await?;
        policy.current.send_replace(Some(current));
        Ok(Arc::new(Self {
            owner,
            pool: pool.clone(),
            environment,
            name: policy.name.clone(),
            current: policy.current.clone(),
            sessions: Default::default(),
            waiters: Default::default(),
        }))
    }

    pub(super) async fn renew_worker(&self, worker: Uuid, large: bool) -> sqlx::Result<()> {
        // Keep the ticket high-water mark across links and restarts of Server.
        sqlx::query(
            "WITH renewed AS (
            UPDATE cq_worker SET alive_until=clock_timestamp()+interval '3 seconds',large_capable=$3
             WHERE queue_id=$1 AND worker=$2 AND (large_capable<>$3
                OR alive_until<statement_timestamp()+interval '1500 milliseconds'))
            INSERT INTO cq_worker(queue_id,worker,alive_until,large_capable)
            SELECT $1,$2,clock_timestamp()+interval '3 seconds',$3
            WHERE NOT EXISTS (SELECT FROM cq_worker WHERE queue_id=$1 AND worker=$2)
            ON CONFLICT(queue_id,worker) DO NOTHING",
        )
        .bind(self.owner.queue)
        .bind(worker)
        .bind(large)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn sweep(&self, stable: bool) -> sqlx::Result<()> {
        let q = self.owner.queue;
        if stable {
            let candidates: Vec<Uuid> = sqlx::query_scalar(
                "SELECT owner FROM cq_owner WHERE queue_id=$1 AND owner<>$2
                 AND dead_at IS NULL AND alive_until<=clock_timestamp()
                 ORDER BY alive_until LIMIT 16",
            )
            .bind(q)
            .bind(self.owner.boot)
            .fetch_all(&self.pool)
            .await?;
            for id in candidates {
                mark_dead(&self.pool, q, id).await?;
            }
        }
        recover(&self.pool, q, 64).await?;
        let current = sqlx::query_as("SELECT waiting,tenant,token FROM cq_resize_v3($1)")
            .bind(q)
            .fetch_one(&self.pool)
            .await?;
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
                if let Ok(next) =
                    Self::register(&self.pool, self.environment.clone(), &connection.queue).await
                {
                    self = next;
                    current.send_replace(Some(self.clone()));
                    break;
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
            match self.owner.heartbeat(&self.pool).await {
                Ok(true) => {}
                Ok(false) => {
                    tracing::warn!("Code Mode owner retired, reconnecting under a new identity");
                    return;
                }
                Err(_) => tracing::warn!("Code Mode owner renewal unavailable"),
            }
        }
    }

    pub(super) async fn recover(self: Arc<Self>) {
        let mut observer = Observer::default();
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            let sample: sqlx::Result<Primary> = sqlx::query_as(
                "SELECT coalesce(inet_server_addr()::text,''),pg_postmaster_start_time()
                 FROM cq_owner WHERE queue_id=$1 AND owner=$2 AND dead_at IS NULL
                 AND alive_until>clock_timestamp()",
            )
            .bind(self.owner.queue)
            .bind(self.owner.boot)
            .fetch_one(&self.pool)
            .await;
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
        first.waiters.lock().unwrap().insert("test".to_owned(), tx);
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
