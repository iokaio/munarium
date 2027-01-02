// SPDX-License-Identifier: Apache-2.0
//! Frozen evaluations that an operator starts in the console.
//!
//! | The Server that has a question | The question |
//! |---|---|
//! | takes it | no other Server takes it for 60 s, and the lease is renewed |
//! | reads the rights of the starter again and makes a token for this question | the run stops if a right is gone |
//! | opens a session and compares the pins with the first question | the run ends if they changed |
//! | commits `asked`, then sends the turn | it is never sent again |
//! | reads the key, grades the answer and records the outcome | done |
//! | stops before `asked` | another Server takes it when the lease ends |
//! | stops after `asked` | `interrupted`, because a model call may have happened |
//!
//! The question reaches the ordinary session routes with an ordinary capability
//! token, as a tool of the MCP endpoint does. Access, quotas, budgets, session
//! history and audit records are therefore those of any other question.
//!
//! The expected answers are only in the key table of the store. [`ask`] receives a
//! question without its key and reads the key after the turn was stored.

pub(crate) mod api;
pub(crate) mod starter;

use crate::state::AppState;
use axum::{body::Body, http::Request};
use munarium_api_types::IssueTokenRequest;
use munarium_core::{KernelError, Result};
use munarium_evaluation::{self as rules, turn::Session};
use munarium_limits::Limit;
use munarium_store_pg::evaluations::{self as store, NewRun, Question};
use serde_json::{json, Value};
use sqlx::PgPool;
use starter::{Denied, Starter};
use std::{
    sync::{atomic::Ordering::Relaxed, Arc, Weak},
    time::{Duration, Instant},
};
use tokio::{task::JoinSet, time::sleep};
use tower::ServiceExt;

/// Time between two looks for a question, if none has just been finished.
const LOOK: Duration = Duration::from_secs(5);
/// A run waits this long after Server or a quota had no room for a question.
const BUSY: Duration = Duration::from_secs(30);
/// Most of one reply, as in `mmctl eval`.
const REPLY: usize = 16 * 1024 * 1024;

pub(crate) fn pool(state: &AppState) -> Result<&PgPool> {
    state
        .pg_pool()
        .ok_or_else(|| KernelError::InvalidInput("evaluations need the PostgreSQL store".into()))
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::InvalidInput(message.into())
}

/// What a person enters beside the question file.
pub(crate) struct Settings {
    pub runbook_ref: String,
    pub uid: String,
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub max_calls: u64,
    pub extra_calls: u64,
    pub parallel: i32,
    pub delete_keys: bool,
}

