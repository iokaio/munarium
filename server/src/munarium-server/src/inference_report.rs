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
    query: InferenceReportQuery,
    seconds: i64,
) -> Result<InferenceReportResponse> {
    let invalid = || KernelError::InvalidInput("inference report requires from < to".into());
    let start = |end: DateTime<Utc>| {
        query
            .from
            .or_else(|| end.checked_sub_signed(chrono::Duration::seconds(seconds)))
            .filter(|from| *from < end)
            .ok_or_else(invalid)
    };
    // Reject invalid caller bounds before reading. Preserve their precision
    // in the reply even though PostgreSQL timestamps use microseconds.
    if let Some(to) = query.to {
        start(to)?;
    }
    let rows = munarium_store_pg::report_windows::inference_rows(
        pool, tenant, query.from, query.to, seconds,
    )
    .await
    .map_err(super::storage)?;
    let to = query.to.unwrap_or(
        rows.first()
            .ok_or_else(|| super::storage(sqlx::Error::RowNotFound))?
            .end_at,
    );
    let from = start(to)?;
    let mut endpoints = BTreeMap::<_, EndpointReport>::new();
    for row in rows {
        let Some(config) = row.provider_config else {
            continue;
        };
        let count = row.amount.unwrap_or_default();
        let endpoint = endpoints
            .entry(config.clone())
            .or_insert_with(|| EndpointReport {
                provider_config: config,
                ..EndpointReport::default()
            });
        match (row.kind.as_deref(), row.label) {
            (Some("summary"), _) => {
                endpoint.attempts = count;
                endpoint.latency_samples = row.samples.unwrap_or_default();
                endpoint.p50_latency_ms = row.p50;
                endpoint.p95_latency_ms = row.p95;
            }
            (Some("outcome"), Some(label)) => {
                endpoint.outcomes.insert(label, count);
            }
            (Some("reason"), Some(label)) => {
                endpoint.attempt_reasons.insert(label, count);
            }
            (Some("fallback"), Some(label)) => {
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
    collect_report(state.inference.pool()?, tenant, query, 86_400).await
}

pub(crate) async fn inference_window(
    state: &AppState,
    tenant: &str,
    seconds: i64,
    to: Option<DateTime<Utc>>,
) -> Result<InferenceReportResponse> {
    collect_report(
        state.inference.pool()?,
        tenant,
        InferenceReportQuery { from: None, to },
        seconds,
    )
    .await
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
    let mut page = paging.bind(
        &ctx.tenant_id,
        "inference",
        "provider_config",
        (query.from, query.to),
        munarium_limits::Limit::ReportList,
        None,
    )?;
    if page.after.is_some() {
        query.to.get_or_insert(page.at);
    }
    let mut report = op_inference_report(&state, &ctx.tenant_id, query).await?;
    page.at = report.to;
    report.next_cursor = page.project(&mut report.endpoints, |r| r.provider_config.clone())?;
    Ok(Json(report))
}

#[cfg(test)]
pub(crate) mod tests {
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

        let report = collect_report(
            pool,
            &tenant,
            InferenceReportQuery {
                from: Some(from),
                to: Some(to),
            },
            86_400,
        )
        .await
        .unwrap();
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

    pub(crate) async fn skewed_clock() -> (impl Drop, Arc<AppState>, &'static str) {
        use crate::config::{AuthMode, StaticRole};

        let (db, mut config) = crate::datastore_jobs::drain_tests::isolated_postgres()
            .await
            .expect("PostgreSQL required");
        let tenant = "clock-report";
        config.auth = AuthMode::Static(vec![("operator".into(), tenant.into(), StaticRole::Mgmt)]);
        config.db_max_conns = 1;
        let state = AppState::new(config).await.unwrap();
        let pool = state.inference.pool().unwrap();
        // Simulate a database ahead of the Server on this test's single
        // connection. No machine clock or shared database is changed.
        sqlx::raw_sql(
            "CREATE SCHEMA report_clock;
             CREATE FUNCTION report_clock.now() RETURNS timestamptz LANGUAGE sql STABLE
             AS $$ SELECT pg_catalog.now() + interval '30 seconds' $$;
             SET search_path = report_clock, pg_catalog, public;",
        )
        .execute(pool)
        .await
        .unwrap();
        (db, state, tenant)
    }

    async fn seed_attempts(state: &AppState, tenant: &str) -> DateTime<Utc> {
        let pool = state.inference.pool().unwrap();
        sqlx::query_scalar(
            "INSERT INTO inference_attempts
                (tenant_id,attempt_id,provider_config,started_at,purpose,stage,model,caller,estimate_units)
             SELECT $1,id,id,now() - interval '1 second','serving','embedding','fixture','operator',1
               FROM unnest(ARRAY['a','b']) AS id RETURNING started_at",
        ).bind(tenant).fetch_one(pool).await.unwrap()
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn pg_inference_default_end_uses_database_time_and_survives_paging() {
        let (_db, state, tenant) = skewed_clock().await;
        let started = seed_attempts(&state, tenant).await;
        assert!(started > Utc::now());

        let query = |to| InferenceReportQuery { from: None, to };
        let direct = op_inference_report(&state, tenant, query(None))
            .await
            .unwrap();
        assert_eq!(direct.endpoints.len(), 2);
        assert!(direct.to > started);
        assert_eq!(direct.to - direct.from, chrono::Duration::hours(24));
        let explicit = op_inference_report(&state, tenant, query(Some(started)))
            .await
            .unwrap();
        assert_eq!(explicit.to, started);
        assert!(explicit.endpoints.is_empty());

        let mut headers = HeaderMap::new();
        headers.insert("authorization", "Bearer operator".parse().unwrap());
        let page = |cursor| {
            inference_report(
                State(state.clone()),
                headers.clone(),
                Query(query(None)),
                Query(PageQuery {
                    limit: Some(1),
                    cursor,
                    ..Default::default()
                }),
            )
        };
        let first = page(None).await.unwrap().0;
        assert_eq!(first.endpoints[0].provider_config, "a");
        let second = page(Some(first.next_cursor.unwrap())).await.unwrap().0;
        assert_eq!(second.endpoints[0].provider_config, "b");
        assert_eq!(first.to, second.to);
        assert!(second.next_cursor.is_none());
    }

    #[tokio::test]
    #[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
    async fn pg_operator_inference_default_end_follows_database_time() {
        let (_db, state, tenant) = skewed_clock().await;
        let started = seed_attempts(&state, tenant).await;
        assert!(started > Utc::now());
        let access = munarium_access::AccessCtx::unrestricted("operator", tenant);
        let mut args = serde_json::json!({"kind":"inference","window":"1h","limit":1});
        let first = crate::mcp_operator::read(&state, &access, "report", args.as_object().unwrap())
            .await
            .unwrap();
        assert_eq!(first["items"][0]["attempts"], 1);
        let from: DateTime<Utc> = serde_json::from_value(first["summary"]["from"].clone()).unwrap();
        let to: DateTime<Utc> = serde_json::from_value(first["summary"]["to"].clone()).unwrap();
        assert!(to > started);
        assert_eq!(to - from, chrono::Duration::hours(1));
        args["cursor"] = first["next_cursor"].clone();
        assert!(args["cursor"].is_string());
        let second =
            crate::mcp_operator::read(&state, &access, "report", args.as_object().unwrap())
                .await
                .unwrap();
        assert_eq!(first["summary"], second["summary"]);
        assert_eq!(second["items"][0]["attempts"], 1);
        assert!(second["next_cursor"].is_null());

        // The previous operator issued an offset with an empty last field.
        use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
        let bytes = URL_SAFE_NO_PAD
            .decode(args["cursor"].as_str().unwrap())
            .unwrap();
        let (fingerprint, offset, _): (String, String, String) =
            serde_json::from_slice(&bytes).unwrap();
        args["cursor"] =
            crate::mcp_tools::encode_cursor(&fingerprint, &(offset, String::new())).into();
        let legacy =
            crate::mcp_operator::read(&state, &access, "report", args.as_object().unwrap())
                .await
                .unwrap();
        assert_eq!(legacy["items"], second["items"]);
        assert!(legacy["next_cursor"].is_null());
    }
}
