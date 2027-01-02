// SPDX-License-Identifier: Apache-2.0
//! Read-only tenant activity. Native reads commit an admission here. MCP
//! projections run only after the normal invocation admission has committed.
use crate::{
    error::{ApiError, CustomError},
    middleware::{self, Uid},
    reports_api, rest,
    runbooks_api::pool,
    state::{AppState, Principal},
};
use axum::{
    extract::{Path, State},
    http::HeaderMap,
    response::IntoResponse,
    Extension, Json,
};
use chrono::{DateTime, Utc};
use munarium_access::{AccessCtx, SCOPE_AUDIT_READ};
use munarium_core::KernelError;
use munarium_store_pg::{
    audit_reads::{self, List},
    collections,
};
use serde_json::{json, Map, Value};
use std::sync::Arc;

type Result<T> = std::result::Result<T, ApiError>;
fn storage(_: KernelError) -> ApiError {
    KernelError::Storage("audit records unavailable".into()).into()
}
fn unavailable() -> ApiError {
    ApiError::Custom(CustomError {
        title: "Audit admission unavailable",
        detail: "The audit read could not be recorded.".into(),
        ..CustomError::mcp_audit_unavailable()
    })
}

pub(crate) async fn trace_access(
    state: &AppState,
    headers: &HeaderMap,
    uid: &str,
) -> Result<AccessCtx> {
    match state
        .authenticate_principal(rest::bearer(headers))
        .map_err(rest::promote_auth_error)?
    {
        Principal::Static(ctx) if !ctx.disabled_mode => {
            ctx.require_mgmt()?;
            Ok(AccessCtx::unrestricted(uid, &ctx.tenant_id))
        }
        _ => rest::data_plane_access(state, headers, uid, SCOPE_AUDIT_READ).await,
    }
}

#[utoipa::path(get,path="/v1/audit/sessions/{session_id}/turns/{ordinal}", tag="reports",
 params(("session_id"=String,Path,description="Stored session id"),("ordinal"=i32,Path,description="One-based turn ordinal")),
 responses((status=200,description="Stored answer trace. Absent fields carry state not_recorded and protected fields carry state withheld.",body=Object),
 (status=403,description="Requires audit_read or management"), (status=404,description="Unknown turn"),(status=503,description="Audit admission unavailable")))]
pub async fn trace_answer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    uid: Option<Extension<Uid>>,
    Path((session, ordinal)): Path<(String, i32)>,
) -> Result<axum::response::Response> {
    let uid = middleware::uid_or_anonymous(uid.as_ref());
    let access = trace_access(&state, &headers, &uid).await?;
    if session.len() > 256 || ordinal < 1 {
        return Err(KernelError::InvalidInput("invalid turn identifier".into()).into());
    }
    let db = state.pg_pool().ok_or_else(unavailable)?;
    let reader = audit_reads::Reader {
        uid: &access.uid,
        token_jti: (!access.jti.is_empty()).then_some(access.jti.as_str()),
    };
    audit_reads::record(db, &access.tenant_id, reader, &session, ordinal)
        .await
        .map_err(|_| unavailable())?;
    let mut response = Json(trace(&state, &access, &session, ordinal).await?).into_response();
    response
        .extensions_mut()
        .insert(crate::interactions::InteractionMeta {
            redact_response: true,
            ..Default::default()
        });
    response.headers_mut().insert(
        "cache-control",
        axum::http::HeaderValue::from_static("no-store"),
    );
    Ok(response)
}

fn missing() -> Value {
    json!({"state":"not_recorded"})
}
fn withheld() -> Value {
    json!({"state":"withheld"})
}
fn field(value: &Value) -> Value {
    if value.is_null() {
        missing()
    } else {
        value.clone()
    }
}
fn text(value: &Value, clear: bool) -> Value {
    match value.as_str() {
        None => missing(),
        Some(_) if !clear => withheld(),
        Some(_) => value.clone(),
    }
}

