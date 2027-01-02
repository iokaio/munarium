// SPDX-License-Identifier: Apache-2.0
//! The right of one Server to execute one run.
//!
//! A lease is a row of `runbook_runs`, renewed while the work goes on, and
//! never a database session, so it costs no connection and passes through a
//! transaction pooler. Transactions that write for a run call
//! [`RunLease::hold`] first. It takes a share lock that lets renewals pass and
//! makes a new owner wait for the commit, so a Server that lost its lease
//! cannot write after the next owner has begun.
//!
//! Server 1.6 marks an execution by a session lock on the same run. It starts
//! work only on a new run or on a step that awaits approval. Taking a lease
//! and starting an approved step therefore try that lock for their
//! transaction, which keeps both versions apart during a rolling update.

use crate::storage_err;
use munarium_core::{KernelError, Result};
use sqlx::{PgExecutor, PgPool, Postgres, Transaction};
use std::time::Duration;
use uuid::Uuid;

/// How long a lease lasts without renewal. Another Server can take the run
/// after that.
pub const LEASE: Duration = Duration::from_secs(30);

/// A lease that ended can still be renewed until somebody takes the run. After
/// an outage of the database the Servers that execute runs get this much time
/// before others look for runs without one.
const HEAD_START: Duration = Duration::from_secs(10);

/// The prefix of the error after a lease was lost or never granted. The
/// transports answer it as `run-locked`.
pub const LOCKED_PREFIX: &str = "run-locked: ";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunLease {
    pub tenant: String,
    pub run: String,
    pub token: Uuid,
}

/// The answer to a human approval.
#[derive(Debug)]
pub enum Approval {
    Granted(RunLease),
    /// Another Server executes the run.
    Locked,
    /// The state of a step that awaits nothing.
    NotAwaiting(String),
    NoStep,
}

/// A run whose lease ended before the run did.
#[derive(Debug)]
pub struct Interrupted {
    pub lease: RunLease,
    pub runbook_ref: String,
    pub version_id: Option<String>,
    /// Including this one, since the run last moved on.
    pub interruptions: i32,
}

fn lost(run: &str) -> KernelError {
    KernelError::InvalidInput(format!(
        "{LOCKED_PREFIX}this Server no longer holds the lease of run '{run}', and another may \
         continue it; poll GET /v1/runs/{run} and retry when it settles"
    ))
}

impl RunLease {
    /// The answer to a caller whose run was taken from this Server.
    pub fn lost(&self) -> KernelError {
        lost(&self.run)
    }

    /// Keeps the lease in this Server's hands until `tx` ends, or refuses.
    pub async fn hold(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        let held: Option<i32> = sqlx::query_scalar(
            "SELECT 1 FROM runbook_runs
              WHERE tenant_id = $1 AND id = $2 AND lease_token = $3
                FOR KEY SHARE",
        )
        .bind(&self.tenant)
        .bind(&self.run)
        .bind(self.token)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)?;
        held.map(drop).ok_or_else(|| self.lost())
    }

    /// Records the state of the run, or refuses without the lease.
    /// `moved_on` forgets earlier interruptions.
    pub async fn set_state(
        &self,
        db: impl PgExecutor<'_>,
        run_state: Option<&str>,
        moved_on: bool,
    ) -> Result<()> {
        let updated = sqlx::query(
            "UPDATE runbook_runs
                SET state = COALESCE($4, state),
                    interruptions = CASE WHEN $5 THEN 0 ELSE interruptions END
              WHERE tenant_id = $1 AND id = $2 AND lease_token = $3",
        )
        .bind(&self.tenant)
        .bind(&self.run)
        .bind(self.token)
        .bind(run_state)
        .bind(moved_on)
        .execute(db)
        .await
        .map_err(storage_err)?;
        if updated.rows_affected() == 0 {
            return Err(self.lost());
        }
        Ok(())
    }

    /// Refuses to start an approved step that a Server 1.6 starts too. Call it
    /// in the transaction that records the step as running, and before that.
    pub async fn no_earlier_version(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        ordinal: i32,
    ) -> Result<()> {
        // Only an approved step, because 1.6 also holds its lock while it
        // refuses an approval that came too late.
        let free: Option<bool> = sqlx::query_scalar(
            "SELECT CASE WHEN state = 'awaiting_approval'
                         THEN pg_try_advisory_xact_lock(hashtext($1), hashtext($2))
                         ELSE true END
               FROM runbook_steps
              WHERE tenant_id = $1 AND run_id = $2 AND ordinal = $3",
        )
        .bind(&self.tenant)
        .bind(&self.run)
        .bind(ordinal)
        .fetch_optional(&mut **tx)
        .await
        .map_err(storage_err)?;
        if free == Some(false) {
            return Err(self.lost());
        }
        Ok(())
    }

    /// Ends the lease. A run that is still 'running' stopped on an error that
    /// it could not record. The next Server continues it when the lease would
    /// have ended, which leaves the database time to recover.
    pub async fn release(&self, pool: &PgPool) -> Result<()> {
        sqlx::query(
            "UPDATE runbook_runs
                SET lease_owner = NULL, lease_token = NULL,
                    lease_until = CASE WHEN state = 'running' THEN lease_until END
              WHERE tenant_id = $1 AND id = $2 AND lease_token = $3",
        )
        .bind(&self.tenant)
        .bind(&self.run)
        .bind(self.token)
        .execute(pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }
}

