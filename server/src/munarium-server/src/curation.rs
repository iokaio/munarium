// SPDX-License-Identifier: Apache-2.0
//! Customer-authored records. Neither write updates the object it describes.
use crate::{
    body_budget::Room,
    error::{ApiError, CustomError},
    middleware::Uid,
    state::AppState,
};
use axum::{
    extract::{Query, State},
    http::HeaderMap,
    Extension, Json,
};
use munarium_access::{AccessCtx, SCOPE_QUERY, SCOPE_VOCABULARY};
use munarium_core::KernelError;
type Result<T, E = KernelError> = std::result::Result<T, E>;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use utoipa::ToSchema;

mod store;
pub(crate) use store::review;
use store::Store;

/// Only the in-process ServerApiService dispatch can set this extension.
#[derive(Clone)]
pub(crate) struct GrpcRequest;

/// The curation records, their limits and what a write checks with them.
pub(crate) struct Records {
    /// Absent with the memory store, which keeps the records in `memory`.
    pool: Option<sqlx::PgPool>,
    idempotency: Arc<crate::idempotency::Records>,
    fleet: Arc<crate::replica_fleet::FleetIdentity>,
    /// A session without use for this long has expired. Zero means never.
    session_idle_ttl_secs: u64,
    pub(crate) certified_max_records: usize,
    pub(crate) max_records: usize,
    pub(crate) text_bytes: usize,
    pub(crate) record_bytes: usize,
    memory: tokio::sync::Mutex<store::Memory>,
}

pub(crate) fn check_limits(
    certified: u64,
    records: u64,
    text: u64,
    record: u64,
) -> std::result::Result<(), String> {
    use munarium_limits::Limit;
    Limit::CertifiedRecords.check(certified)?;
    Limit::CurationRecords.check(records)?;
    Limit::CurationText.check(text)?;
    Limit::CurationRecord.check(record)?;
    if text > record {
        return Err("curation.text_bytes must not exceed curation.record_bytes".into());
    }
    Ok(())
}

