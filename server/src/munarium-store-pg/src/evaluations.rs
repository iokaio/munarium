// SPDX-License-Identifier: Apache-2.0
//! Frozen evaluations that an operator starts in the console (migration 0170).
//!
//! `evaluation_keys` holds the expected answers. Only this file names that
//! table, which a test of the Server checks. Two functions read it: `key` for the
//! grader, and `keys` for a person who may start runs.
//! A [`Question`] is all that the part which asks receives, and it has no key.
//!
//! A question is the unit of work. A Server takes it under a lease, commits
//! `asked` before it sends the turn, and records the outcome. If the lease ends
//! before `asked`, another Server takes the question. If it ends afterwards,
//! the question becomes `interrupted` and is never asked again.

use crate::storage_err;
use munarium_core::{KernelError, Result};
use serde_json::{json, Value};
use sqlx::{FromRow, PgExecutor, PgPool, PgTransaction};
use std::time::Duration;
use uuid::Uuid;

/// A question that is not renewed for this long is free again.
pub const LEASE: Duration = Duration::from_secs(60);

/// A run to be stored, with one key for each question.
pub struct NewRun<'a> {
    pub tenant: &'a str,
    pub id: &'a str,
    pub runbook_ref: &'a str,
    pub plan: &'a Value,
    pub outline: &'a Value,
    pub file_hash: &'a str,
    pub starter: &'a Value,
    pub created_by: &'a str,
    pub parallel: i32,
    pub delete_keys: bool,
    /// ID, text, split and expectation of each question.
    pub cases: Vec<(&'a str, &'a str, &'a str, &'a Value)>,
}

#[derive(Debug, Clone, FromRow)]
pub struct Run {
    pub id: String,
    pub runbook_ref: String,
    pub plan: Value,
    pub created_by: String,
    pub parallel: i32,
    pub delete_keys: bool,
    pub keys_deleted_at: Option<String>,
    pub state: String,
    pub stop: String,
    pub manifest: Option<Value>,
    pub result: Option<Value>,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub questions: i64,
    pub done: i64,
    pub passed: i64,
    pub failed: i64,
}

/// One question in the hands of this Server.
#[derive(Debug, Clone, FromRow)]
pub struct Question {
    pub tenant_id: String,
    pub run_id: String,
    pub ordinal: i32,
    pub question_id: String,
    pub ask: String,
    pub split: String,
    pub runbook_ref: String,
    pub plan: Value,
    pub starter: Value,
    pub created_by: String,
    pub holder: Uuid,
}

/// A question with its outcome, for a page of results.
#[derive(Debug, Clone, FromRow)]
pub struct Row {
    pub ordinal: i32,
    pub question_id: String,
    pub ask: String,
    pub split: String,
    pub state: String,
    pub session_id: Option<String>,
    pub outcome: Option<Value>,
    pub evidence: Option<Value>,
}

const RUN: &str = "SELECT r.id, r.runbook_ref, r.plan, r.created_by, r.parallel, r.delete_keys,
        r.keys_deleted_at::text, r.state, r.stop, r.manifest, r.result, r.created_at::text,
        r.started_at::text, r.finished_at::text, n.questions, n.done, n.passed, n.failed
   FROM evaluation_runs r, LATERAL (
        SELECT count(*) AS questions, count(o.ordinal) AS done,
               count(*) FILTER (WHERE o.outcome->'score'->>'outcome' = 'passed') AS passed,
               count(*) FILTER (WHERE o.outcome->'score'->>'outcome' = 'failed') AS failed
          FROM evaluation_questions q
          LEFT JOIN evaluation_outcomes o USING (tenant_id, run_id, ordinal)
         WHERE q.tenant_id = r.tenant_id AND q.run_id = r.id) n
  WHERE r.tenant_id = $1";

fn missing(id: &str) -> KernelError {
    KernelError::NotFound {
        kind: "evaluation",
        id: id.into(),
    }
}

