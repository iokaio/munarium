// SPDX-License-Identifier: Apache-2.0
//! Holds on sessions, and the removal of old ranges of `session_turns`.
//!
//! A range holds the turns of all sessions that started in its time. It goes as
//! a whole when every session has ended, has had no turn for the retention, and
//! none has a hold. This must have been so at each look for a day. The log
//! `session_range_removals` has the times; its `removed_at` is the removal, and
//! the detached table is dropped after that, also by another Server.
use crate::{
    session_ranges::{
        closed_ranges, id_at, limit_lock, older_server, open_own, outcome, run, take_work, Ranges,
        CAPABILITY, WORK,
    },
    storage_err,
};
use chrono::{DateTime, Utc};
use munarium_core::{KernelError, Result};
use sqlx::{postgres::PgConnectOptions, Connection, PgConnection, PgExecutor, PgPool};
use std::time::Duration;

/// Marks the refusal of a read whose turns are removed.
pub const REMOVED_PREFIX: &str = "session-turns-removed: ";
/// A removal waits this long after the range was first ready.
const WAIT: Duration = Duration::from_secs(24 * 3600);

#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct Hold {
    pub session_id: String,
    pub reason: String,
    pub set_by: String,
    pub set_at: DateTime<Utc>,
    pub end_reason: Option<String>,
    pub ended_by: Option<String>,
    pub ended_at: Option<DateTime<Utc>>,
}

const HOLD: &str = "session_id, reason, set_by, set_at, end_reason, ended_by, ended_at";

fn unknown(session: &str) -> KernelError {
    KernelError::NotFound {
        kind: "session",
        id: session.into(),
    }
}

/// Keeps the turns of a session until the hold ends. A session that has a hold
/// keeps the present one. Refused if the turns are already removed.
pub async fn hold(
    pool: &PgPool,
    tenant: &str,
    session: &str,
    reason: &str,
    actor: &str,
) -> Result<Hold> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    // Waits for a removal that is going on, and a removal waits for this. So
    // the log that is read next has every removal that did not see this hold.
    sqlx::query(
        "INSERT INTO session_holds (tenant_id, session_id, reason, set_by)
         SELECT tenant_id, id, $3, $4 FROM sessions WHERE tenant_id = $1 AND id = $2
         ON CONFLICT (tenant_id, session_id) WHERE ended_at IS NULL DO NOTHING",
    )
    .bind(tenant)
    .bind(session)
    .bind(reason)
    .bind(actor)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    refuse_removed(&mut *tx, tenant, session).await?;
    let hold = sqlx::query_as(&format!(
        "SELECT {HOLD} FROM session_holds
          WHERE tenant_id = $1 AND session_id = $2 AND ended_at IS NULL"
    ))
    .bind(tenant)
    .bind(session)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?
    .ok_or_else(|| unknown(session))?;
    tx.commit().await.map_err(storage_err)?;
    Ok(hold)
}

/// Ends the hold of a session, or returns the last one if it has ended.
pub async fn end_hold(
    pool: &PgPool,
    tenant: &str,
    session: &str,
    reason: &str,
    actor: &str,
) -> Result<Hold> {
    let ended = sqlx::query_as(&format!(
        "UPDATE session_holds SET end_reason = $3, ended_by = $4, ended_at = now()
          WHERE tenant_id = $1 AND session_id = $2 AND ended_at IS NULL RETURNING {HOLD}"
    ))
    .bind(tenant)
    .bind(session)
    .bind(reason)
    .bind(actor)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)?;
    match ended {
        Some(hold) => Ok(hold),
        None => {
            (history(pool, tenant, session).await?.pop()).ok_or_else(|| KernelError::NotFound {
                kind: "session hold",
                id: session.into(),
            })
        }
    }
}

