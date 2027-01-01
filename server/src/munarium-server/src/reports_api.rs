// SPDX-License-Identifier: Apache-2.0
//! management-plane reporting — the monitoring/governance surface.
//! All routes require the mgmt role; everything is tenant-scoped and reads
//! the tables the earlier milestones populate (interactions, sessions,
//! session_turns, access_tokens).

use crate::error::ApiError;
use crate::report_page::{visible, PageQuery};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::Json;
use munarium_api_types as dto;
use munarium_core::budget::{reported_tokens, tokens_left, MAX_TOKEN_ALLOWANCE};
use munarium_core::{KernelError, Result};
use munarium_limits::Limit;
use std::sync::Arc;

type ApiResult<T> = std::result::Result<T, ApiError>;

use crate::runbooks_api::pool;

fn parse_ts(s: &Option<String>, field: &str) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
    match s {
        None => Ok(None),
        Some(raw) => chrono::DateTime::parse_from_rfc3339(raw)
            .map(|t| Some(t.with_timezone(&chrono::Utc)))
            .map_err(|e| KernelError::InvalidInput(format!("{field}: {e} (RFC 3339 expected)"))),
    }
}

/// The audit keyset cursor is the previous page's `created_at` text — which
/// Postgres renders as "2026-08-17 21:05:33.123+00", not RFC 3339. Accept
/// both so a caller can round-trip `next_before` verbatim OR hand-write an
/// RFC 3339 bound; reject anything else as caller error (422, never a
/// storage 500).
fn parse_cursor(s: &Option<String>) -> Result<Option<chrono::DateTime<chrono::Utc>>> {
    match s {
        None => Ok(None),
        Some(raw) => chrono::DateTime::parse_from_rfc3339(raw)
            .or_else(|_| chrono::DateTime::parse_from_str(raw, "%Y-%m-%d %H:%M:%S%.f%#z"))
            .map(|t| Some(t.with_timezone(&chrono::Utc)))
            .map_err(|e| {
                KernelError::InvalidInput(format!(
                    "before: {e} (pass a previous page's next_before, or RFC 3339)"
                ))
            }),
    }
}

// ---------------------------------------------------------------------------
// usage
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct UsageQuery {
    #[serde(default)]
    group_by: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
}

// PostgreSQL returns the integer sum as decimal text. Preserve all signed
// values that the old bigint report could return. A JSON number and its
// aggregate need not fit a ledger counter or even a Rust i128.
fn report_total(decimal: String) -> Result<(i64, Option<String>)> {
    match decimal.parse::<i64>() {
        Ok(value) => Ok((value, None)),
        Err(e)
            if *e.kind() == std::num::IntErrorKind::PosOverflow
                && decimal.bytes().all(|b| b.is_ascii_digit()) =>
        {
            Ok((i64::MAX, Some(decimal)))
        }
        Err(_) => Err(KernelError::Storage(
            "invalid stored report token sum".into(),
        )),
    }
}

pub async fn op_usage(
    state: &AppState,
    tenant: &str,
    group_by: &str,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Vec<dto::UsageRow>> {
    Ok(
        usage_page(state, tenant, group_by, from, to, &PageQuery::default())
            .await?
            .0,
    )
}

async fn usage_page(
    state: &AppState,
    tenant: &str,
    group_by: &str,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
    q: &PageQuery,
) -> Result<(Vec<dto::UsageRow>, Option<String>)> {
    let bound = Limit::UsageRows;
    let mut page = q.bind::<(i64, String)>(
        tenant,
        "usage",
        "interactions_desc_key",
        (group_by, from, to),
        bound,
        Some(bound.default_value()),
    )?;
    let snapshot = page.population(pool(state)?, None).await?.to_string();
    // Two aggregates joined by the grouping key: interaction counts/latency
    // and turn/token spend. Each group_by has its own key expressions.
    let (ikey, tkey_join, tkey) = match group_by {
        "uid" => ("i.uid", "", "t.uid"),
        "session" => ("i.session_id", "", "t.session_id"),
        "runbook" => (
            "i.runbook_ref",
            "JOIN sessions s ON s.tenant_id = t.tenant_id AND s.id = t.session_id",
            "s.runbook_ref",
        ),
        "collection" => ("unnest_key", "", "unnest_key"),
        other => {
            return Err(KernelError::InvalidInput(format!(
                "group_by must be uid|session|runbook|collection, got '{other}'"
            )))
        }
    };

    let sql = if group_by == "collection" {
        let include = visible("", "$8", "$4");
        // Collections: unnest the interaction's collection list; turns join
        // through the same unnest on session_turns.collections_searched.
        format!(
            "WITH i AS (
            SELECT unnest(collection_ids) AS key, latency_ms
              FROM interactions
             WHERE tenant_id = $1 AND collection_ids IS NOT NULL
               AND ($2::timestamptz IS NULL OR created_at >= $2)
               AND ($3::timestamptz IS NULL OR created_at <  $3)
               AND {include}
         ), t AS (
            SELECT unnest(collections_searched) AS key,
                   COALESCE((completion->>'input_tokens')::numeric, 0)  AS itok,
                   COALESCE((completion->>'output_tokens')::numeric, 0) AS otok
              FROM session_turns
             WHERE tenant_id = $1
               AND ($2::timestamptz IS NULL OR created_at >= $2)
               AND ($3::timestamptz IS NULL OR created_at <  $3)
               AND {include}
         )
         SELECT COALESCE(i.key, t.key) AS key,
                COALESCE(i.interactions, 0) AS interactions,
                COALESCE(t.turns, 0) AS turns,
                COALESCE(t.itok, 0)::text AS itok, COALESCE(t.otok, 0)::text AS otok,
                i.avg_latency
           FROM (SELECT key, count(*) AS interactions, avg(latency_ms)::float8 AS avg_latency
                   FROM i GROUP BY key) i
           FULL OUTER JOIN
                (SELECT key, count(*) AS turns, sum(itok) AS itok, sum(otok) AS otok
                   FROM t GROUP BY key) t USING (key)
          WHERE $9::text[] IS NULL OR COALESCE(i.key,t.key)=ANY($9)"
        )
    } else {
        let interactions = visible("i.", "$8", "$4");
        let turns = visible("t.", "$8", "$4");
        format!(
            "SELECT COALESCE(i.key, t.key) AS key,
                    COALESCE(i.interactions, 0) AS interactions,
                    COALESCE(t.turns, 0) AS turns,
                    COALESCE(t.itok, 0)::text AS itok, COALESCE(t.otok, 0)::text AS otok,
                    i.avg_latency
               FROM (SELECT {ikey} AS key, count(*) AS interactions,
                            avg(i.latency_ms)::float8 AS avg_latency
                       FROM interactions i
                      WHERE i.tenant_id = $1 AND {ikey} IS NOT NULL
                        AND ($2::timestamptz IS NULL OR i.created_at >= $2)
                        AND ($3::timestamptz IS NULL OR i.created_at <  $3)
                        AND {interactions}
                      GROUP BY {ikey}) i
               FULL OUTER JOIN
                    (SELECT {tkey} AS key, count(*) AS turns,
                            sum(COALESCE((t.completion->>'input_tokens')::numeric, 0)) AS itok,
                            sum(COALESCE((t.completion->>'output_tokens')::numeric, 0)) AS otok
                       FROM session_turns t {tkey_join}
                      WHERE t.tenant_id = $1
                        AND ($2::timestamptz IS NULL OR t.created_at >= $2)
                        AND ($3::timestamptz IS NULL OR t.created_at <  $3)
                        AND {turns}
                      GROUP BY {tkey}) t USING (key)"
        )
    };

    let group = match group_by {
        "uid" => "uid",
        "session" => "session_id",
        "runbook" => "runbook_ref",
        _ => "unnest(collections)",
    };
    // Count only completed reuses. Their question text and evidence never
    // enter these usage rows. Interactions can expire before the usage
    // record, so apply the collection policy to usage-only keys as well.
    let policy = if group_by == "collection" {
        "WHERE $9::text[] IS NULL OR key=ANY($9)"
    } else {
        ""
    };
    // Reuses belong to the same insert snapshot as interactions and turns.
    // Include usage-only keys before applying the continuation and page limit.
    let include = visible("", "$8", "$4");
    let sql = format!(
        "WITH base AS ({sql}), reused AS (
        SELECT key,count(*) AS n FROM (
          SELECT {group} AS key FROM certified_answer_usage
           WHERE tenant_id=$1 AND ($2::timestamptz IS NULL OR created_at>=$2)
           AND ($3::timestamptz IS NULL OR created_at<$3) AND {include}
        ) u WHERE key IS NOT NULL GROUP BY key)
        SELECT key,COALESCE(base.interactions,0) AS interactions,COALESCE(base.turns,0),
               COALESCE(base.itok,'0'),COALESCE(base.otok,'0'),base.avg_latency,COALESCE(reused.n,0)
        FROM base FULL OUTER JOIN reused USING(key) {policy}"
    );
    let sql = format!(
        "SELECT * FROM ({sql}) AS ranked
        WHERE $5::bigint IS NULL OR interactions < $5 OR (interactions=$5 AND key>$6)
        ORDER BY interactions DESC, key LIMIT $7"
    );
    let mut query = sqlx::query_as(&sql)
        .bind(tenant)
        .bind(from)
        .bind(to)
        .bind(snapshot)
        .bind(page.after.as_ref().map(|k| k.0))
        .bind(page.after.as_ref().map(|k| &k.1))
        .bind(page.fetch())
        .bind(page.at);
    if group_by == "collection" {
        // Some historical records use names and others use ids. Apply
        // the policy before the report limit and before MCP pagination.
        let keys = if crate::mcp_set_policy::active() {
            Some(
                state
                    .retrieval_for(tenant)?
                    .list_collections()
                    .await?
                    .into_iter()
                    .filter(|c| c.status == "active")
                    .flat_map(|c| [c.id, c.name])
                    .collect::<Vec<_>>(),
            )
        } else {
            None
        };
        query = query.bind(keys);
    }
    type UsageTotals = (String, i64, i64, String, String, Option<f64>, i64);
    let mut rows: Vec<UsageTotals> = query
        .fetch_all(pool(state)?)
        .await
        .map_err(|e| KernelError::Storage(e.to_string()))?;
    let next = page.finish(&mut rows, |row| (row.1, row.0.clone()))?;
    let rows = rows
        .into_iter()
        .map(
            |(key, interactions, turns, itok, otok, avg_latency, certified)| {
                let (completion_input_tokens, completion_input_tokens_exact) = report_total(itok)?;
                let (completion_output_tokens, completion_output_tokens_exact) =
                    report_total(otok)?;
                Ok(dto::UsageRow {
                    certified_answers: (certified > 0).then_some(certified),
                    key,
                    interactions,
                    turns,
                    completion_input_tokens,
                    completion_input_tokens_exact,
                    completion_output_tokens,
                    completion_output_tokens_exact,
                    avg_latency_ms: avg_latency,
                })
            },
        )
        .collect::<Result<_>>()?;
    Ok((rows, next))
}

