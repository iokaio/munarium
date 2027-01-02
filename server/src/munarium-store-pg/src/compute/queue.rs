// SPDX-License-Identifier: Apache-2.0
//! Code Mode queue, protocol v2. No payload crosses this boundary.
//!
//! Use a bounded pool configured for READ COMMITTED, finite statement,
//! lock and idle transaction timeouts. Pass a pool or idle connection so
//! their implicit transactions end in PostgreSQL before the client replies.
//! Only admission, authorization and completion share a caller transaction.
//! A lost commit acknowledgement never authorizes a send.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

/// Longest that a lookup of the worker channel waits for a lock, in
/// milliseconds. Shorter than the time that the Server gives the lookup.
const LOOKUP_LOCK_WAIT_MS: i64 = 250;

#[derive(Clone, Copy)]
pub struct Owner {
    pub queue: i64,
    pub epoch: i64,
    pub boot: Uuid,
}

pub struct Admission<'a> {
    pub invocation: &'a str,
    pub evidence: &'a str,
    pub artifact_hash: &'a str,
    pub program_sha256: &'a str,
    pub program_bytes: i64,
    pub remaining_ms: i32,
}

pub struct Ticket<'a> {
    pub worker: Uuid,
    pub number: i64,
    pub connected: &'a [Uuid],
    pub fits: &'a [String],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Enqueue {
    Waiting,
    QueueFull,
    TenantFull,
    TokenFull,
    Expired,
    Disabled,
    Stale,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Reservation {
    Reserved(Uuid),
    Empty,
    Limited,
    Stale,
}

pub struct Claim {
    pub invocation: String,
    pub generation: i64,
    pub until: DateTime<Utc>,
    pub owner: Owner,
    pub worker: Uuid,
    pub ticket: i64,
}

impl Owner {
    /// After inserting the invocation in the same transaction.
    pub async fn prepare(
        self,
        tx: &mut Transaction<'_, Postgres>,
        a: Admission<'_>,
    ) -> sqlx::Result<i32> {
        // Take the active wait in the admission snapshot. A Server may still
        // have an older revision on disk during a rolling change.
        sqlx::query_scalar(
            "SELECT wait_ms,cq_prepare_v2($1,$2,$3,$4,$5,$6,$7,$8)
                            FROM cq_gate WHERE queue_id=$1",
        )
        .bind(self.queue)
        .bind(self.boot)
        .bind(a.invocation)
        .bind(a.evidence)
        .bind(a.artifact_hash)
        .bind(a.program_sha256)
        .bind(a.program_bytes)
        .bind(a.remaining_ms)
        .fetch_one(&mut **tx)
        .await
    }

