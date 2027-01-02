// SPDX-License-Identifier: Apache-2.0
//! The model tokens that MCP calls reserve and use. One row for each request
//! to a provider, and one for each daily allowance that the request counts
//! against. The UTC day is the one of the database.

use crate::{budget::token_total, storage_err};
use munarium_core::budget::{tokens_fit, MAX_TOKEN_ALLOWANCE};
use munarium_core::Result;
use sqlx::PgPool;
use std::collections::BTreeMap;

pub struct Reservation<'a> {
    pub invocation_id: &'a str,
    pub payer: &'a str,
    pub provider_config: &'a str,
    pub model: &'a str,
    /// The allowance of the whole call. At most `MAX_TOKEN_ALLOWANCE`.
    pub request_ceiling: u64,
    /// The daily allowance for each kind and ID.
    pub daily: &'a BTreeMap<(String, String), u64>,
    pub units: u64,
}

pub enum Reserved {
    /// The ID of the attempt.
    Yes(String),
    /// The call has used this much of its allowance.
    CallSpent(u128),
    /// The daily allowance of this kind has too little left.
    DaySpent(String),
}

fn total(sum: &str) -> sqlx::Result<u128> {
    token_total(sum).map_err(|e| sqlx::Error::Decode(e.to_string().into()))
}

/// Reserve against the call and every daily allowance in one transaction. A
/// refusal leaves nothing reserved.
pub async fn reserve(pool: &PgPool, tenant: &str, r: Reservation<'_>) -> sqlx::Result<Reserved> {
    let mut tx = pool.begin().await?;
    // The call first, then the daily allowances by name, so that two Servers
    // with common allowances cannot wait for each other.
    let name = |what: &str| format!("mcp-alloc/{tenant}\u{1f}{what}");
    let mut locks: Vec<String> = r
        .daily
        .keys()
        .map(|(kind, id)| name(&format!("{kind}/{id}")))
        .collect();
    locks.sort();
    locks.insert(0, name(&format!("inv/{}", r.invocation_id)));
    for key in locks {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
            .bind(key)
            .execute(&mut *tx)
            .await?;
    }
    let used: String = sqlx::query_scalar(
        "SELECT COALESCE(sum(COALESCE(settled_units, bound_units)), 0)::text
           FROM mcp_token_attempts WHERE tenant_id = $1 AND invocation_id = $2",
    )
    .bind(tenant)
    .bind(r.invocation_id)
    .fetch_one(&mut *tx)
    .await?;
    let used = total(&used)?;
    if !tokens_fit(used, r.units, r.request_ceiling) {
        return Ok(Reserved::CallSpent(used));
    }
    for ((kind, id), allowance) in r.daily {
        let used: String = sqlx::query_scalar(
            "SELECT COALESCE(sum(COALESCE(a.settled_units, a.bound_units)), 0)::text
               FROM mcp_token_attempt_scopes s
               JOIN mcp_token_attempts a ON a.attempt_id = s.attempt_id
              WHERE s.tenant_id = $1 AND s.scope_kind = $2 AND s.scope_id = $3
                AND s.day = (now() AT TIME ZONE 'UTC')::date",
        )
        .bind(tenant)
        .bind(kind)
        .bind(id)
        .fetch_one(&mut *tx)
        .await?;
        if !tokens_fit(
            total(&used)?,
            r.units,
            (*allowance).min(MAX_TOKEN_ALLOWANCE),
        ) {
            return Ok(Reserved::DaySpent(kind.clone()));
        }
    }
    let attempt_id = format!("mga-{}", uuid::Uuid::now_v7().simple());
    sqlx::query(
        "INSERT INTO mcp_token_attempts
            (attempt_id, invocation_id, tenant_id, payer, day, provider_config, model,
             request_ceiling, bound_units, state)
         VALUES ($1, $2, $3, $4, (now() AT TIME ZONE 'UTC')::date, $5, $6, $7, $8, 'reserved')",
    )
    .bind(&attempt_id)
    .bind(r.invocation_id)
    .bind(tenant)
    .bind(r.payer)
    .bind(r.provider_config)
    .bind(r.model)
    .bind(r.request_ceiling as i64)
    .bind(r.units as i64)
    .execute(&mut *tx)
    .await?;
    for (kind, id) in r.daily.keys() {
        sqlx::query(
            "INSERT INTO mcp_token_attempt_scopes (attempt_id, tenant_id, scope_kind, scope_id, day)
             VALUES ($1, $2, $3, $4, (now() AT TIME ZONE 'UTC')::date)",
        )
        .bind(&attempt_id)
        .bind(tenant)
        .bind(kind)
        .bind(id)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(Reserved::Yes(attempt_id))
}

/// Give back a reservation whose request was never sent.
pub async fn release(pool: &PgPool, attempt: &str) -> Result<()> {
    sqlx::query(
        "UPDATE mcp_token_attempts SET state = 'released', settled_units = 0, settled_at = now()
          WHERE attempt_id = $1 AND state = 'reserved'",
    )
    .bind(attempt)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// Settle with the tokens that the provider reported, and record it if they
/// are more than the reservation. Returns how many more, or `None` if the
/// attempt was settled before.
pub async fn settle(pool: &PgPool, attempt: &str, units: u64) -> Result<Option<u64>> {
    let excess: Option<i64> = sqlx::query_scalar(
        "WITH settled AS (
            UPDATE mcp_token_attempts SET state = 'settled', settled_units = $2,
                settled_at = now()
             WHERE attempt_id = $1 AND state IN ('reserved', 'uncertain')
            RETURNING attempt_id, tenant_id, provider_config, model, bound_units, settled_units
         ), overage AS (
            INSERT INTO mcp_bound_violations
                (attempt_id, tenant_id, provider_config, model, bound_units, observed_units)
            SELECT attempt_id, tenant_id, provider_config, model, bound_units, settled_units
              FROM settled WHERE settled_units > bound_units
            RETURNING observed_units - bound_units AS excess
         )
         SELECT COALESCE((SELECT excess FROM overage), 0) FROM settled",
    )
    .bind(attempt)
    .bind(units.min(i64::MAX as u64) as i64)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)?;
    Ok(excess.map(|n| n as u64))
}

/// Keep the whole reservation, because the usage is unknown. False if the
/// attempt was settled or marked before.
pub async fn mark_uncertain(pool: &PgPool, attempt: &str) -> Result<bool> {
    let changed = sqlx::query(
        "UPDATE mcp_token_attempts SET state = 'uncertain', settled_at = now()
          WHERE attempt_id = $1 AND state = 'reserved'",
    )
    .bind(attempt)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(changed.rows_affected() > 0)
}
