// SPDX-License-Identifier: Apache-2.0
//! Removal of old records, by one Server at a time and in small batches.
//!
//! `cleanup_turns` (migration 0162) has one row for each kind of record. A
//! Server that finds it due has the turn until `TURN` has passed without a
//! batch. Times are those of the database.
use sqlx::PgPool;
use std::time::Duration;

/// Much longer than one batch and the pause after it.
const TURN: Duration = Duration::from_secs(300);
/// Rows of one statement, so that its locks and its log stay small.
pub const BATCH: u64 = 1000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Records {
    IdempotencyKeys,
    CommandReceipts,
    /// Counted from their expiry. Until then a token needs its record.
    AccessTokens,
    ApplicationOperations,
    ApplicationAudit,
}

impl Records {
    pub const fn table(self) -> &'static str {
        match self {
            Self::IdempotencyKeys => "idempotency_keys",
            Self::CommandReceipts => "command_receipts",
            Self::AccessTokens => "access_tokens",
            Self::ApplicationOperations => "application_operations",
            Self::ApplicationAudit => "application_audit",
        }
    }

    /// The column that gives the age, and an index has it.
    const fn since(self) -> &'static str {
        match self {
            Self::IdempotencyKeys => "created_at",
            Self::CommandReceipts => "completed_at",
            Self::AccessTokens => "expires_at",
            Self::ApplicationOperations | Self::ApplicationAudit => "recorded_at",
        }
    }

    /// A claim without an outcome stays until an operator has looked at it.
    const fn only(self) -> &'static str {
        match self {
            Self::CommandReceipts => "state = 'completed' AND ",
            _ => "",
        }
    }
}

/// The right to remove one kind of record.
#[derive(Debug)]
pub struct Turn {
    records: Records,
    holder: String,
}

/// The turn for these records, if they are due and no other Server has it.
pub async fn take(pool: &PgPool, records: Records) -> sqlx::Result<Option<Turn>> {
    let turn = Turn {
        records,
        holder: uuid::Uuid::now_v7().to_string(),
    };
    let taken = sqlx::query(
        "INSERT INTO cleanup_turns AS t (records, holder, due_at)
         SELECT $1, $2, now() + make_interval(secs => $3)
          WHERE NOT EXISTS (SELECT FROM cleanup_turns WHERE records = $1 AND due_at > now())
         ON CONFLICT (records) DO UPDATE SET holder = excluded.holder, due_at = excluded.due_at
          WHERE t.due_at <= now()",
    )
    .bind(records.table())
    .bind(&turn.holder)
    .bind(TURN.as_secs_f64())
    .execute(pool)
    .await?;
    Ok((taken.rows_affected() == 1).then_some(turn))
}

impl Turn {
    /// Removes up to [`BATCH`] records older than `keep` and renews the turn.
    /// Removes nothing after the turn has passed to another Server.
    pub async fn remove(&self, pool: &PgPool, keep: Duration) -> sqlx::Result<u64> {
        let (table, since, only) = (
            self.records.table(),
            self.records.since(),
            self.records.only(),
        );
        let removed = sqlx::query(&format!(
            "WITH turn AS (
                 UPDATE cleanup_turns SET due_at = now() + make_interval(secs => $3)
                  WHERE records = $1 AND holder = $2 RETURNING records)
             DELETE FROM {table}
              WHERE ctid = ANY (ARRAY (
                        SELECT ctid FROM {table}
                         WHERE {only}{since} < now() - make_interval(secs => $4)
                         ORDER BY {since} LIMIT $5 FOR UPDATE SKIP LOCKED))
                AND EXISTS (SELECT FROM turn)"
        ))
        .bind(self.records.table())
        .bind(&self.holder)
        .bind(TURN.as_secs_f64())
        .bind(keep.as_secs_f64())
        .bind(BATCH as i64)
        .execute(pool)
        .await?;
        Ok(removed.rows_affected())
    }

    /// The next pass begins after `pause`, on any Server.
    pub async fn finish(self, pool: &PgPool, pause: Duration) -> sqlx::Result<()> {
        sqlx::query(
            "UPDATE cleanup_turns SET holder = NULL, due_at = now() + make_interval(secs => $3)
              WHERE records = $1 AND holder = $2",
        )
        .bind(self.records.table())
        .bind(&self.holder)
        .bind(pause.as_secs_f64())
        .execute(pool)
        .await?;
        Ok(())
    }
}
