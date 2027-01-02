// SPDX-License-Identifier: Apache-2.0
//! Stateless Matrix authoring. A review binds the draft bytes and the registry
//! revision to the console session. Matrix enforces the revision on apply.

use super::{section, MatrixPage};
use crate::{
    charts::esc,
    console_audit::{Attempt, Completion, MatrixAuthorAction as Action, ServerAction},
    dashboard::{action_plan, csrf_field, inventory::urlencode, plan_ok, states, Secret},
    matrix_mgmt::{
        check_reviewed_asset_apply, AssetApplyReview, AssetKind, Client, Error, ResultOf,
    },
    state::AppState,
    textdiff,
};
use axum::{
    extract::{Form, Query, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{fmt::Write, sync::Arc};

const PATH: &str = "/admin/matrix/author";
const TITLE: &str = "Matrix author";
const ACTIVE: &str = "matrix author";
const MAX_DRAFT: usize = 256 * 1024;
const SEED: &str = "author-seed";

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(PATH, routing::get(get).post(edit))
        .route("/admin/matrix/author/export", routing::post(export))
        .route(
            "/admin/matrix/author/apply",
            routing::get(apply_get).post(apply),
        )
}

#[derive(Deserialize)]
struct Load {
    kind: Option<String>,
    name: Option<String>,
}

#[derive(Deserialize)]
struct Identity {
    kind: String,
    metadata: Metadata,
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    version: u32,
}

impl Identity {
    fn read(yaml: &str) -> Option<Self> {
        let asset: Self = serde_saphyr::from_str_with_options(
            yaml,
            serde_saphyr::options! {
                merge_keys: serde_saphyr::MergeKeyPolicy::AsOrdinary,
                with_snippet: false,
            },
        )
        .ok()?;
        (valid_asset_name(&asset.metadata.name) && asset.asset_kind().is_some()).then_some(asset)
    }

    fn asset_kind(&self) -> Option<AssetKind> {
        asset_kind(&self.kind)
    }

    fn target(&self) -> String {
        format!("{}@{}", self.metadata.name, self.metadata.version)
    }

    fn revision(&self, yaml: &str, latest: &str) -> String {
        format!("{}:{latest}:{}", self.kind, hash(yaml))
    }
}

fn asset_kind(kind: &str) -> Option<AssetKind> {
    Some(match kind {
        "DataSource" => AssetKind::DataSource,
        "DocumentSource" => AssetKind::DocumentSource,
        "QueryContract" => AssetKind::Contract,
        "QueryDocument" => AssetKind::QueryDocument,
        "MetricView" => AssetKind::MetricView,
        "DataView" => AssetKind::DataView,
        "ClaimMapping" => AssetKind::Mapping,
        _ => return None,
    })
}

fn valid_asset_name(name: &str) -> bool {
    !name.trim().is_empty() && !name.contains(['@', ' ']) && name == name.to_lowercase()
}

fn source_name(name: &str) -> bool {
    valid_asset_name(name) && name != "." && name != ".."
}

fn hash(yaml: &str) -> String {
    format!("{:x}", Sha256::digest(yaml.as_bytes()))
}

fn hidden(name: &str, value: &str) -> String {
    format!(
        r#"<input type="hidden" name="{name}" value="{}">"#,
        esc(value)
    )
}

fn action_context(id: &str, decision: Option<&str>, api: &str, cli: &str) -> String {
    let detail = decision.map_or_else(String::new, |id| {
        format!("<p>Decision ID <code>{}</code></p>", esc(id))
    });
    section(
        "Complete result",
        &format!(
            r#"<p>Request ID <code>{id}</code> · <a href="/admin/matrix/journal?request_id={id}">Matrix journal</a></p>{detail}<p>API <code>{}</code></p><p>CLI <code>{}</code></p>"#,
            esc(api),
            esc(cli)
        ),
    )
}

async fn open<'a>(state: &'a AppState, headers: &HeaderMap) -> Result<MatrixPage<'a>, Response> {
    MatrixPage::open(state, headers, PATH, ACTIVE, TITLE).await
}

