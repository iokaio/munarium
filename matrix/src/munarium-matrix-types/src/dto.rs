// SPDX-License-Identifier: Apache-2.0
//! REST DTOs for Matrix's own API (`/v1/...` on port 8180).
//!
//! Response shapes only — the request bodies for `execute` are the contract's
//! [`crate::contract::QueryIntent`], because the intent IS the cross-tree
//! contract and re-declaring it here would create a second normative copy.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// RFC 9457 problem+json, with the `matrix:` slug registry. Mirrors the
/// server's error shape so an operator reads one format across both services.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct Problem {
    /// `https://munarium.ioka.io/problems/matrix/<slug>`
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance: Option<String>,
    /// The typed refusal, when the problem came from one. Clients key on
    /// `refusal.class` and never on the English title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<serde_json::Value>,
}

impl Problem {
    pub fn new(slug: &str, status: u16, title: &str, detail: impl Into<String>) -> Self {
        Self {
            problem_type: format!("https://munarium.ioka.io/problems/matrix/{slug}"),
            title: title.to_string(),
            status,
            detail: detail.into(),
            instance: None,
            refusal: None,
        }
    }

    /// The slug back out of the type URI — what a test asserts on.
    pub fn slug(&self) -> &str {
        self.problem_type.rsplit('/').next().unwrap_or_default()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ApplyResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = WhoAmIResponse, required = false)]
    pub principal: Option<WhoAmIResponse>,
    /// `name@version`
    pub asset_ref: String,
    pub kind: String,
    /// True when this apply changed nothing (byte-identical re-apply).
    pub unchanged: bool,
    #[serde(default)]
    #[schema(required = true)]
    pub findings: Vec<crate::validate::Finding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ValidateResponse {
    pub valid: bool,
    #[serde(default)]
    #[schema(required = true)]
    pub findings: Vec<crate::validate::Finding>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AssetSummary {
    pub asset_ref: String,
    pub name: String,
    pub version: u32,
    pub kind: String,
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, required = false)]
    pub source: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct AssetListResponse {
    pub assets: Vec<AssetSummary>,
}

/// What `introspect` proved about the role, plus what it found in the schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct IntrospectResponse {
    /// Who Matrix authenticated for this operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = WhoAmIResponse, required = false)]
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

