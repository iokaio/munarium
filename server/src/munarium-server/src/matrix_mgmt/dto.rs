// SPDX-License-Identifier: Apache-2.0
//! Matrix REST DTOs consumed by the unified console.
use serde::{Deserialize, Serialize};

#[derive(Debug, Deserialize)]
pub struct Problem {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub detail: String,
    pub refusal: Option<Refusal>,
}

#[derive(Debug, Deserialize)]
pub struct Refusal {
    pub code: String,
    pub class: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ApplyResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    /// `name@version`
    pub asset_ref: String,
    pub kind: String,
    /// True when this apply changed nothing (byte-identical re-apply).
    pub unchanged: bool,
    #[serde(default)]
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ValidateResponse {
    pub valid: bool,
    #[serde(default)]
    pub findings: Vec<Finding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetSummary {
    pub asset_ref: String,
    pub name: String,
    pub version: u32,
    pub kind: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AssetListResponse {
    pub assets: Vec<AssetSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntrospectResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    pub source: String,
    pub posture: RolePostureReport,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_fingerprint: Option<String>,
    #[serde(default)]
    pub tables: Vec<TableInfo>,
    /// A skeleton the operator edits, never applied automatically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub draft_contract_yaml: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RolePostureReport {
    pub ok: bool,
    pub principal: String,
    #[serde(default)]
    pub checks: Vec<PostureCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PostureCheck {
    pub name: String,
    pub required: bool,
    pub observed: bool,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TableInfo {
    pub name: String,
    #[serde(default)]
    pub columns: Vec<ColumnInfo>,
    #[serde(default)]
    pub row_security_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ColumnInfo {
    pub name: String,
    /// The source's own type name, verbatim — before any mapping.
    pub source_type: String,
    /// The canon@1 type it maps to, or `None` when it maps to nothing (which
    /// is why the column cannot be used).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_type: Option<String>,
    pub nullable: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProbeResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    pub source: String,
    pub reachable: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<u64>,
    /// Circuit-breaker state at probe time: closed | open | half_open.
    pub breaker: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReadyResponse {
    pub ok: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifyResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    pub contract: String,
    pub passed: usize,
    pub failed: usize,
    /// Metric views only: the fingerprint of the definition the questions
    /// ran under. Recorded by the server; what a later execute is held to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    #[serde(default)]
    pub questions: Vec<VerifiedQuestionResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VerifiedQuestionResult {
    pub question: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logical_result_hash: Option<String>,
    #[serde(default)]
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalEntry {
    pub id: String,
    pub kind: String,
    pub tenant: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_ref: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Who caused the row. A verified operator is `<issuer>#<subject>`; a
    /// shared-credential console call is `shared:<tenant>:<roles>`; a static
    /// token is `<tenant>:<roles>` (1.6.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    /// The operator's display name, beside the verified `actor` (1.6.0).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_display: Option<String>,
    /// `api`, `admin-ui` (1.5 console), `server-console` (an operator token),
    /// `server-console-shared` (Server's console under token sign-in), or a
    /// worker plane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
    pub outcome: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// For an `execute` row: the source's
    /// own statement window and the canonicalize+seal call. `duration_ms`
    /// minus both is Matrix's own share — bind, compile, budget, transport.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seal_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub evidence_id: Option<String>,
    pub created_at: String,
    /// True when parameters/results exist but are withheld.
    #[serde(default)]
    pub redacted: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct JournalListResponse {
    pub entries: Vec<JournalEntry>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WhoAmIResponse {
    pub tenant: String,
    /// Each of `rw`, `ro`, `mgmt`, sorted.
    pub roles: Vec<String>,
    /// True when the identity came from a verified operator token.
    pub operator: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subject: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// The journal `actor` Matrix records for this caller.
    pub actor: String,
    /// The journal `via` Matrix records for a write by this caller over
    /// `/v1`: `api`, `server-console` or `server-console-shared`.
    pub via: String,
    /// True when `MUNARIUM_MATRIX_AUTH_MODE=disabled`: every gate passes.
    #[serde(default)]
    pub auth_disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct VersionResponse {
    pub version: String,
    pub contract_version: String,
    pub role: String,
    /// The server version this build is pinned against, and whether the live
    /// server matches it.
    pub target_server_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_compatibility: Option<String>,
    /// Seconds since this process started. The first thing worth knowing when
    /// a deployment behaves as though it restarted.
    #[serde(default)]
    pub uptime_seconds: i64,
    /// The management features this process serves (1.6.0), for example
    /// `reports`, `jobs` and `config-effective`. A Matrix that predates the
    /// field omits it; a client reads its absence as "1.5.x, none".
    #[serde(default)]
    pub capabilities: Option<Vec<String>>,
    /// Whether `MUNARIUM_MATRIX_SERVER_URL` is set (1.6.0). With `false`,
    /// `server_compatibility: unknown` means "no Server configured" rather
    /// than "Server did not answer".
    #[serde(default)]
    pub server_configured: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobAccepted {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    pub accepted: usize,
    pub jobs: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryDocumentSliceStatus {
    pub slice: String,
    pub job_id: Option<String>,
    pub state: String,
    pub refusal: Option<serde_json::Value>,
    pub path: Option<String>,
    pub published: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QueryDocumentSlices {
    pub slices: Vec<QueryDocumentSliceStatus>,
}

#[derive(Serialize)]
pub struct RunSliceRequest {
    pub slice: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingDocumentDenial {
    pub id: String,
    pub asset_ref: String,
    pub item_id: String,
    pub reason: String,
    pub mapped_class: Option<String>,
    pub server_path: Option<String>,
    pub observed_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingDocumentDenials {
    pub events: Vec<PendingDocumentDenial>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSkipStatus {
    pub item_id: String,
    pub reason: String,
    pub observed_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DocumentSkipPage {
    pub items: Vec<DocumentSkipStatus>,
    pub next: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSourceItemStatus {
    pub asset_ref: String,
    pub item_id: String,
    pub server_path: String,
    pub provenance: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromoteRequest {
    pub decision_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_run: Option<ExpectedPromotionRun>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DecisionRequest {
    pub decision_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_promotion: Option<ExpectedPromotion>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpectedPromotion {
    pub mapping_version: i32,
    pub promoted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExpectedPromotionRun {
    pub mapping_version: i32,
    pub run_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentPassStatus {
    pub asset_ref: String,
    pub enumeration_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromotionGates {
    pub identity_precision: f64,
    pub value_conformance: f64,
    pub min_identity_precision: f64,
    pub min_value_conformance: f64,
    pub observations: i64,
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateHistoryEntry {
    pub run_id: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
    pub observations: i64,
    pub ambiguous: i64,
    pub nonconforming: i64,
    pub identity_precision: f64,
    pub value_conformance: f64,
    /// Signed distance from the threshold. NEGATIVE means the run failed the
    /// gate; a small positive number is a near-miss worth knowing about, and is
    /// invisible in a pass/fail column.
    pub identity_margin: f64,
    pub value_margin: f64,
    pub would_pass: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateHistory {
    pub mapping: String,
    pub min_identity_precision: f64,
    pub min_value_conformance: f64,
    /// Newest first.
    pub runs: Vec<GateHistoryEntry>,
    /// How many of `runs` would pass the current thresholds. A ratio far from
    /// 0 or 1 is the signal that a threshold is doing real work; 1.0 over a
    /// long series means it is not binding, and 0.0 means it is a wall.
    pub passing: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromotionStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    pub mapping: String,
    pub mode: String,
    pub promoted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub promoted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gates: Option<PromotionGates>,
    pub authority_scopes: usize,
    /// The most recent reconcile pass, whatever its state — so an operator who
    /// just queued a pass can see whether it refused without reading the
    /// journal separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_run: Option<MappingRun>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MappingRun {
    pub run_id: String,
    /// `running` | `ok` | `refused`.
    pub state: String,
    pub observations: i64,
    pub discrepancies: i64,
    pub ambiguous: i64,
    pub findings_filed: i64,
    pub proposals: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    pub mapping: String,
    pub decision_id: String,
    pub superseded: u64,
    pub skipped_no_prior: u64,
    pub already_rolled_back: u64,
    pub disputed: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueReport {
    pub queues: Vec<QueueDepthRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueDepthRow {
    /// `sync` or `reconcile`.
    pub queue: String,
    pub state: String,
    pub count: i64,
    /// Age of the oldest job in this state, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_age_seconds: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityReport {
    /// The window used, in hours: the `hours` parameter, or 24.
    pub hours: i64,
    pub kinds: Vec<ActivityRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActivityRow {
    pub kind: String,
    pub total: i64,
    /// Rows that carry a refusal code.
    pub refused: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusalReport {
    pub hours: i64,
    pub refusals: Vec<RefusalCountRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefusalCountRow {
    pub code: String,
    /// The journal kind the refusals were recorded under.
    pub kind: String,
    pub count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetReport {
    pub sources: Vec<BudgetLedgerRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetLedgerRow {
    pub source: String,
    pub held: i64,
    pub settled: i64,
    pub released: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRunsReport {
    pub runs: Vec<SyncRunRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncRunRow {
    pub id: String,
    pub source: String,
    pub entity: String,
    pub state: String,
    pub mode: String,
    pub records_read: i64,
    pub records_rendered: i64,
    pub records_excluded: i64,
    pub documents_uploaded: i64,
    pub documents_skipped: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark: Option<String>,
    /// The refusal's message when the run stopped on one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointsReport {
    pub checkpoints: Vec<CheckpointRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointRow {
    pub source: String,
    pub entity: String,
    pub version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event_position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub schema_fingerprint: Option<String>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationsReport {
    pub verifications: Vec<VerificationRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerificationRow {
    /// `QueryContract`, `MetricView` or `DataView`.
    pub kind: String,
    pub name: String,
    pub fingerprint: String,
    pub passed: i32,
    pub failed: i32,
    pub verified_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftReport {
    pub assets: Vec<DriftedAssetRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DriftedAssetRow {
    pub asset_ref: String,
    /// Absent on older Matrix versions and on legacy journal records.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// The request id of the in-place apply: the decision id the console
    /// recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub applied_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobListResponse {
    pub jobs: Vec<JobRow>,
    /// Pass as `cursor` for the next page. Absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobRow {
    pub id: String,
    /// `sync` or `reconcile`, the names `/v1/reports/queues` uses.
    pub queue: String,
    /// `sync`, `document`, `query-document` or `mapping`.
    pub kind: String,
    /// The source, document source or query document (`name@version` for
    /// the last two), or the mapping.
    pub target: String,
    /// The sync entity, the query document's slice, or the mapping's
    /// authorization class; empty when there is none.
    pub entity: String,
    /// `queued`, `running`, `done`, `failed` or `refused`.
    pub state: String,
    pub attempts: i32,
    /// The worker instance holding or last holding the lease.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claimed_by: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    /// The refusal code a finished job recorded, where its table holds one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_message: Option<String>,
    pub created_at: String,
    pub updated_at: String,
    pub scheduled_at: String,
    pub age_seconds: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveConfigResponse {
    pub settings: Vec<EffectiveSetting>,
    /// Secret references named by this tenant's applied assets.
    pub secret_references: Vec<SecretReferenceStatus>,
    /// Set when the asset references could not be read; the settings above
    /// are still complete.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secret_references_unavailable: Option<String>,
    /// Ambient cloud credentials, by variable name, present or absent.
    pub ambient_credentials: Vec<AmbientCredential>,
    /// Test hooks and other settings that should not be set in production.
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EffectiveSetting {
    /// The variable name without the `MUNARIUM_MATRIX_` prefix.
    pub name: String,
    /// The effective value. For a secret, `present` or `absent`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    /// `environment` when the variable is set, otherwise `default`.
    pub source: String,
    /// `deploy` (read at startup), `secret` or `file`.
    pub class: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretReferenceStatus {
    /// The reference as written in the asset, for example `env:CRM_RO`.
    pub reference: String,
    /// The assets (`kind/name@version`) that name it.
    pub assets: Vec<String>,
    /// Whether it resolves in this process now. The value is never read
    /// into the response.
    pub resolves: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AmbientCredential {
    /// `aws` or `azure`.
    pub provider: String,
    pub variable: String,
    pub present: bool,
    /// The adapters and connectors that may read it.
    pub used_by: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Finding {
    pub code: String,
    pub path: String,
    pub message: String,
    /// One-based YAML line, when the API can locate the finding in the input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResetPassResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    pub asset_ref: String,
    pub reset: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct AcknowledgeResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub principal: Option<WhoAmIResponse>,
    pub id: String,
    pub acknowledged: bool,
}