/// Stores a run that has not started, its questions and its keys.
pub async fn create(pool: &PgPool, run: NewRun<'_>) -> Result<()> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    sqlx::query(
        "INSERT INTO evaluation_runs
           (tenant_id, id, runbook_ref, plan, outline, file_hash, starter, created_by, parallel, delete_keys)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(run.tenant)
    .bind(run.id)
    .bind(run.runbook_ref)
    .bind(run.plan)
    .bind(run.outline)
    .bind(run.file_hash)
    .bind(run.starter)
    .bind(run.created_by)
    .bind(run.parallel)
    .bind(run.delete_keys)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    let column = |f: fn(&(&str, &str, &str, &Value)) -> String| -> Vec<String> {
        run.cases.iter().map(f).collect()
    };
    sqlx::query(
        "INSERT INTO evaluation_questions (tenant_id, run_id, ordinal, question_id, ask, split)
         SELECT $1, $2, n - 1, id, ask, split
           FROM unnest($3::text[], $4::text[], $5::text[]) WITH ORDINALITY AS q(id, ask, split, n)",
    )
    .bind(run.tenant)
    .bind(run.id)
    .bind(column(|c| c.0.into()))
    .bind(column(|c| c.1.into()))
    .bind(column(|c| c.2.into()))
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    let keys: Vec<Value> = run.cases.iter().map(|c| c.3.clone()).collect();
    sqlx::query(
        "INSERT INTO evaluation_keys (tenant_id, run_id, ordinal, expectation)
         SELECT $1, $2, n - 1, key FROM unnest($3::jsonb[]) WITH ORDINALITY AS k(key, n)",
    )
    .bind(run.tenant)
    .bind(run.id)
    .bind(keys)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    tx.commit().await.map_err(storage_err)
}

/// Whether a source of the tenant has exactly the content of this file.
pub async fn copied(pool: &PgPool, tenant: &str, file_hash: &str) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM sources WHERE tenant_id = $1 AND content_hash = $2)",
    )
    .bind(tenant)
    .bind(file_hash)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// Starts a prepared run or continues a stopped one in the name of `starter`.
pub async fn start(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    starter: &Value,
    by: &str,
) -> Result<bool> {
    let updated = sqlx::query(
        "UPDATE evaluation_runs r
            SET state = 'active', stop = '', starter = $3, created_by = $4, next_at = now(),
                started_at = COALESCE(started_at, now())
          WHERE tenant_id = $1 AND id = $2 AND state IN ('prepared','stopped')
            AND NOT EXISTS (SELECT FROM sources s
                             WHERE s.tenant_id = r.tenant_id AND s.content_hash = r.file_hash)",
    )
    .bind(tenant)
    .bind(id)
    .bind(starter)
    .bind(by)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(updated.rows_affected() == 1)
}

/// Takes no more questions for this run. Those under way still finish. With
/// `last` the run ends for good.
pub async fn stop(
    pool: impl PgExecutor<'_>,
    tenant: &str,
    id: &str,
    reason: &str,
    last: bool,
) -> Result<bool> {
    let updated = sqlx::query(
        "UPDATE evaluation_runs
            SET state = CASE WHEN $4 THEN 'ending' ELSE 'stopped' END, stop = $3, next_at = now()
          WHERE tenant_id = $1 AND id = $2
            AND (state = 'active' OR ($4 AND state = 'stopped'))",
    )
    .bind(tenant)
    .bind(id)
    .bind(reason)
    .bind(last)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(updated.rows_affected() == 1)
}

/// Deletes the keys of a run that is not at work and keeps its scores. A
/// stopped run then ends, because nothing more can be graded.
pub async fn delete_keys(pool: &PgPool, tenant: &str, id: &str) -> Result<bool> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    let updated = sqlx::query(
        "UPDATE evaluation_runs r
            SET file_hash = NULL, keys_deleted_at = now(), next_at = now(),
                state = CASE WHEN state = 'stopped' THEN 'ending' ELSE state END
          WHERE tenant_id = $1 AND id = $2 AND state IN ('stopped','finished')
            AND keys_deleted_at IS NULL
            AND NOT EXISTS (SELECT FROM evaluation_questions q
                             WHERE q.tenant_id = r.tenant_id AND q.run_id = r.id AND q.state = 'asked')",
    )
    .bind(tenant)
    .bind(id)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    if updated.rows_affected() == 0 {
        return Ok(false);
    }
    sqlx::query("DELETE FROM evaluation_keys WHERE tenant_id = $1 AND run_id = $2")
        .bind(tenant)
        .bind(id)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
    tx.commit().await.map_err(storage_err)?;
    Ok(true)
}