/// Checks a question file and stores it as a run that has not started.
pub(crate) async fn prepare(
    state: &AppState,
    tenant: &str,
    by: &str,
    starter: &Starter,
    settings: Settings,
    file: &[u8],
) -> Result<String> {
    let pool = pool(state)?;
    if !can_issue(state) {
        return Err(invalid(
            "an evaluation needs a signing key for access tokens (MUNARIUM_TOKEN_SECRET or an Ed25519 key)",
        ));
    }
    let set = rules::parse(file).map_err(invalid)?;
    let cases = rules::questions(&set, true, usize::MAX).map_err(invalid)?;
    let most = most_questions().map_err(invalid)?;
    if cases.len() as u64 > most {
        return Err(invalid(
            Limit::EvaluationQuestions.refusal(most, Some(cases.len() as u64)),
        ));
    }
    if holds_nul(&set) {
        return Err(invalid("the question file contains a null character"));
    }
    let caller = request(&settings);
    munarium_access::prepare_claims(
        &caller.uid,
        tenant,
        caller.access_level,
        caller.compartments.clone(),
        caller.scopes.clone(),
        caller.runbook_refs.clone(),
        None,
        state.config.token_ttl_secs,
        "check".into(),
    )
    .map_err(|e| invalid(e.to_string()))?;
    const UNUSABLE: &str = "choose an available runbook version with a completion";
    let info = match info(state, tenant, &settings.runbook_ref).await {
        Err(KernelError::NotFound { .. }) => return Err(invalid(UNUSABLE)),
        info => info?,
    };
    if info["has_completion"] != true || info["status"] == "removed" {
        return Err(invalid(UNUSABLE));
    }
    let runbook_ref = info["runbook_ref"].as_str().unwrap_or_default();
    let logical = rules::logical_calls(&info);
    let bound = rules::bound(logical, settings.extra_calls, cases.len() as u64)
        .ok_or_else(|| invalid("the calculated number of model calls is too large"))?;
    if settings.max_calls < bound {
        return Err(invalid(format!(
            "the questions can make up to {bound} model calls, which is more than the maximum of {}",
            settings.max_calls
        )));
    }
    let hash = crate::state::request_hash(file);
    if store::copied(pool, tenant, &hash).await? {
        return Err(invalid(KEY_IS_SOURCE));
    }
    let id = format!("eval-{}", uuid::Uuid::now_v7().simple());
    let outline: Vec<Value> = cases.iter().map(rules::outline).collect();
    // The digest covers the questions without the keys: with them, a reader
    // could try out short answers against it.
    let questions: Vec<Value> = cases
        .iter()
        .map(|c| json!({"id":c["id"],"ask":c["ask"],"split":c["split"]}))
        .collect();
    let plan = rules::seal(json!({
        "kind":"plan","schema_version":1,"run_id":id,"questions":rules::digest(&json!(questions)),
        "settings":{
            "runbook":runbook_ref,"max_calls":settings.max_calls,"bound":bound,
            "logical_calls":logical,"extra_calls_per_turn":settings.extra_calls,"passages":false,
            "thresholds":{"grading":"all QA1 checks pass","statement_support":"unknown"},
            "caller":{"uid":caller.uid,"access_level":caller.access_level,
                      "compartments":caller.compartments}},
        "started_unix":chrono::Utc::now().timestamp()}));
    let keys: Vec<Value> = cases
        .iter()
        .map(|c| match c.get("expert") {
            Some(_) => json!({"expert":true}),
            None => json!({"expect":c["expect"]}),
        })
        .collect();
    let text = |v: &'_ Value| v.as_str().unwrap_or_default().to_owned();
    let rows: Vec<_> = cases
        .iter()
        .map(|c| (text(&c["id"]), text(&c["ask"]), text(&c["split"])))
        .collect();
    store::create(
        pool,
        NewRun {
            tenant,
            id: &id,
            runbook_ref,
            plan: &plan,
            outline: &json!(outline),
            file_hash: &hash,
            starter: &json!(starter),
            created_by: by,
            parallel: settings.parallel,
            delete_keys: settings.delete_keys,
            cases: rows
                .iter()
                .zip(&keys)
                .map(|((id, ask, split), key)| (id.as_str(), ask.as_str(), split.as_str(), key))
                .collect(),
        },
    )
    .await
    // A database message could name the value it refused.
    .map_err(|_| KernelError::Storage("the evaluation could not be stored".into()))?;
    Ok(id)
}

pub(crate) const KEY_IS_SOURCE: &str =
    "this question file is already a source of the tenant, so its answers can be found by search";

fn holds_nul(v: &Value) -> bool {
    match v {
        Value::String(s) => s.contains('\0'),
        Value::Array(a) => a.iter().any(holds_nul),
        Value::Object(m) => m.iter().any(|(k, v)| k.contains('\0') || holds_nul(v)),
        _ => false,
    }
}

pub(crate) fn can_issue(state: &AppState) -> bool {
    state.config.token_secret.is_some() || state.tokens.keys().signing_id().is_some()
}

/// A token lists runbooks by name. The session names the version.
fn only(book: &str) -> Option<Vec<String>> {
    Some(vec![book.split('@').next().unwrap_or(book).to_owned()])
}

