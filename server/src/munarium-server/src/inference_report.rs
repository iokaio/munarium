// SPDX-License-Identifier: Apache-2.0
//! Tenant-scoped inference attempt and fallback reporting.

use std::{collections::BTreeMap, sync::Arc};

use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Json,
};
use chrono::{DateTime, Utc};
use munarium_core::{KernelError, Result};
use sqlx::PgPool;

use crate::{error::ApiError, report_page::PageQuery, state::AppState};

#[derive(serde::Deserialize, utoipa::IntoParams)]
#[into_params(parameter_in = Query)]
pub(crate) struct InferenceReportQuery {
    /// Inclusive start, in RFC 3339. Defaults to 24 hours before the end.
    pub from: Option<DateTime<Utc>>,
    /// Exclusive end, in RFC 3339. Defaults to the current time.
    pub to: Option<DateTime<Utc>>,
}

#[derive(Default, serde::Serialize, utoipa::ToSchema)]
pub(crate) struct EndpointReport {
    pub provider_config: String,
    pub attempts: i64,
    pub outcomes: BTreeMap<String, i64>,
    pub attempt_reasons: BTreeMap<String, i64>,
    pub fallbacks: i64,
    pub fallback_reasons: BTreeMap<String, i64>,
    pub latency_samples: i64,
    pub p50_latency_ms: Option<f64>,
    pub p95_latency_ms: Option<f64>,
}

#[derive(serde::Serialize, utoipa::ToSchema)]
pub(crate) struct InferenceReportResponse {
    /// Continue with cursor and the same filters. Absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,

    pub from: DateTime<Utc>,
    pub to: DateTime<Utc>,
    pub endpoints: Vec<EndpointReport>,
}

async fn collect_report(
    pool: &PgPool,
    tenant: &str,
    from: DateTime<Utc>,
    to: DateTime<Utc>,
) -> Result<InferenceReportResponse> {
    // Bind fallbacks to the history revision in force when the stage ran.
    // Joining against the current binding would move past fallbacks whenever
    // a collection changes endpoints.
    let rows = sqlx::query_as::<
        _,
        (
            String,
            String,
            Option<String>,
            i64,
            i64,
            Option<f64>,
            Option<f64>,
        ),
    >(
        "WITH attempts AS (
             SELECT provider_config, outcome, reason, latency_ms
               FROM inference_attempts
              WHERE tenant_id = $1 AND started_at >= $2 AND started_at < $3
         )
         SELECT provider_config, 'summary', NULL::text, count(*), count(latency_ms),
                percentile_cont(0.50) WITHIN GROUP (ORDER BY latency_ms::double precision),
                percentile_cont(0.95) WITHIN GROUP (ORDER BY latency_ms::double precision)
           FROM attempts GROUP BY provider_config
          UNION ALL
         SELECT provider_config, 'outcome', outcome, count(*), 0, NULL, NULL
           FROM attempts GROUP BY provider_config, outcome
          UNION ALL
         SELECT provider_config, 'reason', reason, count(*), 0, NULL, NULL
           FROM attempts WHERE reason IS NOT NULL GROUP BY provider_config, reason
          UNION ALL
         SELECT h.binding->>'provider_config', 'fallback', e.reason, count(*), 0, NULL, NULL
           FROM inference_stage_events e
           JOIN collection_inference_binding_history h
             ON h.tenant_id = e.tenant_id AND h.collection_id = e.collection_id
            AND h.revision = e.policy_revision
          WHERE e.tenant_id = $1 AND e.recorded_at >= $2 AND e.recorded_at < $3
            AND e.outcome = 'fallback' AND h.binding->>'provider_config' IS NOT NULL
          GROUP BY h.binding->>'provider_config', e.reason",
    )
    .bind(tenant)
    .bind(from)
    .bind(to)
    .fetch_all(pool)
    .await
    .map_err(super::storage)?;

    let mut endpoints = BTreeMap::<_, EndpointReport>::new();
    for (config, kind, label, count, samples, p50, p95) in rows {
        let endpoint = endpoints
            .entry(config.clone())
            .or_insert_with(|| EndpointReport {
                provider_config: config,
                ..EndpointReport::default()
            });
        match (kind.as_str(), label) {
            ("summary", _) => {
                endpoint.attempts = count;
                endpoint.latency_samples = samples;
                endpoint.p50_latency_ms = p50;
                endpoint.p95_latency_ms = p95;
            }
            ("outcome", Some(label)) => {
                endpoint.outcomes.insert(label, count);
            }
            ("reason", Some(label)) => {
                endpoint.attempt_reasons.insert(label, count);
            }
            ("fallback", Some(label)) => {
                endpoint.fallbacks += count;
                endpoint.fallback_reasons.insert(label, count);
            }
            _ => {}
        }
    }
    Ok(InferenceReportResponse {
        next_cursor: None,
        from,
        to,
        endpoints: endpoints.into_values().collect(),
    })
}

