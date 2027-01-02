// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::quota_tests::isolated_database;

const TWO_DAYS: &str = "2";

/// Removes what is older than `keep`, also if another turn is under way.
pub(crate) async fn remove_now(pool: &PgPool, records: Records, keep: Duration) -> u64 {
    let turn = loop {
        sqlx::query("UPDATE cleanup_turns SET due_at = now() WHERE records = $1")
            .bind(records.table())
            .execute(pool)
            .await
            .unwrap();
        if let Some(turn) = cleanup::take(pool, records).await.unwrap() {
            break turn;
        }
    };
    turn.remove(pool, records, keep).await.unwrap()
}

async fn count(pool: &PgPool, table: &str) -> i64 {
    sqlx::query_scalar(&format!("SELECT count(*) FROM {table}"))
        .fetch_one(pool)
        .await
        .unwrap()
}

async fn store() -> Option<(impl Drop, PgPool)> {
    let (db, url) = isolated_database().await?;
    let store = munarium_store_pg::PgStore::connect(&url, "cleanup")
        .await
        .unwrap();
    Some((db, store.pool().clone()))
}

#[test]
fn identity_records_stay_unless_the_deployer_names_a_time() {
    let kinds = |ttl, days: &str| -> Vec<_> {
        let plans = plans(ttl, days, 0, false).unwrap();
        plans.iter().map(|plan| plan.records.table()).collect()
    };
    let unset = crate::settings::UNSET;
    assert_eq!(
        kinds(86_400, unset),
        ["idempotency_keys", "command_receipts"]
    );
    assert!(kinds(0, unset).is_empty());
    assert_eq!(
        kinds(0, TWO_DAYS),
        [
            "access_tokens",
            "application_operations",
            "application_audit"
        ]
    );
    for wrong in ["0", "-1", "1.5", "", "forever", "2440589"] {
        let refused = plans(0, wrong, 0, false).unwrap_err().to_string();
        assert!(refused.contains("MUNARIUM_IDENTITY_RETENTION_DAYS"));
    }
}

#[test]
fn a_retention_ends_idle_sessions() {
    assert_eq!(idle(0, None), 0);
    assert_eq!(idle(0, Some(2)), 2 * DAY);
    assert_eq!(idle(3600, Some(2)), 3600);
    assert_eq!(idle(3 * DAY, Some(2)), 2 * DAY);
}

/// The longest times still give a date that the database accepts.
#[tokio::test]
async fn the_longest_times_are_valid_dates() {
    let plans = plans(u64::MAX, "2440588", u64::MAX, true).unwrap();
    assert_eq!(plans.len(), 7);
    let Some((_db, pool)) = store().await else {
        return;
    };
    for plan in &plans {
        assert_eq!(pass(&pool, plan).await.unwrap(), 0, "{plan:?}");
        assert!(cleanup::take(&pool, plan.records).await.unwrap().is_none());
    }
}

/// Two Servers look at the same time. One removes everything in batches, and
/// neither begins again before the next pass is due.
#[tokio::test]
async fn one_server_at_a_time_removes_old_records() {
    let Some((_db, pool)) = store().await else {
        return;
    };
    let old = 2 * BATCH as i64 + 1;
    sqlx::query(
        "INSERT INTO idempotency_keys (tenant_id, key, request_hash, created_at)
         SELECT 't', n::text, 'h', now() - CASE WHEN n > $1 THEN interval '1 minute'
                                                ELSE interval '2 days' END
           FROM generate_series(1, $1 + 3) n",
    )
    .bind(old)
    .execute(&pool)
    .await
    .unwrap();
    let plan = &plans(86_400, crate::settings::UNSET, 0, false).unwrap()[0];
    let (one, two) = tokio::join!(pass(&pool, plan), pass(&pool, plan));
    let mut removed = [one.unwrap(), two.unwrap()];
    removed.sort();
    assert_eq!(removed, [0, old as u64]);
    assert_eq!(count(&pool, "idempotency_keys").await, 3);
    assert!(cleanup::take(&pool, plan.records).await.unwrap().is_none());

    // A Server whose turn has passed to another one removes nothing more.
    let due = "UPDATE cleanup_turns SET due_at = now()";
    sqlx::query(due).execute(&pool).await.unwrap();
    let lost = cleanup::take(&pool, plan.records).await.unwrap().unwrap();
    sqlx::query(due).execute(&pool).await.unwrap();
    let next = cleanup::take(&pool, plan.records).await.unwrap().unwrap();
    assert_eq!(
        lost.remove(&pool, plan.records, Duration::ZERO)
            .await
            .unwrap(),
        0
    );
    lost.finish(&pool, Duration::ZERO).await.unwrap();
    assert_eq!(
        next.remove(&pool, plan.records, Duration::ZERO)
            .await
            .unwrap(),
        3
    );
}