/// The reach of the questions, and nothing beyond it.
fn request(settings: &Settings) -> IssueTokenRequest {
    IssueTokenRequest {
        uid: settings.uid.trim().into(),
        access_level: settings.access_level,
        compartments: settings.compartments.clone(),
        scopes: vec![munarium_access::SCOPE_QUERY.into()],
        runbook_refs: only(&settings.runbook_ref),
        mcp_sets: None,
        ttl_secs: None,
    }
}

async fn info(state: &AppState, tenant: &str, book: &str) -> Result<Value> {
    let info = crate::runbooks_api::op_runbook_info(state, tenant, book).await?;
    serde_json::to_value(info).map_err(|_| KernelError::Storage("invalid runbook".into()))
}

/// Starts a prepared run, or continues a stopped one in this person's name.
pub(crate) async fn start(
    state: &AppState,
    tenant: &str,
    id: &str,
    by: &str,
    starter: &Starter,
) -> Result<()> {
    if store::start(pool(state)?, tenant, id, &json!(starter), by).await? {
        return Ok(());
    }
    Err(invalid(
        "the evaluation is not waiting for a start, or its question file is now a source of the tenant",
    ))
}

// ---------------------------------------------------------------------------
// the work of this Server
// ---------------------------------------------------------------------------

/// Questions that this Server asks at once. Each needs a connection for
/// parts of its time, so most connections stay free for other requests.
pub(crate) fn places(state: &AppState) -> std::result::Result<usize, String> {
    let derived = (state.config.db_max_conns / 8).max(1).to_string();
    let places: u64 = crate::settings::values::EVALUATION_PARALLEL.read_or(&derived)?;
    usize::try_from(places).map_err(|_| "MUNARIUM_EVALUATION_PARALLEL is too large".into())
}

/// Questions in one file, as the deployer allows.
pub(crate) fn most_questions() -> std::result::Result<u64, String> {
    let most = crate::settings::values::EVALUATION_MAX_QUESTIONS.read()?;
    Limit::EvaluationQuestions.check(most)?;
    Ok(most)
}

pub(crate) fn begin(state: &Arc<AppState>) -> std::result::Result<(), String> {
    most_questions()?;
    let places = places(state)?;
    if let Some(pool) = state.pg_pool().filter(|_| places > 0) {
        let work = worker(Arc::downgrade(state), pool.clone(), places);
        state.workers.start(work);
    }
    Ok(())
}

async fn worker(weak: Weak<AppState>, pool: PgPool, places: usize) {
    let mut asking = JoinSet::new();
    loop {
        let Some(state) = weak.upgrade() else { return };
        if let Err(error) = turn(&state, &pool, places, &mut asking).await {
            tracing::warn!(%error, "evaluations could not be read");
        }
        drop(state);
        tokio::select! {
            _ = sleep(LOOK) => {}
            Some(ended) = asking.join_next() => if let Err(error) = ended {
                tracing::error!(%error, "a question of an evaluation ended unexpectedly");
            },
        }
    }
}

/// One look: settles what other Servers left behind and fills the places.
async fn turn(
    state: &Arc<AppState>,
    pool: &PgPool,
    places: usize,
    asking: &mut JoinSet<()>,
) -> Result<()> {
    store::settle_lost(pool).await?;
    for (tenant, id) in store::complete(pool).await? {
        // One run without a result must not hold up the others.
        if let Err(error) = finish(pool, &tenant, &id).await {
            tracing::warn!(%tenant, run = %id, %error, "an evaluation has no result yet");
            store::put_off(pool, &tenant, &id, store::LEASE).await?;
        }
    }
    while asking.len() < places && !state.draining.load(Relaxed) {
        let Some(question) = store::take(pool).await? else {
            break;
        };
        asking.spawn(work(state.clone(), pool.clone(), question));
    }
    Ok(())
}

