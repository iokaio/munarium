// SPDX-License-Identifier: Apache-2.0
//! Leases of runs across Servers. Each `state` is one Server with its own pool.

use super::*;
use crate::crash_recovery::{available, harness, state};
use crate::error::RUN_LOCKED_PREFIX;
use crate::runbooks_api::{
    crash_tests::{has_lease, lease, BOOK},
    op_apply_runbook, op_apply_shape, op_approve_step, op_get_run, op_run_runbook, pool, set_step,
};
use sqlx::{Connection, PgConnection, Postgres, Transaction};

const CUTOVER: usize = 3;
const RETIRE: usize = 4;

/// A run that awaits approval of its cutover.
struct Waiting {
    server: Arc<AppState>,
    tenant: String,
    run: String,
    /// The version that its last step removes.
    obsolete: String,
    /// The version in use before the cutover.
    old: String,
}

async fn waiting() -> Waiting {
    let tenant = format!("run-lease-{}", Uuid::new_v4().simple());
    let server = state(&tenant).await;
    op_apply_shape(&server, &tenant,
        "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: recovery, version: 1}\nspec:\n  fact:\n    schema: {type: object}\n", None, None).await.unwrap();
    let retrieval = server.retrieval_for(&tenant).unwrap();
    let mut versions = Vec::new();
    for edition in 0..4 {
        retrieval
            .put_source(
                "",
                "text/plain",
                "recovery/story.txt",
                Some("recovery@1"),
                format!("Fictional edition {edition}.").as_bytes(),
            )
            .await
            .unwrap();
        // The run builds the last edition itself.
        if edition < 3 {
            let built = retrieval
                .build_index("recovery@1", 2000, 0, edition == 2)
                .await
                .unwrap();
            versions.push(built.id);
        }
    }
    op_apply_runbook(&server, &tenant, BOOK).await.unwrap();
    let (run, now) = op_run_runbook(&server, &tenant, "recovery@1", None)
        .await
        .unwrap();
    assert_eq!(now, "awaiting_approval");
    let old = versions.pop().unwrap();
    Waiting {
        server,
        tenant,
        run,
        obsolete: versions.swap_remove(0),
        old,
    }
}

impl Waiting {
    async fn lease(&self) -> RunLease {
        lease(&self.server, &self.tenant, &self.run).await
    }

    async fn states(&self) -> (String, Vec<String>) {
        let run = op_get_run(&self.server, &self.tenant, &self.run)
            .await
            .unwrap();
        (run.state, run.steps.into_iter().map(|s| s.state).collect())
    }

    async fn active(&self) -> String {
        let retrieval = self.server.retrieval_for(&self.tenant).unwrap();
        retrieval.index_version("recovery@1").await.unwrap().id
    }

    async fn obsolete_chunks(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM index_chunks WHERE index_version_id = $1")
            .bind(&self.obsolete)
            .fetch_one(pool(&self.server).unwrap())
            .await
            .unwrap()
    }

