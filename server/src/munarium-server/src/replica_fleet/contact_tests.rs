// SPDX-License-Identifier: Apache-2.0
//! Several replicas on one real PostgreSQL: any number of them, one that
//! disappears, loses the database, returns, stops in order or joins while a
//! change is made. Skipped without `MUNARIUM_TEST_DATABASE_URL`.
use super::pg_tests::expire;
use super::*;
use crate::config::{AuthMode, StaticRole};
use crate::quota_tests::{fresh_window, isolated_database, minute, put_source, request, set_bytes};
use munarium_store_pg::document_defaults::adoption;
use munarium_store_pg::upkeep;
use serde_json::{json, Value};
use sqlx::PgPool;

/// Longer than any change waits for a replica.
const GONE: i64 = UNCONFIRMED_SECS + 1;

/// A replica that is not yet known to the others. Every one is configured
/// for a single Server, as if the number had been raised without a restart.
async fn server(url: &str, tenant: &str) -> Arc<AppState> {
    let auth = AuthMode::Static(vec![
        ("writer".into(), tenant.into(), StaticRole::Rw),
        ("operator".into(), tenant.into(), StaticRole::Mgmt),
        ("other".into(), format!("other-{tenant}"), StaticRole::Ro),
    ]);
    let mut config =
        crate::providers_api::usage_tests::test_config(Some(url.to_owned()), auth, false);
    config.source_store = crate::config::SourceStoreConfig::Pg;
    config.ops_addr = String::new();
    let state = AppState::new(config).await.unwrap();
    state.fleet.set_environment(tenant);
    state
}

fn operators() -> String {
    crate::state::request_hash(b"operator")
}

async fn with_operator(url: &str, tenant: &str) -> Arc<AppState> {
    let state = server(url, tenant).await;
    crate::quotas::initialize(&state, &operators())
        .await
        .unwrap();
    state
}

async fn without_operator(url: &str, tenant: &str) -> Arc<AppState> {
    let state = server(url, tenant).await;
    crate::quotas::initialize(&state, "").await.unwrap();
    state
}

fn tenant() -> String {
    format!("contact-{}", uuid::Uuid::new_v4().simple())
}

async fn set(state: &Arc<AppState>, body: Value) -> (u16, String) {
    let router = crate::rest::router(state.clone());
    let (code, _, reply) = request(&router, "PUT", "/v1/quotas", "operator", body).await;
    (code.as_u16(), reply.to_string())
}

/// A counted request of the tenant.
async fn call(state: &Arc<AppState>, key: &str) -> u16 {
    let router = crate::rest::router(state.clone());
    request(&router, "GET", "/v1/limits", key, Value::Null)
        .await
        .0
        .as_u16()
}

/// Why the larger document defaults must wait. A new database has them, which
/// is a reason of its own.
async fn defaults_refusals(pool: &PgPool, environment: &str, expected: u32) -> Value {
    let proposal = adoption::Proposal {
        workers: false,
        expected,
        environment: environment.into(),
        cache_growth: 0,
        cache_read_bytes: 1,
    };
    let review = adoption::preview(pool, &proposal).await.unwrap();
    let mut refusals = review.effect()["refusals"].clone();
    let reasons = refusals.as_array_mut().unwrap();
    reasons.retain(|reason| reason != "already adopted");
    refusals
}

#[tokio::test]
async fn more_replicas_than_configured_do_not_hold_back_a_change() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = tenant();
    let mut all = Vec::new();
    for _ in 0..3 {
        all.push(with_operator(&url, &tenant).await);
    }
    let pool = all[0].pg_pool().unwrap();
    assert!(all.iter().all(|s| s.config.replica_count == 1));
    for (i, state) in all.iter().enumerate() {
        let (code, reply) = set(state, minute(100, i as i64)).await;
        assert_eq!(code, 200, "{reply}");
        assert_eq!(vocabulary_obstacle(state, pool).await.unwrap(), None);
    }
    assert_eq!(defaults_refusals(pool, &tenant, 3).await, json!([]));
    // The number that the operator states is still compared.
    assert_ne!(defaults_refusals(pool, &tenant, 2).await, json!([]));
    // One stops in order and the change needs no wait.
    sign_off(&all[2]).await;
    let (code, reply) = set(&all[0], minute(100, 3)).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(defaults_refusals(pool, &tenant, 2).await, json!([]));
}

