// SPDX-License-Identifier: Apache-2.0
//! SCALE-2: a draining builder stops claiming, and a build stopped for the
//! drain releases its claim instead of failing the job.
//!
//! Claims are global across tenants, so the database tests run against their
//! own scratch database: no other suite's pending job can be claimed here,
//! and nothing these tests release can be claimed by another suite. They skip
//! loudly when `MUNARIUM_TEST_DATABASE_URL` is unset.

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use munarium_store_pg::jobs::{
    BuildJobs, ClaimPolicy, EnqueueOutcome, JobFence, JobKind, JobSignal, JobTarget, StopReason,
};

use super::*;
use crate::config::{AuthMode, Config, DocIntelConfig, SourceStoreConfig, StoreKind};

fn config(store: StoreKind, database_url: Option<String>) -> Config {
    let pg = store == StoreKind::Postgres;
    Config {
        http_addr: "127.0.0.1:0".into(),
        grpc_addr: None,
        ops_addr: "127.0.0.1:0".into(),
        store,
        database_url,
        platform: None,
        auth: AuthMode::Disabled,
        shutdown_grace_secs: 1,
        token_keys: Default::default(),
        token_secret: None,
        token_ttl_secs: 3600,
        require_uid: false,
        interaction_body_max: 32768,
        token_revocation_check: false,
        matrix_base_url: None,
        matrix_management: Default::default(),
        matrix_admin_url: None,
        outbound: munarium_providers::outbound::OutboundPolicy::required(),
        max_concurrency: 4,
        db_max_conns: 4,
        idempotency_ttl_secs: 0,
        replica_count: 1,
        registry_ttl_secs: 15,
        session_idle_ttl_secs: 0,
        evidence_purge_interval_secs: 0,
        managed_provider_diagnostics: false,
        max_tokens: Default::default(),
        instance_id: "builder-drain-test".into(),
        source_store: if pg {
            SourceStoreConfig::Pg
        } else {
            SourceStoreConfig::Mem
        },
        doc_intel: DocIntelConfig::None,
    }
}

/// A whole service, including its export cursor and cleanup loop, needs an
/// isolated database. Keep the guard until the last replica has stopped.
pub(crate) async fn isolated_postgres() -> Option<(impl Drop, Config)> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: lifecycle test needs PostgreSQL");
        return None;
    };
    let db = ScratchDatabase::create(&url).await;
    let cfg = config(StoreKind::Postgres, Some(db.url.clone()));
    Some((db, cfg))
}

async fn memory_state() -> Arc<AppState> {
    AppState::new(config(StoreKind::Memory, None))
        .await
        .unwrap()
}

/// A throwaway database that owns its whole job queue, dropped (with FORCE)
/// when the guard goes out of scope, including while an assertion unwinds.
struct ScratchDatabase {
    admin_url: String,
    name: String,
    url: String,
}

impl ScratchDatabase {
    async fn create(base_url: &str) -> Self {
        use sqlx::Connection;
        let name = format!("munarium_drain_{}", uuid::Uuid::new_v4().simple());
        let mut admin = sqlx::PgConnection::connect(base_url).await.unwrap();
        sqlx::query(&format!("CREATE DATABASE \"{name}\""))
            .execute(&mut admin)
            .await
            .unwrap();
        admin.close().await.unwrap();
        let (head, query) = match base_url.split_once('?') {
            Some((h, q)) => (h, Some(q)),
            None => (base_url, None),
        };
        let authority = head.find("://").unwrap() + 3;
        let base = match head[authority..].find('/') {
            Some(slash) => &head[..authority + slash],
            None => head,
        };
        let url = match query {
            Some(q) => format!("{base}/{name}?{q}"),
            None => format!("{base}/{name}"),
        };
        Self {
            admin_url: base_url.to_string(),
            name,
            url,
        }
    }
}

impl Drop for ScratchDatabase {
    fn drop(&mut self) {
        let admin_url = self.admin_url.clone();
        let name = self.name.clone();
        let outcome = std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map_err(|e| e.to_string())?;
            rt.block_on(async move {
                use sqlx::Connection;
                let mut admin = sqlx::PgConnection::connect(&admin_url).await?;
                sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
                    .execute(&mut admin)
                    .await?;
                admin.close().await
            })
            .map_err(|e| e.to_string())
        })
        .join();
        if !matches!(outcome, Ok(Ok(()))) {
            eprintln!("could not drop scratch database {}", self.name);
        }
    }
}

async fn enqueue(jobs: &BuildJobs, tenant: &str, version: &str) -> String {
    match jobs
        .enqueue(
            tenant,
            JobKind::Rebuild,
            JobTarget::Version(version),
            serde_json::json!({}),
            "drain-test",
            None,
        )
        .await
        .unwrap()
    {
        EnqueueOutcome::Enqueued(id) => id,
        other => panic!("expected a new job, got {other:?}"),
    }
}

async fn job_state(jobs: &BuildJobs, tenant: &str, job_id: &str) -> (String, i32) {
    let j = jobs.get(tenant, job_id).await.unwrap().unwrap();
    (j.state, j.attempts)
}

const SETTINGS: BuilderSettings = BuilderSettings {
    poll_ms: 60_000,
    policy: ClaimPolicy::Fifo,
    events_per_tenant: None,
    lease_secs: 600,
    direct_spool: None,
};

