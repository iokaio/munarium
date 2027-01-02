// SPDX-License-Identifier: Apache-2.0
use crate::metrics::Metrics;
use chrono::{DateTime, Utc};
use munarium_core::{KernelError, Result};
use munarium_store_pg::partitions::{expire_audit, prepare_audit};
use sqlx::PgPool;
use std::sync::atomic::Ordering;

pub(crate) async fn startup(pool: &PgPool, metrics: &Metrics) -> Result<Option<u32>> {
    let name = crate::settings::INTERACTION_RETENTION_DAYS.name;
    let retention = match std::env::var(name) {
        Err(std::env::VarError::NotPresent) => None,
        Ok(s) if s.trim().is_empty() => None,
        value => Some(
            value
                .ok()
                .and_then(|v| v.trim().parse::<u32>().ok())
                .filter(|n| *n > 0)
                .ok_or_else(|| {
                    KernelError::InvalidInput(format!("{name} must be a positive number of days"))
                })?,
        ),
    };
    let horizon = prepare_audit(pool, Utc::now(), true).await?;
    metrics
        .audit_horizon
        .store(horizon.timestamp() as u64, Ordering::Relaxed);
    Ok(retention)
}

pub(crate) async fn sweep(pool: &PgPool, metrics: &Metrics, retention: Option<u32>) -> Result<()> {
    let horizon = prepare_audit(pool, Utc::now(), true).await?;
    metrics
        .audit_horizon
        .store(horizon.timestamp() as u64, Ordering::Relaxed);
    // The partitioned parent needs its own sample after conversion or
    // attachment. Run outside the preparation transaction. A concurrent
    // attachment leaves a newer generation for the next pass.
    if munarium_store_pg::interaction_bodies::analyze(pool)
        .await
        .is_err()
    {
        tracing::warn!("Audit parent statistics pending. Will retry on the next sweep.");
    }
    use munarium_store_pg::partitions::{cleanup_audit, overdue_audit};
    loop {
        if let Some(days) = retention {
            let due = overdue_audit(pool, days).await?;
            metrics
                .audit_overdue
                .store(due.map_or(0, |t| t.timestamp() as u64), Ordering::Relaxed);
        }
        // Complete already detached work even when expiry was later disabled.
        if cleanup_audit(pool).await? {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            continue;
        }
        let Some(days) = retention else { break };
        if expire_audit(pool, days).await? == 0 {
            break;
        }
    }
    Ok(())
}

pub(crate) fn short(metrics: &Metrics) -> bool {
    metrics.audit_horizon.load(Ordering::Relaxed)
        < (Utc::now() + chrono::Duration::days(2)).timestamp() as u64
}

pub(super) async fn repair(
    pool: &PgPool,
    times: impl Iterator<Item = DateTime<Utc>> + Send,
) -> Result<()> {
    for at in times {
        prepare_audit(pool, at, false).await?;
    }
    Ok(())
}
