// SPDX-License-Identifier: Apache-2.0
//! The rpm and tpm limits of a provider configuration, counted for all
//! replicas together in one row (migration 0137). Replicas can start and stop
//! at any time, because no replica has a share of its own.
use crate::storage_err;
use munarium_core::{KernelError, Result};
use sqlx::PgConnection;

/// Counts one call with `tokens` estimated tokens, or refuses it and counts
/// nothing. The first call after a full minute starts the next window.
///
/// The row lock lasts for this one statement. Waiting calls read the clock
/// when they hold the lock, so they see a window that ended while they waited.
/// A window that lies in the future, as after a failover to a clock that is
/// behind, counts as ended too. The count is only useful for a minute, so the
/// commit does not wait for the disk.
pub async fn admit(
    db: &mut PgConnection,
    tenant: &str,
    config: &str,
    rpm: Option<u32>,
    tpm: Option<u32>,
    tokens: u64,
) -> Result<()> {
    let counted = sqlx::query(
        "INSERT INTO provider_rate_windows AS w (tenant_id, config_name, started_at, requests, tokens)
         SELECT $1, $2, clock_timestamp(), 1, $3
           FROM (SELECT set_config('synchronous_commit', 'off', true)) AS fast
          WHERE $5::bigint IS NULL OR $3 <= $5
         ON CONFLICT (tenant_id, config_name) DO UPDATE SET
             (started_at, requests, tokens) = (
                 SELECT CASE WHEN ended THEN clock_timestamp() ELSE w.started_at END,
                        CASE WHEN ended THEN 1 ELSE w.requests + 1 END,
                        CASE WHEN ended THEN $3 ELSE LEAST(w.tokens::numeric + $3, 9223372036854775807)::bigint END
                   FROM (SELECT abs(extract(epoch FROM clock_timestamp() - w.started_at)) >= 60 AS ended) AS clock)
          WHERE abs(extract(epoch FROM clock_timestamp() - w.started_at)) >= 60
             OR (($4::bigint IS NULL OR w.requests < $4)
                 AND ($5::bigint IS NULL OR w.tokens::numeric + $3 <= $5))",
    )
    .bind(tenant)
    .bind(config)
    .bind(i64::try_from(tokens).unwrap_or(i64::MAX))
    .bind(rpm.map(i64::from))
    .bind(tpm.map(i64::from))
    .execute(&mut *db)
    .await
    .map_err(storage_err)?
    .rows_affected();
    if counted == 1 {
        return Ok(());
    }
    // Only for the text: which of the two limits it was.
    let requests: Option<i64> = sqlx::query_scalar(
        "SELECT requests FROM provider_rate_windows WHERE tenant_id = $1 AND config_name = $2",
    )
    .bind(tenant)
    .bind(config)
    .fetch_optional(db)
    .await
    .map_err(storage_err)?;
    Err(KernelError::RateLimited(match (rpm, tpm) {
        (Some(rpm), None) => format!("rpm budget {rpm} exhausted"),
        (Some(rpm), _) if requests.is_some_and(|n| n >= i64::from(rpm)) => {
            format!("rpm budget {rpm} exhausted")
        }
        (_, tpm) => format!("tpm budget {} exhausted", tpm.unwrap_or_default()),
    }))
}
