// SPDX-License-Identifier: Apache-2.0
//! Content-free MCP operations reads. Build each response from a closed set
//! of fields. Never serialize a management DTO, database error or source label.
use crate::{
    error::ApiError,
    inference::{self, report::inference_window, LoadedConfig, StatusState},
    mcp_tools::{decode_cursor, encode_cursor, DEFAULT_PAGE},
    reports_api,
    state::AppState,
};
use chrono::{DateTime, Utc};
use munarium_access::AccessCtx;
use munarium_core::KernelError;
use serde_json::{json, Map, Value};
use std::{sync::atomic::Ordering, time::Duration};
use tokio::time::timeout;

pub(crate) const WINDOWS: &[&str] = &["1h", "24h", "7d", "30d"];
pub(crate) fn kinds(tool: &str) -> &'static [&'static str] {
    match tool {
        "list_work" => &["runs", "builds", "unknown"],
        "report" => &["traffic", "endpoints", "inference", "evidence"],
        _ => &[],
    }
}

fn unknown() -> Value {
    json!({"state":"unknown"})
}

pub(crate) async fn read(
    state: &AppState,
    access: &AccessCtx,
    tool: &str,
    args: &Map<String, Value>,
) -> Result<Value, ApiError> {
    let tenant = access.tenant_id.as_str();
    let get = |k: &str| args.get(k).and_then(Value::as_str);
    match tool {
        "status" => return Ok(status(state, tenant).await),
        "attention" => return Ok(attention(state, tenant).await),
        "explain_problem" => return Ok(explain(get("slug").unwrap_or_default())),
        _ => {}
    }
    let kind = get("kind").unwrap_or_default();
    let window = get("window").unwrap_or("24h");
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_PAGE, |v| v as usize);
    let authority = json!([
        tool,
        kind,
        window,
        tenant,
        access.uid,
        access.jti,
        access.scopes,
        access.mcp_sets,
        crate::mcp_set_policy::cursor_binding()
    ]);
    let fp = crate::state::request_hash(authority.to_string().as_bytes());
    let after = decode_cursor(&fp, get("cursor"))?;
    let invalid = || KernelError::InvalidInput("invalid operations cursor".into());
    if tool == "list_work" {
        let time = after
            .as_ref()
            .map(|(t, _)| t.parse::<DateTime<Utc>>().map_err(|_| invalid()))
            .transpose()?;
        let state_key = after.as_ref().map(|(_, s)| s.as_str());
        let Ok(Some(rows)) =
            timeout(BUDGET, work(state, tenant, kind, time, state_key, limit)).await
        else {
            return Ok(unknown());
        };
        let next = if rows.len() > limit {
            let (at, key, _) = &rows[limit - 1];
            Some(encode_cursor(&fp, &(at.to_rfc3339(), key.clone())))
        } else {
            None
        };
        let items: Vec<_> = rows
            .into_iter()
            .take(limit)
            .map(|(at, key, count)| json!({"at":at,"state":key,"count":count}))
            .collect();
        return Ok(json!({"state":"observed","items":items,"next_cursor":next}));
    }
    // Older report cursors carry only the offset. For inference and
    // evidence, keep the first page's end in the spare cursor field.
    let (start, at) = match after {
        Some((offset, value)) => {
            let at = if value.is_empty() {
                None
            } else if matches!(kind, "inference" | "evidence") {
                Some(value.parse::<DateTime<Utc>>().map_err(|_| invalid())?)
            } else {
                return Err(invalid().into());
            };
            (offset.parse::<usize>().map_err(|_| invalid())?, at)
        }
        None => (0, None),
    };
    let Ok(Ok((summary, rows, end_at))) =
        timeout(BUDGET, report(state, tenant, kind, window, at)).await
    else {
        return Ok(unknown());
    };
    let end = start.saturating_add(limit).min(rows.len());
    let next = (end < rows.len()).then(|| {
        let at = end_at.map(|at| at.to_rfc3339()).unwrap_or_default();
        encode_cursor(&fp, &(end.to_string(), at))
    });
    Ok(
        json!({"state":"observed","window":window,"summary":summary,"items":&rows[start.min(end)..end],"next_cursor":next}),
    )
}

// Static public text comes only from the error registry compiled with this binary.
// An unrecognized slug cannot inject text into an explanation.
fn explain(requested: &str) -> Value {
    const REGISTRY: &str = include_str!("../../../docs/api/errors.md");
    for line in REGISTRY.lines() {
        let Some(row) = line.strip_prefix("| `") else {
            continue;
        };
        let Some((slug, rest)) = row.split_once("`<a id=\"problem-") else {
            continue;
        };
        if slug != requested {
            continue;
        }
        let mut columns = rest.splitn(4, " | ");
        if let (Some(_), Some(status), Some(grpc), Some(description)) = (
            columns.next(),
            columns.next(),
            columns.next(),
            columns.next(),
        ) {
            return json!({"state":"known","slug":slug,"http":status.trim(),"grpc":grpc.trim_matches('`'),"explanation":description.trim_end_matches('|').trim()});
        }
    }
    unknown()
}