async fn start(
    state: &AppState,
    page: &MatrixPage<'_>,
    action: Action,
    target: Option<&str>,
    decision: Option<(&str, Option<&str>)>,
) -> Result<Attempt, Response> {
    let admin = &page.admin;
    if !page.admin.custom_action_allowed(action.key()) {
        return Err(StatusCode::FORBIDDEN.into_response());
    }
    match state
        .console_audit
        .begin(
            &admin.tenant,
            admin.session.as_deref(),
            admin.operator.as_ref().map_or(
                if admin.bootstrap {
                    crate::dashboard::SignInKind::Bootstrap
                } else {
                    crate::dashboard::SignInKind::Token
                },
                |operator| operator.sign_in,
            ),
            admin.operator.as_ref(),
            ServerAction::MatrixAuthor {
                action,
                target,
                decision,
            },
        )
        .await
    {
        Ok(attempt) => Ok(attempt),
        Err(_) => Err(page
            .render(
                StatusCode::SERVICE_UNAVAILABLE,
                "<p>Console action audit is unavailable.</p>".into(),
            )
            .await),
    }
}

fn matrix_failure(error: &Error) -> (StatusCode, Completion) {
    match error {
        Error::Refused { code, .. } if matches!(code.as_str(), "stale_review" | "stale-review") => {
            (StatusCode::CONFLICT, Completion::Refused("stale_review"))
        }
        Error::Refused { .. } => (StatusCode::FORBIDDEN, Completion::Refused("matrix-refused")),
        Error::NotSupported { .. } => (
            StatusCode::CONFLICT,
            Completion::Refused("matrix-capability-missing"),
        ),
        Error::StaleSignIn => (
            StatusCode::UNAUTHORIZED,
            Completion::Refused("stale-sign-in"),
        ),
        Error::Unreachable {
            outcome_unknown: true,
            ..
        } => (StatusCode::BAD_GATEWAY, Completion::Unknown),
        Error::Unreachable { .. } => (
            StatusCode::BAD_GATEWAY,
            Completion::Unreachable("matrix-unreachable"),
        ),
        Error::NotConfigured(_) => (StatusCode::SERVICE_UNAVAILABLE, Completion::Failed),
        Error::Failed { .. } => (StatusCode::BAD_GATEWAY, Completion::Failed),
    }
}

fn oversized(yaml: &str) -> bool {
    yaml.len() > MAX_DRAFT
}

fn size_refusal() -> String {
    r#"<p class="notice" data-state="refused">The draft exceeds 256 KiB.</p>"#.into()
}

fn editor(page: &MatrixPage<'_>, yaml: &str, notices: &str) -> String {
    if page.admin.read_only() {
        return format!(
            "{notices}<p>This sign-in can view the console but cannot author assets.</p>"
        );
    }
    let csrf = csrf_field(&page.admin);
    let mut body = format!(
        r#"{notices}<p>Authoring is easier on a wide screen.</p><form method="post" action="{PATH}">{csrf}<label>Asset YAML<textarea name="yaml" rows="18" style="width:100%;max-width:100%;overflow:auto" wrap="off">{}</textarea></label><button name="step" value="validate">Validate and diff</button></form>"#,
        esc(yaml)
    );
    body.push_str(&format!(
        r#"<form method="get" action="{PATH}"><label>Kind <select name="kind"><option>DataSource</option><option>DocumentSource</option><option>QueryContract</option><option>QueryDocument</option><option>MetricView</option><option>DataView</option><option>ClaimMapping</option></select></label><label>Applied asset name or name@version <input name="name" required></label><button>Load applied YAML</button></form>"#,
    ));
    body
}