/// Asks one question for as long as this Server keeps it.
async fn work(state: Arc<AppState>, pool: PgPool, q: Question) {
    let keep = async {
        loop {
            sleep(store::LEASE / 6).await;
            match q.renew(&pool).await {
                Ok(true) => {}
                Ok(false) => return,
                // The lease lasts for several more attempts.
                Err(error) => {
                    tracing::warn!(%error, "the lease of an evaluation question was not renewed")
                }
            }
        }
    };
    let result = tokio::select! {
        biased;
        result = ask(&state, &pool, &q) => result,
        () = keep => Err(KernelError::Storage("the question passed to another Server".into())),
    };
    if let Err(error) = result {
        // The lease ends, and another Server continues or settles the question.
        tracing::warn!(tenant = %q.tenant_id, run = %q.run_id, ordinal = q.ordinal, %error,
            "a question of an evaluation did not finish");
    }
}

/// Ends the work on a question that was not asked.
enum Before {
    /// Nothing is wrong with the run. It continues after a pause.
    Later,
    Stop(String),
}

impl From<String> for Before {
    fn from(reason: String) -> Self {
        let busy = ["HTTP 429", "HTTP 500", "HTTP 502", "HTTP 503", "HTTP 504"];
        if busy.contains(&reason.as_str()) {
            Self::Later
        } else {
            Self::Stop(reason)
        }
    }
}

struct Api {
    router: axum::Router,
    token: String,
}

impl Api {
    /// One request with the token of this question. Errors have a status and
    /// nothing from the reply, as in `mmctl eval`.
    async fn send(
        &self,
        method: &str,
        path: &str,
        body: Option<Value>,
    ) -> std::result::Result<Value, String> {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {}", self.token));
        if body.is_some() {
            request = request.header("content-type", "application/json");
        }
        let request = request
            .body(body.map_or_else(Body::empty, |v| Body::from(v.to_string())))
            .map_err(|_| "invalid request")?;
        let reply = match self.router.clone().oneshot(request).await {
            Ok(reply) => reply,
            Err(never) => match never {},
        };
        let status = reply.status().as_u16();
        let bytes = axum::body::to_bytes(reply.into_body(), REPLY)
            .await
            .map_err(|_| "oversized response")?;
        let value = || rules::parse(&bytes).map_err(|_| "invalid Server response".to_owned());
        match status {
            200..=299 => value(),
            424 if value()?["type"]
                .as_str()
                .is_some_and(|s| s.ends_with("/statement-support-refused")) =>
            {
                Err(rules::turn::REFUSED.into())
            }
            _ => Err(format!("HTTP {status}")),
        }
    }
}

async fn ask(state: &Arc<AppState>, pool: &PgPool, q: &Question) -> Result<()> {
    match open(state, pool, q).await? {
        Ok((api, session, pins)) => answer(state, pool, q, &api, &session, &pins).await,
        Err(Before::Later) => q.release(pool, BUSY).await,
        Err(Before::Stop(reason)) => {
            let last = rules::invalidates(&reason);
            store::stop(pool, &q.tenant_id, &q.run_id, &reason, last).await?;
            q.release(pool, Duration::ZERO).await
        }
    }
}

