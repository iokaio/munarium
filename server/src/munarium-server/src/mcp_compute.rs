// SPDX-License-Identifier: Apache-2.0
//! Server side of the dedicated compute_evidence MCP operation.
mod contract;
mod links;
mod problem;
pub(crate) mod queue_metrics;
mod queue_settings;
mod registry;

/// Claims and the owner heartbeat use this connection, outside the request pool.
pub(crate) const CLAIM_CONNECTIONS: u32 = 1;
/// And these for the reservations of the workers, which can wait as long as commits do.
pub(crate) const LOOKUP_CONNECTIONS: u32 = 2;
pub(crate) use registry::ActiveOwner;
use registry::Registry;
mod run;
mod schema;
mod settings;
mod staging;
mod worker;

struct StageInput<'a> {
    state: &'a AppState,
    key: munarium_core::sources::SourceKey,
    bytes: u64,
    deadline: tokio::time::Instant,
}
pub(crate) use schema::output_schema;
pub(crate) use settings::{check_reply_size, Connection};

use crate::{
    error::CustomError,
    evidence_api,
    mcp::{self, Caller, McpService, Revision, RpcFailure},
    mcp_store::{self, Admission},
    mcp_tool_sets::ResolvedToolSet,
    mcp_tools::{
        api_problem, custom_problem, kernel_problem, problem_result, structured_result, Record,
    },
    state::AppState,
};
use munarium_core::KernelError;
use serde_json::Value;
use std::{
    sync::{Arc, OnceLock},
    time::Duration,
};
use tokio::time::{timeout_at, Instant};

#[cfg(test)]
pub(crate) fn test_config() -> Connection {
    Connection {
        rotation: None,
        files: Default::default(),
        queue: queue_settings::QueueSettings::read(&|_| None).unwrap(),
        large: false,
        test_channel: None,
    }
}

pub(crate) async fn worker_version(state: &AppState) -> Option<String> {
    let reg = state.mcp.queue.get()?.borrow().clone()?;
    let sessions = reg.sessions.lock().ok()?;
    let first = &sessions.values().next()?.digest;
    sessions
        .values()
        .all(|worker| &worker.digest == first)
        .then(|| first.clone())
}

pub(crate) async fn start_queue(
    state: &AppState,
    connection: Connection,
) -> Result<(), KernelError> {
    let env = state.fleet.environment();
    if env.trim().is_empty()
        || env.trim() != env
        || env.len() > 1024
        || env.chars().any(char::is_control)
    {
        return Err(KernelError::InvalidInput(
            "Invalid MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID for Code Mode".into(),
        ));
    }
    let pool = state
        .pg_pool()
        .ok_or_else(|| KernelError::InvalidInput("The compute queue requires PostgreSQL".into()))?;
    let required = contract::most(connection.large).1 as u64;
    if state.source_store().backend_id() == "pg" && state.download_disk.build_limit() < required {
        return Err(KernelError::InvalidInput(format!(
            "MUNARIUM_DOWNLOAD_DISK_BYTES must be at least {} for PostgreSQL Code Mode staging",
            2 * required
        )));
    }
    let reg = tokio::time::timeout(
        Duration::from_secs(2),
        Registry::register(pool, env, &connection.queue),
    )
    .await
    .map_err(|_| KernelError::Storage("Code Mode registration timed out".into()))?
    .map_err(|e| match e {
        sqlx::Error::Protocol(reason) if reason.starts_with(registry::POLICY_ERROR) => {
            KernelError::InvalidInput(reason)
        }
        _ => KernelError::Storage("Could not register the Code Mode queue".into()),
    })?;
    let (current, owner) = tokio::sync::watch::channel(Some(reg.clone()));
    state
        .mcp
        .queue
        .set(owner)
        .map_err(|_| KernelError::Storage("Duplicate Code Mode queue registration".into()))?;
    state.workers.start(reg.supervise(connection, current));
    Ok(())
}

fn storage() -> Value {
    kernel_problem(&KernelError::Storage(
        "Code Mode authority could not be verified".into(),
    ))
}
fn forbidden(s: &str) -> Value {
    kernel_problem(&KernelError::Forbidden(s.into()))
}
fn unavailable() -> Value {
    custom_problem(CustomError::mcp_tool_unavailable(
        "Code Mode is disabled for this tool set or deployment.",
    ))
}

