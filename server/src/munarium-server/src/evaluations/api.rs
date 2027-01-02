// SPDX-License-Identifier: Apache-2.0
//! Reads evaluations for REST and the console. No key passes through here.
use super::{outcome, pool, store};
use crate::{error::ApiError, state::AppState};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    response::Response,
};
use munarium_core::{KernelError, Result};
use munarium_limits::Limit;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{collections::HashMap, sync::Arc};
use utoipa::{IntoParams, ToSchema};

#[derive(Serialize, ToSchema)]
pub(crate) struct Evaluation {
    pub id: String,
    /// The frozen runbook version.
    pub runbook_ref: String,
    /// `prepared`, `active`, `stopped`, `ending` or `finished`.
    pub state: String,
    /// Why the run stopped or ended early. Empty otherwise.
    pub stop: String,
    /// Who started the run, or who uploaded it before the start.
    pub created_by: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
    pub questions: i64,
    /// Questions with an outcome, also those that were interrupted.
    pub done: i64,
    pub passed: i64,
    pub failed: i64,
    /// Most questions of this run that are asked at the same time.
    pub parallel: i32,
    /// Whether the keys are deleted when the run finishes.
    pub delete_keys: bool,
    /// When the keys were deleted. Null while Server stores them.
    pub keys_deleted_at: Option<String>,
    /// The caller, the limits and the largest number of model calls.
    #[schema(value_type = Object)]
    pub plan: Value,
}

impl From<store::Run> for Evaluation {
    fn from(run: store::Run) -> Self {
        Self {
            id: run.id,
            runbook_ref: run.runbook_ref,
            state: run.state,
            stop: run.stop,
            created_by: run.created_by,
            created_at: run.created_at,
            started_at: run.started_at,
            finished_at: run.finished_at,
            questions: run.questions,
            done: run.done,
            passed: run.passed,
            failed: run.failed,
            parallel: run.parallel,
            delete_keys: run.delete_keys,
            keys_deleted_at: run.keys_deleted_at,
            plan: run.plan,
        }
    }
}

#[derive(Serialize, ToSchema)]
pub(crate) struct EvaluationList {
    /// The newest first.
    pub evaluations: Vec<Evaluation>,
    /// Send it as `before` for older evaluations.
    pub next_before: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct EvaluationResult {
    pub evaluation: Evaluation,
    /// The measures, as in a report of `mmctl eval run` without its rows.
    /// Null until the run has finished.
    #[schema(value_type = Option<Object>)]
    pub result: Option<Value>,
    /// Questions in the order of the file. `answer` is the text in the
    /// session. It is null, with a reason in `withheld`, if a source of the
    /// answer may no longer be shown.
    #[schema(value_type = Vec<Object>)]
    pub rows: Vec<Value>,
    /// Send it as `after` for the next questions.
    pub next_after: Option<i32>,
}

#[derive(Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct ListQuery {
    pub before: Option<String>,
    pub limit: Option<u64>,
}

#[derive(Default, Deserialize, IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in = Query)]
pub(crate) struct RowsQuery {
    pub after: Option<i32>,
    pub limit: Option<u64>,
}

fn page_size(limit: Option<u64>) -> Result<usize> {
    let limit = limit.unwrap_or(Limit::EvaluationPage.default_value());
    Limit::EvaluationPage
        .check(limit)
        .map_err(KernelError::InvalidInput)?;
    Ok(limit as usize)
}

/// Cuts the extra row off and returns the last row that stays, if there are
/// more.
fn more<T, C>(rows: &mut Vec<T>, size: usize, cursor: impl Fn(&T) -> C) -> Option<C> {
    if rows.len() <= size {
        return None;
    }
    rows.truncate(size);
    rows.last().map(cursor)
}

