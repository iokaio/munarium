// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::session_ranges::{
    tests::{day, id, open, prepare_at, ranges, turn},
    Ranges,
};
use crate::{own_database::Database, PgStore, DEFAULT_TENANT};

const DAYS: i32 = 90;
const FIRST: &str = "session_turns_first";

async fn change(pool: &PgPool, statement: &str, session: &str) {
    sqlx::query(statement)
        .bind(session)
        .execute(pool)
        .await
        .unwrap();
}

/// A session of two years ago with one turn, ended and idle since.
async fn old(pool: &PgPool) -> String {
    let session = id(day(2025, 1, 5));
    open(pool, &session).await;
    turn(pool, &session).await.unwrap();
    change(pool, END, &session).await;
    session
}

const END: &str = "UPDATE sessions SET state = 'closed', last_turn_at = now() - interval '91 days'
                    WHERE id = $1";

async fn answer(pool: &PgPool, session: &str) {
    change(
        pool,
        "INSERT INTO certified_answers (tenant_id, author, session_id, runbook_ref, collections,
                                        source_ids, claim_ids, rule, match_key, contents)
         VALUES ('tenant-default', 'u', $1, 'r@1', '{c}', '{}', '{}', 'r', $1, '{}')",
        session,
    )
    .await;
}

/// A table whose first range ended in 2025.
async fn in_ranges(order: &str) -> Option<(Database, PgStore)> {
    let (database, store) = Database::create_as(order).await?;
    for now in [day(2025, 1, 10), Utc::now()] {
        assert_eq!(prepare_at(&store, now).await.unwrap(), Ranges::Ready);
    }
    Some((database, store))
}

/// One look. A range that was ready for `wait` is removed.
async fn look_after(store: &PgStore, wait: Duration) -> Vec<Found> {
    let mut conn = open_own(store.pool(), None).await.unwrap();
    let found = remove_old_on(&mut conn, DAYS, wait).await.unwrap();
    conn.close().await.unwrap();
    found
}

fn kept(session: &str, why: &'static str) -> Vec<Found> {
    vec![Found::Kept {
        range: FIRST.into(),
        session: session.into(),
        why,
    }]
}

#[tokio::test]
async fn a_range_goes_when_no_session_keeps_it() {
    let Some((database, store)) =
        in_ranges("LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C'").await
    else {
        return;
    };
    let pool = store.pool();
    let (gone, held, present) = (old(pool).await, old(pool).await, id(Utc::now()));
    open(pool, &present).await;
    turn(pool, &present).await.unwrap();
    for session in [&gone, &present] {
        answer(pool, session).await;
    }
    let now = Duration::ZERO;
    let waiting = vec![Found::Waiting {
        range: FIRST.into(),
    }];

    change(
        pool,
        "UPDATE sessions SET state = 'open' WHERE id = $1",
        &gone,
    )
    .await;
    assert_eq!(look_after(&store, now).await, kept(&gone, "open"));
    change(
        pool,
        "UPDATE sessions SET state = 'closed', last_turn_at = now() WHERE id = $1",
        &gone,
    )
    .await;
    assert_eq!(look_after(&store, now).await, kept(&gone, "recent turn"));
    change(pool, END, &gone).await;
    assert_eq!(look_after(&store, WAIT).await, waiting);
    // The day begins again after a look that found something.
    change(
        pool,
        "UPDATE session_range_removals SET ready_since = now() - interval '2 days' WHERE $1 <> ''",
        &gone,
    )
    .await;
    let hold_of = |end: bool| {
        let (pool, held) = (pool.clone(), held.clone());
        async move {
            if end {
                end_hold(&pool, DEFAULT_TENANT, &held, "case closed", "b").await
            } else {
                hold(&pool, DEFAULT_TENANT, &held, "case 7", "a").await
            }
        }
    };
    let first = hold_of(false).await.unwrap();
    assert_eq!(hold_of(false).await.unwrap(), first);
    assert_eq!(look_after(&store, WAIT).await, kept(&held, "hold"));
    assert_eq!(active(pool, DEFAULT_TENANT, "", 10).await.unwrap(), [first]);
    let ended = hold_of(true).await.unwrap();
    assert_eq!(
        (ended.set_by.as_str(), ended.ended_by.as_deref()),
        ("a", Some("b"))
    );
    assert_eq!(history(pool, DEFAULT_TENANT, &held).await.unwrap(), [ended]);
    assert_eq!(look_after(&store, WAIT).await, waiting);
    assert_eq!(removed(pool, DEFAULT_TENANT, &gone).await.unwrap(), None);
    assert_eq!(complete_since(pool).await.unwrap(), None);

    assert_eq!(
        look_after(&store, now).await,
        [Found::Removed {
            range: FIRST.into()
        }]
    );
    assert!(ranges(pool).await.iter().all(|(name, _)| name != FIRST));
    assert_eq!(
        removed(pool, DEFAULT_TENANT, &gone)
            .await
            .unwrap()
            .unwrap()
            .1,
        DAYS
    );
    assert!(complete_since(pool).await.unwrap().unwrap() < Utc::now());
    let refused = hold_of(false).await.unwrap_err().to_string();
    assert!(refused.contains(REMOVED_PREFIX), "{refused}");
    refuse_removed(pool, DEFAULT_TENANT, &present)
        .await
        .unwrap();
    refuse_removed(pool, "another", &gone).await.unwrap();
    let left: Vec<String> =
        sqlx::query_scalar("SELECT session_id FROM certified_answers WHERE contents IS NOT NULL")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(left, std::slice::from_ref(&present));
    assert_eq!(turn(pool, &present).await.unwrap(), Some(2));
    assert!(look_after(&store, now).await.is_empty());
    database.drop(store).await;
}

