// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::{own_database::Database, session_turns, PgStore, DEFAULT_TENANT};
use chrono::TimeZone;
use serde_json::json;

const BYTES: &str = "LOCALE_PROVIDER libc LOCALE 'C'";
const ENGLISH: &str = "LOCALE_PROVIDER icu ICU_LOCALE 'en-US' LOCALE 'C'";
const DANISH: &str = "LOCALE_PROVIDER icu ICU_LOCALE 'da-DK' LOCALE 'C'";

pub(crate) fn day(year: i32, month: u32, day: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, month, day, 12, 0, 0).unwrap()
}

/// An ID as Server makes them, for a session that starts at `at`.
pub(crate) fn id(at: DateTime<Utc>) -> String {
    let time = uuid::Timestamp::from_unix(uuid::NoContext, at.timestamp() as u64, 0);
    format!("ses-{}", uuid::Uuid::new_v7(time).simple())
}

pub(crate) async fn open(pool: &PgPool, session: &str) {
    sqlx::query(
        "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level)
         VALUES ($1, $2, 'u', 'r@1', 0)",
    )
    .bind(DEFAULT_TENANT)
    .bind(session)
    .execute(pool)
    .await
    .unwrap();
}

pub(crate) async fn turn(pool: &PgPool, session: &str) -> sqlx::Result<Option<i32>> {
    let turn = session_turns::NewTurn {
        tenant: DEFAULT_TENANT,
        session,
        uid: "u",
        query: "q",
        collections: &[],
        hits: json!([]),
        envelopes: json!([]),
        completion: None,
        hierarchy: None,
        skipped: json!([]),
        mcp_invocation: None,
        application_jti: None,
    };
    session_turns::record(pool, &turn).await
}

pub(crate) async fn prepare_at(store: &PgStore, now: DateTime<Utc>) -> Result<Ranges> {
    let mut conn = store.pool().connect_options().connect().await.unwrap();
    let result = prepare_on(&mut conn, Width::Month, now).await;
    conn.close().await.unwrap();
    outcome(result)
}

/// The ranges in the order of their bounds, with the number of their turns.
pub(crate) async fn ranges(pool: &PgPool) -> Vec<(String, i64)> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
          WHERE i.inhparent = 'session_turns'::regclass
          ORDER BY c.relname <> 'session_turns_first', c.relname",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut out = Vec::new();
    for name in names {
        let count = sqlx::query_scalar(&format!("SELECT count(*) FROM {name}"))
            .fetch_one(pool)
            .await
            .unwrap();
        out.push((name, count));
    }
    out
}

async fn checks(pool: &PgPool) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM pg_constraint WHERE starts_with(conname::text, $1)")
        .bind(CHECK)
        .fetch_one(pool)
        .await
        .unwrap()
}

#[test]
fn bounds_are_the_starts_of_days_weeks_and_months() {
    let at = day(2027, 1, 31);
    let date = |width: Width| width.after(at).unwrap().date_naive().to_string();
    assert_eq!(date(Width::Day), "2027-02-01");
    assert_eq!(date(Width::Week), "2027-02-01");
    assert_eq!(date(Width::Month), "2027-02-01");
    let monday = Width::Week.after(at).unwrap();
    assert_eq!(
        Width::Week.after(monday).unwrap().date_naive().to_string(),
        "2027-02-08"
    );
    assert!(id_at(at) < id(at) && id(at) < id_at(Width::Day.after(at).unwrap()));
}

