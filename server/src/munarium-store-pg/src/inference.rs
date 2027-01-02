// SPDX-License-Identifier: Apache-2.0
//! Calls of inference endpoints, the probes that qualify an endpoint, and the
//! bindings that give a collection one.

use crate::storage_err;
use chrono::{DateTime, Utc};
use munarium_core::Result;
use serde_json::{json, Value};
use sqlx::{PgConnection, PgExecutor, PgPool};

/// Units fit a ledger counter, or count as its maximum.
fn units(n: u64) -> i64 {
    i64::try_from(n).unwrap_or(i64::MAX)
}

fn new_id() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

/// One physical call, recorded before it leaves.
pub struct NewAttempt<'a> {
    pub purpose: &'a str,
    pub stage: &'a str,
    pub provider_config: &'a str,
    pub model: &'a str,
    pub caller: &'a str,
    pub collections: &'a [String],
    pub job: Option<&'a str>,
    /// Of the token budget.
    pub reservation: Option<&'a str>,
    pub estimate: u64,
}

/// The ID of the attempt.
pub async fn start_attempt(pool: &PgPool, tenant: &str, new: NewAttempt<'_>) -> Result<String> {
    let attempt = new_id();
    sqlx::query(
        "INSERT INTO inference_attempts
             (tenant_id, attempt_id, purpose, stage, provider_config, model, caller,
              collection_ids, job_id, reservation_id, estimate_units)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(tenant)
    .bind(&attempt)
    .bind(new.purpose)
    .bind(new.stage)
    .bind(new.provider_config)
    .bind(new.model)
    .bind(new.caller)
    .bind(new.collections)
    .bind(new.job)
    .bind(new.reservation)
    .bind(units(new.estimate))
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(attempt)
}

pub struct AttemptOutcome<'a> {
    pub outcome: &'a str,
    pub reason: Option<&'a str>,
    pub accounted: Option<u64>,
    pub usage_source: Option<&'a str>,
    pub latency_ms: i64,
}

