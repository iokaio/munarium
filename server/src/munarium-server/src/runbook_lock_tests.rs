// SPDX-License-Identifier: Apache-2.0
//! Two instances and one run, while the connection of the first one fails.
use super::*;
use crate::crash_recovery::{available, harness, state, state_at};
use std::time::Duration;
use tokio::time::{sleep, timeout, Instant};

#[path = "../../../tests/support/relay.rs"]
mod relay;
use relay::Relay;

const LIMIT: Duration = Duration::from_secs(60);
const CUTOVER: usize = 3;

async fn take(state: &AppState, tenant: &str, run: &str) -> Result<RunLock> {
    RunLock::acquire(state, tenant, run).await
}

async fn carry_on(state: &AppState, lock: &RunLock, version: &str) -> Result<String> {
    let doc = load_runbook(state, lock.run().0, "recovery@1").await?;
    execute(state, lock, &doc, Some(version), Some(CUTOVER)).await
}

/// The first instance is in the cutover, which waits for `block`.
struct Fixture {
    tenant: String,
    run: String,
    version: String,
    relay: Relay,
    first: tokio::task::JoinHandle<Result<String>>,
    second: Arc<AppState>,
    block: Option<sqlx::Transaction<'static, sqlx::Postgres>>,
}

async fn fixture(settings: &[&str]) -> Option<Fixture> {
    if !available() {
        return None;
    }
    let tenant = format!("run-lock-{}", uuid::Uuid::new_v4().simple());
    let second = state(&tenant).await;
    let retrieval = second.retrieval_for(&tenant).unwrap();
    op_apply_shape(&second, &tenant,
        "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: recovery, version: 1}\nspec:\n  fact:\n    schema: {type: object}\n", None, None).await.unwrap();
    for (active, text) in [(true, "opens at noon"), (false, "opens at dawn")] {
        let text = format!("The fictional library {text}.");
        retrieval
            .put_source(
                "",
                "text/plain",
                "recovery/story.txt",
                Some("recovery@1"),
                text.as_bytes(),
            )
            .await
            .unwrap();
        if active {
            retrieval
                .build_index("recovery@1", 2000, 0, true)
                .await
                .unwrap();
        }
    }
    let store = second.store_for(&tenant).await.unwrap();
    let version = store.create_version(None, None).await.unwrap();
    op_apply_runbook(&second, &tenant, crash_tests::BOOK)
        .await
        .unwrap();
    let (run, status) = op_run_runbook(&second, &tenant, "recovery@1", Some(&version))
        .await
        .unwrap();
    assert_eq!(status, "awaiting_approval");

    let mut block = pool(&second).unwrap().begin().await.unwrap();
    let blocker: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM index_versions WHERE tenant_id=$1 AND active FOR UPDATE",
    )
    .bind(&tenant)
    .fetch_one(&mut *block)
    .await
    .unwrap();
    let relay = Relay::start(
        &harness::setting("MUNARIUM_TEST_DATABASE_URL"),
        "pg_try_advisory_lock",
    )
    .await;
    let state = state_at(&tenant, relay.url(settings)).await;
    let first = tokio::spawn({
        let (tenant, run) = (tenant.clone(), run.clone());
        async move { op_approve_step(&state, &tenant, &run, CUTOVER).await }
    });
    until("the first instance waits in the cutover", || async {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(blocker)
        .fetch_one(pool(&second).unwrap())
        .await
        .unwrap()
    })
    .await;
    assert!(relay.marked());
    Some(Fixture {
        tenant,
        run,
        version,
        relay,
        first,
        second,
        block: Some(block),
    })
}