impl Records {
    pub(crate) fn from_env(
        pool: Option<sqlx::PgPool>,
        idempotency: Arc<crate::idempotency::Records>,
        fleet: Arc<crate::replica_fleet::FleetIdentity>,
        session_idle_ttl_secs: u64,
    ) -> Result<Self> {
        use crate::settings::values;
        let certified_max_records = values::CERTIFIED_MAX_RECORDS
            .read()
            .map_err(KernelError::InvalidInput)?;
        let max_records = values::CURATION_MAX_RECORDS
            .read()
            .map_err(KernelError::InvalidInput)?;
        let text_bytes = values::CURATION_MAX_TEXT_BYTES
            .read()
            .map_err(KernelError::InvalidInput)?;
        let record_bytes = values::CURATION_MAX_RECORD_BYTES
            .read()
            .map_err(KernelError::InvalidInput)?;
        check_limits(
            certified_max_records as u64,
            max_records as u64,
            text_bytes as u64,
            record_bytes as u64,
        )
        .map_err(KernelError::InvalidInput)?;
        Ok(Self {
            pool,
            idempotency,
            fleet,
            session_idle_ttl_secs,
            certified_max_records,
            max_records,
            text_bytes,
            record_bytes,
            memory: Default::default(),
        })
    }
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum FeedbackCategory {
    Wrong,
    Outdated,
    Unsupported,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum RecordLink {
    Corrects(i64),
    Withdraws(i64),
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct AnswerFeedback {
    session_id: String,
    ordinal: i32,
    category: FeedbackCategory,
    note: Option<String>,
    link: Option<RecordLink>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(deny_unknown_fields)]
pub struct VocabularyProposal {
    collection_id: String,
    revision: i64,
    groups: Vec<Vec<String>>,
    reason: String,
    link: Option<RecordLink>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct CitationIdentity {
    collection: String,
    chunk_id: String,
    source_id: String,
    source_path: String,
    source_content_hash: String,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct TurnIndex {
    collection: String,
    index_version: String,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct FeedbackSnapshot {
    feedback: AnswerFeedback,
    runbook_ref: String,
    collections_searched: Vec<String>,
    source_ids: Vec<String>,
    indexes: Vec<TurnIndex>,
    citations: Vec<CitationIdentity>,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RecordContent {
    Answer(FeedbackSnapshot),
    Vocabulary(VocabularyProposal),
}

/// A name may be known even when an older record omitted how it was obtained.
#[derive(Clone, Copy, Default, Eq, PartialEq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub(crate) enum IdentityKind {
    #[default]
    Unknown,
    Asserted,
    Capability,
    Console,
}

#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct CurationRecord {
    id: i64,
    author: String,
    #[serde(default)]
    author_kind: IdentityKind,
    created_at: String,
    content: RecordContent,
}

#[derive(Serialize, ToSchema)]
pub struct CurationPage {
    records: Vec<CurationRecord>,
    next_after: Option<i64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageQuery {
    after: Option<i64>,
    limit: Option<usize>,
}

#[derive(Serialize)]
enum Submission {
    Answer(AnswerFeedback),
    Vocabulary(VocabularyProposal),
}

fn invalid(reason: &str) -> KernelError {
    KernelError::InvalidInput(reason.into())
}
fn missing() -> KernelError {
    KernelError::NotFound {
        kind: "curation record or target",
        id: "unavailable".into(),
    }
}
fn storage() -> KernelError {
    KernelError::Storage("curation storage failed".into())
}

impl Submission {
    fn validate(&self, limits: &Records) -> Result<()> {
        let text = match self {
            Self::Answer(input) => {
                if input.ordinal < 1 || input.session_id.trim().is_empty() {
                    return Err(invalid("a session and positive turn ordinal are required"));
                }
                input.note.as_deref().unwrap_or_default()
            }
            Self::Vocabulary(input) => {
                if input.collection_id.trim().is_empty()
                    || input.revision < 0
                    || input.reason.trim().is_empty()
                {
                    return Err(invalid(
                        "a collection, nonnegative revision and reason are required",
                    ));
                }
                crate::vocabulary_api::validate_groups(&input.groups)?;
                &input.reason
            }
        };
        if text.len() > limits.text_bytes || text.contains('\0') {
            return Err(invalid(
                "note or reason exceeds the byte limit or contains NUL",
            ));
        }
        Ok(())
    }
}

pub(crate) async fn caller(
    state: &AppState,
    headers: &HeaderMap,
    uid: &Uid,
    scope: &str,
) -> Result<AccessCtx, ApiError> {
    let access = crate::rest::data_plane_access(state, headers, &uid.0, scope).await?;
    if access.uid == "anonymous" || access.uid.trim().is_empty() {
        return Err(ApiError::Custom(CustomError::uid_required()));
    }
    Ok(access)
}

// Do not include deserializer diagnostics in problems. They may quote customer text.
fn decode<T>(input: Result<Json<T>, axum::extract::rejection::JsonRejection>) -> Result<T> {
    input
        .map(|Json(v)| v)
        .map_err(|_| invalid("invalid record body"))
}

async fn create(
    state: &AppState,
    headers: HeaderMap,
    uid: Uid,
    grpc: bool,
    input: Submission,
) -> Result<Json<CurationRecord>, ApiError> {
    let scope = match &input {
        Submission::Answer(_) => SCOPE_QUERY,
        Submission::Vocabulary(_) => SCOPE_VOCABULARY,
    };
    let access = caller(state, &headers, &uid, scope).await?;
    if access.jti.starts_with("grant-") {
        return Err(KernelError::Forbidden("a read grant cannot submit feedback".into()).into());
    }
    let key = headers
        .get("idempotency-key")
        .and_then(|v| v.to_str().ok())
        .filter(|s| !s.trim().is_empty() && s.len() <= 256)
        .ok_or_else(|| invalid("Idempotency-Key must be 1 to 256 bytes"))?;
    let body = serde_json::to_vec(&(&access.uid, &input)).map_err(|_| storage())?;
    if body.len() > state.curation.record_bytes {
        return Err(invalid("record exceeds the byte limit").into());
    }
    input.validate(&state.curation)?;
    let plane = if grpc { "grpc" } else { "rest" };
    let hash = format!("{plane}:curation:{}", crate::state::request_hash(&body));
    Ok(Json(
        state.curation.append(&access, key, &hash, input).await?,
    ))
}

/// Flag a turn in your own session.
///
/// Requires `query` and access to every searched collection. The Server
/// takes the runbook, indexes and citation identities from the stored turn.
#[utoipa::path(post,path="/v1/answer-feedback",params(("Idempotency-Key"=String,Header)),request_body=AnswerFeedback,responses((status=200,body=CurationRecord)),tag="curation")]
pub async fn create_answer_feedback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    grpc: Option<Extension<GrpcRequest>>,
    input: Result<Json<AnswerFeedback>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<CurationRecord>, ApiError> {
    create(
        &state,
        headers,
        uid,
        grpc.is_some(),
        Submission::Answer(decode(input)?),
    )
    .await
}

#[utoipa::path(post,path="/v1/vocabulary-proposals",params(("Idempotency-Key"=String,Header)),request_body=VocabularyProposal,responses((status=200,body=CurationRecord)),tag="curation")]
pub async fn create_vocabulary_proposal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    grpc: Option<Extension<GrpcRequest>>,
    input: Result<Json<VocabularyProposal>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<CurationRecord>, ApiError> {
    create(
        &state,
        headers,
        uid,
        grpc.is_some(),
        Submission::Vocabulary(decode(input)?),
    )
    .await
}

async fn list(
    state: &AppState,
    headers: HeaderMap,
    uid: Uid,
    scope: &str,
    query: Result<Query<PageQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<(Extension<Room>, Json<CurationPage>), ApiError> {
    let access = caller(state, &headers, &uid, scope).await?;
    let Query(query) = query.map_err(|_| invalid("invalid record page"))?;
    let after = query.after.unwrap_or(0);
    let limit = query.limit.unwrap_or(25);
    if after < 0 || !(1..=100).contains(&limit) {
        return Err(invalid("after must be nonnegative and limit must be 1 to 100").into());
    }
    let most = store::page_memory(state.curation.record_bytes, limit);
    let room = state.memory.room(most, crate::body_budget::FEWER_ROWS)?;
    let mut store = Store::open(&state.curation, &access.tenant_id, false).await?;
    let batch = store::batch_size(state.curation.record_bytes);
    let page = store.page(&access, scope, after, limit, batch).await?;
    Ok((Extension(room), Json(page)))
}

/// List answer feedback in increasing record id order.
///
/// With `query` alone, only your own flags count toward the page and cursor.
/// Reading another author's flags also requires `vocabulary` and current
/// clearance for every searched collection. Only the author can read flags
/// with no searched collections. Runbook and retention checks always apply.
#[utoipa::path(get,path="/v1/answer-feedback",params(("after"=Option<i64>,Query),("limit"=Option<usize>,Query)),responses((status=200,body=CurationPage)),tag="curation")]
pub async fn list_answer_feedback(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    query: Result<Query<PageQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<(Extension<Room>, Json<CurationPage>), ApiError> {
    list(&state, headers, uid, SCOPE_QUERY, query).await
}

#[utoipa::path(get,path="/v1/vocabulary-proposals",params(("after"=Option<i64>,Query),("limit"=Option<usize>,Query)),responses((status=200,body=CurationPage)),tag="curation")]
pub async fn list_vocabulary_proposals(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Extension(uid): Extension<Uid>,
    query: Result<Query<PageQuery>, axum::extract::rejection::QueryRejection>,
) -> Result<(Extension<Room>, Json<CurationPage>), ApiError> {
    list(&state, headers, uid, SCOPE_VOCABULARY, query).await
}