/// GET /v1/reports/usage
#[utoipa::path(get, path = "/v1/reports/usage",
    params(PageQuery,("group_by" = Option<String>, Query, description = "uid | session | runbook | collection (default uid)"),
           ("from" = Option<String>, Query, description = "RFC 3339 inclusive lower bound"),
           ("to" = Option<String>, Query, description = "RFC 3339 exclusive upper bound")),
    responses((status = 200, body = dto::UsageResponse)), tag = "reports")]
pub async fn usage(
    State(state): State<Arc<AppState>>,
    Query(q): Query<UsageQuery>,
    Query(page): Query<PageQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::UsageResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let group_by = q.group_by.as_deref().unwrap_or("uid").to_string();
    let from = parse_ts(&q.from, "from")?;
    let to = parse_ts(&q.to, "to")?;
    let (rows, next_cursor) =
        usage_page(&state, &ctx.tenant_id, &group_by, from, to, &page).await?;
    Ok(Json(dto::UsageResponse {
        next_cursor,
        group_by,
        from: q.from,
        to: q.to,
        rows,
    }))
}

// ---------------------------------------------------------------------------
// audit
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct AuditQuery {
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    runbook: Option<String>,
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
    #[serde(default)]
    limit: Option<i64>,
    /// Include the captured request/response bodies (off by default —
    /// envelope-only pages are much lighter).
    #[serde(default)]
    bodies: bool,
    /// Keyset cursor: only entries strictly older than this timestamp.
    /// Pass the previous page's `next_before` verbatim.
    #[serde(default)]
    before: Option<String>,
}

/// The audit read's parameters — the REST query and the /admin audit page
/// (2026-08-27) both build one of these, so the trail has ONE query.
#[derive(Debug, Default)]
pub struct AuditFilter {
    pub uid: Option<String>,
    pub session_id: Option<String>,
    pub runbook: Option<String>,
    pub from: Option<String>,
    pub to: Option<String>,
    pub limit: Option<i64>,
    pub bodies: bool,
    pub before: Option<String>,
    /// Console overview drill-down.
    pub errors_only: bool,
}

impl From<AuditQuery> for AuditFilter {
    fn from(q: AuditQuery) -> Self {
        Self {
            uid: q.uid,
            session_id: q.session_id,
            runbook: q.runbook,
            from: q.from,
            to: q.to,
            limit: q.limit,
            bodies: q.bodies,
            before: q.before,
            errors_only: false,
        }
    }
}

/// GET /v1/reports/audit — the interaction trail, newest first.
#[utoipa::path(get, path = "/v1/reports/audit",
    params(PageQuery,("uid" = Option<String>, Query), ("session_id" = Option<String>, Query),
           ("runbook" = Option<String>, Query), ("from" = Option<String>, Query),
           ("to" = Option<String>, Query),
           ("bodies" = Option<bool>, Query, description = "include captured request/response bodies"),
           ("before" = Option<String>, Query, description = "keyset cursor: entries strictly older than this timestamp (pass the previous page's next_before)")),
    responses((status = 200, body = dto::AuditResponse)), tag = "reports")]
pub async fn audit(
    State(state): State<Arc<AppState>>,
    Query(q): Query<AuditQuery>,
    Query(page): Query<PageQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::AuditResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    Ok(Json(
        audit_page(&state, &ctx.tenant_id, &AuditFilter::from(q), &page).await?,
    ))
}

/// The interaction-trail read shared by the REST view and the dashboard.
#[allow(clippy::type_complexity)]
pub async fn op_audit(
    state: &AppState,
    tenant: &str,
    q: &AuditFilter,
) -> Result<dto::AuditResponse> {
    audit_page(
        state,
        tenant,
        q,
        &PageQuery {
            limit: q.limit,
            ..Default::default()
        },
    )
    .await
}

pub(crate) fn configured_audit_bytes() -> Result<usize> {
    use crate::settings;
    let bytes: usize = settings::values::REPORT_AUDIT_BYTES
        .read()
        .map_err(KernelError::InvalidInput)?;
    Limit::AuditBytes.check(bytes as u64).map_err(|e| {
        KernelError::InvalidInput(format!("{}: {e}", settings::REPORT_AUDIT_BYTES.name))
    })?;
    Ok(bytes)
}

// Count the same compact encoding as axum::Json without keeping a second
// copy of a large body. The empty response already accounts for the brackets.
fn json_bytes(value: &impl serde::Serialize) -> Result<usize> {
    struct Count(usize);

    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(count.0)
}

#[allow(clippy::type_complexity)]
async fn audit_page(
    state: &AppState,
    tenant: &str,
    q: &AuditFilter,
    query: &PageQuery,
) -> Result<dto::AuditResponse> {
    let from = parse_ts(&q.from, "from")?;
    let to = parse_ts(&q.to, "to")?;
    let before = parse_cursor(&q.before)?;
    let bound = Limit::ReportRows;
    let page = query.bind::<(String, String)>(
        tenant,
        "audit",
        "created_desc_id_desc",
        (
            &q.uid,
            &q.session_id,
            &q.runbook,
            from,
            to,
            before,
            q.bodies,
            q.errors_only,
        ),
        bound,
        Some(bound.default_value()),
    )?;
    let size = page.size.unwrap_or(bound.default_value() as usize);
    // One snapshot keeps a concurrent capture or retention pass from
    // moving the boundary while a body page is being assembled.
    let db = pool(state)?;
    let storage = |e: sqlx::Error| KernelError::Storage(e.to_string());
    let mut snapshot = if q.bodies {
        Some(
            db.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await
                .map_err(storage)?,
        )
    } else {
        None
    };
    let mut after = page.after.clone();
    let mut entries = Vec::new();
    let mut entry_bytes = 0;
    let mut result = dto::AuditResponse {
        entries: Vec::new(),
        next_cursor: None,
        next_before: None,
    };
    'batches: loop {
        // Sixteen rows with both default captures are about one MiB.
        // Fetch one extra to distinguish a continuation from exhaustion.
        let remaining = size - entries.len();
        let batch = if q.bodies {
            remaining.min(16)
        } else {
            remaining
        };
        // The database omits unrequested bodies, including the lookahead.
        let query = sqlx::query_as(
            "SELECT id, uid, session_id, request_id, plane, method, runbook_ref,
                token_jti, status, latency_ms,
                CASE WHEN $12 THEN request END AS request,
                CASE WHEN $12 THEN response END AS response, created_at::text
           FROM audit_interactions
          WHERE tenant_id = $1
            AND ($2::text IS NULL OR uid = $2)
            AND ($3::text IS NULL OR session_id = $3)
            AND ($4::text IS NULL OR runbook_ref = $4)
            AND ($5::timestamptz IS NULL OR created_at >= $5)
            AND ($6::timestamptz IS NULL OR created_at <  $6)
            AND ($8::timestamptz IS NULL OR created_at <  $8)
            AND (NOT $9 OR status >= 400)
            AND ($10::timestamptz IS NULL OR (created_at,id)<($10,$11))
          ORDER BY created_at DESC,id DESC LIMIT $7",
        )
        .bind(tenant)
        .bind(&q.uid)
        .bind(&q.session_id)
        .bind(&q.runbook)
        .bind(from)
        .bind(to)
        .bind((batch + 1) as i64)
        .bind(before)
        .bind(q.errors_only)
        .bind(
            parse_cursor(&after.as_ref().map(|k| k.0.clone()))
                .map_err(|_| crate::report_page::invalid())?,
        )
        .bind(after.as_ref().map(|k| &k.1))
        .bind(q.bodies);
        let rows: Vec<(
            String,
            String,
            Option<String>,
            Option<String>,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<i32>,
            Option<i32>,
            Option<serde_json::Value>,
            Option<serde_json::Value>,
            String,
        )> = match snapshot.as_mut() {
            Some(tx) => query.fetch_all(&mut **tx).await,
            None => query.fetch_all(db).await,
        }
        .map_err(storage)?;
        let count = rows.len();
        let items = rows.into_iter().map(
            |(
                id,
                uid,
                session_id,
                request_id,
                plane,
                method,
                runbook_ref,
                token_jti,
                status,
                latency_ms,
                request,
                response,
                created_at,
            )| dto::AuditEntryDto {
                id,
                uid,
                session_id,
                request_id,
                plane,
                method,
                runbook_ref,
                token_jti,
                status,
                latency_ms,
                request: q.bodies.then_some(request).flatten(),
                response: q.bodies.then_some(response).flatten(),
                created_at,
            },
        );
        if !q.bodies {
            entries.extend(items);
            result.next_cursor =
                page.finish(&mut entries, |row| (row.created_at.clone(), row.id.clone()))?;
            if entries.len() == size {
                result.next_before = entries.last().map(|row| row.created_at.clone());
            }
            break;
        }
        for (i, entry) in items.take(batch).enumerate() {
            let more = i + 1 < count;
            let key = (entry.created_at.clone(), entry.id.clone());
            let envelope = dto::AuditResponse {
                entries: Vec::new(),
                next_cursor: if more {
                    Some(page.encode(key.clone())?)
                } else {
                    None
                },
                next_before: (more || entries.len() + 1 == size).then(|| entry.created_at.clone()),
            };
            entry_bytes += usize::from(!entries.is_empty()) + json_bytes(&entry)?;
            // Always make progress. Never split an oversized first row.
            if !entries.is_empty() && entry_bytes + json_bytes(&envelope)? > state.audit_bytes {
                break 'batches;
            }
            entries.push(entry);
            after = Some(key);
            result = envelope;
        }
        if count <= batch || entries.len() == size {
            break;
        }
    }
    if let Some(tx) = snapshot {
        tx.commit().await.map_err(storage)?;
    }
    result.entries = entries;
    Ok(result)
}