#[tokio::test]
async fn a_silent_replica_holds_back_changes_until_it_returns_or_is_confirmed() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = tenant();
    let a = with_operator(&url, &tenant).await;
    let b = with_operator(&url, &tenant).await;
    let pool = a.pg_pool().unwrap();
    let id = b.fleet.replica_id.clone();
    expire(pool, &tenant, &b, 1).await;
    beat(&a).await.unwrap();
    let (code, reply) = set(&a, minute(100, 0)).await;
    assert_eq!(code, 400);
    assert!(reply.contains(&id), "{reply}");
    let obstacle = vocabulary_obstacle(&a, pool).await.unwrap().unwrap();
    assert!(obstacle.contains(&id), "{obstacle}");
    let refusals = defaults_refusals(pool, &tenant, 1).await.to_string();
    assert!(refusals.contains(&id), "{refusals}");

    beat(&b).await.unwrap();
    assert_eq!(set(&a, minute(100, 0)).await.0, 200);

    // It was interrupted: an operator confirms, by name and on the record.
    let command = |line: String| {
        let (pool, tenant) = (pool.clone(), tenant.clone());
        let args: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        async move { operator::execute(&pool, &tenant, &args).await }
    };
    let confirm = format!("confirm-stopped {id} --actor night-shift");
    let (code, reply) = command(confirm.clone()).await.unwrap();
    assert_eq!(
        (code, &reply["reason"]),
        (EXIT_REFUSED, &json!("replica_live"))
    );
    expire(pool, &tenant, &b, 1).await;
    let (_, status) = command("status".into()).await.unwrap();
    assert_eq!(status["live"][0]["replica_id"], a.fleet.replica_id.as_str());
    assert_eq!(status["unconfirmed"][0]["replica_id"], id.as_str());
    let (code, reply) = command(confirm.clone()).await.unwrap();
    assert_eq!((code, &reply["result"]), (0, &json!("confirmed")));
    let record: (String, String, String, bool) = sqlx::query_as(
        "SELECT confirmed_by, replica_id, environment_id, last_seen_at < confirmed_at
           FROM server_replica_confirmations",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(
        record,
        ("night-shift".into(), id.clone(), tenant.clone(), true)
    );
    let (code, reply) = command(confirm).await.unwrap();
    assert_eq!(
        (code, &reply["reason"]),
        (EXIT_REFUSED, &json!("replica_unknown"))
    );
    assert_eq!(set(&a, minute(100, 1)).await.0, 200);
    for bad in [
        String::new(),
        "status --actor x".into(),
        format!("confirm-stopped {id}"),
        "confirm-stopped --actor x".into(),
        format!("confirm-stopped {id} --actor x --force yes"),
    ] {
        assert!(command(bad.clone()).await.is_err(), "{bad}");
    }
}