/// All holds of one session, the last one at the end.
pub async fn history(pool: &PgPool, tenant: &str, session: &str) -> Result<Vec<Hold>> {
    sqlx::query_as(&format!(
        "SELECT {HOLD} FROM session_holds
          WHERE tenant_id = $1 AND session_id = $2 ORDER BY set_at, hold_id"
    ))
    .bind(tenant)
    .bind(session)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Active holds in the order of their session IDs, after the given one.
pub async fn active(pool: &PgPool, tenant: &str, after: &str, limit: i64) -> Result<Vec<Hold>> {
    sqlx::query_as(&format!(
        "SELECT {HOLD} FROM session_holds
          WHERE tenant_id = $1 AND session_id > $2 AND ended_at IS NULL
          ORDER BY session_id LIMIT $3"
    ))
    .bind(tenant)
    .bind(after)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// For a session without turns: whether it had some that were removed, with the
/// time of the removal and the days of the retention.
pub async fn removed(
    db: impl PgExecutor<'_>,
    tenant: &str,
    session: &str,
) -> Result<Option<(DateTime<Utc>, i32)>> {
    sqlx::query_as(
        "SELECT r.removed_at, r.kept_days
           FROM sessions s JOIN session_range_removals r ON s.id >= r.from_id AND s.id < r.to_id
          WHERE s.tenant_id = $1 AND s.id = $2 AND s.last_turn_at IS NOT NULL
            AND r.removed_at IS NOT NULL",
    )
    .bind(tenant)
    .bind(session)
    .fetch_optional(db)
    .await
    .map_err(storage_err)
}

/// Refuses to show a session with removed turns as one without turns.
pub async fn refuse_removed(db: impl PgExecutor<'_>, tenant: &str, session: &str) -> Result<()> {
    match removed(db, tenant, session).await? {
        None => Ok(()),
        Some((at, days)) => Err(KernelError::InvalidInput(format!(
            "{REMOVED_PREFIX}the turns of session '{session}' were removed on {} after a retention of {days} days",
            at.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        ))),
    }
}

/// Turns since this time are complete. None if no turn was ever removed.
pub async fn complete_since(pool: &PgPool) -> Result<Option<DateTime<Utc>>> {
    sqlx::query_scalar(
        "SELECT max(removed_at - make_interval(days => kept_days)) FROM session_range_removals
          WHERE removed_at IS NOT NULL",
    )
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// What one look at the ranges has found, oldest range first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Removed {
        range: String,
    },
    /// Ready, but for less than a day.
    Waiting {
        range: String,
    },
    /// The first session that keeps the range, and why.
    Kept {
        range: String,
        session: String,
        why: &'static str,
    },
    /// Nothing is removed now, for the reason that also keeps a table unchanged.
    Stopped(Ranges),
}

/// Looks at every range that began and ended before the retention, and removes
/// those that are ready. `days` is the retention. Needs the owner of the table,
/// like [`crate::session_ranges::prepare`].
pub async fn remove_old(
    pool: &PgPool,
    direct: Option<&PgConnectOptions>,
    days: i32,
) -> Result<Vec<Found>> {
    let mut conn = open_own(pool, direct).await?;
    let result = remove_old_on(&mut conn, days, WAIT).await;
    conn.close().await.map_err(storage_err)?;
    result
}

async fn remove_old_on(conn: &mut PgConnection, days: i32, wait: Duration) -> Result<Vec<Found>> {
    let mut found = Vec::new();
    match look(conn, days, wait, &mut found).await {
        Ok(()) => {}
        Err(error) => found.push(Found::Stopped(outcome(Err(error))?)),
    }
    Ok(found)
}

async fn look(
    conn: &mut PgConnection,
    days: i32,
    wait: Duration,
    found: &mut Vec<Found>,
) -> sqlx::Result<()> {
    if !take_work(conn, WORK).await? {
        found.push(Found::Stopped(Ranges::Elsewhere));
        return Ok(());
    }
    // It would show a session with removed turns as an empty one.
    if older_server(conn, CAPABILITY).await? {
        found.push(Found::Stopped(Ranges::OlderServer));
        return Ok(());
    }
    limit_lock(conn, "250ms").await?;
    drop_detached(conn).await?;
    for (range, from, to) in closed(conn, days).await? {
        if let Some((session, why)) = keeps(conn, &from, &to, days).await? {
            not_ready(conn, &range).await?;
            found.push(Found::Kept {
                range,
                session,
                why,
            });
            continue;
        }
        let ready: bool = sqlx::query_scalar(
            "INSERT INTO session_range_removals AS r (range_name, from_id, to_id, kept_days)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (range_name) DO UPDATE SET kept_days = excluded.kept_days
             RETURNING ready_since <= now() - make_interval(secs => $5)",
        )
        .bind(&range)
        .bind(&from)
        .bind(&to)
        .bind(days)
        .bind(wait.as_secs_f64())
        .fetch_one(&mut *conn)
        .await?;
        if !ready {
            found.push(Found::Waiting { range });
        } else if let Some((session, why)) = remove(conn, &range, &from, &to, days).await? {
            not_ready(conn, &range).await?;
            found.push(Found::Kept {
                range,
                session,
                why,
            });
        } else {
            drop_detached(conn).await?;
            found.push(Found::Removed { range });
        }
    }
    Ok(())
}

/// The day of waiting begins again.
async fn not_ready(conn: &mut PgConnection, range: &str) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM session_range_removals WHERE range_name = $1 AND removed_at IS NULL")
        .bind(range)
        .execute(conn)
        .await?;
    Ok(())
}

