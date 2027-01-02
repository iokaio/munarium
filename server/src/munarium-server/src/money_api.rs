// SPDX-License-Identifier: Apache-2.0
//! Physical-attempt admission and optional monetary catalog/reporting.
use crate::{error::ApiError, state::AppState};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use chrono::{DateTime, Utc};
use munarium_api_conv::{convert, Convert};
use munarium_api_types::{json::LiteralValue, monetary as dto};
use munarium_core::{
    budget::{BudgetEstimate, BudgetOutcome, BudgetReservation, BudgetStore},
    money::{MoneyUsage, PriceSnapshot},
    provider::{UsageEvidence, UsageSource},
    KernelError, Result,
};
use munarium_providers::accounting::{
    counts_reliable, AttemptObserver, Context, ReplyNote, CONTEXT,
};
use munarium_store_pg::money::{MoneyStore, Observation};
use std::sync::Arc;

#[cfg(test)]
#[path = "money_api_settlement_tests.rs"]
mod settlement_tests;

#[cfg(test)]
#[path = "money_api_limit_tests.rs"]
mod limit_tests;

fn store(state: &AppState) -> Result<MoneyStore> {
    Ok(MoneyStore(crate::runbooks_api::pool(state)?.clone()))
}

struct Observer {
    store: Option<MoneyStore>,
    budgets: Arc<dyn BudgetStore>,
    config: String,
    limit: Option<u64>,
    reservations: tokio::sync::Mutex<std::collections::HashMap<String, BudgetReservation>>,
    admitted: Arc<std::sync::atomic::AtomicBool>,
    tenant: String,
    invocation: String,
    provider: String,
    model: String,
    estimate: u64,
    /// ClearView A8/A9: the MCP call this completion serves and the attempt
    /// bound, when it runs under an MCP tool dispatch. `None` for native
    /// traffic and for embeddings, which this changes nothing for.
    mcp: Option<(
        Arc<crate::mcp_generation::CallContext>,
        u64,
        crate::replica_fleet::McpPolicyIdentity,
    )>,
    mcp_attempts:
        tokio::sync::Mutex<std::collections::HashMap<String, crate::mcp_generation::Attempt>>,
    pool: Option<sqlx::PgPool>,
    metrics: Arc<crate::metrics::Metrics>,
}

#[async_trait::async_trait]
impl AttemptObserver for Observer {
    async fn begin(&self, route: &str) -> Result<String> {
        // MCP allowances first (A8/A9): a refusal here sends nothing and
        // reserves nothing, natively or for MCP. Each HTTP attempt, retries
        // included, is its own reservation.
        let mcp_attempt = match &self.mcp {
            Some((ctx, bound, fleet)) => {
                use crate::mcp_generation::{accounting_unavailable, not_authorized};
                if ctx.paid_enabled && ctx.policy.is_ok() {
                    let pool = self.pool.as_ref().ok_or_else(accounting_unavailable)?;
                    if !fleet
                        .agrees(pool)
                        .await
                        .map_err(|_| accounting_unavailable())?
                    {
                        return Err(not_authorized(
                            "the MCP generation policy is not confirmed across live Server replicas",
                        ));
                    }
                }
                Some(
                    crate::mcp_generation::admit_attempt(
                        self.pool.as_ref(),
                        ctx,
                        &self.config,
                        &self.model,
                        *bound,
                    )
                    .await?,
                )
            }
            None => None,
        };
        let id = match self.begin_native(route).await {
            Ok(id) => id,
            Err(e) => {
                if let Some(a) = &mcp_attempt {
                    crate::mcp_generation::release(self.pool.as_ref(), a).await;
                }
                return Err(e);
            }
        };
        if let Some(a) = mcp_attempt {
            self.mcp_attempts.lock().await.insert(id.clone(), a);
        }
        Ok(id)
    }
    async fn finish(&self, attempt: &str, usage: MoneyUsage) -> Result<()> {
        self.finish_with_notes(attempt, usage, &[]).await
    }
    async fn finish_with_notes(
        &self,
        attempt: &str,
        usage: MoneyUsage,
        notes: &[ReplyNote],
    ) -> Result<()> {
        let mcp_attempt = self.mcp_attempts.lock().await.remove(attempt);
        if let (Some((ctx, bound, _)), Some(a)) = (&self.mcp, mcp_attempt) {
            // Settle once against reliable usage, or against an unreliable sum
            // when both counts are present and exceed the reservation bound.
            // Price-only notes keep reliable counts usable; missing or
            // overflowing sums, or unreliable sums at or below the bound, keep
            // the full reservation.
            let observed = mcp_settled_tokens(&usage, notes, *bound);
            match crate::mcp_generation::settle(self.pool.as_ref(), &a, observed).await {
                Ok((_, excess)) if excess > 0 => self.metrics.inc_by(
                    "munarium_mcp_generation_excess_tokens_total",
                    String::new(),
                    excess,
                ),
                Ok(_) => {}
                Err(e) => {
                    ctx.settlement_failed
                        .store(true, std::sync::atomic::Ordering::Release);
                    tracing::warn!(error = %e, "MCP attempt settle failed; the reservation stands");
                }
            }
        }
        self.finish_native(attempt, usage, notes).await
    }
}