// ---------------------------------------------------------------------------
// cost (model-spend rollup)
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct CostQuery {
    #[serde(default)]
    from: Option<String>,
    #[serde(default)]
    to: Option<String>,
}

pub async fn op_cost(
    state: &AppState,
    tenant: &str,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<Vec<dto::CostRow>> {
    Ok(cost_page(state, tenant, from, to, &PageQuery::default())
        .await?
        .0)
}

#[allow(clippy::type_complexity)]
async fn cost_page(
    state: &AppState,
    tenant: &str,
    from: Option<chrono::DateTime<chrono::Utc>>,
    to: Option<chrono::DateTime<chrono::Utc>>,
    q: &PageQuery,
) -> Result<(Vec<dto::CostRow>, Option<String>)> {
    let mut page = q.bind::<(String, String, String)>(
        tenant,
        "cost",
        "tokens_desc_provider_model",
        (from, to),
        Limit::ReportList,
        None,
    )?;
    let total = page.after.as_ref().map(|k| k.0.clone());
    let snapshot = page
        .population(pool(state)?, total.as_deref())
        .await?
        .to_string();
    let include = visible("", "$9", "$4");
    let mut rows: Vec<(String,String,i64,i64,String,String,String)> = sqlx::query_as(
        &format!("WITH groups AS (SELECT completion->>'provider' AS provider,
                completion->>'model' AS model,
                count(*) AS turns,
                count(*) FILTER (WHERE (completion->'resolved'->>'was_override')::boolean) AS overridden,
                sum(COALESCE((completion->>'input_tokens')::numeric, 0))::text  AS itok,
                sum(COALESCE((completion->>'output_tokens')::numeric, 0))::text AS otok
           FROM session_turns
          WHERE tenant_id = $1 AND completion IS NOT NULL
            AND ($2::timestamptz IS NULL OR created_at >= $2)
            AND ($3::timestamptz IS NULL OR created_at <  $3)
            AND {include}
          GROUP BY 1,2)
        SELECT *, (itok::numeric+otok::numeric)::text FROM groups
        WHERE $5::text IS NULL OR itok::numeric+otok::numeric < $5::numeric
           OR (itok::numeric+otok::numeric = $5::numeric AND (provider,model)>($6,$7))
        ORDER BY itok::numeric+otok::numeric DESC, provider,model LIMIT $8"),
    )
    .bind(tenant)
    .bind(from)
    .bind(to)
    .bind(snapshot)
    .bind(page.after.as_ref().map(|k|&k.0))
    .bind(page.after.as_ref().map(|k|&k.1))
    .bind(page.after.as_ref().map(|k|&k.2))
    .bind(page.fetch())
    .bind(page.at)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let next = page.finish(&mut rows, |r| (r.6.clone(), r.0.clone(), r.1.clone()))?;
    let rows = rows
        .into_iter()
        .map(|(provider, model, turns, overridden, itok, otok, _)| {
            let (input_tokens, input_tokens_exact) = report_total(itok)?;
            let (output_tokens, output_tokens_exact) = report_total(otok)?;
            Ok(dto::CostRow {
                provider,
                model,
                turns,
                overridden_turns: overridden,
                input_tokens,
                input_tokens_exact,
                output_tokens,
                output_tokens_exact,
            })
        })
        .collect::<Result<_>>()?;
    Ok((rows, next))
}

/// GET /v1/reports/cost — completion token spend per resolved provider/model,
/// native vs overridden. Optional money reporting is a separate scope at
/// /v1/reports/money; this route retains its token-only meaning.
#[utoipa::path(get, path = "/v1/reports/cost",
    params(PageQuery,("from" = Option<String>, Query), ("to" = Option<String>, Query)),
    responses((status = 200, body = dto::CostResponse)), tag = "reports")]
pub async fn cost(
    State(state): State<Arc<AppState>>,
    Query(q): Query<CostQuery>,
    Query(page): Query<PageQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::CostResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let from = parse_ts(&q.from, "from")?;
    let to = parse_ts(&q.to, "to")?;
    let (rows, next_cursor) = cost_page(&state, &ctx.tenant_id, from, to, &page).await?;
    Ok(Json(dto::CostResponse {
        next_cursor,
        from: q.from,
        to: q.to,
        rows,
    }))
}

// ---------------------------------------------------------------------------
// budgets (spending caps)
// ---------------------------------------------------------------------------

/// Today's spending-cap ledger joined with the configured ceilings. Usage is
/// read through the store's own window expression — the report and the
/// enforcer must never disagree about which day it is — and a configured cap
/// with no traffic yet still gets a zero row, because "0 of 1,000,000" is
/// the row an operator looks for. The report shows the ceiling that is enforced: a
/// stored configuration with a larger one acts as `MAX_TOKEN_ALLOWANCE`.
pub async fn op_budgets(state: &AppState, tenant: &str) -> Result<Vec<dto::BudgetRow>> {
    let ledger = state.budgets().ledger(tenant).await?;
    let mut limits: std::collections::HashMap<(String, String), u64> =
        std::collections::HashMap::new();
    for entry in state.providers.list(state, tenant).await? {
        if let Some(limit) = entry.doc.spec.budgets.daily_total_tokens {
            limits.insert(
                (entry.doc.metadata.name.clone(), "all".into()),
                limit.min(MAX_TOKEN_ALLOWANCE),
            );
        }
        let caps = &entry.doc.spec.budgets.daily_tokens;
        for tier in munarium_providers::ModelTier::ALL {
            if let Some(limit) = caps.for_tier(tier) {
                limits.insert(
                    (entry.doc.metadata.name.clone(), tier.as_str().to_string()),
                    limit.min(MAX_TOKEN_ALLOWANCE),
                );
            }
        }
    }
    let mut seen: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
    let mut rows: Vec<dto::BudgetRow> = Vec::new();
    for row in ledger {
        let key = (row.config.clone(), row.tier.clone());
        let limit = limits.get(&key).copied();
        seen.insert(key);
        let used = row.held_units.saturating_add(row.settled_units);
        let (held_tokens, held_tokens_exact) = reported_tokens(row.held_units);
        let (settled_tokens, settled_tokens_exact) = reported_tokens(row.settled_units);
        rows.push(dto::BudgetRow {
            config: row.config,
            tier: row.tier,
            day: row.day,
            held_tokens,
            held_tokens_exact,
            settled_tokens,
            settled_tokens_exact,
            reservations: budget_report_integer(row.reservations)?,
            limit: limit.map(budget_report_integer).transpose()?,
            remaining: limit
                .map(|l| budget_report_integer(tokens_left(used, l)))
                .transpose()?,
        });
    }
    let today = chrono::Utc::now().format("%Y-%m-%d").to_string();
    for ((config, tier), limit) in &limits {
        if !seen.contains(&(config.clone(), tier.clone())) {
            rows.push(dto::BudgetRow {
                config: config.clone(),
                tier: tier.clone(),
                day: today.clone(),
                held_tokens: 0,
                held_tokens_exact: None,
                settled_tokens: 0,
                settled_tokens_exact: None,
                reservations: 0,
                limit: Some(budget_report_integer(*limit)?),
                remaining: Some(budget_report_integer(*limit)?),
            });
        }
    }
    rows.sort_by(|a, b| (&a.config, &a.tier).cmp(&(&b.config, &b.tier)));
    Ok(rows)
}

// v1 reports use signed integer fields even though the budget trait uses u64.
// Limits, balances and counts always fit; one that does not is a storage error,
// never a negative number. Token totals go through `reported_tokens`, which adds the
// exact text when the field cannot hold the total.
fn budget_report_integer(value: u64) -> Result<i64> {
    i64::try_from(value)
        .map_err(|_| KernelError::Storage("budget report value exceeds signed-64 range".into()))
}

/// GET /v1/reports/budgets — today's spending-cap ledger per provider config
/// × tier beside each scope's configured daily ceiling. Token facts only,
/// like /v1/reports/cost: monetary reporting is separate at /v1/reports/money.
#[utoipa::path(get, path = "/v1/reports/budgets",
    params(PageQuery),
    responses((status = 200, body = dto::BudgetReportResponse)), tag = "reports")]
pub async fn budgets(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PageQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::BudgetReportResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let page = query.bind(
        &ctx.tenant_id,
        "budgets",
        "config_tier",
        chrono::Utc::now().date_naive(),
        Limit::ReportList,
        None,
    )?;
    let mut rows = op_budgets(&state, &ctx.tenant_id).await?;
    let next_cursor = page.project(&mut rows, |r| (r.config.clone(), r.tier.clone()))?;
    Ok(Json(dto::BudgetReportResponse { rows, next_cursor }))
}

/// Recent runbook runs for the dashboard timeline (SQL stays in this module;
/// dashboard/runbooks.rs renders only).
pub async fn op_recent_runs(
    state: &AppState,
    tenant: &str,
    limit: i64,
) -> Result<Vec<(String, String, String, String)>> {
    sqlx::query_as(
        "SELECT id, runbook_ref, state, created_at::text
           FROM runbook_runs
          WHERE tenant_id = $1
          ORDER BY created_at DESC LIMIT $2",
    )
    .bind(tenant)
    .bind(limit)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))
}