/// Each check is reported individually. A single boolean would hide *which*
/// requirement failed, and "your role is wrong" is not an actionable message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct RolePostureReport {
    pub ok: bool,
    pub principal: String,
    #[serde(default)]
    pub checks: Vec<PostureCheck>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PostureCheck {
    pub name: String,
    pub required: bool,
    pub observed: bool,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct TableInfo {
    pub name: String,
    #[serde(default)]
    pub columns: Vec<ColumnInfo>,
    #[serde(default)]
    pub row_security_enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct ProbeResponse {
    /// Who Matrix authenticated for this operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = WhoAmIResponse, required = false)]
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

/// `POST /v1/datasources/{name}/planner/ask`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PlannerAskRequest {
    /// The question, in words.
    pub question: String,
    /// `assist` (default) or `evaluation`. Spelled rather than a boolean: the
    /// two modes differ in what they REFUSE, and a flag would leave a reader
    /// guessing which way it points.
    #[serde(default)]
    pub mode: Option<String>,
}

/// The answer. Deliberately NOT an `EvidenceBlock`: nothing here is sealed,
/// because nothing here was executed. An admitted proposal is run through a
/// contract, and it is that execution that produces citable evidence.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct PlannerAskResponse {
    pub source: String,
    pub mode: String,
    /// The pin: space, conversation, message, attachment, statement, query
    /// hash — and `pinned`, which is false everywhere today.
    pub pin: serde_json::Value,
    /// Whether the PLAN is reproducible. It is not; the field exists so a
    /// reader is told rather than left to assume.
    pub plan_pinned: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prose: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed_sql: Option<String>,
    /// Present only when the allowlist admitted the proposal. Run it through a
    /// contract; this route never executes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admitted_sql: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<serde_json::Value>,
    pub note: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct HealthDataResponse {
    pub healthy: bool,
    #[serde(default)]
    pub sources: Vec<ProbeResponse>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct VerifyResponse {
    /// Who Matrix authenticated for this operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = WhoAmIResponse, required = false)]
    pub principal: Option<WhoAmIResponse>,
    pub contract: String,
    pub passed: usize,
    pub failed: usize,
    /// Metric views only: the fingerprint of the definition the questions
    /// ran under. Recorded by the server; what a later execute is held to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, required = false)]
    pub fingerprint: Option<String>,
    #[serde(default)]
    #[schema(required = true)]
    pub questions: Vec<VerifiedQuestionResult>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct VerifiedQuestionResult {
    pub question: String,
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = usize, required = false)]
    pub rows: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, required = false)]
    pub logical_result_hash: Option<String>,
    #[serde(default)]
    #[schema(required = true)]
    pub failures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct SyncRunResponse {
    pub run_id: String,
    pub source: String,
    pub entity: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records_read: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records_rendered: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub records_excluded: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents_uploaded: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub documents_skipped: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count_evidence_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refusal: Option<serde_json::Value>,
    pub started_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct MappingRunResponse {
    pub run_id: String,
    pub mapping: String,
    pub state: String,
    #[serde(default)]
    pub observations: u64,
    #[serde(default)]
    pub discrepancies: u64,
    #[serde(default)]
    pub ambiguous: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_evidence_id: Option<String>,
    #[serde(default)]
    pub findings_filed: u64,
}

/// One journal row. Parameters and results are **redacted by default**; an
/// explicit reveal is itself journaled.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JournalEntry {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub id: String,
    pub kind: String,
    pub tenant: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_ref: Option<String>,
    /// Registry kind when known, such as `DataSource`. Older rows may omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset_kind: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct JournalListResponse {
    pub entries: Vec<JournalEntry>,
    /// Opaque cursor for the next page. Omitted when no further rows match.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before: Option<String>,
}

/// `GET /v1/whoami` (1.6.0): what Matrix resolved for this caller.
///
/// Server's console reads it to decide which actions to offer and to show the
/// operator what Matrix thinks of them. It is a description, never an
/// authorization: every route still checks the caller itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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
    /// True when `MUNARIUM_MATRIX_AUTH_MODE=disabled`. An expected-tenant
    /// assertion requires authentication.
    #[serde(default)]
    pub auth_disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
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
    pub capabilities: Vec<String>,
    /// Whether `MUNARIUM_MATRIX_SERVER_URL` is set (1.6.0). With `false`,
    /// `server_compatibility: unknown` means "no Server configured" rather
    /// than "Server did not answer".
    #[serde(default)]
    pub server_configured: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct FreshnessReportRow {
    pub source: String,
    pub entity: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_run_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub watermark: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lag_seconds: Option<i64>,
    pub state: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, ToSchema)]
pub struct UsageReportRow {
    pub key: String,
    pub executions: u64,
    pub refusals: u64,
    pub rows: u64,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub p95_duration_ms: Option<f64>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_problem_carries_its_slug_in_the_type_uri() {
        let p = Problem::new(
            "source-unavailable",
            503,
            "source unavailable",
            "crm is down",
        );
        assert_eq!(p.slug(), "source-unavailable");
        assert!(p
            .problem_type
            .starts_with("https://munarium.ioka.io/problems/matrix/"));
    }
}

