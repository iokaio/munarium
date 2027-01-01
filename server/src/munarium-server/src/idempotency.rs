// SPDX-License-Identifier: Apache-2.0
//! Stored results of commands. A repeated command with the same key gets the
//! result of the first one.
use munarium_core::{KernelError, Result};
use std::collections::HashMap;
use tokio::sync::Mutex;

/// Every Server reads the same table, so a repeated command may reach another
/// one. `cleanup` removes a record after MUNARIUM_IDEMPOTENCY_TTL_SECS.
pub struct Records {
    pool: Option<sqlx::PgPool>,
    /// The records of the memory store.
    memory: Mutex<HashMap<(String, String), Record>>,
}

struct Record {
    request_hash: String,
    response: String,
}

impl Records {
    pub(crate) fn new(pool: Option<sqlx::PgPool>) -> Self {
        Self {
            pool,
            memory: Mutex::default(),
        }
    }

    /// The stored result of this key. Without one the caller runs the command
    /// and then calls `store`.
    pub async fn check(
        &self,
        tenant: &str,
        key: &str,
        request_hash: &str,
    ) -> Result<Option<String>> {
        if let Some(pool) = &self.pool {
            let row: Option<(String, String)> = sqlx::query_as(
                "SELECT request_hash, response_body FROM idempotency_keys
                  WHERE tenant_id = $1 AND key = $2",
            )
            .bind(tenant)
            .bind(key)
            .fetch_optional(pool)
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
            return match row {
                Some((stored_hash, body)) if stored_hash == request_hash => Ok(Some(body)),
                Some(_) => Err(KernelError::IdempotencyMismatch),
                None => Ok(None),
            };
        }
        let map = self.memory.lock().await;
        match map.get(&(tenant.to_string(), key.to_string())) {
            Some(rec) if rec.request_hash == request_hash => Ok(Some(rec.response.clone())),
            Some(_) => Err(KernelError::IdempotencyMismatch),
            None => Ok(None),
        }
    }

    pub async fn store(&self, tenant: &str, key: &str, request_hash: &str, response: &str) {
        #[cfg(test)]
        crate::crash_recovery::receipt_barrier(request_hash, response);
        if let Some(pool) = &self.pool {
            // Recorded after the command completes (documented retry
            // contract); a concurrent duplicate keeps the first record.
            let result = sqlx::query(
                "INSERT INTO idempotency_keys (tenant_id, key, request_hash, response_body, status_code)
                 VALUES ($1, $2, $3, $4, 200)
                 ON CONFLICT (tenant_id, key) DO NOTHING",
            )
            .bind(tenant)
            .bind(key)
            .bind(request_hash)
            .bind(response)
            .execute(pool)
            .await;
            if let Err(e) = result {
                tracing::warn!(error = %e, "idempotency record insert failed");
            }
            #[cfg(test)]
            crate::crash_recovery::barrier("receipt_persisted");
            return;
        }
        self.memory.lock().await.insert(
            (tenant.to_string(), key.to_string()),
            Record {
                request_hash: request_hash.to_string(),
                response: response.to_string(),
            },
        );
    }
}