/// One persisted gate finding for the /admin findings page (2026-08-27).
pub struct FindingRow {
    pub version_id: String,
    pub seq: i64,
    pub rule_id: String,
    pub severity: String,
    pub message: String,
    pub scope_path: Option<String>,
    pub recorded_at: String,
}

/// The tenant's gate findings across every lineage — the cross-version view
/// the per-version `GET /v1/versions/{id}/findings` read cannot give.
/// Newest first; `severity` filters to one of info|warn|block. Paginated
/// for the console (ClearView U8): `gate_findings` has no unique key, so
/// the cursor is `(recorded_at, rows already shown at that recorded_at)`
/// over a total order of every displayed column — rows identical in all of
/// them are indistinguishable on the page, so skipping any of them is
/// exact. A page returns the filter's total too.
#[allow(clippy::type_complexity)]
pub async fn op_findings_page(
    state: &AppState,
    tenant: &str,
    severity: Option<&str>,
    rule_prefix: Option<&str>,
    before: Option<&str>,
    limit: i64,
) -> Result<ListPage<FindingRow>> {
    let cursor = parse_keyset(before)?;
    let skip: i64 = match &cursor {
        Some((_, k)) => k.parse::<i64>().ok().filter(|n| *n >= 0).ok_or_else(|| {
            KernelError::InvalidInput(
                "before: pass the cursor from a previous page's \"older\" link".into(),
            )
        })?,
        None => 0,
    };
    // The prefix is a plain string prefix, escaped for LIKE so an underscore
    // in a rule id matches itself. Kept as a literal `||` concatenation so
    // the planner can use the index on rule_id when one exists.
    let prefix = rule_prefix.map(|p| {
        p.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    });
    let pool = pool(state)?;
    let rows: Vec<(
        String,
        i64,
        String,
        String,
        String,
        Option<String>,
        String,
        String,
    )> = sqlx::query_as(&format!(
        "SELECT version_id, seq, rule_id, severity, message, scope_path, recorded_at::text,
                to_char(recorded_at AT TIME ZONE 'UTC', {CURSOR_TS_SQL})
           FROM gate_findings
          WHERE tenant_id = $1 AND ($2::text IS NULL OR severity = $2)
            AND ($4::text IS NULL OR rule_id LIKE $4 || '%')
            AND ($5::timestamptz IS NULL OR recorded_at <= $5)
          ORDER BY recorded_at DESC, seq DESC, version_id DESC, rule_id DESC,
                   severity DESC, scope_path DESC NULLS LAST, message DESC
          LIMIT $3 OFFSET $6"
    ))
    .bind(tenant)
    .bind(severity)
    .bind(limit + 1)
    .bind(&prefix)
    .bind(cursor.as_ref().map(|c| c.0))
    .bind(skip)
    .fetch_all(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let (total,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM gate_findings
          WHERE tenant_id = $1 AND ($2::text IS NULL OR severity = $2)
            AND ($3::text IS NULL OR rule_id LIKE $3 || '%')",
    )
    .bind(tenant)
    .bind(severity)
    .bind(&prefix)
    .fetch_one(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    // The tiebreaker for each row is how many rows at its timestamp have
    // been shown up to and including it (on this page and, when the page
    // started inside the same timestamp, the pages before it).
    let mut out = Vec::with_capacity(rows.len());
    let mut run_ts: Option<String> = None;
    let mut run_len: i64 = 0;
    for (version_id, seq, rule_id, severity, message, scope_path, recorded_at, ts) in rows {
        if run_ts.as_deref() == Some(ts.as_str()) {
            run_len += 1;
        } else {
            let continues_cursor = cursor.as_ref().is_some_and(|(c, _)| {
                chrono::DateTime::parse_from_rfc3339(&ts)
                    .map(|t| t.with_timezone(&chrono::Utc) == *c)
                    .unwrap_or(false)
            });
            run_len = if continues_cursor && run_ts.is_none() {
                skip + 1
            } else {
                1
            };
            run_ts = Some(ts.clone());
        }
        out.push((
            FindingRow {
                version_id,
                seq,
                rule_id,
                severity,
                message,
                scope_path,
                recorded_at,
            },
            ts,
            run_len.to_string(),
        ));
    }
    Ok(keyset_page(out, limit, total))
}

/// The control-plane inventory on the /admin overview (2026-08-27): one
/// round trip of scalar subqueries over the tenant's tables. Shapes are
/// counted from the in-process registry by the caller (they live there on
/// both stores).
#[derive(Debug, Default, Clone, Copy)]
pub struct ControlPlaneCounts {
    pub runbooks_active: i64,
    pub runbooks_total: i64,
    pub collections_active: i64,
    /// Every collection, whatever its status (the overview's empty test).
    pub collections_total: i64,
    pub sessions_open: i64,
    pub tokens_active: i64,
    pub runs_awaiting_approval: i64,
    pub runs_running: i64,
    pub findings_block_24h: i64,
}

pub async fn op_control_plane_counts(state: &AppState, tenant: &str) -> Result<ControlPlaneCounts> {
    let row: (i64, i64, i64, i64, i64, i64, i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM runbooks WHERE tenant_id = $1 AND status = 'active'),
                (SELECT count(*) FROM runbooks WHERE tenant_id = $1),
                (SELECT count(*) FROM collections WHERE tenant_id = $1 AND status = 'active'),
                (SELECT count(*) FROM sessions WHERE tenant_id = $1 AND state = 'open'),
                (SELECT count(*) FROM access_tokens
                  WHERE tenant_id = $1 AND revoked_at IS NULL AND expires_at > now()),
                (SELECT count(*) FROM runbook_runs WHERE tenant_id = $1 AND state = 'awaiting_approval'),
                (SELECT count(*) FROM runbook_runs WHERE tenant_id = $1 AND state = 'running'),
                (SELECT count(*) FROM gate_findings
                  WHERE tenant_id = $1 AND severity = 'block'
                    AND recorded_at >= now() - interval '24 hours'),
                (SELECT count(*) FROM collections WHERE tenant_id = $1)",
    )
    .bind(tenant)
    .fetch_one(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(ControlPlaneCounts {
        runbooks_active: row.0,
        runbooks_total: row.1,
        collections_active: row.2,
        sessions_open: row.3,
        tokens_active: row.4,
        runs_awaiting_approval: row.5,
        runs_running: row.6,
        findings_block_24h: row.7,
        collections_total: row.8,
    })
}

/// The table-backed conditions on the overview's attention strip (ClearView
/// U3), each an observed count for this tenant:
/// - build jobs that ended `failed` in the last 24 hours, which includes an
///   expired final claim failed by the builder (R4);
/// - build attempts still marked `running` whose lease has expired, so no
///   builder is renewing them;
/// - guarded commands whose receipt is still `unresolved`: in progress, or
///   an outcome that was lost and must be inspected before a new key.
#[derive(Debug, Default, Clone, Copy)]
pub struct AttentionCounts {
    pub build_jobs_failed_24h: i64,
    pub build_attempts_lapsed: i64,
    pub commands_unresolved: i64,
}

pub async fn op_attention_counts(state: &AppState, tenant: &str) -> Result<AttentionCounts> {
    let row: (i64, i64, i64) = sqlx::query_as(
        "SELECT (SELECT count(*) FROM index_build_jobs
                  WHERE tenant_id = $1 AND state = 'failed'
                    AND updated_at >= now() - interval '24 hours'),
                (SELECT count(*) FROM index_build_attempts
                  WHERE tenant_id = $1 AND state = 'running' AND lease_expires_at <= now()),
                (SELECT count(*) FROM command_receipts
                  WHERE tenant_id = $1 AND state = 'unresolved')",
    )
    .bind(tenant)
    .fetch_one(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(AttentionCounts {
        build_jobs_failed_24h: row.0,
        build_attempts_lapsed: row.1,
        commands_unresolved: row.2,
    })
}

/// The operational facts of one collection that the console shows
/// separately (ClearView U6), read in one round trip. Each is its own
/// column, because none implies another: an active collection may have no
/// active index version, an active version may be served by PostgreSQL or
/// the datastore, and a build may run for either.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CollectionOps {
    pub collection_id: String,
    /// The active index version row, if one exists.
    pub active_version: Option<String>,
    /// The rollout selector's engine; `None` when the scope has no row, which
    /// means PostgreSQL serves it.
    pub serving_engine: Option<String>,
    /// The artifact in the active version's `serving` binding, if bound.
    pub serving_artifact: Option<String>,
    /// Build jobs for this collection or one of its versions, by state.
    pub builds_running: i64,
    pub builds_pending: i64,
    /// When a source was last bound to the collection, as
    /// `YYYY-MM-DD HH:MM:SS UTC`; `None` when nothing is bound.
    pub last_bound_at: Option<String>,
    /// The inference binding's state (`bound`, `enrolled`, `rolled_back`);
    /// `None` when the collection has no binding.
    pub inference_state: Option<String>,
}

/// [`CollectionOps`] for every collection of the tenant, or for one.
pub async fn op_collection_ops(
    state: &AppState,
    tenant: &str,
    only: Option<&str>,
) -> Result<Vec<CollectionOps>> {
    #[allow(clippy::type_complexity)]
    let rows: Vec<(
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        i64,
        i64,
        Option<String>,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT c.id, av.id, r.serving, b.artifact_id,
                    (SELECT count(*) FROM index_build_jobs j
                      WHERE j.tenant_id = $1 AND j.state = 'running'
                        AND ((j.scope_kind = 'collection' AND j.scope_id = c.id)
                             OR j.index_version_id IN (SELECT v.id FROM index_versions v
                                                        WHERE v.tenant_id = $1
                                                          AND v.collection_id = c.id))),
                    (SELECT count(*) FROM index_build_jobs j
                      WHERE j.tenant_id = $1 AND j.state = 'pending'
                        AND ((j.scope_kind = 'collection' AND j.scope_id = c.id)
                             OR j.index_version_id IN (SELECT v.id FROM index_versions v
                                                        WHERE v.tenant_id = $1
                                                          AND v.collection_id = c.id))),
                    (SELECT to_char(max(s.bound_at) AT TIME ZONE 'UTC',
                                    'YYYY-MM-DD HH24:MI:SS \"UTC\"')
                       FROM collection_sources s
                      WHERE s.tenant_id = $1 AND s.collection_id = c.id),
                    ib.state
               FROM collections c
               LEFT JOIN LATERAL (SELECT v.id FROM index_versions v
                                   WHERE v.tenant_id = $1 AND v.collection_id = c.id
                                     AND v.active
                                   ORDER BY v.built_at DESC LIMIT 1) av ON true
               LEFT JOIN retrieval_rollout r
                      ON r.tenant_id = $1 AND r.scope_kind = 'collection' AND r.scope_id = c.id
               LEFT JOIN index_artifact_bindings b
                      ON b.tenant_id = $1 AND b.index_version_id = av.id AND b.slot = 'serving'
               LEFT JOIN collection_inference_bindings ib
                      ON ib.tenant_id = $1 AND ib.collection_id = c.id
              WHERE c.tenant_id = $1 AND ($2::text IS NULL OR c.id = $2)",
    )
    .bind(tenant)
    .bind(only)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(rows
        .into_iter()
        .map(
            |(
                collection_id,
                active_version,
                serving_engine,
                serving_artifact,
                run,
                pend,
                last_bound_at,
                inference_state,
            )| CollectionOps {
                collection_id,
                active_version,
                serving_engine,
                serving_artifact,
                builds_running: run,
                builds_pending: pend,
                last_bound_at,
                inference_state,
            },
        )
        .collect())
}

// ---------------------------------------------------------------------------
// dashboard views (2026-08-17): timeseries / endpoints / runbooks / sessions.
// Ad-hoc aggregates over the audit tables at request time — no rollup
// tables. Fine at demo scale; the rollup threshold to watch is ~5M
// interaction rows or a dashboard p95 over ~500ms, at which point a
// usage-rollup migration (bucketed pre-aggregation) earns its keep.
// ---------------------------------------------------------------------------

/// window=1h|24h|7d|30d → (seconds, bucket_seconds). The bucket widths keep
/// every window at 60–120 points — enough for a chart, bounded for a query.
pub(crate) fn parse_window(window: &str) -> Result<(i64, i64)> {
    match window {
        "1h" => Ok((3_600, 60)),
        "24h" => Ok((86_400, 900)),
        "7d" => Ok((604_800, 7_200)),
        "30d" => Ok((2_592_000, 21_600)),
        other => Err(KernelError::InvalidInput(format!(
            "window must be 1h|24h|7d|30d, got '{other}'"
        ))),
    }
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct TimeseriesQuery {
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    plane: Option<String>,
}

#[allow(clippy::type_complexity)]
pub async fn op_timeseries(
    state: &AppState,
    tenant: &str,
    window: &str,
    plane: Option<&str>,
) -> Result<dto::TimeseriesResponse> {
    let (window_secs, bucket_secs) = parse_window(window)?;
    if let Some(p) = plane {
        if p != "rest" && p != "grpc" && p != "mcp" {
            return Err(KernelError::InvalidInput(format!(
                "plane must be rest|grpc|mcp, got '{p}'"
            )));
        }
    }
    let rows: Vec<(String, i64, i64, i64, Option<f64>, Option<f64>)> = sqlx::query_as(
        "SELECT to_char(date_bin(make_interval(secs => $2), created_at, 'epoch'),
                        'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS bucket,
                count(*) AS requests,
                count(*) FILTER (WHERE status >= 400 AND status < 500) AS e4,
                count(*) FILTER (WHERE status >= 500) AS e5,
                percentile_cont(0.5)  WITHIN GROUP (ORDER BY latency_ms)::float8 AS p50,
                percentile_cont(0.95) WITHIN GROUP (ORDER BY latency_ms)::float8 AS p95
           FROM interactions
          WHERE tenant_id = $1
            AND created_at >= now() - make_interval(secs => $3)
            AND ($4::text IS NULL OR plane = $4)
          GROUP BY 1 ORDER BY 1",
    )
    .bind(tenant)
    .bind(bucket_secs as f64)
    .bind(window_secs as f64)
    .bind(plane)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(dto::TimeseriesResponse {
        window: window.to_string(),
        bucket_seconds: bucket_secs,
        plane: plane.map(String::from),
        buckets: rows
            .into_iter()
            .map(
                |(bucket, requests, e4, e5, p50, p95)| dto::TimeseriesBucket {
                    bucket,
                    requests,
                    errors_4xx: e4,
                    errors_5xx: e5,
                    p50_latency_ms: p50,
                    p95_latency_ms: p95,
                },
            )
            .collect(),
    })
}

/// GET /v1/reports/timeseries — bucketed traffic/error/latency series.
#[utoipa::path(get, path = "/v1/reports/timeseries",
    params(("window" = Option<String>, Query, description = "1h | 24h | 7d | 30d (default 24h)"),
           ("plane" = Option<String>, Query, description = "rest | grpc | mcp (default all)")),
    responses((status = 200, body = dto::TimeseriesResponse)), tag = "reports")]