/// The ranges whose time was over before the retention began, as name and bounds.
async fn closed(conn: &mut PgConnection, days: i32) -> sqlx::Result<Vec<(String, String, String)>> {
    let end: DateTime<Utc> =
        sqlx::query_scalar("SELECT clock_timestamp() - make_interval(days => $1)")
            .bind(days)
            .fetch_one(&mut *conn)
            .await?;
    let end = id_at(end);
    let mut ranges = closed_ranges(conn).await?;
    ranges.retain(|(_, _, to)| *to <= end);
    ranges.sort_by(|a, b| a.2.cmp(&b.2));
    Ok(ranges)
}

/// Each tenant of a table by its index that begins with the tenant. There are
/// few tenants and many rows.
fn tenants(table: &str) -> String {
    format!(
        "RECURSIVE tenants(tenant_id) AS (
             (SELECT tenant_id FROM {table} ORDER BY tenant_id LIMIT 1)
             UNION ALL
             SELECT (SELECT n.tenant_id FROM {table} n WHERE n.tenant_id > t.tenant_id
                      ORDER BY n.tenant_id LIMIT 1)
               FROM tenants t WHERE t.tenant_id IS NOT NULL
         )"
    )
}

/// A session that keeps the range between these IDs.
async fn keeps(
    conn: &mut PgConnection,
    from: &str,
    to: &str,
    days: i32,
) -> sqlx::Result<Option<(String, &'static str)>> {
    let held: Option<String> = sqlx::query_scalar(
        "SELECT session_id FROM session_holds
          WHERE ended_at IS NULL AND session_id >= $1 AND session_id < $2
          ORDER BY session_id LIMIT 1",
    )
    .bind(from)
    .bind(to)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(session) = held {
        return Ok(Some((session, "hold")));
    }
    let used: Option<(String, bool)> = sqlx::query_as(&format!(
        "WITH {}
         SELECT s.id, s.open FROM tenants t CROSS JOIN LATERAL (
             SELECT id, state = 'open' AS open FROM sessions
              WHERE tenant_id = t.tenant_id AND id >= $1 AND id < $2
                AND (state = 'open' OR COALESCE(last_turn_at, created_at)
                                       > now() - make_interval(days => $3))
              LIMIT 1) s
          LIMIT 1",
        tenants("sessions")
    ))
    .bind(from)
    .bind(to)
    .bind(days)
    .fetch_optional(conn)
    .await?;
    Ok(used.map(|(session, open)| (session, if open { "open" } else { "recent turn" })))
}

/// Removes one range, or says what keeps it. Every lock has the short limit of
/// this connection, and a lock that is not free in time leaves all as it was.
async fn remove(
    conn: &mut PgConnection,
    range: &str,
    from: &str,
    to: &str,
    days: i32,
) -> sqlx::Result<Option<(String, &'static str)>> {
    let mut tx = conn.begin().await?;
    // From here on no hold is set and no turn of this range is written. A turn
    // that is being written is finished first. Reads go on.
    run(&mut tx, "LOCK TABLE session_holds IN SHARE MODE".to_owned()).await?;
    run(&mut tx, format!("LOCK TABLE {range} IN SHARE MODE")).await?;
    // A turn that was written since has given its session a new time.
    if let Some(kept) = keeps(&mut tx, from, to, days).await? {
        return Ok(Some(kept));
    }
    // This waits for every statement that writes a turn of any range, and for
    // a certified answer that is being saved from a turn.
    run(
        &mut tx,
        format!("ALTER TABLE session_turns DETACH PARTITION {range}"),
    )
    .await?;
    // No new answer can rest on these turns now.
    sqlx::query(&format!(
        "WITH {}
         UPDATE certified_answers a
            SET contents = NULL, state = CASE WHEN state = 'withdrawn' THEN state ELSE 'invalid' END
           FROM tenants t
          WHERE a.tenant_id = t.tenant_id AND a.session_id >= $1 AND a.session_id < $2
            AND a.contents IS NOT NULL",
        tenants("certified_answers")
    ))
    .bind(from)
    .bind(to)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "UPDATE session_range_removals SET removed_at = clock_timestamp() WHERE range_name = $1",
    )
    .bind(range)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(None)
}

/// Drops the tables of removed ranges. A Server may have stopped before this.
async fn drop_detached(conn: &mut PgConnection) -> sqlx::Result<()> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT r.range_name FROM session_range_removals r
           JOIN pg_class c ON c.oid = to_regclass(r.range_name) AND NOT c.relispartition
          WHERE r.removed_at IS NOT NULL",
    )
    .fetch_all(&mut *conn)
    .await?;
    for table in tables {
        run(conn, format!("DROP TABLE {table}")).await?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "session_removal_tests.rs"]
mod tests;