/// The same with the order of bytes and with that of a language.
#[tokio::test]
async fn turns_are_written_while_the_table_is_converted_and_each_range_is_used() {
    for order in [BYTES, ENGLISH] {
        let Some((database, store)) = Database::create_as(order).await else {
            return;
        };
        let pool = store.pool().clone();
        sqlx::query("GRANT SELECT ON session_turns TO PUBLIC")
            .execute(&pool)
            .await
            .unwrap();
        let old = id(day(2026, 3, 5));
        open(&pool, &old).await;
        for _ in 0..3 {
            turn(&pool, &old).await.unwrap();
        }
        // Another connection keeps its prepared statements across the change.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = tokio::spawn({
            let (pool, old, stop) = (pool.clone(), old.clone(), stop.clone());
            async move {
                let mut last = 0;
                while !stop.load(std::sync::atomic::Ordering::SeqCst) {
                    last = turn(&pool, &old).await.unwrap().unwrap();
                }
                last
            }
        });
        let now = day(2027, 1, 10);
        while prepare_at(&store, now).await.unwrap() != Ranges::Ready {}
        stop.store(true, std::sync::atomic::Ordering::SeqCst);
        let last = i64::from(writer.await.unwrap());
        assert!(last >= 3);
        assert_eq!(checks(&pool).await, 0);

        // The first range ends with February. Later sessions have the next ones.
        let (march, later) = (id(day(2027, 3, 1)), id(day(2029, 1, 1)));
        for session in [&march, &later] {
            open(&pool, session).await;
            assert_eq!(turn(&pool, session).await.unwrap(), Some(1));
        }
        assert_eq!(
            ranges(&pool).await,
            [
                ("session_turns_first".to_owned(), last),
                ("session_turns_last".to_owned(), 2)
            ]
        );
        // The newest range has sessions. Its bound is proved like the first.
        let march_on = id_at(Width::Month.after(day(2027, 2, 10)).unwrap());
        assert_eq!(
            prepare_at(&store, day(2027, 2, 10)).await.unwrap(),
            Ranges::OtherIds
        );
        assert_eq!(checks(&pool).await, 0);
        sqlx::query("DELETE FROM session_turns WHERE session_id = $1")
            .bind(&later)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            prepare_at(&store, day(2027, 2, 10)).await.unwrap(),
            Ranges::Ready
        );
        let name = format!("session_turns_{}", march_on.trim_start_matches("ses-"));
        assert_eq!(
            ranges(&pool).await,
            [
                ("session_turns_first".to_owned(), last),
                (name, 1),
                ("session_turns_last".to_owned(), 0)
            ]
        );
        let (readable, analyzed, key): (bool, bool, String) = sqlx::query_as(
            "SELECT has_table_privilege('pg_read_all_stats', 'session_turns', 'SELECT'),
                    (SELECT reltuples >= 0 FROM pg_class WHERE oid = 'session_turns'::regclass),
                    (SELECT pg_get_constraintdef(oid) FROM pg_constraint
                      WHERE conrelid = 'session_turns'::regclass AND contype = 'p')",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(readable && analyzed);
        assert_eq!(key, "PRIMARY KEY (tenant_id, session_id, ordinal)");
        database.drop(store).await;
    }
}

#[tokio::test]
async fn a_changed_turn_in_a_range_still_withdraws_its_certified_answer() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let pool = store.pool();
    let now = day(2027, 1, 10);
    assert_eq!(prepare_at(&store, now).await.unwrap(), Ranges::Ready);
    let sessions = [id(day(2026, 3, 5)), id(day(2027, 3, 5))];
    for session in &sessions {
        open(pool, session).await;
        turn(pool, session).await.unwrap();
        turn(pool, session).await.unwrap();
        sqlx::query(
            "INSERT INTO certified_answers (tenant_id, author, session_id, runbook_ref, collections,
                                            source_ids, claim_ids, rule, match_key, contents)
             VALUES ($1, 'u', $2, 'r@1', '{c}', '{}', '{}', 'r', $2, '{}')",
        )
        .bind(DEFAULT_TENANT)
        .bind(session)
        .execute(pool)
        .await
        .unwrap();
    }
    for (ordinal, state) in [(2, "candidate"), (1, "invalid")] {
        sqlx::query("UPDATE session_turns SET query = 'other' WHERE ordinal = $1")
            .bind(ordinal)
            .execute(pool)
            .await
            .unwrap();
        let states: Vec<String> = sqlx::query_scalar("SELECT state FROM certified_answers")
            .fetch_all(pool)
            .await
            .unwrap();
        assert_eq!(states, [state, state]);
    }
    database.drop(store).await;
}