pub async fn timeseries(
    State(state): State<Arc<AppState>>,
    Query(q): Query<TimeseriesQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::TimeseriesResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let window = q.window.as_deref().unwrap_or("24h");
    Ok(Json(
        op_timeseries(&state, &ctx.tenant_id, window, q.plane.as_deref()).await?,
    ))
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct EndpointsQuery {
    #[serde(default)]
    window: Option<String>,
}

pub async fn op_endpoints(
    state: &AppState,
    tenant: &str,
    window: &str,
    limit: i64,
) -> Result<dto::EndpointsResponse> {
    endpoints_page(
        state,
        tenant,
        window,
        &PageQuery {
            limit: Some(limit),
            ..Default::default()
        },
    )
    .await
}

#[allow(clippy::type_complexity)]
async fn endpoints_page(
    state: &AppState,
    tenant: &str,
    window: &str,
    q: &PageQuery,
) -> Result<dto::EndpointsResponse> {
    let (window_secs, _) = parse_window(window)?;
    let bound = Limit::EndpointRows;
    let mut page = q.bind::<(i64, String)>(
        tenant,
        "endpoints",
        "requests_desc_route",
        window,
        bound,
        Some(bound.default_value()),
    )?;
    let snapshot = page.population(pool(state)?, None).await?.to_string();
    // Group by the REST route template (`GET /v1/sessions/{id}`), so calls
    // to different ids are one row. Rows without one keep their literal
    // `method`: those written before migration 0095, gRPC and MCP calls
    // (already bounded by RPC path and tool) and REST requests that matched
    // no route. The stored `method` is never rewritten.
    let include = visible("", "$4", "$5");
    let mut rows: Vec<(String, i64, f64, Option<f64>, Option<f64>)> = sqlx::query_as(&format!(
        "SELECT coalesce(route_template, method) AS route, count(*) AS requests,
                (count(*) FILTER (WHERE status >= 400))::float8 / count(*)::float8 AS error_rate,
                avg(latency_ms)::float8 AS avg_ms,
                percentile_cont(0.95) WITHIN GROUP (ORDER BY latency_ms)::float8 AS p95
           FROM interactions
          WHERE tenant_id = $1
            AND created_at >= $4::timestamptz - make_interval(secs => $2)
            AND {include}
          GROUP BY route
          HAVING $6::bigint IS NULL OR count(*) < $6
            OR (count(*)=$6 AND coalesce(route_template,method)>$7)
          ORDER BY requests DESC, route LIMIT $3"
    ))
    .bind(tenant)
    .bind(window_secs as f64)
    .bind(page.fetch())
    .bind(page.at)
    .bind(snapshot)
    .bind(page.after.as_ref().map(|k| k.0))
    .bind(page.after.as_ref().map(|k| &k.1))
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let next_cursor = page.finish(&mut rows, |r| (r.1, r.0.clone()))?;
    Ok(dto::EndpointsResponse {
        next_cursor,
        window: window.to_string(),
        rows: rows
            .into_iter()
            .map(
                |(method, requests, error_rate, avg, p95)| dto::EndpointRow {
                    method,
                    requests,
                    error_rate,
                    avg_latency_ms: avg,
                    p95_latency_ms: p95,
                },
            )
            .collect(),
    })
}

/// GET /v1/reports/endpoints — top endpoints by volume, with error rate and
/// latency (the slow-endpoint view is the same rows sorted client-side).
#[utoipa::path(get, path = "/v1/reports/endpoints",
    params(PageQuery,("window" = Option<String>, Query, description = "1h | 24h | 7d | 30d (default 24h)")),
    responses((status = 200, body = dto::EndpointsResponse)), tag = "reports")]
pub async fn endpoints(
    State(state): State<Arc<AppState>>,
    Query(q): Query<EndpointsQuery>,
    Query(page): Query<PageQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::EndpointsResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let window = q.window.as_deref().unwrap_or("24h");
    Ok(Json(
        endpoints_page(&state, &ctx.tenant_id, window, &page).await?,
    ))
}

#[derive(Debug, Default, serde::Deserialize)]
pub struct WindowQuery {
    #[serde(default)]
    window: Option<String>,
}