/// Takes the lease of a run that `tx` has just created.
pub async fn start(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    run: &str,
    owner: &str,
) -> Result<RunLease> {
    Ok(grant(tx, tenant, run, owner, false).await?.lease)
}

/// Takes the lease for a step that awaits approval.
pub async fn take_approved(
    pool: &PgPool,
    tenant: &str,
    run: &str,
    ordinal: i32,
    owner: &str,
) -> Result<Approval> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    if !is_free(&mut tx, tenant, run, false).await? {
        return Ok(Approval::Locked);
    }
    let step: Option<String> = sqlx::query_scalar(
        "SELECT state FROM runbook_steps WHERE tenant_id = $1 AND run_id = $2 AND ordinal = $3",
    )
    .bind(tenant)
    .bind(run)
    .bind(ordinal)
    .fetch_optional(&mut *tx)
    .await
    .map_err(storage_err)?;
    match step {
        None => return Ok(Approval::NoStep),
        Some(state) if state != "awaiting_approval" => return Ok(Approval::NotAwaiting(state)),
        Some(_) => {}
    }
    let taken = grant(&mut tx, tenant, run, owner, false).await?;
    tx.commit().await.map_err(storage_err)?;
    Ok(Approval::Granted(taken.lease))
}

/// Takes over the run whose lease ended first, if there is one.
pub async fn take_interrupted(pool: &PgPool, owner: &str) -> Result<Option<Interrupted>> {
    // More than one, because others may be taken while this Server asks.
    let ended: Vec<(String, String)> = sqlx::query_as(
        "SELECT tenant_id, id FROM runbook_runs
          WHERE lease_until <= now() - make_interval(secs => $1) AND state = 'running'
          ORDER BY lease_until LIMIT 20",
    )
    .bind(HEAD_START.as_secs_f64())
    .fetch_all(pool)
    .await
    .map_err(storage_err)?;
    for (tenant, run) in ended {
        let taken = take_over(pool, &tenant, &run, owner).await?;
        if taken.is_some() {
            return Ok(taken);
        }
    }
    Ok(None)
}

/// Takes over this run if its lease ended before it did.
pub async fn take_over(
    pool: &PgPool,
    tenant: &str,
    run: &str,
    owner: &str,
) -> Result<Option<Interrupted>> {
    let mut tx = pool.begin().await.map_err(storage_err)?;
    if !is_free(&mut tx, tenant, run, true).await? {
        return Ok(None);
    }
    let taken = grant(&mut tx, tenant, run, owner, true).await?;
    tx.commit().await.map_err(storage_err)?;
    Ok(Some(taken))
}

/// Whether nobody executes the run, which stays so until `tx` ends.
async fn is_free(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    run: &str,
    interrupted: bool,
) -> Result<bool> {
    // FOR UPDATE meets the share lock of `hold`. A locked row belongs to a
    // Server that is writing for the run now. The lock of 1.6 comes second, so
    // that a refusal here never disturbs the Server that holds the lease.
    let row: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM runbook_runs
          WHERE tenant_id = $1 AND id = $2
            AND CASE WHEN $3 THEN lease_until <= now() AND state = 'running'
                     ELSE lease_until IS NULL OR lease_until <= now() END
            FOR UPDATE SKIP LOCKED",
    )
    .bind(tenant)
    .bind(run)
    .bind(interrupted)
    .fetch_optional(&mut **tx)
    .await
    .map_err(storage_err)?;
    if row.is_none() {
        return Ok(false);
    }
    sqlx::query_scalar("SELECT pg_try_advisory_xact_lock(hashtext($1), hashtext($2))")
        .bind(tenant)
        .bind(run)
        .fetch_one(&mut **tx)
        .await
        .map_err(storage_err)
}

async fn grant(
    tx: &mut Transaction<'_, Postgres>,
    tenant: &str,
    run: &str,
    owner: &str,
    interrupted: bool,
) -> Result<Interrupted> {
    let token = Uuid::new_v4();
    let (runbook_ref, version_id, interruptions) = sqlx::query_as(
        "UPDATE runbook_runs
            SET lease_owner = $3, lease_token = $4,
                lease_until = now() + make_interval(secs => $5),
                interruptions = interruptions + CASE WHEN $6 THEN 1 ELSE 0 END
          WHERE tenant_id = $1 AND id = $2
      RETURNING runbook_ref, version_id, interruptions",
    )
    .bind(tenant)
    .bind(run)
    .bind(owner)
    .bind(token)
    .bind(LEASE.as_secs_f64())
    .bind(interrupted)
    .fetch_one(&mut **tx)
    .await
    .map_err(storage_err)?;
    Ok(Interrupted {
        lease: RunLease {
            tenant: tenant.into(),
            run: run.into(),
            token,
        },
        runbook_ref,
        version_id,
        interruptions,
    })
}

/// Renews the leases of one Server and returns those it still holds. One that
/// ended is renewed as well: the same token means that nobody else has taken
/// the run since.
pub async fn renew(pool: &PgPool, tokens: &[Uuid]) -> Result<Vec<Uuid>> {
    sqlx::query_scalar(
        "UPDATE runbook_runs SET lease_until = now() + make_interval(secs => $2)
          WHERE lease_token = ANY($1) AND lease_until IS NOT NULL
      RETURNING lease_token",
    )
    .bind(tokens)
    .bind(LEASE.as_secs_f64())
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}
