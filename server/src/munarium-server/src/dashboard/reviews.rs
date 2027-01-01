// SPDX-License-Identifier: Apache-2.0
//! The console uses the same subject selection and transitions as the API.
use super::{
    action, admin_auth, console_actions, csrf_field,
    inventory::urlencode,
    notice, render,
    states::{self, FormRefusal, Panel, Review},
    AdminCtx,
};
use crate::{
    certified::{self, AnswerPageQuery, Decision},
    charts::esc,
    console_audit::{self, Completion, ServerAction},
    curation::review::{self, Filters, HistoryQuery, ReviewChange, Reviewer},
    state::{request_hash, AppState},
};
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Form, Router,
};
use munarium_core::KernelError;
use serde::Deserialize;
use std::sync::Arc;

const LIST: &str = "/admin/reviews";
const TITLE: &str = "Review queue";
const ACTIVE: &str = "review queue";
const ACTION: &str = "review.change";

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(LIST, get(page))
        .route("/admin/reviews/{id}", get(item).post(change))
}

fn who(admin: &AdminCtx, name: &str) -> Reviewer {
    let operator = admin.operator.as_ref();
    Reviewer::operator(
        &admin.tenant.tenant_id,
        operator.map_or(name, |o| &o.subject),
        operator.map(|o| o.issuer.clone()),
        admin.read_only(),
    )
}

fn error(admin: &AdminCtx, e: &KernelError) -> Response {
    let (status, message) = match e {
        KernelError::NotFound { .. } => (StatusCode::NOT_FOUND, "Review item unavailable."),
        KernelError::Forbidden(_) => (
            StatusCode::FORBIDDEN,
            "This reviewer cannot perform that action.",
        ),
        KernelError::HeadConflict { .. } => (
            StatusCode::CONFLICT,
            "The item changed. Reload it to review the latest state.",
        ),
        KernelError::InvalidInput(_) | KernelError::IdempotencyMismatch => (
            StatusCode::UNPROCESSABLE_ENTITY,
            "Check the review filters, assignment, decision and link.",
        ),
        _ => {
            tracing::error!("review request failed");
            (
                StatusCode::SERVICE_UNAVAILABLE,
                "Review records are unavailable.",
            )
        }
    };
    (status, notice(admin, ACTIVE, TITLE, message)).into_response()
}

