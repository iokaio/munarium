// SPDX-License-Identifier: Apache-2.0
//! The Matrix action catalogue, reviews and audited execution.

use super::{section, MatrixPage};
use crate::charts::esc;
use crate::console_audit::{Completion, ServerAction};
use crate::dashboard::{
    path_segment, shell_word,
    states::{self, Cli, FormRefusal, Review},
    AdminCtx, Secret, SignInKind,
};
use crate::matrix_mgmt::dto::{
    DecisionRequest, DocumentPassStatus, ExpectedPromotion, ExpectedPromotionRun, PromoteRequest,
};
use crate::matrix_mgmt::{ActionRole, AssetKind, Client, Error, ResultOf, VerificationKind};
use crate::state::AppState;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    Form,
};
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::borrow::Cow;
use std::sync::Arc;

#[derive(Clone, Copy)]
pub(super) enum Action {
    Probe,
    Introspect,
    Sync,
    DocumentSync,
    QueryDocumentRun,
    ResetPass,
    Acknowledge,
    VerifyContract,
    VerifyMetric,
    VerifyData,
    MappingRun,
    Promote,
    Demote,
    Rollback,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tier {
    A,
    B,
    C,
}

impl Action {
    const ALL: [Self; 14] = [
        Self::Probe,
        Self::Introspect,
        Self::Sync,
        Self::DocumentSync,
        Self::QueryDocumentRun,
        Self::ResetPass,
        Self::Acknowledge,
        Self::VerifyContract,
        Self::VerifyMetric,
        Self::VerifyData,
        Self::MappingRun,
        Self::Promote,
        Self::Demote,
        Self::Rollback,
    ];

    fn slug(self) -> &'static str {
        match self {
            Self::Probe => "probe",
            Self::Introspect => "introspect",
            Self::Sync => "sync",
            Self::DocumentSync => "document-sync",
            Self::QueryDocumentRun => "query-document-run",
            Self::ResetPass => "reset-pass",
            Self::Acknowledge => "acknowledge",
            Self::VerifyContract => "verify-contract",
            Self::VerifyMetric => "verify-metric-view",
            Self::VerifyData => "verify-data-view",
            Self::MappingRun => "mapping-run",
            Self::Promote => "promote",
            Self::Demote => "demote",
            Self::Rollback => "rollback",
        }
    }