/// Everything before the start marker.
async fn open(
    state: &Arc<AppState>,
    pool: &PgPool,
    q: &Question,
) -> Result<std::result::Result<(Api, Session, Value), Before>> {
    macro_rules! step {
        ($result:expr) => {
            match $result {
                Ok(value) => value,
                Err(reason) => return Ok(Err(Before::from(reason))),
            }
        };
    }
    let starter: Option<Starter> = serde_json::from_value(q.starter.clone()).ok();
    match starter {
        Some(starter) => match starter.check(state, &q.tenant_id).await {
            Ok(()) => {}
            Err(Denied::Unavailable) => return Ok(Err(Before::Later)),
            Err(Denied::Right(reason)) => return Ok(Err(Before::Stop(reason))),
        },
        None => return Ok(Err(Before::Stop("the starter is unknown".into()))),
    }
    let caller = &q.plan["settings"]["caller"];
    let request = IssueTokenRequest {
        uid: caller["uid"].as_str().unwrap_or_default().into(),
        access_level: caller["access_level"].as_i64().unwrap_or_default() as i32,
        compartments: serde_json::from_value(caller["compartments"].clone()).unwrap_or_default(),
        scopes: vec![munarium_access::SCOPE_QUERY.into()],
        runbook_refs: only(&q.runbook_ref),
        mcp_sets: None,
        ttl_secs: None,
    };
    let token = match state
        .tokens
        .issue(&q.created_by, &q.tenant_id, request)
        .await
    {
        Ok(issued) => issued.token,
        Err(KernelError::Storage(_)) => return Ok(Err(Before::Later)),
        Err(_) => return Ok(Err(Before::Stop("no access token could be made".into()))),
    };
    let api = Api {
        router: crate::rest::router_without_mcp(state.clone()),
        token,
    };
    let book = &q.runbook_ref;
    let path = format!(
        "/v1/runbooks/{}/sessions",
        crate::dashboard::path_segment(book)
    );
    let opened = step!(api.send("POST", &path, None).await);
    let session = step!(Session::open(book, &opened));
    let pins = step!(read_pins(state, q, &session).await);
    if pins["logical_calls"].as_u64() > q.plan["settings"]["logical_calls"].as_u64() {
        return Ok(Err(Before::Stop(
            "model call bound changed before question".into(),
        )));
    }
    let manifest =
        rules::seal(json!({"schema_version":1,"kind":"manifest","plan":q.plan,"pins":pins}));
    if q.freeze(pool, &manifest).await?["pins"] != pins {
        return Ok(Err(Before::Stop("pins changed before question".into())));
    }
    if !q.mark(pool, &session.id).await? {
        return Ok(Err(Before::Later));
    }
    Ok(Ok((api, session, pins)))
}

async fn read_pins(
    state: &AppState,
    q: &Question,
    session: &Session,
) -> std::result::Result<Value, String> {
    let info = match info(state, &q.tenant_id, &q.runbook_ref).await {
        Ok(info) => info,
        Err(KernelError::NotFound { .. }) => return Err("runbook version changed".into()),
        Err(_) => return Err("HTTP 503".into()),
    };
    session.pins(&json!({"version":env!("CARGO_PKG_VERSION")}), &info)
}

