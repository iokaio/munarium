// SPDX-License-Identifier: Apache-2.0
//! The one execute path, behind both planes.
//!
//! `POST /v1/contracts/{name}/execute` and `matrix.v1.MatrixQuery/Execute`
//! call this and nothing else. It used to be the REST handler's body; it was
//! lifted out when the gRPC plane arrived (2026-08-29) so that the two planes
//! cannot diverge — the same tenant check, the same budget reservation before
//! the source is touched, the same settle-or-release, the same journal record
//! (which names the plane in `via`), the same metrics.
//!
//! `progress` is called at each stage. REST passes a no-op; gRPC turns each
//! call into a `Progress` event on the stream.
//!
//! Every refusal is journaled (1.6.0), including the ones raised before the
//! budget step: a tenant mismatch, a contract or source that does not load, a
//! class that cannot be chosen, a source that cannot be wired. Before, only a
//! refusal at or after the budget left a row.

use crate::rest::{class_for_intent, dialect_of, pinned_domains, source_was_touched};
use crate::state::{AppState, Caller};
use munarium_matrix_core::Refusal;
use munarium_matrix_store::journal::JournalRecord;
use munarium_matrix_types::contract::{EvidenceBlock, IntentKind, QueryIntent};

/// Where one execution's time went, as the REST plane reports it in a
/// `Server-Timing` header and the journal keeps it (2026-08-30, §18.3).
///
/// `total_ms` is the wall clock around the workers' call — bind, compile,
/// the statement, canonicalize, seal. `source_ms` and `seal_ms` are the two
/// pieces Matrix does not own; the difference is Matrix's own share, which is
/// what the plan's transport-share formula needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ExecuteReport {
    pub total_ms: u64,
    pub source_ms: u64,
    pub seal_ms: u64,
}

impl ExecuteReport {
    /// Matrix's own time: everything the source and the seal did not take.
    pub fn matrix_ms(&self) -> u64 {
        self.total_ms.saturating_sub(self.source_ms + self.seal_ms)
    }

    /// The `Server-Timing` header value (RFC-standard shape; browsers and
    /// `curl -i` both show it). Names are deliberately short and stable —
    /// the measurement harness parses them.
    pub fn server_timing(&self) -> String {
        format!(
            "total;dur={}, source;dur={}, seal;dur={}, matrix;dur={}",
            self.total_ms,
            self.source_ms,
            self.seal_ms,
            self.matrix_ms()
        )
    }
}

