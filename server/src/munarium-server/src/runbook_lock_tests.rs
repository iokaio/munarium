// SPDX-License-Identifier: Apache-2.0
//! Two instances and one run, while the connection of the first one fails.
//! The waits of a second executor for an open write are in `runs/tests.rs`.
use super::*;
use crate::crash_recovery::{available, harness, state, state_at};
use std::time::Duration;
use tokio::time::{sleep, timeout, Instant};

#[path = "../../../tests/support/relay.rs"]
mod relay;
use relay::Relay;

const LIMIT: Duration = Duration::from_secs(60);
const CUTOVER: usize = 3;

/// The statement of the connection that renews leases.
const RENEWAL: &str = "lease_token = ANY(";

async fn take(state: &AppState, tenant: &str, run: &str) -> Option<RunLease> {
    run_leases::take_over(pool(state).unwrap(), tenant, run, "second")
        .await
        .unwrap()
        .map(|taken| taken.lease)
}

async fn carry_on(state: &AppState, lease: RunLease, version: &str) -> Result<String> {
    let doc = load_runbook(state, &lease.tenant, "recovery@1").await?;
    runs::under(&state.run_leases, lease, |lease| async move {
        execute(state, &lease, &doc, Some(version), Some(CUTOVER)).await
    })
    .await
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

async fn fixture() -> Option<Fixture> {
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
    let relay = Relay::start(&harness::setting("MUNARIUM_TEST_DATABASE_URL"), RENEWAL).await;
    let name = format!("application_name={tenant}");
    let state = state_at(&tenant, relay.url(&[&name])).await;
    runs::start_renewals(&state);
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

    /// The lease as the database has it: is there one, and has it ended?
    async fn lease(&self) -> Option<bool> {
        sqlx::query_scalar(
            "SELECT lease_until <= now() FROM runbook_runs WHERE tenant_id=$1 AND id=$2",
        )
        .bind(&self.tenant)
        .bind(&self.run)
        .fetch_one(pool(&self.second).unwrap())
        .await
        .unwrap()
    }

    /// The database clock passes the end of the lease.
    async fn lease_ends(&self) {
        sqlx::query(
            "UPDATE runbook_runs SET lease_until = now() - interval '1 second' WHERE tenant_id=$1",
        )
        .bind(&self.tenant)
        .execute(pool(&self.second).unwrap())
        .await
        .unwrap();
    }

    /// The first instance has finished the cutover, but cannot renew its
    /// lease, so the result of the step waits.
    async fn lose_the_lease(&mut self) {
        let old = self.active_index().await;
        self.relay.refuse(true);
        self.relay.silence(true);
        self.unblock().await;
        until("the new index is active", || async {
            self.active_index().await != old
        })
        .await;
        self.lease_ends().await;
    }

    async fn take_over(&self) -> RunLease {
        let start = Instant::now();
        loop {
            if let Some(lease) = take(&self.second, &self.tenant, &self.run).await {
                return lease;
            }
            assert!(
                start.elapsed() < 2 * LIMIT,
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
        assert_eq!(self.lease().await, None);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn another_instance_takes_the_run_of_one_that_vanished() {
    let Some(mut f) = fixture().await else {
        return;
    };
    f.relay.silence(false);
    f.first.abort();
    assert!((&mut f.first).await.is_err());
    assert!(take(&f.second, &f.tenant, &f.run).await.is_none());
    f.unblock().await;
    // The cutover of the vanished instance keeps its rows until the limit
    // for idle transactions.
    let lease = f.take_over().await;
    let result = timeout(LIMIT, carry_on(&f.second, lease, &f.version)).await;
    assert_eq!(result.unwrap().unwrap(), "done");
    f.assert_done_once().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_goes_on_after_it_has_its_lease_again() {
    for silent in [true, false] {
        let Some(mut f) = fixture().await else {
            return;
        };
        if silent {
            f.relay.silence(true);
        } else {
            let ended: Vec<bool> = sqlx::query_scalar(
                "SELECT pg_terminate_backend(pid) FROM pg_stat_activity
                  WHERE application_name=$1 AND position($2 IN query) > 0",
            )
            .bind(&f.tenant)
            .bind(RENEWAL)
            .fetch_all(pool(&f.second).unwrap())
            .await
            .unwrap();
            assert_eq!(ended, [true]);
        }
        f.lease_ends().await;
        until("the first instance has its lease again", || async {
            f.lease().await == Some(false)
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
    for other_finished in [true, false] {
        let Some(mut f) = fixture().await else {
            return;
        };
        f.lose_the_lease().await;
        let lease = f.take_over().await;
        if other_finished {
            let result = carry_on(&f.second, lease, &f.version).await;
            assert_eq!(result.unwrap(), "done");
        }
        let rows = f.rows().await;
        f.relay.refuse(false);
        let result = timeout(LIMIT, &mut f.first).await.unwrap().unwrap();
        assert!(is_locked(&result), "{result:?}");
        assert_eq!(f.rows().await, rows);
    }
}

/// A second approval sees that the step is running and leaves.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_run_goes_on_if_the_other_instance_only_looked() {
    let Some(mut f) = fixture().await else {
        return;
    };
    f.lose_the_lease().await;
    let refused = op_approve_step(&f.second, &f.tenant, &f.run, CUTOVER).await;
    assert!(
        matches!(&refused, Err(KernelError::InvalidInput(m)) if m.contains("is 'running'")),
        "{refused:?}"
    );
    assert!(!f.first.is_finished());
    f.relay.refuse(false);
    let result = timeout(LIMIT, &mut f.first).await.unwrap().unwrap();
    assert_eq!(result.unwrap(), "done");
    f.assert_done_once().await;
}