/// A draining builder claims nothing and returns. The control half shows
/// the same loop does claim when not draining, and that an idle loop leaves
/// its (one-minute) poll sleep as soon as the drain starts.
#[tokio::test]
async fn a_draining_builder_claims_nothing_and_an_idle_one_wakes_to_drain() {
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let db = ScratchDatabase::create(&base).await;
    let tenant = "tenant-scale2-drain";
    let state = AppState::new(config(StoreKind::Postgres, Some(db.url.clone())))
        .await
        .unwrap();
    let pool = state.pg_pool().cloned().unwrap();
    let jobs = BuildJobs::new(pool.clone());

    // Draining before the loop starts: the queued job is never claimed.
    let held = enqueue(&jobs, tenant, "iv-drain-held").await;
    state.draining.store(true, Ordering::Release);
    let handle = spawn_builder_with(&state, pool.clone(), SETTINGS);
    tokio::time::timeout(Duration::from_secs(5), handle.task)
        .await
        .expect("a draining builder returns")
        .unwrap();
    assert_eq!(
        job_state(&jobs, tenant, &held).await,
        ("pending".to_string(), 0),
        "a draining builder claimed a job"
    );

    // Control: not draining, the same loop claims it (the version does not
    // exist, so the build fails and the failure is recorded).
    state.draining.store(false, Ordering::Release);
    let handle = spawn_builder_with(&state, pool.clone(), SETTINGS);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    loop {
        let (st, attempts) = job_state(&jobs, tenant, &held).await;
        if st != "pending" && st != "running" {
            assert_eq!((st.as_str(), attempts), ("failed", 1));
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the builder never ran the job"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    // The loop is now idle in a one-minute poll; the drain wakes it.
    tokio::time::sleep(Duration::from_millis(300)).await;
    state.draining.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(3), handle.task)
        .await
        .expect("an idle builder leaves its poll sleep when draining")
        .unwrap();
    drop(state);
    pool.close().await;
    drop(db);
}

/// A build stopped for the drain releases its claim, and the next builder
/// reclaims it under a new generation; the drained holder can no longer
/// write. A build that finished first, or failed for its own reason, keeps
/// its recorded outcome. A release by a superseded fence changes nothing.
#[tokio::test]
async fn a_build_stopped_for_the_drain_releases_its_claim() {
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let db = ScratchDatabase::create(&base).await;
    let tenant = "tenant-scale2-release";
    let store = munarium_store_pg::PgStore::connect(&db.url, tenant)
        .await
        .unwrap();
    let pool = store.pool().clone();
    let jobs = BuildJobs::new(pool.clone());
    let claim = |node: &'static str| {
        let jobs = jobs.clone();
        async move {
            jobs.claim_next(node, 600, MAX_JOB_ATTEMPTS, ClaimPolicy::Fifo)
                .await
                .unwrap()
                .expect("a claimable job")
        }
    };
    let draining = || {
        let s = JobSignal::new();
        s.stop(StopReason::Draining);
        s
    };

    // Stopped at a safe boundary for the drain: released, not failed.
    let released = enqueue(&jobs, tenant, "iv-drain-released").await;
    let job = claim("builder-a").await;
    assert_eq!(job.job_id, released);
    let fence = JobFence::of_claim(&job, "builder-a");
    let settled = settle_claim(&jobs, &job, &fence, &draining(), Err(fence.stale()))
        .await
        .unwrap();
    assert_eq!(settled, Settled::Released);
    assert_eq!(
        job_state(&jobs, tenant, &released).await,
        ("running".to_string(), 1),
        "a released claim is not a failure"
    );
    // The next builder reclaims it at once, under generation 2.
    let again = claim("builder-b").await;
    assert_eq!(
        (again.job_id.as_str(), again.attempts),
        (released.as_str(), 2)
    );
    assert_eq!(again.claimed_by.as_deref(), Some("builder-b"));
    // The drained holder is fenced out.
    assert!(!jobs.is_current(&fence).await.unwrap());
    assert!(!jobs
        .complete_fenced(
            &job.tenant_id,
            &job.job_id,
            "builder-a",
            1,
            Ok(serde_json::json!({})),
            None
        )
        .await
        .unwrap());
    // A release by the superseded fence changes nothing.
    assert!(!jobs.release_fenced(&fence).await.unwrap());
    let settled = settle_claim(&jobs, &job, &fence, &draining(), Err(fence.stale()))
        .await
        .unwrap();
    assert_eq!(settled, Settled::NotOurs);
    let current = JobFence::of_claim(&again, "builder-b");
    assert!(jobs.is_current(&current).await.unwrap());
    assert!(jobs
        .complete_fenced(
            tenant,
            &released,
            "builder-b",
            2,
            Ok(serde_json::json!({})),
            None
        )
        .await
        .unwrap());

    // Finished before reaching a boundary: the outcome is recorded.
    let finished = enqueue(&jobs, tenant, "iv-drain-finished").await;
    let job = claim("builder-a").await;
    assert_eq!(job.job_id, finished);
    let fence = JobFence::of_claim(&job, "builder-a");
    let settled = settle_claim(
        &jobs,
        &job,
        &fence,
        &draining(),
        Ok(serde_json::json!({"ok": 1})),
    )
    .await
    .unwrap();
    assert_eq!(settled, Settled::Recorded);
    assert_eq!(
        job_state(&jobs, tenant, &finished).await,
        ("succeeded".to_string(), 1)
    );

    // The decision is the typed drain signal, not the error's text: any
    // failure of a build stopped for the drain releases the claim (the
    // release itself is fenced), and the next builder retries it.
    let broken = enqueue(&jobs, tenant, "iv-drain-broken").await;
    let job = claim("builder-a").await;
    assert_eq!(job.job_id, broken);
    let fence = JobFence::of_claim(&job, "builder-a");
    let settled = settle_claim(
        &jobs,
        &job,
        &fence,
        &draining(),
        Err(KernelError::InvalidInput(
            "a failure during the drain".into(),
        )),
    )
    .await
    .unwrap();
    assert_eq!(settled, Settled::Released);
    assert_eq!(
        job_state(&jobs, tenant, &broken).await,
        ("running".to_string(), 1)
    );
    let again = claim("builder-b").await;
    assert_eq!(
        (again.job_id.as_str(), again.attempts),
        (broken.as_str(), 2)
    );
    // Without a drain the same failure is recorded, as before.
    let fence = JobFence::of_claim(&again, "builder-b");
    let settled = settle_claim(
        &jobs,
        &again,
        &fence,
        &JobSignal::new(),
        Err(KernelError::InvalidInput("a real failure".into())),
    )
    .await
    .unwrap();
    assert_eq!(settled, Settled::Recorded);
    assert_eq!(
        job_state(&jobs, tenant, &broken).await,
        ("failed".to_string(), 2)
    );

    // The stale error without a drain (a cancel or lost lease) is still
    // completed through the fence, as before SCALE-2.
    let lost = enqueue(&jobs, tenant, "iv-drain-lost").await;
    let job = claim("builder-a").await;
    assert_eq!(job.job_id, lost);
    let fence = JobFence::of_claim(&job, "builder-a");
    let signal = JobSignal::new();
    signal.stop(StopReason::LeaseLost);
    assert!(jobs.cancel(tenant, &lost).await.unwrap());
    let settled = settle_claim(&jobs, &job, &fence, &signal, Err(fence.stale()))
        .await
        .unwrap();
    assert_eq!(settled, Settled::NotOurs);
    assert_eq!(
        job_state(&jobs, tenant, &lost).await,
        ("cancelled".to_string(), 1)
    );

    // The final claim, released by a drain, is failed by the next poll's
    // cleanup exactly as a crashed final claim is (R4): no fourth claim.
    let last = enqueue(&jobs, tenant, "iv-drain-last").await;
    for generation in 1..=MAX_JOB_ATTEMPTS {
        let node = if generation % 2 == 0 {
            "builder-b"
        } else {
            "builder-a"
        };
        let job = claim(node).await;
        assert_eq!(
            (job.job_id.as_str(), job.attempts),
            (last.as_str(), generation)
        );
        let fence = JobFence::of_claim(&job, node);
        assert_eq!(
            settle_claim(&jobs, &job, &fence, &draining(), Err(fence.stale()))
                .await
                .unwrap(),
            Settled::Released
        );
    }
    assert!(jobs
        .claim_next("builder-c", 600, MAX_JOB_ATTEMPTS, ClaimPolicy::Fifo)
        .await
        .unwrap()
        .is_none());
    let failed = jobs
        .fail_expired_final_claims(600, MAX_JOB_ATTEMPTS, 10)
        .await
        .unwrap();
    assert_eq!(failed, vec![(tenant.to_string(), last.clone())]);
    pool.close().await;
    drop(db);
}

/// The drain watch stops an in-flight build's signal with `Draining` once
/// the process drains, and not before.
#[tokio::test]
async fn the_drain_watch_stops_the_build_signal() {
    let state = memory_state().await;
    let signal = JobSignal::new();
    let watch = spawn_drain_watch(Arc::downgrade(&state), signal.clone());
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(signal.stopped(), None);
    state.draining.store(true, Ordering::Release);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    while signal.stopped().is_none() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the drain never reached the build"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(signal.stopped(), Some(StopReason::Draining));
    drop(watch);
}