    fn key(self) -> &'static str {
        match self {
            Self::Probe => "matrix.source.probe",
            Self::Introspect => "matrix.source.introspect",
            Self::Sync => "matrix.source.sync",
            Self::DocumentSync => "matrix.docsource.sync",
            Self::QueryDocumentRun => "matrix.querydoc.run",
            Self::ResetPass => "matrix.docsource.reset-pass",
            Self::Acknowledge => "matrix.denial.acknowledge",
            Self::VerifyContract | Self::VerifyMetric | Self::VerifyData => "matrix.verify",
            Self::MappingRun => "matrix.mapping.run",
            Self::Promote => "matrix.mapping.promote",
            Self::Demote => "matrix.mapping.demote",
            Self::Rollback => "matrix.mapping.rollback",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Probe => "Probe",
            Self::Introspect => "Introspect",
            Self::Sync | Self::DocumentSync => "Sync now",
            Self::QueryDocumentRun => "Run slice",
            Self::ResetPass => "Reset enumeration pass",
            Self::Acknowledge => "Acknowledge denial",
            Self::VerifyContract | Self::VerifyMetric | Self::VerifyData => "Verify now",
            Self::MappingRun => "Run mapping",
            Self::Promote => "Promote mapping",
            Self::Demote => "Demote mapping",
            Self::Rollback => "Roll back mapping",
        }
    }

    fn tier(self) -> Tier {
        match self {
            Self::Probe | Self::Introspect => Tier::A,
            Self::ResetPass | Self::Acknowledge | Self::Promote | Self::Demote | Self::Rollback => {
                Tier::C
            }
            _ => Tier::B,
        }
    }

    fn role(self) -> ActionRole {
        match self {
            Self::ResetPass | Self::Acknowledge => ActionRole::Mgmt,
            _ => ActionRole::Rw,
        }
    }

    fn verification(self) -> Option<VerificationKind> {
        match self {
            Self::VerifyContract => Some(VerificationKind::Contract),
            Self::VerifyMetric => Some(VerificationKind::MetricView),
            Self::VerifyData => Some(VerificationKind::DataView),
            _ => None,
        }
    }

    fn decision(self) -> bool {
        matches!(self, Self::Promote | Self::Demote | Self::Rollback)
    }

    fn confirmation_label(self) -> &'static str {
        match self {
            Self::ResetPass => "the source name",
            Self::Acknowledge => "the denial id",
            _ => "the mapping name",
        }
    }

    fn page(self, target: &str) -> (&'static str, String) {
        let name = path_segment(target);
        match self {
            Self::Probe | Self::Introspect | Self::Sync => {
                ("matrix sources", format!("/admin/matrix/sources/{name}"))
            }
            Self::DocumentSync | Self::ResetPass => (
                "matrix document sources",
                format!("/admin/matrix/document-sources/{name}"),
            ),
            Self::Acknowledge => (
                "matrix document sources",
                "/admin/matrix/document-sources".into(),
            ),
            Self::QueryDocumentRun => ("matrix document sources", document_slices(target)),
            Self::VerifyContract | Self::VerifyMetric | Self::VerifyData => {
                ("matrix verification", "/admin/matrix/verification".into())
            }
            _ => ("matrix mappings", format!("/admin/matrix/mappings/{name}")),
        }
    }

    fn route(self, target: &str) -> String {
        format!(
            "/admin/matrix/actions/{}/{}",
            self.slug(),
            path_segment(target)
        )
    }

    fn api(self, target: &str) -> String {
        let name = path_segment(target);
        let path = match self {
            Self::Probe | Self::Introspect | Self::Sync => {
                format!("datasources/{name}/{}", self.slug())
            }
            Self::DocumentSync => format!("document-sources/{name}/sync"),
            Self::QueryDocumentRun => format!("query-documents/{name}/runs"),
            Self::ResetPass => format!("document-sources/{name}/reset-pass"),
            Self::Acknowledge => format!("document-denials/{name}/acknowledge"),
            Self::VerifyContract => format!("contracts/{name}/verify"),
            Self::VerifyMetric => format!("metricviews/{name}/verify"),
            Self::VerifyData => format!("dataviews/{name}/verify"),
            Self::MappingRun => format!("mappings/{name}/run"),
            _ => format!("mappings/{name}/{}", self.slug()),
        };
        format!("POST /v1/{path}")
    }

    fn cli(self, target: &str) -> String {
        let name = shell_word(target);
        match self {
            Self::Probe | Self::Introspect | Self::Sync => format!("{} {name}", self.slug()),
            Self::DocumentSync => format!("sync-documents {name}"),
            Self::QueryDocumentRun => format!("query-documents run {name} --slice <YYYY-MM-DD>"),
            Self::ResetPass => format!("reset-document-pass {name}"),
            Self::Acknowledge => format!("document-denials acknowledge {name}"),
            Self::VerifyContract => format!("verify {name}"),
            Self::VerifyMetric => format!("verify-view {name} --kind metricviews"),
            Self::VerifyData => format!("verify-view {name} --kind dataviews"),
            Self::MappingRun => format!("reconcile {name}"),
            Self::Promote => format!("mappings promote {name} --decision <id> --reason <text>"),
            _ => format!("mappings {} {name} --decision <id>", self.slug()),
        }
    }

    fn versioned_kind(self) -> Option<AssetKind> {
        match self {
            Self::Probe | Self::Introspect | Self::Sync => Some(AssetKind::DataSource),
            Self::DocumentSync | Self::ResetPass => Some(AssetKind::DocumentSource),
            Self::QueryDocumentRun => Some(AssetKind::QueryDocument),
            Self::VerifyContract => Some(AssetKind::Contract),
            Self::VerifyMetric => Some(AssetKind::MetricView),
            Self::VerifyData => Some(AssetKind::DataView),
            Self::Acknowledge => None,
            _ => Some(AssetKind::Mapping),
        }
    }
}

