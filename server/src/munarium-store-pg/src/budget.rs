// SPDX-License-Identifier: Apache-2.0
//! PostgreSQL daily token budgets (migration `0029_token_budgets`).
//!
//! Semantics contract: identical to `munarium-store-mem`'s — the store-parity
//! tests run the same scenarios against both.
//!
//! The reserve path is the Matrix budget mechanism verbatim, window renamed
//! from hour to UTC day:
//!
//! - A single `INSERT ... SELECT ... WHERE (SELECT sum(units)) + n <= limit`
//!   LOOKS atomic and is not: under READ COMMITTED each statement takes its
//!   own snapshot and cannot see other transactions' uncommitted inserts.
//!   Matrix measured the failure — limit 10, ten concurrent requests for 2
//!   units, six granted. The fix is `pg_advisory_xact_lock` on the
//!   `(tenant, config, tier)` scope at the top of the transaction:
//!   transaction-scoped, so COMMIT/ROLLBACK/client-death all release it.
//! - The transaction COMMITS before the outcome is reported — an uncommitted
//!   grant is invisible to the next caller, which is the race the lock exists
//!   to close.
//! - `sum(bigint)` is NUMERIC in Postgres and can be larger than `BIGINT`, so a
//!   `::bigint` cast fails with 22003 exactly when the budget is most overspent.
//!   Sums are read as text into 128 bits instead ([`token_total`]).

use async_trait::async_trait;
use munarium_core::budget::{
    tokens_fit, tokens_left, BudgetAdjustment, BudgetCorrection, BudgetEvidence, BudgetLedgerRow,
    BudgetOutcome, BudgetReservation, BudgetStore, MAX_TOKEN_ALLOWANCE,
};
use munarium_core::Result;
use sqlx::{PgPool, Row};

use crate::storage_err;

fn evidence_row(r: &sqlx::postgres::PgRow) -> BudgetEvidence {
    BudgetEvidence {
        reservation_id: r.get("id"),
        original_units: r.get::<Option<i64>, _>("original_units").map(|v| v as u64),
        accounted_units: r.get::<i64, _>("units") as u64,
        state: r.get("state"),
        usage: r
            .get::<Option<sqlx::types::Json<munarium_core::provider::UsageEvidence>>, _>(
                "usage_evidence",
            )
            .map(|v| v.0),
        revision: r.get::<i64, _>("evidence_revision") as u64,
        config: r.get("config_name"),
        tier: r.get("tier"),
        day: r.get("original_day"),
        estimator_revision: r.get("estimator_revision"),
    }
}

#[derive(Clone)]
pub struct PgBudgetStore {
    pool: PgPool,
}

impl PgBudgetStore {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

/// Parse a `sum(bigint)` that was selected as `::text`. Every sum PostgreSQL can form
/// from stored amounts fits, so an error here means that the value is not a sum.
pub fn token_total(sum: &str) -> Result<u128> {
    let total: i128 = sum.parse().map_err(|_| {
        munarium_core::KernelError::Storage("a stored token sum is not an integer".into())
    })?;
    Ok(total.max(0) as u128)
}

/// Active (non-released) units for a scope's current UTC day. Every reader
/// and the enforcer share this one expression for the window, so the report
/// can never disagree with the ceiling about which day it is.
const ACTIVE_SUM: &str = "SELECT COALESCE(SUM(units), 0)::text FROM token_budget_reservations
     WHERE tenant_id = $1 AND config_name = $2 AND tier = $3
       AND day = (now() AT TIME ZONE 'utc')::date
       AND state <> 'released'";

#[async_trait]
impl BudgetStore for PgBudgetStore {
    async fn reserve(
        &self,
        tenant: &str,
        config: &str,
        tier: &str,
        units: u64,
        limit: Option<u64>,
    ) -> Result<BudgetOutcome> {
        self.reserve_estimated(
            tenant,
            config,
            tier,
            munarium_core::budget::BudgetEstimate {
                units,
                revision: None,
            },
            limit,
        )
        .await
    }

