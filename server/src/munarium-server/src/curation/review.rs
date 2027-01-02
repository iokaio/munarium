// SPDX-License-Identifier: Apache-2.0
//! Live review subjects, with an append-only history of reviewer actions.
use super::*;
use crate::{
    rest::{bearer, promote_auth_error},
    state::{request_hash, Principal},
};
use axum::extract::Path;
use munarium_limits::Limit;
use serde_json::Value;

#[path = "review_storage.rs"]
pub(super) mod storage;

/// With the memory store the claims and findings are in the ledger of the tenant.
async fn run(
    state: &AppState,
    q: &Selection<'_>,
    w: Option<&Write<'_>>,
) -> Result<storage::Outcome> {
    let ledger = state.review_ledger(&q.reviewer.access.tenant_id).await;
    storage::run(&state.curation, ledger, q, w).await
}

pub(crate) struct Reviewer {
    pub access: AccessCtx,
    pub lineage: bool,
    pub asserted: bool,
    pub issuer: Option<String>,
    pub view_only: bool,
}

impl Reviewer {
    fn identity(&self) -> IdentityKind {
        if self.asserted {
            IdentityKind::Asserted
        } else if self.issuer.is_some() {
            IdentityKind::Console
        } else if !self.access.jti.is_empty() {
            IdentityKind::Capability
        } else {
            IdentityKind::Unknown
        }
    }

    pub(crate) fn operator(
        tenant: &str,
        uid: &str,
        issuer: Option<String>,
        view_only: bool,
    ) -> Self {
        Self {
            access: AccessCtx::unrestricted(uid, tenant),
            lineage: true,
            asserted: issuer.is_none(),
            issuer,
            view_only,
        }
    }

    pub(crate) async fn resolve(
        state: &AppState,
        headers: &HeaderMap,
        uid: &str,
    ) -> Result<Self, ApiError> {
        if uid.trim().is_empty()
            || uid.trim() == "anonymous"
            || uid.trim() != uid
            || uid.len() > 256
        {
            return Err(ApiError::Custom(CustomError::uid_required()));
        }
        match state
            .authenticate_principal(bearer(headers))
            .map_err(promote_auth_error)?
        {
            Principal::Static(c) if !c.disabled_mode => {
                c.require_mgmt()?;
                Ok(Self::operator(&c.tenant_id, uid, None, false))
            }
            Principal::Static(_) => {
                Err(KernelError::Forbidden("review requires authentication".into()).into())
            }
            Principal::Access(_) => {
                let access = crate::rest::data_plane_access(
                    state,
                    headers,
                    uid,
                    munarium_access::SCOPE_REVIEW,
                )
                .await?;
                Ok(Self {
                    access,
                    lineage: false,
                    asserted: false,
                    issuer: None,
                    view_only: false,
                })
            }
        }
    }
}

#[derive(Serialize, Deserialize, Default, Clone, utoipa::IntoParams)]
#[serde(deny_unknown_fields)]
#[into_params(parameter_in=Query)]
pub(crate) struct Filters {
    pub kind: Option<String>,
    pub collection: Option<String>,
    pub state: Option<String>,
    pub assignee: Option<String>,
    pub limit: Option<usize>,
    pub cursor: Option<String>,
}

#[derive(Serialize, Deserialize, ToSchema, Clone)]
pub(crate) struct ReviewAction {
    pub head: i64,
    pub actor: String,
    #[serde(default)]
    pub actor_kind: IdentityKind,
    #[serde(default)]
    pub author_kind: IdentityKind,
    pub issuer: Option<String>,
    pub asserted: bool,
    pub at: String,
    pub author_unknown: bool,
    pub separation_checked: bool,
    #[serde(flatten)]
    pub input: ReviewChange,
}