/// A queued job. Returned by the enqueue routes so a caller has something to
/// watch — a 202 with no id would leave an operator guessing.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct JobAccepted {
    /// Who Matrix authenticated for this operation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = WhoAmIResponse, required = false)]
    pub principal: Option<WhoAmIResponse>,
    pub accepted: usize,
    pub jobs: Vec<String>,
    pub detail: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct QueryDocumentSliceStatus {
    pub slice: String,
    #[schema(required = true)]
    pub job_id: Option<String>,
    pub state: String,
    #[schema(required = true)]
    pub refusal: Option<serde_json::Value>,
    #[schema(required = true)]
    pub path: Option<String>,
    pub published: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct QueryDocumentSlices {
    pub slices: Vec<QueryDocumentSliceStatus>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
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

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PendingDocumentDenials {
    pub events: Vec<PendingDocumentDenial>,
    pub next: Option<String>,
}

/// A currently skipped item observed during document-source enumeration.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSkipStatus {
    pub item_id: String,
    pub reason: String,
    pub observed_at: chrono::DateTime<chrono::Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DocumentSkipPage {
    pub items: Vec<DocumentSkipStatus>,
    pub next: Option<String>,
}

/// Matrix's last committed publication of a document-source item.
#[derive(Clone, Serialize, Deserialize, utoipa::ToSchema)]
#[serde(rename_all = "camelCase")]
pub struct DocumentSourceItemStatus {
    pub asset_ref: String,
    pub item_id: String,
    pub server_path: String,
    pub provenance: Option<serde_json::Value>,
}

/// `POST /v1/mappings/{name}/promote`. The decision id is the
/// operator's record — a ticket, a change number — and it is required, because
/// a promotion nobody can trace to a decision is a promotion nobody made.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PromoteRequest {
    pub decision_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_run: Option<ExpectedPromotionRun>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Review the latest mapping version and completed run before promotion.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ExpectedPromotionRun {
    pub mapping_version: i32,
    pub run_id: String,
}

/// `POST /v1/mappings/{name}/demote` and `.../rollback`.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct DecisionRequest {
    pub decision_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_promotion: Option<ExpectedPromotion>,
}

/// Identity of the reviewed active row, scoped to the tenant and mapping.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct ExpectedPromotion {
    /// The promotion status response's promoted_version.
    pub mapping_version: i32,
    /// The promotion status response's promoted_at, copied verbatim.
    pub promoted_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PromotionGates {
    pub identity_precision: f64,
    pub value_conformance: f64,
    pub min_identity_precision: f64,
    pub min_value_conformance: f64,
    pub observations: i64,
    #[schema(required = true)]
    pub run_id: Option<String>,
}

/// One completed run's gate values, with the verdict the CURRENT thresholds
/// would give it.
///
/// `would_pass` is computed against the thresholds in force right now, not the
/// ones in force when the run happened — which is the point. Lowering
/// `MUNARIUM_MATRIX_PROMOTION_MIN_IDENTITY_PRECISION` and re-reading this
/// series shows exactly which past runs the change would have admitted, before
/// anything is promoted under the new number.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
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

/// `GET /v1/mappings/{name}/gate-history` — the promotion gates over time.
///
/// Exists because the owner confirmed the 0.95 identity-precision threshold
/// **with monitoring**: a number nobody can watch is a number nobody can
/// revise on evidence.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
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

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PromotionStatus {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = WhoAmIResponse, required = false)]
    pub principal: Option<WhoAmIResponse>,
    pub mapping: String,
    pub mode: String,
    pub promoted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = i32, required = false)]
    pub promoted_version: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, required = false)]
    pub decision_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = String, required = false)]
    pub promoted_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = PromotionGates, required = false)]
    pub gates: Option<PromotionGates>,
    pub authority_scopes: usize,
    /// The most recent reconcile pass, whatever its state — so an operator who
    /// just queued a pass can see whether it refused without reading the
    /// journal separately.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = MappingRun, required = false)]
    pub latest_run: Option<MappingRun>,
}

/// One reconcile pass as the store recorded it.
#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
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
    #[schema(value_type = String, required = false)]
    pub ended_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, utoipa::ToSchema)]
pub struct RollbackResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schema(value_type = WhoAmIResponse, required = false)]
    pub principal: Option<WhoAmIResponse>,
    pub mapping: String,
    pub decision_id: String,
    pub superseded: u64,
    pub skipped_no_prior: u64,
    pub already_rolled_back: u64,
    pub disputed: u64,
}