/// Observed token total passed to `mcp_generation::settle`: `Some(input + output)`
/// when counts are reliable, or when counts are unreliable but both are present
/// and their checked `u64` sum exceeds `bound`. Otherwise `None`, so the full
/// MCP reservation bound stands.
pub(crate) fn mcp_settled_tokens(
    usage: &MoneyUsage,
    notes: &[ReplyNote],
    bound: u64,
) -> Option<u64> {
    let sum = usage
        .input
        .zip(usage.output)
        .and_then(|(i, o)| i.checked_add(o));
    if counts_reliable(usage, notes) {
        sum
    } else {
        sum.filter(|&total| total > bound)
    }
}

/// Daily physical-attempt budget evidence derived from reported usage and reply notes.
pub(crate) fn native_budget_evidence(usage: &MoneyUsage, notes: &[ReplyNote]) -> UsageEvidence {
    let unreliable_note = notes.iter().any(|n| n.makes_counts_unreliable())
        || (usage.unknown_categories && !notes.iter().any(|n| n.makes_cost_unknown()));
    let source = if usage.input.is_none() && usage.output.is_none() && !usage.unknown_categories {
        UsageSource::Missing
    } else if unreliable_note {
        UsageSource::Malformed
    } else {
        UsageSource::ProviderReported
    };
    UsageEvidence {
        input_tokens: usage.input,
        output_tokens: usage.output,
        source,
    }
}

/// Accounted units for the monetary ledger observation row. Keeps at least the
/// pre-send estimate while `usage.unknown_categories` is true, matching
/// `MoneyStore::observe`'s shared validation rule.
pub(crate) fn monetary_accounted_units(usage: &MoneyUsage, estimate: u64) -> Option<u64> {
    match (usage.input, usage.output) {
        (Some(i), Some(o)) if !usage.unknown_categories => i.checked_add(o),
        (i, o) => i
            .unwrap_or(0)
            .checked_add(o.unwrap_or(0))
            .map(|v| v.max(estimate)),
    }
}

impl Observer {
    /// Every MCP attempt that began but was never finished: the provider
    /// answered with an error, the transport failed, or a retry replaced it.
    /// The request may have reached the provider, so each one keeps its full
    /// bound as `uncertain` (the same charge `reserved` already counted, so
    /// nothing is charged twice) and its receipt reads honestly.
    async fn settle_unfinished(&self) {
        if self.mcp.is_none() {
            return;
        }
        let unfinished: Vec<_> = self.mcp_attempts.lock().await.drain().collect();
        for (_, attempt) in unfinished {
            if let Err(e) = crate::mcp_generation::settle(self.pool.as_ref(), &attempt, None).await
            {
                tracing::warn!(error = %e, "MCP attempt not marked uncertain; it stays reserved");
            }
        }
    }