#[derive(Serialize, Deserialize, ToSchema, Clone)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReviewChange {
    pub expected_head: i64,
    pub action: String,
    pub decision: Option<String>,
    pub reason: Option<String>,
    pub superseding_claim: Option<String>,
    pub vocabulary_revision: Option<i64>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ReviewItem {
    pub id: String,
    pub kind: String,
    pub version_id: Option<String>,
    pub collections: Vec<String>,
    pub author: Option<String>,
    pub author_kind: IdentityKind,
    pub author_unknown: bool,
    pub separation_checked: bool,
    pub state: String,
    pub ended_by: Option<String>,
    pub assignee: Option<String>,
    pub head: i64,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ReviewPage {
    pub items: Vec<ReviewItem>,
    pub next_cursor: Option<String>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct ReviewDetail {
    pub item: ReviewItem,
    /// Current subject read in the same snapshot. Never persisted with the review.
    #[schema(value_type=Object)]
    pub subject: Option<Value>,
    pub history: Vec<ReviewAction>,
    pub next_before: Option<i64>,
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub(crate) struct HistoryQuery {
    pub before: Option<i64>,
}

struct Selection<'a> {
    reviewer: &'a Reviewer,
    filters: Filters,
    after: String,
    id: Option<&'a str>,
    limit: usize,
    before: i64,
}

impl Selection<'_> {
    fn stamp(&self, id: &str) -> Result<String> {
        let r = self.reviewer;
        let a = &r.access;
        let data = serde_json::to_vec(&(
            &a.tenant_id,
            &a.uid,
            &a.jti,
            r.lineage,
            r.asserted,
            &r.issuer,
            r.view_only,
            &self.filters,
            id,
        ))
        .map_err(|_| storage())?;
        Ok(format!("{}.{}", request_hash(&data), hex::encode(id)))
    }
}

fn missing_item() -> KernelError {
    KernelError::NotFound {
        kind: "review item",
        id: "unavailable".into(),
    }
}

fn page_limit(f: &Filters) -> Result<usize> {
    let limit = f
        .limit
        .unwrap_or(Limit::ReviewPage.default_value() as usize);
    if f.kind.as_deref().is_some_and(|k| {
        !matches!(
            k,
            "flag" | "proposal" | "dispute" | "finding" | "certification"
        )
    }) || f.state.as_deref().is_some_and(|s| {
        !matches!(
            s,
            "open" | "assigned" | "decided" | "ended" | "all" | "unassigned"
        )
    }) || [&f.collection, &f.assignee]
        .into_iter()
        .flatten()
        .any(|s| s.is_empty() || s.len() > 256 || s.contains('\0'))
    {
        return Err(invalid("invalid review filters or page size"));
    }
    Limit::ReviewPage
        .check(limit as u64)
        .map_err(KernelError::InvalidInput)?;
    Ok(limit)
}

pub(crate) async fn list(state: &AppState, r: &Reviewer, mut f: Filters) -> Result<ReviewPage> {
    let limit = page_limit(&f)?;
    let cursor = f.cursor.take();
    let mut query = Selection {
        reviewer: r,
        filters: f,
        after: String::new(),
        id: None,
        limit: limit + 1,
        before: i64::MAX,
    };
    if let Some(cursor) = cursor {
        let bad = || invalid("invalid review cursor");
        if cursor.len() > 1024 {
            return Err(bad());
        }
        let (_, encoded) = cursor.split_once('.').ok_or_else(bad)?;
        let id = String::from_utf8(hex::decode(encoded).map_err(|_| bad())?).map_err(|_| bad())?;
        if id.contains('\0') || query.stamp(&id)? != cursor {
            return Err(bad());
        }
        query.after = id;
    }
    let mut items = run(state, &query, None)
        .await?
        .rows
        .into_iter()
        .map(|d| d.item)
        .collect::<Vec<_>>();
    let next_cursor = if items.len() > limit {
        items.truncate(limit);
        Some(query.stamp(&items.last().ok_or_else(storage)?.id)?)
    } else {
        None
    };
    Ok(ReviewPage { items, next_cursor })
}

fn single<'a>(r: &'a Reviewer, id: &'a str, before: Option<i64>) -> Result<Selection<'a>> {
    if id.len() > 256 || id.contains('\0') || before.is_some_and(|b| b <= 0) {
        return Err(invalid("invalid review item or history position"));
    }
    Ok(Selection {
        reviewer: r,
        filters: Filters::default(),
        after: String::new(),
        id: Some(id),
        limit: 1,
        before: before.unwrap_or(i64::MAX),
    })
}

pub(crate) async fn detail(
    state: &AppState,
    r: &Reviewer,
    id: &str,
    before: Option<i64>,
) -> Result<ReviewDetail> {
    run(state, &single(r, id, before)?, None)
        .await?
        .rows
        .pop()
        .ok_or_else(missing_item)
}

struct Write<'a> {
    key: &'a str,
    hash: String,
    change: ReviewChange,
}