/// Sends the turn once, grades it and records the outcome.
async fn answer(
    state: &AppState,
    pool: &PgPool,
    q: &Question,
    api: &Api,
    session: &Session,
    pins: &Value,
) -> Result<()> {
    let start = Instant::now();
    let path = format!("/v1/sessions/{}", session.id);
    let body = json!({"query":q.ask,"complete":true,"decline_certified":true});
    let mut reply = api.send("POST", &format!("{path}/turns"), Some(body)).await;
    let elapsed = start.elapsed().as_millis() as u64;
    if reply
        .as_ref()
        .is_ok_and(|v| !v["completion"]["certification"].is_null())
    {
        reply = Err("certified answer is not a model result".into());
    }
    if reply.as_ref().is_err_and(|e| e == rules::turn::REFUSED) {
        if let Ok(history) = api.send("GET", &path, None).await {
            if let Some(turn) = session.refused_turn(&history, &q.ask) {
                reply = Ok(turn);
            }
        }
    }
    let mut stop = String::new();
    // The turn is stored now. Only here does this Server read the key.
    let mut case = json!({"id":q.question_id,"ask":q.ask,"split":q.split});
    let key = q.key(pool).await?;
    for (name, value) in key.iter().filter_map(Value::as_object).flatten() {
        case[name] = value.clone();
    }
    let mut row = match reply {
        _ if key.is_none() => {
            stop = "the answer key is gone".into();
            json!({"status":"interrupted","reason":stop})
        }
        Ok(raw) if key_was_served(pool, q, &raw).await? => {
            stop = rules::KEY_SERVED.into();
            json!({"status":"failed","reason":stop})
        }
        Ok(raw) => match rules::turn::project(session, pins, &raw, &case, false) {
            Ok(row) => row,
            Err(reason) => {
                if rules::invalidates(&reason) {
                    stop = reason.clone();
                }
                json!({"status":"failed","reason":reason})
            }
        },
        Err(reason) => {
            let (status, ends) = rules::turn::failure(&reason);
            if ends {
                stop = reason.clone();
            }
            json!({"status":status,"reason":reason})
        }
    };
    row["id"] = json!(q.question_id);
    row["elapsed_ms"] = json!(elapsed);
    match read_pins(state, q, session).await {
        Ok(after) => {
            row["pins_checked"] = json!(after == *pins);
            if after != *pins && !rules::invalidates(&stop) {
                stop = "pins changed after question".into();
            }
        }
        Err(reason) => {
            row["pins_checked"] = json!(false);
            if stop.is_empty() {
                stop = reason;
            }
        }
    }
    if row["score"].is_null() {
        row["score"] = rules::grade::score(&case, &row).map_err(invalid)?;
    }
    row["score"] = rules::grade::without_key(row["score"].take());
    if !stop.is_empty() {
        row["stop"] = json!(stop);
    }
    let evidence = row["turn"]["hits"].take();
    let evidence = if evidence.is_array() {
        evidence
    } else {
        json!([])
    };
    if let Some(turn) = row["turn"].as_object_mut() {
        turn.remove("hits");
    }
    // The answer stays in the session. Here it is only known that there is one.
    let text = &mut row["turn"]["completion"]["text"];
    if text.as_str().is_some_and(|s| !s.trim().is_empty()) {
        *text = json!(KEPT);
    }
    if row["turn"]["completion"]["text"].is_null() {
        row.as_object_mut().map(|o| o.remove("turn"));
    }
    let reason = (!stop.is_empty()).then(|| (stop.as_str(), rules::invalidates(&stop)));
    if !q.record(pool, &row, &evidence, reason).await? {
        return Err(KernelError::Storage(
            "another Server settled the question".into(),
        ));
    }
    Ok(())
}

/// Stands for the text of an answer, which is read from its session.
pub(crate) const KEPT: &str = "(in the session)";

/// Whether the evidence holds part of a question file of this run.
async fn key_was_served(pool: &PgPool, q: &Question, raw: &Value) -> Result<bool> {
    for hit in raw["hits"].as_array().into_iter().flatten() {
        if let Some(text) = hit["text"].as_str().filter(|t| rules::key_form(t)) {
            if q.names_question(pool, text).await? {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Calculates and stores the measures of a run that has no more work.
async fn finish(pool: &PgPool, tenant: &str, id: &str) -> Result<()> {
    let run = store::run(pool, tenant, id).await?;
    let result = measures(pool, tenant, &run).await?;
    store::finish(pool, tenant, id, &result).await.map(drop)
}

/// The report of `mmctl eval` over every question, without its rows.
pub(crate) async fn measures(pool: &PgPool, tenant: &str, run: &store::Run) -> Result<Value> {
    let outline = store::outline(pool, tenant, &run.id).await?;
    let cases = outline
        .as_array()
        .ok_or_else(|| KernelError::Storage("invalid evaluation".into()))?;
    let mut rows: Vec<Value> = store::rows(pool, tenant, &run.id, None, None)
        .await?
        .into_iter()
        .map(outcome)
        .collect();
    let manifest = run.manifest.clone().unwrap_or_default();
    let mut result = rules::report::build(&run.plan, &manifest, cases, &mut rows, &run.stop)
        .map_err(KernelError::Storage)?;
    if let Some(result) = result.as_object_mut() {
        result.remove("rows");
        result.remove("id");
    }
    Ok(rules::seal(result))
}

/// The row of a question as `mmctl eval` has it. One that was not asked has
/// no outcome yet.
pub(crate) fn outcome(row: store::Row) -> Value {
    let mut value = row
        .outcome
        .unwrap_or_else(|| json!({"status":"unexecuted","reason":"not started"}));
    value["id"] = json!(row.question_id);
    value
}

#[cfg(test)]
#[path = "evaluations/tests.rs"]
pub(crate) mod tests;