async fn seed_form(page: &MatrixPage<'_>) -> String {
    let result = async {
        let client = page.client().await?;
        let version = client.version(&page.request_id).await?;
        if !version.capabilities.iter().flatten().any(|cap| cap == SEED) {
            return Err(Error::NotSupported { feature: SEED, version: version.version });
        }
        if page.admin.operator_token.is_some()
            && !crate::matrix_mgmt::ActionRole::Rw
                .granted_in(&client.whoami(&page.admin, &page.request_id).await?.roles)
        {
            return Ok("<p>Your Matrix role does not include rw.</p>".into());
        }
        let sources = client.assets(&page.admin, &page.request_id, AssetKind::DataSource, false).await?;
        if sources.assets.is_empty() {
            return Ok(r#"<p data-state="empty">Apply a data source in Matrix before seeding a contract.</p>"#.into());
        }
        let options: String = sources.assets.iter().map(|asset| {
            format!(r#"<option value="{}">{}</option>"#, esc(&asset.name), esc(&asset.name))
        }).collect();
        Ok(format!(
            r#"<div data-state="ok"><form method="post" action="{PATH}">{}<label>Data source <select name="source">{options}</select></label>{}<button name="step" value="seed">Seed contract</button></form></div>"#,
            csrf_field(&page.admin), token_field(page)
        ))
    }.await;
    page.panel(result, |body| body)
}

fn token_field(page: &MatrixPage<'_>) -> &'static str {
    if page.admin.operator_token.is_some() {
        ""
    } else {
        r#"<label>Matrix rw token <input type="password" name="token" autocomplete="off" required></label>"#
    }
}

async fn get(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(load): Query<Load>,
) -> Response {
    let page = match open(&state, &headers).await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let mut yaml = String::new();
    let mut notice = String::new();
    let mut status = StatusCode::OK;
    if page.admin.read_only() {
        let notice = page
            .client()
            .await
            .err()
            .map_or_else(String::new, |error| page.error(&error));
        return page.render(status, editor(&page, "", &notice)).await;
    }
    if let (Some(kind), Some(name)) = (load.kind, load.name) {
        let valid = name.split_once('@').map_or_else(
            || valid_asset_name(&name),
            |(name, version)| valid_asset_name(name) && version.parse::<u32>().is_ok(),
        );
        if let Some(kind) = asset_kind(&kind).filter(|_| valid) {
            let result = async {
                page.client()
                    .await?
                    .asset_yaml(&page.admin, &page.request_id, kind, &name)
                    .await
            }
            .await;
            match result {
                Ok(value) if !oversized(&value) => yaml = value,
                Ok(_) => {
                    status = StatusCode::PAYLOAD_TOO_LARGE;
                    notice = size_refusal();
                }
                Err(error) => {
                    status = matrix_failure(&error).0;
                    notice = page.error(&error);
                }
            }
        } else {
            status = StatusCode::UNPROCESSABLE_ENTITY;
            notice = "<p>Choose an asset kind and enter a valid asset reference.</p>".into();
        }
    }
    notice.push_str(&seed_form(&page).await);
    page.render(status, editor(&page, &yaml, &notice)).await
}

#[derive(Deserialize)]
struct Edit {
    #[serde(default)]
    _csrf: String,
    #[serde(default)]
    yaml: String,
    #[serde(default)]
    source: String,
    token: Option<String>,
    step: EditStep,
}

#[derive(Clone, Copy, Deserialize, PartialEq)]
#[serde(rename_all = "snake_case")]
enum EditStep {
    Seed,
    Validate,
}

fn post_refusal(page: &MatrixPage<'_>, refusal: states::FormRefusal) -> Response {
    states::refusal_page(
        &page.admin,
        ACTIVE,
        TITLE,
        refusal,
        (PATH, "Author an asset"),
    )
}

async fn edit(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<Edit>,
) -> Response {
    let page = match open(&state, &headers).await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let csrf = states::check_tier_a(&page.admin, &form._csrf);
    let action = match form.step {
        EditStep::Seed => Action::Seed,
        EditStep::Validate => Action::Validate,
    };
    let identity = (form.step == EditStep::Validate && !oversized(&form.yaml) && csrf.is_ok())
        .then(|| Identity::read(&form.yaml))
        .flatten();
    let asset_target = identity.as_ref().map(Identity::target);
    let target = match form.step {
        EditStep::Seed => {
            (csrf.is_ok() && source_name(&form.source)).then_some(form.source.as_str())
        }
        EditStep::Validate => asset_target.as_deref(),
    };
    let attempt = match start(&state, &page, action, target, None).await {
        Ok(attempt) => attempt,
        Err(response) => return response,
    };
    let id = attempt.id().to_string();
    let (completion, response) = if let Err(refusal) = csrf {
        (
            Completion::Refused("form-refused"),
            post_refusal(&page, refusal),
        )
    } else if oversized(&form.yaml) {
        (
            Completion::Refused("matrix-draft-too-large"),
            page.render(StatusCode::PAYLOAD_TOO_LARGE, size_refusal())
                .await,
        )
    } else {
        match form.step {
            EditStep::Seed => seed(&page, &id, form).await,
            EditStep::Validate => validate(&page, &id, form, identity).await,
        }
    };
    attempt
        .finish_response(&state.console_audit, completion, response)
        .await
}

async fn seed(page: &MatrixPage<'_>, id: &str, form: Edit) -> (Completion, Response) {
    let mut status = StatusCode::UNPROCESSABLE_ENTITY;
    let mut outcome = Completion::Refused("invalid-source");
    let mut yaml = String::new();
    let mut notice = "<p>Choose a valid data source.</p>".into();
    if source_name(&form.source) {
        let token = form.token.map(Secret::new);
        let result = async {
            client_for(page)?
                .introspect(&page.admin, id, &form.source, true, token.as_ref())
                .await
        }
        .await;
        match result {
            Ok(report) => match report.draft_contract_yaml {
                Some(draft) if !oversized(&draft) => {
                    yaml = draft;
                    notice = r#"<p data-state="ok">Contract draft seeded.</p>"#.into();
                    status = StatusCode::OK;
                    outcome = Completion::Ok;
                }
                Some(_) => {
                    notice = size_refusal();
                    status = StatusCode::PAYLOAD_TOO_LARGE;
                    outcome = Completion::Refused("matrix-draft-too-large");
                }
                None => {
                    notice = "<p>Matrix returned no contract draft.</p>".into();
                    status = StatusCode::BAD_GATEWAY;
                    outcome = Completion::Failed;
                }
            },
            Err(error) => {
                (status, outcome) = matrix_failure(&error);
                notice = page.error(&error);
            }
        }
    }
    let mut body = editor(page, &yaml, &notice);
    body.push_str(&action_context(
        id,
        None,
        "POST /v1/datasources/{name}/introspect?draft=contract",
        "mxctl introspect <source> --draft",
    ));
    (outcome, page.render(status, body).await)
}

fn client_for<'a>(page: &MatrixPage<'a>) -> ResultOf<&'a Client> {
    page.client
        .ok_or(Error::NotConfigured("MUNARIUM_MATRIX_BASE_URL"))
}

async fn comparison(
    page: &MatrixPage<'_>,
    client: &Client,
    id: &str,
    kind: AssetKind,
    name: &str,
) -> ResultOf<(Option<u32>, String)> {
    let list = client.assets(&page.admin, id, kind, false).await?;
    match list
        .assets
        .iter()
        .filter(|asset| asset.name == name)
        .map(|asset| asset.version)
        .max()
    {
        None => Ok((None, String::new())),
        Some(version) => {
            let yaml = client
                .asset_yaml(&page.admin, id, kind, &format!("{name}@{version}"))
                .await?;
            Ok((Some(version), yaml))
        }
    }
}

async fn validate(
    page: &MatrixPage<'_>,
    id: &str,
    form: Edit,
    identity: Option<Identity>,
) -> (Completion, Response) {
    let complete = action_context(
        id,
        None,
        "POST /v1/assets/validate",
        "mxctl validate -f <file.yaml> --remote",
    );
    let result = async {
        let client = client_for(page)?;
        let findings = client.validate(&page.admin, id, form.yaml.clone()).await?;
        let comparison = if let Some((asset, kind)) =
            identity.and_then(|asset| asset.asset_kind().map(|kind| (asset, kind)))
        {
            Some((
                comparison(page, client, id, kind, &asset.metadata.name).await?,
                asset,
            ))
        } else {
            None
        };
        Ok((client, findings, comparison))
    }
    .await;
    let (client, report, comparison) = match result {
        Ok(result) => result,
        Err(error) => {
            let (status, completion) = matrix_failure(&error);
            let mut body = editor(page, &form.yaml, &page.error(&error));
            body.push_str(&complete);
            return (completion, page.render(status, body).await);
        }
    };
    let mut findings = if report.valid {
        r#"<p data-state="ok">Draft is valid.</p>"#.to_owned()
    } else {
        r#"<p data-state="refused">Draft is invalid.</p>"#.to_owned()
    };
    if !report.findings.is_empty() {
        findings.push_str("<ul>");
        for item in report.findings {
            let line = item
                .line
                .map_or_else(|| "Line unavailable".into(), |line| format!("Line {line}"));
            let _ = write!(
                findings,
                "<li>{line} · <code>{}</code> {} {}</li>",
                esc(&item.code),
                esc(&item.path),
                esc(&item.message)
            );
        }
        findings.push_str("</ul>");
    }
    let mut notice = section("Validation", &findings);
    if let Some(((latest, old), asset)) = comparison {
        let baseline = latest.map_or_else(
            || "No applied version".into(),
            |version| format!("Applied version {version}"),
        );
        let diff = textdiff::unified(&old, &form.yaml);
        notice.push_str(&section(
            "Diff",
            &format!("<p>{baseline}</p><pre><code>{}</code></pre>", esc(&diff)),
        ));
        if report.valid {
            let capability = client
                .version(id)
                .await
                .and_then(|version| check_reviewed_asset_apply(&version));
            let can_apply = match capability {
                Ok(()) => {
                    if page.admin.operator_token.is_some() {
                        match client.whoami(&page.admin, id).await {
                            Ok(who)
                                if crate::matrix_mgmt::ActionRole::Rw.granted_in(&who.roles) =>
                            {
                                true
                            }
                            Ok(_) => {
                                notice.push_str("<p>Your Matrix role does not include rw.</p>");
                                false
                            }
                            Err(error) => {
                                notice.push_str(&page.error(&error));
                                false
                            }
                        }
                    } else {
                        true
                    }
                }
                Err(error) => {
                    notice.push_str(&page.error(&error));
                    false
                }
            };
            notice.push_str(&export_button(page, &asset, &form.yaml));
            if can_apply {
                notice.push_str(&apply_review(page, &asset, &form.yaml, latest));
            }
        }
    }
    let mut body = editor(page, &form.yaml, &notice);
    body.push_str(&complete);
    let outcome = if report.valid {
        Completion::Ok
    } else {
        Completion::Refused("matrix-asset-invalid")
    };
    (outcome, page.render(StatusCode::OK, body).await)
}

fn export_button(page: &MatrixPage<'_>, asset: &Identity, yaml: &str) -> String {
    let plan = action_plan(
        &page.admin,
        Action::Export.key(),
        &asset.target(),
        &asset.revision(yaml, ""),
    );
    format!(
        r#"<form method="post" action="{PATH}/export">{}{}{}<button>Export for git</button></form>"#,
        csrf_field(&page.admin),
        hidden("draft", &URL_SAFE_NO_PAD.encode(yaml)),
        hidden("plan", &plan),
    )
}

fn apply_review(
    page: &MatrixPage<'_>,
    asset: &Identity,
    yaml: &str,
    latest: Option<u32>,
) -> String {
    let target = asset.target();
    let latest = latest.map_or_else(|| "absent".to_owned(), |version| version.to_string());
    let plan = action_plan(
        &page.admin,
        Action::Apply.key(),
        &target,
        &asset.revision(yaml, &latest),
    );
    section(
        "Apply in place",
        &format!(
            r#"<details><summary>Review apply in place</summary><p>Apply <code>{}</code> of kind <code>{}</code>. Reviewed latest version <code>{latest}</code>. Applying raises the drift flag until this asset is applied from git.</p><form method="post" action="{PATH}/apply">{}{}{}{}<label>Type {} <input name="typed" required></label><label>Decision ID <input name="decision_id" maxlength="128" required></label><label>Reason <textarea name="reason" maxlength="512" required></textarea></label>{}<button>Apply in place</button></form></details>"#,
            esc(&target),
            esc(&asset.kind),
            csrf_field(&page.admin),
            hidden("draft", &URL_SAFE_NO_PAD.encode(yaml)),
            hidden("latest", &latest),
            hidden("plan", &plan),
            esc(&target),
            token_field(page)
        ),
    )
}

#[derive(Deserialize)]
struct Export {
    #[serde(default)]
    _csrf: String,
    draft: String,
    plan: String,
    download: Option<Download>,
}

#[derive(Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Download {
    Yaml,
    Manifest,
}