async fn until<F: std::future::Future<Output = bool>>(what: &str, check: impl Fn() -> F) {
    timeout(LIMIT, async {
        while !check().await {
            sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("timed out: {what}"));
}

fn is_locked<T>(result: &Result<T>) -> bool {
    matches!(result, Err(KernelError::InvalidInput(m)) if m.starts_with(crate::error::RUN_LOCKED_PREFIX))
}

impl Fixture {
    async fn unblock(&mut self) {
        self.block.take().unwrap().rollback().await.unwrap();
    }

    async fn holder(&self) -> Option<i32> {
        sqlx::query_scalar(
            "SELECT pid FROM pg_locks WHERE locktype='advisory' AND granted AND objsubid=2
                AND classid::bigint = hashtext($1)::bigint & 4294967295
                AND objid::bigint = hashtext($2)::bigint & 4294967295",
        )
        .bind(&self.tenant)
        .bind(&self.run)
        .fetch_optional(pool(&self.second).unwrap())
        .await
        .unwrap()
    }

    async fn take_over(&self) -> RunLock {
        let start = Instant::now();
        loop {
            match take(&self.second, &self.tenant, &self.run).await {
                Ok(lock) => return lock,
                refused if is_locked(&refused) => {}
                Err(error) => panic!("{error}"),
            }
            assert!(
                start.elapsed() < LIMIT,
                "the run is still locked for an instance that vanished"
            );
            sleep(Duration::from_millis(200)).await;
        }
    }

    async fn active_index(&self) -> String {
        sqlx::query_scalar("SELECT id::text FROM index_versions WHERE tenant_id=$1 AND active")
            .bind(&self.tenant)
            .fetch_one(pool(&self.second).unwrap())
            .await
            .unwrap()
    }

    /// Every row that a run writes, with its version.
    async fn rows(&self) -> Vec<String> {
        sqlx::query_scalar(
            "SELECT 'run ' || state || ' ' || xmin FROM runbook_runs WHERE tenant_id=$1
             UNION ALL SELECT 'step ' || ordinal || state || ' ' || xmin FROM runbook_steps WHERE tenant_id=$1
             UNION ALL SELECT 'claim ' || key FROM claims WHERE tenant_id=$1
             ORDER BY 1",
        )
        .bind(&self.tenant)
        .fetch_all(pool(&self.second).unwrap())
        .await
        .unwrap()
    }

    async fn assert_done_once(&self) {
        let run = op_get_run(&self.second, &self.tenant, &self.run)
            .await
            .unwrap();
        assert_eq!(run.state, "done");
        for step in run.steps {
            assert_eq!(step.state, "done");
            let done: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM claims WHERE tenant_id=$1 AND version_id=$2 AND key=$3",
            )
            .bind(&self.tenant)
            .bind(&self.version)
            .bind(format!("step-{}-{}-done", step.ordinal, step.name))
            .fetch_one(pool(&self.second).unwrap())
            .await
            .unwrap();
            assert_eq!(done, 1, "step {}", step.ordinal);
        }
        assert_eq!(self.holder().await, None);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_instance_takes_the_run_of_one_that_vanished() {
    let Some(mut f) = fixture(&[]).await else {
        return;
    };
    f.relay.silence(false);
    f.first.abort();
    assert!((&mut f.first).await.is_err());
    assert!(is_locked(&take(&f.second, &f.tenant, &f.run).await));
    f.unblock().await;
    let lock = f.take_over().await;
    // The cutover of the vanished instance keeps its rows until the limit
    // for idle transactions.
    let result = timeout(2 * LIMIT, carry_on(&f.second, &lock, &f.version)).await;
    assert_eq!(result.unwrap().unwrap(), "done");
    lock.release().await;
    f.assert_done_once().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_goes_on_after_it_has_its_lock_again() {
    for silent in [true, false] {
        let Some(mut f) = fixture(&["idle_session_timeout=3s"]).await else {
            return;
        };
        let before = f.holder().await.unwrap();
        if silent {
            f.relay.silence(true);
        } else {
            sqlx::query("SELECT pg_terminate_backend($1)")
                .bind(before)
                .execute(pool(&f.second).unwrap())
                .await
                .unwrap();
        }
        until("the first instance has the lock again", || async {
            f.holder().await.is_some_and(|now| now != before)
        })
        .await;
        f.unblock().await;
        let result = timeout(LIMIT, &mut f.first).await.unwrap().unwrap();
        assert_eq!(result.unwrap(), "done");
        f.assert_done_once().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_writes_nothing_after_another_instance_took_it() {
    for other in ["finished", "writing"] {
        let Some(mut f) = fixture(&["idle_session_timeout=3s"]).await else {
            return;
        };
        f.relay.refuse(true);
        f.relay.silence(true);
        let lock = f.take_over().await;
        f.unblock().await;
        let lock = if other == "finished" {
            let result = carry_on(&f.second, &lock, &f.version).await;
            assert_eq!(result.unwrap(), "done");
            lock.release().await;
            None
        } else {
            sqlx::query("UPDATE runbook_runs SET state=state WHERE tenant_id=$1")
                .bind(&f.tenant)
                .execute(pool(&f.second).unwrap())
                .await
                .unwrap();
            Some(lock)
        };
        let rows = f.rows().await;
        f.relay.refuse(false);
        let result = timeout(LIMIT, &mut f.first).await.unwrap().unwrap();
        assert!(is_locked(&result), "{result:?}");
        assert_eq!(f.rows().await, rows);
        if let Some(lock) = lock {
            lock.release().await;
        }
    }
}

/// A second approval takes the lock, sees that the step is running and leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_goes_on_if_the_other_instance_only_looked() {
    let Some(mut f) = fixture(&["idle_session_timeout=3s"]).await else {
        return;
    };
    let old = f.active_index().await;
    f.relay.refuse(true);
    f.relay.silence(true);
    let lock = f.take_over().await;
    f.unblock().await;
    f.relay.refuse(false);
    // The cutover has ended, so the first instance now waits for its lock.
    until("the new index is active", || async {
        f.active_index().await != old
    })
    .await;
    sleep(Duration::from_secs(4)).await;
    assert!(!f.first.is_finished());
    lock.release().await;
    let refused = op_approve_step(&f.second, &f.tenant, &f.run, CUTOVER).await;
    assert!(
        matches!(refused, Err(KernelError::InvalidInput(_))),
        "{refused:?}"
    );
    let result = timeout(LIMIT, &mut f.first).await.unwrap().unwrap();
    assert_eq!(result.unwrap(), "done");
    f.assert_done_once().await;
}

/// The lock is gone before the checkpoint of its last holder is committed.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_next_instance_waits_for_a_slow_commit() {
    let Some(mut f) = fixture(&[]).await else {
        return;
    };
    f.first.abort();
    f.unblock().await;
    let mut slow = pool(&f.second).unwrap().begin().await.unwrap();
    sqlx::query("UPDATE runbook_steps SET state='done' WHERE tenant_id=$1 AND ordinal=$2")
        .bind(&f.tenant)
        .bind(CUTOVER as i32)
        .execute(&mut *slow)
        .await
        .unwrap();
    munarium_store_pg::run_lock::rows(&mut slow, (&f.tenant, &f.run))
        .await
        .unwrap();
    let waiting = tokio::spawn({
        let (second, tenant, run) = (f.second.clone(), f.tenant.clone(), f.run.clone());
        async move { op_approve_step(&second, &tenant, &run, CUTOVER).await }
    });
    sleep(Duration::from_secs(2)).await;
    assert!(!waiting.is_finished());
    slow.commit().await.unwrap();
    let refused = timeout(LIMIT, waiting).await.unwrap().unwrap();
    assert!(
        matches!(&refused, Err(KernelError::InvalidInput(m)) if m.contains("is 'done'")),
        "{refused:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_long_step_keeps_the_lock() {
    let Some(mut f) = fixture(&["idle_session_timeout=2s"]).await else {
        return;
    };
    let holder = f.holder().await;
    for _ in 0..12 {
        sleep(Duration::from_millis(500)).await;
        let second = take(&f.second, &f.tenant, &f.run).await.map(|_| ());
        assert!(is_locked(&second), "{second:?}");
    }
    assert_eq!(f.holder().await, holder);
    f.unblock().await;
    let result = timeout(LIMIT, &mut f.first).await.unwrap().unwrap();
    assert_eq!(result.unwrap(), "done");
    f.assert_done_once().await;
}