pub async fn op_runbook_report(
    state: &AppState,
    tenant: &str,
    window: &str,
) -> Result<dto::RunbookReportResponse> {
    let (window_secs, _) = parse_window(window)?;
    let runs: Vec<(String, i64, Option<f64>)> = sqlx::query_as(
        "SELECT r.state, count(*) AS runs,
                avg(extract(epoch FROM (s.last_update - r.created_at)) * 1000)::float8 AS wall_ms
           FROM runbook_runs r
           LEFT JOIN (SELECT tenant_id, run_id, max(updated_at) AS last_update
                        FROM runbook_steps GROUP BY 1, 2) s
             ON s.tenant_id = r.tenant_id AND s.run_id = r.id
          WHERE r.tenant_id = $1
            AND r.created_at >= now() - make_interval(secs => $2)
          GROUP BY r.state ORDER BY r.state",
    )
    .bind(tenant)
    .bind(window_secs as f64)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let steps: Vec<(String, i64)> = sqlx::query_as(
        "SELECT st.state, count(*) AS steps
           FROM runbook_steps st
           JOIN runbook_runs r ON r.tenant_id = st.tenant_id AND r.id = st.run_id
          WHERE st.tenant_id = $1
            AND r.created_at >= now() - make_interval(secs => $2)
          GROUP BY st.state ORDER BY st.state",
    )
    .bind(tenant)
    .bind(window_secs as f64)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(dto::RunbookReportResponse {
        window: window.to_string(),
        runs: runs
            .into_iter()
            .map(|(state, runs, wall)| dto::RunbookRunsRow {
                state,
                runs,
                avg_wall_ms: wall,
            })
            .collect(),
        steps: steps
            .into_iter()
            .map(|(state, steps)| dto::RunbookStepsRow { state, steps })
            .collect(),
    })
}

/// GET /v1/reports/runbooks — run/step state breakdown with wall time.
#[utoipa::path(get, path = "/v1/reports/runbooks",
    params(("window" = Option<String>, Query, description = "1h | 24h | 7d | 30d (default 7d)")),
    responses((status = 200, body = dto::RunbookReportResponse)), tag = "reports")]
pub async fn runbook_report(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WindowQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::RunbookReportResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let window = q.window.as_deref().unwrap_or("7d");
    Ok(Json(
        op_runbook_report(&state, &ctx.tenant_id, window).await?,
    ))
}

pub async fn op_sessions_report(
    state: &AppState,
    tenant: &str,
    window: &str,
) -> Result<dto::SessionsReportResponse> {
    let (window_secs, bucket_secs) = parse_window(window)?;
    let rows: Vec<(String, i64, i64, i64)> = sqlx::query_as(
        "SELECT COALESCE(s.bucket, t.bucket) AS bucket,
                COALESCE(s.opened, 0) AS opened,
                COALESCE(t.turns, 0) AS turns,
                COALESCE(t.uids, 0) AS uids
           FROM (SELECT to_char(date_bin(make_interval(secs => $2), created_at, 'epoch'),
                                'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS bucket,
                        count(*) AS opened
                   FROM sessions
                  WHERE tenant_id = $1
                    AND created_at >= now() - make_interval(secs => $3)
                  GROUP BY 1) s
           FULL OUTER JOIN
                (SELECT to_char(date_bin(make_interval(secs => $2), created_at, 'epoch'),
                                'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"') AS bucket,
                        count(*) AS turns, count(DISTINCT uid) AS uids
                   FROM session_turns
                  WHERE tenant_id = $1
                    AND created_at >= now() - make_interval(secs => $3)
                  GROUP BY 1) t USING (bucket)
          ORDER BY bucket",
    )
    .bind(tenant)
    .bind(bucket_secs as f64)
    .bind(window_secs as f64)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(dto::SessionsReportResponse {
        window: window.to_string(),
        bucket_seconds: bucket_secs,
        buckets: rows
            .into_iter()
            .map(|(bucket, opened, turns, uids)| dto::SessionsBucket {
                bucket,
                sessions_opened: opened,
                turns,
                active_uids: uids,
            })
            .collect(),
    })
}

/// GET /v1/reports/sessions — bucketed session/turn activity.
#[utoipa::path(get, path = "/v1/reports/sessions",
    params(("window" = Option<String>, Query, description = "1h | 24h | 7d | 30d (default 24h)")),
    responses((status = 200, body = dto::SessionsReportResponse)), tag = "reports")]
pub async fn sessions_report(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WindowQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::SessionsReportResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let window = q.window.as_deref().unwrap_or("24h");
    Ok(Json(
        op_sessions_report(&state, &ctx.tenant_id, window).await?,
    ))
}

// ---------------------------------------------------------------------------
// token audit + revoke
// ---------------------------------------------------------------------------

#[derive(Debug, Default, serde::Deserialize)]
pub struct TokensQuery {
    #[serde(default)]
    uid: Option<String>,
    #[serde(default)]
    active: Option<bool>,
}

/// GET /v1/access-tokens — the issuance audit (never token material).
#[utoipa::path(get, path = "/v1/access-tokens",
    params(("uid" = Option<String>, Query),
           ("active" = Option<bool>, Query, description = "true = unexpired + unrevoked only")),
    responses((status = 200, body = dto::TokensResponse)), tag = "access-tokens")]
#[allow(clippy::type_complexity)]
pub async fn list_tokens(
    State(state): State<Arc<AppState>>,
    Query(q): Query<TokensQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::TokensResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let uid = q.uid.as_deref();
    let tokens = op_list_tokens(&state, &ctx.tenant_id, uid, q.active.unwrap_or(false)).await?;
    Ok(Json(tokens))
}

/// The issuance-audit read, shared by both planes (never token material).
#[allow(clippy::type_complexity)]
pub async fn op_list_tokens(
    state: &AppState,
    tenant: &str,
    uid: Option<&str>,
    active: bool,
) -> std::result::Result<dto::TokensResponse, KernelError> {
    const MOST: usize = 500;
    let mut rows: Vec<(
        String,
        String,
        i32,
        Vec<String>,
        Vec<String>,
        Option<Vec<String>>,
        Option<Vec<String>>,
        String,
        String,
        String,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT jti, uid, access_level, compartments, scopes, runbook_refs, mcp_sets,
                issued_by, issued_at::text, expires_at::text, revoked_at::text
           FROM access_tokens
          WHERE tenant_id = $1
            AND ($2::text IS NULL OR uid = $2)
            AND (NOT $3 OR (revoked_at IS NULL AND expires_at > now()))
          ORDER BY issued_at DESC LIMIT $4",
    )
    .bind(tenant)
    .bind(uid)
    .bind(active)
    .bind(MOST as i64 + 1)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let truncated = crate::report_page::cut(&mut rows, MOST);
    let tokens = rows
        .into_iter()
        .map(
            |(
                jti,
                uid,
                lvl,
                cmp,
                scopes,
                rb,
                mcp_sets,
                issued_by,
                issued_at,
                expires_at,
                revoked_at,
            )| {
                dto::TokenInfoDto {
                    jti,
                    uid,
                    access_level: lvl,
                    compartments: cmp,
                    scopes,
                    runbook_refs: rb,
                    mcp_sets,
                    issued_by,
                    issued_at,
                    expires_at,
                    revoked_at,
                }
            },
        )
        .collect();
    Ok(dto::TokensResponse { tokens, truncated })
}

/// POST /v1/access-tokens/{jti}/revoke records revocation. The response
/// reports enforcement for this token. Only HS256 checks can be disabled.
#[utoipa::path(post, path = "/v1/access-tokens/{jti}/revoke",
    params(("jti" = String, Path)),
    responses((status = 200, body = dto::RevokeTokenResponse),
              (status = 404, description = "unknown jti")), tag = "access-tokens")]
pub async fn revoke_token(
    State(state): State<Arc<AppState>>,
    Path(jti): Path<String>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::RevokeTokenResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    crate::dashboard::approvals::guard(&state, "token.revoke")?;
    ctx.require_mgmt()?;
    Ok(Json(op_revoke_token(&state, &ctx.tenant_id, jti).await?))
}