// The comparison receipt also stores quotations and unsearched collection
// names. Never pass the receipt itself through to an activity reader.
fn comparison(value: &Value) -> Value {
    if !value.is_object() {
        return missing();
    }
    let compared = value["compared"]
        .as_array()
        .filter(|names| names.iter().all(Value::is_string));
    json!({
        "conflicts": field(&json!(value["conflicts"].as_array().map(Vec::len))),
        "unverified": field(&json!(value["unverified"].as_u64())),
        "partial": field(&json!(value["partial"].as_bool())),
        "compared": field(&json!(compared)),
    })
}

async fn trace(state: &AppState, access: &AccessCtx, session: &str, ordinal: i32) -> Result<Value> {
    let tenant = &access.tenant_id;
    let db = pool(state)?;
    let row = audit_reads::turn(db, tenant, session, ordinal)
        .await
        .map_err(storage)?;
    let Some(row) = row else {
        // A view that hides collections must not learn of the session.
        if !crate::mcp_set_policy::active() {
            munarium_store_pg::session_removal::refuse_removed(db, tenant, session).await?;
        }
        return Err(KernelError::NotFound {
            kind: "turn",
            id: "requested".into(),
        }
        .into());
    };
    let runbook = row.runbook_ref;
    let names = row.collections_searched;
    let hits = row.hits;
    let envelopes = row.envelope;
    let completion = row.completion.unwrap_or_default();
    let hierarchy = row.hierarchy.unwrap_or_default();
    let mut clear = !names.is_empty()
        && envelopes.as_array().is_some_and(|items| {
            names.iter().all(|name| {
                items
                    .iter()
                    .any(|e| e["collection"].as_str() == Some(name.as_str()))
            })
        })
        && access.permits_runbook(runbook.split('@').next().unwrap_or_default())
        && hits.is_array();
    // Current data is used solely for authorization and retention. A missing
    // or inactive collection can never restore permission to historical text.
    let rows = collections::named(db, tenant, &names)
        .await
        .map_err(storage)?;
    // Traces return collection names even when their text is withheld.
    // Treat a mixed or unresolvable trace like an absent turn before
    // projecting any historical fields. Native audit has no MCP view.
    if crate::mcp_set_policy::active() {
        let allowed = |name: &str| {
            rows.iter().any(|(id, n, _, _)| {
                name == n && crate::mcp_set_policy::allows_stored(tenant, id, n)
            })
        };
        let records_match = [&hits, &envelopes].iter().all(|data| {
            data.as_array().is_some_and(|items| {
                items.iter().all(|item| {
                    item["collection"]
                        .as_str()
                        .is_some_and(|n| names.iter().any(|key| key == n))
                })
            })
        });
        if names.is_empty()
            || !names.iter().all(|n| allowed(n))
            || !records_match
            || !crate::mcp_set_policy::recorded_facts_visible(state, tenant, session, Some(ordinal))
                .await
        {
            return Err(KernelError::NotFound {
                kind: "turn",
                id: "requested".into(),
            }
            .into());
        }
    }
    for name in &names {
        let Some((id, _, level, tags)) = rows.iter().find(|(_, n, _, _)| n == name) else {
            clear = false;
            break;
        };
        if !access.permits(*level, tags)
            || munarium_store_pg::source_retention::assert_scope(db, tenant, "collection", id)
                .await
                .is_err()
        {
            clear = false;
            break;
        }
    }
    let mut sources = Vec::new();
    let mut indexes = Vec::new();
    for e in envelopes.as_array().into_iter().flatten() {
        clear &= e["collection"]
            .as_str()
            .is_some_and(|n| names.iter().any(|x| x == n));
        let env = &e["envelope"];
        indexes.push(json!({"collection":field(&e["collection"]),"index_version":field(&env["index_version"])}));
        if let Some(ids) = env["source_ids"].as_array() {
            for id in ids {
                if let Some(id) = id.as_str() {
                    sources.push(id.to_string());
                } else {
                    clear = false;
                }
            }
        } else {
            clear = false;
        }
    }
    for h in hits.as_array().into_iter().flatten() {
        clear &= h["collection"]
            .as_str()
            .is_some_and(|n| names.iter().any(|x| x == n));
        if let Some(id) = h["source_id"].as_str() {
            sources.push(id.to_string());
        } else {
            clear = false;
        }
    }
    if clear {
        clear = munarium_store_pg::source_retention::assert_sources(db, tenant, &sources)
            .await
            .is_ok()
            && munarium_store_pg::source_retention::assert_session(db, tenant, session)
                .await
                .is_ok();
    }
    let mut evidence = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    if !hierarchy.is_null() && !hierarchy["layers"].is_array() {
        clear = false;
    }
    for layer in hierarchy["layers"].as_array().into_iter().flatten() {
        if let Some(id) = layer["evidence_id"].as_str() {
            ids.insert(id);
            evidence.push(json!({"evidence_id":id,"logical_result_hash":missing()}));
        } else if !layer.is_object() || !layer["evidence_id"].is_null() {
            clear = false;
        }
    }
    if clear && !ids.is_empty() {
        // This is an authorization check only. Never read a live hash or
        // manifest to fill gaps in the stored layer. The tenant/id primary
        // key guarantees one row per distinct reference at most.
        let ids: Vec<_> = ids.into_iter().collect();
        let classes = audit_reads::evidence_access(db, tenant, &ids)
            .await
            .map_err(storage)?;
        clear = classes.len() == ids.len()
            && classes
                .iter()
                .all(|(level, tags)| access.permits(*level, tags));
    }
    let citations: Vec<_> = hits
        .as_array()
        .into_iter()
        .flatten()
        .map(|hit| {
            json!({
                "collection": field(&hit["collection"]),
                "source_id": field(&hit["source_id"]),
                "source_content_hash": field(&hit["source_content_hash"]),
                "chunk_id": field(&hit["chunk_id"]),
                "text": text(&hit["text"], clear)
            })
        })
        .collect();
    // The typed receipt includes positions and result labels. Unknown
    // fields from a future producer must not expose unreviewed text.
    let support = &completion["statement_support"];
    let refused = support["refused"] == true;
    let receipt =
        serde_json::from_value::<munarium_api_types::StatementSupportDto>(support.clone())
            .map(|dto| json!(dto))
            .unwrap_or_else(|_| missing());
    let filter = &completion["filter"];
    let checks = &completion["verification"];
    let recorded = |value: Option<String>| value.map(Value::String).unwrap_or_else(missing);
    let verification = checks["violations"]
        .as_array()
        .map(|v| json!(if v.is_empty() { "passed" } else { "failed" }))
        .unwrap_or_else(missing);
    Ok(json!({
        "session_id": session,
        "ordinal": ordinal,
        "uid": row.uid,
        "created_at": row.created_at,
        "runbook_ref": runbook,
        "collections": names,
        "indexes": if envelopes.is_array() { json!(indexes) } else { missing() },
        "question": text(&Value::String(row.query), clear),
        "answer": text(&completion["text"], clear && (!refused || completion["text"] == "")),
        "filter": if filter.is_null() || clear { field(filter) } else { withheld() },
        "statement_support": receipt,
        "multi_collection": comparison(&completion["multi_collection"]),
        "citations": if hits.is_array() { json!(citations) } else { missing() },
        "evidence": if hierarchy.is_null() { missing() } else { json!(evidence) },
        "client": recorded(row.client_name),
        "application_id": recorded(row.application_id),
        "subject": recorded(row.grant_subject),
        "principal_type": recorded(row.grant_kind),
        "purpose": recorded(row.grant_purpose),
        "policy_revision": field(&json!(row.grant_revision)),
        "invocation_id": recorded(row.invocation_id),
        "tool_set": recorded(row.tool_set),
        "tool_set_version": field(&json!(row.tool_set_version)),
        "protocol_version": recorded(row.protocol_version),
        "invocation_outcome": recorded(row.outcome),
        "model": field(&completion["model"]),
        "provider": field(&completion["provider"]),
        "input_tokens": field(&completion["input_tokens"]),
        "output_tokens": field(&completion["output_tokens"]),
        "checks": field(&checks["checks"]),
        "verification": verification,
        "outcome": if refused { "refused" } else if completion.is_null() { "retrieval_only" } else { "completed" }
    }))
}

