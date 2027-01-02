// SPDX-License-Identifier: Apache-2.0
//! Claims of commands before they run. A tenant opts in. A claim without an
//! outcome stays unresolved: nobody may repeat the command on the assumption
//! that it did not run.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::{KernelError, Result};
use sqlx::PgPool;

pub async fn enabled(pool: &PgPool, tenant: &str) -> Result<bool> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM command_recovery_policies WHERE tenant_id = $1)",
    )
    .bind(tenant)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

pub async fn enable(pool: &PgPool, tenant: &str) -> Result<()> {
    sqlx::query(
        "INSERT INTO command_recovery_policies (tenant_id) VALUES ($1) ON CONFLICT DO NOTHING",
    )
    .bind(tenant)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// A command as its caller names it. The key belongs to one operation with
/// one request.
#[derive(Clone, Copy)]
pub struct Command<'a> {
    pub tenant: &'a str,
    pub key: &'a str,
    pub operation: &'a str,
    pub hash: &'a str,
}

pub enum Claim {
    /// Only this caller may run the command.
    New,
    /// The command ran and gave this answer.
    Completed(String),
    /// Somebody claimed it and recorded no outcome.
    Unresolved,
}

impl Command<'_> {
    /// Claim the command before it runs. A key that another operation or
    /// request used is an error.
    pub async fn claim(&self, pool: &PgPool) -> Result<Claim> {
        let mut tx = pool.begin().await.map_err(storage_err)?;
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended('command-recovery/' || $1 || '/' || $2, 0))",
        )
        .bind(self.tenant)
        .bind(self.key)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        let claimed: Option<(String, String, Option<String>)> = sqlx::query_as(
            "SELECT operation, request_hash, response_body FROM command_receipts
              WHERE tenant_id=$1 AND key=$2",
        )
        .bind(self.tenant)
        .bind(self.key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage_err)?;
        if let Some((operation, hash, body)) = claimed {
            if operation != self.operation || hash != self.hash {
                return Err(KernelError::IdempotencyMismatch);
            }
            return Ok(body.map_or(Claim::Unresolved, Claim::Completed));
        }
        // Completed legacy receipts remain readable. They are not promoted into
        // evidence that their execution had a durable pre-dispatch claim.
        let legacy: Option<(String, String)> = sqlx::query_as(
            "SELECT request_hash, response_body FROM idempotency_keys WHERE tenant_id=$1 AND key=$2",
        )
        .bind(self.tenant)
        .bind(self.key)
        .fetch_optional(&mut *tx)
        .await
        .map_err(storage_err)?;
        if let Some((hash, body)) = legacy {
            return if hash == self.hash {
                Ok(Claim::Completed(body))
            } else {
                Err(KernelError::IdempotencyMismatch)
            };
        }
        sqlx::query(
            "INSERT INTO command_receipts (tenant_id,key,operation,request_hash,state)
             VALUES ($1,$2,$3,$4,'unresolved')",
        )
        .bind(self.tenant)
        .bind(self.key)
        .bind(self.operation)
        .bind(self.hash)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        crate::audit_split::receipts::record(
            &mut tx,
            self.tenant,
            &format!("command-claim:{}", self.hash),
            self.operation,
        )
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(Claim::New)
    }

    /// Record the answer of the command, also for callers that know only
    /// idempotency keys. False if there is no unresolved claim for it.
    pub async fn complete(&self, pool: &PgPool, body: &str) -> Result<bool> {
        let mut tx = pool.begin().await.map_err(storage_err)?;
        let updated = sqlx::query(
            "UPDATE command_receipts SET state='completed', response_body=$5, completed_at=now()
              WHERE tenant_id=$1 AND key=$2 AND operation=$3 AND request_hash=$4
                AND state='unresolved'",
        )
        .bind(self.tenant)
        .bind(self.key)
        .bind(self.operation)
        .bind(self.hash)
        .bind(body)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        if updated.rows_affected() != 1 {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO idempotency_keys (tenant_id,key,request_hash,response_body,status_code)
             VALUES ($1,$2,$3,$4,200) ON CONFLICT (tenant_id,key) DO NOTHING",
        )
        .bind(self.tenant)
        .bind(self.key)
        .bind(self.hash)
        .bind(body)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        crate::audit_split::receipts::record(
            &mut tx,
            self.tenant,
            &format!("command-complete:{}", self.hash),
            self.operation,
        )
        .await
        .map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(true)
    }
}

#[derive(sqlx::FromRow)]
pub struct Receipt {
    pub operation: String,
    /// `unresolved` or `completed`.
    pub state: String,
    pub created_at: DateTime<Utc>,
    pub completed_at: Option<DateTime<Utc>>,
}

pub async fn find(pool: &PgPool, tenant: &str, key: &str) -> Result<Option<Receipt>> {
    sqlx::query_as(
        "SELECT operation,state,created_at,completed_at FROM command_receipts
          WHERE tenant_id=$1 AND key=$2",
    )
    .bind(tenant)
    .bind(key)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}