    async fn begin_native(&self, route: &str) -> Result<String> {
        // This runs before EACH HTTP send, including retries. A cancelled or
        // failed attempt stays held; the janitor settles its estimate, never
        // refunds possibly executed work. The reserved scope cannot be a tier.
        let reservation = match self
            .budgets
            .reserve_estimated(
                &self.tenant,
                &self.config,
                "all",
                BudgetEstimate {
                    units: self.estimate,
                    revision: Some("physical-attempt-v1"),
                },
                self.limit,
            )
            .await?
        {
            BudgetOutcome::Unlimited => None,
            BudgetOutcome::Granted(r) => Some(r),
            BudgetOutcome::Exhausted { .. } => {
                return Err(KernelError::RateLimited(format!(
                    "{}provider config daily total exhausted; resets at midnight UTC",
                    crate::error::DAILY_CAP_PREFIX,
                )))
            }
        };
        let attempt = if let Some(store) = &self.store {
            store
                .begin(
                    &self.tenant,
                    &self.invocation,
                    &self.provider,
                    route,
                    &self.model,
                    self.estimate,
                )
                .await
        } else {
            Ok(uuid::Uuid::new_v4().simple().to_string())
        };
        match (attempt, reservation) {
            (Ok(id), Some(r)) => {
                self.reservations.lock().await.insert(id.clone(), r);
                self.admitted
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(id)
            }
            (Ok(id), None) => {
                self.admitted
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(id)
            }
            (Err(e), reservation) => {
                // The durable money write failed before dispatch. This is the
                // only refund path: no request has been sent by this attempt.
                if let Some(r) = reservation {
                    if self.budgets.release(&r).await.is_err() {
                        tracing::warn!("pre-dispatch budget release failed; estimate retained");
                    }
                }
                Err(e)
            }
        }
    }
    async fn finish_native(
        &self,
        attempt: &str,
        usage: MoneyUsage,
        notes: &[ReplyNote],
    ) -> Result<()> {
        if let Some(r) = self.reservations.lock().await.remove(attempt) {
            let evidence = native_budget_evidence(&usage, notes);
            match evidence.accounted_units(self.estimate) {
                Ok(units) => {
                    if self
                        .budgets
                        .settle_with_evidence(&r, Some(units), Some(evidence))
                        .await
                        .is_err()
                    {
                        tracing::warn!("attempt usage not persisted; budget estimate retained");
                    }
                }
                Err(_) => tracing::warn!("attempt usage overflow; budget estimate retained"),
            }
        }
        let Some(store) = &self.store else {
            return Ok(());
        };
        let Some(accounted_units) = monetary_accounted_units(&usage, self.estimate) else {
            tracing::warn!("monetary usage overflow; attempt remains unresolved");
            return Ok(());
        };
        let observation = Observation {
            id: format!("{attempt}-response"),
            attempt_id: attempt.into(),
            previous_revision: 0,
            usage,
            accounted_units,
            resolved: true,
            evidence_ref: "provider-response-v1".into(),
            price_id: None,
        };
        if store.observe(&self.tenant, &observation).await.is_err() {
            // The durable pre-send attempt survives. A lost post-send write must
            // not turn an already completed provider call into a retry incentive.
            tracing::warn!("monetary observation not persisted; attempt remains unresolved");
        }
        Ok(())
    }
}