fn check_change(r: &Reviewer, key: &str, change: &ReviewChange) -> Result<()> {
    if r.view_only {
        return Err(KernelError::Forbidden("view only".into()));
    }
    if key.trim().is_empty()
        || key.len() > 256
        || key.contains('\0')
        || change.expected_head < 0
        || change.reason.as_ref().is_some_and(|s| s.contains('\0'))
        || change
            .superseding_claim
            .as_ref()
            .is_some_and(|s| s.len() > 256 || s.contains('\0'))
    {
        return Err(invalid("invalid review key, head, link or reason"));
    }
    if let Some(reason) = &change.reason {
        Limit::ReviewReason
            .check(reason.len() as u64)
            .map_err(KernelError::InvalidInput)?;
    }
    Ok(())
}

pub(crate) async fn apply(
    state: &AppState,
    r: &Reviewer,
    id: &str,
    key: &str,
    change: ReviewChange,
) -> Result<ReviewAction> {
    check_change(r, key, &change)?;
    let hash = request_hash(
        &serde_json::to_vec(&(id, &r.access.uid, r.asserted, &r.issuer, &change))
            .map_err(|_| storage())?,
    );
    let write = Write { key, hash, change };
    run(state, &single(r, id, None)?, Some(&write))
        .await?
        .saved
        .ok_or_else(storage)
}

fn transition(
    r: &Reviewer,
    d: &ReviewDetail,
    input: &ReviewChange,
    verified: bool,
    own: bool,
) -> Result<ReviewAction> {
    let item = &d.item;
    let actor = &r.access.uid;
    if input.expected_head != item.head {
        return Err(KernelError::HeadConflict {
            expected: input.expected_head as u64,
            actual: item.head as u64,
        });
    }
    let deciding = input.action == "decide";
    if deciding && item.author.as_ref() == Some(actor) {
        return Err(KernelError::Forbidden(
            "a reviewer cannot decide their own submission".into(),
        ));
    }
    let linked = input.superseding_claim.is_some() || input.vocabulary_revision.is_some();
    if !deciding && (input.decision.is_some() || linked) {
        return Err(invalid("only decisions can include a result or a link"));
    }
    // A departed reviewer must not strand a live assignment. Management
    // can release it, but must still take it before recording a decision.
    let can_release = own || r.lineage;
    if item.assignee.is_some() && (deciding && !own || input.action == "release" && !can_release) {
        return Err(KernelError::Forbidden(
            "this assignment belongs to another reviewer".into(),
        ));
    }
    let active = item.ended_by.is_none();
    match input.action.as_str() {
        "assign" if active && item.state == "unassigned" => {}
        "release" if item.state == "assigned" && can_release => {}
        "reopen" if active && item.state == "decided" => {}
        "decide" if own && (active || item.ended_by.as_deref() == Some("superseded") && linked) => {
            let valid = matches!(
                (item.kind.as_str(), input.decision.as_deref()),
                (_, Some("dismiss"))
                    | ("dispute", Some("resolve"))
                    | ("finding" | "certification", Some("acknowledge"))
                    | ("proposal", Some("accept"))
                    | ("flag", Some("confirm"))
            );
            if !valid || linked && (!verified || input.decision.as_deref() == Some("dismiss")) {
                return Err(invalid("invalid review decision or unrelated result"));
            }
        }
        _ => {
            return Err(invalid(
                "review action requires the current state and assignee",
            ))
        }
    }
    Ok(ReviewAction {
        head: item.head.checked_add(1).ok_or_else(storage)?,
        actor: actor.clone(),
        actor_kind: r.identity(),
        author_kind: item.author_kind,
        issuer: r.issuer.clone(),
        asserted: r.asserted,
        at: chrono::Utc::now().to_rfc3339(),
        author_unknown: item.author_unknown,
        separation_checked: deciding
            && !item.author_unknown
            && item.author_kind == IdentityKind::Capability
            && r.identity() == IdentityKind::Capability,
        input: input.clone(),
    })
}