    async fn reserve_estimated(
        &self,
        tenant: &str,
        config: &str,
        tier: &str,
        estimate: munarium_core::budget::BudgetEstimate<'_>,
        limit: Option<u64>,
    ) -> Result<BudgetOutcome> {
        let units = estimate.units;
        let Some(limit) = limit else {
            return Ok(BudgetOutcome::Unlimited);
        };
        let limit = limit.min(MAX_TOKEN_ALLOWANCE);
        let stored_units = i64::try_from(units).map_err(|_| {
            munarium_core::KernelError::Storage("budget units exceed PostgreSQL BIGINT".into())
        })?;
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        // Serialize per scope; the scope IS the rationed resource, so this is
        // exactly the contention we want and no more.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended($1 || '/' || $2 || '/' || $3, 0))",
        )
        .bind(tenant)
        .bind(config)
        .bind(tier)
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        let active: String = sqlx::query_scalar(ACTIVE_SUM)
            .bind(tenant)
            .bind(config)
            .bind(tier)
            .fetch_one(&mut *tx)
            .await
            .map_err(storage_err)?;
        let active = token_total(&active)?;
        if !tokens_fit(active, units, limit) {
            // Nothing was written; commit only ends the lock's transaction.
            tx.commit().await.map_err(storage_err)?;
            return Ok(BudgetOutcome::Exhausted {
                requested: units,
                remaining: tokens_left(active, limit),
                limit,
            });
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        let day: String = sqlx::query_scalar(
            "INSERT INTO token_budget_reservations
                (id, tenant_id, config_name, tier, day, units, state, original_units, estimator_revision)
             VALUES ($1, $2, $3, $4, (now() AT TIME ZONE 'utc')::date, $5, 'held', $5, $6)
             RETURNING day::text",
        )
        .bind(&id)
        .bind(tenant)
        .bind(config)
        .bind(tier)
        .bind(stored_units)
        .bind(estimate.revision)
        .fetch_one(&mut *tx)
        .await
        .map_err(storage_err)?;
        // Commit BEFORE reporting the grant: an uncommitted reservation is
        // invisible to the next caller's sum.
        tx.commit().await.map_err(storage_err)?;
        Ok(BudgetOutcome::Granted(BudgetReservation {
            id,
            tenant: tenant.to_string(),
            config: config.to_string(),
            tier: tier.to_string(),
            day,
            units,
        }))
    }

    async fn settle(
        &self,
        reservation: &BudgetReservation,
        actual_units: Option<u64>,
    ) -> Result<()> {
        self.settle_with_evidence(reservation, actual_units, None)
            .await
    }

    async fn settle_with_evidence(
        &self,
        reservation: &BudgetReservation,
        actual_units: Option<u64>,
        usage: Option<munarium_core::provider::UsageEvidence>,
    ) -> Result<()> {
        let stored_units = actual_units.map(i64::try_from).transpose().map_err(|_| {
            munarium_core::KernelError::Storage("budget units exceed PostgreSQL BIGINT".into())
        })?;
        sqlx::query(
            "UPDATE token_budget_reservations
             SET state = 'settled',
                 units = COALESCE($2, units),
                 usage_evidence = $3,
                 settled_at = now()
             WHERE id = $1 AND state = 'held' AND tenant_id = $4",
        )
        .bind(&reservation.id)
        .bind(stored_units)
        .bind(usage.map(sqlx::types::Json))
        .bind(&reservation.tenant)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn evidence(&self, tenant: &str, id: &str) -> Result<Option<BudgetEvidence>> {
        let row = sqlx::query("SELECT *, day::text AS original_day FROM token_budget_reservations WHERE tenant_id = $1 AND id = $2")
            .bind(tenant).bind(id).fetch_optional(&self.pool).await.map_err(storage_err)?;
        Ok(row.as_ref().map(evidence_row))
    }

    async fn reconcile(
        &self,
        tenant: &str,
        id: &str,
        correction: &BudgetCorrection,
    ) -> Result<BudgetEvidence> {
        let stored_units = i64::try_from(correction.accounted_units).map_err(|_| {
            munarium_core::KernelError::InvalidInput("budget units exceed PostgreSQL BIGINT".into())
        })?;
        let mut tx = self.pool.begin().await.map_err(storage_err)?;
        let scope = sqlx::query("SELECT config_name, tier FROM token_budget_reservations WHERE tenant_id = $1 AND id = $2")
            .bind(tenant).bind(id).fetch_optional(&mut *tx).await.map_err(storage_err)?
            .ok_or_else(|| munarium_core::KernelError::NotFound { kind: "budget-reservation", id: id.into() })?;
        // The same admission lock: a new reservation sees either the old total
        // or the committed correction, never a partially applied adjustment.
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended($1 || '/' || $2 || '/' || $3, 0))",
        )
        .bind(tenant)
        .bind(scope.get::<String, _>("config_name"))
        .bind(scope.get::<String, _>("tier"))
        .execute(&mut *tx)
        .await
        .map_err(storage_err)?;
        let row = sqlx::query("SELECT *, day::text AS original_day FROM token_budget_reservations WHERE tenant_id = $1 AND id = $2 FOR UPDATE")
            .bind(tenant).bind(id).fetch_one(&mut *tx).await.map_err(storage_err)?;
        let existing: Option<sqlx::types::Json<BudgetAdjustment>> = sqlx::query_scalar("SELECT adjustment FROM token_budget_adjustments WHERE tenant_id = $1 AND reservation_id = $2 AND id = $3")
            .bind(tenant).bind(id).bind(&correction.id).fetch_optional(&mut *tx).await.map_err(storage_err)?;
        if let Some(existing) = existing {
            return if existing.correction == *correction {
                Ok(existing.result.clone())
            } else {
                Err(munarium_core::KernelError::IdempotencyMismatch)
            };
        }
        let previous = evidence_row(&row);
        correction.validate(&previous)?;
        let revision = i64::try_from(previous.revision)
            .ok()
            .and_then(|v| v.checked_add(1))
            .ok_or_else(|| {
                munarium_core::KernelError::Storage("budget revision overflow".into())
            })?;
        let mut result = previous.clone();
        result.revision = revision as u64;
        result.accounted_units = correction.accounted_units;
        result.usage = Some(correction.usage);
        let adjustment = BudgetAdjustment {
            correction: correction.clone(),
            previous,
            result: result.clone(),
        };
        sqlx::query("INSERT INTO token_budget_adjustments (tenant_id, reservation_id, id, revision, adjustment) VALUES ($1,$2,$3,$4,$5)")
            .bind(tenant).bind(id).bind(&correction.id).bind(revision).bind(sqlx::types::Json(adjustment))
            .execute(&mut *tx).await.map_err(storage_err)?;
        sqlx::query("UPDATE token_budget_reservations SET units = $3, usage_evidence = $4, evidence_revision = $5 WHERE tenant_id = $1 AND id = $2")
            .bind(tenant).bind(id).bind(stored_units).bind(sqlx::types::Json(correction.usage)).bind(revision)
            .execute(&mut *tx).await.map_err(storage_err)?;
        tx.commit().await.map_err(storage_err)?;
        Ok(result)
    }

