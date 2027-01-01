// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::{error::ApiError, middleware::Uid, rest::ProblemJson};
use axum::{
    extract::{Path, Query, State},
    http::HeaderMap,
    Extension, Json,
};
use std::sync::Arc;
use utoipa::ToSchema;

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CertifiedSetting {
    pub enabled: bool,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct CertifyAnswer {
    pub id: i64,
    pub reason: String,
}

#[derive(Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub(crate) struct WithdrawAnswer {
    pub reason: String,
}

#[derive(Default, Deserialize, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub(crate) struct AnswerPageQuery {
    pub after: Option<i64>,
    pub limit: Option<usize>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct AnswerReview {
    pub id: i64,
    pub author: String,
    pub state: String,
    pub collections: Vec<String>,
    pub created_at: String,
    pub reviewer: Option<String>,
    pub reviewed_at: Option<String>,
    pub ended_at: Option<String>,
    pub question: Option<String>,
    #[schema(value_type=Option<Object>)]
    pub answer: Option<Value>,
    pub reason: Option<String>,
    pub withdrawal: Option<String>,
    #[schema(value_type=Vec<Object>)]
    pub history: Vec<Value>,
}
#[derive(Serialize, ToSchema)]
pub(crate) struct AnswerPage {
    pub items: Vec<AnswerReview>,
    pub next_after: Option<i64>,
}

fn actor(r: &Reviewer) -> &'static str {
    if r.asserted {
        "asserted"
    } else if r.issuer.is_some() {
        "console"
    } else {
        "capability"
    }
}
async fn audit(tx: &mut Tx<'_>, r: &Reviewer, id: Option<i64>, action: &str) -> Result<()> {
    sqlx::query("INSERT INTO certified_answer_events(tenant_id,answer_id,actor,actor_kind,action) VALUES($1,$2,$3,$4,$5)")
        .bind(&r.access.tenant_id).bind(id).bind(&r.access.uid).bind(actor(r)).bind(action)
        .execute(&mut **tx).await.map_err(database)?;
    Ok(())
}
impl Record {
    pub(super) async fn for_update(tx: &mut Tx<'_>, tenant: &str, id: i64) -> Result<Self> {
        sqlx::query_as::<_, Self>(
            "WITH candidate AS MATERIALIZED (
                SELECT id, pg_advisory_xact_lock(
                    hashtextextended('certified-answer/' || tenant_id || '/' || id, 0)),
                    (SELECT set_config(name, least(nullif(setting::int, 0), 2000)::text, true)
                     FROM pg_settings WHERE name='idle_in_transaction_session_timeout')
                FROM certified_answers WHERE tenant_id=$1 AND id=$2
            )
            SELECT a.* FROM certified_answers a JOIN candidate USING (id)
            WHERE a.tenant_id=$1 FOR UPDATE OF a",
        )
        .bind(tenant)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(database)?
        .ok_or_else(missing)
    }

    fn summary(self) -> AnswerReview {
        AnswerReview {
            id: self.id,
            author: self.author,
            state: self.state,
            collections: self.collections,
            created_at: self.created_at.to_rfc3339(),
            reviewer: self.reviewer,
            reviewed_at: self.reviewed_at.map(|v| v.to_rfc3339()),
            ended_at: self.ended_at.map(|v| v.to_rfc3339()),
            question: None,
            answer: None,
            reason: None,
            withdrawal: None,
            history: vec![],
        }
    }
}

fn page_limit(q: &AnswerPageQuery) -> Result<usize> {
    let limit = q
        .limit
        .unwrap_or(Limit::ReviewPage.default_value() as usize);
    if q.after.is_some_and(|id| id < 0) {
        return Err(invalid("invalid answer page"));
    }
    Limit::ReviewPage
        .check(limit as u64)
        .map_err(KernelError::InvalidInput)?;
    Ok(limit)
}