struct Request {
    audit: Arc<std::sync::Mutex<Option<crate::interactions::Ticket>>>,
    state: Arc<AppState>,
    caller: Caller,
    revision: Revision,
    rpc_id: Value,
    admission: Admission,
    id: String,
    started: Instant,
    deadline: Deadline,
}

/// A call has the time of a standard run until its manifest is known. A table
/// that needs the large setting then moves the end, once. Every copy follows.
#[derive(Clone)]
struct Deadline {
    first: Instant,
    moved: Arc<OnceLock<Instant>>,
}

impl Deadline {
    fn at(&self) -> Instant {
        *self.moved.get().unwrap_or(&self.first)
    }
    /// Returns `before` the end, also if it moves meanwhile.
    async fn near(&self, before: Duration) {
        loop {
            let end = self.at();
            tokio::time::sleep_until(end - before).await;
            if self.at() == end {
                return;
            }
        }
    }
}

/// The time for one call in seconds. The operator's limit can shorten it.
fn call_time(settings: &mcp::McpSettings, seconds: u64) -> Duration {
    Duration::from_secs(settings.call_deadline_secs.min(seconds))
}

/// Extra time for waiting when the caller allows the full execution budget.
/// A shorter call shares its single deadline between the queue and the run.
fn queue_wait(state: &AppState, seconds: u64, wait_ms: i32) -> Duration {
    let settings = &state.mcp.settings;
    Duration::from_millis(wait_ms as u64).min(Duration::from_secs(
        settings.call_deadline_secs.saturating_sub(seconds),
    ))
}

impl Request {
    /// The operator's choice of the large setting.
    fn large(&self) -> bool {
        let compute = self.state.mcp.settings.compute.as_ref();
        compute.is_some_and(|c| c.large)
    }

    async fn controls(&self) -> Result<(), Value> {
        let s = &self.state.mcp.settings;
        let access = &self.caller.access;
        if !s.enabled
            || !s.tool_sets_enabled
            || s.compute.is_none()
            || !crate::mcp_compute_switch::enabled(&self.state, &access.tenant_id).await
        {
            return Err(unavailable());
        }
        let set =
            mcp::resolve_granted_set(&self.state, &self.caller, &self.admission.tool_set, true)
                .await
                .map_err(|e| match e {
                    mcp::SetEntryError::Resolve(crate::mcp_tool_sets::ResolveError::Storage(_)) => {
                        storage()
                    }
                    _ => unavailable(),
                })?;
        if !set.tools.contains(&"compute_evidence") {
            return Err(unavailable());
        }
        Ok(())
    }

    /// Keep all mutable authority rows stable through the completion write.
    async fn release_authority(&self, db: &mut sqlx::PgConnection) -> Result<(), Value> {
        use crate::mcp_tool_sets as sets;
        use munarium_store_pg::compute;
        let settings = &self.state.mcp.settings;
        let a = &self.admission;
        let name = &a.tool_set;
        let tenant = &a.tenant_id;
        let tools = if settings.tool_sets_file.is_some() {
            sets::resolve_configured(settings, tenant, name, true)
                .map_err(|_| unavailable())?
                .tools
        } else if let Some(set) = sets::builtin(name) {
            if !compute::lock_builtin(db, tenant, name)
                .await
                .map_err(|_| storage())?
                .unwrap_or_else(|| sets::builtin_default_enabled(name))
            {
                return Err(unavailable());
            }
            set.tools
        } else {
            let raw = compute::lock_tools(db, tenant, name)
                .await
                .map_err(|_| storage())?
                .ok_or_else(unavailable)?;
            sets::resolve_tool_list(&raw).map_err(|_| unavailable())?
        };
        if !tools.contains(&a.tool)
            || !crate::mcp_compute_switch::enabled_on(&self.state, db, tenant).await
        {
            return Err(unavailable());
        }
        compute::lock_authority(db, tenant, &a.token_jti)
            .await
            .map_err(|_| storage())?;
        self.credential(db).await
    }

    async fn credential(&self, db: &mut sqlx::PgConnection) -> Result<(), Value> {
        let access = &self.caller.access;
        if access.jti.trim().is_empty() {
            return Err(forbidden("Code Mode requires a token ID."));
        }
        let claims = self
            .state
            .tokens
            .verify(&self.caller.bearer)
            .map_err(|e| match e {
                munarium_access::AccessError::Expired => expired(),
                _ => forbidden("The credential is no longer valid."),
            })?;
        if claims.exp <= chrono::Utc::now().timestamp() {
            return Err(expired());
        }
        let result = if crate::applications::is_application_token(&access.jti) {
            crate::applications::check_live_on(&self.state, access, db)
                .await
                .map(drop)
        } else {
            // A verified signature alone cannot establish that this token
            // can be individually revoked. Require its row for every ID.
            crate::capability_tokens::CapabilityTokens::require_recorded(db, access).await
        };
        result.map_err(|e| api_problem(crate::rest::promote_auth_error(e)))
    }