#[tokio::test]
async fn a_table_that_cannot_have_ranges_stays_as_it_is() {
    let now = day(2027, 1, 10);
    let Some((database, store)) = Database::create_as(DANISH).await else {
        return;
    };
    assert_eq!(prepare_at(&store, now).await.unwrap(), Ranges::OtherOrder);
    database.drop(store).await;

    let (database, store) = Database::create().await.unwrap();
    let pool = store.pool();
    sqlx::query("CREATE VIEW report AS SELECT * FROM session_turns")
        .execute(pool)
        .await
        .unwrap();
    assert_eq!(
        prepare_at(&store, now).await.unwrap(),
        Ranges::Additions("view report".into())
    );
    sqlx::query("DROP VIEW report").execute(pool).await.unwrap();

    // The same for what was added after the check, and the check goes as well.
    open(pool, "ses-0").await;
    turn(pool, "ses-0").await.unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let bound = day(2027, 3, 1);
    let found = newest(&mut conn).await.unwrap();
    let check = validate(&mut conn, &found, bound, now).await.unwrap();
    for statement in [
        "CREATE INDEX by_user ON session_turns (uid)",
        "CREATE POLICY own ON session_turns USING (uid = current_user)",
        "CREATE STATISTICS both_ids ON tenant_id, uid FROM session_turns",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
    let found = newest(&mut conn).await.unwrap();
    assert!(!cut(&mut conn, &found, bound, Some(&check)).await.unwrap());
    drop(conn);
    assert_eq!(
        prepare_at(&store, now).await.unwrap(),
        Ranges::Additions("index by_user, policy own, statistics both_ids".into())
    );
    assert_eq!(checks(pool).await, 0);
    for statement in [
        "DROP INDEX by_user",
        "DROP POLICY own ON session_turns",
        "DROP STATISTICS both_ids",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }

    // One that reports nothing of this, as 1.6 does.
    sqlx::query(
        "INSERT INTO server_replica_heartbeats
             (environment_id, replica_id, instance_id, version, plane, replica_count, expires_at)
         VALUES ('e', 'old', 'old', '1.6.0', 'rest', 1, now() - interval '9 minutes')",
    )
    .execute(pool)
    .await
    .unwrap();
    assert_eq!(prepare_at(&store, now).await.unwrap(), Ranges::OlderServer);
    sqlx::query("DELETE FROM server_replica_heartbeats")
        .execute(pool)
        .await
        .unwrap();

    open(pool, "ses-zz").await;
    turn(pool, "ses-zz").await.unwrap();
    assert_eq!(prepare_at(&store, now).await.unwrap(), Ranges::OtherIds);
    assert!(ranges(pool).await.is_empty());
    assert_eq!(checks(pool).await, 0);
    assert_eq!(turn(pool, "ses-zz").await.unwrap(), Some(2));
    database.drop(store).await;
}

#[tokio::test]
async fn a_starting_server_removes_a_check_before_it_refuses_sessions() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let pool = store.pool();
    let now = Utc::now();
    let days = |n: i64| chrono::TimeDelta::days(n);
    let session = id(now);
    open(pool, &session).await;
    for (bound, since, left) in [
        (now + days(20), now - days(10), 1),
        (now - days(1), now - days(30), 0),
    ] {
        let check = Check::new(bound, since);
        sqlx::query(&format!(
            "ALTER TABLE session_turns ADD CONSTRAINT {} CHECK (session_id < '{}') NOT VALID",
            check.name,
            id_at(bound)
        ))
        .execute(pool)
        .await
        .unwrap();
        assert_eq!(turn(pool, &session).await.is_ok(), left == 1);
        remove_old_check(pool, None).await.unwrap();
        assert_eq!(checks(pool).await, left);
        sqlx::query(&format!(
            "ALTER TABLE session_turns DROP CONSTRAINT IF EXISTS {}",
            check.name
        ))
        .execute(pool)
        .await
        .unwrap();
    }
    assert!(turn(pool, &session).await.unwrap().is_some());
    database.drop(store).await;
}

/// A validation that takes longer than half of the time to the bound.
#[tokio::test]
async fn a_long_validation_ends_before_the_check_refuses_sessions() {
    let Some((database, store)) = Database::create().await else {
        return;
    };
    let pool = store.pool();
    let now = Utc::now();
    let session = id(now);
    open(pool, &session).await;
    sqlx::query(
        "INSERT INTO session_turns (tenant_id, session_id, ordinal, uid, query,
                                    collections_searched, hits, envelope)
         SELECT $1, $2, n, 'u', 'q', '{}', '[]', '[]' FROM generate_series(1, 100000) n",
    )
    .bind(DEFAULT_TENANT)
    .bind(&session)
    .execute(pool)
    .await
    .unwrap();
    let mut conn = pool.acquire().await.unwrap();
    let found = Newest {
        check: Some(Check::new(
            now + chrono::TimeDelta::days(1),
            now - chrono::TimeDelta::days(1),
        )),
        ..newest(&mut conn).await.unwrap()
    };
    let check = found.check.as_ref().unwrap();
    assert_eq!(check.left(now), 1);
    sqlx::query(&format!(
        "ALTER TABLE session_turns ADD CONSTRAINT {} CHECK (session_id < '{}') NOT VALID",
        check.name,
        id_at(check.bound)
    ))
    .execute(&mut *conn)
    .await
    .unwrap();
    let ended = validate(&mut conn, &found, check.bound, now).await;
    assert_eq!(
        outcome(ended.map(|_| Ranges::Ready)).unwrap(),
        Ranges::Postponed
    );
    assert_eq!(checks(pool).await, 0);
    drop(conn);
    database.drop(store).await;
}