pub(crate) async fn capture<T>(
    calls: &crate::providers_api::ProviderCalls,
    tenant: &str,
    entry: &crate::providers_api::ProviderEntry,
    model: &str,
    estimate: u64,
    mcp_bound: Option<u64>,
    work: impl std::future::Future<Output = T>,
) -> (T, bool) {
    // The serving share of the daily cap: the whole cap unless a shadow
    // allocation (ClearView I2) is set aside from it.
    let limit = entry.doc.spec.budgets.serving_daily_limit();
    let mcp = mcp_bound.and_then(|bound| {
        crate::mcp_generation::current().map(|ctx| {
            (
                ctx,
                bound,
                crate::replica_fleet::McpPolicyIdentity::new(&calls.fleet, &calls.mcp_policy),
            )
        })
    });
    if calls.pool.is_none() && limit.is_none() && mcp.is_none() {
        return (work.await, true);
    }
    // For opt-in admission, tell the logical tier ledger when no attempt was
    // permitted at all. Legacy configurations retain their settlement rules.
    let admitted = Arc::new(std::sync::atomic::AtomicBool::new(limit.is_none()));
    let observer = Arc::new(Observer {
        store: calls.pool.clone().map(MoneyStore),
        budgets: calls.daily_spend.store().clone(),
        config: entry.doc.metadata.name.clone(),
        limit,
        reservations: Default::default(),
        admitted: admitted.clone(),
        tenant: tenant.into(),
        invocation: uuid::Uuid::new_v4().simple().to_string(),
        provider: entry.doc.spec.provider.clone(),
        model: model.into(),
        estimate,
        mcp,
        mcp_attempts: Default::default(),
        pool: calls.pool.clone(),
        metrics: calls.metrics.clone(),
    });
    let result = CONTEXT
        .scope(
            Context::new(observer.clone(), entry.doc.spec.openrouter_provider.clone()),
            work,
        )
        .await;
    // A successful attempt was finished inside the provider; whatever is
    // left began and never finished.
    observer.settle_unfinished().await;
    (result, admitted.load(std::sync::atomic::Ordering::SeqCst))
}

#[utoipa::path(get, path = "/v1/monetary/prices", responses((status = 200, body = [dto::MonetaryPrice])), tag = "reports")]
pub async fn monetary_prices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> std::result::Result<axum::response::Response, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let prices = store(&state)?.prices(&ctx.tenant_id).await?;
    let reply: Vec<dto::MonetaryPrice> = prices.into_iter().map(convert).collect();
    state.memory.json(&reply, crate::body_budget::WHOLE)
}

#[utoipa::path(post, path = "/v1/monetary/prices", request_body = dto::MonetaryPrice, responses((status = 200, body = dto::MonetaryPriceReceipt)), tag = "reports")]
pub async fn add_monetary_price(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<LiteralValue>,
) -> std::result::Result<Json<dto::MonetaryPriceReceipt>, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let request: dto::MonetaryPrice =
        serde_json::from_value(body.0).map_err(|e| KernelError::InvalidInput(e.to_string()))?;
    let price: PriceSnapshot = request.convert()?;
    store(&state)?.add_price(&ctx.tenant_id, &price).await?;
    Ok(Json(dto::MonetaryPriceReceipt { id: price.id }))
}

#[utoipa::path(post, path = "/v1/monetary/observations", request_body = dto::MonetaryObservation, responses((status = 200, body = dto::MonetaryCalculation)), tag = "reports")]
pub async fn add_monetary_observation(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<LiteralValue>,
) -> std::result::Result<Json<dto::MonetaryCalculation>, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let body: dto::MonetaryObservation =
        serde_json::from_value(body.0).map_err(|e| KernelError::InvalidInput(e.to_string()))?;
    let observation = Observation {
        id: body.id,
        attempt_id: body.attempt_id,
        previous_revision: body.previous_revision,
        usage: body.usage.convert(),
        accounted_units: body.accounted_units,
        resolved: body.resolved,
        evidence_ref: body.evidence_ref,
        price_id: body.price_id,
    };
    Ok(Json(
        store(&state)?
            .observe(&ctx.tenant_id, &observation)
            .await?
            .convert(),
    ))
}

#[derive(serde::Deserialize)]
pub struct MoneyQuery {
    from: DateTime<Utc>,
    to: DateTime<Utc>,
}

