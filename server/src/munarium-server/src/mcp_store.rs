// SPDX-License-Identifier: Apache-2.0
//! The MCP endpoint's durable records (migration 0070): A6 admission and
//! outcome linkage, and the §5.3 operation keys and receipts.
//!
//! Every write that must precede a tool's execution is one transaction whose
//! COMMIT acknowledgment the caller waits for under
//! `MUNARIUM_MCP_AUDIT_DEADLINE_MS`. Anything short of a confirmed commit —
//! store unavailable, deadline expired, an error after the commit was sent —
//! is an admission failure: the caller refuses the call and runs nothing.
//! The database clock is the only clock used for key validity and deadlines.

use munarium_core::{KernelError, Result};
use munarium_store_pg::mcp_calls;
pub use munarium_store_pg::mcp_calls::{
    Admission, Admitted, Claim, KeyProblem, KeyedRequest, Operation, OperationKey, Outcome,
};
use serde_json::{json, Value};

/// Test-only faults for durable admission and the combined ask checkpoint.
#[cfg(test)]
#[derive(Default)]
pub struct Faults {
    pub fail_before_commit: std::sync::atomic::AtomicBool,
    pub lose_ack: std::sync::atomic::AtomicBool,
    #[cfg(feature = "code-mode")]
    pub lose_compute_ack: std::sync::atomic::AtomicBool,
    #[cfg(feature = "code-mode")]
    pub panic_compute: std::sync::atomic::AtomicBool,
    #[cfg(feature = "code-mode")]
    pub expire_run_admission: tokio::sync::Notify,
    #[cfg(feature = "code-mode")]
    pub fail_compute_fallback: std::sync::atomic::AtomicBool,
    #[cfg(feature = "code-mode")]
    pub stall_compute_fallback: std::sync::atomic::AtomicBool,
    #[cfg(feature = "code-mode")]
    pub describe_pause: SessionPause,
    pub delay_ms: std::sync::atomic::AtomicU64,
    pub fail_session_checkpoint: std::sync::atomic::AtomicBool,
    pub before_session_checkpoint: SessionPause,
    pub before_first_turn: SessionPause,
    /// The last outcome handed to `record_outcome`, kept without a database.
    pub last_outcome: std::sync::Mutex<Option<Outcome>>,
}

/// Signal that the call reached this point and wait for cancellation.
#[cfg(test)]
#[derive(Default)]
pub struct SessionPause {
    pub enabled: std::sync::atomic::AtomicBool,
    pub reached: tokio::sync::Notify,
}

#[cfg(test)]
impl SessionPause {
    pub async fn pause_if_enabled(&self) {
        if self.enabled.load(std::sync::atomic::Ordering::SeqCst) {
            self.reached.notify_one();
            std::future::pending::<()>().await;
        }
    }
}

/// Why an admission was not confirmed. The detail is never shown to the
/// caller (it may carry driver text); it is logged and counted.
#[derive(Debug)]
pub enum AdmissionFailure {
    /// No durable store (memory deployment).
    NoStore,
    /// The store refused or failed before the commit was acknowledged.
    Store(String),
    /// The acknowledgment did not arrive by the deadline.
    Deadline,
    /// The commit may have happened but its acknowledgment was lost.
    LostAck,
}

impl AdmissionFailure {
    pub fn label(&self) -> &'static str {
        match self {
            AdmissionFailure::NoStore => "no-durable-store",
            AdmissionFailure::Store(_) => "store-error",
            AdmissionFailure::Deadline => "deadline",
            AdmissionFailure::LostAck => "lost-ack",
        }
    }
}

/// The length of a key ID (§5.3): a random value that the client keeps.
pub const MIN_KEY_ID: usize = 16;
pub const MAX_KEY_ID: usize = 128;

pub fn parse_key(v: &Value) -> std::result::Result<OperationKey, String> {
    let obj = v
        .as_object()
        .ok_or("operation_key must be an object {id, expires_at}")?;
    if obj.keys().any(|k| k != "id" && k != "expires_at") {
        return Err("operation_key carries only id and expires_at".into());
    }
    let id = obj
        .get("id")
        .and_then(Value::as_str)
        .ok_or("operation_key.id is required")?;
    if id.len() < MIN_KEY_ID
        || id.len() > MAX_KEY_ID
        || !id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(format!(
            "operation_key.id must be {MIN_KEY_ID}-{MAX_KEY_ID} characters of A-Z a-z 0-9 - _ (a random value the client keeps)"
        ));
    }
    let at = obj
        .get("expires_at")
        .and_then(Value::as_str)
        .ok_or("operation_key.expires_at is required")?;
    if !at.ends_with('Z') {
        return Err("operation_key.expires_at must be an RFC 3339 UTC time ending in Z".into());
    }
    let expires_at = chrono::DateTime::parse_from_rfc3339(at)
        .map_err(|_| "operation_key.expires_at must be an RFC 3339 UTC time")?
        .with_timezone(&chrono::Utc);
    Ok(OperationKey {
        id: id.to_string(),
        expires_at,
    })
}