/// Deletes a run that is not at work, with its questions, keys and outcomes.
pub async fn delete(pool: &PgPool, tenant: &str, id: &str) -> Result<bool> {
    let deleted = sqlx::query(
        "DELETE FROM evaluation_runs r
          WHERE tenant_id = $1 AND id = $2 AND state IN ('prepared','stopped','finished')
            AND NOT EXISTS (SELECT FROM evaluation_questions q
                             WHERE q.tenant_id = r.tenant_id AND q.run_id = r.id AND q.state = 'asked')",
    )
    .bind(tenant)
    .bind(id)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(deleted.rows_affected() == 1)
}

pub async fn run(pool: &PgPool, tenant: &str, id: &str) -> Result<Run> {
    sqlx::query_as(&format!("{RUN} AND r.id = $2"))
        .bind(tenant)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)?
        .ok_or_else(|| missing(id))
}

/// The newest runs first. `before` is the ID of the last run of a page.
pub async fn runs(
    pool: &PgPool,
    tenant: &str,
    before: Option<&str>,
    limit: i64,
) -> Result<Vec<Run>> {
    sqlx::query_as(&format!(
        "{RUN}
           AND ($2::text IS NULL OR (r.created_at, r.id) <
               (SELECT b.created_at, b.id FROM evaluation_runs b WHERE b.tenant_id = $1 AND b.id = $2))
         ORDER BY r.created_at DESC, r.id DESC LIMIT $3"
    ))
    .bind(tenant)
    .bind(before)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Questions after `after`, in the order of the file.
pub async fn rows(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    after: Option<i32>,
    limit: Option<i64>,
) -> Result<Vec<Row>> {
    sqlx::query_as(
        "SELECT q.ordinal, q.question_id, q.ask, q.split, q.state, q.session_id, o.outcome, o.evidence
           FROM evaluation_questions q
           LEFT JOIN evaluation_outcomes o USING (tenant_id, run_id, ordinal)
          WHERE q.tenant_id = $1 AND q.run_id = $2 AND q.ordinal > $3
          ORDER BY q.ordinal LIMIT $4",
    )
    .bind(tenant)
    .bind(id)
    .bind(after.unwrap_or(-1))
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// The kinds of expectation of each question, for the measures.
pub async fn outline(pool: &PgPool, tenant: &str, id: &str) -> Result<Value> {
    sqlx::query_scalar("SELECT outline FROM evaluation_runs WHERE tenant_id = $1 AND id = $2")
        .bind(tenant)
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)?
        .ok_or_else(|| missing(id))
}

/// The answers to these questions as their sessions have them.
pub async fn answers(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    ordinals: &[i32],
) -> Result<Vec<(i32, Option<String>)>> {
    sqlx::query_as(
        "SELECT q.ordinal, t.completion->>'text' FROM evaluation_questions q
           JOIN session_turns t ON t.tenant_id = q.tenant_id AND t.session_id = q.session_id
                               AND t.ordinal = 1
          WHERE q.tenant_id = $1 AND q.run_id = $2 AND q.ordinal = ANY($3)",
    )
    .bind(tenant)
    .bind(id)
    .bind(ordinals)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// The keys of these questions, for a person who may start runs.
pub async fn keys(
    pool: &PgPool,
    tenant: &str,
    id: &str,
    ordinals: &[i32],
) -> Result<Vec<(i32, Value)>> {
    sqlx::query_as(
        "SELECT ordinal, expectation FROM evaluation_keys
          WHERE tenant_id = $1 AND run_id = $2 AND ordinal = ANY($3)",
    )
    .bind(tenant)
    .bind(id)
    .bind(ordinals)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

// ---------------------------------------------------------------------------
// the work of a Server
// ---------------------------------------------------------------------------

/// Takes the next question of the run that has waited longest. No other
/// Server takes questions of the same run meanwhile, so that `parallel` holds.
pub async fn take(pool: &PgPool) -> Result<Option<Question>> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    let run: Option<(String, String)> = sqlx::query_as(
        "SELECT r.tenant_id, r.id FROM evaluation_runs r
          WHERE r.state = 'active' AND r.next_at <= now()
            AND EXISTS (SELECT FROM evaluation_questions q
                         WHERE q.tenant_id = r.tenant_id AND q.run_id = r.id
                           AND (q.state = 'waiting' OR (q.state = 'taken' AND q.lease_until < now())))
            AND (SELECT count(*) FROM evaluation_questions q
                  WHERE q.tenant_id = r.tenant_id AND q.run_id = r.id
                    AND q.state IN ('taken','asked') AND q.lease_until >= now()) < r.parallel
          ORDER BY r.next_at LIMIT 1 FOR UPDATE OF r SKIP LOCKED",
    )
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?;
    let Some((tenant, id)) = run else {
        return Ok(None);
    };
    sqlx::query(
        "UPDATE evaluation_runs SET next_at = clock_timestamp() WHERE tenant_id = $1 AND id = $2",
    )
    .bind(&tenant)
    .bind(&id)
    .execute(&mut *tx)
    .await
    .map_err(storage_err)?;
    // Counted again under the lock: another Server may have taken one between
    // the snapshot of the first statement and its lock. The state is compared
    // on the row itself too. Its holder may mark it as asked while this
    // statement waits for the row, and then it must not be taken.
    let question = sqlx::query_as(
        "WITH mine AS (
             UPDATE evaluation_questions q
                SET state = 'taken', holder = $3, lease_until = now() + make_interval(secs => $4)
              WHERE q.tenant_id = $1 AND q.run_id = $2
                AND (q.state = 'waiting' OR (q.state = 'taken' AND q.lease_until < now()))
                AND q.ordinal = (
                    SELECT min(f.ordinal) FROM evaluation_questions f
                     WHERE f.tenant_id = $1 AND f.run_id = $2
                       AND (f.state = 'waiting' OR (f.state = 'taken' AND f.lease_until < now())))
                AND (SELECT count(*) FROM evaluation_questions b
                      WHERE b.tenant_id = $1 AND b.run_id = $2
                        AND b.state IN ('taken','asked') AND b.lease_until >= now())
                    < (SELECT parallel FROM evaluation_runs WHERE tenant_id = $1 AND id = $2)
             RETURNING q.*)
         SELECT m.tenant_id, m.run_id, m.ordinal, m.question_id, m.ask, m.split, m.holder,
                r.runbook_ref, r.plan, r.starter, r.created_by
           FROM mine m JOIN evaluation_runs r ON r.tenant_id = m.tenant_id AND r.id = m.run_id",
    )
    .bind(&tenant)
    .bind(&id)
    .bind(Uuid::now_v7())
    .bind(LEASE.as_secs_f64())
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?;
    tx.commit().await.map_err(storage_err)?;
    Ok(question)
}

/// Questions whose Server stopped after it had sent them. They count as
/// interrupted.
pub async fn settle_lost(pool: &PgPool) -> Result<u64> {
    let outcome = json!({"status":"interrupted","reason":"started without a saved outcome"});
    let settled = sqlx::query(
        "WITH lost AS (
             UPDATE evaluation_questions
                SET state = 'done', holder = NULL, lease_until = NULL
              WHERE state = 'asked' AND lease_until < now()
             RETURNING tenant_id, run_id, ordinal)
         INSERT INTO evaluation_outcomes (tenant_id, run_id, ordinal, outcome, evidence)
         SELECT tenant_id, run_id, ordinal, $1, '[]' FROM lost",
    )
    .bind(outcome)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(settled.rows_affected())
}