#[utoipa::path(get, path = "/v1/reports/money", params(crate::report_page::PageQuery,("from" = String, Query, description = "Required RFC 3339 inclusive submission bound"), ("to" = String, Query, description = "Required RFC 3339 exclusive submission bound")), responses((status = 200, body = dto::MonetaryReport)), tag = "reports")]
pub async fn monetary_report(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<MoneyQuery>,
    Query(query): Query<crate::report_page::PageQuery>,
) -> std::result::Result<Json<dto::MonetaryReport>, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let page = query.bind(
        &ctx.tenant_id,
        "money",
        "submitted_id",
        (q.from, q.to),
        munarium_limits::Limit::ReportList,
        None,
    )?;
    let (report, more) = store(&state)?
        .report_page(&ctx.tenant_id, q.from, q.to, page.after.as_ref(), page.size)
        .await?;
    let next_cursor = if more {
        let last = report.attempts.last().ok_or_else(|| {
            KernelError::Storage("monetary report has no continuation key".into())
        })?;
        Some(page.encode((last.submitted_at, last.id.clone()))?)
    } else {
        None
    };
    Ok(Json(dto::MonetaryReport {
        next_cursor,
        totals_scope: page.size.map(|_| "page".into()),
        scope: report.scope.into(),
        entire_tenant_bill: report.entire_tenant_bill,
        unrecorded_attempts: report.unrecorded_attempts,
        coverage: dto::MonetaryCoverage {
            attempts: report.coverage.attempts,
            priced: report.coverage.priced,
            missing_price: report.coverage.missing_price,
            missing_usage: report.coverage.missing_usage,
            unknown_categories: report.coverage.unknown_categories,
            unresolved: report.coverage.unresolved,
        },
        known_subtotals_micro_units: report.known_subtotals_micro_units,
        accounted_units: report.accounted_units,
        observed_input_tokens: report.observed_input_tokens,
        observed_output_tokens: report.observed_output_tokens,
        attempts: report
            .attempts
            .into_iter()
            .map(|a| dto::MonetaryAttempt {
                id: a.id,
                invocation_id: a.invocation_id,
                provider: a.provider,
                route: a.route,
                model: a.model,
                submitted_at: a.submitted_at.to_rfc3339(),
                revision: a.revision,
                accounted_units: a.accounted_units,
                usage: a.usage.convert(),
                unresolved: a.unresolved,
                calculation: a.calculation.convert(),
            })
            .collect(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::{to_bytes, Body};
    use axum::http::Request;
    use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    #[tokio::test]
    async fn monetary_rest_grpc_authority_tenant_isolation_and_large_amounts() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return;
        };
        let tenant = format!("money-api-{}", uuid::Uuid::new_v4());
        let auth = crate::config::AuthMode::Static(vec![
            (
                "money-admin".into(),
                tenant.clone(),
                crate::config::StaticRole::Mgmt,
            ),
            (
                "money-reader".into(),
                tenant.clone(),
                crate::config::StaticRole::Ro,
            ),
            (
                "money-writer".into(),
                tenant.clone(),
                crate::config::StaticRole::Rw,
            ),
            (
                "other-admin".into(),
                format!("other-{tenant}"),
                crate::config::StaticRole::Mgmt,
            ),
        ]);
        let state = crate::providers_api::usage_tests::test_state_with_auth(Some(url), auth).await;
        let router = crate::rest::router(state.clone());
        let grpc = crate::grpc_api::ServerApiSvc::new(state.clone());
        let price = json!({"id":"fictional-large","provider":"fictional","route":"a".repeat(64),"model":"fixture","currency":"USD",
            "valid_from":"2020-01-01T00:00:00Z","valid_until":"2090-01-01T00:00:00Z","basis":"inclusive",
            "rates":{"input":{"micro_units":9007199254740993u64,"per_tokens":1},"output":{"micro_units":0,"per_tokens":1}}});
        let call = |token: &str, body: Vec<u8>| {
            let mut req = tonic::Request::new(pb::ServerApiRequest {
                body,
                ..Default::default()
            });
            req.metadata_mut()
                .insert("authorization", format!("Bearer {token}").parse().unwrap());
            req
        };
        // The normative integer field must not accept a JSON marker object,
        // including when another crate enables serde_json/arbitrary_precision.
        let mut invalid = price.clone();
        invalid["rates"]["input"]["micro_units"] = json!({"$serde_json::private::Number":"1"});
        assert_eq!(
            grpc.add_monetary_price(call("money-admin", serde_json::to_vec(&invalid).unwrap()))
                .await
                .unwrap_err()
                .code(),
            tonic::Code::InvalidArgument
        );
        let too_wide = serde_json::to_string(&price)
            .unwrap()
            .replace("9007199254740993", "18446744073709551616");
        assert_eq!(
            grpc.add_monetary_price(call("money-admin", too_wide.into_bytes()))
                .await
                .unwrap_err()
                .code(),
            tonic::Code::InvalidArgument
        );
        for token in ["money-reader", "money-writer"] {
            for (method, path, body) in [
                ("GET", "/v1/monetary/prices", Value::Null),
                ("POST", "/v1/monetary/prices", price.clone()),
                ("POST", "/v1/monetary/observations", json!({})),
                (
                    "GET",
                    "/v1/reports/money?from=2020-01-01T00:00:00Z&to=2090-01-01T00:00:00Z",
                    Value::Null,
                ),
            ] {
                let response = router
                    .clone()
                    .oneshot(
                        Request::builder()
                            .method(method)
                            .uri(path)
                            .header("authorization", format!("Bearer {token}"))
                            .header("content-type", "application/json")
                            .body(Body::from(serde_json::to_vec(&body).unwrap()))
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(response.status(), 403);
            }
            assert_eq!(
                grpc.add_monetary_price(call(token, serde_json::to_vec(&price).unwrap()))
                    .await
                    .unwrap_err()
                    .code(),
                tonic::Code::PermissionDenied
            );
            assert_eq!(
                grpc.monetary_prices(call(token, vec![]))
                    .await
                    .unwrap_err()
                    .code(),
                tonic::Code::PermissionDenied
            );
            assert_eq!(
                grpc.add_monetary_observation(call(token, b"{}".to_vec()))
                    .await
                    .unwrap_err()
                    .code(),
                tonic::Code::PermissionDenied
            );
        }
        let response = grpc
            .add_monetary_price(call("money-admin", serde_json::to_vec(&price).unwrap()))
            .await
            .unwrap()
            .into_inner();
        assert_eq!(response.status, 200);
        let ledger = store(&state).unwrap();
        let attempt = ledger
            .begin(
                &tenant,
                "invocation",
                "fictional",
                &"a".repeat(64),
                "fixture",
                10,
            )
            .await
            .unwrap();
        let obs = json!({"id":"observation","attempt_id":attempt,"previous_revision":0,"usage":{"input":1,"output":0,"cache_read":null,"cache_write":null,"reasoning":null,"context":null,"unknown_categories":false},"accounted_units":1,"resolved":true,"evidence_ref":"fictional-receipt","price_id":null});
        let result = grpc
            .add_monetary_observation(call("money-admin", serde_json::to_vec(&obs).unwrap()))
            .await
            .unwrap()
            .into_inner();
        let calc: Value = serde_json::from_slice(&result.body).unwrap();
        assert_eq!(calc["micro_units"], "9007199254740993");
        let rest = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/v1/reports/money?from=2020-01-01T00:00:00Z&to=2090-01-01T00:00:00Z")
                    .header("authorization", "Bearer money-admin")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(rest.status(), 200);
        let rest: Value =
            serde_json::from_slice(&to_bytes(rest.into_body(), usize::MAX).await.unwrap()).unwrap();
        for token in ["money-admin", "other-admin", "money-reader"] {
            let mut request = call(token, vec![]);
            request.get_mut().query_parameters = vec![
                pb::ServerApiParameter {
                    name: "from".into(),
                    value: "2020-01-01T00:00:00Z".into(),
                },
                pb::ServerApiParameter {
                    name: "to".into(),
                    value: "2090-01-01T00:00:00Z".into(),
                },
            ];
            let response = grpc.monetary_report(request).await;
            if token == "money-reader" {
                assert_eq!(response.unwrap_err().code(), tonic::Code::PermissionDenied);
                continue;
            }
            let value: Value =
                serde_json::from_slice(&response.unwrap().into_inner().body).unwrap();
            if token == "money-admin" {
                assert_eq!(rest, value);
                assert_eq!(
                    value["known_subtotals_micro_units"]["USD"],
                    "9007199254740993"
                );
            } else {
                assert_eq!(value["coverage"]["attempts"], 0);
            }
        }
        assert_eq!(
            grpc.add_monetary_observation(call("other-admin", serde_json::to_vec(&obs).unwrap()))
                .await
                .unwrap_err()
                .code(),
            tonic::Code::NotFound
        );
    }
}