/// Replica B has lost the heartbeat for so long that the others made a
/// change without it. It counts all the same and keeps counting after the
/// heartbeat returned, because its setting is missing.
#[tokio::test]
async fn a_replica_out_of_contact_counts_requests_it_has_no_setting_for() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = tenant();
    let a = with_operator(&url, &tenant).await;
    let b = without_operator(&url, &tenant).await;
    let pool = a.pg_pool().unwrap();
    assert!(b.fleet.in_contact());
    let (code, reply) = set(&a, minute(1, 0)).await;
    assert_eq!(code, 400);
    assert!(reply.contains(&b.fleet.replica_id), "{reply}");

    // 44 seconds after the last heartbeat it is still known, later not.
    b.fleet
        .age_contact(Duration::from_secs(HEARTBEAT_TTL_SECS as u64 - 5));
    assert!(b.fleet.in_contact());
    b.fleet.age_contact(Duration::from_secs(GONE as u64));
    assert!(!b.fleet.in_contact());
    expire(pool, &tenant, &b, GONE).await;
    fresh_window(&a, 10).await;
    let (code, reply) = set(&a, minute(1, 0)).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(call(&b, "writer").await, 200);
    assert_eq!(call(&b, "writer").await, 429);
    assert_eq!(call(&b, "other").await, 200);

    beat(&b).await.unwrap();
    assert!(!b.fleet.in_contact());
    assert_eq!(call(&b, "writer").await, 429);
    beat(&b).await.unwrap();
    let report = crate::scale_diagnostics::op_scale_report(&a, &tenant).await;
    assert_eq!(
        report.replica_membership.quota_setting_missing,
        std::slice::from_ref(&b.fleet.replica_id)
    );
    // Without the quota nothing is missing any more.
    let clear = json!({"quota":"requests_per_minute","clear":true,"revision":1});
    let (code, reply) = set(&a, clear).await;
    assert_eq!(code, 200, "{reply}");
    beat(&b).await.unwrap();
    assert!(b.fleet.in_contact());

    // Without the database nobody knows whether the tenant has a quota.
    b.fleet.age_contact(Duration::from_secs(GONE as u64));
    b.pg_pool().unwrap().close().await;
    let refused = b.quotas.charge(&b, &tenant, "").await;
    assert!(
        matches!(refused, Err(crate::quotas::Refusal::Failure(_))),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_replica_out_of_contact_counts_daily_and_stored_bytes() {
    use crate::quotas::{DAY, STORED};
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = tenant();
    let a = with_operator(&url, &tenant).await;
    let b = without_operator(&url, &tenant).await;
    let pool = a.pg_pool().unwrap();
    b.fleet.age_contact(Duration::from_secs(GONE as u64));
    expire(pool, &tenant, &b, GONE).await;
    let (on_a, on_b) = (
        crate::rest::router(a.clone()),
        crate::rest::router(b.clone()),
    );

    // A write on B is under way while A sets the quota.
    let (more, rest) = tokio::sync::mpsc::channel::<std::io::Result<&'static str>>(1);
    let body = axum::body::Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rest));
    let upload = axum::http::Request::put("/v1/sources")
        .header("authorization", "Bearer writer")
        .header("x-munarium-uid", "writer")
        .header("content-type", "text/plain")
        .header("x-filename", "first.txt")
        .body(body)
        .unwrap();
    let running = tokio::spawn(tower::ServiceExt::oneshot(on_b.clone(), upload));
    more.send(Ok("abc")).await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while sqlx::query_scalar::<_, i64>("SELECT count(*) FROM quota_holds")
            .fetch_one(pool)
            .await
            .unwrap()
            == 0
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the running upload holds its bytes");
    let stored = json!({"quota":STORED,"value":8,"revision":0});
    let (code, reply) = set(&a, stored).await;
    assert_eq!(code, 400);
    assert!(reply.contains("active uploads"), "{reply}");
    more.send(Ok("d")).await.unwrap();
    drop(more);
    assert_eq!(running.await.unwrap().unwrap().status(), 200);

    beat(&a).await.unwrap();
    set_bytes(&on_a, STORED, 8, 0).await;
    set_bytes(&on_a, DAY, 11, 0).await;
    let used = |name| crate::quotas::usage(&a, &tenant, None, name);
    assert_eq!(used(STORED).await.unwrap().used, 4);
    assert_eq!(used(DAY).await.unwrap().used, 4);
    // Both byte quotas count and refuse on B.
    let (code, reply) = put_source(&on_b, "second.txt", None, &["efgh"]).await;
    assert_eq!(code, 200, "{reply}");
    assert_eq!(used(STORED).await.unwrap().used, 8);
    assert_eq!(used(DAY).await.unwrap().used, 8);
    let (code, problem) = put_source(&on_b, "third.txt", None, &["i"]).await;
    assert_eq!((code.as_u16(), &problem["quota"]), (429, &json!(STORED)));
    set_bytes(&on_a, STORED, 100, 1).await;
    let (code, problem) = put_source(&on_b, "third.txt", Some(4), &["ijkl"]).await;
    assert_eq!((code.as_u16(), &problem["quota"]), (429, &json!(DAY)));
}

/// The database lost the heartbeat, as after a failover to a standby that was
/// behind. The replica itself noticed no gap.
#[tokio::test]
async fn a_replica_whose_heartbeat_disappeared_checks_again() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = tenant();
    let a = with_operator(&url, &tenant).await;
    let b = without_operator(&url, &tenant).await;
    beat(&b).await.unwrap();
    assert!(b.fleet.in_contact());
    sign_off(&b).await;
    assert_eq!(set(&a, minute(100, 0)).await.0, 200);
    beat(&b).await.unwrap();
    assert!(!b.fleet.in_contact());
}