#[utoipa::path(get,operation_id="list_reviews",path="/v1/reviews",params(Filters),responses((status=200,body=ReviewPage)),tag="review")]
pub(crate) async fn list_reviews(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    q: Result<Query<Filters>, axum::extract::rejection::QueryRejection>,
) -> Result<(Extension<Room>, Json<ReviewPage>), ApiError> {
    let r = Reviewer::resolve(&state, &headers, &uid.0).await?;
    let filters = q.map_err(|_| invalid("invalid review filters"))?.0;
    // An item has the collections of its record and some short names, and is
    // made from the last action with its reason. The subject is not read.
    let item = Limit::ReviewReason.max() as usize + 4096;
    let item = state.curation.record_bytes.saturating_add(item);
    let most = (page_limit(&filters)? + 1).saturating_mul(item);
    let room = state.memory.room(most, crate::body_budget::FEWER_ROWS)?;
    Ok((Extension(room), Json(list(&state, &r, filters).await?)))
}

#[utoipa::path(get,operation_id="get_review",path="/v1/reviews/{id}",params(("id"=String,Path),("before"=Option<i64>,Query)),responses((status=200,body=ReviewDetail)),tag="review")]
pub(crate) async fn get_review(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    Path(id): Path<String>,
    q: Result<Query<HistoryQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<Json<ReviewDetail>, ApiError> {
    let r = Reviewer::resolve(&state, &headers, &uid.0).await?;
    Ok(Json(
        detail(
            &state,
            &r,
            &id,
            q.map_err(|_| invalid("invalid history page"))?.before,
        )
        .await?,
    ))
}

#[utoipa::path(post,operation_id="change_review",path="/v1/reviews/{id}",params(("id"=String,Path),("Idempotency-Key"=String,Header)),request_body=ReviewChange,responses((status=200,body=ReviewAction)),tag="review")]
pub(crate) async fn change_review(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    Path(id): Path<String>,
    input: Result<Json<ReviewChange>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<ReviewAction>, ApiError> {
    let r = Reviewer::resolve(&state, &headers, &uid.0).await?;
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    Ok(Json(
        apply(
            &state,
            &r,
            &id,
            key,
            input.map_err(|_| invalid("invalid review action"))?.0,
        )
        .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_review_input_keeps_other_errors() {
        for limit in [100, 101] {
            let f = Filters {
                kind: Some("unknown".into()),
                limit: Some(limit),
                ..Default::default()
            };
            assert!(matches!(page_limit(&f), Err(KernelError::InvalidInput(s))
                if s == "invalid review filters or page size"));
        }
        let r = Reviewer::operator("tenant", "uid", None, false);
        let change: ReviewChange = serde_json::from_value(serde_json::json!({
            "action": "decide", "expected_head": 1, "reason": "\0".repeat(2049)
        }))
        .unwrap();
        assert!(
            matches!(check_change(&r, "key", &change), Err(KernelError::InvalidInput(s))
            if s == "invalid review key, head, link or reason")
        );
    }

    #[test]
    fn named_review_page_limit() {
        let mut f = Filters {
            limit: Some(100),
            ..Default::default()
        };
        assert_eq!(page_limit(&f).unwrap(), 100);
        f.limit = Some(101);
        assert!(matches!(page_limit(&f), Err(KernelError::InvalidInput(s))
            if s.contains("review.page limit 100 rows, received 101")));
    }

    #[test]
    fn named_review_reason_limit_after_authority() {
        let mut reviewer = Reviewer::operator("tenant", "uid", None, false);
        let mut change: ReviewChange = serde_json::from_value(serde_json::json!({
            "action": "decide", "expected_head": 1, "reason": "é".repeat(1024)
        }))
        .unwrap();
        check_change(&reviewer, "key", &change).unwrap();
        change.reason.as_mut().unwrap().push('!');
        assert!(
            matches!(check_change(&reviewer, "key", &change), Err(KernelError::InvalidInput(s))
            if !s.contains('é') && s.contains("review.reason_bytes limit 2048 bytes, received 2049"))
        );
        reviewer.view_only = true;
        assert!(matches!(
            check_change(&reviewer, "key", &change),
            Err(KernelError::Forbidden(s)) if s == "view only"
        ));
    }
}
