// SPDX-License-Identifier: Apache-2.0
//! The session that holds the lock of one runbook run.

use sqlx::{Error, PgConnection};
use std::time::Duration;

/// Dropping it closes the connection, so a lock can never return to the pool.
pub struct RunSession {
    conn: PgConnection,
    /// PostgreSQL ends the session after this much silence.
    pub limit: Duration,
}

pub enum Attempt {
    Mine(RunSession),
    /// A session of the same caller still has it.
    Waiting,
    Other,
}

/// Try to take the lock on a connection of its own. `sessions` are the
/// backends this caller has tried with, the newest last.
pub async fn attempt(
    mut conn: PgConnection,
    (tenant, run): (&str, &str),
    silence: Duration,
    sessions: &mut Vec<i32>,
) -> Result<Attempt, Error> {
    let limit = crate::session::limit_idle_session(&mut conn, silence).await?;
    // Known before the attempt: the answer to it can be lost.
    let backend: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut conn)
        .await?;
    let earlier = sessions.clone();
    sessions.push(backend);
    // Two-int form keyed on (tenant, run), the same hashtext idiom as the
    // collection-DDL lock in munarium-retrieval-pg.
    let (mine, waiting): (bool, bool) = sqlx::query_as(
        "SELECT pg_try_advisory_lock(hashtext($1), hashtext($2)),
                EXISTS (SELECT FROM pg_locks
                         WHERE pid = ANY($3) AND locktype = 'advisory' AND granted)",
    )
    .bind(tenant)
    .bind(run)
    .bind(&earlier)
    .fetch_one(&mut conn)
    .await?;
    Ok(if mine {
        Attempt::Mine(RunSession { conn, limit })
    } else if waiting {
        Attempt::Waiting
    } else {
        Attempt::Other
    })
}

impl RunSession {
    /// An answer proves that the session still has the lock.
    pub async fn ping(&mut self) -> Result<(), Error> {
        sqlx::query("SELECT 1").execute(&mut self.conn).await?;
        Ok(())
    }

    pub async fn rows(&mut self, key: (&str, &str)) -> Result<String, Error> {
        rows(&mut self.conn, key).await
    }

    pub async fn unlock(mut self, (tenant, run): (&str, &str)) -> Result<bool, Error> {
        sqlx::query_scalar("SELECT pg_advisory_unlock(hashtext($1), hashtext($2))")
            .bind(tenant)
            .bind(run)
            .fetch_one(&mut self.conn)
            .await
    }
}

/// The versions of the run's rows. Every update gives a row a new xmin,
/// whoever makes it.
///
/// This locks the run row first. A checkpoint keeps that lock until it is
/// committed, so an instance that has just taken the run waits here for a
/// slow commit of the instance before it, and then reads its result.
pub async fn rows(conn: &mut PgConnection, (tenant, run): (&str, &str)) -> Result<String, Error> {
    sqlx::query("SELECT FROM runbook_runs WHERE tenant_id=$1 AND id=$2 FOR NO KEY UPDATE")
        .bind(tenant)
        .bind(run)
        .execute(&mut *conn)
        .await?;
    // A statement of its own, so that it sees what was committed meanwhile.
    sqlx::query_scalar(
        "SELECT coalesce(string_agg(row, ' ' ORDER BY row), '') FROM (
            SELECT 'run:' || xmin::text AS row FROM runbook_runs WHERE tenant_id=$1 AND id=$2
            UNION ALL
            SELECT ordinal || ':' || xmin::text FROM runbook_steps
             WHERE tenant_id=$1 AND run_id=$2) rows",
    )
    .bind(tenant)
    .bind(run)
    .fetch_one(conn)
    .await
}