/// The deny-list write, shared by both planes.
pub async fn op_revoke_token(
    state: &AppState,
    tenant: &str,
    jti: String,
) -> std::result::Result<dto::RevokeTokenResponse, KernelError> {
    let updated = sqlx::query(
        "UPDATE access_tokens SET revoked_at = COALESCE(revoked_at, now())
          WHERE tenant_id = $1 AND jti = $2",
    )
    .bind(tenant)
    .bind(&jti)
    .execute(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    if updated.rows_affected() == 0 {
        return Err(KernelError::NotFound {
            kind: "token",
            id: jti,
        });
    }
    Ok(dto::RevokeTokenResponse {
        jti: jti.clone(),
        revoked: true,
        revocation_check_enabled: state.config.token_revocation_check
            || crate::applications::is_application_token(&jti)
            || jti.starts_with("ed-"),
    })
}

/// One issued token's audit row, for the console's revocation review
/// (ClearView U4). Tenant-scoped; an unknown jti is NotFound.
#[allow(clippy::type_complexity)]
pub async fn op_get_token(
    state: &AppState,
    tenant: &str,
    jti: &str,
) -> std::result::Result<dto::TokenInfoDto, KernelError> {
    let row: Option<(
        String,
        String,
        i32,
        Vec<String>,
        Vec<String>,
        Option<Vec<String>>,
        Option<Vec<String>>,
        String,
        String,
        String,
        Option<String>,
    )> = sqlx::query_as(
        "SELECT jti, uid, access_level, compartments, scopes, runbook_refs, mcp_sets,
                issued_by, issued_at::text, expires_at::text, revoked_at::text
           FROM access_tokens
          WHERE tenant_id = $1 AND jti = $2",
    )
    .bind(tenant)
    .bind(jti)
    .fetch_optional(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let (jti, uid, lvl, cmp, scopes, rb, mcp_sets, issued_by, issued_at, expires_at, revoked_at) =
        row.ok_or_else(|| KernelError::NotFound {
            kind: "token",
            id: jti.to_string(),
        })?;
    Ok(dto::TokenInfoDto {
        jti,
        uid,
        access_level: lvl,
        compartments: cmp,
        scopes,
        runbook_refs: rb,
        mcp_sets,
        issued_by,
        issued_at,
        expires_at,
        revoked_at,
    })
}

/// The console's confirmed revocation (ClearView U4): revokes only a token
/// that is not revoked yet, and says whether THIS call revoked it. Two
/// confirmations racing each other therefore act once; the loser reads
/// `false` and reports that nothing changed. The `/v1` route keeps its own
/// idempotent `op_revoke_token`.
pub async fn op_revoke_token_if_unrevoked(
    state: &AppState,
    tenant: &str,
    jti: &str,
) -> std::result::Result<bool, KernelError> {
    let mut db = pool(state)?
        .acquire()
        .await
        .map_err(|e| KernelError::Storage(e.to_string()))?;
    revoke_in(&mut db, tenant, jti).await
}

pub(crate) async fn revoke_in(
    db: &mut sqlx::PgConnection,
    tenant: &str,
    jti: &str,
) -> std::result::Result<bool, KernelError> {
    let updated = sqlx::query(
        "UPDATE access_tokens SET revoked_at = now()
          WHERE tenant_id = $1 AND jti = $2 AND revoked_at IS NULL",
    )
    .bind(tenant)
    .bind(jti)
    .execute(db)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    Ok(updated.rows_affected() == 1)
}

// ---------------------------------------------------------------------------
// bounded console lists (ClearView U8)
// ---------------------------------------------------------------------------

/// One page of a console list: the rows, how many rows match the filter in
/// total (the cursor aside), and the cursor for the next, older page when
/// one exists.
pub struct ListPage<T> {
    pub rows: Vec<T>,
    pub total: i64,
    pub next_before: Option<String>,
}

/// The page size of a console list, and a message when it is not the one that
/// was asked for. A blank or unparsable value is "not given", like the other
/// console form fields.
pub fn console_page_limit(limit: Limit, raw: Option<&str>) -> (i64, Option<String>) {
    let Some(asked) = raw.and_then(|s| s.trim().parse::<i64>().ok()) else {
        return (limit.default_value() as i64, None);
    };
    let used = crate::limit_notice::adjust(limit, asked.into()) as i64;
    let message = (used != asked).then(|| {
        format!(
            "This page shows {used} rows. The limit {} permits {} to {}, and {asked} were requested.",
            limit.definition().name,
            limit.definition().minimum,
            limit.max()
        )
    });
    (used, message)
}

/// The sort timestamp of a console list row, rendered for its cursor: RFC
/// 3339 in UTC at the column's full (microsecond) precision, so the cursor
/// round-trips exactly.
pub const CURSOR_TS_SQL: &str = r#"'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'"#;

/// A console keyset cursor: `<RFC 3339 timestamp>~<tiebreaker>`. The
/// tiebreaker is the row key (tokens, sessions) or, for findings, which
/// have no unique key, how many rows at that exact timestamp were already
/// shown.
pub fn encode_keyset(ts: &str, key: &str) -> String {
    format!("{ts}~{key}")
}

/// Parse a console keyset cursor; anything malformed is caller error (422),
/// never a storage 500.
pub fn parse_keyset(raw: Option<&str>) -> Result<Option<(chrono::DateTime<chrono::Utc>, String)>> {
    let Some(raw) = raw.map(str::trim).filter(|r| !r.is_empty()) else {
        return Ok(None);
    };
    let bad = || {
        KernelError::InvalidInput(
            "before: pass the cursor from a previous page's \"older\" link".into(),
        )
    };
    let (ts, key) = raw.split_once('~').ok_or_else(bad)?;
    if key.is_empty() {
        return Err(bad());
    }
    let ts = chrono::DateTime::parse_from_rfc3339(ts)
        .map_err(|_| bad())?
        .with_timezone(&chrono::Utc);
    Ok(Some((ts, key.to_string())))
}

/// Trim a `limit + 1` fetch to `limit` rows and derive the next cursor from
/// the last row kept, only when a further row exists.
pub fn keyset_page<T>(mut rows: Vec<(T, String, String)>, limit: i64, total: i64) -> ListPage<T> {
    let more = rows.len() as i64 > limit;
    rows.truncate(limit.max(0) as usize);
    let next_before = if more {
        rows.last().map(|(_, ts, key)| encode_keyset(ts, key))
    } else {
        None
    };
    ListPage {
        rows: rows.into_iter().map(|(row, _, _)| row).collect(),
        total,
        next_before,
    }
}

/// The issuance audit for the console's tokens list: newest first, keyset
/// paginated on `(issued_at, jti)`, with the filter's total. The `/v1` list
/// keeps `op_list_tokens` and its v1.4 shape.
#[allow(clippy::type_complexity)]
pub async fn op_tokens_page(
    state: &AppState,
    tenant: &str,
    uid: Option<&str>,
    active: bool,
    before: Option<&str>,
    limit: i64,
) -> Result<ListPage<dto::TokenInfoDto>> {
    let cursor = parse_keyset(before)?;
    let pool = pool(state)?;
    let rows: Vec<(
        String,
        String,
        i32,
        Vec<String>,
        Vec<String>,
        Option<Vec<String>>,
        Option<Vec<String>>,
        String,
        String,
        String,
        Option<String>,
        String,
    )> = sqlx::query_as(&format!(
        "SELECT jti, uid, access_level, compartments, scopes, runbook_refs, mcp_sets,
                issued_by, issued_at::text, expires_at::text, revoked_at::text,
                to_char(issued_at AT TIME ZONE 'UTC', {CURSOR_TS_SQL})
           FROM access_tokens
          WHERE tenant_id = $1
            AND ($2::text IS NULL OR uid = $2)
            AND (NOT $3 OR (revoked_at IS NULL AND expires_at > now()))
            AND ($4::timestamptz IS NULL OR (issued_at, jti) < ($4, $5::text))
          ORDER BY issued_at DESC, jti DESC LIMIT $6"
    ))
    .bind(tenant)
    .bind(uid)
    .bind(active)
    .bind(cursor.as_ref().map(|c| c.0))
    .bind(cursor.as_ref().map(|c| c.1.clone()))
    .bind(limit + 1)
    .fetch_all(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let (total,): (i64,) = sqlx::query_as(
        "SELECT count(*) FROM access_tokens
          WHERE tenant_id = $1
            AND ($2::text IS NULL OR uid = $2)
            AND (NOT $3 OR (revoked_at IS NULL AND expires_at > now()))",
    )
    .bind(tenant)
    .bind(uid)
    .bind(active)
    .fetch_one(pool)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    let rows = rows
        .into_iter()
        .map(
            |(
                jti,
                uid,
                lvl,
                cmp,
                scopes,
                rb,
                mcp_sets,
                issued_by,
                issued_at,
                expires_at,
                revoked_at,
                ts,
            )| {
                let key = jti.clone();
                (
                    dto::TokenInfoDto {
                        jti,
                        uid,
                        access_level: lvl,
                        compartments: cmp,
                        scopes,
                        runbook_refs: rb,
                        mcp_sets,
                        issued_by,
                        issued_at,
                        expires_at,
                        revoked_at,
                    },
                    ts,
                    key,
                )
            },
        )
        .collect();
    Ok(keyset_page(rows, limit, total))
}

// ---------------------------------------------------------------------------
// The evidence hierarchy and the Matrix plane
// ---------------------------------------------------------------------------

/// How the evidence hierarchy behaved over the window.
///
/// Reads `session_turns.hierarchy`, which the turn loop persists per turn. The
/// operational question is "which layer is quietly refusing?" — a layer that
/// refuses on most turns is misconfigured or pointed at something down, and
/// either way the answers being served are thinner than the runbook claims
/// while every one of those turns still returns 200.
pub async fn op_evidence_report(
    state: &AppState,
    tenant: &str,
    window: &str,
) -> Result<dto::EvidenceReportResponse> {
    Ok(evidence_window(state, tenant, window, None).await?.0)
}

pub(crate) async fn evidence_window(
    state: &AppState,
    tenant: &str,
    window: &str,
    to: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<(dto::EvidenceReportResponse, chrono::DateTime<chrono::Utc>)> {
    evidence_page(state, tenant, window, &PageQuery::default(), to).await
}

async fn evidence_page(
    state: &AppState,
    tenant: &str,
    window: &str,
    query: &PageQuery,
    to: Option<chrono::DateTime<chrono::Utc>>,
) -> Result<(dto::EvidenceReportResponse, chrono::DateTime<chrono::Utc>)> {
    let mut page = query.bind(
        tenant,
        "evidence",
        "profile_layer",
        window,
        Limit::ReportList,
        None,
    )?;
    let (window_secs, _) = parse_window(window)?;
    let end = page.after.is_some().then_some(page.at).or(to);
    let rows =
        munarium_store_pg::report_windows::evidence_rows(pool(state)?, tenant, window_secs, end)
            .await
            .map_err(|e| KernelError::Storage(e.to_string()))?;
    if let Some((at, _)) = rows.first() {
        page.at = end.unwrap_or(*at);
    }

    let mut hierarchy_turns = 0i64;
    let mut legacy_turns = 0i64;
    let mut completeness_available = 0i64;
    // (profile, layer) -> (turns, refusals, complete, codes, durations)
    type Acc = (i64, i64, i64, Vec<String>, Vec<i64>);
    let mut by_layer: std::collections::BTreeMap<(String, String), Acc> = Default::default();

    for (_, raw) in rows {
        let Some(value) = raw else {
            legacy_turns += 1;
            continue;
        };
        let Ok(d) = serde_json::from_value::<dto::EvidenceHierarchyDecisionDto>(value) else {
            // A row we cannot parse is counted as a hierarchy turn but
            // contributes no layer stats. Silently dropping it would make the
            // totals disagree with the table.
            hierarchy_turns += 1;
            continue;
        };
        hierarchy_turns += 1;
        if d.completeness_available {
            completeness_available += 1;
        }
        for l in d.layers {
            let e = by_layer
                .entry((d.profile.clone(), l.layer.clone()))
                .or_default();
            e.0 += 1;
            if l.block == "refusal" {
                e.1 += 1;
                if let Some(code) = l.refusal_code {
                    e.3.push(code);
                }
            }
            if l.supports_completeness {
                e.2 += 1;
            }
            e.4.push(l.elapsed_ms as i64);
        }
    }

    let mut layers = by_layer
        .into_iter()
        .map(
            |((profile, layer), (turns, refusals, complete, codes, mut ms))| {
                ms.sort_unstable();
                // Most frequent first, so the operator reads the dominant cause
                // rather than whichever code happened to land first.
                let mut freq: std::collections::BTreeMap<String, usize> = Default::default();
                for c in codes {
                    *freq.entry(c).or_default() += 1;
                }
                let mut refusal_codes: Vec<(String, usize)> = freq.into_iter().collect();
                refusal_codes.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
                dto::EvidenceLayerStatsDto {
                    profile,
                    layer,
                    turns,
                    refusals,
                    complete,
                    refusal_codes: refusal_codes.into_iter().map(|(c, _)| c).collect(),
                    p50_ms: percentile(&ms, 0.50),
                    p95_ms: percentile(&ms, 0.95),
                }
            },
        )
        .collect();

    let next_cursor = page.project(&mut layers, |r: &dto::EvidenceLayerStatsDto| {
        (r.profile.clone(), r.layer.clone())
    })?;
    Ok((
        dto::EvidenceReportResponse {
            next_cursor,
            window: window.to_string(),
            hierarchy_turns,
            legacy_turns,
            completeness_available,
            layers,
        },
        page.at,
    ))
}

/// Nearest-rank percentile. Empty is 0 — no observations is not a latency.
fn percentile(sorted: &[i64], p: f64) -> i64 {
    if sorted.is_empty() {
        return 0;
    }
    let rank = ((p * sorted.len() as f64).ceil() as usize).max(1);
    sorted[rank.min(sorted.len()) - 1]
}

#[utoipa::path(get, path = "/v1/reports/evidence",
    params(PageQuery,("window" = Option<String>, Query, description = "24h (default), 7d, 30d")),
    responses((status = 200, body = dto::EvidenceReportResponse)), tag = "reports")]
pub async fn evidence_report(
    State(state): State<Arc<AppState>>,
    Query(q): Query<WindowQuery>,
    Query(query): Query<PageQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::EvidenceReportResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let window = q.window.as_deref().unwrap_or("24h");
    Ok(Json(
        evidence_page(&state, &ctx.tenant_id, window, &query, None)
            .await?
            .0,
    ))
}

/// The Matrix plane as this server sees it.
pub async fn op_matrix_report(state: &AppState, tenant: &str) -> Result<dto::MatrixReportResponse> {
    let mut data_views = Vec::new();
    // `runbook_ref` is already `name@version` and the column is `yaml`, not
    // `body`. Guessed wrong the first time; the live conformance run is what
    // said so (2026-08-29) — a report nobody executes is a 500 waiting for an
    // operator to find during an incident.
    //
    // Removed runbooks are excluded: a data view on a runbook nobody can use
    // is not part of this deployment's surface.
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT runbook_ref, yaml
           FROM runbooks
          WHERE tenant_id = $1 AND status = 'active'
          ORDER BY runbook_ref",
    )
    .bind(tenant)
    .fetch_all(pool(state)?)
    .await
    .map_err(|e| KernelError::Storage(e.to_string()))?;
    for (runbook_ref, body) in rows {
        let doc = match munarium_runbooks::parse_runbook(&body) {
            Ok(doc) => doc,
            // A stored runbook that no longer parses (a grammar change since
            // it was applied) must not simply vanish from the report.
            Err(e) => {
                tracing::warn!(runbook_ref = %runbook_ref, error = %e, "stored runbook does not parse; omitted from the matrix report");
                continue;
            }
        };
        for v in doc.spec.data_views {
            data_views.push(dto::MatrixDataViewDto {
                runbook_ref: runbook_ref.clone(),
                name: v.name,
                contract: v.contract,
                access_level: v.access_level,
            });
        }
    }
    Ok(dto::MatrixReportResponse {
        next_cursor: None,
        // Not configured and configured-but-failing must not read the same.
        configured: state.config.matrix_base_url.is_some(),
        circuit_open: state.matrix.breaker.is_open(),
        consecutive_failures: state.matrix.breaker.consecutive_failures(),
        data_views,
    })
}

#[utoipa::path(get, path = "/v1/reports/matrix",
    params(PageQuery),
    responses((status = 200, body = dto::MatrixReportResponse)), tag = "reports")]