// ---------------------------------------------------------------------------
// Management reads (1.6.0): reports, jobs and the effective configuration.
// Every one is tenant-scoped and needs the `mgmt` role.
// ---------------------------------------------------------------------------

/// `GET /v1/reports/queues`: job counts by queue and state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct QueueReport {
    pub queues: Vec<QueueDepthRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct QueueDepthRow {
    /// `sync` or `reconcile`.
    pub queue: String,
    pub state: String,
    pub count: i64,
    /// Age of the oldest job in this state, in seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oldest_age_seconds: Option<i64>,
}

/// `GET /v1/reports/activity`: journal rows per kind in the window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ActivityReport {
    /// The window used, in hours: the `hours` parameter, or 24.
    pub hours: i64,
    pub kinds: Vec<ActivityRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ActivityRow {
    pub kind: String,
    pub total: i64,
    /// Rows that carry a refusal code.
    pub refused: i64,
}

/// `GET /v1/reports/refusals`: refusals by code in the window, most frequent
/// first, at most 25.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RefusalReport {
    pub hours: i64,
    pub refusals: Vec<RefusalCountRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct RefusalCountRow {
    pub code: String,
    /// The journal kind the refusals were recorded under.
    pub kind: String,
    pub count: i64,
}

/// `GET /v1/reports/budgets`: the budget ledger for the current hour window,
/// the window the ceiling is enforced over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BudgetReport {
    pub sources: Vec<BudgetLedgerRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct BudgetLedgerRow {
    pub source: String,
    pub held: i64,
    pub settled: i64,
    pub released: i64,
}

/// `GET /v1/reports/sync-runs`: recent sync runs, newest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SyncRunsReport {
    pub runs: Vec<SyncRunRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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

/// `GET /v1/reports/checkpoints`: the stored sync checkpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct CheckpointsReport {
    pub checkpoints: Vec<CheckpointRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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

/// `GET /v1/reports/verifications`: the latest verification on record per
/// query contract, metric view and data view.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VerificationsReport {
    pub verifications: Vec<VerificationRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct VerificationRow {
    /// `QueryContract`, `MetricView` or `DataView`.
    pub kind: String,
    pub name: String,
    pub fingerprint: String,
    pub passed: i32,
    pub failed: i32,
    pub verified_at: String,
}

/// `GET /v1/reports/drift`: assets whose latest successful apply came from an
/// operator console and that have not been applied again since.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DriftReport {
    pub assets: Vec<DriftedAssetRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct DriftedAssetRow {
    /// Registry kind, or null for a legacy apply with no recorded kind.
    pub kind: Option<String>,
    pub asset_ref: String,
    /// Caller correlation ID of the in-place apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    /// Operator decision ID recorded separately from the caller correlation ID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision_id: Option<String>,
    pub applied_at: String,
}

/// `GET /v1/jobs`: one page of jobs from the sync and reconcile queues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct JobListResponse {
    pub jobs: Vec<JobRow>,
    /// Pass as `cursor` for the next page. Absent on the last page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// One sync, document, query-document or mapping job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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

/// `GET /v1/config/effective`: what this process runs with.
///
/// Secret settings show `present` or `absent`. File settings show their path
/// and whether the file was readable at startup. Secret references show their
/// form and whether they resolve now.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct SecretReferenceStatus {
    /// The reference as written in the asset, for example `env:CRM_RO`.
    pub reference: String,
    /// The assets (`kind/name@version`) that name it.
    pub assets: Vec<String>,
    /// Whether it resolves in this process now. The value is never read
    /// into the response.
    pub resolves: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct AmbientCredential {
    /// `aws` or `azure`.
    pub provider: String,
    pub variable: String,
    pub present: bool,
    /// The adapters and connectors that may read it.
    pub used_by: Vec<String>,
}