    pub async fn enqueue(
        self,
        pool: &PgPool,
        invocation: &str,
        profile: &str,
        table_bytes: i64,
        source_ready: bool,
        budget_ms: i32,
    ) -> sqlx::Result<Enqueue> {
        let outcome: String = sqlx::query_scalar("SELECT cq_enqueue_v3($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(self.queue)
            .bind(self.epoch)
            .bind(self.boot)
            .bind(invocation)
            .bind(profile)
            .bind(table_bytes)
            .bind(source_ready)
            .bind(budget_ms)
            .fetch_one(pool)
            .await?;
        Ok(match outcome.as_str() {
            "waiting" => Enqueue::Waiting,
            "queue" => Enqueue::QueueFull,
            "tenant" => Enqueue::TenantFull,
            "token" => Enqueue::TokenFull,
            "expired" => Enqueue::Expired,
            "disabled" => Enqueue::Disabled,
            "stale" => Enqueue::Stale,
            _ => {
                return Err(sqlx::Error::Protocol(
                    "unknown compute queue outcome".into(),
                ))
            }
        })
    }

    pub async fn source_ready(self, pool: &PgPool, invocation: &str) -> sqlx::Result<bool> {
        sqlx::query_scalar("SELECT cq_source_ready_v2($1,$2,$3)")
            .bind(self.queue)
            .bind(self.boot)
            .bind(invocation)
            .fetch_one(pool)
            .await
    }

    /// Called by the lookup peer. Only Empty is an empty Head. A lock that
    /// another lookup holds past [`LOOKUP_LOCK_WAIT_MS`] ends this one with an
    /// error: PostgreSQL would otherwise keep it after the caller gave up.
    pub async fn reserve<'a>(
        self,
        pool: impl sqlx::PgExecutor<'a>,
        offer: &Ticket<'_>,
        max_unsealed: i64,
    ) -> sqlx::Result<Reservation> {
        // The last argument reads the setting, so that it is set first.
        let (decision, owner): (String, Option<Uuid>) = sqlx::query_as(
            "SELECT r.decision,r.selected
               FROM (SELECT set_config('lock_timeout',least(nullif(extract(epoch FROM
                        current_setting('lock_timeout')::interval)*1000,0),$9)::bigint::text,
                        true) AS wait OFFSET 0) AS s,
                    LATERAL cq_reserve_v2($1,$2,$3,$4,$5,$6,$7,
                        CASE WHEN s.wait IS NOT NULL THEN $8::bigint END) AS r",
        )
        .bind(self.queue)
        .bind(self.epoch)
        .bind(self.boot)
        .bind(offer.worker)
        .bind(offer.number)
        .bind(offer.connected)
        .bind(offer.fits)
        .bind(max_unsealed)
        .bind(LOOKUP_LOCK_WAIT_MS)
        .fetch_one(pool)
        .await?;
        Ok(match (decision.as_str(), owner) {
            ("reserved", Some(id)) => Reservation::Reserved(id),
            ("empty", None) => Reservation::Empty,
            ("limited", None) => Reservation::Limited,
            ("stale", None) => Reservation::Stale,
            _ => return Err(sqlx::Error::Protocol("unknown reservation outcome".into())),
        })
    }

    /// Read only the reservation for this owner and exact worker ticket.
    pub async fn claim<'a>(
        self,
        pool: impl sqlx::PgExecutor<'a>,
        offer: &Ticket<'_>,
    ) -> sqlx::Result<Option<Claim>> {
        let row: Option<(String, i64, DateTime<Utc>)> =
            sqlx::query_as("SELECT inv,generation,until_at FROM cq_claim_v2($1,$2,$3,$4)")
                .bind(self.queue)
                .bind(self.boot)
                .bind(offer.worker)
                .bind(offer.number)
                .fetch_optional(pool)
                .await?;
        Ok(row.map(|(invocation, generation, until)| Claim {
            invocation,
            generation,
            until,
            owner: self,
            worker: offer.worker,
            ticket: offer.number,
        }))
    }

    /// A busy owner row must not stall other tickets on the claim client.
    /// Lock contention is a transient error, never a signal to retire.
    pub async fn try_heartbeat(self, db: &mut sqlx::PgConnection) -> sqlx::Result<bool> {
        sqlx::query_scalar(
            "SELECT cq_heartbeat_v2($1,$2) FROM (
            SELECT 1 FROM cq_owner WHERE queue_id=$1 AND owner=$2 AND dead_at IS NULL
            FOR NO KEY UPDATE NOWAIT
        ) AS live",
        )
        .bind(self.queue)
        .bind(self.boot)
        .fetch_optional(db)
        .await
        .map(|renewed| renewed.unwrap_or(false))
    }

    pub async fn heartbeat(self, pool: &PgPool) -> sqlx::Result<bool> {
        sqlx::query_scalar("SELECT cq_heartbeat_v2($1,$2)")
            .bind(self.queue)
            .bind(self.boot)
            .fetch_one(pool)
            .await
    }

    /// Waits for a lock as long as [`Self::reserve`] does.
    pub async fn drain<'a>(
        self,
        pool: impl sqlx::PgExecutor<'a>,
        worker: Uuid,
        connected: &[Uuid],
    ) -> sqlx::Result<bool> {
        sqlx::query_scalar(
            "SELECT cq_drain_v2($1,$2,$3)
               FROM (SELECT set_config('lock_timeout',least(nullif(extract(epoch FROM
                        current_setting('lock_timeout')::interval)*1000,0),$4)::bigint::text,
                        true) AS wait OFFSET 0) AS s
              WHERE s.wait IS NOT NULL",
        )
        .bind(self.queue)
        .bind(worker)
        .bind(connected)
        .bind(LOOKUP_LOCK_WAIT_MS)
        .fetch_one(pool)
        .await
    }
}

