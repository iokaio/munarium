// SPDX-License-Identifier: Apache-2.0
//! This Server's side of the heartbeat: renewing it, signing off, and what
//! it does while the others may have taken it for stopped.
use super::*;
use munarium_store_pg::fleet;
use std::sync::MutexGuard;
use std::time::Instant;

const TTL: Duration = Duration::from_secs(HEARTBEAT_TTL_SECS as u64);
/// Bound on reading what is required of this Server, including the wait for a
/// change that is being made. At the start nothing else waits for it.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
const START_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Default)]
pub(super) struct Contact {
    /// Set when the process starts to report. Before that it serves nobody.
    joined: bool,
    /// The moment before the last successful heartbeat was sent. The database
    /// dates the heartbeat later, so this process expires it first.
    last: Option<Instant>,
    /// The requirements were read and hold since contact began.
    agreed: bool,
    misses_quota_setting: bool,
}

impl Contact {
    fn current(&self) -> bool {
        self.last.is_some_and(|at| at.elapsed() < TTL)
    }
}

impl FleetIdentity {
    fn contact(&self) -> MutexGuard<'_, Contact> {
        self.contact.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the other Servers know that this one is running and nothing is
    /// in force that it does not support. Otherwise they may have made a
    /// change without it, and it must ask the database for each request.
    pub(crate) fn in_contact(&self) -> bool {
        let contact = self.contact();
        !contact.joined || (contact.agreed && contact.current())
    }

    pub(super) fn misses_quota_setting(&self) -> bool {
        self.contact().misses_quota_setting
    }

    /// A heartbeat that was sent at `sent` is committed. Unless the one before
    /// was live until then, by this clock and by that of the database, the
    /// requirements must be read again before the Server relies on them.
    fn reported(&self, sent: Instant, unbroken: bool) -> bool {
        let mut contact = self.contact();
        contact.agreed &= unbroken
            && contact
                .last
                .is_some_and(|at| sent.saturating_duration_since(at) < TTL);
        contact.last = Some(sent);
        contact.joined && !contact.agreed
    }

    /// As if the last heartbeat had been sent `ago` earlier.
    #[cfg(test)]
    pub(crate) fn age_contact(&self, ago: Duration) {
        let mut contact = self.contact();
        contact.last = contact.last.and_then(|at| at.checked_sub(ago));
    }
}

/// Writes this replica's heartbeat and deletes rows that expired more than
/// [`UNCONFIRMED_SECS`] ago. A no-op on the memory store. It uses the reserved
/// connection, so requests that hold every other one do not delay it.
pub async fn beat(state: &AppState) -> Result<()> {
    let (Some(upkeep), Some(pool)) = (state.upkeep_pool(), state.pg_pool()) else {
        return Ok(());
    };
    // The settings that this Server reports to the approval of sign-in
    // settings. Reading them must not keep back the heartbeat.
    let observe = crate::sign_in_settings::observe(state);
    match tokio::time::timeout(READ_TIMEOUT, observe).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!(error = %e, "sign-in settings could not be compared"),
        Err(_) => tracing::warn!("sign-in settings could not be compared in time"),
    }
    mount::prepare(state).await;
    let changed = write(state, upkeep).await?;
    mount::observe(state, upkeep).await;
    if changed {
        let agreed = check(state, pool, CHECK_TIMEOUT).await?;
        if !agreed {
            tracing::warn!("a tenant has a quota and MUNARIUM_QUOTA_OPERATORS does not name its operator here. This replica counts it; restart it with the setting");
        }
    }
    fleet::prune(upkeep, &state.fleet.environment()).await
}

