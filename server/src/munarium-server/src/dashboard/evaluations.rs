// SPDX-License-Identifier: Apache-2.0
//! Frozen evaluations: upload of a question file, start, progress and result.
//!
//! The upload stores a run that has not started, so the file is never sent
//! back to the browser. The page of the run shows the calculated number of
//! model calls, and only its confirmation starts the run.
mod upload;

use super::{
    action, admin_auth, admin_auth_for_page, console_actions, csrf_field, error_panel,
    inventory::{private_token_page, urlencode},
    kv, link, pill, render, render_refreshing, render_with_actions,
    states::{self, FormRefusal, Panel, Review},
    AdminCtx, Tone,
};
use crate::{
    charts::esc,
    console_audit::{self, Completion, ServerAction},
    evaluations::{
        self as runs,
        api::{self, Evaluation, EvaluationResult, ListQuery, RowsQuery},
        starter::{Denied, Starter, START},
        Settings,
    },
    state::{request_hash, AppState},
};
use axum::{
    body::Bytes,
    extract::{Path, Query, State},
    http::{header::CONTENT_TYPE, HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Redirect, Response},
    routing::{get, post},
    Form, Router,
};
use munarium_core::KernelError;
use munarium_store_pg::evaluations as store;
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

const LIST: &str = "/admin/evaluations";
const NEW: &str = "/admin/evaluations/new";
const ACTIVE: &str = "evaluations";
const TITLE: &str = "Evaluations";
const STOP: &str = "evaluation.stop";
const DELETE: &str = "evaluation.delete";
/// A page of a run at work reloads itself after this many seconds.
const RELOAD: u32 = 5;

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(LIST, get(list))
        .route(NEW, get(form).post(prepare))
        .route("/admin/evaluations/{id}", get(run))
        .route("/admin/evaluations/{id}/{operation}", post(change))
}

/// Whether this person may start runs, and may therefore see keys.
fn may_start(admin: &AdminCtx) -> bool {
    !admin.read_only()
        && !admin.bootstrap
        && admin.custom_action_allowed(START)
        && admin.custom_action_allowed("token.issue")
}

fn failed(admin: &AdminCtx, title: &str, e: &KernelError) -> Response {
    let (status, message) = match e {
        KernelError::NotFound { .. } => (StatusCode::NOT_FOUND, "No such evaluation.".into()),
        KernelError::InvalidInput(m) => (StatusCode::UNPROCESSABLE_ENTITY, m.clone()),
        KernelError::Forbidden(m) => (StatusCode::FORBIDDEN, m.clone()),
        _ => {
            tracing::error!("an evaluation request failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Evaluations are unavailable.".into(),
            )
        }
    };
    let body = format!(
        r#"<div class="notice">{}</div><p><a href="{LIST}">back to evaluations</a></p>"#,
        esc(&message)
    );
    private_token_page((status, render(admin, ACTIVE, title, &body)).into_response())
}

fn refused(admin: &AdminCtx, reason: FormRefusal, back: &str) -> (Completion, Response) {
    Completion::Refused(match reason {
        FormRefusal::Csrf => "csrf",
        FormRefusal::TypedMismatch => "confirmation-mismatch",
        FormRefusal::StalePlan => "stale-plan",
        FormRefusal::ReadOnly => "view-only",
    })
    .respond(states::refusal_page(
        admin,
        ACTIVE,
        TITLE,
        reason,
        (back, "back"),
    ))
}

fn denied(denied: Denied) -> KernelError {
    match denied {
        Denied::Unavailable => KernelError::Storage("rights unavailable".into()),
        Denied::Right(reason) => KernelError::Forbidden(reason),
    }
}

fn badge(state: &str) -> String {
    pill(
        state,
        match state {
            "active" | "finished" => Tone::Good,
            "stopped" | "ending" => Tone::Warn,
            _ => Tone::Neutral,
        },
    )
}

