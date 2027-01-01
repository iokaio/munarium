// SPDX-License-Identifier: Apache-2.0
//! The automatic vocabulary work of all tenants, shared by all Servers.
//!
//! `vocabulary_tenant_turns` (migration 0149) has one row for each tenant. Any
//! Server takes the tenants that are due and have work, several at once, and
//! no other Server takes them meanwhile. A turn expires after `TURN` unless it
//! is renewed, so another Server continues for one that was lost. Times are
//! those of the database.
use super::automatic_batch;
use crate::state::AppState;
use sqlx::PgPool;
use std::{
    sync::{atomic::Ordering, Arc, Weak},
    time::Duration,
};
use tokio::task::JoinSet;

/// Time between two looks at a tenant without work.
const LOOK: Duration = Duration::from_secs(30);
/// Time until a Server without work asks again which tenants are due.
const IDLE: Duration = Duration::from_secs(5);
/// Longer than one collection takes: two minutes for the model, and its reads.
/// It is the time of the lease of one collection too.
const TURN: Duration = Duration::from_secs(300);

/// The right to work for one tenant until it expires.
#[derive(Debug)]
pub(crate) struct Turn {
    pub(super) tenant: String,
    holder: String,
}

/// Looks at up to 100 due tenants in one statement. At most `free` of those
/// with work become turns of this Server. Those without work are due again
/// after `LOOK`. Returns the turns and how many tenants it has dealt with.
pub(super) async fn take(pool: &PgPool, free: usize) -> sqlx::Result<(Vec<Turn>, usize)> {
    let holder = uuid::Uuid::now_v7().to_string();
    let rows: Vec<(String, bool)> = sqlx::query_as(
        "WITH due AS MATERIALIZED (
             SELECT tenant_id, due_at FROM vocabulary_tenant_turns
              WHERE due_at <= now() ORDER BY due_at, tenant_id
              LIMIT 100 FOR UPDATE SKIP LOCKED),
         looked AS MATERIALIZED (
             SELECT tenant_id, due_at,
                    EXISTS (SELECT FROM vocabulary_candidates(due.tenant_id)) AS work
               FROM due),
         mine AS (
             SELECT tenant_id FROM looked WHERE work ORDER BY due_at, tenant_id LIMIT $2)
         UPDATE vocabulary_tenant_turns t
            SET holder = CASE WHEN looked.work THEN $1 END,
                due_at = now() + make_interval(secs => CASE WHEN looked.work THEN $3 ELSE $4 END)
           FROM looked
          WHERE t.tenant_id = looked.tenant_id
            AND (NOT looked.work OR t.tenant_id IN (SELECT tenant_id FROM mine))
         RETURNING t.tenant_id, looked.work",
    )
    .bind(&holder)
    .bind(free as i64)
    .bind(TURN.as_secs_f64())
    .bind(LOOK.as_secs_f64())
    .fetch_all(pool)
    .await?;
    let looked = rows.len();
    let turns = rows
        .into_iter()
        .filter(|(_, work)| *work)
        .map(|(tenant, _)| Turn {
            tenant,
            holder: holder.clone(),
        })
        .collect();
    Ok((turns, looked))
}

impl Turn {
    /// False if the turn has passed to another one.
    pub(super) async fn renew(&self, pool: &PgPool) -> sqlx::Result<bool> {
        let renewed = sqlx::query(
            "UPDATE vocabulary_tenant_turns SET due_at = now() + make_interval(secs => $3)
              WHERE tenant_id = $1 AND holder = $2",
        )
        .bind(&self.tenant)
        .bind(&self.holder)
        .bind(TURN.as_secs_f64())
        .execute(pool)
        .await?;
        Ok(renewed.rows_affected() == 1)
    }

    /// A tenant with more work is due at once, behind those that are waiting.
    pub(super) async fn finish(self, pool: &PgPool, more: bool) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE vocabulary_tenant_turns
                SET holder = NULL, due_at = now() + make_interval(secs => $3)
              WHERE tenant_id = $1 AND holder = $2",
        )
        .bind(&self.tenant)
        .bind(&self.holder)
        .bind(if more { 0.0 } else { LOOK.as_secs_f64() })
        .execute(pool)
        .await?;
        Ok(())
    }
}

async fn work(state: Arc<AppState>, pool: PgPool, turn: Turn) {
    let more = match automatic_batch(&state, &turn.tenant, Some(&turn)).await {
        Ok(more) => more,
        Err(_) => {
            tracing::warn!("vocabulary worker tenant scan failed");
            false
        }
    };
    if turn.finish(&pool, more).await.is_err() {
        tracing::warn!("vocabulary worker turn was not returned; it expires");
    }
}

/// How many tenants one Server works for at once. A turn mostly waits for the
/// model and then uses one connection, so a quarter of the configured
/// connections keeps the rest for requests.
pub(super) fn places(db_max_conns: u32) -> usize {
    (db_max_conns / 4).max(1) as usize
}

/// Resume across restarts and replicas. No database transaction or connection
/// remains open while a model call is in progress.
pub(crate) async fn worker(weak: Weak<AppState>, pool: PgPool) {
    serve(weak, pool, LOOK).await;
}

pub(super) async fn serve(weak: Weak<AppState>, pool: PgPool, mut wait: Duration) {
    let mut running = JoinSet::new();
    loop {
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            Some(_) = running.join_next() => {}
        }
        let Some(state) = weak.upgrade() else { return };
        if state.draining.load(Ordering::Relaxed) {
            drop(state);
            while running.join_next().await.is_some() {}
            return;
        }
        let free = places(state.config.db_max_conns).saturating_sub(running.len());
        if free == 0 {
            wait = LOOK;
            continue;
        }
        wait = match take(&pool, free).await {
            Ok((turns, looked)) => {
                for turn in turns {
                    running.spawn(work(state.clone(), pool.clone(), turn));
                }
                // More tenants can be due than one statement looks at.
                if looked == 0 {
                    IDLE
                } else {
                    Duration::ZERO
                }
            }
            Err(_) => {
                tracing::warn!("vocabulary worker catalog read failed");
                LOOK
            }
        };
    }
}