/// Returns whether the requirements must be read now.
async fn write(state: &AppState, upkeep: &sqlx::PgPool) -> Result<bool> {
    use crate::config::PdfExtractionConfig;
    let me = this_replica(state);
    let extraction = &state.extraction;
    let worker_bytes = extraction.proposed_pdf.and_then(|profile| match profile {
        PdfExtractionConfig::Inline => Some(0_i64), // no isolated worker
        PdfExtractionConfig::Isolated(limits, _) => i64::try_from(
            limits.reservation(munarium_limits::Limit::UploadBytes.default_value() as usize),
        )
        .ok(),
    });
    let heartbeat = fleet::Heartbeat {
        environment: state.fleet.environment(),
        replica_id: me.replica_id,
        instance_id: me.instance_id,
        version: me.version,
        plane: me.plane,
        replica_count: i32::try_from(me.replica_count).unwrap_or(i32::MAX),
        capabilities: me.capabilities,
        mcp_generation_policy_sha256: me.mcp_generation_policy_sha256,
        mcp_tool_sets_file_sha256: me.mcp_tool_sets_file_sha256,
        mcp_set_policy_sha256: me.mcp_set_policy_sha256,
        seconds: HEARTBEAT_TTL_SECS,
        document_pool_bytes: i64::try_from(state.memory.limit).ok(),
        document_worker_bytes: worker_bytes,
        document_worker_identity: extraction.document_identity(extraction.pdf_extraction),
        document_next_identity: extraction
            .proposed_pdf
            .map(|profile| extraction.document_identity(profile)),
        running_larger_cache: extraction.larger_cache,
        running_larger_workers: extraction.larger_workers,
    };
    let sent = Instant::now();
    let unbroken = fleet::beat(upkeep, heartbeat).await?;
    Ok(state.fleet.reported(sent, unbroken))
}

/// Reads what is required of this Server, under the lock that a change holds
/// until it commits. The heartbeat is committed by now, so a later change sees
/// this Server.
async fn check(state: &AppState, pool: &sqlx::PgPool, limit: Duration) -> Result<bool> {
    let read = async {
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
        // A change holds these locks until it commits, which can take as long
        // as commits wait. Giving up here does not end the wait there.
        munarium_store_pg::session::limit_lock_waits(&mut tx, limit)
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
        fleet::lock_for_check(&mut tx, &state.fleet.environment()).await?;
        munarium_store_pg::original_switch::check_store(
            &mut tx,
            state.source_store().store_identity(),
        )
        .await?;
        let quota = munarium_store_pg::quota::outside(&mut tx, &state.quotas.tenants()).await?;
        let sign_in = crate::sign_in_settings::missing(state, &mut *tx).await?;
        Ok::<_, KernelError>((quota, sign_in))
    };
    let (missing, sign_in) = tokio::time::timeout(limit, read)
        .await
        .map_err(|_| KernelError::Storage("replica requirement check timed out".into()))??;
    let mut contact = state.fleet.contact();
    contact.misses_quota_setting = missing;
    contact.agreed = !missing && !sign_in && contact.current();
    Ok(!missing)
}

/// Announces this process and then reads what is required of it, before any
/// listener opens. Refuses a start without the operator of an active quota.
pub async fn join(state: &AppState) -> Result<()> {
    let (Some(upkeep), Some(pool)) = (state.upkeep_pool(), state.pg_pool()) else {
        return Ok(());
    };
    crate::original_move::switch::verify_start(state, pool).await?;
    state.fleet.contact().joined = true;
    mount::prepare(state).await;
    if let Err(e) = write(state, upkeep).await {
        tracing::warn!(error = %e, "first replica heartbeat failed");
    }
    mount::observe(state, upkeep).await;
    if check(state, pool, START_TIMEOUT).await? {
        return Ok(());
    }
    Err(KernelError::InvalidInput(
        "clear active quotas before removing their operator".into(),
    ))
}

/// Removes this replica's heartbeat. Call it when no request or background
/// work can run any more. If it fails, the row expires and stays unconfirmed.
pub async fn sign_off(state: &AppState) {
    let Some(upkeep) = state.upkeep_pool() else {
        return;
    };
    let environment = state.fleet.environment();
    let removal = fleet::sign_off(upkeep, &environment, &state.fleet.replica_id);
    match tokio::time::timeout(READ_TIMEOUT, removal).await {
        Ok(Ok(())) => {
            let _ = tokio::time::timeout(READ_TIMEOUT, mount::remove(state)).await;
        }
        Ok(Err(e)) => tracing::warn!(error = %e, "this replica could not sign off"),
        Err(_) => tracing::warn!("this replica could not sign off in time"),
    }
}

/// Renews the heartbeat every [`HEARTBEAT_INTERVAL`] until the state is
/// dropped. A failed write is logged, never fatal: the Server then counts
/// against every quota in the database, and changes that it must support wait.
pub fn spawn_heartbeat(state: &Arc<AppState>) {
    if state.pg_pool().is_none() {
        return;
    }
    let weak = Arc::downgrade(state);
    state.workers.start(async move {
        loop {
            let Some(state) = weak.upgrade() else { return };
            if let Err(e) = beat(&state).await {
                tracing::warn!(error = %e, "replica heartbeat failed");
            }
            drop(state);
            tokio::time::sleep(HEARTBEAT_INTERVAL).await;
        }
    });
}
