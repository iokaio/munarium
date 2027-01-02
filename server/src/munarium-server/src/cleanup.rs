// SPDX-License-Identifier: Apache-2.0
//! Removes the records that the deployer does not want to keep any longer, and
//! ends idle sessions.
//! One Server of the installation does it at a time (`cleanup_turns`).
use munarium_core::{KernelError, Result};
use munarium_store_pg::cleanup::{self, Records, BATCH};
use sqlx::PgPool;
use std::time::Duration;

/// Time between two looks at what is due.
const LOOK: Duration = Duration::from_secs(60);
const HOUR: Duration = Duration::from_secs(3600);
const DAY: u64 = 24 * 3600;
/// PostgreSQL has no date that is more days before 1970. Nothing is older.
const MAX_DAYS: u64 = 2_440_588;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    records: Records,
    keep: Duration,
    /// Time from the end of one pass to the next.
    every: Duration,
}

/// The days that the setting names, or None if it is unset.
pub(crate) fn retention_days(setting: crate::settings::Spec) -> Result<Option<u32>> {
    days_of(setting.name, &setting.text())
}

fn days_of(name: &str, days: &str) -> Result<Option<u32>> {
    if days == crate::settings::UNSET {
        return Ok(None);
    }
    let days = days
        .parse()
        .ok()
        .filter(|days| (1..=MAX_DAYS).contains(days));
    days.map(|days| Some(days as u32)).ok_or_else(|| {
        KernelError::InvalidInput(format!(
            "{name} must be a number of days from 1 to {MAX_DAYS}. Leave it unset to keep these records"
        ))
    })
}

/// `days` is `MUNARIUM_IDENTITY_RETENTION_DAYS`, `ttl` is
/// `MUNARIUM_IDEMPOTENCY_TTL_SECS`, `idle` is `MUNARIUM_SESSION_IDLE_TTL_SECS`,
/// and `mcp` says that the MCP endpoint is enabled.
fn plans(ttl: u64, days: &str, idle: u64, mcp: bool) -> Result<Vec<Plan>> {
    let (ttl, idle) = (ttl.min(MAX_DAYS * DAY), idle.min(MAX_DAYS * DAY));
    let mut plans = Vec::new();
    let mut add = |records, keep, every| {
        plans.push(Plan {
            records,
            keep,
            every,
        });
    };
    if ttl > 0 {
        let every = Duration::from_secs((ttl / 24).max(300));
        for records in [Records::IdempotencyKeys, Records::CommandReceipts] {
            add(records, Duration::from_secs(ttl), every);
        }
    }
    if idle > 0 {
        let every = Duration::from_secs((idle / 24).max(60));
        add(Records::IdleSessions, Duration::from_secs(idle), every);
    }
    if mcp {
        add(Records::McpOperationKeys, Duration::from_secs(DAY), HOUR);
    }
    // A day is far longer than an identity token counts as new, so a token that
    // was used once cannot be used again after its record.
    if let Some(days) = days_of(crate::settings::IDENTITY_RETENTION_DAYS.name, days)? {
        for records in [
            Records::AccessTokens,
            Records::ApplicationOperations,
            Records::ApplicationAudit,
        ] {
            add(records, Duration::from_secs(u64::from(days) * DAY), HOUR);
        }
    }
    Ok(plans)
}

pub(crate) fn plans_from_env(config: &crate::config::Config, mcp: bool) -> Result<Vec<Plan>> {
    plans(
        config.idempotency_ttl_secs,
        &crate::settings::IDENTITY_RETENTION_DAYS.text(),
        idle(
            config.session_idle_ttl_secs,
            retention_days(crate::settings::SESSION_RETENTION_DAYS)?,
        ),
        mcp,
    )
}

/// An open session keeps its turns, so a retention ends those that are idle for
/// its time. A shorter time of `MUNARIUM_SESSION_IDLE_TTL_SECS` still applies.
fn idle(ttl: u64, retention: Option<u32>) -> u64 {
    match retention.map(|days| u64::from(days) * DAY) {
        Some(days) if ttl == 0 || ttl > days => days,
        _ => ttl,
    }
}

/// One pass over one kind of record, if it is due. After each batch the
/// database has four times as long for its other work.
async fn pass(pool: &PgPool, plan: &Plan) -> sqlx::Result<u64> {
    let Some(turn) = cleanup::take(pool, plan.records).await? else {
        return Ok(0);
    };
    let mut removed = 0;
    loop {
        let start = tokio::time::Instant::now();
        let batch = turn.remove(pool, plan.records, plan.keep).await?;
        removed += batch;
        if batch < BATCH {
            break;
        }
        tokio::time::sleep(start.elapsed() * 4).await;
    }
    turn.finish(pool, plan.every).await?;
    Ok(removed)
}

/// Sessions have their own worker. They expire on time also while another
/// kind of record has a large backlog.
pub(crate) fn start(workers: &crate::lifecycle::Workers, pool: &PgPool, plans: Vec<Plan>) {
    let (sessions, records): (Vec<_>, Vec<_>) = plans
        .into_iter()
        .partition(|plan| plan.records == Records::IdleSessions);
    for plans in [sessions, records] {
        if !plans.is_empty() {
            workers.start(worker(pool.clone(), plans));
        }
    }
}

async fn worker(pool: PgPool, plans: Vec<Plan>) {
    // Servers that started together do not look at the same moment.
    let first = uuid::Uuid::now_v7().as_u128() % 60;
    tokio::time::sleep(Duration::from_secs(first as u64)).await;
    loop {
        for plan in &plans {
            let table = plan.records.table();
            match pass(&pool, plan).await {
                Ok(0) => {}
                Ok(rows) => tracing::info!(table, rows, "old records removed or expired"),
                Err(e) => tracing::warn!(table, error = %e, "cleanup of old records failed"),
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}

#[cfg(test)]
#[path = "cleanup_tests.rs"]
pub(crate) mod tests;