/// Shutdown waits for the builder loop within the grace period, and aborts
/// one that outlives it. Without a builder it returns at once.
#[tokio::test]
async fn shutdown_waits_for_the_builder_within_the_grace_period() {
    let state = memory_state().await;
    assert!(!has_builder(&state));
    assert!(drain_builder(&state, Duration::from_millis(10)).await);
    assert!(state.draining.load(Ordering::Acquire));

    let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = finished.clone();
    let delayed = |delay, flag: Arc<std::sync::atomic::AtomicBool>| {
        crate::lifecycle::Builder::spawn(move |stopped| async move {
            tokio::select! {
                _ = stopped => {}
                _ = tokio::time::sleep(delay) => flag.store(true, Ordering::Release),
            }
        })
    };
    state
        .workers
        .register_builder(delayed(Duration::from_millis(200), flag));
    assert!(has_builder(&state));
    assert!(drain_builder(&state, Duration::from_secs(5)).await);
    assert!(finished.load(Ordering::Acquire), "shutdown did not wait");
    assert!(!has_builder(&state));

    let stuck = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = stuck.clone();
    state
        .workers
        .register_builder(delayed(Duration::from_secs(3600), flag));
    let started = tokio::time::Instant::now();
    assert!(!drain_builder(&state, Duration::from_millis(200)).await);
    assert!(started.elapsed() < Duration::from_secs(5));
    assert!(!stuck.load(Ordering::Acquire));
}

/// A lease renewal that commits AFTER the drain release (one already on the
/// wire when the lease watch was aborted) must not restore the lease: the
/// released claim stays immediately reclaimable.
#[tokio::test]
async fn a_renewal_after_the_release_does_not_restore_the_lease() {
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let db = ScratchDatabase::create(&base).await;
    let tenant = "tenant-scale2-renewal";
    let store = munarium_store_pg::PgStore::connect(&db.url, tenant)
        .await
        .unwrap();
    let pool = store.pool().clone();
    let jobs = BuildJobs::new(pool.clone());
    let job_id = enqueue(&jobs, tenant, "iv-drain-renewal").await;
    let job = jobs
        .claim_next("builder-a", 600, MAX_JOB_ATTEMPTS, ClaimPolicy::Fifo)
        .await
        .unwrap()
        .expect("claimable");
    let fence = JobFence::of_claim(&job, "builder-a");
    assert!(jobs
        .heartbeat_fenced(tenant, &job_id, "builder-a", fence.generation)
        .await
        .unwrap());
    assert!(jobs.release_fenced(&fence).await.unwrap());
    // The late renewal, by the same generation.
    assert!(
        !jobs
            .heartbeat_fenced(tenant, &job_id, "builder-a", fence.generation)
            .await
            .unwrap(),
        "a released claim is not renewed"
    );
    assert!(!jobs.heartbeat(tenant, &job_id, "builder-a").await.unwrap());
    let again = jobs
        .claim_next("builder-b", 600, MAX_JOB_ATTEMPTS, ClaimPolicy::Fifo)
        .await
        .unwrap()
        .expect("reclaimable at once");
    assert_eq!(
        (again.job_id.as_str(), again.attempts),
        (job_id.as_str(), 2)
    );
    // The new holder renews normally.
    assert!(jobs
        .heartbeat_fenced(tenant, &job_id, "builder-b", 2)
        .await
        .unwrap());
    assert!(jobs
        .complete_fenced(
            tenant,
            &job_id,
            "builder-b",
            2,
            Ok(serde_json::json!({})),
            None
        )
        .await
        .unwrap());
    pool.close().await;
    drop(db);
}

/// SCALE-2 end to end for a queued backfill: a drain that lands inside the
/// LAST version stops the backfill, and the builder releases the claim
/// rather than recording the job `succeeded` with that version unbuilt. The
/// next builder reclaims it and completes every version.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_in_the_last_backfill_version_releases_the_job() {
    use munarium_retrieval::mirror::{
        BuildPhase, FaultHook, LocalStoreFactory, MirrorContext, VectorPolicy,
    };
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let db = ScratchDatabase::create(&base).await;
    let tenant = "tenant-scale2-backfill";
    let state = AppState::new(config(StoreKind::Postgres, Some(db.url.clone())))
        .await
        .unwrap();
    let pool = state.pg_pool().cloned().unwrap();
    let jobs = BuildJobs::new(pool.clone());
    let retrieval = state.retrieval_for(tenant).unwrap();
    let collection = retrieval
        .ensure_collection("drain-backfill", "para", 0, &[], Some("SCALE-2 drain"))
        .await
        .unwrap();
    // Two versions, each activated in turn: the older one is retired but
    // within the pin horizon, so the backfill selects both.
    for (i, seq) in [(0usize, 1u64), (1, 2)] {
        let body = format!(
            "Drained document {i}. The keeper logged the tide at the harbour wall.\n\n\
             A second paragraph about the lighthouse and the shoal beyond it."
        );
        let (source_id, _, _) = retrieval
            .put_source(
                "",
                "text/markdown",
                &format!("drain/doc-{i}.md"),
                Some("para"),
                body.as_bytes(),
            )
            .await
            .unwrap();
        retrieval
            .bind_source(&collection.id, &source_id, None)
            .await
            .unwrap();
        retrieval
            .build_collection_index(&collection.id, 400, seq, true)
            .await
            .unwrap();
    }
    let EnqueueOutcome::Enqueued(job_id) = jobs
        .enqueue(
            tenant,
            JobKind::Backfill,
            JobTarget::Scope {
                scope_kind: "collection",
                scope_id: &collection.id,
            },
            serde_json::json!({}),
            "drain-test",
            None,
        )
        .await
        .unwrap()
    else {
        panic!("a new job");
    };
    let artifacts = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let ctx = |node: &str, fence: &JobFence, signal: &JobSignal, faults: Option<FaultHook>| {
        MirrorContext {
            part_passages: None,
            catalog: munarium_store_pg::artifacts::ArtifactCatalog::new(pool.clone(), tenant),
            attempts: munarium_store_pg::attempts::BuildAttempts::new(pool.clone(), tenant),
            stores: Arc::new(LocalStoreFactory::new(artifacts.path())),
            node_id: node.into(),
            staging_root: staging.path().to_path_buf(),
            artifact_prefix: "v1".into(),
            tenant_path_hash: "t0000".into(),
            faults,
            observer: None,
            vector_policy: VectorPolicy {
                approx_threshold: None,
                ..Default::default()
            },
            job_fence: Some(fence.clone()),
            job_signal: Some(signal.clone()),
            publication_damage: None,
        }
    };
    // What `run_one_job` does for a backfill, with this test's context.
    let run = |c: MirrorContext| {
        let retrieval = retrieval.clone();
        let collection_id = collection.id.clone();
        async move {
            retrieval
                .backfill_collection(
                    &c,
                    &collection_id,
                    munarium_retrieval::RequiredVersionsPolicy::ActivePinnedAndHorizon,
                    86_400,
                )
                .await
                .map(|r| {
                    serde_json::json!({
                        "complete": r.is_complete(),
                        "versions": r.versions.len(),
                    })
                })
        }
    };

    let job = jobs
        .claim_next("builder-a", 600, MAX_JOB_ATTEMPTS, ClaimPolicy::Fifo)
        .await
        .unwrap()
        .expect("claimable");
    assert_eq!(job.job_id, job_id);
    let fence = JobFence::of_claim(&job, "builder-a");
    let signal = JobSignal::new();
    // The drain arrives while the LAST version is being exported.
    let s = signal.clone();
    let exports = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hook: FaultHook = Arc::new(move |p| {
        if p == BuildPhase::AfterExport && exports.fetch_add(1, Ordering::SeqCst) == 1 {
            s.stop(StopReason::Draining);
        }
        Ok(())
    });
    let outcome = run(ctx("builder-a", &fence, &signal, Some(hook))).await;
    let settled = settle_claim(&jobs, &job, &fence, &signal, outcome)
        .await
        .unwrap();
    assert_eq!(settled, Settled::Released, "released, not recorded");
    assert_eq!(
        job_state(&jobs, tenant, &job_id).await,
        ("running".to_string(), 1),
        "not succeeded"
    );

    // The next builder reclaims it and finishes the remaining version.
    let job = jobs
        .claim_next("builder-b", 600, MAX_JOB_ATTEMPTS, ClaimPolicy::Fifo)
        .await
        .unwrap()
        .expect("reclaimable");
    assert_eq!((job.job_id.as_str(), job.attempts), (job_id.as_str(), 2));
    let fence = JobFence::of_claim(&job, "builder-b");
    let signal = JobSignal::new();
    let outcome = run(ctx("builder-b", &fence, &signal, None)).await;
    let result = outcome.as_ref().unwrap();
    assert_eq!(
        (&result["complete"], &result["versions"]),
        (&serde_json::json!(true), &serde_json::json!(2))
    );
    assert_eq!(
        settle_claim(&jobs, &job, &fence, &signal, outcome)
            .await
            .unwrap(),
        Settled::Recorded
    );
    assert_eq!(
        job_state(&jobs, tenant, &job_id).await,
        ("succeeded".to_string(), 2)
    );
    drop(retrieval);
    drop(state);
    pool.close().await;
    drop(db);
}