fn document_slices(target: &str) -> String {
    super::status::query_url(
        "/admin/matrix/document-sources",
        &[("query_document", target)],
    )
}

fn parse_slice(raw: &str) -> Option<chrono::NaiveDate> {
    let date = chrono::NaiveDate::parse_from_str(raw, "%Y-%m-%d").ok()?;
    (raw.len() == 10 && date.to_string() == raw).then_some(date)
}

const INVALID_SLICE: &str = "<p>Enter a valid slice date in YYYY-MM-DD format.</p>";

fn proxy(admin: &AdminCtx) -> bool {
    admin
        .operator
        .as_ref()
        .is_some_and(|o| matches!(o.sign_in, SignInKind::Proxy | SignInKind::Oidc))
}

fn token_field(action: Action, admin: &AdminCtx) -> String {
    if proxy(admin) {
        return String::new();
    }
    let role = action.role().as_str();
    format!(
        r#"<p>Matrix checks the token's tenant and <code>{role}</code> role when you submit.</p><label>Matrix {role} token <input type="password" name="matrix_token" autocomplete="off" required></label>"#
    )
}

pub(super) async fn controls(
    client: &Client,
    admin: &AdminCtx,
    id: &str,
    actions: &[Action],
    verify: bool,
    render: impl FnOnce(Available<'_>) -> String,
    error: impl FnOnce(&Error) -> String,
) -> String {
    if admin.read_only() {
        return crate::dashboard::action(admin, String::new());
    }
    match client.action_availability(admin, id, verify).await {
        Ok(identity) => {
            let roles = identity.as_ref().map(|caller| caller.roles.as_slice());
            let conditional = if actions.iter().any(|action| action.tier() == Tier::C) {
                client.conditional_decisions(id).await.err()
            } else {
                None
            };
            let decision_ids =
                if conditional.is_none() && actions.iter().any(|action| action.decision()) {
                    client.decision_id_correlation(id).await.err()
                } else {
                    None
                };
            let notice = conditional
                .as_ref()
                .or(decision_ids.as_ref())
                .map_or_else(String::new, error);
            render(Available {
                conditional: conditional.is_none(),
                decision_ids: decision_ids.is_none(),
                admin,
                roles,
                actions,
            }) + &notice
        }
        Err(err) => error(&err),
    }
}

pub(super) struct Available<'a> {
    admin: &'a AdminCtx,
    roles: Option<&'a [String]>,
    actions: &'a [Action],
    conditional: bool,
    decision_ids: bool,
}