/// Close the attempt. An attempt that was closed stays as it is.
pub async fn finish_attempt(
    pool: &PgPool,
    tenant: &str,
    attempt: &str,
    end: AttemptOutcome<'_>,
) -> Result<()> {
    sqlx::query(
        "UPDATE inference_attempts
            SET outcome = $3, reason = $4, accounted_units = $5, usage_source = $6,
                finished_at = now(), latency_ms = $7
          WHERE tenant_id = $1 AND attempt_id = $2 AND finished_at IS NULL",
    )
    .bind(tenant)
    .bind(attempt)
    .bind(end.outcome)
    .bind(end.reason)
    .bind(end.accounted.map(units))
    .bind(end.usage_source)
    .bind(end.latency_ms)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

#[derive(sqlx::FromRow)]
pub struct Attempt {
    pub started_at: DateTime<Utc>,
    pub purpose: String,
    pub stage: String,
    pub model: String,
    pub outcome: String,
    pub reason: Option<String>,
    pub latency_ms: Option<i64>,
}

/// The latest attempts on a provider configuration.
pub async fn recent_attempts(
    pool: &PgPool,
    tenant: &str,
    provider_config: &str,
    limit: i64,
) -> Result<Vec<Attempt>> {
    sqlx::query_as(
        "SELECT started_at, purpose, stage, model, outcome, reason, latency_ms
           FROM inference_attempts
          WHERE tenant_id = $1 AND provider_config = $2
          ORDER BY started_at DESC, attempt_id DESC LIMIT $3",
    )
    .bind(tenant)
    .bind(provider_config)
    .bind(limit)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// What the attempts for a collection used today.
#[derive(sqlx::FromRow)]
pub struct Usage {
    pub purpose: String,
    pub attempts: i64,
    /// A decimal number, which can exceed a ledger counter.
    pub units: String,
    /// Attempts whose endpoint reported no usage.
    pub missing: i64,
}

pub async fn usage_today(pool: &PgPool, tenant: &str, collection: &str) -> Result<Vec<Usage>> {
    sqlx::query_as(
        "SELECT purpose, count(*)::bigint AS attempts,
                COALESCE(sum(accounted_units), 0)::text AS units,
                count(*) FILTER (WHERE usage_source = 'missing')::bigint AS missing
           FROM inference_attempts
          WHERE tenant_id = $1 AND $2 = ANY(collection_ids)
            AND started_at >= (date_trunc('day', now() AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
          GROUP BY purpose ORDER BY purpose",
    )
    .bind(tenant)
    .bind(collection)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// A stage of a search that could not use its endpoint.
pub struct StageEvent<'a> {
    pub collection: &'a str,
    pub stage: &'a str,
    pub policy: &'a str,
    pub policy_revision: i64,
    pub outcome: &'a str,
    pub state: &'a str,
    pub reason: &'a str,
    pub caller: &'a str,
}

pub async fn record_stage_event(pool: &PgPool, tenant: &str, event: StageEvent<'_>) -> Result<()> {
    sqlx::query(
        "INSERT INTO inference_stage_events
             (tenant_id, event_id, collection_id, stage, policy, policy_revision, outcome,
              state, reason, caller)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10)",
    )
    .bind(tenant)
    .bind(new_id())
    .bind(event.collection)
    .bind(event.stage)
    .bind(event.policy)
    .bind(event.policy_revision)
    .bind(event.outcome)
    .bind(event.state)
    .bind(event.reason)
    .bind(event.caller)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// How often a stage used its fallback since then.
pub async fn fallbacks(pool: &PgPool, tenant: &str, since: DateTime<Utc>) -> Result<i64> {
    sqlx::query_scalar(
        "SELECT count(*) FROM inference_stage_events
         WHERE tenant_id = $1 AND outcome = 'fallback' AND recorded_at >= $2",
    )
    .bind(tenant)
    .bind(since)
    .fetch_one(pool)
    .await
    .map_err(storage_err)
}

/// What a candidate would have answered beside the index that served.
pub struct ShadowComparison<'a> {
    pub collection: &'a str,
    pub kind: &'a str,
    pub query_fingerprint: &'a str,
    pub served_index: &'a str,
    pub candidate_index: Option<&'a str>,
    pub outcome: &'a str,
    pub reason: Option<&'a str>,
    pub k: i32,
    pub overlap_at_k: Option<i32>,
    pub top1_agrees: Option<bool>,
    pub moved_positions: Option<i32>,
    pub caller: &'a str,
}

pub async fn record_shadow(
    pool: &PgPool,
    tenant: &str,
    comparison: ShadowComparison<'_>,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO inference_shadow_comparisons
             (tenant_id, comparison_id, collection_id, kind, query_fingerprint,
              served_index_id, candidate_index_id, outcome, reason, k, overlap_at_k,
              top1_agrees, moved_positions, caller)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14)",
    )
    .bind(tenant)
    .bind(new_id())
    .bind(comparison.collection)
    .bind(comparison.kind)
    .bind(comparison.query_fingerprint)
    .bind(comparison.served_index)
    .bind(comparison.candidate_index)
    .bind(comparison.outcome)
    .bind(comparison.reason)
    .bind(comparison.k)
    .bind(comparison.overlap_at_k)
    .bind(comparison.top1_agrees)
    .bind(comparison.moved_positions)
    .bind(comparison.caller)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// The comparisons of the last 24 hours for these collections, by outcome.
pub async fn shadow_outcomes(
    pool: &PgPool,
    tenant: &str,
    collections: &[&str],
) -> Result<Vec<(String, i64)>> {
    sqlx::query_as(
        "SELECT outcome, count(*) FROM inference_shadow_comparisons
          WHERE tenant_id = $1 AND collection_id = ANY($2)
            AND recorded_at >= now() - interval '24 hours'
          GROUP BY outcome ORDER BY outcome",
    )
    .bind(tenant)
    .bind(collections)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// The clock that dates probes and changes of a configuration.
pub async fn now(pool: &PgPool) -> Result<DateTime<Utc>> {
    sqlx::query_scalar("SELECT now()")
        .fetch_one(pool)
        .await
        .map_err(storage_err)
}

pub struct NewProbe<'a> {
    pub provider_config: &'a str,
    pub config_hash: &'a str,
    pub endpoint_fingerprint: &'a str,
    pub embed_model: Option<&'a str>,
    pub rerank_model: Option<&'a str>,
    pub embed_dimensions: Option<i32>,
    pub passed: bool,
    pub checks: Value,
    pub probed_by: &'a str,
    /// When it began, by [`now`].
    pub probed_at: DateTime<Utc>,
}

/// The ID of the probe.
pub async fn record_probe(pool: &PgPool, tenant: &str, new: NewProbe<'_>) -> Result<String> {
    let probe = new_id();
    sqlx::query(
        "INSERT INTO inference_probes
             (tenant_id, probe_id, provider_config, config_hash, endpoint_fingerprint,
              embed_model, rerank_model, embed_dimensions, passed, checks, probed_by,
              probed_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12)",
    )
    .bind(tenant)
    .bind(&probe)
    .bind(new.provider_config)
    .bind(new.config_hash)
    .bind(new.endpoint_fingerprint)
    .bind(new.embed_model)
    .bind(new.rerank_model)
    .bind(new.embed_dimensions)
    .bind(new.passed)
    .bind(new.checks)
    .bind(new.probed_by)
    .bind(new.probed_at)
    .execute(pool)
    .await
    .map_err(storage_err)?;
    Ok(probe)
}

/// Time and result of the last probe of this text of a configuration. One
/// that began before the text last changed does not count.
pub async fn current_probe(
    pool: &PgPool,
    tenant: &str,
    provider_config: &str,
    config_hash: &str,
    text_changed_at: DateTime<Utc>,
) -> Result<Option<(DateTime<Utc>, bool)>> {
    sqlx::query_as(
        "SELECT probed_at, passed FROM inference_probes
          WHERE tenant_id = $1 AND provider_config = $2 AND config_hash = $3
            AND probed_at > $4
          ORDER BY probed_at DESC, probe_id DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(provider_config)
    .bind(config_hash)
    .bind(text_changed_at)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

#[derive(sqlx::FromRow)]
pub struct Probe {
    pub provider_config: String,
    pub probed_at: DateTime<Utc>,
    pub probed_by: String,
    pub passed: bool,
    pub config_hash: String,
}

/// The last probe of each provider configuration.
pub async fn last_probes(pool: &PgPool, tenant: &str) -> Result<Vec<Probe>> {
    sqlx::query_as(
        "SELECT DISTINCT ON (provider_config) provider_config, probed_at, probed_by, passed,
                config_hash
           FROM inference_probes WHERE tenant_id = $1
          ORDER BY provider_config, probed_at DESC, probe_id DESC",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

pub async fn last_probe(
    pool: &PgPool,
    tenant: &str,
    provider_config: &str,
) -> Result<Option<Probe>> {
    sqlx::query_as(
        "SELECT provider_config, probed_at, probed_by, passed, config_hash FROM inference_probes
          WHERE tenant_id = $1 AND provider_config = $2
          ORDER BY probed_at DESC, probe_id DESC LIMIT 1",
    )
    .bind(tenant)
    .bind(provider_config)
    .fetch_optional(pool)
    .await
    .map_err(storage_err)
}

/// The endpoint settings of a collection. Settings that a stage does not have
/// are JSON null or absent.
#[derive(sqlx::FromRow)]
pub struct Binding {
    pub collection_id: String,
    pub revision: i64,
    pub state: String,
    pub provider_config: String,
    pub embedding: Option<Value>,
    pub rerank: Option<Value>,
    pub shadow: Value,
    pub timeout_ms: i32,
    pub semantic_index_id: Option<String>,
    pub prior_index_id: Option<String>,
    pub placement: Option<Value>,
}

/// With `lock`, the binding stays as it is until the caller commits.
pub async fn binding(
    db: impl PgExecutor<'_>,
    tenant: &str,
    collection: &str,
    lock: bool,
) -> Result<Option<Binding>> {
    let sql = format!(
        "SELECT collection_id, revision, state, provider_config, embedding, rerank,
                shadow, timeout_ms, semantic_index_id, prior_index_id, placement
           FROM collection_inference_bindings
          WHERE tenant_id = $1 AND collection_id = $2{}",
        if lock { " FOR UPDATE" } else { "" }
    );
    sqlx::query_as(&sql)
        .bind(tenant)
        .bind(collection)
        .fetch_optional(db)
        .await
        .map_err(storage_err)
}

/// Store a binding at its revision and add that to its history.
pub async fn put_binding(
    db: &mut PgConnection,
    tenant: &str,
    binding: &Binding,
    action: &str,
    actor: &str,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO collection_inference_bindings
             (tenant_id, collection_id, revision, state, provider_config, embedding, rerank,
              shadow, timeout_ms, semantic_index_id, prior_index_id, updated_by, updated_at,
              placement)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,$12, now(), $13)
         ON CONFLICT (tenant_id, collection_id) DO UPDATE SET
             revision = EXCLUDED.revision, state = EXCLUDED.state,
             provider_config = EXCLUDED.provider_config, embedding = EXCLUDED.embedding,
             rerank = EXCLUDED.rerank, shadow = EXCLUDED.shadow,
             timeout_ms = EXCLUDED.timeout_ms, semantic_index_id = EXCLUDED.semantic_index_id,
             prior_index_id = EXCLUDED.prior_index_id, updated_by = EXCLUDED.updated_by,
             updated_at = now(), placement = EXCLUDED.placement",
    )
    .bind(tenant)
    .bind(&binding.collection_id)
    .bind(binding.revision)
    .bind(&binding.state)
    .bind(&binding.provider_config)
    .bind(&binding.embedding)
    .bind(&binding.rerank)
    .bind(&binding.shadow)
    .bind(binding.timeout_ms)
    .bind(&binding.semantic_index_id)
    .bind(&binding.prior_index_id)
    .bind(actor)
    .bind(&binding.placement)
    .execute(&mut *db)
    .await
    .map_err(storage_err)?;
    let mut snapshot = json!({
        "provider_config": binding.provider_config,
        "embedding": binding.embedding,
        "rerank": binding.rerank,
        "shadow": binding.shadow,
        "timeout_ms": binding.timeout_ms,
        "semantic_index_id": binding.semantic_index_id,
        "prior_index_id": binding.prior_index_id,
    });
    // A snapshot without a placement keeps the members it had before there
    // were placements.
    if let Some(placement) = binding.placement.as_ref().filter(|p| !p.is_null()) {
        snapshot["placement"] = placement.clone();
    }
    sqlx::query(
        "INSERT INTO collection_inference_binding_history
             (tenant_id, collection_id, revision, action, state, binding, actor)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(tenant)
    .bind(&binding.collection_id)
    .bind(binding.revision)
    .bind(action)
    .bind(&binding.state)
    .bind(&snapshot)
    .bind(actor)
    .execute(db)
    .await
    .map_err(storage_err)?;
    Ok(())
}

/// A binding with its last change, for a list.
#[derive(sqlx::FromRow)]
pub struct BindingSummary {
    pub collection_id: String,
    pub provider_config: String,
    pub embed_model: Option<String>,
    pub provider_yaml: Option<String>,
    pub rerank_model: Option<String>,
    pub state: String,
    pub revision: i64,
    pub last_action: Option<String>,
    pub last_actor: Option<String>,
    pub last_change: Option<DateTime<Utc>>,
}

/// Every binding, or those to this provider configuration.
pub async fn bindings(
    pool: &PgPool,
    tenant: &str,
    provider_config: Option<&str>,
) -> Result<Vec<BindingSummary>> {
    sqlx::query_as(
        "SELECT b.collection_id, b.provider_config, b.embedding->>'model' AS embed_model,
                p.yaml AS provider_yaml, b.rerank->>'model' AS rerank_model,
                b.state, b.revision, h.action AS last_action, h.actor AS last_actor,
                h.recorded_at AS last_change
           FROM collection_inference_bindings b
           LEFT JOIN provider_configs p ON p.tenant_id = b.tenant_id AND p.name = b.provider_config
           LEFT JOIN LATERAL (
               SELECT action, actor, recorded_at FROM collection_inference_binding_history
                WHERE tenant_id = b.tenant_id AND collection_id = b.collection_id
                ORDER BY revision DESC LIMIT 1
           ) h ON true
          WHERE b.tenant_id = $1 AND ($2::text IS NULL OR b.provider_config = $2)
          ORDER BY b.collection_id",
    )
    .bind(tenant)
    .bind(provider_config)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}

/// How many collections each provider configuration serves.
pub async fn enrolled(pool: &PgPool, tenant: &str) -> Result<Vec<(String, i64)>> {
    sqlx::query_as(
        "SELECT provider_config, count(*) FROM collection_inference_bindings
         WHERE tenant_id = $1 AND state = 'enrolled' GROUP BY provider_config
         ORDER BY provider_config",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .map_err(storage_err)
}