const BUDGET: Duration = Duration::from_secs(2);

async fn status(state: &AppState, tenant: &str) -> Value {
    let (store, scale, inference, matrix) = tokio::join!(
        timeout(BUDGET, state.store_ready()),
        timeout(
            BUDGET,
            crate::scale_diagnostics::op_scale_report(state, tenant)
        ),
        timeout(BUDGET, endpoints(state, tenant)),
        matrix(state),
    );
    let server = match store {
        Err(_) | Ok(false) => "unknown",
        Ok(true)
            if state.draining.load(Ordering::Relaxed) || !state.datastore_readiness().admits() =>
        {
            "not_ready"
        }
        Ok(true) => "ready",
    };
    let replicas = match scale {
        Ok(report) if report.replica_membership.status == "observed" => {
            let membership = report.replica_membership;
            json!({"state":"observed","live":membership.replicas.len(),"configured":report.replica_count,
                "exceeds_configured":membership.exceeds_configured,
                "set_policy_mismatch":membership.mcp_set_policy_mismatch,
                "tool_sets_mismatch":membership.mcp_tool_sets_file_mismatch,
                "generation_policy_mismatch":membership.mcp_generation_policy_mismatch})
        }
        _ => unknown(),
    };
    json!({"server":{"state":server},"replicas":replicas,"matrix":matrix,"inference":inference.ok().flatten().unwrap_or_else(unknown)})
}

// Matrix readiness, and next to it the circuit facts of the management report.
// The circuit counts this replica's session reads and can lag behind Matrix.
// No addresses, runbook names or view names.
async fn matrix(state: &AppState) -> Value {
    let Some(client) = &state.matrix.management else {
        return json!({"state":"not_configured"});
    };
    let serves_queries = state.config.matrix_base_url.is_some();
    let (control, query) = client.plane_readiness(serves_queries).await;
    let any = |wanted| control == wanted || query == wanted;
    let overall = if any("not_ready") {
        "not_ready"
    } else if any("unknown") {
        "unknown"
    } else {
        "ready"
    };
    let breaker = &state.matrix.breaker;
    json!({"state":overall,"query":query,"control":control,
        "circuit":if breaker.is_open() {"open"} else {"closed"},
        "consecutive_failures":breaker.consecutive_failures()})
}

// The management status read checks readiness and model inventory only. It
// cannot submit a prompt or run a probe. Bound total time across all endpoints.
async fn endpoints(state: &AppState, tenant: &str) -> Option<Value> {
    let configs = sqlx::query_as::<_, (String, DateTime<Utc>)>(
        "SELECT yaml, text_changed_at FROM provider_configs WHERE tenant_id=$1 ORDER BY name",
    )
    .bind(tenant)
    .fetch_all(state.pg_pool()?)
    .await
    .ok()?;
    let (mut ready, mut unready, mut missing) = (0, 0, 0);
    for (yaml, changed) in configs {
        let config = match LoadedConfig::parse(&yaml, changed) {
            Ok(c) => c,
            Err("config_kind") => continue,
            Err(_) => {
                missing += 1;
                continue;
            }
        };
        match inference::inference_status_for_config(&state.inference, tenant, &config).await {
            Ok(v) if matches!(v.readiness.state, StatusState::Ready) => ready += 1,
            Ok(v) if matches!(v.readiness.state, StatusState::NotReady) => unready += 1,
            _ => missing += 1,
        }
    }
    let observation = if missing > 0 {
        "unknown"
    } else if ready + unready == 0 {
        "not_configured"
    } else {
        "observed"
    };
    Some(json!({"state":observation,"ready":ready,"not_ready":unready,"unknown":missing}))
}

async fn attention(state: &AppState, tenant: &str) -> Value {
    let Ok(checks) = timeout(BUDGET, crate::dashboard::tenant_attention(state, tenant)).await
    else {
        return unknown();
    };
    let mut incomplete = false;
    let mut items = Vec::new();
    for (check, count) in checks {
        if count == Some(0) {
            continue;
        }
        incomplete |= count.is_none();
        items.push(json!({"check":check,"count":count,"state":if count.is_some() {"attention"} else {"unknown"}}));
    }
    json!({"state":if incomplete {"unknown"} else {"observed"},"items":items})
}