#[tokio::test]
async fn a_hold_a_turn_or_an_answer_at_the_same_time_keeps_the_range() {
    let Some((database, store)) = in_ranges("").await else {
        return;
    };
    let pool = store.pool();
    let session = old(pool).await;
    let postponed = [Found::Stopped(Ranges::Postponed)];
    for (statement, why) in [
        (
            "INSERT INTO session_holds (tenant_id, session_id, reason, set_by)
             VALUES ('tenant-default', $1, 'r', 'a')",
            "hold",
        ),
        (
            "WITH s AS (UPDATE sessions SET last_turn_at = now() WHERE id = $1)
             INSERT INTO session_turns (tenant_id, session_id, ordinal, uid, query,
                                        collections_searched, hits, envelope)
             VALUES ('tenant-default', $1, 2, 'u', 'q', '{}', '[]', '[]')",
            "recent turn",
        ),
        // As an answer does that is being certified from the turn.
        (
            "SELECT 1 FROM session_turns WHERE session_id = $1 FOR SHARE",
            "",
        ),
    ] {
        let mut other = pool.begin().await.unwrap();
        sqlx::query(statement)
            .bind(&session)
            .execute(&mut *other)
            .await
            .unwrap();
        assert_eq!(look_after(&store, Duration::ZERO).await, postponed, "{why}");
        other.commit().await.unwrap();
        if !why.is_empty() {
            assert_eq!(
                look_after(&store, Duration::ZERO).await,
                kept(&session, why)
            );
        }
        change(
            pool,
            "DELETE FROM session_holds WHERE session_id = $1",
            &session,
        )
        .await;
        change(pool, END, &session).await;
    }

    // A hold that waits for a removal is refused after it.
    let mut removal = pool.begin().await.unwrap();
    sqlx::query("LOCK TABLE session_holds IN SHARE MODE")
        .execute(&mut *removal)
        .await
        .unwrap();
    let waiting = tokio::spawn({
        let (pool, session) = (pool.clone(), session.clone());
        async move { hold(&pool, DEFAULT_TENANT, &session, "r", "a").await }
    });
    loop {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM pg_locks WHERE NOT granted AND relation = 'session_holds'::regclass)",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waits {
            break;
        }
    }
    sqlx::query("UPDATE session_range_removals SET removed_at = now()")
        .execute(&mut *removal)
        .await
        .unwrap();
    removal.commit().await.unwrap();
    let refused = waiting.await.unwrap().unwrap_err().to_string();
    assert!(refused.contains(REMOVED_PREFIX), "{refused}");
    assert!(active(pool, DEFAULT_TENANT, "", 10)
        .await
        .unwrap()
        .is_empty());
    database.drop(store).await;
}

#[tokio::test]
async fn nothing_goes_beside_an_older_server_and_a_stopped_removal_is_finished() {
    let Some((database, store)) = in_ranges("").await else {
        return;
    };
    let pool = store.pool();
    let session = old(pool).await;
    change(
        pool,
        "INSERT INTO server_replica_heartbeats
             (environment_id, replica_id, instance_id, version, plane, replica_count, expires_at)
         VALUES ('e', $1, 'old', '1.6.0', 'rest', 1, now())",
        "old",
    )
    .await;
    assert_eq!(
        look_after(&store, Duration::ZERO).await,
        [Found::Stopped(Ranges::OlderServer)]
    );
    change(
        pool,
        "DELETE FROM server_replica_heartbeats WHERE replica_id = $1",
        "old",
    )
    .await;
    // The Server stops between the removal and the drop of the table.
    look_after(&store, WAIT).await;
    let mut conn = open_own(pool, None).await.unwrap();
    let first = closed_ranges(&mut conn).await.unwrap();
    let (range, from, to) = first.iter().find(|(name, _, _)| name == FIRST).unwrap();
    assert_eq!(
        remove(&mut conn, range, from, to, DAYS).await.unwrap(),
        None
    );
    conn.close().await.unwrap();
    let table = |name: &'static str| async move {
        let found: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
            .bind(name)
            .fetch_one(pool)
            .await
            .unwrap();
        found
    };
    assert!(
        table(FIRST).await
            && removed(pool, DEFAULT_TENANT, &session)
                .await
                .unwrap()
                .is_some()
    );
    look_after(&store, WAIT).await;
    assert!(!table(FIRST).await && table("session_turns_last").await);
    database.drop(store).await;
}