    async fn authorize(&self) -> Result<(), Value> {
        self.controls().await?;
        let pool = self
            .state
            .pg_pool()
            .ok_or_else(|| problem::audit(Some(false)))?;
        let mut db = pool.acquire().await.map_err(|_| storage())?;
        self.credential(&mut db).await
    }

    fn record(&self) -> Record<'_> {
        let mut record = Record::compute(
            &self.state,
            &self.caller,
            self.admission.form,
            &self.admission.request_id,
            self.revision,
            &self.rpc_id,
            self.started.into_std(),
        );
        record.audit = self.audit.clone();
        record
    }

    fn fits(&self, result: &Value) -> bool {
        !mcp::finalize_rpc_response(
            &self.state,
            self.revision,
            "tools/call",
            &self.rpc_id,
            result.clone(),
        )
        .too_large
    }

    async fn admit(
        &self,
        queue: Option<(
            munarium_store_pg::compute::queue::Owner,
            munarium_store_pg::compute::queue::Admission<'_>,
        )>,
    ) -> Result<Option<i32>, mcp_store::AdmissionFailure> {
        let (_, wait) = mcp_store::admit_with_queue(&self.state, &self.admission, None, queue)
            .await
            .inspect_err(|failure| {
                self.state.metrics.inc(
                    "munarium_mcp_audit_refusals_total",
                    crate::metrics::labels(&[("reason", failure.label())]),
                );
            })?;
        self.state.metrics.inc(
            "munarium_mcp_admissions_total",
            crate::metrics::labels(&[("tool", self.admission.tool), ("form", self.admission.form)]),
        );
        Ok(wait)
    }

    async fn dispatch(&self) -> Result<(), Value> {
        if !mcp_store::begin_dispatch(&self.state, &self.admission.invocation_id, None)
            .await
            .unwrap_or(false)
        {
            return Err(problem::audit(Some(false)));
        }
        self.state.metrics.inc(
            "munarium_mcp_dispatches_total",
            crate::metrics::labels(&[("tool", self.admission.tool)]),
        );
        Ok(())
    }

    fn column_budget(&self, m: &munarium_core::evidence::EvidenceManifest) -> Result<usize, Value> {
        contract::column_budget(
            m,
            self.state.mcp.settings.result_max_bytes,
            &self.rpc_id,
            self.large(),
        )
    }

    async fn describe(&self, page: Option<(usize, String)>) -> Result<Value, Value> {
        let invocation = &self.admission.invocation_id;
        if let Err(failure) = self.admit(None).await {
            if matches!(
                failure,
                mcp_store::AdmissionFailure::LostAck | mcp_store::AdmissionFailure::Deadline
            ) {
                mcp_store::mark_withheld(&self.state, invocation).await;
            }
            self.record().interaction(invocation, 503, None).await;
            self.record().metric("refused");
            return Err(problem::audit(Some(false)));
        }
        let result = timeout_at(self.work_deadline(), async {
            self.dispatch().await?;
            #[cfg(test)]
            self.state
                .mcp
                .faults
                .describe_pause
                .pause_if_enabled()
                .await;
            let artifact = evidence_api::resolve_readable(
                &self.state,
                &self.caller.access,
                &self.id,
                "manifest",
                Some(invocation),
            )
            .await
            .map_err(api_problem)?;
            let value = contract::describe(
                &self.id,
                &artifact.manifest,
                page,
                self.column_budget(&artifact.manifest)?,
                self.large(),
            )?;
            let result = structured_result("projection", value);
            if !self.fits(&result) {
                return Err(problem::too_large());
            }
            let mut db = self
                .state
                .pg_pool()
                .ok_or_else(storage)?
                .begin()
                .await
                .map_err(|_| storage())?;
            let now = munarium_store_pg::evidence::lock_for_compute(
                &mut db,
                &self.caller.access.tenant_id,
                &self.id,
            )
            .await
            .map_err(|_| storage())?
            .ok_or_else(|| custom_problem(CustomError::evidence_expired(&self.id)))?;
            evidence_api::readable(&now, &self.caller.access).map_err(api_problem)?;
            if now.manifest.artifact_hash != artifact.manifest.artifact_hash {
                return Err(problem::mismatch(true));
            }
            self.release_authority(&mut db).await?;
            db.commit().await.map_err(|_| storage())?;
            Ok(result)
        })
        .await
        .unwrap_or_else(|_| Err(problem::timeout()));
        let status = result
            .as_ref()
            .err()
            .and_then(|p: &Value| p["status"].as_i64())
            .unwrap_or(200) as i32;
        let outcome = if result.is_ok() {
            "completed"
        } else {
            "refused"
        };
        mcp_store::record_outcome(
            &self.state,
            invocation,
            false,
            &mcp_store::Outcome {
                outcome,
                http_status: Some(status),
                ..Default::default()
            },
        )
        .await;
        if !self.record().interaction(invocation, status, None).await {
            return Err(problem::audit(None));
        }
        self.record().metric(outcome);
        result
    }
}