/// The change has read the fleet and is not committed when a replica without
/// the setting joins. Without the lock the replica finds no quota and starts.
#[tokio::test]
async fn a_replica_that_joins_during_a_change_waits_for_it() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = tenant();
    let a = with_operator(&url, &tenant).await;
    let pool = a.pg_pool().unwrap();
    let joining = server(&url, &tenant).await;
    // The record of the change is its last statement: stop it there.
    let mut hold = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE quota_changes IN SHARE MODE")
        .execute(&mut *hold)
        .await
        .unwrap();
    let change = tokio::spawn({
        let a = a.clone();
        async move { set(&a, minute(100, 0)).await }
    });
    wait_for(pool, "relation").await;
    let start = tokio::spawn({
        let joining = joining.clone();
        async move { crate::quotas::initialize(&joining, "").await }
    });
    wait_for(pool, "advisory").await;
    assert!(!start.is_finished());
    hold.rollback().await.unwrap();
    let (code, reply) = change.await.unwrap();
    assert_eq!(code, 200, "{reply}");
    assert!(start.await.unwrap().is_err());

    // The other order: the replica has joined and the change sees it.
    let clear = json!({"quota":"requests_per_minute","clear":true,"revision":1});
    assert_eq!(set(&a, clear).await.0, 200);
    let joined = server(&url, &tenant).await;
    crate::quotas::initialize(&joined, "").await.unwrap();
    assert_eq!(set(&a, minute(100, 2)).await.0, 400);
}

/// A statement of this database waits for a lock of this type.
async fn wait_for(pool: &PgPool, kind: &str) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS(SELECT 1 FROM pg_stat_activity
              WHERE datname=current_database() AND wait_event_type='Lock' AND wait_event=$1)",
        )
        .bind(kind)
        .fetch_one(pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("nothing waits for {kind}"));
}

/// A start that is refused, and tried again by the platform, must not keep a
/// live heartbeat that holds back the change which would let it start.
#[tokio::test]
async fn only_a_replica_that_served_stays_known_after_a_failed_start() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = tenant();
    let a = with_operator(&url, &tenant).await;
    let pool = a.pg_pool().unwrap();
    let occupied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let grpc = Some(occupied.local_addr().unwrap());
    let listeners = crate::lifecycle::tests::listeners();
    let served = server(&url, &tenant).await;
    assert!(listeners.run(&served, grpc, None).await.is_err());
    let known = known_replicas(pool, &tenant).await.unwrap();
    assert!(known
        .live
        .iter()
        .any(|r| r.replica_id == served.fleet.replica_id));
    sign_off(&served).await;

    assert_eq!(set(&a, minute(100, 0)).await.0, 200);
    let refused = server(&url, &tenant).await;
    let error = listeners.run(&refused, None, None).await.unwrap_err();
    assert!(error.contains("clear active quotas"), "{error}");
    let known = known_replicas(pool, &tenant).await.unwrap();
    assert_eq!(known.live.len(), 1);
    assert!(known.unconfirmed.is_empty());
    assert_eq!(set(&a, minute(100, 1)).await.0, 200);
}

async fn beat_soon(state: &AppState) {
    tokio::time::timeout(Duration::from_secs(30), beat(state))
        .await
        .expect("the heartbeat waited for another connection")
        .unwrap();
}

#[tokio::test]
async fn requests_that_hold_every_connection_do_not_stop_the_heartbeat() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let state = server(&url, &tenant()).await;
    beat(&state).await.unwrap();
    let pool = state.pg_pool().unwrap();
    let mut held = Vec::new();
    for _ in 0..pool.options().get_max_connections() {
        held.push(pool.acquire().await.unwrap());
    }
    let seen = "SELECT last_seen_at FROM server_replica_heartbeats";
    let before: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(seen)
        .fetch_one(&mut *held[0])
        .await
        .unwrap();
    beat_soon(&state).await;
    let after: chrono::DateTime<chrono::Utc> = sqlx::query_scalar(seen)
        .fetch_one(&mut *held[0])
        .await
        .unwrap();
    assert!(after > before);

    // One user of the reserved connection cannot keep it from the next, and
    // an interrupted connection is replaced.
    let upkeep = state.upkeep_pool().unwrap();
    assert_eq!(upkeep.options().get_max_connections(), 1);
    let slow = upkeep::execute(upkeep, sqlx::query("SELECT pg_sleep(600)"));
    assert!(slow.await.is_err());
    beat_soon(&state).await;
    let cancelled = upkeep::execute(upkeep, sqlx::query("SELECT pg_sleep(600)"));
    assert!(tokio::time::timeout(Duration::from_millis(200), cancelled)
        .await
        .is_err());
    beat_soon(&state).await;
    let ended: i64 = sqlx::query_scalar(
        "SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity
          WHERE datname=current_database() AND query LIKE 'DELETE FROM server_replica_heartbeats%'",
    )
    .fetch_one(&mut *held[0])
    .await
    .unwrap();
    assert_eq!(ended, 1);
    beat_soon(&state).await;
}