fn decode(draft: &str) -> Result<String, StatusCode> {
    if draft.len() > (MAX_DRAFT * 4).div_ceil(3) {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    let bytes = URL_SAFE_NO_PAD
        .decode(draft)
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
    if bytes.len() > MAX_DRAFT {
        return Err(StatusCode::PAYLOAD_TOO_LARGE);
    }
    String::from_utf8(bytes).map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)
}

fn invalid_draft(status: StatusCode) -> String {
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        size_refusal()
    } else {
        "<p>The draft reference is invalid. Validate the draft again.</p>".into()
    }
}

async fn export(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(form): Form<Export>,
) -> Response {
    let page = match open(&state, &headers).await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let attempt = match start(&state, &page, Action::Export, None, None).await {
        Ok(attempt) => attempt,
        Err(response) => return response,
    };
    let id = attempt.id().to_string();
    let (completion, response) = export_result(&page, &id, form).await;
    attempt
        .finish_response(&state.console_audit, completion, response)
        .await
}

async fn export_result(page: &MatrixPage<'_>, id: &str, form: Export) -> (Completion, Response) {
    if let Err(refusal) = states::check_tier_a(&page.admin, &form._csrf) {
        return (
            Completion::Refused("form-refused"),
            post_refusal(page, refusal),
        );
    }
    let yaml = match decode(&form.draft) {
        Ok(yaml) => yaml,
        Err(status) => {
            return (
                Completion::Refused("invalid-draft"),
                page.render(status, invalid_draft(status)).await,
            )
        }
    };
    let Some(asset) = Identity::read(&yaml) else {
        return (
            Completion::Refused("invalid-draft"),
            page.render(
                StatusCode::UNPROCESSABLE_ENTITY,
                invalid_draft(StatusCode::UNPROCESSABLE_ENTITY),
            )
            .await,
        );
    };
    if !plan_ok(
        &page.admin,
        Action::Export.key(),
        &asset.target(),
        &asset.revision(&yaml, ""),
        &form.plan,
    ) {
        return (
            Completion::Refused("stale-plan"),
            post_refusal(page, states::FormRefusal::StalePlan),
        );
    }
    let filename = format!(
        "{}@{}.yaml",
        urlencode(&asset.metadata.name).replace('%', "_"),
        asset.metadata.version
    );
    let manifest = format!("{}  {filename}\n", hash(&yaml));
    let response = match form.download {
        Some(Download::Yaml) => attachment("text/yaml; charset=utf-8", &filename, yaml),
        Some(Download::Manifest) => attachment(
            "text/plain; charset=utf-8",
            &format!("{filename}.sha256"),
            manifest,
        ),
        None => {
            let body = format!(
                r#"<p>File <code>{}</code></p><form method="post" action="{PATH}/export">{}{}{}<button name="download" value="yaml">Download YAML</button><button name="download" value="manifest">Download SHA-256 manifest</button></form><pre><code>{}</code></pre><pre><code>{}</code></pre><p><a href="{PATH}">Author another asset</a></p>{}"#,
                esc(&filename),
                csrf_field(&page.admin),
                hidden("draft", &form.draft),
                hidden("plan", &form.plan),
                esc(&manifest),
                esc(&yaml),
                action_context(
                    id,
                    None,
                    "POST /v1/assets/validate, then save the YAML",
                    "mxctl validate -f <file.yaml> --remote"
                ),
            );
            page.render(StatusCode::OK, body).await
        }
    };
    (Completion::Ok, response)
}