/// A token keeps its record until it has expired and the time has passed,
/// and a claim without an outcome keeps its receipt.
#[tokio::test]
async fn old_identity_records_go_and_the_others_stay() {
    let Some((_db, pool)) = store().await else {
        return;
    };
    sqlx::raw_sql(
        "INSERT INTO access_tokens (tenant_id, jti, uid, access_level, scopes, issued_by, issued_at, expires_at)
         VALUES ('t', 'old', 'u', 0, '{}', 'a', now() - interval '9 days', now() - interval '3 days'),
                ('t', 'recent', 'u', 0, '{}', 'a', now() - interval '9 days', now() - interval '1 day'),
                ('t', 'valid', 'u', 0, '{}', 'a', now() - interval '9 days', now() + interval '1 day');
         INSERT INTO application_operations (tenant_id, actor, operation_id, fingerprint, receipt, recorded_at)
         VALUES ('t', 'a', 'old', 'f', '{}', now() - interval '3 days'),
                ('t', 'a', 'recent', 'f', '{}', DEFAULT);
         INSERT INTO application_audit (tenant_id, application_id, revision, actor, event, recorded_at)
         VALUES ('t', 'a', 1, 'a', 'old', now() - interval '3 days'),
                ('t', 'a', 1, 'a', 'recent', DEFAULT);
         INSERT INTO command_receipts (tenant_id, key, operation, request_hash, state, response_body, created_at, completed_at)
         VALUES ('t', 'old', 'o', 'h', 'completed', '{}', now() - interval '9 days', now() - interval '9 days'),
                ('t', 'open', 'o', 'h', 'unresolved', NULL, now() - interval '9 days', NULL);",
    )
    .execute(&pool)
    .await
    .unwrap();
    for plan in &plans(86_400, TWO_DAYS, 0, false).unwrap() {
        let old = u64::from(plan.records != Records::IdempotencyKeys);
        assert_eq!(pass(&pool, plan).await.unwrap(), old, "{plan:?}");
    }
    for (table, name, left) in [
        ("access_tokens", "jti", "recent valid"),
        ("application_operations", "operation_id", "recent"),
        ("application_audit", "event", "recent"),
        ("command_receipts", "key", "open"),
    ] {
        let sql = format!("SELECT string_agg({name}, ' ' ORDER BY {name}) FROM {table}");
        let names: String = sqlx::query_scalar(&sql).fetch_one(&pool).await.unwrap();
        assert_eq!(names, left, "{table}");
    }
}

/// Two Servers look at the same time. One of them expires the idle sessions,
/// and one removes the old operation keys and leaves a tombstone for each.
#[tokio::test]
async fn one_server_at_a_time_ends_sessions_and_removes_operation_keys() {
    let Some((_db, pool)) = store().await else {
        return;
    };
    sqlx::raw_sql(
        "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level, state, created_at, last_turn_at)
         VALUES ('t', 'never used', 'u', 'r@1', 0, 'open', now() - interval '2 hours', NULL),
                ('t', 'idle', 'u', 'r@1', 0, 'open', now() - interval '9 hours', now() - interval '2 hours'),
                ('t', 'in use', 'u', 'r@1', 0, 'open', now() - interval '9 hours', now()),
                ('t', 'closed', 'u', 'r@1', 0, 'closed', now() - interval '9 hours', NULL);
         INSERT INTO mcp_operations (tenant_id, uid, tool, key_id, expires_at, args_digest, invocation_id, state, deadline_at)
         SELECT 't', 'u', 'ask', n::text, now() - CASE WHEN n > 1001 THEN interval '1 hour'
                                                     ELSE interval '2 days' END, 'd', 'i', 'completed', now()
           FROM generate_series(1, 1003) n;",
    )
    .execute(&pool)
    .await
    .unwrap();
    let plans = plans(0, crate::settings::UNSET, 3600, true).unwrap();
    assert_eq!(plans.len(), 2);
    for (plan, changed) in plans.iter().zip([2, 1001]) {
        let (one, two) = tokio::join!(pass(&pool, plan), pass(&pool, plan));
        let mut rows = [one.unwrap(), two.unwrap()];
        rows.sort();
        assert_eq!(rows, [0, changed], "{plan:?}");
    }
    let expired: String = sqlx::query_scalar(
        "SELECT string_agg(id, ', ' ORDER BY id) FROM sessions WHERE state = 'expired'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(expired, "idle, never used");
    assert_eq!(count(&pool, "sessions").await, 4);
    assert_eq!(count(&pool, "mcp_operations").await, 2);
    assert_eq!(count(&pool, "mcp_operation_tombstones").await, 1001);
}