async fn page(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(mut f): Query<Filters>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    if admin.tenant.disabled_mode {
        return StatusCode::FORBIDDEN.into_response();
    }
    // Browsers submit blank controls on the GET form.
    for value in [&mut f.kind, &mut f.collection, &mut f.assignee] {
        if value.as_deref() == Some("") {
            *value = None;
        }
    }
    let result = match review::list(&state, &who(&admin, "console"), f.clone()).await {
        Ok(p) => p,
        Err(e) => return error(&admin, &e),
    };
    let mut body = String::from(
        r#"<p>Take an item to review it. A decision records your conclusion and leaves the source unchanged.</p>
    <p><a href="/admin/reviews">Open</a> · <a href="/admin/reviews?state=decided">Decided</a> · <a href="/admin/reviews?state=ended">Ended</a></p>"#,
    );
    let choices = |values: &[&str], current: &str| {
        values
            .iter()
            .map(|&value| {
                let selected = if value == current { " selected" } else { "" };
                let label = if value.is_empty() { "Any kind" } else { value };
                format!(r#"<option value="{value}"{selected}>{label}</option>"#)
            })
            .collect::<String>()
    };
    body.push_str(&format!(
        r#"<form method="get" action="{LIST}">
        <label>Kind <select name="kind">{}</select></label>
        <label>State <select name="state">{}</select></label>
        <label>Collection ID <input name="collection" value="{}"></label>
        <label>Assignee <input name="assignee" value="{}"></label>
        <button type="submit">Filter</button></form>"#,
        choices(
            &[
                "",
                "certification",
                "dispute",
                "finding",
                "flag",
                "proposal"
            ],
            f.kind.as_deref().unwrap_or("")
        ),
        choices(
            &["open", "unassigned", "assigned", "decided", "ended", "all"],
            f.state.as_deref().unwrap_or("open")
        ),
        esc(f.collection.as_deref().unwrap_or_default()),
        esc(f.assignee.as_deref().unwrap_or_default()),
    ));
    if result.items.is_empty() {
        body.push_str(
            &Panel::Empty {
                appears: "No items match this view.",
                creates:
                    "Disputes, findings, proposals and answer flags appear here when recorded.",
            }
            .render(),
        );
    } else {
        let mut rows = String::from("<ul>");
        for item in result.items {
            rows.push_str(&format!(
                r#"<li><a href="{LIST}/{}">{}</a> · {} · {}{}</li>"#,
                urlencode(&item.id),
                esc(&item.id),
                esc(&item.state),
                esc(item.assignee.as_deref().unwrap_or("no assignee")),
                item.ended_by
                    .map(|s| format!(" · {}", esc(&s)))
                    .unwrap_or_default()
            ));
        }
        rows.push_str("</ul>");
        body.push_str(&Panel::Ok(rows).render());
    }
    if let Some(cursor) = result.next_cursor {
        let mut link = format!("{LIST}?cursor={}", urlencode(&cursor));
        for (name, value) in [
            ("state", f.state),
            ("collection", f.collection),
            ("assignee", f.assignee),
            ("kind", f.kind),
            ("limit", f.limit.map(|n| n.to_string())),
        ] {
            if let Some(value) = value {
                link.push_str(&format!("&{name}={}", urlencode(&value)))
            }
        }
        body.push_str(&format!(r#"<p><a href="{}">Next page</a></p>"#, esc(&link)));
    }
    if state.pg_pool().is_some() {
        match answers(&state, &admin, None).await {
            Ok(list) => body.push_str(&list),
            Err(e) => return error(&admin, &e),
        }
    }
    render(&admin, ACTIVE, TITLE, &body)
}

async fn answers(
    state: &AppState,
    admin: &AdminCtx,
    after: Option<i64>,
) -> Result<String, KernelError> {
    let rows = certified::page(
        state,
        &who(admin, "console"),
        AnswerPageQuery { after, limit: None },
    )
    .await?;
    let mut body = String::from("<h2>Certified answers</h2>");
    if rows.items.is_empty() {
        body.push_str("<p>No answers are available for review.</p>");
    } else {
        body.push_str("<ul>");
        for row in rows.items {
            body.push_str(&format!(
                r#"<li><a href="{LIST}/answer-{}">Answer {}</a> · {} · asked by {}</li>"#,
                row.id,
                row.id,
                esc(&row.state),
                esc(&row.author)
            ));
        }
        body.push_str("</ul>");
    }
    if let Some(id) = rows.next_after {
        body.push_str(&format!(
            r#"<a href="{LIST}/answers-{id}">More answers</a>"#
        ));
    }
    Ok(body)
}

async fn answer_detail(state: &AppState, admin: &AdminCtx, id: i64) -> Response {
    let review = match certified::review(state, &who(admin, "console"), id, Decision::Read).await {
        Ok(r) => r,
        Err(e) => return error(admin, &e),
    };
    let mut body = format!(
        r#"<a href="{LIST}">Review queue</a><h2>Answer {id}</h2><p>Asked by {} · {}</p>"#,
        esc(&review.author),
        esc(&review.state)
    );
    if let Some(question) = &review.question {
        body.push_str(&format!("<h3>{}</h3>", esc(question)));
    }
    if let Some(answer) = &review.answer {
        let text = answer["completion"]["text"]
            .as_str()
            .or_else(|| answer["content"]["answer"].as_str())
            .unwrap_or_default();
        body.push_str(&format!("<p>{}</p><details><summary>Evidence and original reply</summary><pre>{}</pre></details>",esc(text),esc(&format!("{answer:#}"))));
    }
    if let Some(reason) = &review.reason {
        body.push_str(&format!("<p>Review reason · {}</p>", esc(reason)));
    }
    if let Some(reason) = &review.withdrawal {
        body.push_str(&format!("<p>Withdrawal reason · {}</p>", esc(reason)));
    }
    for row in &review.history {
        body.push_str(&format!(
            "<p>{} · {} · {}</p>",
            esc(row["at"].as_str().unwrap_or_default()),
            esc(row["actor"].as_str().unwrap_or_default()),
            esc(row["action"].as_str().unwrap_or_default())
        ));
    }
    if let Some(verb) = match review.state.as_str() {
        "candidate" => Some("certify"),
        "certified" => Some("withdraw"),
        _ => None,
    } {
        let name = if admin.operator.is_none() {
            r#"<label>Your name (asserted) <input name="name" maxlength="256" required></label>"#
        } else {
            ""
        };
        let label = if verb == "certify" {
            "Certify answer"
        } else {
            "Withdraw certification"
        };
        body.push_str(&action(admin,format!(r#"<form class="action" method="post" action="{LIST}/answer-{id}">{}{name}
          <input type="hidden" name="action" value="{verb}">
          <label>Reason <textarea name="reason" required></textarea></label><button type="submit">{label}</button></form>"#,csrf_field(admin))));
    }
    render(admin, ACTIVE, "Answer review", &Panel::Ok(body).render())
}

async fn item(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Query(q): Query<HistoryQuery>,
) -> Response {
    let admin = match admin_auth(&state, &headers).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    if admin.tenant.disabled_mode {
        return StatusCode::FORBIDDEN.into_response();
    }
    if let Some(key) = id
        .strip_prefix("answer-")
        .and_then(|v| v.parse::<i64>().ok())
    {
        return answer_detail(&state, &admin, key).await;
    }
    if let Some(after) = id
        .strip_prefix("answers-")
        .and_then(|v| v.parse::<i64>().ok())
    {
        return match answers(&state, &admin, Some(after)).await {
            Ok(body) => render(&admin, ACTIVE, TITLE, &body),
            Err(e) => error(&admin, &e),
        };
    }
    let d = match review::detail(&state, &who(&admin, "console"), &id, q.before).await {
        Ok(d) => d,
        Err(e) => return error(&admin, &e),
    };
    let i = &d.item;
    let path = format!("{LIST}/{}", urlencode(&id));
    let mut body = format!(
        r#"<p><a href="{LIST}">Review queue</a></p><h2>{}</h2><p>{} · {} · revision {}</p>"#,
        esc(&id),
        esc(&i.state),
        esc(i.assignee.as_deref().unwrap_or("no assignee")),
        i.head
    );
    if let Some(end) = &i.ended_by {
        body.push_str(&format!("<p>Subject {}</p>", esc(end)))
    }
    if let Some(author) = &i.author {
        body.push_str(&format!("<p>Submitted by {}</p>", esc(author)));
    } else {
        body.push_str("<p>Author unknown. Separation was not checked.</p>")
    }
    if let Some(subject) = d.subject {
        body.push_str(&format!(
            "<h2>Subject</h2><pre>{}</pre>",
            esc(&format!("{subject:#}"))
        ));
    }
    body.push_str("<h2>History</h2><ol>");
    for a in d.history {
        body.push_str(&format!(
            "<li>{} · {}{} · {} {} · {}{}{}{} </li>",
            esc(&a.at),
            esc(&a.actor),
            if a.asserted { " (asserted)" } else { "" },
            esc(&a.input.action),
            esc(a.input.decision.as_deref().unwrap_or("")),
            esc(a.input.reason.as_deref().unwrap_or("")),
            if a.input.action == "decide" && !a.separation_checked {
                " · separation not checked"
            } else {
                ""
            },
            a.input
                .superseding_claim
                .map(|s| format!(" · claim {}", esc(&s)))
                .unwrap_or_default(),
            a.input
                .vocabulary_revision
                .map(|n| format!(" · vocabulary revision {n}"))
                .unwrap_or_default()
        ));
    }
    body.push_str("</ol>");
    if let Some(before) = d.next_before {
        body.push_str(&format!(
            r#"<a href="{path}?before={before}">Earlier actions</a>"#
        ))
    }
    let options = match i.state.as_str() {
        "unassigned" => vec!["assign"],
        "assigned" => vec!["release", "decide"],
        "decided" => vec!["reopen"],
        _ if i.ended_by.as_deref() == Some("superseded") && i.assignee.is_some() => vec!["decide"],
        _ => vec![],
    };
    if !options.is_empty() {
        let mut fields = String::new();
        if admin.operator.is_none() {
            fields.push_str(r#"<label>Your name (asserted) <input name="name" maxlength="256" required></label>"#)
        }
        if options.contains(&"decide") {
            let (decision, link) = match i.kind.as_str() {
                "dispute" => (
                    "resolve",
                    r#"<label>Superseding claim ID <input name="claim"></label>"#,
                ),
                "proposal" => (
                    "accept",
                    r#"<label>Vocabulary revision <input name="revision" type="number" min="1"></label>"#,
                ),
                "finding" | "certification" => ("acknowledge", ""),
                _ => ("confirm", ""),
            };
            fields.push_str(&format!(r#"<label>Decision (only when deciding) <select name="decision"><option value="">No decision</option><option>{decision}</option><option>dismiss</option></select></label>{link}"#));
        }
        let buttons = options
            .iter()
            .map(|v| {
                format!(r#"<button type="submit" name="action" value="{v}">Review {v}</button>"#)
            })
            .collect::<String>();
        let form = format!(
            r#"<form class="action" method="post" action="{path}">{}
            <input type="hidden" name="head" value="{}">
            <input type="hidden" name="key" value="{}">{fields}
            <label>Reason <textarea name="reason"></textarea></label>{buttons}</form>"#,
            csrf_field(&admin),
            i.head,
            uuid::Uuid::new_v4()
        );
        body.push_str(&action(&admin, form));
    }
    render(&admin, ACTIVE, "Review item", &Panel::Ok(body).render())
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Input {
    _csrf: String,
    head: i64,
    key: String,
    name: String,
    action: String,
    decision: String,
    reason: String,
    claim: String,
    revision: String,
    plan: Option<String>,
    confirm: String,
}

async fn change(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    form: Result<Form<Input>, axum::extract::rejection::FormRejection>,
) -> Response {
    let audit = ServerAction::Review(&id);
    let admin = match console_actions::action_auth(&state, &headers, audit).await {
        Ok(a) => a,
        Err(r) => return r,
    };
    let run = async {
        let refuse = |reason| {
            Completion::Refused(match reason {
                FormRefusal::Csrf => "csrf",
                FormRefusal::TypedMismatch => "confirmation-mismatch",
                FormRefusal::StalePlan => "stale-plan",
                FormRefusal::ReadOnly => "view-only",
            })
            .respond(states::refusal_page(
                &admin,
                ACTIVE,
                TITLE,
                reason,
                (LIST, "Review queue"),
            ))
        };
        let failed = |e: KernelError| Completion::from_error(&e).respond(error(&admin, &e));
        if admin.tenant.disabled_mode {
            return failed(KernelError::Forbidden("authentication required".into()));
        }
        if admin.read_only() {
            return refuse(FormRefusal::ReadOnly);
        }
        let Ok(Form(f)) = form else {
            return failed(KernelError::InvalidInput("invalid review form".into()));
        };
        if let Err(e) = states::check_tier_a(&admin, &f._csrf) {
            return refuse(e);
        }
        let r = who(&admin, f.name.trim());
        if r.access.uid.is_empty()
            || r.access.uid == "anonymous"
            || r.access.uid.len() > 256
            || r.access.uid.contains('\0')
        {
            return failed(KernelError::InvalidInput(
                "a reviewer name is required".into(),
            ));
        }
        if let Some(key) = id
            .strip_prefix("answer-")
            .and_then(|v| v.parse::<i64>().ok())
        {
            let current = match certified::review(&state, &r, key, Decision::Read).await {
                Ok(row) => row,
                Err(e) => return failed(e),
            };
            let decision = match (current.state.as_str(), f.action.as_str()) {
                ("candidate", "certify") => Decision::Certify(f.reason.clone()),
                ("certified", "withdraw") => Decision::Withdraw(f.reason.clone()),
                _ => return refuse(FormRefusal::StalePlan),
            };
            let path = format!("{LIST}/answer-{key}");
            let digest = request_hash(
                serde_json::json!([
                    key,
                    current.state,
                    r.access.uid,
                    r.issuer,
                    f.reason,
                    f.action
                ])
                .to_string()
                .as_bytes(),
            );
            if let Some(plan) = f.plan {
                if let Err(reason) =
                    states::check_tier_c(&admin, &f._csrf, ACTION, &id, &digest, &plan, &f.confirm)
                {
                    return refuse(reason);
                }
                if let Err(e) = certified::review(&state, &r, key, decision).await {
                    return failed(e);
                }
                return Completion::Ok.respond(render(
                    &admin,
                    ACTIVE,
                    "Answer review recorded",
                    &format!(r#"<a href="{path}">Return to answer {key}</a>"#),
                ));
            }
            let fields = format!(
                r#"<input type="hidden" name="name" value="{}"><input type="hidden" name="action" value="{}"><input type="hidden" name="reason" value="{}">"#,
                esc(&f.name),
                esc(&f.action),
                esc(&f.reason)
            );
            let confirm = states::tier_c_review(
                &admin,
                &Review {
                    action: ACTION,
                    target: &id,
                    revision: &digest,
                    confirm_path: &path,
                    button: "Record answer review",
                    back: (&path, "back to answer"),
                    fields: &fields,
                },
                "the answer ID",
            );
            return Completion::Ok.respond(render(
                &admin,
                ACTIVE,
                "Confirm answer review",
                &format!(
                    "<p>{} {} as {}.</p><p>{}</p>{confirm}",
                    esc(&f.action),
                    esc(&id),
                    esc(&r.access.uid),
                    esc(&f.reason)
                ),
            ));
        }
        let optional = |s: &str| (!s.is_empty()).then(|| s.to_owned());
        let revision = match optional(&f.revision).map(|n| n.parse()).transpose() {
            Ok(v) => v,
            Err(_) => return failed(KernelError::InvalidInput("invalid revision".into())),
        };
        let input = ReviewChange {
            action: f.action.clone(),
            expected_head: f.head,
            decision: optional(&f.decision),
            reason: optional(&f.reason),
            superseding_claim: optional(&f.claim),
            vocabulary_revision: revision,
        };
        let current = match review::detail(&state, &r, &id, None).await {
            Ok(d) => d,
            Err(e) => return failed(e),
        };
        if current.item.head != f.head {
            return refuse(FormRefusal::StalePlan);
        }
        let path = format!("{LIST}/{}", urlencode(&id));
        let summary = serde_json::json!({"reviewer":r.access.uid,"asserted":r.asserted,"item":current.item,"change":input});
        let digest = request_hash(serde_json::json!([summary, f.key]).to_string().as_bytes());
        if let Some(plan) = f.plan {
            if let Err(reason) =
                states::check_tier_c(&admin, &f._csrf, ACTION, &id, &digest, &plan, &f.confirm)
            {
                return refuse(reason);
            }
            let saved = match review::apply(&state, &r, &id, &f.key, input).await {
                Ok(a) => a,
                Err(e) => return failed(e),
            };
            let result = states::complete_result(
                &format!("POST /v1/reviews/{id}"),
                states::Cli::Mmctl,
                None,
                "Use the review API.",
                Some(&serde_json::json!(saved)),
            );
            return Completion::Ok.respond(render(
                &admin,
                ACTIVE,
                "Review recorded",
                &format!(r#"<p><a href="{path}">Return to the item</a></p>{result}"#),
            ));
        }
        let fields = [
            ("name", f.name),
            ("key", f.key),
            ("head", f.head.to_string()),
            ("action", f.action),
            ("decision", f.decision),
            ("reason", f.reason),
            ("claim", f.claim),
            ("revision", f.revision),
        ]
        .into_iter()
        .map(|(name, value)| {
            format!(
                r#"<input type="hidden" name="{name}" value="{}">"#,
                esc(&value)
            )
        })
        .collect::<String>();
        let confirm = states::tier_c_review(
            &admin,
            &Review {
                action: ACTION,
                target: &id,
                revision: &digest,
                confirm_path: &path,
                button: "Record action",
                back: (&path, "back to item"),
                fields: &fields,
            },
            "the review item ID",
        );
        Completion::Ok.respond(render(
            &admin,
            ACTIVE,
            "Confirm review action",
            &format!("<pre>{}</pre>{confirm}", esc(&format!("{summary:#}"))),
        ))
    };
    console_audit::record_action(&state, &admin, audit, run).await
}