/// Runs without any question left to ask or to wait for.
pub async fn complete(pool: &PgPool) -> Result<Vec<(String, String)>> {
    sqlx::query_as(
        "SELECT r.tenant_id, r.id FROM evaluation_runs r
          WHERE r.state IN ('active','ending') AND r.next_at <= now()
            AND NOT EXISTS (SELECT FROM evaluation_questions q
                             WHERE q.tenant_id = r.tenant_id AND q.run_id = r.id
                               AND (q.state = 'asked' OR (r.state = 'active' AND q.state <> 'done')))
          ORDER BY r.next_at LIMIT 10",
    )
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// Puts off a run whose result could not be stored, so that the runs after it
/// have their turn.
pub async fn put_off(pool: &PgPool, tenant: &str, id: &str, pause: Duration) -> Result<()> {
    sqlx::query(
        "UPDATE evaluation_runs SET next_at = now() + make_interval(secs => $3)
          WHERE tenant_id = $1 AND id = $2 AND state IN ('active','ending')",
    )
    .bind(tenant)
    .bind(id)
    .bind(pause.as_secs_f64())
    .execute(pool)
    .await
    .map(drop)
    .map_err(storage_err)
}

/// Stores the result of a run once and, if its starter chose so, deletes its
/// keys in the same transaction.
pub async fn finish(pool: &PgPool, tenant: &str, id: &str, result: &Value) -> Result<bool> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    let forget: Option<bool> = sqlx::query_scalar(
        "UPDATE evaluation_runs
            SET state = 'finished', result = $3, finished_at = now(),
                file_hash = CASE WHEN delete_keys THEN NULL ELSE file_hash END,
                keys_deleted_at = CASE WHEN delete_keys THEN COALESCE(keys_deleted_at, now())
                                       ELSE keys_deleted_at END
          WHERE tenant_id = $1 AND id = $2 AND state IN ('active','ending')
         RETURNING delete_keys",
    )
    .bind(tenant)
    .bind(id)
    .bind(result)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?;
    if forget == Some(true) {
        sqlx::query("DELETE FROM evaluation_keys WHERE tenant_id = $1 AND run_id = $2")
            .bind(tenant)
            .bind(id)
            .execute(&mut *tx)
            .await
            .map_err(storage_err)?;
    }
    tx.commit().await.map_err(storage_err)?;
    Ok(forget.is_some())
}