async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<ListQuery>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let page = match api::list(&state, &admin.tenant.tenant_id, q).await {
        Ok(page) => page,
        Err(e) => return error_panel(&admin, ACTIVE, TITLE, &e),
    };
    let rows: Vec<Vec<String>> = page
        .evaluations
        .iter()
        .map(|e| {
            vec![
                link(&format!("{LIST}/{}", e.id), &e.id),
                esc(&e.runbook_ref),
                badge(&e.state),
                format!("{} of {}", e.done, e.questions),
                e.passed.to_string(),
                e.failed.to_string(),
                esc(&e.created_by),
                states::timestamp_text(&e.created_at),
            ]
        })
        .collect();
    let table = states::stacked_table(
        &[
            "evaluation",
            "runbook",
            "state",
            "answered",
            "passed",
            "failed",
            "started by",
            "created",
        ],
        &rows,
        &Panel::Empty {
            appears: "No evaluation is stored.",
            creates: "An evaluation appears here after you upload a question file, or run mmctl eval where the keys have to stay outside Server.",
        }
        .render(),
    );
    let older = page.next_before.map_or_else(String::new, |before| {
        format!(
            "<p>{}</p>",
            link(&format!("{LIST}?before={}", urlencode(&before)), "older")
        )
    });
    let button = if may_start(&admin) {
        action(
            &admin,
            format!(r#"<a class="button" href="{NEW}">new evaluation</a>"#),
        )
    } else {
        String::new()
    };
    let body = format!(r#"<div class="card">{table}</div>{older}"#);
    render_with_actions(&admin, ACTIVE, TITLE, &button, &body)
}

async fn form(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(q): Query<HashMap<String, String>>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let book = q.get("runbook").map_or("", String::as_str);
    let fields = format!(
        r#"<label>Runbook version, as name@version <input type="text" name="runbook" value="{}" required></label>
<label>Question file (JSON) <input type="file" name="file" accept="application/json,.json" required></label>
<label>Ask as user ID <input type="text" name="uid" maxlength="256" required></label>
<label>Access level <input type="number" name="access_level" min="0" value="0" required></label>
<label>Compartments, separated by commas <input type="text" name="compartments"></label>
<label>Most model calls for the whole run <input type="number" name="max_calls" min="1" required></label>
<label>Extra model calls for each question <input type="number" name="extra_calls" min="0" value="0" required></label>
<label>Questions asked at the same time <input type="number" name="parallel" min="1" value="1" required></label>
<label><input type="checkbox" name="delete_keys" value="1" checked> Delete the keys when all answers are graded. The scores stay.</label>"#,
        esc(book)
    );
    let form = format!(
        r#"<form class="action" method="post" action="{NEW}" enctype="multipart/form-data">{}{fields}<button type="submit">store the questions</button></form>"#,
        csrf_field(&admin)
    );
    let body = format!(
        r#"<div class="notice"><p>Server stores the questions and the expected answers in its PostgreSQL database. They are therefore also in every backup and standby of that database, and a deletion here does not remove them from older backups.</p>
<p>To keep the expected answers outside Server, run <code>mmctl eval run</code> on your computer. The page of the runbook prepares that command.</p></div>
<div class="card">{}</div>
<p class="muted">The file has the format of <code>mmctl eval</code>. Nothing starts yet: the next page shows the calculated number of model calls. Each question is asked with the access of the user ID, level and compartments above, which needs your right to issue access tokens. Count embedding, reranking and other extra calls, with their retries, as extra calls.</p>
<p><a href="{LIST}">back to evaluations</a></p>"#,
        action(&admin, form)
    );
    render(&admin, ACTIVE, "New evaluation", &body)
}

/// Reads the form. The message names the field and never its content.
fn settings(fields: &BTreeMap<String, &[u8]>) -> Result<Settings, String> {
    let text = |name: &str| {
        fields
            .get(name)
            .and_then(|v| std::str::from_utf8(v).ok())
            .map(str::trim)
            .filter(|v| !v.chars().any(char::is_control))
            .ok_or_else(|| format!("the field {name} is missing or invalid"))
    };
    fn number<T: std::str::FromStr>(name: &str, value: &str) -> Result<T, String> {
        value
            .parse()
            .map_err(|_| format!("the field {name} needs a whole number"))
    }
    let given = |name: &str| match text(name)? {
        "" => Err(format!("the field {name} is empty")),
        value => Ok(value),
    };
    let parallel: i32 = number("parallel", given("parallel")?)?;
    if parallel < 1 {
        return Err("at least one question is asked at a time".into());
    }
    Ok(Settings {
        runbook_ref: given("runbook")?.into(),
        uid: given("uid")?.into(),
        access_level: number("access_level", given("access_level")?)?,
        compartments: text("compartments")?
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(String::from)
            .collect(),
        max_calls: number("max_calls", given("max_calls")?)?,
        extra_calls: number("extra_calls", given("extra_calls")?)?,
        parallel,
        delete_keys: fields.contains_key("delete_keys"),
    })
}

async fn prepare(State(state): State<Arc<AppState>>, headers: HeaderMap, body: Bytes) -> Response {
    let audit = ServerAction::Evaluation(START, None);
    let admin = match console_actions::action_auth(&state, &headers, audit).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let work = async {
        let invalid = |message: &str| {
            let e = KernelError::InvalidInput(message.into());
            Completion::from_error(&e).respond(failed(&admin, "New evaluation", &e))
        };
        let kind = headers
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default();
        let Some(fields) = upload::fields(kind, &body) else {
            return invalid("the form is incomplete");
        };
        let csrf = fields.get("_csrf").copied().unwrap_or_default();
        let csrf = std::str::from_utf8(csrf).unwrap_or_default();
        if let Err(reason) = states::check_tier_a(&admin, csrf) {
            return refused(&admin, reason, NEW);
        }
        let settings = match settings(&fields) {
            Ok(settings) => settings,
            Err(message) => return invalid(&message),
        };
        let Some(file) = fields.get("file") else {
            return invalid("choose a question file");
        };
        let stored = async {
            let starter = starter(&state, &headers, &admin).await?;
            let tenant = &admin.tenant.tenant_id;
            runs::prepare(&state, tenant, &name(&admin), &starter, settings, file).await
        };
        match stored.await {
            Ok(id) => Completion::Ok.respond(Redirect::to(&format!("{LIST}/{id}")).into_response()),
            Err(e) => Completion::from_error(&e).respond(failed(&admin, "New evaluation", &e)),
        }
    };
    private_token_page(console_audit::record_action(&state, &admin, audit, work).await)
}

/// The person behind this request, if they hold both rights now.
async fn starter(
    state: &AppState,
    headers: &HeaderMap,
    admin: &AdminCtx,
) -> munarium_core::Result<Starter> {
    if !may_start(admin) {
        return Err(KernelError::Forbidden(
            "an evaluation needs the rights evaluation.start and token.issue".into(),
        ));
    }
    let starter = Starter::of(state, headers, admin).await.map_err(denied)?;
    starter
        .check(state, &admin.tenant.tenant_id)
        .await
        .map_err(denied)?;
    Ok(starter)
}

/// How a run names who started it.
fn name(admin: &AdminCtx) -> String {
    admin
        .operator
        .as_ref()
        .map_or_else(|| "management credential".into(), |o| o.display.clone())
}

/// What a confirmation is bound to.
fn revision(e: &Evaluation) -> String {
    request_hash(format!("{}/{}/{}/{:?}", e.id, e.state, e.done, e.keys_deleted_at).as_bytes())
}

async fn run(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    uri: Uri,
) -> Response {
    let admin = match admin_auth_for_page(&state, &headers, uri.query()).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let after = match uri.query() {
        // The marker of a page that reloads itself.
        Some("refresh=1") => None,
        Some(_) => match Query::<RowsQuery>::try_from_uri(&uri) {
            Ok(Query(q)) => q.after,
            Err(e) => return e.into_response(),
        },
        None => None,
    };
    let tenant = &admin.tenant.tenant_id;
    let answers = admin.can_read("/admin/sessions/{id}");
    let query = RowsQuery { after, limit: None };
    let found = async {
        let page = api::result(&state, tenant, &id, query, answers).await?;
        let keys = if may_start(&admin) && page.evaluation.keys_deleted_at.is_none() {
            let ordinals: Vec<i32> = page
                .rows
                .iter()
                .filter_map(|r| r["ordinal"].as_i64())
                .filter_map(|n| i32::try_from(n).ok())
                .collect();
            store::keys(runs::pool(&state)?, tenant, &id, &ordinals).await?
        } else {
            vec![]
        };
        Ok((page, keys.into_iter().collect::<HashMap<i32, Value>>()))
    };
    let (page, keys) = match found.await {
        Ok(found) => found,
        Err(e) => return failed(&admin, TITLE, &e),
    };
    let path = format!("{LIST}/{id}");
    let e = &page.evaluation;
    let body = format!(
        r#"<div class="card">{}</div>{}{}{}{}<p><a href="{LIST}">back to evaluations</a></p>"#,
        facts(e),
        controls(&admin, e, &path),
        measures(&page),
        rows(&page, &keys),
        page.next_after.map_or_else(String::new, |n| format!(
            r#"<p><a href="{path}?after={n}">next questions</a></p>"#
        )),
    );
    let reload = (after.is_none() && matches!(e.state.as_str(), "active" | "ending"))
        .then_some((RELOAD, path.as_str()));
    private_token_page(render_refreshing(
        &admin,
        ACTIVE,
        "Evaluation",
        reload,
        &body,
    ))
}

fn facts(e: &Evaluation) -> String {
    let settings = &e.plan["settings"];
    let caller = &settings["caller"];
    let compartments = caller["compartments"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let keys = match &e.keys_deleted_at {
        Some(at) => format!("deleted {}", states::timestamp_text(at)),
        None if e.delete_keys => "stored until all answers are graded".into(),
        None => "stored until you delete them".into(),
    };
    let mut rows = vec![
        ("evaluation", format!("<code>{}</code>", esc(&e.id))),
        ("state", badge(&e.state)),
    ];
    if !e.stop.is_empty() {
        rows.push(("reason", esc(&e.stop)));
    }
    rows.extend([
        (
            "runbook",
            link(
                &format!("/admin/runbooks/{}", urlencode(&e.runbook_ref)),
                &e.runbook_ref,
            ),
        ),
        (
            "questions",
            format!(
                "{} of {} answered, {} passed, {} failed",
                e.done, e.questions, e.passed, e.failed
            ),
        ),
        (
            "model calls",
            format!(
                "up to {}, maximum {}",
                settings["bound"], settings["max_calls"]
            ),
        ),
        ("at the same time", e.parallel.to_string()),
        (
            "asked as",
            format!(
                "{}, access level {}, compartments {}",
                esc(caller["uid"].as_str().unwrap_or_default()),
                caller["access_level"],
                if compartments.is_empty() {
                    "—".into()
                } else {
                    esc(&compartments)
                }
            ),
        ),
        ("started by", esc(&e.created_by)),
        ("created", states::timestamp_text(&e.created_at)),
        ("keys", keys),
    ]);
    kv(&rows)
}

fn controls(admin: &AdminCtx, e: &Evaluation, path: &str) -> String {
    let revision = revision(e);
    let review = |key: &str, operation: &str, button: &str| {
        let confirm_path = format!("{path}/{operation}");
        let review = Review {
            action: key,
            target: &e.id,
            revision: &revision,
            confirm_path: &confirm_path,
            button,
            back: (LIST, "leave it unchanged"),
            fields: "",
        };
        if key == START {
            states::tier_b_review(admin, &review)
        } else {
            states::tier_c_review(admin, &review, "the evaluation ID")
        }
    };
    let at_rest = matches!(e.state.as_str(), "prepared" | "stopped" | "finished");
    let mut out = String::new();
    if may_start(admin) && e.keys_deleted_at.is_none() {
        let calls = &e.plan["settings"]["bound"];
        match e.state.as_str() {
            "prepared" => out.push_str(&format!(
                "<h2>Start</h2><p>This run makes up to {calls} model calls. Server checks your rights again before each question. If you lose one of them, the run stops.</p>{}",
                review(START, "start", "start the evaluation")
            )),
            "stopped" => out.push_str(&format!(
                "<h2>Continue</h2><p>The remaining questions are asked in your name. A question that was sent before is not asked again.</p>{}",
                review(START, "start", "continue the evaluation")
            )),
            _ => {}
        }
    }
    if e.state == "active" && admin.custom_action_allowed(STOP) && !admin.read_only() {
        out.push_str(
            "<h2>Stop</h2><p>Questions that were sent finish. You can continue later.</p>",
        );
        out.push_str(&states::tier_a_form(
            admin,
            &format!("{path}/stop"),
            "stop the evaluation",
            &format!("stop evaluation {}", e.id),
            &[],
        ));
    }
    if at_rest && admin.custom_action_allowed(DELETE) && !admin.read_only() {
        let mut forms = String::new();
        if e.keys_deleted_at.is_none() && e.state != "prepared" {
            forms.push_str(&format!(
                "<h3>Keys</h3><p>The questions, answers and scores stay. A stopped run ends.</p>{}",
                review(DELETE, "delete-keys", "delete the keys")
            ));
        }
        forms.push_str(&format!(
            "<h3>Evaluation</h3><p>This deletes the questions, keys and scores. The sessions with the answers stay under their own retention.</p>{}",
            review(DELETE, "delete", "delete the evaluation")
        ));
        out.push_str(&format!(
            "<details><summary>Delete</summary>{forms}</details>"
        ));
    }
    out
}

const MEASURES: [(&str, &str); 8] = [
    ("answer_correctness", "answers that match an exact answer"),
    ("correct_refusals", "correct refusals"),
    ("supported_statements", "supported statements"),
    (
        "reference_resolution",
        "references that name a served source",
    ),
    ("unsupported_numbers", "answers with an unsupported number"),
    ("citation_accuracy", "citation accuracy"),
    ("latency", "questions with a measured time"),
    ("tokens", "tokens of the answers with known usage"),
];

fn measures(page: &EvaluationResult) -> String {
    let Some(result) = &page.result else {
        return String::new();
    };
    let rows: Vec<Vec<String>> = MEASURES
        .iter()
        .map(|(key, label)| {
            let m = &result["measures"][key];
            let left_out = m["unmeasured"].as_array().map_or(0, Vec::len);
            let value = match (&m["numerator"], m["denominator"].as_u64()) {
                (Value::Null, _) | (_, None | Some(0)) => "not measured".into(),
                (n, Some(d)) => format!("{n} of {d}"),
            };
            vec![(*label).into(), value, left_out.to_string()]
        })
        .collect();
    let latency = &result["measures"]["latency"]["distribution"];
    let time = if latency["count"].as_u64().unwrap_or(0) > 0 {
        format!(
            "<p>Half of the answers took at most {} ms, and 95 % at most {} ms.</p>",
            latency["p50_ms"], latency["p95_ms"]
        )
    } else {
        String::new()
    };
    let valid = if result["valid_frozen"] == true {
        pill("valid", Tone::Good)
    } else {
        format!(
            "{} The questions did not all run against the same frozen state, or not all of them have an outcome. Do not compare this result.",
            pill("not valid", Tone::Bad)
        )
    };
    let small = if result["small_set"] == true {
        "<p>Fewer than 30 questions: one answer changes the figures a lot.</p>"
    } else {
        ""
    };
    format!(
        r#"<h2>Result</h2><div class="card"><p>{valid}</p>{small}{}{time}<p class="muted">The checks compare text and source names. They do not judge the meaning of an answer.</p></div>"#,
        states::stacked_table(&["measure", "value", "questions left out"], &rows, "")
    )
}

fn rows(page: &EvaluationResult, keys: &HashMap<i32, Value>) -> String {
    let list = |v: &Value| {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(esc)
            .collect::<Vec<_>>()
            .join("<br>")
    };
    let cells = page
        .rows
        .iter()
        .map(|r| {
            let score = &r["score"];
            let outcome = match score["outcome"].as_str() {
                Some("passed") => pill("passed", Tone::Good),
                Some("failed") => pill("failed", Tone::Bad),
                _ => pill(
                    match r["state"].as_str() {
                        Some("done") => "not graded",
                        Some("asked") => "asked",
                        _ => "waiting",
                    },
                    Tone::Neutral,
                ),
            };
            let checks = ["evidence_checks", "answer_checks"]
                .iter()
                .flat_map(|name| score[name].as_array().into_iter().flatten())
                .filter(|c| c[1] != true)
                .filter_map(|c| c[2].as_str())
                .map(esc)
                .collect::<Vec<_>>()
                .join("<br>");
            let reason = esc(r["reason"].as_str().unwrap_or_default());
            let mut answer = match r["answer"].as_str() {
                Some(text) => format!(
                    "<details><summary>answer</summary>{}</details>",
                    super::pre(text)
                ),
                None => esc(r["withheld"].as_str().unwrap_or("—")),
            };
            if let Some(session) = r["session_id"].as_str() {
                answer.push_str(&link(
                    &format!("/admin/sessions/{}", urlencode(session)),
                    "session",
                ));
            }
            let sources = r["evidence"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|h| h["source_path"].as_str())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .map(esc)
                .collect::<Vec<_>>()
                .join("<br>");
            let key = r["ordinal"]
                .as_i64()
                .and_then(|n| i32::try_from(n).ok())
                .and_then(|n| keys.get(&n));
            let expected = match key {
                None => "—".into(),
                Some(key) if key["expert"] == true => "expert grade".into(),
                Some(key) => (key["expect"]["insufficient"] == true)
                    .then(|| "refusal".to_owned())
                    .into_iter()
                    .chain(
                        ["exact_answers", "cite_any", "cite_all", "must_not_cite"]
                            .iter()
                            .filter(|name| key["expect"][**name].is_array())
                            .map(|name| {
                                let values = list(&key["expect"][*name]);
                                format!("<strong>{name}</strong><br>{values}")
                            }),
                    )
                    .collect::<Vec<_>>()
                    .join("<br>"),
            };
            vec![
                esc(r["id"].as_str().unwrap_or_default()),
                esc(r["ask"].as_str().unwrap_or_default()),
                outcome,
                if checks.is_empty() {
                    reason
                } else {
                    format!("{reason}<br>{checks}")
                },
                answer,
                if sources.is_empty() {
                    "—".into()
                } else {
                    sources
                },
                expected,
            ]
        })
        .collect::<Vec<_>>();
    format!(
        r#"<h2>Questions</h2><div class="card">{}</div>"#,
        states::stacked_table(
            &[
                "ID",
                "question",
                "outcome",
                "reason",
                "answer",
                "served sources",
                "expected",
            ],
            &cells,
            r#"<div class="empty">no more questions</div>"#,
        )
    )
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Confirm {
    _csrf: String,
    plan: String,
    confirm: String,
}

async fn change(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((id, operation)): Path<(String, String)>,
    form: Result<Form<Confirm>, axum::extract::rejection::FormRejection>,
) -> Response {
    let key = match operation.as_str() {
        "start" => START,
        "stop" => STOP,
        "delete" | "delete-keys" => DELETE,
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    let audit = ServerAction::Evaluation(key, Some(&id));
    let admin = match console_actions::action_auth(&state, &headers, audit).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let path = format!("{LIST}/{}", urlencode(&id));
    let work = async {
        let failed =
            |e: KernelError| Completion::from_error(&e).respond(failed(&admin, "Evaluation", &e));
        let Ok(Form(f)) = form else {
            return failed(KernelError::InvalidInput("the form is incomplete".into()));
        };
        let tenant = &admin.tenant.tenant_id;
        let pool = match runs::pool(&state) {
            Ok(pool) => pool,
            Err(e) => return failed(e),
        };
        let current = match store::run(pool, tenant, &id).await {
            Ok(run) => Evaluation::from(run),
            Err(e) => return failed(e),
        };
        let revision = revision(&current);
        let checked = match key {
            STOP => states::check_tier_a(&admin, &f._csrf),
            START => states::check_tier_b(&admin, &f._csrf, key, &id, &revision, &f.plan),
            _ => states::check_tier_c(&admin, &f._csrf, key, &id, &revision, &f.plan, &f.confirm),
        };
        if let Err(reason) = checked {
            return refused(&admin, reason, &path);
        }
        let changed = match operation.as_str() {
            "start" => match starter(&state, &headers, &admin).await {
                Ok(starter) => runs::start(&state, tenant, &id, &name(&admin), &starter)
                    .await
                    .map(|()| true),
                Err(e) => Err(e),
            },
            "stop" => store::stop(pool, tenant, &id, "stopped by an operator", false).await,
            "delete-keys" => store::delete_keys(pool, tenant, &id).await,
            _ => store::delete(pool, tenant, &id).await,
        };
        match changed {
            Ok(true) => {
                let next = if operation == "delete" { LIST } else { &path };
                Completion::Ok.respond(Redirect::to(next).into_response())
            }
            Ok(false) => refused(&admin, FormRefusal::StalePlan, &path),
            Err(e) => failed(e),
        }
    };
    private_token_page(console_audit::record_action(&state, &admin, audit, work).await)
}

#[cfg(test)]
pub(crate) use upload::encode;