    async fn adjustments(&self, tenant: &str, id: &str) -> Result<Vec<BudgetAdjustment>> {
        if self.evidence(tenant, id).await?.is_none() {
            return Err(munarium_core::KernelError::NotFound {
                kind: "budget-reservation",
                id: id.into(),
            });
        }
        let rows: Vec<sqlx::types::Json<BudgetAdjustment>> = sqlx::query_scalar("SELECT adjustment FROM token_budget_adjustments WHERE tenant_id = $1 AND reservation_id = $2 ORDER BY revision")
            .bind(tenant).bind(id).fetch_all(&self.pool).await.map_err(storage_err)?;
        Ok(rows.into_iter().map(|v| v.0).collect())
    }

    async fn evidence_for_day(&self, tenant: &str, day: &str) -> Result<Vec<BudgetEvidence>> {
        let rows = self.evidence_page(tenant, day, None, 10001).await?;
        if rows.len() > 10000 {
            return Err(munarium_core::KernelError::InvalidInput(
                "budget report exceeds 10000 reservations".into(),
            ));
        }
        Ok(rows)
    }

    async fn evidence_page(
        &self,
        tenant: &str,
        day: &str,
        after: Option<&str>,
        fetch: usize,
    ) -> Result<Vec<BudgetEvidence>> {
        let rows = sqlx::query(
            "SELECT *, day::text AS original_day FROM token_budget_reservations
            WHERE tenant_id=$1 AND day=$2::text::date AND ($3::text IS NULL OR id>$3)
            ORDER BY id LIMIT $4",
        )
        .bind(tenant)
        .bind(day)
        .bind(after)
        .bind(fetch.min(10001) as i64)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(rows.iter().map(evidence_row).collect())
    }

    async fn release(&self, reservation: &BudgetReservation) -> Result<()> {
        sqlx::query(
            "UPDATE token_budget_reservations
             SET state = 'released', settled_at = now()
             WHERE id = $1 AND state = 'held' AND tenant_id = $2",
        )
        .bind(&reservation.id)
        .bind(&reservation.tenant)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(())
    }

    async fn sweep_stale(&self, older_than_secs: u64) -> Result<u64> {
        // Spent, not free: a crashed holder may have reached the provider, so
        // its estimate stands as the settled amount.
        let result = sqlx::query(
            "UPDATE token_budget_reservations
             SET state = 'settled', settled_at = now()
             WHERE state = 'held' AND created_at < now() - make_interval(secs => $1)",
        )
        .bind(older_than_secs as f64)
        .execute(&self.pool)
        .await
        .map_err(storage_err)?;
        Ok(result.rows_affected())
    }

    async fn ledger(&self, tenant: &str) -> Result<Vec<BudgetLedgerRow>> {
        let rows = sqlx::query(
            "SELECT config_name, tier, day::text AS day,
                    COALESCE(SUM(units) FILTER (WHERE state = 'held'), 0)::text AS held_units,
                    COALESCE(SUM(units) FILTER (WHERE state = 'settled'), 0)::text AS settled_units,
                    COUNT(*)::bigint AS reservations
             FROM token_budget_reservations
             WHERE tenant_id = $1
               AND day = (now() AT TIME ZONE 'utc')::date
               AND state <> 'released'
             GROUP BY config_name, tier, day
             ORDER BY config_name, tier",
        )
        .bind(tenant)
        .fetch_all(&self.pool)
        .await
        .map_err(storage_err)?;
        rows.iter()
            .map(|r| {
                Ok(BudgetLedgerRow {
                    config: r.get("config_name"),
                    tier: r.get("tier"),
                    day: r.get("day"),
                    held_units: token_total(r.get::<&str, _>("held_units"))?,
                    settled_units: token_total(r.get::<&str, _>("settled_units"))?,
                    reservations: r.get::<i64, _>("reservations").max(0) as u64,
                })
            })
            .collect()
    }
}