impl Question {
    /// Keeps the question for another lease. False if it passed to another
    /// Server or its run was deleted. A lease that ended is renewed as long as
    /// nobody took or settled the question, because its holder is the same.
    pub async fn renew(&self, pool: &PgPool) -> Result<bool> {
        self.held(
            sqlx::query(
                "UPDATE evaluation_questions SET lease_until = now() + make_interval(secs => $5)
                  WHERE tenant_id = $1 AND run_id = $2 AND ordinal = $3 AND holder = $4",
            ),
            pool,
            |q| q.bind(LEASE.as_secs_f64()),
        )
        .await
    }

    /// Gives back a question that was not asked. Its run waits for `pause`.
    pub async fn release(&self, pool: &PgPool, pause: Duration) -> Result<()> {
        let mut tx = pool.begin().await.map_err(storage_err)?;
        self.lock_run(&mut tx).await?;
        sqlx::query(
            "WITH back AS (
                 UPDATE evaluation_questions
                    SET state = 'waiting', holder = NULL, lease_until = NULL
                  WHERE tenant_id = $1 AND run_id = $2 AND ordinal = $3 AND holder = $4
                    AND state = 'taken' RETURNING 1)
             UPDATE evaluation_runs SET next_at = now() + make_interval(secs => $5)
              WHERE tenant_id = $1 AND id = $2 AND state = 'active' AND EXISTS (SELECT FROM back)",
        )
        .bind(&self.tenant_id)
        .bind(&self.run_id)
        .bind(self.ordinal)
        .bind(self.holder)
        .bind(pause.as_secs_f64())
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)
    }

    /// The run is locked before its questions, as `take` does it.
    async fn lock_run(&self, tx: &mut PgTransaction<'_>) -> Result<()> {
        sqlx::query("SELECT FROM evaluation_runs WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
            .bind(&self.tenant_id)
            .bind(&self.run_id)
            .execute(&mut **tx)
            .await
            .map(drop)
            .map_err(storage_err)
    }

    /// Freezes the pins of the run with its first question and returns those
    /// that hold.
    pub async fn freeze(&self, pool: &PgPool, manifest: &Value) -> Result<Value> {
        sqlx::query_scalar(
            "UPDATE evaluation_runs SET manifest = COALESCE(manifest, $3)
              WHERE tenant_id = $1 AND id = $2 RETURNING manifest",
        )
        .bind(&self.tenant_id)
        .bind(&self.run_id)
        .bind(manifest)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)?
        .ok_or_else(|| missing(&self.run_id))
    }

    /// The start marker. Only if it is committed may the turn be sent, and
    /// only once. False if the run stopped or the question passed on.
    pub async fn mark(&self, pool: &PgPool, session: &str) -> Result<bool> {
        self.held(
            sqlx::query(
                "UPDATE evaluation_questions q SET state = 'asked', session_id = $5,
                        lease_until = now() + make_interval(secs => $6)
                  WHERE q.tenant_id = $1 AND q.run_id = $2 AND q.ordinal = $3 AND q.holder = $4
                    AND q.state = 'taken' AND q.lease_until >= now()
                    AND EXISTS (SELECT FROM evaluation_runs r
                                 WHERE r.tenant_id = $1 AND r.id = $2 AND r.state = 'active')",
            ),
            pool,
            |q| q.bind(session.to_owned()).bind(LEASE.as_secs_f64()),
        )
        .await
    }

    /// The expectation of this question. Only for the grader, after the turn.
    pub async fn key(&self, pool: &PgPool) -> Result<Option<Value>> {
        sqlx::query_scalar(
            "SELECT k.expectation FROM evaluation_keys k JOIN evaluation_questions q
                 USING (tenant_id, run_id, ordinal)
              WHERE k.tenant_id = $1 AND k.run_id = $2 AND k.ordinal = $3
                AND q.holder = $4 AND q.state = 'asked'",
        )
        .bind(&self.tenant_id)
        .bind(&self.run_id)
        .bind(self.ordinal)
        .bind(self.holder)
        .fetch_optional(pool)
        .await
        .map_err(storage_err)
    }

    /// Whether a text names a question of this run, as its file would.
    pub async fn names_question(&self, pool: &PgPool, text: &str) -> Result<bool> {
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT FROM evaluation_questions
              WHERE tenant_id = $1 AND run_id = $2
                AND (strpos($3, to_json(ask)::text) > 0 OR strpos($3, ask) > 0
                     OR strpos($3, to_json(question_id)::text) > 0))",
        )
        .bind(&self.tenant_id)
        .bind(&self.run_id)
        .bind(text)
        .fetch_one(pool)
        .await
        .map_err(storage_err)
    }

    /// Records the outcome once. False if another Server settled the question.
    /// A reason to stop the run, with `last` as in [`stop`], is stored in the
    /// same transaction. Otherwise the run could finish without it.
    pub async fn record(
        &self,
        pool: &PgPool,
        outcome: &Value,
        evidence: &Value,
        reason: Option<(&str, bool)>,
    ) -> Result<bool> {
        let mut tx = pool.begin().await.map_err(storage_err)?;
        self.lock_run(&mut tx).await?;
        let mine = self
            .held(
                sqlx::query(
                    "WITH mine AS (
                         UPDATE evaluation_questions
                            SET state = 'done', holder = NULL, lease_until = NULL
                          WHERE tenant_id = $1 AND run_id = $2 AND ordinal = $3 AND holder = $4
                            AND state = 'asked'
                         RETURNING tenant_id, run_id, ordinal)
                     INSERT INTO evaluation_outcomes (tenant_id, run_id, ordinal, outcome, evidence)
                     SELECT tenant_id, run_id, ordinal, $5, $6 FROM mine",
                ),
                &mut *tx,
                |q| q.bind(outcome.clone()).bind(evidence.clone()),
            )
            .await?;
        if let Some((reason, last)) = reason.filter(|_| mine) {
            stop(&mut *tx, &self.tenant_id, &self.run_id, reason, last).await?;
        }
        tx.commit().await.map_err(storage_err)?;
        Ok(mine)
    }

    async fn held<'q>(
        &'q self,
        query: PgQuery<'q>,
        pool: impl PgExecutor<'_>,
        rest: impl FnOnce(PgQuery<'q>) -> PgQuery<'q>,
    ) -> Result<bool> {
        let query = query
            .bind(&self.tenant_id)
            .bind(&self.run_id)
            .bind(self.ordinal)
            .bind(self.holder);
        let changed = rest(query).execute(pool).await.map_err(storage_err)?;
        Ok(changed.rows_affected() == 1)
    }
}

type PgQuery<'q> = sqlx::query::Query<'q, sqlx::Postgres, sqlx::postgres::PgArguments>;

/// What decides about the rights of a console session: the salted digest of
/// its credential, and the claims of a person who signed in.
pub async fn sign_in(
    pool: &PgPool,
    tenant: &str,
    session: &str,
) -> Result<Option<(String, Option<Value>)>> {
    sqlx::query_as(
        "SELECT s.credential_digest, i.mapping_inputs
           FROM console_sessions s LEFT JOIN console_oidc_identities i USING (session_id)
          WHERE s.tenant_id = $1 AND s.session_id = $2 AND s.revoked_at IS NULL",
    )
    .bind(tenant)
    .bind(session)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}