pub(crate) async fn call(
    service: &Arc<McpService>,
    caller: &Caller,
    set: &ResolvedToolSet,
    revision: Revision,
    rpc_id: &Value,
    request_id: &str,
    params: &Value,
) -> Result<Value, RpcFailure> {
    let started = Instant::now();
    let state = &service.state;
    let refused = |outcome: &str, p: Value| -> Result<Value, RpcFailure> {
        state.metrics.inc(
            "munarium_mcp_tool_calls_total",
            crate::metrics::labels(&[("tool", "compute_evidence"), ("outcome", outcome)]),
        );
        Ok(problem_result(p))
    };
    let args = match contract::parse(&params["arguments"]) {
        Ok(a) => a,
        Err(p) => return refused("invalid", p),
    };
    if args.program.is_some() && state.mcp.settings.execution == mcp::Execution::RecoveryOnly {
        return refused("refused",custom_problem(CustomError::mcp_tool_unavailable(
            "MUNARIUM_MCP_EXECUTION=recovery-only disables Code Mode runs. Describe is available.")));
    }
    let deadline = Deadline {
        first: started + call_time(&state.mcp.settings, 15),
        moved: Default::default(),
    };
    let request = Request {
        audit: Default::default(),
        state: state.clone(),
        caller: caller.clone(),
        revision,
        rpc_id: rpc_id.clone(),
        id: args.id.into(),
        started,
        deadline: deadline.clone(),
        admission: Admission {
            client_name: crate::mcp_tools::client_name(params),
            invocation_id: format!("mci-{}", uuid::Uuid::now_v7().simple()),
            tenant_id: caller.access.tenant_id.clone(),
            uid: caller.access.uid.clone(),
            token_jti: caller.access.jti.clone(),
            request_id: request_id.into(),
            tool: "compute_evidence",
            protocol_version: revision.as_str(),
            form: args.operation,
            instance_id: state.config.instance_id.clone(),
            tool_set: set.name.clone(),
            tool_set_version: set.version,
            tool_set_source: set.source.as_str(),
        },
    };
    // A run owns its deadline through completion. Returning from a second
    // timer here could race a commit and leave a digest for a withheld result.
    let result = match timeout_at(deadline.first, request.authorize()).await {
        Err(_) => Err(problem::timeout()),
        Ok(Err(p)) => {
            request.record().metric("refused");
            Err(p)
        }
        Ok(Ok(())) => {
            match timeout_at(
                deadline.first,
                request
                    .record()
                    .reserve(&request.admission.invocation_id, args.program.is_some()),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => return refused("refused", custom_problem(error)),
                Err(_) => return refused("refused", problem::timeout()),
            }
            if let Some(program) = args.program {
                request.run(program).await
            } else {
                let page = args.page.map(|(offset, hash)| (offset, hash.to_owned()));
                // describe bounds work internally. An outer timeout could
                // release the reply while audit completion is still running.
                tokio::spawn(munarium_providers::request_context::inherit(
                    crate::limit_notice::inherit(async move { request.describe(page).await }),
                ))
                .await
                .unwrap_or_else(|_| Err(problem::audit(Some(false))))
            }
        }
    };
    Ok(result.unwrap_or_else(problem_result))
}

fn expired() -> Value {
    api_problem(crate::rest::promote_auth_error(
        KernelError::Unauthenticated(crate::state::TOKEN_EXPIRED_DETAIL.into()),
    ))
}
