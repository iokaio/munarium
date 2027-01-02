// SPDX-License-Identifier: Apache-2.0
//! Generated from OpenAPI by scripts/generate_client_models.py.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub type CapabilityReason = String;
pub type CapabilityStatus = String;
pub type ClaimStatusDto = String;
pub type ClaimTypeDto = String;
pub type CollectionAvailabilityDto = String;
pub type Continuity = String;
pub type Coverage = String;
pub type FeedbackCategory = String;
pub type GrantKind = String;
pub type IdentityKind = String;
pub type MonetaryBasis = String;
pub type ProvenanceDto = String;
pub type SeverityDto = String;
pub type StatusState = String;
pub type StoreSupport = String;
pub type UsageSource = String;
pub type Value = serde_json::Value;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AccessModelRoute {
    pub access_level: i32,
    pub enabled: bool,
    pub max_context_characters: u64,
    pub max_output_tokens: u32,
    pub provider: String,
    pub tier: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Action {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdmissionPoolUsage {
    pub capacity: u64,
    pub in_use: u64,
    pub plane: String,
    pub pool: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnchorDto {
    pub detail_key: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locked_at_scope: Option<String>,
    pub locked_value: String,
    pub seq: u64,
    pub status: String,
    pub version_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnchorsResponse {
    pub anchors: Vec<AnchorDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerCitation {
    pub id: String,
    pub quote: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerContent {
    pub answer: String,
    pub citations: Vec<AnswerCitation>,
    pub status: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerFeedback {
    pub category: FeedbackCategory,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<RecordLink>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub ordinal: i32,
    pub session_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerPage {
    pub items: Vec<AnswerReview>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_after: Option<i64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_collection: Option<bool>,
    pub question: String,
    pub sources: Vec<AnswerSource>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerResponse {
    pub api_version: String,
    pub content: AnswerContent,
    pub input_tokens: u64,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_context: Option<ModelContextDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_collection: Option<MultiCollectionDto>,
    pub output_tokens: u64,
    pub provider: String,
    pub references: Vec<SourceReference>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerReview {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<serde_json::Value>,
    pub author: String,
    pub collections: Vec<String>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    pub history: Vec<serde_json::Value>,
    pub id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub withdrawal: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AnswerSource {
    pub collection: String,
    pub id: String,
    pub index_version: String,
    pub source_content_hash: String,
    pub source_id: String,
    pub source_path: String,
    pub text: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendEventsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_text: Option<String>,
    pub claims: Vec<ProposeClaimRequest>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_head: Option<u64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppendEventsResponse {
    pub claims: Vec<ClaimDto>,
    pub findings: Vec<GateFindingDto>,
    pub head_seq: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplicationCommand {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub registration: Option<Registration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload: Option<WorkloadBinding>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workload_id: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplicationExchange {
    pub access_level: i32,
    pub application_id: String,
    pub compartments: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<GrantRequest>,
    pub operation_id: String,
    pub runbooks: Vec<String>,
    pub scopes: Vec<String>,
    pub tenant: String,
    pub ttl_secs: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppliedDocDto {
    pub kind: String,
    pub path: String,
    pub r#ref: String,
    pub yaml_hash: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyChronologyRulesResponse {
    pub name: String,
    pub rule_count: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyDraftResponse {
    pub applied: Vec<AppliedDocDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyProviderConfigResponse {
    pub config_name: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyRunbookResponse {
    pub runbook_ref: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApplyShapeResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_id: Option<String>,
    pub shape_ref: String,
    pub yaml_hash: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistDraftRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistDraftResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assist_note: Option<String>,
    pub documents: Vec<DraftDocumentDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestions: Option<Vec<SuggestionDto>>,
    pub validation: DraftValidationResponse,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttributedStatementDto {
    pub citations: Vec<CollectionCitationDto>,
    pub end: u32,
    pub start: u32,
    pub uncited: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntryDto {
    pub created_at: String,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<i32>,
    pub method: String,
    pub plane: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub response: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runbook_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_jti: Option<String>,
    pub uid: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditResponse {
    pub entries: Vec<AuditEntryDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetAdjustment {
    pub correction: BudgetCorrection,
    pub previous: BudgetEvidence,
    pub result: BudgetEvidence,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetCorrection {
    pub accounted_units: String,
    pub evidence_ref: String,
    pub expected_revision: String,
    pub id: String,
    pub usage: BudgetUsage,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetEvidence {
    pub accounted_units: String,
    pub config: String,
    pub day: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimator_revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_units: Option<String>,
    pub reservation_id: String,
    pub revision: String,
    pub state: String,
    pub tier: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub usage: Option<BudgetUsage>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetReportResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub rows: Vec<BudgetRow>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetRow {
    pub config: String,
    pub day: String,
    pub held_tokens: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held_tokens_exact: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remaining: Option<i64>,
    pub reservations: i64,
    pub settled_tokens: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub settled_tokens_exact: Option<String>,
    pub tier: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<String>,
    pub source: UsageSource,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BudgetUsageReport {
    pub complete_observations: u64,
    pub day: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub partial_observations: u64,
    pub reservations: Vec<BudgetEvidence>,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub totals_scope: Option<String>,
    pub unknown_observations: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unrecorded_invocations: Option<u64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildQueueBacklog {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_pending_age_seconds: Option<f64>,
    pub pending: i64,
    pub running: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BuildQueueReport {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backlog: Option<BuildQueueBacklog>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub status: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkChunkRequest {
    pub files: Vec<IngestFileRequest>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkChunkResponse {
    pub bulk_id: String,
    pub failed: u64,
    pub pending: u64,
    pub results: Vec<IngestResultDto>,
    pub skipped_existing: u64,
    pub stored: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkCompleteResponse {
    pub bulk_id: String,
    pub mismatched: Vec<String>,
    pub mismatched_count: u64,
    pub missing: Vec<String>,
    pub missing_count: u64,
    pub skipped_existing: u64,
    pub status: String,
    pub stored: u64,
    pub total: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkFileErrorDto {
    pub error: String,
    pub filename: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkManifestEntry {
    pub bytes_len: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_date: Option<String>,
    pub filename: String,
    pub media_type: String,
    pub sha256: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkManifestProgress {
    pub bulk_id: String,
    pub received: u64,
    pub status: String,
    pub total: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkManifestRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub total: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkNeededPage {
    pub needed: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_after: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkOpenRequest {
    pub files: Vec<BulkManifestEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkOpenResponse {
    pub already_present: u64,
    pub bulk_id: String,
    pub needed: Vec<String>,
    pub total: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkPartRequest {
    pub files: Vec<BulkManifestEntry>,
    pub part: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BulkStatusResponse {
    pub bulk_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    pub created_at: String,
    pub expires_at: String,
    pub failed: u64,
    pub failures: Vec<BulkFileErrorDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub needed: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_part: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_parts_after: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub part_sizes: Option<Vec<u32>>,
    pub pending: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub received: Option<u64>,
    pub skipped_existing: u64,
    pub status: String,
    pub stored: u64,
    pub total: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleToolDto {
    pub name: String,
    pub version: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BundleValidationDto {
    pub errors: u64,
    pub infos: u64,
    pub valid: bool,
    pub warns: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CacheUse {
    pub cache: String,
    pub limit_bytes: u64,
    pub used_bytes: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityObservation {
    pub id: String,
    pub observed_at: String,
    pub reason: CapabilityReason,
    pub stale: bool,
    pub status: CapabilityStatus,
    pub version: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilityReport {
    pub capabilities: Vec<CapabilityObservation>,
    pub catalogue_version: u32,
    pub component_versions: ComponentVersions,
    pub configuration_revision: String,
    pub continuity: Continuity,
    pub coverage: Coverage,
    pub installation_id: String,
    pub observed_at: String,
    pub postgres_features: Vec<PostgresFeature>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recovery_epoch: Option<i64>,
    pub report_version: u32,
    pub tenant_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CertificationDto {
    pub id: i64,
    pub reviewed_at: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CertifiedSetting {
    pub enabled: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CertifyAnswer {
    pub id: i64,
    pub reason: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CitationIdentity {
    pub chunk_id: String,
    pub collection: String,
    pub source_content_hash: String,
    pub source_id: String,
    pub source_path: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimDto {
    pub claim_type: ClaimTypeDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<serde_json::Value>,
    pub id: String,
    pub key: String,
    pub normalized_text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<ClaimOriginDto>,
    pub provenance: ProvenanceDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_path: Option<String>,
    pub seq: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape_ref: Option<String>,
    pub status: ClaimStatusDto,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes_id: Option<String>,
    pub value: String,
    pub version_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClaimOriginDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_position: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    pub kind: String,
    pub mapping_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_at: Option<String>,
    pub row_key: String,
    pub source_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionCitationDto {
    pub chunk_id: String,
    pub collection: String,
    pub index_version: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionConflictDto {
    pub left: ConflictSideDto,
    pub right: ConflictSideDto,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionDto {
    pub access_level: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_index: Option<String>,
    pub compartments: Vec<String>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub id: String,
    pub name: String,
    pub shape_ref: String,
    pub source_count: i64,
    pub status: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionEnvelopeDto {
    pub collection: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documents_without_metadata_left_out: Option<bool>,
    pub envelope: ProvenanceEnvelopeDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionGovernance {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publications: Option<Vec<Publication>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<QueryPolicy>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub relations: Option<Vec<DocumentRelation>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionIndexActivateRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_active: Option<String>,
    pub index_version_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionIndexActivateResponse {
    pub activated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waits: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionInferenceDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_index_id: Option<String>,
    pub collection_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding: Option<InferenceEmbeddingSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<InferencePlacementRequirement>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prior_index_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_config: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerank: Option<InferenceRerankSettings>,
    pub revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_chunks: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_index_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_vectors: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow: Option<InferenceShadowSettings>,
    pub stages: Vec<InferenceStageStatusDto>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    pub usage: Vec<InferenceUsageDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionOutcomeDto {
    pub collection: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub stage: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionQuery {
    pub collections: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decline_certified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_on: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_collection: Option<bool>,
    pub question: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionQueryResponse {
    pub api_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certification: Option<CertificationDto>,
    pub content: AnswerContent,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documents_without_metadata_left_out: Option<bool>,
    pub effective_on: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<ReadExecutionDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    pub governance_revisions: BTreeMap<String, i64>,
    pub input_tokens: u64,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_context: Option<ModelContextDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_collection: Option<MultiCollectionDto>,
    pub output_tokens: u64,
    pub provider: String,
    pub references: Vec<SourceReference>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortened_stages: Option<Vec<String>>,
    pub vocabulary_revisions: BTreeMap<String, i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabulary_truncated: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CollectionsResponse {
    pub collections: Vec<CollectionDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandRecoveryPolicy {
    pub mode: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommandRecoveryReceipt {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completed_at: Option<String>,
    pub created_at: String,
    pub key: String,
    pub operation: String,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitEvidenceResponse {
    pub committed: bool,
    pub evidence_id: String,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompleteResponse {
    pub input_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invocation_event_id: Option<String>,
    pub model: String,
    pub output_tokens: u64,
    pub provider: String,
    pub stop_reason: String,
    pub text: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentVersions {
    pub matrix_contract: String,
    pub server: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComposedContextDto {
    pub as_of_seq: u64,
    pub content_hash: String,
    pub estimated_tokens: u64,
    pub sections: Vec<SectionDto>,
    pub text: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictSideDto {
    pub chunk_id: String,
    pub collection: String,
    pub index_version: String,
    pub quote: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionPlan {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fits: Option<bool>,
    pub other_connections: Vec<ConnectionUse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permitted_connections: Option<u32>,
    pub planned_connections: u32,
    pub planned_servers: u32,
    pub pool_connections: u32,
    pub pool_source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub standby: Option<StandbyPlan>,
    pub through_pooler: bool,
    pub update_connections: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConnectionUse {
    pub connections: u32,
    pub part: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleAction {
    pub action: String,
    pub at: String,
    pub auth_kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<i64>,
    pub id: String,
    pub instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    pub outcome: String,
    pub product: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    pub tenant_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub rows: Vec<CostRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostRow {
    pub input_tokens: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens_exact: Option<String>,
    pub model: String,
    pub output_tokens: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens_exact: Option<String>,
    pub overridden_turns: i64,
    pub provider: String,
    pub turns: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CounterDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<u64>,
    pub key: String,
    pub total: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CountersResponse {
    pub counters: Vec<CounterDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CoveredTurnResponse {
    pub collections_searched: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion: Option<TurnCompletionDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub coverage: Option<TurnCoverageDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documents_without_metadata_left_out: Option<bool>,
    pub envelopes: Vec<CollectionEnvelopeDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<ReadExecutionDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hierarchy: Option<EvidenceHierarchyDecisionDto>,
    pub hits: Vec<TurnHitDto>,
    pub ordinal: u32,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortened_stages: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Vec<String>>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateCollectionRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub access_level: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compartments: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub name: String,
    pub shape_ref: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateDraftRequest {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seed_from_exemplar: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateSessionResponse {
    pub permitted_collections: Vec<String>,
    pub runbook_ref: String,
    pub session_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateVersionRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_version_id: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateVersionResponse {
    pub version_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurationPage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_after: Option<i64>,
    pub records: Vec<CurationRecord>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CurationRecord {
    pub author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_kind: Option<IdentityKind>,
    pub content: RecordContent,
    pub created_at: String,
    pub id: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DbPoolUsage {
    pub idle: u32,
    pub in_use: u32,
    pub max_connections: u32,
    pub open: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigestDto {
    pub built_from_seq: u64,
    pub content: String,
    pub content_hash: String,
    pub scope_path: String,
    pub tier: u32,
    pub version_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DigestsResponse {
    pub digests: Vec<DigestDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DisclosedSearchResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documents_without_metadata_left_out: Option<bool>,
    pub envelope: ProvenanceEnvelopeDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<SearchExecutionDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    pub hits: Vec<SearchHitDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentFindingsDto {
    pub findings: Vec<ValidationFindingDto>,
    pub path: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentRelation {
    pub effective_from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_until: Option<String>,
    pub from_document: String,
    pub kind: String,
    pub to_document: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftDeleteResponse {
    pub draft_id: String,
    pub status: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftDocumentDto {
    pub kind: String,
    pub path: String,
    pub sha256: String,
    pub yaml: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftResponse {
    pub answers: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assist_note: Option<String>,
    pub created_at: String,
    pub created_by: String,
    pub documents: Vec<DraftDocumentDto>,
    pub draft_id: String,
    pub interview: Vec<InterviewSectionDto>,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern_id: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub todos: Option<Vec<String>>,
    pub updated_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validation: Option<DraftValidationResponse>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftSummaryDto {
    pub created_by: String,
    pub draft_id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pattern_id: Option<String>,
    pub state: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftValidationResponse {
    pub documents: Vec<DocumentFindingsDto>,
    pub set_findings: Vec<ValidationFindingDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub todos: Option<Vec<String>>,
    pub valid: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DraftsResponse {
    pub drafts: Vec<DraftSummaryDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbedRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub inputs: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EmbedResponse {
    pub cache_hit: bool,
    pub dimensions: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub invocation_event_id: Option<String>,
    pub model: String,
    pub provider: String,
    pub vectors: Vec<Vec<f64>>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointReport {
    pub attempt_reasons: BTreeMap<String, i64>,
    pub attempts: i64,
    pub fallback_reasons: BTreeMap<String, i64>,
    pub fallbacks: i64,
    pub latency_samples: i64,
    pub outcomes: BTreeMap<String, i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p50_latency_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p95_latency_ms: Option<f64>,
    pub provider_config: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_latency_ms: Option<f64>,
    pub error_rate: f64,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p95_latency_ms: Option<f64>,
    pub requests: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EndpointsResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub rows: Vec<EndpointRow>,
    pub window: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Evaluation {
    pub created_at: String,
    pub created_by: String,
    pub delete_keys: bool,
    pub done: i64,
    pub failed: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keys_deleted_at: Option<String>,
    pub parallel: i32,
    pub passed: i64,
    pub plan: serde_json::Value,
    pub questions: i64,
    pub runbook_ref: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    pub state: String,
    pub stop: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationList {
    pub evaluations: Vec<Evaluation>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvaluationResult {
    pub evaluation: Evaluation,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_after: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    pub rows: Vec<serde_json::Value>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceAccessDto {
    pub at: String,
    pub kind: String,
    pub outcome: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_from: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub row_limit: Option<i64>,
    pub uid: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceAccessesResponse {
    pub accesses: Vec<EvidenceAccessDto>,
    pub evidence_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceGrantDto {
    pub expires_at: String,
    pub grant_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceHierarchyDecisionDto {
    pub completeness_available: bool,
    pub conflicts_policy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disclosed_conflicts: Option<u32>,
    pub intent_explicit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent_kind: Option<String>,
    pub layers: Vec<LayerOutcomeDto>,
    pub profile: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceLayerStatsDto {
    pub complete: i64,
    pub layer: String,
    pub p50_ms: i64,
    pub p95_ms: i64,
    pub profile: String,
    pub refusal_codes: Vec<String>,
    pub refusals: i64,
    pub turns: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceReportResponse {
    pub completeness_available: i64,
    pub hierarchy_turns: i64,
    pub layers: Vec<EvidenceLayerStatsDto>,
    pub legacy_turns: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns_complete_from: Option<String>,
    pub window: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EvidenceRowsResponse {
    pub evidence_id: String,
    pub from: u64,
    pub has_more: bool,
    pub rows: Vec<serde_json::Value>,
    pub total: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportDraftResponse {
    #[serde(rename = "apiVersion")]
    pub api_version: String,
    pub apply_order: Vec<String>,
    pub created_at: String,
    pub draft_id: String,
    pub files: serde_json::Value,
    pub hashes: serde_json::Value,
    pub kind: String,
    pub manifest_hash: String,
    pub name: String,
    pub tool: BundleToolDto,
    pub validation: BundleValidationDto,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FactsResponse {
    pub as_of_seq: u64,
    pub facts: Vec<ClaimDto>,
    pub head_seq: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FeedbackSnapshot {
    pub citations: Vec<CitationIdentity>,
    pub collections_searched: Vec<String>,
    pub feedback: AnswerFeedback,
    pub indexes: Vec<TurnIndex>,
    pub runbook_ref: String,
    pub source_ids: Vec<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FindingsResponse {
    pub findings: Vec<StoredFindingDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FulfillPromiseResponse {
    pub fulfilled: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateFindingDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    pub message: String,
    pub rule_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_path: Option<String>,
    pub severity: SeverityDto,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetClaimResponse {
    pub claim: ClaimDto,
    pub superseded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseded_by: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantCommand {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<String>,
    pub application_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub tenant: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GrantRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity_token: Option<String>,
    pub purpose: String,
    pub rule_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HeadResponse {
    pub head_seq: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthAiCheck {
    pub detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    pub model: String,
    pub ok: bool,
    pub provider: String,
    pub skipped: bool,
    pub tier: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthAiResponse {
    pub checks: Vec<HealthAiCheck>,
    pub healthy: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactBackfillRequest {
    pub collection_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactBackfillResponse {
    pub collection_id: String,
    pub complete: bool,
    pub policy: String,
    pub versions: Vec<IndexArtifactBackfillVersionDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactBackfillVersionDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub index_version_id: String,
    pub outcome: String,
    pub reason: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactBindRequest {
    pub artifact_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub slot: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactBindingDto {
    pub artifact_id: String,
    pub generation: i64,
    pub slot: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactBuildDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    pub bound_staged: bool,
    pub chunks: u64,
    pub index_version_id: String,
    pub outcome: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactDto {
    pub artifact_id: String,
    pub artifact_plan_sha256: String,
    pub bytes_len: i64,
    pub engine_id: String,
    pub file_count: i32,
    pub format_version: i32,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactPromoteRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_serving_generation: Option<i64>,
    pub expected_staged_generation: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactStatusDto {
    pub artifacts: Vec<IndexArtifactDto>,
    pub bindings: Vec<IndexArtifactBindingDto>,
    pub index_version_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactVerifyDto {
    pub artifact_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    pub verified: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexArtifactVerifyResponse {
    pub index_version_id: String,
    pub results: Vec<IndexArtifactVerifyDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexBuildJobDto {
    pub attempts: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_version_id: Option<String>,
    pub job_id: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_kind: Option<String>,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexBuildJobEventDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_state: Option<String>,
    pub generation: i32,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub recorded_at: String,
    pub seq: i64,
    pub to_state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexBuildJobEventsResponse {
    pub events: Vec<IndexBuildJobEventDto>,
    pub gap: bool,
    pub job_id: String,
    pub next_cursor: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexBuildJobListResponse {
    pub jobs: Vec<IndexBuildJobDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexBuildJobProgressDto {
    pub generation: i32,
    pub job_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_advance_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units_done: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub units_total: Option<i64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexBuildJobRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_version_id: Option<String>,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_chars: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub watermark_seq: Option<u64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexBuildJobVersionDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_generation: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt_state: Option<String>,
    pub attempts: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub committed_generation: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disposition: Option<String>,
    pub index_version_id: String,
    pub logical_version: String,
    pub manifest: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected_ordinal: Option<i32>,
    pub staged_bound: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexBuildJobVersionsResponse {
    pub history: String,
    pub job_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub state: String,
    pub versions: Vec<IndexBuildJobVersionDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexStatusResponse {
    pub active: bool,
    pub event_watermark: u64,
    pub index_version: String,
    pub manifest: serde_json::Value,
    pub shape_ref: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceBindingRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embedding: Option<InferenceEmbeddingSettings>,
    pub expected_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placement: Option<InferencePlacementRequirement>,
    pub provider_config: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerank: Option<InferenceRerankSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shadow: Option<InferenceShadowSettings>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceEmbeddingSettings {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub passage_instruction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query_instruction: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferencePlacementRequirement {
    pub isolation: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub processing: Option<BTreeMap<String, String>>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceProbeCheckDto {
    pub check: String,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceProbeResponse {
    pub checks: Vec<InferenceProbeCheckDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embed_dimensions: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub embed_model: Option<String>,
    pub endpoint_fingerprint: String,
    pub passed: bool,
    pub probe_id: String,
    pub provider_config: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerank_model: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceReportResponse {
    pub endpoints: Vec<EndpointReport>,
    pub from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub to: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceRerankSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub instruction: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_candidates: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_document_bytes: Option<u64>,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceRevisionRequest {
    pub expected_revision: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceShadowSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rerank: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub semantic_index: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceStageStatusDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    pub model: String,
    pub policy: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub stage: String,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceStatusResponse {
    pub comparison: Vec<ModelComparison>,
    pub host: String,
    pub inference_enabled: bool,
    pub models: StatusCheckServedModels,
    pub provider_config: String,
    pub readiness: StatusCheckReadiness,
    pub scheme: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InferenceUsageDto {
    pub accounted_units: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub accounted_units_exact: Option<String>,
    pub attempts: u64,
    pub missing_usage: u64,
    pub purpose: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestBatchRequest {
    pub files: Vec<IngestFileRequest>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestBatchResponse {
    pub results: Vec<IngestResultDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestFileRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<Vec<String>>,
    pub content_base64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_date: Option<String>,
    pub filename: String,
    pub media_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IngestResultDto {
    pub bound_to: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_date_removed: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    pub existed: bool,
    pub filename: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterviewQuestionDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub choices: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<serde_json::Value>,
    pub guidance: String,
    pub id: String,
    pub kind: String,
    pub maps_to: String,
    pub prompt: String,
    pub required: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InterviewSectionDto {
    pub doc_ref: String,
    pub id: String,
    pub questions: Vec<InterviewQuestionDto>,
    pub title: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueTokenRequest {
    pub access_level: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub compartments: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_sets: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runbook_refs: Option<Vec<String>>,
    pub scopes: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttl_secs: Option<u64>,
    pub uid: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IssueTokenResponse {
    pub expires_at: String,
    pub jti: String,
    pub token: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LayerOutcomeDto {
    pub block: String,
    pub elapsed_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    pub layer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal_code: Option<String>,
    pub requirement: String,
    pub role: String,
    pub supports_completeness: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LegalHoldRequest {
    pub hold: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitReport {
    pub limits: Vec<LimitRow>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LimitRow {
    pub class: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<u64>,
    pub description: String,
    pub fixed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub maximum: Option<u64>,
    pub minimum: u64,
    pub name: String,
    pub out_of_range: String,
    pub owner: String,
    pub scope: String,
    pub source: String,
    pub unit: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<u64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineageResponse {
    pub version_ids: Vec<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveReplica {
    pub capabilities: Vec<String>,
    pub instance_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_generation_policy_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_set_policy_sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_tool_sets_file_sha256: Option<String>,
    pub plane: String,
    pub replica_count: u32,
    pub replica_id: String,
    pub seconds_since_heartbeat: f64,
    pub version: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveSearchServer {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub instance_id: String,
    pub ready: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zone: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LockAnchorRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<serde_json::Value>,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_path: Option<String>,
    pub subject: String,
    pub value: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixDataViewDto {
    pub access_level: i32,
    pub contract: String,
    pub name: String,
    pub runbook_ref: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MatrixReportResponse {
    pub circuit_open: bool,
    pub configured: bool,
    pub consecutive_failures: u64,
    pub data_views: Vec<MatrixDataViewDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaxTokensBudgets {
    pub authoring_assist: u32,
    pub complete_default: u32,
    pub healthai_probe: u32,
    pub hierarchy_classifier: u32,
    pub hierarchy_intent: u32,
    pub query_expansion: u32,
    pub runbook_advisory: u32,
    pub turn_completion: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MaxTokensResponse {
    pub authoring_assist: u32,
    pub complete_default: u32,
    pub healthai_probe: u32,
    pub hierarchy_classifier: u32,
    pub hierarchy_intent: u32,
    pub query_expansion: u32,
    pub runbook_advisory: u32,
    pub source: String,
    pub turn_completion: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryPlan {
    pub audit_bytes: u64,
    pub caches: Vec<CacheUse>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub container_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fits: Option<bool>,
    pub planned_bytes: u64,
    pub request_bytes: u64,
    pub small_bodies_bytes: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelComparison {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub stage: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelContextDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate: Option<String>,
    pub passages_omitted: u32,
    pub passages_sent: u32,
    pub reserved_output_tokens: u32,
    pub window: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_tokens: Option<u32>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelOverrideDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryAttempt {
    pub accounted_units: String,
    pub calculation: MonetaryCalculation,
    pub id: String,
    pub invocation_id: String,
    pub model: String,
    pub provider: String,
    pub revision: i64,
    pub route: String,
    pub submitted_at: String,
    pub unresolved: bool,
    pub usage: MonetaryUsage,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryCalculation {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub currency: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub micro_units: Option<String>,
    pub missing_price: bool,
    pub missing_usage: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_id: Option<String>,
    pub unknown_categories: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryCoverage {
    pub attempts: u64,
    pub missing_price: u64,
    pub missing_usage: u64,
    pub priced: u64,
    pub unknown_categories: u64,
    pub unresolved: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryObservation {
    pub accounted_units: u64,
    pub attempt_id: String,
    pub evidence_ref: String,
    pub id: String,
    pub previous_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub price_id: Option<String>,
    pub resolved: bool,
    pub usage: MonetaryUsage,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryPrice {
    pub basis: MonetaryBasis,
    pub currency: String,
    pub id: String,
    pub model: String,
    pub provider: String,
    pub rates: BTreeMap<String, MonetaryRate>,
    pub route: String,
    pub valid_from: String,
    pub valid_until: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryPriceReceipt {
    pub id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryRate {
    pub micro_units: u64,
    pub per_tokens: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryReport {
    pub accounted_units: String,
    pub attempts: Vec<MonetaryAttempt>,
    pub coverage: MonetaryCoverage,
    pub entire_tenant_bill: bool,
    pub known_subtotals_micro_units: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub observed_input_tokens: String,
    pub observed_output_tokens: String,
    pub scope: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub totals_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unrecorded_attempts: Option<u64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonetaryUsage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_read: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cache_write: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<u64>,
    pub unknown_categories: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MultiCollectionDto {
    pub compared: Vec<String>,
    pub conflicts: Vec<CollectionConflictDto>,
    pub exhaustive: bool,
    pub not_searched: Vec<String>,
    pub partial: bool,
    pub statements: Vec<AttributedStatementDto>,
    pub unverified: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NamedYamlDto {
    pub name: String,
    pub yaml: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OkResponse {
    pub ok: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OpenPromiseRequest {
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_scope: Option<String>,
    pub key: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_scope: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageRegion {
    pub height: f64,
    pub width: f64,
    pub x: f64,
    pub y: f64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatternDetailResponse {
    pub decision_notes: Vec<String>,
    pub description: String,
    pub guidance: String,
    pub has_completion: bool,
    pub id: String,
    pub name: String,
    pub runbook_yaml: String,
    pub shapes: Vec<NamedYamlDto>,
    pub start_from: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatternSummaryDto {
    pub description: String,
    pub guidance: String,
    pub has_completion: bool,
    pub id: String,
    pub name: String,
    pub start_from: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatternsResponse {
    pub patterns: Vec<PatternSummaryDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PostgresFeature {
    pub description: String,
    pub id: String,
    pub support: StoreSupport,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Problem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actual: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gate_findings: Option<Vec<GateFindingDto>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub policy_citation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retry_action: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retryable: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape_ref: Option<String>,
    pub status: u32,
    pub title: String,
    pub r#type: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromiseDto {
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub due_scope: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fulfilled_seq: Option<u64>,
    pub id: String,
    pub key: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin_scope: Option<String>,
    pub seq: u64,
    pub status: String,
    pub version_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromisesResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub overdue_findings: Option<Vec<GateFindingDto>>,
    pub promises: Vec<PromiseDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposeClaimRequest {
    pub claim_type: ClaimTypeDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_head: Option<u64>,
    pub key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<ClaimOriginDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provenance: Option<ProvenanceDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scope_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape_ref: Option<String>,
    pub subject: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes_id: Option<String>,
    pub value: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProposeClaimResponse {
    pub claim: ClaimDto,
    pub findings: Vec<GateFindingDto>,
    pub head_seq: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProvenanceEnvelopeDto {
    pub chunk_ids: Vec<String>,
    pub event_watermark: u64,
    pub index_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_fingerprint: Option<String>,
    pub source_content_hashes: Vec<String>,
    pub source_ids: Vec<String>,
    pub source_paths: Vec<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDiagnosticsResponse {
    pub config_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_alias: Option<String>,
    pub credential_ok: bool,
    pub credential_source: String,
    pub provider: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderHealthResponse {
    pub detail: String,
    pub endpoint_fingerprint: String,
    pub healthy: bool,
    pub provider: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderListResponse {
    pub providers: Vec<ProviderModelsDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderModelsDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capable: Option<String>,
    pub credential_ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fast: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontier: Option<String>,
    pub name: String,
    pub provider: String,
    pub source: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Publication {
    pub collection: String,
    pub document_id: String,
    pub effective_from: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effective_until: Option<String>,
    pub id: String,
    pub index_version: String,
    pub published_at: String,
    pub source_content_hash: String,
    pub source_id: String,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PurgeEvidenceResponse {
    pub evidence_id: String,
    pub purged: bool,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PutSourceResponse {
    pub already_existed: bool,
    pub bytes_len: u64,
    pub content_hash: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_date_removed: Option<bool>,
    pub source_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryPolicy {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_external_processing: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates_per_index: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub historical_access_level: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_context_characters: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_passages: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_routes: Option<Vec<AccessModelRoute>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrieval_concurrency: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaChange {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub application_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub clear: Option<bool>,
    pub quota: String,
    pub revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<i64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadExecutionDto {
    pub stages: Vec<SearchStageDto>,
    pub version: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadyLimits {
    pub max_batch_tokens: u64,
    pub max_body_bytes: u64,
    pub max_input_tokens: u64,
    pub max_items: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReadyStage {
    pub backend: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u64>,
    pub limits: ReadyLimits,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub manifest_sha256: Option<String>,
    pub model: String,
    pub retrieval_model: bool,
    pub stage: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordContent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub answer: Option<FeedbackSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabulary: Option<VocabularyProposal>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordCountsRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub budget: Option<u64>,
    pub count: u64,
    pub key: String,
    pub scope_path: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordFindingsRequest {
    pub findings: Vec<GateFindingDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordFindingsResponse {
    pub recorded: u64,
    pub seq: u64,
    pub skipped_duplicates: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordIngestRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape_ref: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordIngestResponse {
    pub event_id: String,
    pub seq: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecordLink {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corrects: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub withdraws: Option<i64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registration {
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub expires_at: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant_kind: Option<GrantKind>,
    pub max_ttl_secs: u64,
    pub name: String,
    pub owner: String,
    pub runbooks: Vec<String>,
    pub scopes: Vec<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemovalConfirmRequest {
    pub removal_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemovalConfirmResponse {
    pub runbook_ref: String,
    pub status: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemovalRequestResponse {
    pub expires_at: String,
    pub removal_id: String,
    pub runbook_ref: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplicaMembership {
    pub environment_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exceeds_configured: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_generation_policy_mismatch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_set_policy_mismatch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_tool_sets_file_mismatch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_configuration_mismatch: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quota_setting_missing: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub replicas: Vec<LiveReplica>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unconfirmed: Option<Vec<LiveReplica>>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub rows: Vec<ConsoleAction>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievalRolloutDto {
    pub generation: i64,
    pub prewarm_staged: bool,
    pub required_versions_policy: String,
    pub scope_id: String,
    pub scope_kind: String,
    pub serving: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RetrievalRolloutSetRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expected_generation: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prewarm_staged: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub required_versions_policy: Option<String>,
    pub scope_id: String,
    pub scope_kind: String,
    pub serving: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewAction {
    pub action: String,
    pub actor: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub actor_kind: Option<IdentityKind>,
    pub asserted: bool,
    pub at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_kind: Option<IdentityKind>,
    pub author_unknown: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    pub expected_head: i64,
    pub head: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub separation_checked: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseding_claim: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabulary_revision: Option<i64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewChange {
    pub action: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    pub expected_head: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub superseding_claim: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabulary_revision: Option<i64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewDetail {
    pub history: Vec<ReviewAction>,
    pub item: ReviewItem,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_before: Option<i64>,
    pub subject: serde_json::Value,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewItem {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    pub author_kind: IdentityKind,
    pub author_unknown: bool,
    pub collections: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<String>,
    pub head: i64,
    pub id: String,
    pub kind: String,
    pub separation_checked: bool,
    pub state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReviewPage {
    pub items: Vec<ReviewItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RevokeTokenResponse {
    pub jti: String,
    pub revocation_check_enabled: bool,
    pub revoked: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunStatusResponse {
    pub run_id: String,
    pub runbook_ref: String,
    pub state: String,
    pub steps: Vec<RunbookStepDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version_id: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbookCollectionDto {
    pub access_level: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub active_index: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection_id: Option<String>,
    pub compartments: Vec<String>,
    pub name: String,
    pub shape_ref: String,
    pub source_count: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbookInfoResponse {
    pub collections: Vec<RunbookCollectionDto>,
    pub created_at: String,
    pub has_completion: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub models: Option<serde_json::Value>,
    pub name: String,
    pub retrieval: serde_json::Value,
    pub runbook_ref: String,
    pub status: String,
    pub version: u32,
    pub versions: Vec<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbookReportResponse {
    pub runs: Vec<RunbookRunsRow>,
    pub steps: Vec<RunbookStepsRow>,
    pub window: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbookRunResponse {
    pub run_id: String,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbookRunsRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_wall_ms: Option<f64>,
    pub runs: i64,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbookStepDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<serde_json::Value>,
    pub name: String,
    pub ordinal: u32,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbookStepsRow {
    pub state: String,
    pub steps: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbookSummaryDto {
    pub collections: Vec<RunbookCollectionDto>,
    pub created_at: String,
    pub min_access_level: i32,
    pub name: String,
    pub runbook_ref: String,
    pub status: String,
    pub version: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunbooksResponse {
    pub runbooks: Vec<RunbookSummaryDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sampling {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub balance_document_types: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub characters_per_document: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_types: Option<Vec<String>>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScaleReport {
    pub admission: Vec<AdmissionPoolUsage>,
    pub build_queue: BuildQueueReport,
    pub builder_enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub db_pool: Option<DbPoolUsage>,
    pub instance_id: String,
    pub memory: MemoryPlan,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub observed_replicas: Option<u32>,
    pub replica_count: u32,
    pub replica_membership: ReplicaMembership,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_servers: Option<SearchServersReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sizing: Option<Sizing>,
    pub version: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SealEvidenceRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_base64: Option<String>,
    pub manifest: serde_json::Value,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SealEvidenceResponse {
    pub created: bool,
    pub evidence_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grant: Option<EvidenceGrantDto>,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchExecutionDto {
    pub engine: String,
    pub legs: Vec<SearchLegDto>,
    pub lexical_domain: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stages: Option<Vec<SearchStageDto>>,
    pub version: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchGroup {
    pub bytes: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub free_disk_bytes: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub largest_part_bytes: Option<i64>,
    pub listed: u32,
    pub name: String,
    pub ready: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchGroupList {
    pub complete: bool,
    pub digest: String,
    pub name: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchHitDto {
    pub chunk_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical_rank: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub lexical_score: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    pub score: f64,
    pub source_content_hash: String,
    pub source_id: String,
    pub source_path: String,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector_distance: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vector_rank: Option<u32>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchLegDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidate_limit: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exhausted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fetched: Option<u64>,
    pub leg: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disclose_execution: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shape_ref: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchResponse {
    pub envelope: ProvenanceEnvelopeDto,
    pub hits: Vec<SearchHitDto>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchServersReport {
    pub groups: Vec<SearchGroup>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub listed: Option<u32>,
    pub lists: Vec<SearchGroupList>,
    pub live: Vec<LiveSearchServer>,
    pub status: String,
    pub waiting: Vec<WaitingVersion>,
    pub warnings: Vec<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SearchStageDto {
    pub applied: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fallback: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub identity: Option<String>,
    pub policy: String,
    pub policy_revision: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub scored: Option<u64>,
    pub stage: String,
    pub state: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SectionDto {
    pub body: String,
    pub title: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServedModel {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dimensions: Option<u64>,
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retrieval_model: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stage: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHoldList {
    pub holds: Vec<SessionHoldRecord>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHoldRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub end_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_by: Option<String>,
    pub reason: String,
    pub session_id: String,
    pub set_at: String,
    pub set_by: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionHoldRequest {
    pub action: String,
    pub reason: String,
    pub session_id: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionResponse {
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub created_at: String,
    pub runbook_ref: String,
    pub session_id: String,
    pub state: String,
    pub turns: Vec<SessionTurnDto>,
    pub uid: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionTurnDto {
    pub collections_searched: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion: Option<serde_json::Value>,
    pub created_at: String,
    pub envelope: serde_json::Value,
    pub hits: serde_json::Value,
    pub ordinal: u32,
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Vec<SkippedCollectionDto>>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionsBucket {
    pub active_uids: i64,
    pub bucket: String,
    pub sessions_opened: i64,
    pub turns: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionsReportResponse {
    pub bucket_seconds: i64,
    pub buckets: Vec<SessionsBucket>,
    pub window: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sizing {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub database: Option<ConnectionPlan>,
    pub processors: u32,
    pub requests_per_plane: u64,
    pub requests_source: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SkippedCollectionDto {
    pub collection: String,
    pub reason: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceInfoDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub blob_uri: Option<String>,
    pub bytes_len: u64,
    pub content_hash: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub document_date: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extraction_method: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extraction_status: Option<String>,
    pub filename: String,
    pub media_type: String,
    pub source_id: String,
    pub storage_backend: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceReference {
    pub chunk_id: String,
    pub collection_id: String,
    pub collection_name: String,
    pub id: String,
    pub index_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_basis: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_missing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent_collection_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub publication_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<PageRegion>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region_missing: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub regions: Option<Vec<PageRegion>>,
    pub source_content_hash: String,
    pub source_id: String,
    pub source_path: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRetentionList {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
    pub records: Vec<SourceRetentionRecord>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRetentionRecord {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cleanup_blocked: Option<String>,
    pub cleanup_state: String,
    pub denied: bool,
    pub hold: bool,
    pub path: String,
    pub source_id: String,
    pub updated_at: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRetentionRequest {
    pub action: String,
    pub path: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StandbyPlan {
    pub planned_connections: u64,
    pub pool_connections: u32,
    pub update_connections: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatementLimitsDto {
    pub supported: f64,
    pub weak: f64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatementResultDto {
    pub end: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limits: Option<StatementLimitsDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_revision: Option<String>,
    pub passages: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub result: String,
    pub start: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatementSupportDto {
    pub mode: String,
    pub not_checked: u32,
    pub not_statement: u32,
    pub refused: bool,
    pub results: Vec<StatementResultDto>,
    pub supported: u32,
    pub unsupported: u32,
    pub weak: u32,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusCheckReadiness {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<StatusCheckReadinessData>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub state: StatusState,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusCheckReadinessData {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stages: Option<Vec<ReadyStage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusCheckServedModels {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<StatusCheckServedModelsData>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub state: StatusState,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusCheckServedModelsData {
    pub data: Vec<ServedModel>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredFindingDto {
    pub finding: GateFindingDto,
    pub seq: u64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuggestionDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub patch_hint: Option<String>,
    pub rationale: String,
    pub title: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeseriesBucket {
    pub bucket: String,
    pub errors_4xx: i64,
    pub errors_5xx: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p50_latency_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub p95_latency_ms: Option<f64>,
    pub requests: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeseriesResponse {
    pub bucket_seconds: i64,
    pub buckets: Vec<TimeseriesBucket>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plane: Option<String>,
    pub window: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokenInfoDto {
    pub access_level: i32,
    pub compartments: Vec<String>,
    pub expires_at: String,
    pub issued_at: String,
    pub issued_by: String,
    pub jti: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mcp_sets: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revoked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub runbook_refs: Option<Vec<String>>,
    pub scopes: Vec<String>,
    pub uid: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TokensResponse {
    pub tokens: Vec<TokenInfoDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnCompletionDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certification: Option<CertificationDto>,
    pub input_tokens: u64,
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_context: Option<ModelContextDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub multi_collection: Option<MultiCollectionDto>,
    pub output_tokens: u64,
    pub provider: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub statement_support: Option<StatementSupportDto>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verification: Option<TurnVerificationDto>,
    pub was_override: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnCoverageDto {
    pub complete: bool,
    pub members: Vec<CollectionOutcomeDto>,
    pub policy: CollectionAvailabilityDto,
    pub withheld_claims: Vec<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnHitDto {
    pub chunk_id: String,
    pub collection: String,
    pub score: f64,
    pub source_content_hash: String,
    pub source_id: String,
    pub source_path: String,
    pub text: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnIndex {
    pub collection: String,
    pub index_version: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnProgressEvent {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attempt: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checks: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collections: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completeness_available: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_chars: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disclosed_conflicts: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hits: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent_explicit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub intent_kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers_dropped: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub layers_used: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub outcome: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub probed: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub requirement: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub selected: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub stage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supports_completeness: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub terms: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub violations: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub was_override: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub collection_availability: Option<CollectionAvailabilityDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub decline_certified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_override: Option<ModelOverrideDto>,
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub research_profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnResponse {
    pub collections_searched: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion: Option<TurnCompletionDto>,
    pub envelopes: Vec<CollectionEnvelopeDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hierarchy: Option<EvidenceHierarchyDecisionDto>,
    pub hits: Vec<TurnHitDto>,
    pub ordinal: u32,
    pub session_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortened_stages: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub skipped: Option<Vec<String>>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TurnVerificationDto {
    pub checks: Vec<String>,
    pub first_pass_violations: Vec<String>,
    pub retries: u32,
    pub violations: Vec<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateAnswersRequest {
    pub answers: serde_json::Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub materialize: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Usage {
    pub quota: String,
    pub revision: i64,
    pub used: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub value: Option<i64>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    pub group_by: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    pub rows: Vec<UsageRow>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub to: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub turns_complete_from: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageRow {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub avg_latency_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certified_answers: Option<i64>,
    pub completion_input_tokens: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_input_tokens_exact: Option<String>,
    pub completion_output_tokens: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub completion_output_tokens_exact: Option<String>,
    pub interactions: i64,
    pub key: String,
    pub turns: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidateRunbookResponse {
    pub findings: Vec<ValidationFindingDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggest_note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suggestions: Option<Vec<SuggestionDto>>,
    pub valid: bool,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ValidationFindingDto {
    pub code: String,
    pub message: String,
    pub path: String,
    pub severity: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionInfo {
    pub name: String,
    pub planes: serde_json::Value,
    pub version: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Vocabulary {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_generate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub corpus_fingerprint: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampled_sources: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampling: Option<Sampling>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabularyPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_generate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_offset: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group_remove_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub groups: Option<Vec<Vec<String>>>,
    pub revision: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabularyProposal {
    pub collection_id: String,
    pub groups: Vec<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub link: Option<RecordLink>,
    pub reason: String,
    pub revision: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabularyRefresh {
    pub revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_ids: Option<Vec<String>>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabularyRevision {
    pub revision: i64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabularySearchRequest {
    pub collection: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disclose_execution: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_version: Option<String>,
    pub query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabulary_collection: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabularySearchResponse {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub documents_without_metadata_left_out: Option<bool>,
    pub envelope: ProvenanceEnvelopeDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub execution: Option<SearchExecutionDto>,
    pub expanded_query: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub filter: Option<serde_json::Value>,
    pub hits: Vec<SearchHitDto>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shortened_stages: Option<Vec<String>>,
    pub vocabulary_revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocabulary_truncated: Option<bool>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabularySettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_generate: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_groups: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampling: Option<Sampling>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tier: Option<String>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VocabularyUpdate {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auto_generate: Option<bool>,
    pub enabled: bool,
    pub groups: Vec<Vec<String>>,
    pub revision: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampling: Option<Sampling>,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WaitingVersion {
    pub activates: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_because: Option<String>,
    pub index_version_id: String,
    pub scope_id: String,
    pub scope_kind: String,
    pub seconds: f64,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WithdrawAnswer {
    pub reason: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkloadBinding {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub authorized_party: Option<String>,
    pub expires_at: i64,
    pub issuer: String,
    pub stable_id: String,
    pub subject: String,
    #[serde(flatten)]
    pub additional_fields: BTreeMap<String, serde_json::Value>,
}
