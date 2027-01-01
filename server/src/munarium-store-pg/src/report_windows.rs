// SPDX-License-Identifier: Apache-2.0
//! Report windows use the same database clock as the underlying events.
use chrono::{DateTime, Utc};
use sqlx::PgPool;

#[derive(sqlx::FromRow)]
pub struct InferenceRow {
    pub end_at: DateTime<Utc>,
    pub provider_config: Option<String>,
    pub kind: Option<String>,
    pub label: Option<String>,
    pub amount: Option<i64>,
    pub samples: Option<i64>,
    pub p50: Option<f64>,
    pub p95: Option<f64>,
}

pub async fn inference_rows(
    pool: &PgPool,
    tenant: &str,
    from: Option<DateTime<Utc>>,
    to: Option<DateTime<Utc>>,
    seconds: i64,
) -> Result<Vec<InferenceRow>, sqlx::Error> {
    // Bind fallbacks to the history revision in force when the stage ran.
    // Joining against the current binding would move past fallbacks whenever
    // a collection changes endpoints.
    // Keep the clock row even for an empty report. Both aggregations
    // must use the same half-open interval, including the fallback join.
    sqlx::query_as(
        "WITH bounds AS (
             SELECT COALESCE($3::timestamptz, now()) AS end_at
         ), span AS (
             SELECT COALESCE($2::timestamptz, end_at - make_interval(secs => $4)) AS start_at,
                    end_at FROM bounds
         ), attempts AS (
             SELECT provider_config, outcome, reason, latency_ms
               FROM inference_attempts CROSS JOIN span
              WHERE tenant_id = $1 AND started_at >= span.start_at AND started_at < span.end_at
         ), totals(provider_config, kind, label, amount, samples, p50, p95) AS (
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
          CROSS JOIN span
          WHERE e.tenant_id = $1 AND e.recorded_at >= span.start_at AND e.recorded_at < span.end_at
            AND e.outcome = 'fallback' AND h.binding->>'provider_config' IS NOT NULL
          GROUP BY h.binding->>'provider_config', e.reason
         )
         SELECT end_at, provider_config, kind, label, amount, samples, p50, p95
         FROM bounds LEFT JOIN totals ON true",
    )
    .bind(tenant)
    .bind(from)
    .bind(to)
    .bind(seconds as f64)
    .fetch_all(pool)
    .await
}

/// Each row carries the statement's upper bound for continuation. No rows
/// means there cannot be a next page. Evidence includes both endpoints.
pub async fn evidence_rows(
    pool: &PgPool,
    tenant: &str,
    seconds: i64,
    to: Option<DateTime<Utc>>,
) -> Result<Vec<(DateTime<Utc>, Option<serde_json::Value>)>, sqlx::Error> {
    sqlx::query_as(
        "SELECT end_at, hierarchy
           FROM session_turns
           CROSS JOIN (SELECT COALESCE($3::timestamptz, now()) AS end_at) bounds
          WHERE tenant_id = $1 AND created_at >= end_at - make_interval(secs => $2)
            AND created_at <= end_at",
    )
    .bind(tenant)
    .bind(seconds as f64)
    .bind(to)
    .fetch_all(pool)
    .await
}