// Use the same receipt deadline as MCP recovery. A command receipt marked
// unresolved can also be in progress, so it retains its own state. Ties are
// grouped to avoid putting a user-defined identifier, even encoded, in a cursor.
async fn work(
    state: &AppState,
    tenant: &str,
    kind: &str,
    at: Option<DateTime<Utc>>,
    key: Option<&str>,
    limit: usize,
) -> Option<Vec<(DateTime<Utc>, String, i64)>> {
    // The inclusive time bound lets a prepared plan seek directly to the
    // cursor. The strict pair comparison then handles ties at that time.
    // Only fixed SELECTs are interpolated. All inputs remain bound.
    let page = |source: &str| {
        format!(
            "SELECT at,label,count(*) FROM ({source}) AS work
             WHERE at <= COALESCE($2::timestamptz,'infinity')
               AND ($2 IS NULL OR (at,label)<($2,$3))
             GROUP BY at,label ORDER BY at DESC,label DESC LIMIT $4"
        )
    };
    let sql = match kind {
        "runs" => page(
            "SELECT created_at AS at,
                    CASE WHEN state IN ('running','awaiting_approval','done','failed')
                         THEN state ELSE 'unknown' END AS label
             FROM runbook_runs WHERE tenant_id=$1",
        ),
        "builds" => page(
            "SELECT updated_at AS at,
                    CASE WHEN state IN ('pending','running','succeeded','failed','cancelled','superseded')
                         THEN state ELSE 'unknown' END AS label
             FROM index_build_jobs WHERE tenant_id=$1",
        ),
        "unknown" => {
            // The two labels are disjoint. No group past the first page of
            // either input can reach the merged page. Count ties before LIMIT.
            let commands = page(
                "SELECT created_at AS at,'unresolved' AS label
                 FROM command_receipts WHERE tenant_id=$1 AND state='unresolved'",
            );
            let operations = page(
                "SELECT created_at AS at,'unknown' AS label
                 FROM mcp_operations WHERE tenant_id=$1
                 AND (state='unknown' OR (state='pending' AND deadline_at<=now()))",
            );
            format!("({commands}) UNION ALL ({operations}) ORDER BY at DESC,label DESC LIMIT $4")
        }
        _ => return None,
    };
    sqlx::query_as(&sql)
        .bind(tenant)
        .bind(at)
        .bind(key)
        .bind(limit as i64 + 1)
        .fetch_all(state.pg_pool()?)
        .await
        .ok()
}

// Deliberately omit route strings, endpoint names, refusal reasons and layer
// labels. Even a method can contain a literal request path in older records.
async fn report(
    state: &AppState,
    tenant: &str,
    kind: &str,
    window: &str,
    at: Option<DateTime<Utc>>,
) -> munarium_core::Result<(Value, Vec<Value>, Option<DateTime<Utc>>)> {
    match kind {
        "traffic" => {
            let report = reports_api::op_timeseries(state, tenant, window, None).await?;
            let rows = report
                .buckets
                .into_iter()
                .map(|r| {
                    json!({
                        "at": r.bucket, "requests": r.requests,
                        "errors_4xx": r.errors_4xx, "errors_5xx": r.errors_5xx,
                        "p50_ms": r.p50_latency_ms, "p95_ms": r.p95_latency_ms
                    })
                })
                .collect();
            Ok((json!({"bucket_seconds":report.bucket_seconds}), rows, None))
        }
        "endpoints" => {
            let report = reports_api::op_endpoints(state, tenant, window, 100).await?;
            let rows = report
                .rows
                .into_iter()
                .map(|r| {
                    json!({
                        "requests": r.requests,
                        "errors": (r.error_rate * r.requests as f64).round() as i64,
                        "avg_ms": r.avg_latency_ms, "p95_ms": r.p95_latency_ms
                    })
                })
                .collect();
            Ok((json!({"top":100}), rows, None))
        }
        "inference" => {
            let (seconds, _) = reports_api::parse_window(window)?;
            let report = inference_window(state, tenant, seconds, at).await?;
            let rows = report
                .endpoints
                .into_iter()
                .map(|r| {
                    json!({
                        "attempts": r.attempts, "fallbacks": r.fallbacks,
                        "latency_samples": r.latency_samples,
                        "p50_ms": r.p50_latency_ms, "p95_ms": r.p95_latency_ms
                    })
                })
                .collect();
            Ok((
                json!({"from":report.from,"to":report.to}),
                rows,
                Some(report.to),
            ))
        }
        "evidence" => {
            let (report, end_at) = reports_api::evidence_window(state, tenant, window, at).await?;
            let rows = report
                .layers
                .into_iter()
                .map(|r| {
                    json!({
                        "turns": r.turns, "refusals": r.refusals, "complete": r.complete,
                        "p50_ms": r.p50_ms, "p95_ms": r.p95_ms
                    })
                })
                .collect();
            Ok((
                json!({"hierarchy_turns":report.hierarchy_turns,"legacy_turns":report.legacy_turns,
                "completeness_available":report.completeness_available}),
                rows,
                Some(end_at),
            ))
        }
        _ => Err(KernelError::InvalidInput("unknown report kind".into())),
    }
}