pub(crate) async fn page(state: &AppState, r: &Reviewer, q: AnswerPageQuery) -> Result<AnswerPage> {
    let limit = page_limit(&q)?;
    let mut tx = begin(state).await?;
    let a = &r.access;
    application(state, &mut tx, a).await?;
    // Apply all reviewer visibility constraints before the extra cursor row.
    let rows=sqlx::query_as::<_,Record>("SELECT id,author,session_id,runbook_ref,collections,claim_ids,
        state,NULL::jsonb AS contents,reviewer,reviewed_at,created_at,ended_at
        FROM certified_answers z WHERE tenant_id=$1 AND id>$2
        AND (reviewed_at IS NOT NULL OR state='candidate')
        AND ($3 OR cardinality(claim_ids)=0)
        AND (runbook_ref IS NULL OR $4::text[] IS NULL OR split_part(runbook_ref,'@',1)=ANY($4))
        AND NOT EXISTS(SELECT FROM unnest(z.collections) x(id)
            WHERE NOT EXISTS(SELECT FROM collections c WHERE c.tenant_id=$1 AND c.id=x.id AND c.status='active'
                AND c.access_level<=$5 AND ($3 OR c.compartments <@ $6::text[])))
        ORDER BY id LIMIT $7")
        .bind(&a.tenant_id).bind(q.after.unwrap_or_default()).bind(a.all_compartments)
        .bind(&a.runbooks).bind(a.level).bind(&a.compartments).bind((limit+1) as i64)
        .fetch_all(&mut *tx).await.map_err(database)?;
    let mut items = rows.into_iter().map(Record::summary).collect::<Vec<_>>();
    let next_after = if items.len() > limit {
        items.truncate(limit);
        items.last().map(|r| r.id)
    } else {
        None
    };
    audit(&mut tx, r, None, "list").await?;
    tx.commit().await.map_err(database)?;
    Ok(AnswerPage { items, next_after })
}

pub(crate) enum Decision {
    Read,
    Certify(String),
    Withdraw(String),
}
fn check_contents(contents: &Value) -> Result<()> {
    Limit::CertifiedBytes
        .check(contents.to_string().len() as u64)
        .map_err(KernelError::InvalidInput)
}

fn check_decision(r: &Reviewer, decision: &Decision) -> Result<()> {
    if let Decision::Certify(reason) | Decision::Withdraw(reason) = decision {
        if r.view_only {
            return Err(KernelError::Forbidden("view only".into()));
        }
        if reason.trim().is_empty() || reason.contains('\0') {
            return Err(invalid(
                "a nonempty review reason within the byte limit is required",
            ));
        }
        Limit::ReviewReason
            .check(reason.len() as u64)
            .map_err(KernelError::InvalidInput)?;
    }
    Ok(())
}

pub(crate) async fn review(
    state: &AppState,
    r: &Reviewer,
    id: i64,
    decision: Decision,
) -> Result<AnswerReview> {
    let a = &r.access;
    let tenant = &a.tenant_id;
    check_decision(r, &decision)?;
    let mut tx = begin(state).await?;
    let mut record = Record::for_update(&mut tx, tenant, id).await?;
    if !record.visible(&mut tx, a).await? {
        return Err(missing());
    }
    if !a.jti.is_empty() {
        application(state, &mut tx, a).await?;
    }
    let mut body = record.checked_for_update(&mut tx, state, a).await?;
    let is_certify = matches!(decision, Decision::Certify(_));
    let action = match decision {
        Decision::Read => "read",
        Decision::Certify(reason) | Decision::Withdraw(reason) => {
            if a.uid == record.author {
                return Err(KernelError::Forbidden(
                    "a reviewer cannot certify or withdraw their own question".into(),
                ));
            }
            let Some(contents) = body.as_mut() else {
                tx.commit().await.map_err(database)?;
                return Err(missing());
            };
            let certify = matches!(record.state.as_str(), "candidate");
            if certify != is_certify || (!certify && record.state != "certified") {
                return Err(KernelError::HeadConflict {
                    expected: if is_certify { 0 } else { 1 },
                    actual: if record.state == "candidate" { 0 } else { 1 },
                });
            }
            if certify {
                contents.reason = Some(reason)
            } else {
                contents.withdrawal = Some(reason)
            }
            let encoded = json!(contents);
            check_contents(&encoded)?;
            record = sqlx::query_as::<_, Record>(
                "UPDATE certified_answers SET contents=$3,
                state=CASE WHEN $4 THEN 'certified' ELSE 'withdrawn' END,
                reviewer=CASE WHEN $4 THEN $5 ELSE reviewer END,
                reviewer_kind=CASE WHEN $4 THEN $6 ELSE reviewer_kind END,
                reviewed_at=CASE WHEN $4 THEN clock_timestamp() ELSE reviewed_at END,
                ended_at=CASE WHEN $4 THEN NULL ELSE clock_timestamp() END
                WHERE tenant_id=$1 AND id=$2 RETURNING *",
            )
            .bind(tenant)
            .bind(id)
            .bind(encoded)
            .bind(certify)
            .bind(&a.uid)
            .bind(actor(r))
            .fetch_one(&mut *tx)
            .await
            .map_err(database)?;
            if certify {
                "certify"
            } else {
                "withdraw"
            }
        }
    };
    audit(&mut tx, r, Some(id), action).await?;
    let mut result = record.summary();
    if let Some(contents) = body {
        result.question = Some(contents.question);
        result.answer = Some(contents.reply);
        result.reason = contents.reason;
        result.withdrawal = contents.withdrawal;
    }
    result.history=sqlx::query_scalar("SELECT jsonb_build_object('actor',actor,'actor_kind',actor_kind,'action',action,'at',at)
          FROM certified_answer_events WHERE tenant_id=$1 AND answer_id=$2 AND action<>'read' ORDER BY event_id")
        .bind(tenant).bind(id).fetch_all(&mut *tx).await.map_err(database)?;
    tx.commit().await.map_err(database)?;
    Ok(result)
}

#[utoipa::path(put,operation_id="set_certified_answers",path="/v1.2/collections/{id}/certified-answers",params(("id"=String,Path)),request_body=CertifiedSetting,responses((status=200,body=CertifiedSetting)),tag="review")]
pub(crate) async fn set_certified_answers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    Path(id): Path<String>,
    ProblemJson(input): ProblemJson<CertifiedSetting>,
) -> std::result::Result<Json<CertifiedSetting>, ApiError> {
    let ctx = crate::rest::auth_ctx(&state, &headers)?;
    ctx.require_rw()?;
    if ctx.disabled_mode || uid.0.trim().is_empty() || uid.0 == "anonymous" {
        return Err(KernelError::Forbidden("named collection owner required".into()).into());
    }
    let c = crate::governance_api::collection(&state, &ctx.tenant_id, &id).await?;
    let mut tx = begin(&state).await?;
    sqlx::query(
        "INSERT INTO certified_answer_settings(tenant_id,collection_id,enabled,actor)
        VALUES($1,$2,$3,$4) ON CONFLICT(tenant_id,collection_id) DO UPDATE
        SET enabled=excluded.enabled,actor=excluded.actor,changed_at=clock_timestamp()
        WHERE certified_answer_settings.enabled<>excluded.enabled",
    )
    .bind(&ctx.tenant_id)
    .bind(&c.id)
    .bind(input.enabled)
    .bind(&uid.0)
    .execute(&mut *tx)
    .await
    .map_err(database)?;
    sqlx::query(
        "INSERT INTO certified_answer_events(tenant_id,actor,actor_kind,action)
      VALUES ($1,$2,'asserted',$3)",
    )
    .bind(&ctx.tenant_id)
    .bind(&uid.0)
    .bind(format!(
        "{}:{}",
        if input.enabled { "enable" } else { "disable" },
        c.id
    ))
    .execute(&mut *tx)
    .await
    .map_err(database)?;
    if !input.enabled {
        sqlx::query(
            "UPDATE certified_answers SET contents=NULL,state='invalid'
           WHERE tenant_id=$1 AND $2=ANY(collections) AND state IN ('candidate','certified')",
        )
        .bind(&ctx.tenant_id)
        .bind(&c.id)
        .execute(&mut *tx)
        .await
        .map_err(database)?;
    }
    tx.commit().await.map_err(database)?;
    Ok(Json(input))
}

#[utoipa::path(get,operation_id="list_certified_answers",path="/v1/certified-answers",params(AnswerPageQuery),responses((status=200,body=AnswerPage)),tag="review")]
pub(crate) async fn list_certified_answers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    Query(q): Query<AnswerPageQuery>,
) -> std::result::Result<Json<AnswerPage>, ApiError> {
    let r = Reviewer::resolve(&state, &headers, &uid.0).await?;
    Ok(Json(page(&state, &r, q).await?))
}
#[utoipa::path(get,operation_id="get_certified_answer",path="/v1/certified-answers/{id}",params(("id"=i64,Path)),responses((status=200,body=AnswerReview)),tag="review")]
pub(crate) async fn get_certified_answer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    Path(id): Path<i64>,
) -> std::result::Result<Json<AnswerReview>, ApiError> {
    let r = Reviewer::resolve(&state, &headers, &uid.0).await?;
    Ok(Json(review(&state, &r, id, Decision::Read).await?))
}
#[utoipa::path(post,operation_id="certify_answer",path="/v1/certified-answers",request_body=CertifyAnswer,responses((status=200,body=AnswerReview)),tag="review")]
pub(crate) async fn certify_answer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    ProblemJson(input): ProblemJson<CertifyAnswer>,
) -> std::result::Result<Json<AnswerReview>, ApiError> {
    let r = Reviewer::resolve(&state, &headers, &uid.0).await?;
    Ok(Json(
        review(&state, &r, input.id, Decision::Certify(input.reason)).await?,
    ))
}
#[utoipa::path(post,operation_id="withdraw_certified_answer",path="/v1/certified-answers/{id}/withdraw",params(("id"=i64,Path)),request_body=WithdrawAnswer,responses((status=200,body=AnswerReview)),tag="review")]
pub(crate) async fn withdraw_certified_answer(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    Path(id): Path<i64>,
    ProblemJson(input): ProblemJson<WithdrawAnswer>,
) -> std::result::Result<Json<AnswerReview>, ApiError> {
    let r = Reviewer::resolve(&state, &headers, &uid.0).await?;
    Ok(Json(
        review(&state, &r, id, Decision::Withdraw(input.reason)).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_answer_input_keeps_other_errors() {
        let r = Reviewer::operator("tenant", "uid", None, false);
        for limit in [100, 101] {
            let q = AnswerPageQuery {
                after: Some(-1),
                limit: Some(limit),
            };
            assert!(
                matches!(page_limit(&q), Err(KernelError::InvalidInput(s)) if s == "invalid answer page")
            );
        }
        for text in [String::new(), "\0".repeat(2049)] {
            assert!(
                matches!(check_decision(&r, &Decision::Certify(text)), Err(KernelError::InvalidInput(s))
                if s == "a nonempty review reason within the byte limit is required")
            );
        }
    }

    #[test]
    fn named_answer_page_limit() {
        let mut q = AnswerPageQuery {
            limit: Some(100),
            after: None,
        };
        assert_eq!(page_limit(&q).unwrap(), 100);
        q.limit = Some(101);
        assert!(matches!(page_limit(&q), Err(KernelError::InvalidInput(s))
            if s.contains("review.page limit 100 rows, received 101")));
    }

    #[test]
    fn named_answer_reason_limit_after_authority() {
        let mut reviewer = Reviewer::operator("tenant", "uid", None, false);
        let mut text = "é".repeat(1024);
        check_decision(&reviewer, &Decision::Certify(text.clone())).unwrap();
        text.push('!');
        let decision = Decision::Withdraw(text);
        assert!(
            matches!(check_decision(&reviewer, &decision), Err(KernelError::InvalidInput(s))
            if !s.contains('é') && s.contains("review.reason_bytes limit 2048 bytes, received 2049"))
        );
        reviewer.view_only = true;
        assert!(matches!(
            check_decision(&reviewer, &decision),
            Err(KernelError::Forbidden(s)) if s == "view only"
        ));
    }

    #[test]
    fn named_answer_contents_limit() {
        let encoded = |n: usize| json!({"reason": "x".repeat(n - 13)});
        check_contents(&encoded(2_097_152)).unwrap();
        assert!(
            matches!(check_contents(&encoded(2_097_153)), Err(KernelError::InvalidInput(s))
            if !s.contains("xxxx") && s.contains("certified.answer_bytes limit 2097152 bytes, received 2097153"))
        );
    }
}