// Isolate the process-wide retrieval and builder settings from parallel tests.
// Each PostgreSQL child owns its queue so an enabled builder cannot claim
// another test's work.
#[test]
fn lifecycle_roles() {
    for (store, modes) in [
        ("memory", &["postgres", "shadow", "datastore"][..]),
        (
            "postgres",
            &["postgres", "mirror", "shadow", "datastore"][..],
        ),
    ] {
        if store == "postgres" && std::env::var_os("MUNARIUM_TEST_DATABASE_URL").is_none() {
            eprintln!("SKIPPED: PostgreSQL lifecycle roles require MUNARIUM_TEST_DATABASE_URL");
            continue;
        }
        for mode in modes {
            let root = tempfile::tempdir().unwrap();
            let mut cmd = std::process::Command::new(std::env::current_exe().unwrap());
            for (name, _) in std::env::vars_os() {
                if name.to_string_lossy().starts_with("MUNARIUM_")
                    && name != "MUNARIUM_TEST_DATABASE_URL"
                {
                    cmd.env_remove(name);
                }
            }
            cmd.args([
                "--exact",
                "datastore_jobs::drain_tests::lifecycle_child",
                "--ignored",
            ])
            .env("MUNARIUM_STORE", store)
            .env("MUNARIUM_RETRIEVAL_MODE", mode);
            if store == "postgres" {
                cmd.env("MUNARIUM_DATASTORE_LOCAL_ROOT", root.path())
                    .env("MUNARIUM_DATASTORE_ARTIFACT_STORE", "file");
            }
            if *mode != "shadow" {
                cmd.env("MUNARIUM_DATASTORE_BUILDER", "enabled");
            }
            let output = cmd.output().unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{store}/{mode}: {stdout}"
            );
        }
    }
}

#[tokio::test]
#[ignore = "run by lifecycle_roles in a process with isolated settings"]
async fn lifecycle_child() {
    let pg = std::env::var("MUNARIUM_STORE").unwrap() == "postgres";
    let mode = std::env::var("MUNARIUM_RETRIEVAL_MODE").unwrap();
    let db = if pg {
        Some(ScratchDatabase::create(&std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap()).await)
    } else {
        None
    };
    let config = match &db {
        Some(db) => config(StoreKind::Postgres, Some(db.url.clone())),
        None => config(StoreKind::Memory, None),
    };
    let state = AppState::new(config).await.unwrap();
    let effective = if !pg && mode == "shadow" {
        "postgres"
    } else {
        &mode
    };
    assert_eq!(state.retrieval_mode_str(), effective);
    assert_eq!(
        state.datastore_parts().is_some(),
        pg && matches!(effective, "shadow" | "datastore")
    );
    assert_eq!(state.shadow_plane().is_some(), pg && effective == "shadow");
    if pg && effective == "datastore" {
        tokio::time::timeout(Duration::from_secs(60), async {
            while !state.datastore_readiness().admits() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("first sweep of the empty database");
        assert_eq!(state.datastore_readiness().selected_scopes(), 0);
    }
    assert_eq!(
        state.datastore_readiness().admits(),
        pg || effective != "datastore"
    );
    assert_eq!(has_builder(&state), pg && mode != "shadow");
    assert!(drain_builder(&state, Duration::from_secs(5)).await);
    assert!(!has_builder(&state));
    assert!(state.draining.load(Ordering::Acquire));
}

#[tokio::test]
async fn lifecycle_memory_restarts_with_fresh_readiness_and_registries() {
    use tower::ServiceExt;
    for _ in 0..2 {
        let state = memory_state().await;
        assert_eq!(state.interactions_tx.max_capacity(), 1024);
        assert!(state
            .idempotency
            .check("tenant", "key", "hash")
            .await
            .unwrap()
            .is_none());
        state
            .idempotency
            .store("tenant", "key", "hash", "stored")
            .await;
        for expected in [200, 503] {
            for app in [
                crate::ops::router(state.clone()),
                crate::rest::router(state.clone()),
            ] {
                let request = axum::http::Request::get("/readyz")
                    .body(axum::body::Body::empty())
                    .unwrap();
                assert_eq!(app.oneshot(request).await.unwrap().status(), expected);
            }
            state.draining.store(true, Ordering::Release);
        }
    }
}

#[tokio::test]
async fn lifecycle_stops_the_writer_even_when_a_sender_survives() {
    let state = memory_state().await;
    let sender = state.interactions_tx.clone();
    assert!(!sender.is_closed());
    drop(state);
    tokio::time::timeout(Duration::from_secs(2), sender.closed())
        .await
        .expect("a sender kept the previous instance's worker running");
}

fn interaction(tenant: &str, index: usize) -> crate::interactions::InteractionRecord {
    crate::interactions::InteractionRecord {
        captured: [false; 2],
        tenant_id: tenant.into(),
        uid: "shutdown-test".into(),
        session_id: None,
        request_id: format!("request-{index}"),
        plane: "rest",
        method: "GET /v1/collections".into(),
        route_template: None,
        runbook_ref: None,
        collection_ids: None,
        token_jti: None,
        owner: None,
        request: None,
        response: None,
        status: Some(200),
        latency_ms: 1,
    }
}

fn stop_signal() -> crate::Shutdown {
    let (sender, receiver) = tokio::sync::watch::channel(false);
    crate::Shutdown {
        sender,
        receiver,
        closing: Default::default(),
        delay: Default::default(),
    }
}

#[tokio::test]
async fn interaction_flush_persists_a_full_queue_on_stop_and_listener_failure() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: interaction flush needs PostgreSQL");
        return;
    };
    for failed in [false, true] {
        let state = AppState::new(config(StoreKind::Postgres, Some(url.clone())))
            .await
            .unwrap();
        let tenant = uuid::Uuid::new_v4().to_string();
        // The current-thread runtime cannot run the writer until we yield.
        let count = state.interactions_tx.max_capacity();
        for index in 0..count {
            state.interactions_tx.record(interaction(&tenant, index));
        }
        assert_eq!(state.interactions_tx.capacity(), 0);
        let shutdown = stop_signal();
        let mut tasks = crate::Planes::new();
        if failed {
            tasks.spawn(async { ("REST", Err("fixture failure".into())) });
        } else {
            shutdown.request();
        }
        let started = tokio::time::Instant::now();
        assert_eq!(crate::drain(&state, tasks, shutdown).await, failed);
        eprintln!(
            "Full interaction flush (failed listener {failed}) took {:?}",
            started.elapsed()
        );
        let written: i64 = sqlx::query_scalar(
            "SELECT count(DISTINCT request_id) FROM interactions WHERE tenant_id = $1",
        )
        .bind(&tenant)
        .fetch_one(state.pg_pool().unwrap())
        .await
        .unwrap();
        assert_eq!(written, count as i64);
        assert_eq!(
            state
                .metrics
                .counter_sum("munarium_interactions_dropped_total", ""),
            0
        );
    }
}