fn attachment(media: &'static str, filename: &str, body: String) -> Response {
    (
        [
            (header::CONTENT_TYPE, media.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!(r#"attachment; filename="{filename}""#),
            ),
            (header::CACHE_CONTROL, "no-store".to_owned()),
            (header::X_CONTENT_TYPE_OPTIONS, "nosniff".to_owned()),
        ],
        body,
    )
        .into_response()
}

async fn apply_get(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let page = match open(&state, &headers).await {
        Ok(page) => page,
        Err(response) => return response,
    };
    page.render(
        StatusCode::OK,
        format!(r#"<p><a href="{PATH}">Validate a draft</a> to review an apply.</p>"#),
    )
    .await
}

#[derive(Deserialize)]
struct Apply {
    #[serde(default)]
    _csrf: String,
    draft: String,
    latest: String,
    plan: String,
    #[serde(default)]
    typed: String,
    #[serde(default)]
    decision_id: String,
    #[serde(default)]
    reason: String,
    token: Option<String>,
}

fn valid_decision(decision: &str) -> bool {
    !decision.is_empty()
        && decision.len() <= 128
        && decision.bytes().all(|b| (b' '..=b'~').contains(&b))
}

fn valid_reason(reason: &str) -> bool {
    !reason.is_empty() && reason.len() <= 512 && HeaderValue::from_str(reason).is_ok()
}

async fn apply(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Form(mut form): Form<Apply>,
) -> Response {
    form.decision_id = form.decision_id.trim().to_owned();
    // Fold line breaks so the textarea fits in a single HTTP header.
    form.reason = form
        .reason
        .trim()
        .replace("\r\n", "\n")
        .replace(['\r', '\n'], " ");
    let page = match open(&state, &headers).await {
        Ok(page) => page,
        Err(response) => return response,
    };
    let csrf = states::check_tier_a(&page.admin, &form._csrf);
    let draft = if csrf.is_ok() {
        decode(&form.draft)
    } else {
        Err(StatusCode::FORBIDDEN)
    };
    let identity = draft.as_ref().ok().and_then(|yaml| Identity::read(yaml));
    let target = identity.as_ref().map(Identity::target);
    let decision = (csrf.is_ok() && valid_decision(&form.decision_id)).then(|| {
        (
            form.decision_id.as_str(),
            valid_reason(&form.reason).then_some(form.reason.as_str()),
        )
    });
    let attempt = match start(&state, &page, Action::Apply, target.as_deref(), decision).await {
        Ok(attempt) => attempt,
        Err(response) => return response,
    };
    let id = attempt.id().to_string();
    let (completion, response) = match (csrf, draft, identity, target) {
        (Err(refusal), _, _, _) => (
            Completion::Refused("form-refused"),
            post_refusal(&page, refusal),
        ),
        (_, Ok(yaml), Some(identity), Some(target)) => {
            apply_result(&page, &id, &form, yaml, &identity, &target).await
        }
        (_, result, _, _) => {
            let status = result.err().unwrap_or(StatusCode::UNPROCESSABLE_ENTITY);
            (
                Completion::Refused("invalid-draft"),
                page.render(status, invalid_draft(status)).await,
            )
        }
    };
    attempt
        .finish_response(&state.console_audit, completion, response)
        .await
}

async fn apply_result(
    page: &MatrixPage<'_>,
    id: &str,
    form: &Apply,
    yaml: String,
    asset: &Identity,
    target: &str,
) -> (Completion, Response) {
    let revision = asset.revision(&yaml, &form.latest);
    if let Err(refusal) = states::check_tier_c(
        &page.admin,
        &form._csrf,
        Action::Apply.key(),
        target,
        &revision,
        &form.plan,
        &form.typed,
    ) {
        return (
            Completion::Refused("form-refused"),
            post_refusal(page, refusal),
        );
    }
    let latest = if form.latest == "absent" {
        Some(None)
    } else {
        form.latest.parse().ok().map(Some)
    };
    let Some(latest) =
        latest.filter(|_| valid_decision(&form.decision_id) && valid_reason(&form.reason))
    else {
        return (Completion::Refused("invalid-decision"), page.render(StatusCode::UNPROCESSABLE_ENTITY,
            "<p>Enter a decision ID of up to 128 printable ASCII characters and a reason up to 512 bytes.</p>".into()).await);
    };
    let token = form.token.clone().map(Secret::new);
    let result = async {
        client_for(page)?
            .apply(
                &page.admin,
                id,
                yaml.clone(),
                AssetApplyReview {
                    decision_id: &form.decision_id,
                    reason: &form.reason,
                    latest,
                },
                token.as_ref(),
            )
            .await
    }
    .await;
    let (status, completion, mut body) = match result {
        Ok(result) => (
            StatusCode::OK,
            Completion::Ok,
            format!(
                r#"<p data-state="ok">Matrix applied <code>{}</code>. See the <a href="/admin/matrix/registry">registry</a> for drift.</p><p>Reason {}</p>"#,
                esc(&result.asset_ref),
                esc(form.reason.trim())
            ),
        ),
        Err(error) => {
            let (status, completion) = matrix_failure(&error);
            let mut body = page.error(&error);
            if status == StatusCode::CONFLICT {
                body.push_str(&editor(
                    page,
                    &yaml,
                    "<p>Validate the draft again to review the current registry version.</p>",
                ));
            }
            (status, completion, body)
        }
    };
    body.push_str(&action_context(
        id,
        Some(&form.decision_id),
        "POST /v1/assets",
        "mxctl apply -f <file.yaml>",
    ));
    (completion, page.render(status, body).await)
}