type Args = Map<String, Value>;
fn timestamp(v: Option<&str>) -> Result<Option<DateTime<Utc>>> {
    v.map(|s| {
        DateTime::parse_from_rfc3339(s)
            .map(|d| d.to_utc())
            .map_err(|_| KernelError::InvalidInput("invalid audit timestamp".into()).into())
    })
    .transpose()
}

pub(crate) async fn read(
    state: &AppState,
    access: &AccessCtx,
    name: &str,
    args: &Args,
) -> Result<Value> {
    use crate::mcp_tools::{decode_cursor, encode_cursor, DEFAULT_PAGE};
    let get = |k: &str| args.get(k).and_then(Value::as_str);
    if name == "trace_answer" {
        return trace(
            state,
            access,
            get("session_id").unwrap_or_default(),
            args["ordinal"].as_i64().unwrap_or_default() as i32,
        )
        .await;
    }
    let tenant = &access.tenant_id;
    let mut filters = args.clone();
    filters.remove("cursor");
    filters.remove("limit");
    let authority = json!([
        name,
        filters,
        tenant,
        access.uid,
        access.level,
        access.compartments,
        access.runbooks,
        access.scopes,
        access.mcp_sets,
        access.jti
    ]);
    let mut binding = authority.to_string();
    if let Some(policy) = crate::mcp_set_policy::cursor_binding() {
        binding.push_str(&policy);
    }
    let fp = crate::state::request_hash(binding.as_bytes());
    let after = decode_cursor(&fp, get("cursor"))?;
    let limit = args
        .get("limit")
        .and_then(Value::as_u64)
        .map_or(DEFAULT_PAGE, |n| n as usize);
    let from = timestamp(get("from"))?;
    let to = timestamp(get("to"))?;
    if name == "usage_report" {
        let rows = match get("report") {
            Some("cost") => json!(reports_api::op_cost(state, tenant, from, to).await?),
            Some("budgets") => json!(reports_api::op_budgets(state, tenant).await?),
            _ => json!(
                reports_api::op_usage(state, tenant, get("group_by").unwrap_or("uid"), from, to)
                    .await?
            ),
        };
        let rows = rows
            .as_array()
            .ok_or_else(|| KernelError::Storage("invalid report".into()))?;
        let start = match after {
            Some((index, _)) => index
                .parse::<usize>()
                .map_err(|_| KernelError::InvalidInput("invalid report cursor".into()))?,
            None => 0,
        };
        let end = start.saturating_add(limit).min(rows.len());
        let next =
            (end < rows.len()).then(|| encode_cursor(&fp, &(end.to_string(), String::new())));
        return Ok(json!({"items":&rows[start.min(end)..end],"next_cursor":next}));
    }
    let list = match name {
        "audit_search" => List::Interactions,
        "mcp_activity" => List::McpCalls,
        "list_tokens" => List::Tokens,
        _ => return Err(KernelError::InvalidInput("unknown audit tool".into()).into()),
    };
    let after = match &after {
        Some((time, id)) => timestamp(Some(time))?.map(|time| (time, id.as_str())),
        None => None,
    };
    let filter = audit_reads::Filter {
        uid: get("uid"),
        from,
        to,
        status: args.get("status").and_then(Value::as_i64).map(|v| v as i32),
        after,
        limit: limit as i64 + 1,
    };
    let mut rows = audit_reads::list(pool(state)?, tenant, list, filter)
        .await
        .map_err(storage)?;
    let next = if rows.len() > limit {
        rows.pop();
        rows.last()
            .map(|(time, id, _)| encode_cursor(&fp, &(time.to_rfc3339(), id.clone())))
    } else {
        None
    };
    let items: Vec<Value> = rows.into_iter().map(|(_, _, v)| v).collect();
    Ok(json!({"items":items,"next_cursor":next}))
}
