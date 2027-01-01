// SPDX-License-Identifier: Apache-2.0
//! Turns for the automatic vocabulary work of one tenant.
//!
//! `vocabulary_tenant_turns` (migration 0149) has one row for each tenant. Any
//! Server takes the tenants that are due and have work, several at once, and
//! no other Server takes them meanwhile. A turn expires after `TURN` unless it
//! is renewed, so another Server continues for one that was lost. Times are
//! those of the database.
use sqlx::PgPool;
use std::time::Duration;

/// Time between two looks at a tenant without work.
pub const LOOK: Duration = Duration::from_secs(30);
/// Longer than one collection takes: two minutes for the model, and its reads.
/// It is the time of the lease of one collection too.
const TURN: Duration = Duration::from_secs(300);

/// The right to work for one tenant until it expires.
#[derive(Debug)]
pub struct Turn {
    pub tenant: String,
    holder: String,
}

/// Looks at up to 100 due tenants in one statement. At most `free` of those
/// with work become turns of this Server. Those without work are due again
/// after `LOOK`. Returns the turns and how many tenants it has dealt with.
pub async fn take(pool: &PgPool, free: usize) -> sqlx::Result<(Vec<Turn>, usize)> {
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
    pub async fn renew(&self, pool: &PgPool) -> sqlx::Result<bool> {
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
    pub async fn finish(self, pool: &PgPool, more: bool) -> sqlx::Result<()> {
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