/// What the client reads about a key that cannot start work.
pub fn key_problem(problem: KeyProblem) -> &'static str {
    match problem {
        KeyProblem::Spent => "the operation key was already used and has expired; a client never reuses a key id, extends a key or mints a replacement automatically",
        KeyProblem::ExpiryChanged => "the operation key's expires_at differs from the one this key was first presented with; a key's expiry is immutable",
        KeyProblem::Expired => "the operation key has expired; a client never extends a key or mints a replacement automatically",
        KeyProblem::TooLong => "the operation key's expiry is beyond the maximum validity window (MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS)",
        KeyProblem::TooShort => "the operation key expires before the admitted work deadline (MUNARIUM_MCP_CALL_DEADLINE_SECS)",
    }
}

/// One admission transaction: for an execution, atomically lock and claim the
/// key (or find it), then insert the A6 record linked to the original
/// invocation when one exists; COMMIT; wait for the acknowledgment under the
/// deadline. Only `Ok` authorizes anything.
pub async fn admit(
    state: &crate::state::AppState,
    a: &Admission,
    keyed: Option<KeyedRequest<'_>>,
) -> std::result::Result<Admitted, AdmissionFailure> {
    admit_with_queue(state, a, keyed, None)
        .await
        .map(|(result, _)| result)
}

/// Install the recovery record in the invocation transaction, before an
/// owner can disappear. Only references, sizes and digests go to the queue.
pub(crate) async fn admit_with_queue(
    state: &crate::state::AppState,
    a: &Admission,
    keyed: Option<KeyedRequest<'_>>,
    queue: Option<(
        munarium_store_pg::compute::queue::Owner,
        munarium_store_pg::compute::queue::Admission<'_>,
    )>,
) -> std::result::Result<(Admitted, Option<i32>), AdmissionFailure> {
    let Some(pool) = state.pg_pool() else {
        return Err(AdmissionFailure::NoStore);
    };
    let deadline = std::time::Duration::from_millis(state.mcp.settings.audit_deadline_ms);
    let work = async {
        #[cfg(test)]
        {
            let delay = state
                .mcp
                .faults
                .delay_ms
                .load(std::sync::atomic::Ordering::SeqCst);
            if delay > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
            }
        }
        let mut tx = pool
            .begin()
            .await
            .map_err(|e| AdmissionFailure::Store(e.to_string()))?;
        let st = |e: sqlx::Error| AdmissionFailure::Store(e.to_string());
        let mut queue_wait = None;
        let outcome = mcp_calls::admit(&mut tx, a, keyed.as_ref())
            .await
            .map_err(st)?;
        if let Some((owner, run)) = queue {
            queue_wait = Some(owner.prepare(&mut tx, run).await.map_err(st)?);
        }
        #[cfg(test)]
        if state
            .mcp
            .faults
            .fail_before_commit
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            drop(tx);
            return Err(AdmissionFailure::Store(
                "injected failure before commit".into(),
            ));
        }
        // An error from COMMIT itself leaves the outcome uncertain: the
        // commit may have happened with its acknowledgment lost.
        tx.commit().await.map_err(|_| AdmissionFailure::LostAck)?;
        #[cfg(test)]
        if state
            .mcp
            .faults
            .lose_ack
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(AdmissionFailure::LostAck);
        }
        Ok((outcome, queue_wait))
    };
    // A test can expire admission after observing COMMIT at the database.
    // Dropping work here cancels the same future as the real deadline.
    #[cfg(all(test, feature = "code-mode"))]
    let work = async {
        tokio::select! {
            result = work => result,
            _ = state.mcp.faults.expire_run_admission.notified(), if a.form == "compute_run" => {
                Err(AdmissionFailure::Deadline)
            }
        }
    };
    match tokio::time::timeout(deadline, work).await {
        Ok(r) => r,
        Err(_) => Err(AdmissionFailure::Deadline),
    }
}