/// Run a contract for an intent. Every failure is a typed refusal; a store
/// failure on the way is reported as the source being unavailable, because
/// from the caller's side that is what it is.
pub async fn execute_intent(
    state: &std::sync::Arc<AppState>,
    caller: &Caller,
    name: &str,
    intent: &QueryIntent,
    request_id: Option<String>,
    via: &'static str,
    progress: impl FnMut(&'static str),
) -> Result<EvidenceBlock, Refusal> {
    execute_intent_timed(state, caller, name, intent, request_id, via, progress)
        .await
        .map(|(block, _)| block)
}

/// [`execute_intent`], with the timing breakdown beside the block. The REST
/// plane uses this to answer a `Server-Timing` header; the other planes take
/// the block alone.
pub async fn execute_intent_timed(
    state: &std::sync::Arc<AppState>,
    caller: &Caller,
    name: &str,
    intent: &QueryIntent,
    request_id: Option<String>,
    via: &'static str,
    progress: impl FnMut(&'static str),
) -> Result<(EvidenceBlock, ExecuteReport), Refusal> {
    // The intent carries its own tenant in the authorization snapshot. It must
    // match the token's, or a caller could seal evidence into someone else's
    // tenant by editing a field.
    if intent.authorization.tenant != caller.tenant {
        let refusal = Refusal::policy_denied(format!(
            "the intent's authorization snapshot names tenant '{}' but this token is for '{}'",
            intent.authorization.tenant, caller.tenant
        ));
        return Err(refuse_early(
            state,
            caller,
            name,
            structured_asset_kind(intent),
            request_id,
            via,
            refusal,
        )
        .await);
    }

    // A semantic intent names a metric view, not a contract; the same
    // pipeline with the fingerprint gate in the middle.
    if intent.kind == IntentKind::Semantic {
        return execute_metric_intent(state, caller, name, intent, request_id, via, progress).await;
    }

    execute_structured_intent(state, caller, name, intent, request_id, via, None, progress)
        .await
        .map(|(traced, report)| (traced.block, report))
}

/// Execute under a specifically named, explicitly declared source class.
/// Query-document jobs use the same budget, journaling and sealing path as
/// interactive Mode B calls while retaining the sealed typed result.
pub async fn execute_document_section(
    state: &std::sync::Arc<AppState>,
    caller: &Caller,
    name: &str,
    intent: &QueryIntent,
    document_class: &munarium_matrix_types::assets::QueryDocumentClass,
    section: &munarium_matrix_types::assets::QueryDocumentSectionSpec,
    historical: bool,
) -> Result<munarium_matrix_workers::query::Traced, Refusal> {
    if intent.authorization.tenant != caller.tenant || intent.kind != IntentKind::StructuredQuery {
        let refusal =
            Refusal::policy_denied("query-document section has an invalid tenant or intent kind");
        return Err(refuse_early(
            state,
            caller,
            name,
            Some("QueryContract"),
            None,
            "query-document",
            refusal,
        )
        .await);
    }
    execute_structured_intent(
        state,
        caller,
        name,
        intent,
        None,
        "query-document",
        Some((&section.source_class, document_class, section, historical)),
        |_| {},
    )
    .await
    .map(|(traced, _)| traced)
}

#[allow(clippy::too_many_arguments)]
async fn execute_structured_intent(
    state: &std::sync::Arc<AppState>,
    caller: &Caller,
    name: &str,
    intent: &QueryIntent,
    request_id: Option<String>,
    via: &'static str,
    document_class: Option<(
        &str,
        &munarium_matrix_types::assets::QueryDocumentClass,
        &munarium_matrix_types::assets::QueryDocumentSectionSpec,
        bool,
    )>,
    mut progress: impl FnMut(&'static str),
) -> Result<(munarium_matrix_workers::query::Traced, ExecuteReport), Refusal> {
    let prepared = async {
        progress("loading");
        let contract = crate::runtime::load_contract(state, &caller.tenant, name).await?;
        progress("wiring");
        let source =
            crate::runtime::load_data_source(state, &caller.tenant, &contract.spec.source).await?;

        let class = if let Some((name, document, _, _)) = document_class {
            munarium_matrix_workers::query_document::select_source_class(
                &source.spec.authorization,
                name,
                document,
                &intent.authorization,
            )?
        } else {
            let classes = munarium_matrix_workers::resolve_classes(&source.spec.authorization)?;
            class_for_intent(&classes, &intent.authorization)?.clone()
        };
        let wiring = crate::runtime::wire_for_class(state, source, &class).await?;
        let dialect = dialect_of(wiring.adapter.as_ref())?;
        if let Some((_, _, section, true)) = document_class {
            munarium_matrix_workers::query_document::check_compiled_history(
                &contract, section, &dialect,
            )?;
        }
        Ok::<_, Refusal>((contract, class, wiring, dialect))
    }
    .await;
    let (contract, class, wiring, dialect) = match prepared {
        Ok(p) => p,
        Err(r) => {
            return Err(refuse_early(
                state,
                caller,
                name,
                Some("QueryContract"),
                request_id,
                via,
                r,
            )
            .await)
        }
    };
    let domains = pinned_domains(state, &caller.tenant, &contract).await;

    let ctx = munarium_matrix_workers::ExecuteContext {
        source_id: &wiring.source.metadata.name,
        source_version: wiring.source.metadata.version,
        dialect: &dialect,
        pinned_domains: &domains,
        identity: &munarium_matrix_adapter::EffectiveIdentity {
            class: Some(class.name.clone()),
            credential_ref: class.credential_ref.clone(),
            principal: class
                .credential_ref
                .clone()
                .unwrap_or_else(|| "source-native".into()),
        },
        authorization_class: class.as_core(),
        source_limits: munarium_matrix_adapter::Limits {
            max_rows: wiring.source.spec.limits.max_rows,
            max_bytes: wiring.source.spec.limits.max_bytes,
            timeout_ms: wiring.source.spec.limits.statement_timeout_ms,
        },
    };

    // --- Budget. Reserved BEFORE the source is touched, because a ceiling
    // enforced after the work is a report, not a ceiling.
    progress("budget");
    let budget = match state
        .store
        .reserve_budget(
            &caller.tenant,
            &wiring.source.metadata.name,
            1,
            wiring.source.spec.limits.budget_per_hour,
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(e) => {
            let r = Refusal::source_unavailable(format!("budget store: {e}"));
            return Err(refuse_early(
                state,
                caller,
                name,
                Some("QueryContract"),
                request_id,
                via,
                r,
            )
            .await);
        }
    };
    let reservation = match budget {
        munarium_matrix_store::BudgetOutcome::Granted(r) => Some(r),
        munarium_matrix_store::BudgetOutcome::Unlimited => None,
        munarium_matrix_store::BudgetOutcome::Exhausted {
            requested,
            remaining,
            limit,
        } => {
            let refusal = Refusal::budget_exceeded(format!(
                "source '{}' has {remaining} of {limit} unit(s) left this hour and this \
                 execution needs {requested}",
                wiring.source.metadata.name
            ));
            journal(
                state,
                caller,
                JournalRecord::new("execute", "refused")
                    .asset("QueryContract", contract.metadata.asset_ref())
                    .source(&wiring.source.metadata.name)
                    .request(request_id)
                    .via(via)
                    .refused(&refusal),
            )
            .await;
            state
                .metrics
                .inc("matrix_executions_total", &[("result", "exhausted")]);
            return Err(refusal);
        }
    };

    progress("executing");
    let started = std::time::Instant::now();
    let mut verification_started = false;
    let outcome = async {
        if !contract.spec.verified_questions.is_empty() {
            let verification =
                ensure_contract_verification(state, caller, &wiring, &contract, &ctx);
            if let Some(deadline) = intent.deadline_at {
                let remaining = (deadline - chrono::Utc::now()).num_milliseconds();
                if remaining <= 0 {
                    return Err(Refusal::deadline_exceeded(
                        "the intent deadline passed before verification",
                    ));
                }
                verification_started = true;
                tokio::time::timeout(
                    std::time::Duration::from_millis(remaining as u64),
                    verification,
                )
                .await
                .map_err(|_| {
                    Refusal::deadline_exceeded("contract verification exceeded the intent deadline")
                })??;
            } else {
                verification_started = true;
                verification.await?;
            }
        }
        munarium_matrix_workers::execute_traced(
            wiring.adapter.as_ref(),
            wiring.server.as_ref(),
            &contract,
            intent,
            &ctx,
        )
        .await
    }
    .await;
    let elapsed = started.elapsed();

    // Settle or release. A reservation left held is reclaimed by the sweep, so
    // the failure direction here is "budget stays spent", which is the safe one.
    if let Some(r) = &reservation {
        let spent = verification_started
            || outcome.is_ok()
            || outcome.as_ref().err().is_some_and(source_was_touched);
        let _ = if spent {
            state.store.settle_budget(r, None).await
        } else {
            state.store.release_budget(r).await
        };
    }

    // Outcome is a LABEL, not two metrics: a refusal rate is only meaningful
    // against the total, and splitting them makes that a query rather than a
    // reading.
    let result = if outcome.is_ok() { "ok" } else { "refused" };
    state.metrics.execution(result, elapsed);

    let base = JournalRecord::new("execute", result)
        .asset("QueryContract", contract.metadata.asset_ref())
        .source(&wiring.source.metadata.name)
        .request(request_id)
        .via(via)
        .duration(elapsed.as_millis());
    match &outcome {
        Ok(t) => {
            journal(
                state,
                caller,
                base.evidence(t.block.evidence_id().map(str::to_string))
                    .rows(rows_of(&t.block))
                    .timings(t.timings.source_ms, t.timings.seal_ms),
            )
            .await
        }
        Err(r) => journal(state, caller, base.refused(r)).await,
    }
    if outcome.is_ok() {
        progress("sealed");
    }
    outcome.map(|t| {
        let report = ExecuteReport {
            total_ms: elapsed.as_millis() as u64,
            source_ms: t.timings.source_ms,
            seal_ms: t.timings.seal_ms,
        };
        (t, report)
    })
}

/// Ensure the latest verification covers the current source schema. Automatic
/// verification reserves its own budget because it runs additional queries.
async fn ensure_contract_verification(
    state: &AppState,
    caller: &Caller,
    wiring: &crate::runtime::Wiring,
    contract: &munarium_matrix_types::QueryContractDoc,
    ctx: &munarium_matrix_workers::ExecuteContext<'_>,
) -> Result<(), Refusal> {
    let latest = state
        .store
        .latest_metric_verification(
            &caller.tenant,
            "QueryContract",
            &contract.metadata.name,
            contract.metadata.version,
        )
        .await
        .map_err(|e| Refusal::source_unavailable(format!("verification store: {e}")))?;
    let (posture, current) = wiring.adapter.introspect().await?;
    if !posture.ok() {
        return Err(Refusal::policy_denied(
            "source posture does not satisfy its requirements",
        ));
    }
    let current_fingerprint = class_scoped_fingerprint(&current.fingerprint, ctx);
    if !needs_contract_verification(latest.as_ref(), &current_fingerprint)? {
        return Ok(());
    }
    let units = i64::try_from(contract.spec.verified_questions.len()).unwrap_or(i64::MAX);
    let reservation = match state
        .store
        .reserve_budget(
            &caller.tenant,
            &wiring.source.metadata.name,
            units,
            wiring.source.spec.limits.budget_per_hour,
        )
        .await
        .map_err(|e| Refusal::source_unavailable(format!("verification budget: {e}")))?
    {
        munarium_matrix_store::BudgetOutcome::Granted(r) => Some(r),
        munarium_matrix_store::BudgetOutcome::Unlimited => None,
        munarium_matrix_store::BudgetOutcome::Exhausted { .. } => {
            return Err(Refusal::budget_exceeded(
                "insufficient budget to verify this contract",
            ));
        }
    };
    let verification = munarium_matrix_workers::verify_with_fingerprint(
        wiring.adapter.as_ref(),
        wiring.server.as_ref(),
        contract,
        &caller.tenant,
        ctx,
    )
    .await;
    if let Some(reservation) = &reservation {
        // Once verification starts, conservatively charge all reserved units.
        state
            .store
            .settle_budget(reservation, None)
            .await
            .map_err(|e| {
                Refusal::source_unavailable(format!("verification budget settlement: {e}"))
            })?;
    }
    let (outcomes, fingerprint) = verification?;
    let fingerprint = class_scoped_fingerprint(&fingerprint, ctx);
    let failed = outcomes.iter().filter(|outcome| !outcome.ok).count();
    state
        .store
        .record_metric_verification(
            &caller.tenant,
            &munarium_matrix_store::MetricVerificationRecord {
                kind: "QueryContract",
                view_name: &contract.metadata.name,
                view_version: contract.metadata.version,
                fingerprint: &fingerprint,
                passed: outcomes.len() - failed,
                failed,
            },
        )
        .await
        .map_err(|e| Refusal::source_unavailable(format!("verification store: {e}")))?;
    if failed > 0 {
        return Err(Refusal::schema_drift(
            "the contract's verified questions failed",
        ));
    }
    Ok(())
}

pub(crate) fn class_scoped_fingerprint(
    fingerprint: &str,
    ctx: &munarium_matrix_workers::ExecuteContext<'_>,
) -> String {
    let input = serde_json::json!([
        "query-contract-class-verification-v1",
        fingerprint,
        ctx.identity.class,
        ctx.identity.credential_ref,
        ctx.authorization_class,
    ]);
    munarium_matrix_core::canon::hash_hex(input.to_string().as_bytes())
}

fn needs_contract_verification(
    latest: Option<&munarium_matrix_store::MetricVerification>,
    fingerprint: &str,
) -> Result<bool, Refusal> {
    match latest {
        None => Ok(true),
        Some(record) if record.fingerprint != fingerprint => Ok(true),
        Some(record) if record.failed > 0 => Err(Refusal::schema_drift(
            "the latest verification of this contract failed",
        )),
        Some(_) => Ok(false),
    }
}

/// The semantic half of [`execute_intent`]: load the metric view instead of a
/// contract, look up the fingerprint its last verification recorded, and run
/// the workers' semantic path under the same budget, journal and metrics.
async fn execute_metric_intent(
    state: &std::sync::Arc<AppState>,
    caller: &Caller,
    name: &str,
    intent: &QueryIntent,
    request_id: Option<String>,
    via: &'static str,
    mut progress: impl FnMut(&'static str),
) -> Result<(EvidenceBlock, ExecuteReport), Refusal> {
    progress("loading");
    let doc = match crate::runtime::load_semantic_view(state, &caller.tenant, name, None).await {
        Ok(doc) => doc,
        Err(r) => return Err(refuse_early(state, caller, name, None, request_id, via, r).await),
    };
    let view = doc.as_view();
    let prepared = async {
        progress("wiring");
        let source = crate::runtime::load_data_source(state, &caller.tenant, view.source()).await?;
        let classes = munarium_matrix_workers::resolve_classes(&source.spec.authorization)?;
        let class = class_for_intent(&classes, &intent.authorization)?.clone();
        let wiring = crate::runtime::wire_for_class(state, source, &class).await?;
        let dialect = dialect_of(wiring.adapter.as_ref())?;
        Ok::<_, Refusal>((class, wiring, dialect))
    }
    .await;
    let (class, wiring, dialect) = match prepared {
        Ok(p) => p,
        Err(r) => {
            return Err(
                refuse_early(state, caller, name, Some(view.kind()), request_id, via, r).await,
            )
        }
    };
    let domains = std::collections::BTreeMap::new();

    let ctx = munarium_matrix_workers::ExecuteContext {
        source_id: &wiring.source.metadata.name,
        source_version: wiring.source.metadata.version,
        dialect: &dialect,
        pinned_domains: &domains,
        identity: &munarium_matrix_adapter::EffectiveIdentity {
            class: Some(class.name.clone()),
            credential_ref: class.credential_ref.clone(),
            principal: class
                .credential_ref
                .clone()
                .unwrap_or_else(|| "source-native".into()),
        },
        authorization_class: class.as_core(),
        source_limits: munarium_matrix_adapter::Limits {
            max_rows: wiring.source.spec.limits.max_rows,
            max_bytes: wiring.source.spec.limits.max_bytes,
            timeout_ms: wiring.source.spec.limits.statement_timeout_ms,
        },
    };

    // The fingerprint a passing verification recorded. A failing latest
    // record counts as none: the last word on the definition is that it no
    // longer answers as it did.
    let verified = match state
        .store
        .latest_metric_verification(&caller.tenant, view.kind(), view.name(), view.version())
        .await
    {
        Ok(v) => v.filter(|v| v.failed == 0).map(|v| v.fingerprint),
        Err(e) => {
            let r = Refusal::source_unavailable(format!("verification store: {e}"));
            return Err(
                refuse_early(state, caller, name, Some(view.kind()), request_id, via, r).await,
            );
        }
    };

    progress("budget");
    let budget = match state
        .store
        .reserve_budget(
            &caller.tenant,
            &wiring.source.metadata.name,
            1,
            wiring.source.spec.limits.budget_per_hour,
        )
        .await
    {
        Ok(outcome) => outcome,
        Err(e) => {
            let r = Refusal::source_unavailable(format!("budget store: {e}"));
            return Err(
                refuse_early(state, caller, name, Some(view.kind()), request_id, via, r).await,
            );
        }
    };
    let reservation = match budget {
        munarium_matrix_store::BudgetOutcome::Granted(r) => Some(r),
        munarium_matrix_store::BudgetOutcome::Unlimited => None,
        munarium_matrix_store::BudgetOutcome::Exhausted {
            requested,
            remaining,
            limit,
        } => {
            let refusal = Refusal::budget_exceeded(format!(
                "source '{}' has {remaining} of {limit} unit(s) left this hour and this \
                 execution needs {requested}",
                wiring.source.metadata.name
            ));
            journal(
                state,
                caller,
                JournalRecord::new("execute", "refused")
                    .asset(view.kind(), view.asset_ref())
                    .source(&wiring.source.metadata.name)
                    .request(request_id)
                    .via(via)
                    .refused(&refusal),
            )
            .await;
            state
                .metrics
                .inc("matrix_executions_total", &[("result", "exhausted")]);
            return Err(refusal);
        }
    };

    progress("executing");
    let started = std::time::Instant::now();
    let outcome = munarium_matrix_workers::execute_metric_traced(
        wiring.adapter.as_ref(),
        wiring.server.as_ref(),
        view,
        intent,
        verified.as_deref(),
        &ctx,
    )
    .await;
    let elapsed = started.elapsed();

    if let Some(r) = &reservation {
        let spent = outcome.is_ok() || outcome.as_ref().err().is_some_and(source_was_touched);
        let _ = if spent {
            state.store.settle_budget(r, None).await
        } else {
            state.store.release_budget(r).await
        };
    }

    let result = if outcome.is_ok() { "ok" } else { "refused" };
    state.metrics.execution(result, elapsed);

    let base = JournalRecord::new("execute", result)
        .asset(view.kind(), view.asset_ref())
        .source(&wiring.source.metadata.name)
        .request(request_id)
        .via(via)
        .duration(elapsed.as_millis());
    match &outcome {
        Ok(t) => {
            journal(
                state,
                caller,
                base.evidence(t.block.evidence_id().map(str::to_string))
                    .rows(rows_of(&t.block))
                    .timings(t.timings.source_ms, t.timings.seal_ms),
            )
            .await
        }
        Err(r) => journal(state, caller, base.refused(r)).await,
    }
    if outcome.is_ok() {
        progress("sealed");
    }
    outcome.map(|t| {
        let report = ExecuteReport {
            total_ms: elapsed.as_millis() as u64,
            source_ms: t.timings.source_ms,
            seal_ms: t.timings.seal_ms,
        };
        (t.block, report)
    })
}

/// Rows a block carries, for the journal's `rows_out`.
///
/// A `Count` block is one row by construction — the count IS the row — and a
/// block with no rows at all reports zero. Reporting a count block as zero rows
/// would make a journal reader think it returned nothing.
pub fn rows_of(block: &EvidenceBlock) -> usize {
    match block {
        EvidenceBlock::CompleteTable { rows, .. } => rows.len(),
        EvidenceBlock::Count { .. } => 1,
        _ => 0,
    }
}

/// A semantic intent may refer to either of the two view kinds.
pub(crate) fn structured_asset_kind(intent: &QueryIntent) -> Option<&'static str> {
    (intent.kind == IntentKind::StructuredQuery).then_some("QueryContract")
}

/// Journal a refusal raised before the budget step and hand it back. The row
/// names the contract or view as the caller asked for it, because the asset
/// may not have loaded.
pub(crate) async fn refuse_early(
    state: &AppState,
    caller: &Caller,
    name: &str,
    asset_kind: Option<&str>,
    request_id: Option<String>,
    via: &str,
    refusal: Refusal,
) -> Refusal {
    let rec = JournalRecord::new("execute", "refused");
    let rec = match asset_kind {
        Some(kind) => rec.asset(kind, name),
        None => rec.untyped_ref(name),
    };
    journal(
        state,
        caller,
        rec.request(request_id).via(via).refused(&refusal),
    )
    .await;
    refusal
}

async fn journal(state: &AppState, caller: &Caller, rec: JournalRecord) {
    // REST emits the refusal when it maps the problem to an HTTP response.
    if let Some(code) = rec
        .refusal_code
        .as_deref()
        .filter(|_| rec.via.as_deref() != Some(crate::rest::VIA_API))
    {
        tracing::info!(target: "munarium_refusals", {event.name = crate::logging::PROBLEM, error.code = code, tenant = %caller.tenant, request_id = rec.request_id.as_deref()}, "execution refused");
    }
    if let Err(e) = state.store.journal(&caller.tenant, caller.stamp(rec)).await {
        tracing::warn!(event.name = crate::logging::JOURNAL, error = %e, tenant = %caller.tenant, "journal write failed");
    }
}

#[cfg(test)]
mod verification_tests {
    use super::*;

    struct FakeAdapter {
        fingerprint: std::sync::Arc<std::sync::Mutex<String>>,
        calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
        fail: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait::async_trait]
    impl munarium_matrix_adapter::SourceAdapter for FakeAdapter {
        fn kind(&self) -> &'static str {
            "dynamodb"
        }
        fn adapter_version(&self) -> &'static str {
            "test"
        }
        fn capabilities(&self) -> munarium_matrix_adapter::Capabilities {
            let mut caps = munarium_matrix_adapter::Capabilities::minimal("sealed_result");
            caps.query_contracts = true;
            caps.dialect = Some("dynamodb-partiql".into());
            caps
        }
        async fn probe(
            &self,
        ) -> munarium_matrix_adapter::Result<munarium_matrix_adapter::ProbeResult> {
            unreachable!()
        }
        async fn introspect(
            &self,
        ) -> munarium_matrix_adapter::Result<(
            munarium_matrix_adapter::RolePosture,
            munarium_matrix_adapter::SchemaFingerprint,
        )> {
            Ok((
                munarium_matrix_adapter::RolePosture {
                    principal: "fixture".into(),
                    checks: vec![],
                },
                munarium_matrix_adapter::SchemaFingerprint {
                    fingerprint: self.fingerprint.lock().unwrap().clone(),
                    tables: vec![],
                },
            ))
        }
        async fn read_batch(
            &self,
            _: &str,
            _: &[String],
            _: &munarium_matrix_core::checkpoint::Checkpoint,
            _: munarium_matrix_adapter::ReadMode<'_>,
            _: &munarium_matrix_adapter::EffectiveIdentity,
            _: munarium_matrix_adapter::Limits,
        ) -> munarium_matrix_adapter::Result<munarium_matrix_adapter::RecordBatch> {
            unreachable!()
        }
        async fn execute(
            &self,
            _: &str,
            _: &munarium_matrix_adapter::BoundParameters,
            _: &munarium_matrix_adapter::EffectiveIdentity,
            _: munarium_matrix_adapter::Limits,
        ) -> munarium_matrix_adapter::Result<munarium_matrix_adapter::ExecutedResult> {
            unreachable!()
        }
        async fn execute_with_schema(
            &self,
            _: &str,
            _: &munarium_matrix_adapter::BoundParameters,
            _: &munarium_matrix_adapter::EffectiveIdentity,
            _: munarium_matrix_adapter::Limits,
            schema: &munarium_matrix_core::ResultSchema,
        ) -> munarium_matrix_adapter::Result<munarium_matrix_adapter::ExecutedResult> {
            use std::sync::atomic::Ordering;
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail.load(Ordering::SeqCst) {
                return Err(Refusal::not_covered("fixture failure"));
            }
            let now = chrono::Utc::now();
            Ok(munarium_matrix_adapter::ExecutedResult {
                result: munarium_matrix_core::TypedResult {
                    schema: schema.clone(),
                    rows: vec![],
                    truncated: false,
                    denied_columns: vec![],
                    authorization_class: Default::default(),
                },
                snapshot_marker: None,
                isolation: Some("no snapshot isolation".into()),
                engine: None,
                statement_id: None,
                started_at: now,
                ended_at: now,
            })
        }
    }

    #[tokio::test]
    #[ignore = "needs a disposable MUNARIUM_MATRIX_TEST_DATABASE_URL"]
    async fn changed_fingerprint_reverifies_and_failed_result_blocks_execution() {
        use std::sync::{
            atomic::{AtomicBool, AtomicUsize, Ordering},
            Arc, Mutex,
        };
        let url =
            std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").expect("disposable PostgreSQL URL");
        let store = munarium_matrix_store::MatrixStore::connect(&url, 5)
            .await
            .unwrap();
        store.migrate().await.unwrap();
        let config = crate::config::Config {
            role: crate::config::Role::All,
            http_addr: "127.0.0.1:0".into(),
            ops_addr: "127.0.0.1:0".into(),
            grpc_addr: None,
            database_url: None,
            db_max_conns: 5,
            auth: crate::config::AuthMode::Disabled,
            server_url: None,
            server_token_ref: None,
            server_inline_seal_bytes: Default::default(),
            target_server_version: "1.5.2".into(),
            max_concurrency: 1,
            egress_default_deny: true,
            log_format_json: false,
            instance_id: "test".into(),
            file_root: None,
            folder_root: None,
            static_token_file: None,
            promotion_min_identity_precision: 0.95,
            promotion_min_value_conformance: 0.99,
            operator: None,
            transport: crate::tls::Transport::plaintext(),
        };
        let state = AppState::new(config, store);
        let caller = Caller::new(format!("verify-fixture-{}", std::process::id()), "rw");
        let munarium_matrix_types::Asset::DataSource(mut source) =
            munarium_matrix_types::parse_asset(include_str!(
                "../../../fixtures/assets/valid/dynamodb-datasource.yaml"
            ))
            .unwrap()
        else {
            panic!("source");
        };
        source.spec.limits.budget_per_hour = Some(10);
        let munarium_matrix_types::Asset::QueryContract(mut contract) =
            munarium_matrix_types::parse_asset(include_str!(
                "../../../fixtures/assets/valid/contract.dynamodb-customer-balance.yaml"
            ))
            .unwrap()
        else {
            panic!("contract");
        };
        contract.spec.verified_questions[0].expect.rows = Some(0);
        contract.spec.verified_questions[0]
            .expect
            .invariants
            .clear();
        let fingerprint = Arc::new(Mutex::new("first".to_string()));
        let calls = Arc::new(AtomicUsize::new(0));
        let fail = Arc::new(AtomicBool::new(false));
        let mut wiring = crate::runtime::Wiring {
            source: *source,
            adapter: Box::new(FakeAdapter {
                fingerprint: fingerprint.clone(),
                calls: calls.clone(),
                fail: fail.clone(),
            }),
            server: Box::new(munarium_matrix_server_client::MockServer::new()),
        };
        let domains = std::collections::BTreeMap::new();
        let identity = munarium_matrix_adapter::EffectiveIdentity {
            class: None,
            credential_ref: None,
            principal: "fixture".into(),
        };
        let ctx = munarium_matrix_workers::ExecuteContext {
            source_id: "inventory",
            source_version: 1,
            dialect: "dynamodb-partiql",
            pinned_domains: &domains,
            identity: &identity,
            authorization_class: Default::default(),
            source_limits: munarium_matrix_adapter::Limits {
                max_rows: 10,
                max_bytes: 100_000,
                timeout_ms: 10_000,
            },
        };
        ensure_contract_verification(&state, &caller, &wiring, &contract, &ctx)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        ensure_contract_verification(&state, &caller, &wiring, &contract, &ctx)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        *fingerprint.lock().unwrap() = "second".into();
        ensure_contract_verification(&state, &caller, &wiring, &contract, &ctx)
            .await
            .unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        *fingerprint.lock().unwrap() = "third".into();
        fail.store(true, Ordering::SeqCst);
        assert_eq!(
            ensure_contract_verification(&state, &caller, &wiring, &contract, &ctx)
                .await
                .unwrap_err()
                .code,
            "schema_drift"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        assert_eq!(
            ensure_contract_verification(&state, &caller, &wiring, &contract, &ctx)
                .await
                .unwrap_err()
                .code,
            "schema_drift"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        contract.metadata.version = 2;
        wiring.source.spec.limits.budget_per_hour = Some(0);
        assert_eq!(
            ensure_contract_verification(&state, &caller, &wiring, &contract, &ctx)
                .await
                .unwrap_err()
                .code,
            "budget_exceeded"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 3);
        let (settled, held): (i64, i64) = sqlx::query_as(
            "SELECT COALESCE(SUM(units) FILTER (WHERE state = 'settled'), 0)::bigint, \
                    COALESCE(SUM(units) FILTER (WHERE state = 'held'), 0)::bigint \
               FROM matrix.budget_reservations WHERE tenant_id = $1 AND source_name = $2",
        )
        .bind(&caller.tenant)
        .bind(&wiring.source.metadata.name)
        .fetch_one(state.store.pool())
        .await
        .unwrap();
        assert_eq!((settled, held), (3, 0));
    }

    #[test]
    fn contract_verification_tracks_changes_and_failing_latest_results() {
        let record = |fingerprint: &str, failed| munarium_matrix_store::MetricVerification {
            fingerprint: fingerprint.into(),
            passed: 1,
            failed,
            verified_at: "test".into(),
        };
        assert!(needs_contract_verification(None, "first").unwrap());
        assert!(!needs_contract_verification(Some(&record("first", 0)), "first").unwrap());
        assert!(needs_contract_verification(Some(&record("first", 0)), "second").unwrap());
        assert_eq!(
            needs_contract_verification(Some(&record("first", 1)), "first")
                .unwrap_err()
                .code,
            "schema_drift"
        );
        assert!(needs_contract_verification(Some(&record("first", 1)), "second").unwrap());
    }

    #[test]
    fn contract_verification_cache_is_scoped_to_class_and_credential() {
        let domains = std::collections::BTreeMap::new();
        let identity = munarium_matrix_adapter::EffectiveIdentity {
            class: Some("reader-a".into()),
            credential_ref: Some("env:READER_A".into()),
            principal: "fixture".into(),
        };
        let mut ctx = munarium_matrix_workers::ExecuteContext {
            source_id: "fixture",
            source_version: 1,
            dialect: "dynamodb-partiql",
            pinned_domains: &domains,
            identity: &identity,
            authorization_class: Default::default(),
            source_limits: munarium_matrix_adapter::Limits {
                max_rows: 1,
                max_bytes: 1,
                timeout_ms: 1,
            },
        };
        let original = class_scoped_fingerprint("schema", &ctx);
        assert_eq!(original, class_scoped_fingerprint("schema", &ctx));
        assert_ne!(original, class_scoped_fingerprint("changed", &ctx));
        let other = munarium_matrix_adapter::EffectiveIdentity {
            class: Some("reader-b".into()),
            credential_ref: Some("env:READER_B".into()),
            principal: "fixture".into(),
        };
        ctx.identity = &other;
        assert_ne!(original, class_scoped_fingerprint("schema", &ctx));
        ctx.identity = &identity;
        ctx.authorization_class.access_level = 1;
        assert_ne!(original, class_scoped_fingerprint("schema", &ctx));
    }
}