pub(crate) async fn op_inference_report(
    state: &AppState,
    tenant: &str,
    query: InferenceReportQuery,
) -> Result<InferenceReportResponse> {
    let to = query.to.unwrap_or_else(Utc::now);
    let from = query
        .from
        .or_else(|| to.checked_sub_days(chrono::Days::new(1)));
    let from = from
        .filter(|from| *from < to)
        .ok_or_else(|| KernelError::InvalidInput("inference report requires from < to".into()))?;
    collect_report(state.inference.pool()?, tenant, from, to).await
}

#[utoipa::path(get, path = "/v1/reports/inference",
    tag = "reports",
    params(InferenceReportQuery,PageQuery),
    responses((status = 200, description = "inference attempts, fallbacks and latency per endpoint", body = InferenceReportResponse)))]
pub(crate) async fn inference_report(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(mut query): Query<InferenceReportQuery>,
    Query(paging): Query<PageQuery>,
) -> std::result::Result<Json<InferenceReportResponse>, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let page = paging.bind(
        &ctx.tenant_id,
        "inference",
        "provider_config",
        (query.from, query.to),
        munarium_limits::Limit::ReportList,
        None,
    )?;
    query.to.get_or_insert(page.at);
    let mut report = op_inference_report(&state, &ctx.tenant_id, query).await?;
    report.next_cursor = page.project(&mut report.endpoints, |r| r.provider_config.clone())?;
    Ok(Json(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn pg_inference_report_groups_history_and_ignores_unmeasured_latency() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("inference report PostgreSQL test not run: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("s13-{}", uuid::Uuid::new_v4());
        let other = format!("{tenant}-other");
        let store = munarium_store_pg::PgStore::connect(&url, &tenant)
            .await
            .unwrap();
        let pool = store.pool();
        let from = Utc::now() - chrono::Duration::hours(1);
        let to = from + chrono::Duration::hours(2);
        sqlx::query(
            "INSERT INTO inference_attempts
               (tenant_id, attempt_id, provider_config, outcome, reason, latency_ms, started_at,
                purpose, stage, model, caller, estimate_units)
             SELECT tenant, id, cfg, outcome, reason, latency, started_at,
                    'serving','embedding','fixture','operator',1
               FROM (VALUES
                 ($1::text,'legacy','previous','succeeded',NULL,NULL,$3::timestamptz),
                 ($1,'first','lens','succeeded',NULL,10,$3),
                 ($1,'second','lens','failed','transport',30,$3),
                 ($1,'third','lens','started',NULL,NULL,$3),
                 ($1,'outside','lens','failed',NULL,9000,$4),
                 ($2,'other','lens','failed',NULL,8000,$3)
               ) fixture(tenant, id, cfg, outcome, reason, latency, started_at)",
        )
        .bind(&tenant)
        .bind(&other)
        .bind(from)
        .bind(to)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO collection_inference_binding_history
               (tenant_id, collection_id, revision, action, state, binding, actor)
             VALUES ($1,'collection',1,'bind','bound','{\"provider_config\":\"previous\"}','operator'),
                    ($1,'collection',2,'bind','bound','{\"provider_config\":\"lens\"}','operator'),
                    ($2,'collection',1,'bind','bound','{\"provider_config\":\"lens\"}','operator')",
        )
        .bind(&tenant).bind(&other).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO inference_stage_events
               (tenant_id, event_id, collection_id, stage, policy, policy_revision,
                outcome, state, reason, caller, recorded_at)
             VALUES ($1,'fallback','collection','embedding','prefer',1,'fallback','unavailable','transport','operator',$3),
                    ($1,'refused','collection','embedding','require',1,'refused','unavailable','transport','operator',$3),
                    ($1,'late','collection','embedding','prefer',1,'fallback','unavailable','transport','operator',$4),
                    ($2,'other','collection','embedding','prefer',1,'fallback','unavailable','transport','operator',$3)",
        )
        .bind(&tenant).bind(&other).bind(from).bind(to).execute(pool).await.unwrap();

        let report = collect_report(pool, &tenant, from, to).await.unwrap();
        assert_eq!(report.endpoints.len(), 2);
        let lens = &report.endpoints[0];
        assert_eq!(lens.provider_config, "lens");
        assert_eq!(
            (lens.attempts, lens.fallbacks, lens.latency_samples),
            (3, 0, 2)
        );
        assert_eq!(lens.outcomes["started"], 1);
        assert_eq!(lens.attempt_reasons["transport"], 1);
        assert_eq!(
            (lens.p50_latency_ms, lens.p95_latency_ms),
            (Some(20.0), Some(29.0))
        );
        let previous = &report.endpoints[1];
        assert_eq!(previous.provider_config, "previous");
        assert_eq!(
            (
                previous.attempts,
                previous.fallbacks,
                previous.latency_samples
            ),
            (1, 1, 0)
        );
        assert_eq!(
            (previous.p50_latency_ms, previous.p95_latency_ms),
            (None, None)
        );
    }
}