pub async fn matrix_report(
    State(state): State<Arc<AppState>>,
    Query(query): Query<PageQuery>,
    headers: HeaderMap,
) -> ApiResult<Json<dto::MatrixReportResponse>> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let page = query.bind(
        &ctx.tenant_id,
        "matrix",
        "runbook_view",
        (),
        Limit::ReportList,
        None,
    )?;
    let mut report = op_matrix_report(&state, &ctx.tenant_id).await?;
    report.next_cursor = page.project(&mut report.data_views, |v| {
        (v.runbook_ref.clone(), v.name.clone())
    })?;
    Ok(Json(report))
}

#[cfg(test)]
#[path = "report_totals.rs"]
mod report_totals;

#[cfg(test)]
mod s35_tests {
    use super::*;

    #[test]
    fn nearest_rank_percentiles_are_exact_at_the_edges() {
        let v = vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10];
        assert_eq!(percentile(&v, 0.50), 5);
        assert_eq!(percentile(&v, 0.95), 10);
        assert_eq!(percentile(&[42], 0.95), 42);
        // No observations is not a latency of anything.
        assert_eq!(percentile(&[], 0.50), 0);
    }
}

#[cfg(test)]
mod endpoint_route_tests {
    //! Unit S-03 (F2): the endpoints report groups REST calls by route
    //! template, keeps pre-0095 and gRPC rows, and leaves `method` alone.
    use super::*;
    use axum::body::Body;
    use tower::ServiceExt;

    #[tokio::test]
    async fn endpoints_group_by_route_template_and_keep_old_and_grpc_rows() {
        let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
            eprintln!("S-03 endpoints PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
            return;
        };
        let tenant = format!("s03-{}", uuid::Uuid::now_v7().simple());
        let state = crate::providers_api::usage_tests::test_state_with_auth(
            Some(url),
            crate::config::AuthMode::Static(vec![(
                "s03-admin".into(),
                tenant.clone(),
                crate::config::StaticRole::Mgmt,
            )]),
        )
        .await;
        let pool = state.pg_pool().expect("postgres store").clone();

        // Two requests to different session ids through the real router and
        // capture middleware. Neither session exists; the rows are recorded
        // all the same, which is what the report counts.
        for id in ["ses-s03-a", "ses-s03-b"] {
            let resp = crate::rest::router(state.clone())
                .oneshot(
                    axum::http::Request::get(format!("/v1/sessions/{id}"))
                        .header("authorization", "Bearer s03-admin")
                        .header("x-munarium-uid", "s03-operator")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert!(resp.status().is_client_error() || resp.status().is_success());
        }

        // A row as a pre-0095 binary wrote it (no template), and rows as
        // GrpcCapture writes them for a native gRPC service (no template).
        for (id, plane, method) in [
            ("int-s03-old-1", "rest", "GET /v1/sessions/ses-s03-old"),
            (
                "int-s03-grpc-1",
                "grpc",
                "/mmp.v1.SessionService/GetSession",
            ),
            (
                "int-s03-grpc-2",
                "grpc",
                "/mmp.v1.SessionService/GetSession",
            ),
        ] {
            sqlx::query(
                "INSERT INTO interactions (tenant_id, id, uid, request_id, plane, method, status, latency_ms)
                 VALUES ($1, $2, 's03-operator', $2, $3, $4, 200, 5)",
            )
            .bind(&tenant)
            .bind(id)
            .bind(plane)
            .bind(method)
            .execute(&pool)
            .await
            .unwrap();
        }

        // The writer is asynchronous: wait for both captured rows.
        let mut stored: Vec<(String, Option<String>)> = Vec::new();
        for _ in 0..100 {
            stored = sqlx::query_as(
                "SELECT method, route_template FROM interactions
                  WHERE tenant_id = $1 AND plane = 'rest' AND route_template IS NOT NULL
                  ORDER BY method",
            )
            .bind(&tenant)
            .fetch_all(&pool)
            .await
            .unwrap();
            if stored.len() == 2 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        // `method` keeps the literal request line for the audit trail.
        assert_eq!(
            stored,
            vec![
                (
                    "GET /v1/sessions/ses-s03-a".to_string(),
                    Some("GET /v1/sessions/{id}".to_string())
                ),
                (
                    "GET /v1/sessions/ses-s03-b".to_string(),
                    Some("GET /v1/sessions/{id}".to_string())
                ),
            ]
        );

        let report = op_endpoints(&state, &tenant, "1h", 20).await.unwrap();
        let mut rows: Vec<(&str, i64)> = report
            .rows
            .iter()
            .map(|r| (r.method.as_str(), r.requests))
            .collect();
        // Ranked by volume; equal counts follow the database collation, so
        // compare those in byte order.
        assert!(rows.windows(2).all(|w| w[0].1 >= w[1].1), "{rows:?}");
        rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        assert_eq!(
            rows,
            vec![
                ("/mmp.v1.SessionService/GetSession", 2),
                ("GET /v1/sessions/{id}", 2),
                ("GET /v1/sessions/ses-s03-old", 1),
            ],
            "two ids are one route row; the pre-0095 row and gRPC rows still appear"
        );

        // Another tenant's report sees none of these rows.
        let other = op_endpoints(&state, &format!("{tenant}-other"), "1h", 20)
            .await
            .unwrap();
        assert!(other.rows.is_empty(), "{:?}", other.rows);
    }
}

#[cfg(test)]
#[path = "report_pages_tests.rs"]
mod report_pages_tests;