impl Available<'_> {
    pub(super) fn target(&self, target: &str) -> String {
        let mut html = String::new();
        for &action in self.actions {
            if !self.admin.custom_action_allowed(action.key())
                || (action.tier() == Tier::C && !self.conditional)
                || (action.decision() && !self.decision_ids)
            {
                continue;
            }
            let role = action.role().as_str();
            if self
                .roles
                .is_some_and(|roles| !roles.iter().any(|grant| grant == role))
            {
                html.push_str(&format!(
                    "<p>{}: your Matrix role does not include <code>{role}</code>.</p>",
                    action.label()
                ));
                continue;
            }
            let path = esc(&action.route(target));
            let label = action.label();
            if matches!(action, Action::QueryDocumentRun) {
                let today = chrono::Utc::now().date_naive();
                html.push_str(&format!(
                    r#"<form class="action" method="get" action="{path}"><label>Slice date (UTC) <input type="date" name="slice" value="{today}" required></label><button type="submit">Review slice run</button></form>"#,
                ));
            } else if action.tier() == Tier::A {
                html.push_str(&format!(
                    r#"<form class="action" method="post" action="{path}">{}{}<button type="submit">{label}</button></form>"#,
                    crate::dashboard::csrf_field(self.admin),
                    token_field(action, self.admin),
                ));
            } else {
                html.push_str(&format!(r#"<p><a href="{path}">{label}</a></p>"#));
            }
        }
        html
    }
}

#[derive(Deserialize)]
pub(super) struct ReviewQuery {
    slice: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Submission {
    #[serde(default, rename = "_csrf")]
    csrf: String,
    #[serde(default)]
    plan: String,
    #[serde(default)]
    confirm: String,
    #[serde(default)]
    matrix_token: String,
    #[serde(default)]
    decision_id: String,
    #[serde(default)]
    reason: String,
    #[serde(default)]
    slice: String,
}

fn lookup(slug: &str, target: &str) -> Option<Action> {
    if target.is_empty() || target.len() > 256 || target.chars().any(char::is_control) {
        return None;
    }
    Action::ALL.into_iter().find(|action| action.slug() == slug)
}

struct ReviewState {
    revision: String,
    subject: String,
    pass: Option<DocumentPassStatus>,
    promotion: Option<ExpectedPromotion>,
    run: Option<ExpectedPromotionRun>,
    slice: Option<chrono::NaiveDate>,
}

async fn review_state(
    action: Action,
    client: &Client,
    admin: &AdminCtx,
    id: &str,
    target: &str,
    slice: Option<chrono::NaiveDate>,
) -> ResultOf<ReviewState> {
    let mut review = ReviewState {
        revision: action.slug().into(),
        subject: target.into(),
        pass: None,
        promotion: None,
        run: None,
        slice,
    };
    if action.tier() == Tier::C {
        client.conditional_decisions(id).await?;
    }
    if action.decision() {
        client.decision_id_correlation(id).await?;
    }
    if matches!(action, Action::QueryDocumentRun) {
        client.query_document_run_available(id).await?;
    }
    let Some(kind) = action.versioned_kind() else {
        // A denial identifies a single immutable observation.
        return Ok(review);
    };
    let failed = || Error::Failed {
        request_id: id.into(),
    };
    let unavailable = |message: &str| Error::Refused {
        from_matrix: false,
        code: "stale_review".into(),
        class: None,
        message: message.into(),
        seen_as: None,
        request_id: id.into(),
    };
    let yaml = client.asset_yaml(admin, id, kind, target).await?;
    let asset_ref = super::sources::asset_reference(&yaml).ok_or_else(failed)?;
    review.subject.clone_from(&asset_ref);
    let mut digest = Sha256::new();
    digest.update(action.slug());
    digest.update(yaml.as_bytes());
    if let Some(slice) = slice {
        review.subject = format!("{asset_ref}, slice {slice}");
        digest.update(slice.to_string());
    }
    if matches!(action, Action::ResetPass) {
        let pass = client.document_pass(admin, id, target, &[]).await?;
        if pass.asset_ref != asset_ref {
            return Err(unavailable(
                "The source version changed. Review the action again.",
            ));
        }
        let enumeration = pass
            .enumeration_id
            .as_deref()
            .ok_or_else(|| unavailable("This source has no enumeration pass to reset."))?;
        review.subject = format!("{asset_ref}, enumeration pass {enumeration}");
        digest.update(serde_json::to_vec(&pass).map_err(|_| failed())?);
        review.pass = Some(pass);
    }
    if action.decision() {
        let promotion = client.promotion(admin, id, target, &[]).await?;
        if matches!(action, Action::Promote) {
            let mapping_version = asset_ref
                .rsplit_once('@')
                .and_then(|(_, version)| version.parse().ok())
                .ok_or_else(failed)?;
            let run_id = promotion
                .latest_run
                .as_ref()
                .map(|run| run.run_id.clone())
                .ok_or_else(|| {
                    unavailable("Run the mapping in shadow mode before reviewing promotion.")
                })?;
            review.subject = format!("{asset_ref}, reconcile run {run_id}");
            review.run = Some(ExpectedPromotionRun {
                mapping_version,
                run_id,
            });
        } else {
            let (Some(mapping_version), Some(promoted_at)) =
                (promotion.promoted_version, promotion.promoted_at.as_ref())
            else {
                return Err(unavailable(
                    "Matrix has no reviewed promotion for this mapping.",
                ));
            };
            review.subject = format!("{target}@{mapping_version}, promoted {promoted_at}");
            review.promotion = Some(ExpectedPromotion {
                mapping_version,
                promoted_at: promoted_at.clone(),
            });
        }
        digest.update(serde_json::to_vec(&promotion).map_err(|_| failed())?);
    }
    review.revision = format!("{:x}", digest.finalize());
    Ok(review)
}

pub(super) async fn review(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((slug, target)): Path<(String, String)>,
    Query(query): Query<ReviewQuery>,
) -> Response {
    let Some(action) = lookup(&slug, &target) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (active, back) = action.page(&target);
    let page = match MatrixPage::open(&state, &headers, &back, active, action.label()).await {
        Ok(page) => page,
        Err(response) => return response,
    };
    if action.tier() == Tier::A {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    let slice = if matches!(action, Action::QueryDocumentRun) {
        let Some(slice) = query
            .slice
            .as_deref()
            .map_or_else(|| Some(chrono::Utc::now().date_naive()), parse_slice)
        else {
            return page
                .render(StatusCode::UNPROCESSABLE_ENTITY, INVALID_SLICE.into())
                .await;
        };
        Some(slice)
    } else {
        None
    };
    let available = async {
        let client = page.client().await?;
        let identity = client
            .action_availability(
                &page.admin,
                &page.request_id,
                action.verification().is_some(),
            )
            .await?;
        let role = action.role();
        if identity.is_some_and(|caller| !role.granted_in(&caller.roles)) {
            return Err(Error::Refused {
                from_matrix: false,
                code: "forbidden".into(),
                class: None,
                message: format!("Your Matrix role does not include {}.", role.as_str()),
                seen_as: None,
                request_id: page.request_id.clone(),
            });
        }
        let snapshot = review_state(
            action,
            client,
            &page.admin,
            &page.request_id,
            &target,
            slice,
        )
        .await?;
        Ok((client, snapshot))
    }
    .await;
    let (client, snapshot) = match available {
        Ok(available) => available,
        Err(error) => return page.render(StatusCode::OK, page.error(&error)).await,
    };
    let mut fields = token_field(action, &page.admin);
    if let Some(slice) = slice {
        fields.push_str(&format!(
            r#"<input type="hidden" name="slice" value="{slice}">"#
        ));
    }
    if action.decision() {
        fields.push_str(r#"<label>Decision id <input name="decision_id" required maxlength="256"></label><label>Reason (optional) <textarea name="reason" maxlength="2048"></textarea></label>"#);
    }
    if client.action_uses_plaintext(action.verification().is_some()) {
        let credential = if proxy(&page.admin) {
            "Your sign-in token"
        } else {
            "The Matrix token"
        };
        fields.push_str(&format!(
            r#"<p class="notice">{credential} is forwarded to Matrix without TLS.</p>"#,
        ));
    }
    let confirm_path = action.route(&target);
    let review = Review {
        action: action.key(),
        target: &target,
        revision: &snapshot.revision,
        confirm_path: &confirm_path,
        button: action.label(),
        back: (&back, "Back"),
        fields: &fields,
    };
    let confirmation = if action.tier() == Tier::C {
        states::tier_c_review(&page.admin, &review, action.confirmation_label())
    } else {
        states::tier_b_review(&page.admin, &review)
    };
    page.render(
        StatusCode::OK,
        format!(
            "<p>Review {} for <code>{}</code>.</p><p><code>{}</code></p>{confirmation}",
            esc(action.label()),
            esc(&snapshot.subject),
            esc(&action.api(&target))
        ),
    )
    .await
}

pub(super) async fn submit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path((slug, target)): Path<(String, String)>,
    Form(form): Form<Submission>,
) -> Response {
    let Some(action) = lookup(&slug, &target) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (active, back) = action.page(&target);
    let mut page = match MatrixPage::open(&state, &headers, &back, active, action.label()).await {
        Ok(page) => page,
        Err(response) => return response,
    };
    if !page.admin.custom_action_allowed(action.key()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let sign_in = page.admin.operator.as_ref().map_or(
        if page.admin.bootstrap {
            SignInKind::Bootstrap
        } else {
            SignInKind::Token
        },
        |operator| operator.sign_in,
    );
    let slice = if matches!(action, Action::QueryDocumentRun) {
        parse_slice(&form.slice)
    } else {
        None
    };
    let audit_target = slice.map_or(Cow::Borrowed(target.as_str()), |slice| {
        Cow::Owned(format!("{target}/{slice}"))
    });
    let decision = (action.decision()
        && states::check_tier_a(&page.admin, &form.csrf).is_ok()
        && valid_decision(&form))
    .then(|| {
        (
            form.decision_id.as_str(),
            (!form.reason.trim().is_empty()).then_some(form.reason.as_str()),
        )
    });
    let attempt = match state
        .console_audit
        .begin(
            &page.admin.tenant,
            page.admin.session.as_deref(),
            sign_in,
            page.admin.operator.as_ref(),
            ServerAction::Matrix {
                action: action.key(),
                target: &audit_target,
                decision,
            },
        )
        .await
    {
        Ok(attempt) => attempt,
        Err(_) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                "Console action audit is unavailable.",
            )
                .into_response()
        }
    };
    page.request_id = attempt.id().to_string();
    let (outcome, response) = execute(&page, action, &target, form, slice).await;
    attempt
        .finish_response(&state.console_audit, outcome, response)
        .await
}

async fn refusal(
    page: &MatrixPage<'_>,
    action: Action,
    target: &str,
    refused: FormRefusal,
) -> (Completion, Response) {
    let code = match refused {
        FormRefusal::ReadOnly => "console-read-only",
        FormRefusal::Csrf => "csrf",
        FormRefusal::TypedMismatch => "typed-mismatch",
        FormRefusal::StalePlan => "stale_review",
    };
    let body = states::Panel::Refused {
        service: "Server",
        code,
        message: refused.message(),
        seen_as: None,
        request_id: &page.request_id,
        registry: None,
    }
    .render();
    Completion::Refused(code)
        .respond(result_page(page, refused.status(), action, target, &body, None).await)
}

fn valid_decision(form: &Submission) -> bool {
    !form.decision_id.trim().is_empty()
        && form.decision_id.len() <= 256
        && form.reason.len() <= 2048
        && !form.decision_id.contains('\0')
        && !form.reason.contains('\0')
}

async fn execute(
    page: &MatrixPage<'_>,
    action: Action,
    target: &str,
    form: Submission,
    slice: Option<chrono::NaiveDate>,
) -> (Completion, Response) {
    let admin = &page.admin;
    let id = &page.request_id;
    if let Err(error) = states::check_tier_a(admin, &form.csrf) {
        return refusal(page, action, target, error).await;
    }
    if action.tier() == Tier::C && form.confirm.trim() != target {
        return refusal(page, action, target, FormRefusal::TypedMismatch).await;
    }
    if action.tier() != Tier::A && form.plan.is_empty() {
        return refusal(page, action, target, FormRefusal::StalePlan).await;
    }
    if matches!(action, Action::QueryDocumentRun) && slice.is_none() {
        return Completion::Refused("invalid-slice-date").respond(
            result_page(
                page,
                StatusCode::UNPROCESSABLE_ENTITY,
                action,
                target,
                INVALID_SLICE,
                None,
            )
            .await,
        );
    }
    if action.decision() && !valid_decision(&form) {
        return Completion::Refused("decision_required").respond(
            result_page(
                page,
                StatusCode::UNPROCESSABLE_ENTITY,
                action,
                target,
                "<p>Enter a decision id. Keep the id and any reason within the form limits.</p>",
                None,
            )
            .await,
        );
    }
    let token = (!proxy(admin)).then(|| Secret::new(form.matrix_token));
    let result = async {
        let client = page.client().await?;
        let snapshot = if action.tier() != Tier::A {
            let snapshot = review_state(action, client, admin, id, target, slice).await?;
            if !crate::dashboard::plan_ok(
                admin,
                action.key(),
                target,
                &snapshot.revision,
                &form.plan,
            ) {
                return Ok(None);
            }
            Some(snapshot)
        } else {
            None
        };
        call(
            action,
            client,
            admin,
            id,
            target,
            &form.decision_id,
            &form.reason,
            token.as_ref(),
            snapshot,
        )
        .await
        .map(Some)
    }
    .await;
    match result {
        Ok(Some(value)) => {
            let mut summary = success(id, &value);
            if matches!(action, Action::QueryDocumentRun) {
                let link = super::status::link(&document_slices(target), "Query document slices");
                summary.push_str(&format!("<p>{link}</p>"));
            }
            if let (Action::Introspect, Some(client)) = (action, page.client) {
                if client.version(id).await.is_ok_and(|version| {
                    version
                        .capabilities
                        .iter()
                        .flatten()
                        .any(|cap| cap == "author-seed")
                }) {
                    summary.push_str(&seed_draft(&page.admin, target));
                }
            }
            Completion::Ok.respond(
                result_page(
                    page,
                    StatusCode::OK,
                    action,
                    target,
                    &states::Panel::Ok(summary).render(),
                    Some(&value),
                )
                .await,
            )
        }
        Ok(None) => refusal(page, action, target, FormRefusal::StalePlan).await,
        Err(error) => {
            let (status, completion) = match &error {
                Error::Refused { code, .. } => (
                    if code == "stale_review" {
                        StatusCode::CONFLICT
                    } else {
                        StatusCode::FORBIDDEN
                    },
                    Completion::MatrixRefused(audit_refusal(code)),
                ),
                Error::Unreachable {
                    outcome_unknown: true,
                    ..
                } => (StatusCode::BAD_GATEWAY, Completion::Unknown),
                Error::Unreachable { .. } => (
                    StatusCode::BAD_GATEWAY,
                    Completion::Unreachable("matrix-unreachable"),
                ),
                Error::NotSupported { .. } => (
                    StatusCode::CONFLICT,
                    Completion::Refused("matrix_capability_missing"),
                ),
                Error::StaleSignIn => (
                    StatusCode::UNAUTHORIZED,
                    Completion::Refused("stale-sign-in"),
                ),
                Error::Failed { .. } | Error::NotConfigured(_) => {
                    (StatusCode::BAD_GATEWAY, Completion::Failed)
                }
            };
            let body = if matches!(error, Error::Failed { .. }) {
                states::Panel::Error {
                    message: "Matrix could not complete this action.",
                    request_id: id,
                }
                .render()
            } else {
                page.error(&error)
            };
            completion.respond(result_page(page, status, action, target, &body, None).await)
        }
    }
}

fn success(id: &str, value: &Value) -> String {
    use super::status::{link, query_url};
    let journal = link(
        &query_url("/admin/matrix/journal", &[("request_id", id)]),
        "Matrix journal",
    );
    let mut html = format!("<p>Matrix answered successfully. {journal}</p>");
    if let Some(principal) = value.pointer("/principal/actor").and_then(Value::as_str) {
        let roles = value
            .pointer("/principal/roles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        html.push_str(&format!(
            "<p>Matrix principal <code>{}</code> ({})</p>",
            esc(principal),
            esc(&roles)
        ));
    }
    if let Some(reachable) = value.get("reachable").and_then(Value::as_bool) {
        html.push_str(if reachable {
            "<p>The source answered the probe.</p>"
        } else {
            "<p>The source did not answer the probe.</p>"
        });
    }
    if let (Some(passed), Some(failed)) = (
        value.get("passed").and_then(Value::as_u64),
        value.get("failed").and_then(Value::as_u64),
    ) {
        html.push_str(&format!(
            "<p>{passed} checks passed and {failed} failed.</p>"
        ));
    }
    if let Some(jobs) = value.get("jobs").and_then(Value::as_array) {
        html.push_str("<ul>");
        for job in jobs.iter().filter_map(Value::as_str) {
            let link = link(&format!("/admin/matrix/jobs/{}", path_segment(job)), job);
            html.push_str(&format!("<li>{link}</li>"));
        }
        html.push_str("</ul>");
    }
    html
}

fn audit_refusal(code: &str) -> String {
    if code.len() <= 96
        && !code.is_empty()
        && code
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_".contains(&byte))
    {
        code.into()
    } else {
        "matrix-refused".into()
    }
}

fn seed_draft(admin: &AdminCtx, target: &str) -> String {
    let token = if proxy(admin) {
        ""
    } else {
        r#"<label>Matrix rw token <input type="password" name="token" autocomplete="off" required></label>"#
    };
    format!(
        r#"<form class="action" method="post" action="/admin/matrix/author">{}<input type="hidden" name="source" value="{}">{token}<button name="step" value="seed">Start a contract draft from this</button></form>"#,
        crate::dashboard::csrf_field(admin),
        esc(target),
    )
}

#[allow(clippy::too_many_arguments)]
async fn call(
    action: Action,
    client: &Client,
    admin: &AdminCtx,
    id: &str,
    target: &str,
    decision_id: &str,
    reason: &str,
    token: Option<&Secret>,
    snapshot: Option<ReviewState>,
) -> ResultOf<Value> {
    fn json(value: impl serde::Serialize, id: &str) -> ResultOf<Value> {
        serde_json::to_value(value).map_err(|_| Error::Failed {
            request_id: id.into(),
        })
    }
    let missing_review = || Error::Failed {
        request_id: id.into(),
    };
    let reason = || (!reason.trim().is_empty()).then(|| reason.to_owned());
    match action {
        Action::Probe => json(client.probe(admin, id, target, token).await?, id),
        Action::Introspect => json(
            client.introspect(admin, id, target, false, token).await?,
            id,
        ),
        Action::Sync => json(client.sync(admin, id, target, token).await?, id),
        Action::DocumentSync => json(client.document_sync(admin, id, target, token).await?, id),
        Action::QueryDocumentRun => {
            let slice = snapshot
                .and_then(|review| review.slice)
                .ok_or_else(missing_review)?;
            json(
                client
                    .run_query_document(admin, id, target, slice, token)
                    .await?,
                id,
            )
        }
        Action::ResetPass => {
            let pass = snapshot
                .and_then(|snapshot| snapshot.pass)
                .ok_or_else(missing_review)?;
            json(
                client
                    .reset_pass(admin, id, target, Some(&pass), token)
                    .await?,
                id,
            )
        }
        Action::Acknowledge => json(
            client.acknowledge_denial(admin, id, target, token).await?,
            id,
        ),
        Action::VerifyContract | Action::VerifyMetric | Action::VerifyData => {
            let kind = action.verification().ok_or_else(missing_review)?;
            json(client.verify(admin, id, kind, target, token).await?, id)
        }
        Action::MappingRun => json(client.mapping_run(admin, id, target, token).await?, id),
        Action::Promote => {
            let request = PromoteRequest {
                decision_id: decision_id.into(),
                reason: reason(),
                expected_run: Some(
                    snapshot
                        .and_then(|snapshot| snapshot.run)
                        .ok_or_else(missing_review)?,
                ),
            };
            json(
                client.promote(admin, id, target, &request, token).await?,
                id,
            )
        }
        Action::Demote | Action::Rollback => {
            let request = DecisionRequest {
                decision_id: decision_id.into(),
                reason: reason(),
                expected_promotion: Some(
                    snapshot
                        .and_then(|snapshot| snapshot.promotion)
                        .ok_or_else(missing_review)?,
                ),
            };
            if matches!(action, Action::Demote) {
                json(client.demote(admin, id, target, &request, token).await?, id)
            } else {
                json(
                    client.rollback(admin, id, target, &request, token).await?,
                    id,
                )
            }
        }
    }
}

async fn result_page(
    page: &MatrixPage<'_>,
    status: StatusCode,
    action: Action,
    target: &str,
    outcome: &str,
    result: Option<&Value>,
) -> Response {
    let id = esc(&page.request_id);
    let complete = states::complete_result(
        &action.api(target),
        Cli::Mxctl,
        Some(&action.cli(target)),
        "",
        result,
    );
    let back = super::status::link(page.path, "Back");
    let body = section(
        "Action result",
        &format!("{outcome}<p>Request id <code>{id}</code></p><p>{back}</p>{complete}"),
    );
    page.render(status, body).await
}