/// After a refused admission whose commit may have happened (deadline or a
/// lost acknowledgment), mark a claimed key `withheld` so its receipt says the
/// work never ran. Best effort and bounded: if the store is still out the
/// key stays `pending` and reads `unknown` after its deadline — never a cue
/// to replay.
pub async fn mark_withheld(state: &crate::state::AppState, invocation_id: &str) {
    let Some(pool) = state.pg_pool() else { return };
    let _ = tokio::time::timeout(
        std::time::Duration::from_millis(state.mcp.settings.audit_deadline_ms),
        mcp_calls::withhold(pool, invocation_id),
    )
    .await;
}

/// The instant a dispatch starts: recheck the key's expiry on the store clock
/// (the claim checked it too, but time passes between commit and dispatch),
/// and stamp `dispatched_at` on the invocation. False refuses the dispatch.
pub async fn begin_dispatch(
    state: &crate::state::AppState,
    invocation_id: &str,
    key: Option<&OperationKey>,
) -> Result<bool> {
    let Some(pool) = state.pg_pool() else {
        return Ok(false);
    };
    mcp_calls::start(pool, invocation_id, key).await
}

/// Checkpoint the session opened by a combined ask while the claim is pending.
pub async fn record_opened_session(
    state: &crate::state::AppState,
    invocation_id: &str,
    session_id: &str,
) -> Result<()> {
    #[cfg(test)]
    {
        use std::sync::atomic::Ordering;
        let faults = &state.mcp.faults;
        faults.before_session_checkpoint.pause_if_enabled().await;
        if faults.fail_session_checkpoint.load(Ordering::SeqCst) {
            return Err(KernelError::Storage(
                "injected session checkpoint failure".into(),
            ));
        }
    }
    let pool = state
        .pg_pool()
        .ok_or_else(|| KernelError::Storage("MCP store unavailable".into()))?;
    if !mcp_calls::note_session(pool, invocation_id, session_id).await? {
        return Err(KernelError::Storage(
            "MCP ask claim is no longer pending".into(),
        ));
    }
    Ok(())
}

/// Record the observed outcome on the invocation and, for a keyed execution,
/// on its operation row. Best effort: a failure leaves the outcome unknown
/// (reported as such), it never re-runs anything.
pub async fn record_outcome(
    state: &crate::state::AppState,
    invocation_id: &str,
    keyed: bool,
    o: &Outcome,
) {
    #[cfg(test)]
    {
        *state.mcp.faults.last_outcome.lock().unwrap() = Some(o.clone());
    }
    let Some(pool) = state.pg_pool() else { return };
    if let Err(e) = mcp_calls::record_outcome(pool, invocation_id, o).await {
        tracing::warn!(error = %e, "mcp outcome not recorded; the invocation reads as unknown");
    }
    if keyed {
        if let Err(e) = mcp_calls::record_receipt(pool, invocation_id, o).await {
            tracing::warn!(error = %e, "mcp receipt not recorded; it reads as unknown after the deadline");
        }
    }
}

/// Spend observed for an original invocation: settled usage, outstanding
/// (unsettled or uncertain) reservations and the attempt count. Read-only.
///
/// Like the budget report, a total above `i64::MAX` is sent as `i64::MAX` with the exact
/// decimal text in `settled_tokens_exact` or `outstanding_reserved_tokens_exact`.
pub async fn spend(
    state: &crate::state::AppState,
    tenant: &str,
    invocation_id: &str,
) -> Result<Value> {
    let Some(pool) = state.pg_pool() else {
        return Ok(json!({"attempts": 0, "settled_tokens": 0, "outstanding_reserved_tokens": 0}));
    };
    let total = mcp_calls::spend(pool, tenant, invocation_id).await?;
    let mut spend = json!({ "attempts": total.attempts });
    for (field, sum) in [
        ("settled_tokens", total.settled),
        ("outstanding_reserved_tokens", total.outstanding),
    ] {
        let (tokens, exact) = munarium_core::budget::reported_tokens(sum);
        spend[field] = json!(tokens);
        if let Some(exact) = exact {
            spend[format!("{field}_exact")] = json!(exact);
        }
    }
    Ok(spend)
}

#[cfg(test)]
#[path = "mcp_compute_retention_tests.rs"]
mod compute_retention;