pub(crate) async fn list(state: &AppState, tenant: &str, q: ListQuery) -> Result<EvaluationList> {
    let size = page_size(q.limit)?;
    let mut runs = store::runs(pool(state)?, tenant, q.before.as_deref(), size as i64 + 1).await?;
    let next_before = more(&mut runs, size, |r| r.id.clone());
    Ok(EvaluationList {
        evaluations: runs.into_iter().map(Evaluation::from).collect(),
        next_before,
    })
}

/// `answers` is false for a person who may not read sessions.
pub(crate) async fn result(
    state: &AppState,
    tenant: &str,
    id: &str,
    q: RowsQuery,
    answers: bool,
) -> Result<EvaluationResult> {
    let size = page_size(q.limit)?;
    let pool = pool(state)?;
    let mut run = store::run(pool, tenant, id).await?;
    let result = run.result.take();
    let mut found = store::rows(pool, tenant, id, q.after, Some(size as i64 + 1)).await?;
    let next_after = more(&mut found, size, |r| r.ordinal);
    let asked: Vec<i32> = found
        .iter()
        .filter(|r| r.session_id.is_some() && r.outcome.is_some())
        .map(|r| r.ordinal)
        .collect();
    let texts: HashMap<i32, Option<String>> = store::answers(pool, tenant, id, &asked)
        .await?
        .into_iter()
        .collect();
    let mut rows = Vec::with_capacity(found.len());
    for row in found {
        let session = row.session_id.clone();
        let (ordinal, ask, split, at) = (
            row.ordinal,
            row.ask.clone(),
            row.split.clone(),
            row.state.clone(),
        );
        let evidence = row.evidence.clone().unwrap_or_else(|| json!([]));
        let mut value = outcome(row);
        // The answer has its own member. This only said that there is one.
        if let Some(c) = value["turn"]["completion"].as_object_mut() {
            c.remove("text");
        }
        if value["turn"].is_null() {
            if let Some(value) = value.as_object_mut() {
                value.remove("turn");
            }
        }
        value["ordinal"] = json!(ordinal);
        value["ask"] = json!(ask);
        value["split"] = json!(split);
        value["state"] = json!(at);
        value["session_id"] = json!(session);
        value["evidence"] = json!([]);
        value["answer"] = Value::Null;
        if let Some(session) = session.filter(|_| at == "done") {
            use munarium_store_pg::source_retention::assert_session;
            match assert_session(pool, tenant, &session).await {
                Ok(()) => {
                    value["evidence"] = evidence;
                    if answers {
                        value["answer"] = json!(texts.get(&ordinal).cloned().flatten());
                    }
                }
                Err(KernelError::Storage(e)) => return Err(KernelError::Storage(e)),
                Err(_) => value["withheld"] = json!("a source of this answer was withdrawn"),
            }
        }
        rows.push(value);
    }
    Ok(EvaluationResult {
        evaluation: run.into(),
        result,
        rows,
        next_after,
    })
}

#[utoipa::path(get, path = "/v1/evaluations", params(ListQuery), responses(
    (status = 200, body = EvaluationList),
    (status = 400, description = "Invalid page or no PostgreSQL store"),
    (status = 403, description = "Management role required")
), tag = "reports")]
pub(crate) async fn list_evaluations(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> std::result::Result<Response, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let reply = list(&state, &ctx.tenant_id, q).await?;
    state.memory.json(&reply, crate::body_budget::FEWER_ROWS)
}

#[utoipa::path(get, path = "/v1/evaluations/{id}", params(("id" = String, Path), RowsQuery), responses(
    (status = 200, body = EvaluationResult),
    (status = 400, description = "Invalid page or no PostgreSQL store"),
    (status = 403, description = "Management role required"),
    (status = 404, description = "No such evaluation in this tenant")
), tag = "reports")]
pub(crate) async fn get_evaluation(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<RowsQuery>,
) -> std::result::Result<Response, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_mgmt()?;
    let reply = result(&state, &ctx.tenant_id, &id, q, true).await?;
    state.memory.json(&reply, crate::body_budget::FEWER_ROWS)
}