#[tokio::test]
async fn interaction_flush_bounds_a_blocked_insert_and_counts_every_unconfirmed_row() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: interaction flush needs PostgreSQL");
        return;
    };
    let state = AppState::new(config(StoreKind::Postgres, Some(url)))
        .await
        .unwrap();
    // Hold every connection in this instance's pool. No other test's
    // table or connection is locked. Let the first row leave the queue.
    let pool = state.pg_pool().unwrap();
    let mut held = Vec::new();
    for _ in 0..state.config.db_max_conns {
        held.push(pool.acquire().await.unwrap());
    }
    let tenant = uuid::Uuid::new_v4().to_string();
    let count = state.interactions_tx.max_capacity();
    state.interactions_tx.record(interaction(&tenant, count));
    // Let the writer start. The in-flight row still occupies one place
    // while it waits for a connection.
    tokio::time::timeout(Duration::from_secs(2), async {
        tokio::task::yield_now().await;
        while state.interactions_tx.capacity() != count - 1 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    for index in 0..count {
        state.interactions_tx.record(interaction(&tenant, index));
    }
    let shutdown = stop_signal();
    shutdown.request();
    let start = tokio::time::Instant::now();
    let stop = crate::drain(&state, crate::Planes::new(), shutdown);
    assert!(!tokio::time::timeout(Duration::from_secs(1), stop)
        .await
        .unwrap());
    assert!(start.elapsed() >= crate::interactions::FLUSH_LIMIT);
    let dropped = || {
        state
            .metrics
            .counter_sum("munarium_interactions_dropped_total", "")
    };
    assert_eq!(dropped(), count as u64 + 1);
    state
        .interactions_tx
        .record(interaction(&tenant, count + 1));
    assert_eq!(dropped(), count as u64 + 2);
    drop(held);
    state.interactions_tx.closed().await;
    let written: i64 = sqlx::query_scalar("SELECT count(*) FROM interactions WHERE tenant_id = $1")
        .bind(&tenant)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(written, 0);
}

#[tokio::test]
async fn interaction_flush_isolates_a_rejected_row() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: interaction flush needs PostgreSQL");
        return;
    };
    let state = AppState::new(config(StoreKind::Postgres, Some(url)))
        .await
        .unwrap();
    let tenant = uuid::Uuid::new_v4().to_string();
    for index in 0..3 {
        let mut row = interaction(&tenant, index);
        if index == 1 {
            // PostgreSQL text cannot represent an embedded NUL.
            row.uid.push('\0');
        }
        state.interactions_tx.record(row);
    }
    let shutdown = stop_signal();
    shutdown.request();
    assert!(!crate::drain(&state, crate::Planes::new(), shutdown).await);
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT request_id FROM interactions WHERE tenant_id = $1 ORDER BY request_id",
    )
    .bind(&tenant)
    .fetch_all(state.pg_pool().unwrap())
    .await
    .unwrap();
    assert_eq!(ids, ["request-0", "request-2"]);
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_interactions_insert_failures_total", ""),
        1
    );
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_interactions_dropped_total", ""),
        1
    );
}

#[tokio::test]
async fn interaction_flush_bounds_a_locked_table_after_listener_grace_expires() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: interaction flush needs PostgreSQL");
        return;
    };
    // Lock only our private database. Let a real INSERT reach PostgreSQL
    // and wait for the lock before starting the listener grace period.
    let db = ScratchDatabase::create(&url).await;
    let state = AppState::new(config(StoreKind::Postgres, Some(db.url.clone())))
        .await
        .unwrap();
    let pool = state.pg_pool().unwrap();
    let mut lock = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE interactions IN SHARE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    state.interactions_tx.record(interaction("locked", 0));
    tokio::time::timeout(Duration::from_secs(5), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT FROM pg_locks WHERE relation = 'interactions'::regclass
                AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
                AND mode = 'RowExclusiveLock' AND NOT granted)",
        )
        .fetch_one(&mut *lock)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    state.interactions_tx.record(interaction("locked", 1));
    let shutdown = stop_signal();
    shutdown.request();
    let mut tasks = crate::Planes::new();
    tasks.spawn(std::future::pending());
    let grace = Duration::from_secs(state.config.shutdown_grace_secs);
    let start = tokio::time::Instant::now();
    let stop = crate::drain(&state, tasks, shutdown);
    assert!(
        tokio::time::timeout(grace + Duration::from_millis(900), stop)
            .await
            .unwrap()
    );
    let elapsed = start.elapsed();
    assert!(elapsed >= grace + crate::interactions::FLUSH_LIMIT);
    eprintln!("Listener timeout and locked interaction flush took {elapsed:?}");
    assert_eq!(
        state
            .metrics
            .counter_sum("munarium_interactions_dropped_total", ""),
        2
    );
    lock.rollback().await.unwrap();
}

/// Each replica owns its queue and budget. Keep B inside the claiming
/// transaction after admission so we can observe the reservation while
/// stopping A. No sleep determines when a claim is inspected.
#[tokio::test]
async fn replica_stop_withdraws_only_its_own_build_wait() {
    stop_one_builder(false).await;
}

