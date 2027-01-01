// SPDX-License-Identifier: Apache-2.0
//! Work through a transaction pooler. `MUNARIUM_TEST_POOLER_URL` is a PgBouncer
//! in transaction mode in front of `MUNARIUM_TEST_DATABASE_URL`, with fewer
//! sessions than the 16 clients of this test.
use munarium_core::storage::{NewClaim, StorageBackend};
use munarium_store_pg::{run_leases, PgStore};

fn addresses() -> Option<(String, String)> {
    let read = |name| std::env::var(name).ok();
    let found = read("MUNARIUM_TEST_POOLER_URL").zip(read("MUNARIUM_TEST_DATABASE_URL"));
    if found.is_none() {
        eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_POOLER_URL and its database");
    }
    found
}

/// Clients share the sessions of PostgreSQL. Each transaction can get another
/// one, with the prepared statements of other clients.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sixteen_clients_write_through_fewer_sessions() {
    let Some((pooler, direct)) = addresses() else {
        return;
    };
    let tenant = format!("pooler-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect_through_pooler(&pooler, &direct, &tenant, 16)
        .await
        .unwrap();
    let version = store.create_version(None, None).await.unwrap();
    let mut clients = Vec::new();
    for client in 0..16 {
        let (store, tenant, version) = (store.clone(), tenant.clone(), version.clone());
        clients.push(tokio::spawn(async move {
            let run = format!("run-{client}");
            sqlx::query(
                "INSERT INTO runbook_runs (tenant_id, id, runbook_ref, state)
                 VALUES ($1, $2, 'pooler@1', 'running')",
            )
            .bind(&tenant)
            .bind(&run)
            .execute(store.pool())
            .await
            .unwrap();
            let mut tx = store.pool().begin().await.unwrap();
            let lease = run_leases::start(&mut tx, &tenant, &run, "pooler")
                .await
                .unwrap();
            tx.commit().await.unwrap();
            for turn in 0..10 {
                let claim = NewClaim::fact("pooler", &format!("{client}-{turn}"), "written");
                let (mut tx, _) = store
                    .append_claims_uncommitted(&version, vec![claim], None)
                    .await
                    .unwrap();
                lease.hold(&mut tx).await.unwrap();
                tx.commit().await.unwrap();
                let kept = run_leases::renew(store.pool(), &[lease.token])
                    .await
                    .unwrap();
                assert_eq!(kept, [lease.token]);
            }
            let taken = run_leases::take_over(store.pool(), &tenant, &run, "other")
                .await
                .unwrap();
            assert!(taken.is_none(), "the lease of a live client is kept");
            lease.release(store.pool()).await.unwrap();
            let session: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(store.pool())
                .await
                .unwrap();
            session
        }));
    }
    let mut sessions = std::collections::HashSet::new();
    for client in clients {
        sessions.insert(client.await.unwrap());
    }
    assert!(sessions.len() < 16, "each client had a session of its own");
    assert_eq!(store.head(&version).await.unwrap(), 160);
}

#[tokio::test]
async fn a_pooler_without_the_direct_address_is_named_in_the_error() {
    let Some((pooler, _)) = addresses() else {
        return;
    };
    let Err(error) = PgStore::connect(&pooler, "pooler").await else {
        panic!("PgBouncer has to refuse extra_float_digits in this test");
    };
    assert!(
        error.to_string().contains("MUNARIUM_DATABASE_DIRECT_URL"),
        "{error}"
    );
}

/// The role of the database container has neither value that a pooler needs.
#[tokio::test]
async fn a_role_without_the_needed_values_is_refused() {
    let Ok(direct) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: requires MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let Err(error) = PgStore::connect_through_pooler(&direct, &direct, "pooler", 2).await else {
        panic!("the role lacks plan_cache_mode");
    };
    let error = error.to_string();
    assert!(error.contains("plan_cache_mode"), "{error}");
    assert!(
        error.contains("idle_in_transaction_session_timeout"),
        "{error}"
    );
}