impl Claim {
    /// Only abandon after cancelling the Bind locally. Recovery sets
    /// abandoned to false so PostgreSQL also checks the claim deadline.
    pub async fn give_back<'a>(
        &self,
        pool: impl sqlx::PgExecutor<'a>,
        abandoned: bool,
    ) -> sqlx::Result<bool> {
        sqlx::query_scalar("SELECT cq_return_v2($1,$2,$3,$4,$5,$6,$7)")
            .bind(self.owner.queue)
            .bind(&self.invocation)
            .bind(self.owner.boot)
            .bind(self.generation)
            .bind(self.worker)
            .bind(self.ticket)
            .bind(abandoned)
            .fetch_one(pool)
            .await
    }

    /// Lock the run first, reauthorize and verify evidence, then seal.
    /// None requires rollback. Wait for a successful COMMIT before Open.
    pub async fn seal(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        ready_left_ms: i32,
    ) -> sqlx::Result<Option<DateTime<Utc>>> {
        sqlx::query_scalar("SELECT cq_seal_v2($1,$2,$3,$4,$5,$6,$7)")
            .bind(self.owner.queue)
            .bind(&self.invocation)
            .bind(self.owner.boot)
            .bind(self.generation)
            .bind(self.worker)
            .bind(self.ticket)
            .bind(ready_left_ms)
            .fetch_one(&mut **tx)
            .await
    }

    pub async fn cleaned(&self, pool: &PgPool) -> sqlx::Result<bool> {
        sqlx::query_scalar("SELECT cq_cleaned_v2($1,$2,$3,$4)")
            .bind(self.owner.queue)
            .bind(self.worker)
            .bind(self.ticket)
            .bind(self.generation)
            .fetch_one(pool)
            .await
    }
}

/// Capture the exact state before taking any evidence or invocation locks.
#[derive(sqlx::FromRow)]
pub struct LockedRun {
    queue_id: i64,
    invocation_id: String,
    owner: Uuid,
    gen: i64,
    state: String,
    worker: Option<Uuid>,
    ticket: Option<i64>,
}

impl LockedRun {
    pub async fn lock(
        tx: &mut Transaction<'_, Postgres>,
        owner: Owner,
        invocation: &str,
    ) -> sqlx::Result<Self> {
        sqlx::query_as(
            "SELECT queue_id,invocation_id,owner,gen,state,worker,ticket
            FROM cq_run WHERE queue_id=$1 AND owner=$2 AND invocation_id=$3 FOR UPDATE",
        )
        .bind(owner.queue)
        .bind(owner.boot)
        .bind(invocation)
        .fetch_one(&mut **tx)
        .await
    }

    /// Call after Completion::save in the same transaction.
    pub async fn finish(
        self,
        tx: &mut Transaction<'_, Postgres>,
        uncertain: bool,
    ) -> sqlx::Result<()> {
        sqlx::query("SELECT cq_finish_v2($1,$2,$3,$4,$5,$6,$7,$8)")
            .bind(self.queue_id)
            .bind(self.invocation_id)
            .bind(self.owner)
            .bind(self.gen)
            .bind(self.state)
            .bind(self.worker)
            .bind(self.ticket)
            .bind(uncertain)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}

/// Reclaim only abandoned or expired work. Use a short, bounded batch.
pub async fn recover(pool: &PgPool, queue: i64, batch: i32) -> sqlx::Result<i32> {
    sqlx::query_scalar("SELECT cq_recover_v2($1,$2)")
        .bind(queue)
        .bind(batch)
        .fetch_one(pool)
        .await
}

/// Call only from an observer with uninterrupted database health.
pub async fn mark_dead(pool: &PgPool, queue: i64, candidate: Uuid) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT cq_mark_dead_v2($1,$2)")
        .bind(queue)
        .bind(candidate)
        .fetch_one(pool)
        .await
}

pub async fn reap(
    pool: &PgPool,
    queue: i64,
    invocation: &str,
    generation: i64,
) -> sqlx::Result<bool> {
    sqlx::query_scalar("SELECT cq_reap_v2($1,$2,$3)")
        .bind(queue)
        .bind(invocation)
        .bind(generation)
        .fetch_one(pool)
        .await
}