#[tokio::test]
async fn replica_drain_withdraws_only_its_own_build_wait() {
    stop_one_builder(true).await;
}

async fn stop_one_builder(drain: bool) {
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    const TENANT: &str = "build-replicas";
    const BYTES: usize = 16 << 20;
    async fn waiting(
        base: &str,
        node: &str,
    ) -> (
        ScratchDatabase,
        Arc<AppState>,
        BuildJobs,
        String,
        crate::body_budget::Reservation,
    ) {
        let db = ScratchDatabase::create(base).await;
        let mut cfg = config(StoreKind::Postgres, Some(db.url.clone()));
        cfg.instance_id = node.into();
        let state = AppState::new(cfg).await.unwrap();
        let pool = state.pg_pool().cloned().unwrap();
        let jobs = BuildJobs::new(pool.clone());
        let hold = state.memory.reserve(state.memory.limit as usize).unwrap();
        let EnqueueOutcome::Enqueued(id) = jobs
            .enqueue(
                TENANT,
                JobKind::Direct,
                JobTarget::Scope {
                    scope_kind: "collection",
                    scope_id: "missing",
                },
                serde_json::json!({}),
                "replica-test",
                None,
            )
            .await
            .unwrap()
        else {
            panic!("expected a new direct job")
        };
        let settings = BuilderSettings {
            direct_spool: Some(DirectSpoolLimits::new(2, BYTES, 1 << 25).unwrap()),
            ..SETTINGS
        };
        state
            .workers
            .register_builder(spawn_builder_with(&state, pool, settings));
        let key = JobId::parse(&id).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let p = jobs.progress(TENANT, &key).await.unwrap().unwrap();
                assert_eq!((p.job.state.as_str(), p.job.attempts), ("pending", 0));
                if p.phase.as_deref() == Some("waiting_memory") {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("builder never waited");
        (db, state, jobs, id, hold)
    }

    let (_db_a, a, jobs_a, id_a, hold_a) = waiting(&base, "replica-a").await;
    let (_db_b, b, jobs_b, id_b, hold_b) = waiting(&base, "replica-b").await;
    let mut lock = b.pg_pool().unwrap().begin().await.unwrap();
    sqlx::query("LOCK TABLE index_build_job_runs IN SHARE MODE")
        .execute(&mut *lock)
        .await
        .unwrap();
    drop(hold_b);
    tokio::time::timeout(Duration::from_secs(10), async {
        while b.memory.build_bytes.load(Ordering::Relaxed) == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("A blocked B's independent ticket");
    assert_eq!(a.memory.build_bytes.load(Ordering::Relaxed), 0);
    assert_eq!(b.memory.current.load(Ordering::Relaxed), BYTES as u64);

    if drain {
        assert!(drain_builder(&a, Duration::from_secs(3)).await);
    } else {
        // The immediate stop used on failed startup cannot rely on a drain.
        a.workers.shutdown();
    }
    assert!(!has_builder(&a));
    let key = JobId::parse(&id_a).unwrap();
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let p = jobs_a.progress(TENANT, &key).await.unwrap().unwrap();
            assert_eq!((p.job.state.as_str(), p.job.attempts), ("pending", 0));
            if p.phase.is_none() && p.last_advance_at.is_none() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("stale waiting_memory after replica stop");
    drop(hold_a);
    drop(a.memory.reserve(a.memory.limit as usize).unwrap());
    assert_eq!(b.memory.build_bytes.load(Ordering::Relaxed), BYTES as u64);
    assert!(has_builder(&b));
    lock.rollback().await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while job_state(&jobs_b, TENANT, &id_b).await.0 != "failed" {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("B never finished its missing collection job");
    assert_eq!(job_state(&jobs_b, TENANT, &id_b).await.1, 1);
    assert!(drain_builder(&b, Duration::from_secs(3)).await);
    assert_eq!(b.memory.current.load(Ordering::Relaxed), 0);
    assert_eq!(
        job_state(&jobs_a, TENANT, &id_a).await,
        ("pending".into(), 0)
    );
}

#[tokio::test]
async fn a_direct_job_waits_for_memory_without_spending_a_claim() {
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let db = ScratchDatabase::create(&base).await;
    let tenant = "tenant-build-memory";
    let state = AppState::new(config(StoreKind::Postgres, Some(db.url.clone())))
        .await
        .unwrap();
    let pool = state.pg_pool().cloned().unwrap();
    let jobs = BuildJobs::new(pool.clone());
    let EnqueueOutcome::Enqueued(id) = jobs
        .enqueue(
            tenant,
            JobKind::Direct,
            JobTarget::Scope {
                scope_kind: "collection",
                scope_id: "no-such-collection",
            },
            serde_json::json!({}),
            "memory-test",
            None,
        )
        .await
        .unwrap()
    else {
        panic!("a new job")
    };
    let hold = state.memory.reserve(state.memory.limit as usize).unwrap();
    let settings = BuilderSettings {
        direct_spool: Some(DirectSpoolLimits::new(2, 1 << 24, 1 << 25).unwrap()),
        poll_ms: 250,
        policy: ClaimPolicy::TenantFair,
        ..SETTINGS
    };
    let handle = spawn_builder_with(&state, pool.clone(), settings);
    let key = JobId::parse(&id).unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let progress = jobs.progress(tenant, &key).await.unwrap().unwrap();
        assert_eq!(progress.job.attempts, 0);
        assert_eq!(progress.job.state, "pending");
        if progress.phase.as_deref() == Some("waiting_memory") {
            break;
        }
        assert!(tokio::time::Instant::now() < deadline, "no wait reason");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // A different job becomes the tenant's next candidate. The builder
    // must withdraw the old wait before starting a new one.
    let other = enqueue(&jobs, tenant, "older-rebuild").await;
    sqlx::query("UPDATE index_build_jobs SET created_at = now() - interval '1 hour' WHERE tenant_id = $1 AND job_id = $2")
        .bind(tenant).bind(&other).execute(&pool).await.unwrap();
    loop {
        let (other_state, _) = job_state(&jobs, tenant, &other).await;
        if other_state == "failed"
            && state
                .metrics
                .counter_sum("munarium_direct_build_memory_waits_total", "")
                >= 2
        {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "second wait did not start"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let cleared_on_switch: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM index_build_job_events
          WHERE tenant_id = $1 AND job_id = $2 AND kind = 'progress'
            AND to_state = 'pending' AND job_generation = 0 AND progress_phase IS NULL)",
    )
    .bind(tenant)
    .bind(&id)
    .fetch_one(&pool)
    .await
    .unwrap();
    state.draining.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(3), handle.task)
        .await
        .unwrap()
        .unwrap();
    let progress = jobs.progress(tenant, &key).await.unwrap().unwrap();
    assert_eq!(
        (progress.job.state.as_str(), progress.job.attempts),
        ("pending", 0)
    );
    assert_eq!((cleared_on_switch, progress.phase), (true, None));
    assert!(progress.last_advance_at.is_none());
    drop(hold);
    drop(state.memory.reserve(state.memory.limit as usize).unwrap());
    state.draining.store(false, Ordering::Release);
    let handle = spawn_builder_with(&state, pool.clone(), settings);
    // A missing collection now fails through the normal execution path.
    loop {
        let (status, attempts) = job_state(&jobs, tenant, &id).await;
        if status == "failed" {
            assert_eq!(attempts, 1);
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "no claim after release"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    state.draining.store(true, Ordering::Release);
    tokio::time::timeout(Duration::from_secs(3), handle.task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
    drop(state);
    pool.close().await;
}

/// Use a fresh process per setting. Other tests read the environment too.
#[tokio::test]
async fn direct_builder_startup_checks_the_process_share() {
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    const HALF: u64 = 8 << 20;
    const CHILD: &str = "DIRECT_BUILDER_TEST_BYTES";
    let Ok(input) = std::env::var(CHILD) else {
        let staging = tempfile::tempdir().unwrap();
        for bytes in [HALF - 1, HALF, HALF + 1] {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "datastore_jobs::drain_tests::direct_builder_startup_checks_the_process_share",
                    "--nocapture",
                ])
                .env(CHILD, bytes.to_string())
                .env("MUNARIUM_DATASTORE_BUILDER", "enabled")
                .env("MUNARIUM_DATASTORE_STAGING_ROOT", staging.path())
                .env("MUNARIUM_DATASTORE_DIRECT_SPOOL", "enabled")
                .env(
                    "MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES",
                    bytes.to_string(),
                )
                .env("MUNARIUM_REQUEST_MEMORY_BYTES", (2 * HALF + 1).to_string())
                .status()
                .unwrap();
            assert!(status.success(), "preparation bytes {bytes}");
        }
        return;
    };
    let db = ScratchDatabase::create(&base).await;
    let start = AppState::new(config(StoreKind::Postgres, Some(db.url.clone()))).await;
    if input.parse::<u64>().unwrap() > HALF {
        let Err(KernelError::InvalidInput(message)) = start else {
            panic!("expected startup refusal");
        };
        assert!(message.contains("MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES=8388609"));
        assert!(message.contains("MUNARIUM_REQUEST_MEMORY_BYTES=16777217"));
        println!("invalid input: {message}");
    } else {
        let state = start.unwrap();
        assert!(has_builder(&state));
        assert_eq!(state.spool_limits().unwrap().1.to_string(), input);
        println!("builder started with {input} preparation bytes");
        assert!(drain_builder(&state, Duration::from_secs(3)).await);
        state.pg_pool().unwrap().close().await;
    }
}

/// Run one arm per fresh test process so the OS high-water mark belongs
/// to just that arm. Both arms build the same generated, uncached corpus.
#[tokio::test]
#[ignore = "manual direct build comparison on a disposable PostgreSQL database"]
async fn compare_direct_preparation_limits() {
    let slots: usize = std::env::var("DIRECT_TEST_SLOTS").unwrap().parse().unwrap();
    assert!(matches!(slots, 2 | 8));
    direct_trial(Trial::Compare(slots)).await;
}

#[tokio::test]
async fn seal_space_shortfall_is_visible_in_the_failed_job_and_metrics() {
    if std::env::var("MUNARIUM_TEST_DATABASE_URL").is_err() {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    }
    direct_trial(Trial::Short).await;
}

#[tokio::test]
async fn spool_modes_converge_on_the_same_direct_version() {
    if std::env::var("MUNARIUM_TEST_DATABASE_URL").is_err() {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    }
    direct_trial(Trial::Replay).await;
}

enum Trial {
    Compare(usize),
    Short,
    Replay,
}

async fn direct_trial(trial: Trial) {
    use munarium_retrieval::mirror::{LocalStoreFactory, MirrorContext, VectorPolicy};
    let db = ScratchDatabase::create(&std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap()).await;
    let tenant = "direct-comparison";
    let state = AppState::new(config(StoreKind::Postgres, Some(db.url.clone())))
        .await
        .unwrap();
    let pool = state.pg_pool().cloned().unwrap();
    let retrieval = state.retrieval_for(tenant).unwrap();
    let col = retrieval
        .ensure_collection("trial", "para", 0, &[], None)
        .await
        .unwrap();
    let short = matches!(trial, Trial::Short);
    let (slots, count) = match trial {
        Trial::Compare(slots) => (slots, 64),
        Trial::Short => (2, 1),
        Trial::Replay => (2, 3),
    };
    let mut bytes = 0;
    for i in 0..count {
        let text = format!("Station {i} recorded the morning tide by the old quay. The harbour office archived the reading.\n\n").repeat(1024);
        bytes += text.len();
        let (source, _, _) = retrieval
            .put_source(
                "",
                "text/plain",
                &format!("trial/{i}.txt"),
                None,
                text.as_bytes(),
            )
            .await
            .unwrap();
        retrieval.bind_source(&col.id, &source, None).await.unwrap();
    }
    let jobs = BuildJobs::new(pool.clone());
    jobs.enqueue(
        tenant,
        JobKind::Direct,
        JobTarget::Scope {
            scope_kind: "collection",
            scope_id: &col.id,
        },
        serde_json::json!({"max_chars": 2000}),
        "trial",
        None,
    )
    .await
    .unwrap();
    let artifacts = tempfile::tempdir().unwrap();
    let staging = tempfile::tempdir().unwrap();
    let node = "local-trial";
    let spool = if short {
        DirectSpoolLimits::new(2, 1 << 20, 1 << 24)
            .unwrap()
            .with_seal_bytes(u64::MAX)
            .unwrap()
    } else {
        DirectSpoolLimits::new(slots, slots * (128 << 20), 8 << 30).unwrap()
    };
    let start = std::time::Instant::now();
    let mut reservation = None;
    let job = jobs
        .claim_next_with_memory(node, 600, MAX_JOB_ATTEMPTS, ClaimPolicy::Fifo, |_, _, _| {
            reservation = state
                .memory
                .queue_build(spool.bounds().1 as u64)
                .try_reserve();
            reservation.is_some()
        })
        .await
        .unwrap()
        .expect("set MUNARIUM_REQUEST_MEMORY_BYTES to at least 2147483648");
    let guard = Arc::new(DirectAttempt {
        _reservation: reservation.unwrap(),
        metrics: state.metrics.clone(),
        short: false.into(),
    });
    let ctx = MirrorContext {
        part_passages: None,
        catalog: munarium_store_pg::artifacts::ArtifactCatalog::new(pool.clone(), tenant),
        attempts: munarium_store_pg::attempts::BuildAttempts::new(pool.clone(), tenant),
        stores: Arc::new(LocalStoreFactory::new(artifacts.path())),
        node_id: node.into(),
        staging_root: staging.path().to_owned(),
        artifact_prefix: "v1".into(),
        tenant_path_hash: "t0000".into(),
        faults: None,
        observer: None,
        vector_policy: VectorPolicy {
            approx_threshold: None,
            ..Default::default()
        },
        job_fence: Some(JobFence::of_claim(&job, node)),
        job_signal: Some(JobSignal::new()),
        publication_damage: None,
    };
    let result =
        execute_direct_job(&state, &job, &col.id, &ctx, Some((spool, guard.clone()))).await;
    let elapsed = start.elapsed();
    let reported = guard.short.load(Ordering::Acquire);
    drop(guard);
    assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
    assert_eq!(reported, short);
    if short {
        assert!(result.is_err());
        settle_attempt(
            &jobs,
            &job,
            ctx.job_fence.as_ref().unwrap(),
            ctx.job_signal.as_ref().unwrap(),
            result,
            reported,
        )
        .await
        .unwrap();
        let failed = jobs.get(tenant, &job.job_id).await.unwrap().unwrap();
        assert_eq!(failed.state, "failed");
        assert_eq!(failed.error_code.as_deref(), Some("staging_space"));
        assert_eq!(
            state
                .metrics
                .counter_sum("munarium_direct_build_space_stops_total", ""),
            1
        );
    } else {
        let result = result.unwrap();
        assert_eq!(result["committed"], true);
        // Replay the same snapshot after its initial commit. Every mode
        // must converge on the existing version without a second commit.
        if matches!(trial, Trial::Replay) {
            let id = result["index_version_id"].as_str().unwrap();
            assert!(id.starts_with("idx2-"));
            for mode in [None, Some("off"), Some("enabled")] {
                let machine = crate::sizing::Builder::new(&state.memory);
                let limits = crate::config::direct_spool_from_lookup(machine, |key| {
                    match key {
                        "MUNARIUM_DATASTORE_DIRECT_SPOOL" => mode,
                        "MUNARIUM_DATASTORE_DIRECT_SPOOL_BYTES" => Some("16777216"),
                        _ => None,
                    }
                    .map(String::from)
                    .ok_or(std::env::VarError::NotPresent)
                })
                .unwrap();
                assert_eq!(limits.is_some(), mode == Some("enabled"));
                let attempt = limits.map(|limits| {
                    let held = state
                        .memory
                        .queue_build(limits.bounds().1 as u64)
                        .try_reserve()
                        .unwrap();
                    (
                        limits,
                        Arc::new(DirectAttempt {
                            _reservation: held,
                            metrics: state.metrics.clone(),
                            short: false.into(),
                        }),
                    )
                });
                let replay = execute_direct_job(&state, &job, &col.id, &ctx, attempt)
                    .await
                    .unwrap();
                assert_eq!(replay["index_version_id"], id);
                assert_eq!(replay["committed"], false);
                assert_eq!(state.memory.current.load(Ordering::Relaxed), 0);
                println!("spool={} id={id} committed=false", mode.unwrap_or("unset"));
            }
        }
        println!(
            "slots={slots} input_bytes={bytes} build_ms={} result={result}",
            elapsed.as_millis()
        );
    }
    drop(state);
    pool.close().await;
}

/// Exercise the real spool and process reservation together. The checkpoint
/// runs with one completed source, a live spool and the second source ready.
#[tokio::test]
async fn stopped_preparation_returns_the_reservation_and_the_spool() {
    use crate::state::DirectSpoolLimits as PgLimits;
    let Ok(base) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let db = ScratchDatabase::create(&base).await;
    let tenant = "build-reservation";
    let state = AppState::new(config(StoreKind::Postgres, Some(db.url.clone())))
        .await
        .unwrap();
    let pool = state.pg_pool().cloned().unwrap();
    let jobs = BuildJobs::new(pool.clone());
    let retrieval = state.retrieval_for(tenant).unwrap();
    let staging = tempfile::tempdir().unwrap();
    let root = staging.path().join("direct-spool-v1");
    const BYTES: usize = 4 << 20;
    for case in ["cancel", "lost", "fail", "panic"] {
        let col = retrieval
            .ensure_collection(case, "para", 0, &[], None)
            .await
            .unwrap();
        for i in 0..2 {
            let (source, _, _) = retrieval
                .put_source(
                    "",
                    "text/plain",
                    &format!("{case}-{i}.txt"),
                    None,
                    b"The quay.",
                )
                .await
                .unwrap();
            retrieval.bind_source(&col.id, &source, None).await.unwrap();
        }
        jobs.enqueue(
            tenant,
            JobKind::Direct,
            JobTarget::Scope {
                scope_kind: "collection",
                scope_id: &col.id,
            },
            serde_json::json!({}),
            "test",
            None,
        )
        .await
        .unwrap();
        let job = jobs
            .claim_next("builder", 600, MAX_JOB_ATTEMPTS, ClaimPolicy::Fifo)
            .await
            .unwrap()
            .unwrap();
        let fence = JobFence::of_claim(&job, "builder");
        let guard = Arc::new(DirectAttempt {
            _reservation: state
                .memory
                .queue_build(BYTES as u64)
                .try_reserve()
                .unwrap(),
            metrics: state.metrics.clone(),
            short: false.into(),
        });
        let pg = retrieval.reference().clone().with_direct_guard(guard);
        let stop = munarium_extract::Cancellation::new();
        let dir = staging.path().to_owned();
        let queue = jobs.clone();
        let memory = state.memory.clone();
        let reached = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let second = reached.clone();
        let run = tokio::spawn(async move {
            let result = pg
                .extract_collection_spooled(
                    &col.id,
                    400,
                    dir.clone(),
                    PgLimits::new(1, BYTES, 1 << 20).unwrap(),
                    &fence,
                    &stop,
                    |done, _| {
                        let queue = &queue;
                        let stop = &stop;
                        let fence = &fence;
                        let memory = &memory;
                        let second = &second;
                        let dir = &dir;
                        async move {
                            if done != 1 {
                                return Ok(());
                            }
                            assert_eq!(memory.build_bytes.load(Ordering::Relaxed), BYTES as u64);
                            assert!(std::fs::read_dir(dir.join("direct-spool-v1"))
                                .unwrap()
                                .any(|e| e.unwrap().path().join("chunks").is_file()));
                            second.store(true, Ordering::Release);
                            match case {
                                "cancel" => {
                                    assert!(queue.cancel(tenant, &fence.job_id).await?);
                                    stop.cancel();
                                }
                                "lost" => {
                                    assert!(queue.release_fenced(fence).await?);
                                    let replacement = queue
                                        .claim_next(
                                            "other",
                                            600,
                                            MAX_JOB_ATTEMPTS,
                                            ClaimPolicy::Fifo,
                                        )
                                        .await?
                                        .unwrap();
                                    assert_eq!(replacement.attempts, 2);
                                    assert!(!queue.is_current(fence).await?);
                                    return Err(fence.stale());
                                }
                                "fail" => {
                                    return Err(KernelError::Storage("test write failure".into()))
                                }
                                "panic" => panic!("test interruption"),
                                _ => unreachable!(),
                            }
                            Ok(())
                        }
                    },
                )
                .await;
            result.map(|_| ())
        })
        .await;
        assert!(reached.load(Ordering::Acquire));
        if case == "panic" {
            assert!(run.unwrap_err().is_panic());
        } else {
            assert!(run.unwrap().is_err(), "{case}");
        }
        assert_eq!(state.memory.current.load(Ordering::Relaxed), 0, "{case}");
        assert!(
            std::fs::read_dir(&root)
                .unwrap()
                .all(|e| !e.unwrap().path().is_dir()),
            "{case}"
        );
        jobs.cancel(tenant, &job.job_id).await.unwrap();
    }
    drop(state);
    pool.close().await;
}