    /// Holds up the last step until the transaction ends.
    async fn hold_up_retirement(&self) -> Transaction<'_, Postgres> {
        let mut tx = pool(&self.server).unwrap().begin().await.unwrap();
        sqlx::query("SELECT 1 FROM index_chunks WHERE index_version_id = $1 FOR UPDATE")
            .bind(&self.obsolete)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx
    }

    async fn until_step_runs(&self, ordinal: usize) {
        timeout(Duration::from_secs(30), async {
            while self.states().await.1[ordinal] != "running" {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the step starts");
    }

    /// The database clock passes the end of the lease.
    async fn lease_ends(&self) {
        sqlx::query(
            "UPDATE runbook_runs SET lease_until = now() - interval '1 second'
              WHERE tenant_id = $1 AND id = $2 AND lease_until IS NOT NULL",
        )
        .bind(&self.tenant)
        .bind(&self.run)
        .execute(pool(&self.server).unwrap())
        .await
        .unwrap();
    }
}

fn is_locked<T: std::fmt::Debug>(result: Result<T>) {
    match result {
        Err(KernelError::InvalidInput(text)) if text.starts_with(RUN_LOCKED_PREFIX) => {}
        other => panic!("expected run-locked, got {other:?}"),
    }
}

#[tokio::test]
async fn runs_use_no_connection_beside_the_pool() {
    if !available() {
        return;
    }
    let (a, b, c) = tokio::join!(waiting(), waiting(), waiting());
    let held = [
        a.hold_up_retirement().await,
        b.hold_up_retirement().await,
        c.hold_up_retirement().await,
    ];
    // All three run on one Server, whose connections have a name.
    let url = harness::setting("MUNARIUM_TEST_DATABASE_URL");
    let name = format!("runs-{}", Uuid::new_v4().simple());
    let mut config = a.server.config.clone();
    let mark = if url.contains('?') { '&' } else { '?' };
    config.database_url = Some(format!("{url}{mark}application_name={name}"));
    let server = AppState::new(config).await.unwrap();
    let approvals = [&a, &b, &c].map(|w| {
        let (server, tenant, run) = (server.clone(), w.tenant.clone(), w.run.clone());
        tokio::spawn(async move { op_approve_step(&server, &tenant, &run, CUTOVER).await })
    });
    for run in [&a, &b, &c] {
        run.until_step_runs(RETIRE).await;
    }
    let open: i64 =
        sqlx::query_scalar("SELECT count(*) FROM pg_stat_activity WHERE application_name = $1")
            .bind(&name)
            .fetch_one(pool(&b.server).unwrap())
            .await
            .unwrap();
    // One more renews the leases of all runs.
    let limit = i64::from(server.config.db_max_conns) + 1;
    assert!(open <= limit, "{open} connections, and {limit} may be open");
    for tx in held {
        tx.rollback().await.unwrap();
    }
    for approval in approvals {
        assert_eq!(approval.await.unwrap().unwrap(), "done");
    }
}

#[tokio::test]
async fn another_server_continues_the_run_of_a_stopped_one() {
    if !available() {
        return;
    }
    let w = waiting().await;
    let held = w.hold_up_retirement().await;
    let (server, tenant, run) = (w.server.clone(), w.tenant.clone(), w.run.clone());
    let approval =
        tokio::spawn(async move { op_approve_step(&server, &tenant, &run, CUTOVER).await });
    w.until_step_runs(RETIRE).await;
    approval.abort();
    let _ = approval.await;
    held.rollback().await.unwrap();

    let second = state(&w.tenant).await;
    assert!(
        !testing::continue_run(&second, &w.tenant, &w.run).await,
        "the lease has not ended"
    );
    assert_eq!(w.states().await.1[RETIRE], "running");
    w.lease_ends().await;
    assert!(testing::continue_run(&second, &w.tenant, &w.run).await);
    let (run, steps) = w.states().await;
    assert_eq!(run, "done");
    assert!(steps.iter().all(|s| s == "done"), "{steps:?}");
    assert_ne!(w.active().await, w.old);
    assert_eq!(w.obsolete_chunks().await, 0);
    assert!(!has_lease(&w.server, &w.tenant, &w.run).await);
    assert!(!testing::continue_run(&second, &w.tenant, &w.run).await);
}

#[tokio::test]
async fn an_interrupted_approval_is_asked_for_again() {
    if !available() {
        return;
    }
    let w = waiting().await;
    let first = w.lease().await;
    set_step(
        &w.server,
        &first,
        CUTOVER,
        "cutover",
        StepState::Running,
        None,
        None,
    )
    .await
    .unwrap();
    w.lease_ends().await;
    let second = state(&w.tenant).await;
    assert!(testing::continue_run(&second, &w.tenant, &w.run).await);
    let (run, steps) = w.states().await;
    assert_eq!(
        (run.as_str(), steps[CUTOVER].as_str()),
        ("awaiting_approval", "awaiting_approval")
    );
    assert_eq!(w.active().await, w.old, "nobody approved it a second time");
    assert!(!testing::continue_run(&second, &w.tenant, &w.run).await);
    let now = op_approve_step(&second, &w.tenant, &w.run, CUTOVER).await;
    assert_eq!(now.unwrap(), "done");
}

#[tokio::test]
async fn a_server_without_the_lease_changes_nothing() {
    if !available() {
        return;
    }
    let w = waiting().await;
    let retrieval = w.server.retrieval_for(&w.tenant).unwrap();
    let newest = op_get_run(&w.server, &w.tenant, &w.run)
        .await
        .unwrap()
        .steps[1]
        .detail
        .as_ref()
        .unwrap()["index_version"]
        .as_str()
        .unwrap()
        .to_owned();
    let first = w.lease().await;
    let second = w.lease().await;
    let before = w.states().await;
    is_locked(
        set_step(
            &w.server,
            &first,
            CUTOVER,
            "cutover",
            StepState::Done,
            None,
            None,
        )
        .await,
    );
    is_locked(
        retrieval
            .activate_index_under(&first, "recovery@1", &newest)
            .await,
    );
    is_locked(retrieval.retire_old_under(&first, "recovery@1", 0).await);
    first.release(pool(&w.server).unwrap()).await.unwrap();
    assert_eq!(w.states().await, before);
    assert_eq!(w.active().await, w.old);
    assert_eq!(w.obsolete_chunks().await, 1);
    assert!(has_lease(&w.server, &w.tenant, &w.run).await);

    retrieval
        .activate_index_under(&second, "recovery@1", &newest)
        .await
        .unwrap();
    assert_eq!(w.active().await, newest);
    retrieval
        .retire_old_under(&second, "recovery@1", 0)
        .await
        .unwrap();
    assert_eq!(w.obsolete_chunks().await, 0);
}

#[tokio::test]
async fn nobody_takes_over_while_a_write_for_the_run_is_open() {
    if !available() {
        return;
    }
    let w = waiting().await;
    let held = w.hold_up_retirement().await;
    let (server, tenant, run) = (w.server.clone(), w.tenant.clone(), w.run.clone());
    let approval =
        tokio::spawn(async move { op_approve_step(&server, &tenant, &run, CUTOVER).await });
    w.until_step_runs(RETIRE).await;
    // The step commits its start before it reaches the held row.
    timeout(Duration::from_secs(30), async {
        loop {
            let blocked: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity
                  WHERE wait_event_type = 'Lock' AND query LIKE '%DELETE FROM index_chunks%')",
            )
            .fetch_one(pool(&w.server).unwrap())
            .await
            .unwrap();
            if blocked {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the step waits for the held row");
    // A renewal does not wait for the open transaction.
    timeout(Duration::from_secs(5), testing::renew_now(&w.server))
        .await
        .expect("a renewal passes")
        .unwrap();
    w.lease_ends().await;
    let second = state(&w.tenant).await;
    assert!(!testing::continue_run(&second, &w.tenant, &w.run).await);
    held.rollback().await.unwrap();
    assert_eq!(approval.await.unwrap().unwrap(), "done");
}

#[tokio::test]
async fn work_ends_when_its_lease_is_gone() {
    if !available() {
        return;
    }
    let w = waiting().await;
    let pending = |_lease: RunLease| std::future::pending::<Result<()>>();
    // Renewed, although it had ended: the work goes on.
    let first = w.lease().await;
    let server = w.server.clone();
    let mut work = tokio::spawn(async move { under(&server.run_leases, first, pending).await });
    while w.server.run_leases.held().is_empty() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    w.lease_ends().await;
    testing::renew_now(&w.server).await.unwrap();
    assert!(
        run_leases::take_over(pool(&w.server).unwrap(), &w.tenant, &w.run, "test")
            .await
            .unwrap()
            .is_none()
    );
    assert!(timeout(Duration::from_millis(50), &mut work).await.is_err());
    // Taken by another Server: the next renewal ends the work.
    let _second = w.lease().await;
    testing::renew_now(&w.server).await.unwrap();
    is_locked(
        timeout(Duration::from_secs(5), work)
            .await
            .expect("the work ends")
            .unwrap(),
    );
    assert!(w.server.run_leases.held().is_empty());
}

#[tokio::test]
async fn requests_that_use_up_the_pool_do_not_delay_a_renewal() {
    if !available() {
        return;
    }
    let w = waiting().await;
    let lease = w.lease().await;
    w.lease_ends().await;
    let server = state(&w.tenant).await;
    let mut held = Vec::new();
    for _ in 0..server.config.db_max_conns {
        held.push(pool(&server).unwrap().acquire().await.unwrap());
    }
    server.run_leases.ready(&lease).await.unwrap();
}

#[tokio::test]
async fn a_server_1_6_keeps_the_run_it_executes() {
    if !available() {
        return;
    }
    let w = waiting().await;
    let url = harness::setting("MUNARIUM_TEST_DATABASE_URL");
    let mut earlier = PgConnection::connect(&url).await.unwrap();
    let locked: bool =
        sqlx::query_scalar("SELECT pg_try_advisory_lock(hashtext($1), hashtext($2))")
            .bind(&w.tenant)
            .bind(&w.run)
            .fetch_one(&mut earlier)
            .await
            .unwrap();
    assert!(locked);
    is_locked(op_approve_step(&w.server, &w.tenant, &w.run, CUTOVER).await);
    // The lock arrived after the lease, and before the approved step started.
    let held = w.lease().await;
    let start = |lease: RunLease| {
        let server = w.server.clone();
        async move {
            let (name, state) = ("cutover", StepState::Running);
            set_step(&server, &lease, CUTOVER, name, state, None, None).await
        }
    };
    is_locked(start(held.clone()).await);
    assert_eq!(w.states().await.1[CUTOVER], "awaiting_approval");
    earlier.close().await.unwrap();
    timeout(Duration::from_secs(30), async {
        while start(held.clone()).await.is_err() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("PostgreSQL releases the lock of a closed connection");
}

#[tokio::test]
async fn a_run_that_never_moves_on_fails_with_a_reason() {
    if !available() {
        return;
    }
    let w = waiting().await;
    let first = w.lease().await;
    set_step(
        &w.server,
        &first,
        CUTOVER,
        "cutover",
        StepState::Done,
        None,
        None,
    )
    .await
    .unwrap();
    set_step(
        &w.server,
        &first,
        RETIRE,
        "retireOld",
        StepState::Running,
        None,
        None,
    )
    .await
    .unwrap();
    for _ in 0..CONTINUATIONS {
        w.lease_ends().await;
        let pool = pool(&w.server).unwrap();
        let taken = run_leases::take_over(pool, &w.tenant, &w.run, "test").await;
        assert!(taken.unwrap().unwrap().interruptions <= CONTINUATIONS);
    }
    w.lease_ends().await;
    assert!(testing::continue_run(&w.server, &w.tenant, &w.run).await);
    let run = op_get_run(&w.server, &w.tenant, &w.run).await.unwrap();
    assert_eq!(
        (run.state.as_str(), run.steps[RETIRE].state.as_str()),
        ("failed", "failed")
    );
    let reason = run.steps[RETIRE].detail.as_ref().unwrap()["error"].to_string();
    assert!(reason.contains("stopped or lost the database"), "{reason}");
    assert_eq!(w.obsolete_chunks().await, 1);
    assert!(!has_lease(&w.server, &w.tenant, &w.run).await);
}
