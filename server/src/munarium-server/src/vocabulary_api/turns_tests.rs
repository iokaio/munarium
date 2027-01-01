// SPDX-License-Identifier: Apache-2.0
//! Each test has its own database, because a Server takes the work of all
//! tenants in it.
use super::turns::{places, serve, take};
use crate::state::AppState;
use sqlx::PgPool;
use std::{collections::BTreeSet, sync::Arc, time::Duration};

/// A tenant with one collection that is due for a vocabulary. Its source does
/// not exist, so the generation ends without a model.
async fn tenant(state: &Arc<AppState>, name: &str, bound: bool) {
    let collection = state
        .retrieval_for(name)
        .unwrap()
        .ensure_collection("manuals", "text@1", 1, &["manuals".into()], None)
        .await
        .unwrap();
    if bound {
        sqlx::query(
            "INSERT INTO collection_sources (tenant_id, collection_id, source_id, bound_at)
             VALUES ($1, $2, 'absent', now() - interval '2 minutes')",
        )
        .bind(name)
        .bind(&collection.id)
        .execute(state.pg_pool().unwrap())
        .await
        .unwrap();
    }
}

async fn expire(pool: &PgPool, name: &str) {
    sqlx::query("UPDATE vocabulary_tenant_turns SET due_at = now() WHERE tenant_id = $1")
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn a_tenant_has_one_turn_at_a_time_and_a_lost_turn_passes_on() {
    let Some((_database, config)) = crate::datastore_jobs::drain_tests::isolated_postgres().await
    else {
        return;
    };
    let state = AppState::new(config).await.unwrap();
    let pool = state.pg_pool().unwrap();
    for name in ["a", "b", "c", "d", "e", "f"] {
        tenant(&state, name, name != "f").await;
    }
    let ((left, _), (right, _)) =
        tokio::try_join!(take(pool, 2), take(pool, 2)).expect("both Servers ask at once");
    let (rest, _) = take(pool, 9).await.unwrap();
    let all: Vec<&str> = left
        .iter()
        .chain(&right)
        .chain(&rest)
        .map(|turn| turn.tenant.as_str())
        .collect();
    assert_eq!(all.len(), 5, "{all:?}");
    assert_eq!(
        all.into_iter().collect::<BTreeSet<_>>(),
        BTreeSet::from(["a", "b", "c", "d", "e"])
    );
    assert!(left.len() <= 2 && right.len() <= 2);
    assert_eq!(take(pool, 9).await.unwrap().1, 0);

    // The Server with this turn was lost. Its late return changes nothing.
    let lost = left.into_iter().chain(right).chain(rest).next().unwrap();
    let name = lost.tenant.clone();
    assert!(lost.renew(pool).await.unwrap());
    expire(pool, &name).await;
    let next = take(pool, 9).await.unwrap().0.pop().unwrap();
    assert_eq!(next.tenant, name);
    assert!(!lost.renew(pool).await.unwrap());
    lost.finish(pool, true).await.unwrap();
    assert_eq!(take(pool, 9).await.unwrap().1, 0);
    assert!(next.renew(pool).await.unwrap());
    next.finish(pool, true).await.unwrap();
    assert_eq!(take(pool, 9).await.unwrap().0.len(), 1);
}

#[tokio::test]
async fn a_slow_tenant_does_not_hold_up_the_others() {
    let Some((_database, mut config)) =
        crate::datastore_jobs::drain_tests::isolated_postgres().await
    else {
        return;
    };
    config.db_max_conns = 8;
    assert_eq!(places(config.db_max_conns), 2);
    let state = AppState::new(config.clone()).await.unwrap();
    let other = AppState::new(config).await.unwrap();
    let pool = state.pg_pool().unwrap();
    for name in ["a", "b", "c", "d"] {
        tenant(&state, name, true).await;
    }
    let attempted = async |name: &str| -> Option<bool> {
        sqlx::query_scalar(
            "SELECT attempted_at IS NOT NULL AND vocabulary->>'status' = 'generation-failed'
               FROM collection_vocabularies WHERE tenant_id = $1",
        )
        .bind(name)
        .fetch_optional(pool)
        .await
        .unwrap()
    };
    // The work for the first tenant waits for this lock.
    let mut slow = pool.begin().await.unwrap();
    sqlx::query("SELECT FROM collections WHERE tenant_id = 'a' FOR UPDATE")
        .execute(&mut *slow)
        .await
        .unwrap();
    for server in [&state, &other] {
        let pool = server.pg_pool().unwrap().clone();
        let weak = Arc::downgrade(server);
        server
            .workers
            .start(async move { serve(weak, pool, Duration::ZERO).await });
    }
    for name in ["b", "c", "d"] {
        tokio::time::timeout(Duration::from_secs(20), async {
            while attempted(name).await != Some(true) {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{name} waited for the first tenant"));
    }
    assert_eq!(attempted("a").await, None);
    slow.rollback().await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), async {
        while attempted("a").await != Some(true) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the first tenant continues");
}
