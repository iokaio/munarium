# SPDX-License-Identifier: Apache-2.0
"""Generated from OpenAPI by scripts/generate_client_models.py."""

from __future__ import annotations

from typing import Annotated, Any

from pydantic import BaseModel, ConfigDict, Field

UInt64 = Annotated[int, Field(strict=True, ge=0, le=2**64 - 1)]
UInt32 = Annotated[int, Field(strict=True, ge=0, le=2**32 - 1)]

CapabilityReason = str
CapabilityStatus = str
ClaimStatusDto = str
ClaimTypeDto = str
CollectionAvailabilityDto = str
Continuity = str
Coverage = str
FeedbackCategory = str
GrantKind = str
IdentityKind = str
MonetaryBasis = str
ProvenanceDto = str
SeverityDto = str
StatusState = str
StoreSupport = str
UsageSource = str
Value = Any


class _Model(BaseModel):
    model_config = ConfigDict(extra="allow")


class AccessModelRoute(_Model):
    access_level: int
    enabled: bool
    max_context_characters: UInt64
    max_output_tokens: UInt32
    provider: str
    tier: str


class Action(_Model):
    action: str
    after: str | None = None
    jti: str | None = None
    operation_id: str | None = None


class AdmissionPoolUsage(_Model):
    capacity: UInt64
    in_use: UInt64
    plane: str
    pool: str


class AnchorDto(_Model):
    detail_key: str
    id: str
    locked_at_scope: str | None = None
    locked_value: str
    seq: UInt64
    status: str
    version_id: str


class AnchorsResponse(_Model):
    anchors: list[AnchorDto]


class AnswerCitation(_Model):
    id: str
    quote: str


class AnswerContent(_Model):
    answer: str
    citations: list[AnswerCitation]
    status: str


class AnswerFeedback(_Model):
    category: FeedbackCategory
    link: RecordLink | None = None
    note: str | None = None
    ordinal: int
    session_id: str


class AnswerPage(_Model):
    items: list[AnswerReview]
    next_after: int | None = None


class AnswerRequest(_Model):
    expected_model: str | None = None
    expected_provider: str | None = None
    multi_collection: bool | None = None
    question: str
    sources: list[AnswerSource]


class AnswerResponse(_Model):
    api_version: str
    content: AnswerContent
    input_tokens: UInt64
    model: str
    model_context: ModelContextDto | None = None
    multi_collection: MultiCollectionDto | None = None
    output_tokens: UInt64
    provider: str
    references: list[SourceReference]


class AnswerReview(_Model):
    answer: Any | None = None
    author: str
    collections: list[str]
    created_at: str
    ended_at: str | None = None
    history: list[Any]
    id: int
    question: str | None = None
    reason: str | None = None
    reviewed_at: str | None = None
    reviewer: str | None = None
    state: str
    withdrawal: str | None = None


class AnswerSource(_Model):
    collection: str
    id: str
    index_version: str
    source_content_hash: str
    source_id: str
    source_path: str
    text: str


class AppendEventsRequest(_Model):
    candidate_text: str | None = None
    claims: list[ProposeClaimRequest]
    expected_head: UInt64 | None = None


class AppendEventsResponse(_Model):
    claims: list[ClaimDto]
    findings: list[GateFindingDto]
    head_seq: UInt64


class ApplicationCommand(_Model):
    action: str
    application_id: str | None = None
    expires_at: int | None = None
    jti: str | None = None
    key_id: str | None = None
    operation_id: str | None = None
    registration: Registration | None = None
    revision: int | None = None
    state: str | None = None
    workload: WorkloadBinding | None = None
    workload_id: str | None = None


class ApplicationExchange(_Model):
    access_level: int
    application_id: str
    compartments: list[str]
    grant: GrantRequest | None = None
    operation_id: str
    runbooks: list[str]
    scopes: list[str]
    tenant: str
    ttl_secs: UInt64


class AppliedDocDto(_Model):
    kind: str
    path: str
    ref: str
    yaml_hash: str


class ApplyChronologyRulesResponse(_Model):
    name: str
    rule_count: UInt64


class ApplyDraftResponse(_Model):
    applied: list[AppliedDocDto]


class ApplyProviderConfigResponse(_Model):
    config_name: str


class ApplyRunbookResponse(_Model):
    runbook_ref: str


class ApplyShapeResponse(_Model):
    event_id: str | None = None
    shape_ref: str
    yaml_hash: str


class AssistDraftRequest(_Model):
    description: str | None = None
    instructions: str | None = None
    model: str | None = None
    provider: str | None = None
    tier: str | None = None


class AssistDraftResponse(_Model):
    assist_note: str | None = None
    documents: list[DraftDocumentDto]
    suggestions: list[SuggestionDto] | None = None
    validation: DraftValidationResponse


class AttributedStatementDto(_Model):
    citations: list[CollectionCitationDto]
    end: UInt32
    start: UInt32
    uncited: bool


class AuditEntryDto(_Model):
    created_at: str
    id: str
    latency_ms: int | None = None
    method: str
    plane: str
    request: Any | None = None
    request_id: str | None = None
    response: Any | None = None
    runbook_ref: str | None = None
    session_id: str | None = None
    status: int | None = None
    token_jti: str | None = None
    uid: str


class AuditResponse(_Model):
    entries: list[AuditEntryDto]
    next_before: str | None = None
    next_cursor: str | None = None


class BudgetAdjustment(_Model):
    correction: BudgetCorrection
    previous: BudgetEvidence
    result: BudgetEvidence


class BudgetCorrection(_Model):
    accounted_units: str
    evidence_ref: str
    expected_revision: str
    id: str
    usage: BudgetUsage


class BudgetEvidence(_Model):
    accounted_units: str
    config: str
    day: str
    estimator_revision: str | None = None
    original_units: str | None = None
    reservation_id: str
    revision: str
    state: str
    tier: str
    usage: BudgetUsage | None = None


class BudgetReportResponse(_Model):
    next_cursor: str | None = None
    rows: list[BudgetRow]


class BudgetRow(_Model):
    config: str
    day: str
    held_tokens: int
    held_tokens_exact: str | None = None
    limit: int | None = None
    remaining: int | None = None
    reservations: int
    settled_tokens: int
    settled_tokens_exact: str | None = None
    tier: str


class BudgetUsage(_Model):
    input_tokens: str | None = None
    output_tokens: str | None = None
    source: UsageSource


class BudgetUsageReport(_Model):
    complete_observations: UInt64
    day: str
    next_cursor: str | None = None
    partial_observations: UInt64
    reservations: list[BudgetEvidence]
    scope: str
    totals_scope: str | None = None
    unknown_observations: UInt64
    unrecorded_invocations: UInt64 | None = None


class BuildQueueBacklog(_Model):
    oldest_pending_age_seconds: float | None = None
    pending: int
    running: int


class BuildQueueReport(_Model):
    backlog: BuildQueueBacklog | None = None
    reason: str | None = None
    status: str


class BulkChunkRequest(_Model):
    files: list[IngestFileRequest]


class BulkChunkResponse(_Model):
    bulk_id: str
    failed: UInt64
    pending: UInt64
    results: list[IngestResultDto]
    skipped_existing: UInt64
    stored: UInt64


class BulkCompleteResponse(_Model):
    bulk_id: str
    mismatched: list[str]
    mismatched_count: UInt64
    missing: list[str]
    missing_count: UInt64
    skipped_existing: UInt64
    status: str
    stored: UInt64
    total: UInt64


class BulkFileErrorDto(_Model):
    error: str
    filename: str


class BulkManifestEntry(_Model):
    bytes_len: UInt64
    document_date: str | None = None
    filename: str
    media_type: str
    sha256: str


class BulkManifestProgress(_Model):
    bulk_id: str
    received: UInt64
    status: str
    total: UInt64


class BulkManifestRequest(_Model):
    label: str | None = None
    total: UInt64


class BulkNeededPage(_Model):
    needed: list[str]
    next_after: str | None = None


class BulkOpenRequest(_Model):
    files: list[BulkManifestEntry]
    label: str | None = None


class BulkOpenResponse(_Model):
    already_present: UInt64
    bulk_id: str
    needed: list[str]
    total: UInt64


class BulkPartRequest(_Model):
    files: list[BulkManifestEntry]
    part: UInt32


class BulkStatusResponse(_Model):
    bulk_id: str
    completed_at: str | None = None
    created_at: str
    expires_at: str
    failed: UInt64
    failures: list[BulkFileErrorDto]
    label: str | None = None
    needed: list[str] | None = None
    next_part: UInt32 | None = None
    next_parts_after: UInt32 | None = None
    part_sizes: list[UInt32] | None = None
    pending: UInt64
    received: UInt64 | None = None
    skipped_existing: UInt64
    status: str
    stored: UInt64
    total: UInt64


class BundleToolDto(_Model):
    name: str
    version: str


class BundleValidationDto(_Model):
    errors: UInt64
    infos: UInt64
    valid: bool
    warns: UInt64


class CacheUse(_Model):
    cache: str
    limit_bytes: UInt64
    used_bytes: UInt64


class CapabilityObservation(_Model):
    id: str
    observed_at: str
    reason: CapabilityReason
    stale: bool
    status: CapabilityStatus
    version: UInt32


class CapabilityReport(_Model):
    capabilities: list[CapabilityObservation]
    catalogue_version: UInt32
    component_versions: ComponentVersions
    configuration_revision: str
    continuity: Continuity
    coverage: Coverage
    installation_id: str
    observed_at: str
    postgres_features: list[PostgresFeature]
    recovery_epoch: int | None = None
    report_version: UInt32
    tenant_id: str


class CertificationDto(_Model):
    id: int
    reviewed_at: str


class CertifiedSetting(_Model):
    enabled: bool


class CertifyAnswer(_Model):
    id: int
    reason: str


class CitationIdentity(_Model):
    chunk_id: str
    collection: str
    source_content_hash: str
    source_id: str
    source_path: str


class ClaimDto(_Model):
    claim_type: ClaimTypeDto
    confidence: float | None = None
    entity_id: str | None = None
    evidence: Any | None = None
    id: str
    key: str
    normalized_text: str
    origin: ClaimOriginDto | None = None
    provenance: ProvenanceDto
    scope_path: str | None = None
    seq: UInt64
    shape_ref: str | None = None
    status: ClaimStatusDto
    subject: str
    supersedes_id: str | None = None
    value: str
    version_id: str


class ClaimOriginDto(_Model):
    event_position: str | None = None
    evidence_id: str | None = None
    kind: str
    mapping_version: str
    observed_at: str | None = None
    row_key: str
    source_id: str


class CollectionCitationDto(_Model):
    chunk_id: str
    collection: str
    index_version: str


class CollectionConflictDto(_Model):
    left: ConflictSideDto
    right: ConflictSideDto


class CollectionDto(_Model):
    access_level: int
    active_index: str | None = None
    compartments: list[str]
    created_at: str
    description: str | None = None
    id: str
    name: str
    shape_ref: str
    source_count: int
    status: str


class CollectionEnvelopeDto(_Model):
    collection: str
    documents_without_metadata_left_out: bool | None = None
    envelope: ProvenanceEnvelopeDto
    filter: Any | None = None


class CollectionGovernance(_Model):
    publications: list[Publication] | None = None
    query: QueryPolicy | None = None
    relations: list[DocumentRelation] | None = None
    revision: int | None = None


class CollectionIndexActivateRequest(_Model):
    expected_active: str | None = None
    index_version_id: str


class CollectionIndexActivateResponse(_Model):
    activated: bool
    active: str | None = None
    waits: bool | None = None


class CollectionInferenceDto(_Model):
    active_index_id: str | None = None
    collection_id: str
    embedding: InferenceEmbeddingSettings | None = None
    placement: InferencePlacementRequirement | None = None
    prior_index_id: str | None = None
    provider_config: str | None = None
    rerank: InferenceRerankSettings | None = None
    revision: UInt64
    semantic_chunks: UInt64 | None = None
    semantic_index_id: str | None = None
    semantic_vectors: UInt64 | None = None
    shadow: InferenceShadowSettings | None = None
    stages: list[InferenceStageStatusDto]
    state: str
    timeout_ms: UInt64 | None = None
    usage: list[InferenceUsageDto]


class CollectionOutcomeDto(_Model):
    collection: str
    hits: UInt32 | None = None
    layer: str | None = None
    outcome: str
    reason: str | None = None
    stage: str


class CollectionQuery(_Model):
    collections: list[str]
    decline_certified: bool | None = None
    effective_on: str | None = None
    filter: Any | None = None
    multi_collection: bool | None = None
    question: str


class CollectionQueryResponse(_Model):
    api_version: str
    certification: CertificationDto | None = None
    content: AnswerContent
    documents_without_metadata_left_out: bool | None = None
    effective_on: str
    execution: ReadExecutionDto | None = None
    filter: Any | None = None
    governance_revisions: dict[str, int]
    input_tokens: UInt64
    model: str
    model_context: ModelContextDto | None = None
    multi_collection: MultiCollectionDto | None = None
    output_tokens: UInt64
    provider: str
    references: list[SourceReference]
    shortened_stages: list[str] | None = None
    vocabulary_revisions: dict[str, int]
    vocabulary_truncated: bool | None = None


class CollectionsResponse(_Model):
    collections: list[CollectionDto]


class CommandRecoveryPolicy(_Model):
    mode: str


class CommandRecoveryReceipt(_Model):
    completed_at: str | None = None
    created_at: str
    key: str
    operation: str
    state: str


class CommitEvidenceResponse(_Model):
    committed: bool
    evidence_id: str
    state: str


class CompleteRequest(_Model):
    max_tokens: UInt32 | None = None
    model: str | None = None
    prompt: str | None = None
    provider: str | None = None
    system: str | None = None
    temperature: float | None = None
    tier: str | None = None
    version_id: str | None = None


class CompleteResponse(_Model):
    input_tokens: UInt64
    invocation_event_id: str | None = None
    model: str
    output_tokens: UInt64
    provider: str
    stop_reason: str
    text: str


class ComponentVersions(_Model):
    matrix_contract: str
    server: str


class ComposedContextDto(_Model):
    as_of_seq: UInt64
    content_hash: str
    estimated_tokens: UInt64
    sections: list[SectionDto]
    text: str


class ConflictSideDto(_Model):
    chunk_id: str
    collection: str
    index_version: str
    quote: str


class ConnectionPlan(_Model):
    fits: bool | None = None
    other_connections: list[ConnectionUse]
    permitted_connections: UInt32 | None = None
    planned_connections: UInt32
    planned_servers: UInt32
    pool_connections: UInt32
    pool_source: str
    standby: StandbyPlan | None = None
    through_pooler: bool
    update_connections: UInt32


class ConnectionUse(_Model):
    connections: UInt32
    part: str


class ConsoleAction(_Model):
    action: str
    at: str
    auth_kind: str
    decision_id: str | None = None
    detail: str | None = None
    display_name: str | None = None
    duration_ms: int | None = None
    id: str
    instance_id: str
    issuer: str | None = None
    outcome: str
    product: str
    reason: str | None = None
    refusal_code: str | None = None
    session_id: str | None = None
    subject: str | None = None
    target: str | None = None
    tenant_id: str


class CostResponse(_Model):
    from_: str | None = Field(None, alias="from")
    next_cursor: str | None = None
    rows: list[CostRow]
    to: str | None = None


class CostRow(_Model):
    input_tokens: int
    input_tokens_exact: str | None = None
    model: str
    output_tokens: int
    output_tokens_exact: str | None = None
    overridden_turns: int
    provider: str
    turns: int


class CounterDto(_Model):
    budget: UInt64 | None = None
    key: str
    total: UInt64


class CountersResponse(_Model):
    counters: list[CounterDto]


class CoveredTurnResponse(_Model):
    collections_searched: list[str]
    completion: TurnCompletionDto | None = None
    coverage: TurnCoverageDto | None = None
    documents_without_metadata_left_out: bool | None = None
    envelopes: list[CollectionEnvelopeDto]
    execution: ReadExecutionDto | None = None
    filter: Any | None = None
    hierarchy: EvidenceHierarchyDecisionDto | None = None
    hits: list[TurnHitDto]
    ordinal: UInt32
    session_id: str
    shortened_stages: list[str] | None = None
    skipped: list[str] | None = None


class CreateCollectionRequest(_Model):
    access_level: int | None = None
    compartments: list[str] | None = None
    description: str | None = None
    name: str
    shape_ref: str


class CreateDraftRequest(_Model):
    name: str
    pattern_id: str | None = None
    seed_from_exemplar: bool | None = None


class CreateSessionResponse(_Model):
    permitted_collections: list[str]
    runbook_ref: str
    session_id: str


class CreateVersionRequest(_Model):
    metadata: Any | None = None
    parent_version_id: str | None = None


class CreateVersionResponse(_Model):
    version_id: str


class CurationPage(_Model):
    next_after: int | None = None
    records: list[CurationRecord]


class CurationRecord(_Model):
    author: str
    author_kind: IdentityKind | None = None
    content: RecordContent
    created_at: str
    id: int


class DbPoolUsage(_Model):
    idle: UInt32
    in_use: UInt32
    max_connections: UInt32
    open: UInt32


class DigestDto(_Model):
    built_from_seq: UInt64
    content: str
    content_hash: str
    scope_path: str
    tier: UInt32
    version_id: str


class DigestsResponse(_Model):
    digests: list[DigestDto]


class DisclosedSearchResponse(_Model):
    documents_without_metadata_left_out: bool | None = None
    envelope: ProvenanceEnvelopeDto
    execution: SearchExecutionDto | None = None
    filter: Any | None = None
    hits: list[SearchHitDto]


class DocumentFindingsDto(_Model):
    findings: list[ValidationFindingDto]
    path: str


class DocumentRelation(_Model):
    effective_from: str
    effective_until: str | None = None
    from_document: str
    kind: str
    to_document: str


class DraftDeleteResponse(_Model):
    draft_id: str
    status: str


class DraftDocumentDto(_Model):
    kind: str
    path: str
    sha256: str
    yaml: str


class DraftResponse(_Model):
    answers: Any
    assist_note: str | None = None
    created_at: str
    created_by: str
    documents: list[DraftDocumentDto]
    draft_id: str
    interview: list[InterviewSectionDto]
    name: str
    pattern_id: str | None = None
    state: str
    todos: list[str] | None = None
    updated_at: str
    validation: DraftValidationResponse | None = None


class DraftSummaryDto(_Model):
    created_by: str
    draft_id: str
    name: str
    pattern_id: str | None = None
    state: str
    updated_at: str


class DraftValidationResponse(_Model):
    documents: list[DocumentFindingsDto]
    set_findings: list[ValidationFindingDto]
    todos: list[str] | None = None
    valid: bool


class DraftsResponse(_Model):
    drafts: list[DraftSummaryDto]


class EmbedRequest(_Model):
    inputs: list[str] | None = None
    model: str | None = None
    provider: str | None = None
    version_id: str | None = None


class EmbedResponse(_Model):
    cache_hit: bool
    dimensions: UInt64
    invocation_event_id: str | None = None
    model: str
    provider: str
    vectors: list[list[float]]


class EndpointReport(_Model):
    attempt_reasons: dict[str, int]
    attempts: int
    fallback_reasons: dict[str, int]
    fallbacks: int
    latency_samples: int
    outcomes: dict[str, int]
    p50_latency_ms: float | None = None
    p95_latency_ms: float | None = None
    provider_config: str


class EndpointRow(_Model):
    avg_latency_ms: float | None = None
    error_rate: float
    method: str
    p95_latency_ms: float | None = None
    requests: int


class EndpointsResponse(_Model):
    next_cursor: str | None = None
    rows: list[EndpointRow]
    window: str


class Evaluation(_Model):
    created_at: str
    created_by: str
    delete_keys: bool
    done: int
    failed: int
    finished_at: str | None = None
    id: str
    keys_deleted_at: str | None = None
    parallel: int
    passed: int
    plan: Any
    questions: int
    runbook_ref: str
    started_at: str | None = None
    state: str
    stop: str


class EvaluationList(_Model):
    evaluations: list[Evaluation]
    next_before: str | None = None


class EvaluationResult(_Model):
    evaluation: Evaluation
    next_after: int | None = None
    result: Any | None = None
    rows: list[Any]


class EvidenceAccessDto(_Model):
    at: str
    kind: str
    outcome: str
    row_from: int | None = None
    row_limit: int | None = None
    uid: str


class EvidenceAccessesResponse(_Model):
    accesses: list[EvidenceAccessDto]
    evidence_id: str
    truncated: bool | None = None


class EvidenceGrantDto(_Model):
    expires_at: str
    grant_id: str


class EvidenceHierarchyDecisionDto(_Model):
    completeness_available: bool
    conflicts_policy: str
    disclosed_conflicts: UInt32 | None = None
    intent_explicit: bool
    intent_kind: str | None = None
    layers: list[LayerOutcomeDto]
    profile: str


class EvidenceLayerStatsDto(_Model):
    complete: int
    layer: str
    p50_ms: int
    p95_ms: int
    profile: str
    refusal_codes: list[str]
    refusals: int
    turns: int


class EvidenceReportResponse(_Model):
    completeness_available: int
    hierarchy_turns: int
    layers: list[EvidenceLayerStatsDto]
    legacy_turns: int
    next_cursor: str | None = None
    turns_complete_from: str | None = None
    window: str


class EvidenceRowsResponse(_Model):
    evidence_id: str
    from_: UInt64 = Field(alias="from")
    has_more: bool
    rows: list[Any]
    total: UInt64


class ExportDraftResponse(_Model):
    apiVersion: str
    apply_order: list[str]
    created_at: str
    draft_id: str
    files: Any
    hashes: Any
    kind: str
    manifest_hash: str
    name: str
    tool: BundleToolDto
    validation: BundleValidationDto


class FactsResponse(_Model):
    as_of_seq: UInt64
    facts: list[ClaimDto]
    head_seq: UInt64


class FeedbackSnapshot(_Model):
    citations: list[CitationIdentity]
    collections_searched: list[str]
    feedback: AnswerFeedback
    indexes: list[TurnIndex]
    runbook_ref: str
    source_ids: list[str]


class FindingsResponse(_Model):
    findings: list[StoredFindingDto]
    truncated: bool | None = None


class FulfillPromiseResponse(_Model):
    fulfilled: bool


class GateFindingDto(_Model):
    detail: Any | None = None
    message: str
    rule_id: str
    scope_path: str | None = None
    severity: SeverityDto


class GetClaimResponse(_Model):
    claim: ClaimDto
    superseded: bool
    superseded_by: str | None = None


class GrantCommand(_Model):
    action: str
    after: str | None = None
    application_id: str
    jti: str | None = None
    operation_id: str | None = None
    tenant: str


class GrantRequest(_Model):
    identity_token: str | None = None
    purpose: str
    rule_id: str


class HeadResponse(_Model):
    head_seq: UInt64


class HealthAiCheck(_Model):
    detail: str
    latency_ms: UInt64 | None = None
    model: str
    ok: bool
    provider: str
    skipped: bool
    tier: str


class HealthAiResponse(_Model):
    checks: list[HealthAiCheck]
    healthy: bool


class IndexArtifactBackfillRequest(_Model):
    collection_id: str


class IndexArtifactBackfillResponse(_Model):
    collection_id: str
    complete: bool
    policy: str
    versions: list[IndexArtifactBackfillVersionDto]


class IndexArtifactBackfillVersionDto(_Model):
    error: str | None = None
    index_version_id: str
    outcome: str
    reason: str


class IndexArtifactBindRequest(_Model):
    artifact_id: str
    expected_generation: int | None = None
    reason: str | None = None
    slot: str


class IndexArtifactBindingDto(_Model):
    artifact_id: str
    generation: int
    slot: str


class IndexArtifactBuildDto(_Model):
    artifact_id: str | None = None
    bound_staged: bool
    chunks: UInt64
    index_version_id: str
    outcome: str


class IndexArtifactDto(_Model):
    artifact_id: str
    artifact_plan_sha256: str
    bytes_len: int
    engine_id: str
    file_count: int
    format_version: int
    state: str


class IndexArtifactPromoteRequest(_Model):
    expected_serving_generation: int | None = None
    expected_staged_generation: int
    reason: str | None = None


class IndexArtifactStatusDto(_Model):
    artifacts: list[IndexArtifactDto]
    bindings: list[IndexArtifactBindingDto]
    index_version_id: str


class IndexArtifactVerifyDto(_Model):
    artifact_id: str
    detail: str | None = None
    verified: bool


class IndexArtifactVerifyResponse(_Model):
    index_version_id: str
    results: list[IndexArtifactVerifyDto]


class IndexBuildJobDto(_Model):
    attempts: int
    claimed_by: str | None = None
    created_at: str
    error: str | None = None
    error_code: str | None = None
    index_version_id: str | None = None
    job_id: str
    kind: str
    result: Any | None = None
    scope_id: str | None = None
    scope_kind: str | None = None
    state: str


class IndexBuildJobEventDto(_Model):
    claimed_by: str | None = None
    from_state: str | None = None
    generation: int
    kind: str
    phase: str | None = None
    recorded_at: str
    seq: int
    to_state: str


class IndexBuildJobEventsResponse(_Model):
    events: list[IndexBuildJobEventDto]
    gap: bool
    job_id: str
    next_cursor: str


class IndexBuildJobListResponse(_Model):
    jobs: list[IndexBuildJobDto]
    truncated: bool | None = None


class IndexBuildJobProgressDto(_Model):
    generation: int
    job_id: str
    last_advance_at: str | None = None
    phase: str | None = None
    state: str
    units_done: int | None = None
    units_total: int | None = None


class IndexBuildJobRequest(_Model):
    collection_id: str | None = None
    correlation_id: str | None = None
    index_version_id: str | None = None
    kind: str
    max_chars: UInt64 | None = None
    watermark_seq: UInt64 | None = None


class IndexBuildJobVersionDto(_Model):
    artifact_id: str | None = None
    attempt_generation: int | None = None
    attempt_id: str | None = None
    attempt_state: str | None = None
    attempts: int
    catalog: str | None = None
    committed_generation: int | None = None
    disposition: str | None = None
    index_version_id: str
    logical_version: str
    manifest: str
    selected_ordinal: int | None = None
    staged_bound: bool


class IndexBuildJobVersionsResponse(_Model):
    history: str
    job_id: str
    next_cursor: str | None = None
    state: str
    versions: list[IndexBuildJobVersionDto]


class IndexStatusResponse(_Model):
    active: bool
    event_watermark: UInt64
    index_version: str
    manifest: Any
    shape_ref: str


class InferenceBindingRequest(_Model):
    embedding: InferenceEmbeddingSettings | None = None
    expected_revision: UInt64
    placement: InferencePlacementRequirement | None = None
    provider_config: str
    rerank: InferenceRerankSettings | None = None
    shadow: InferenceShadowSettings | None = None
    timeout_ms: UInt64 | None = None


class InferenceEmbeddingSettings(_Model):
    model: str
    passage_instruction: str | None = None
    policy: str | None = None
    query_instruction: str | None = None


class InferencePlacementRequirement(_Model):
    isolation: str
    processing: dict[str, str] | None = None


class InferenceProbeCheckDto(_Model):
    check: str
    passed: bool
    reason: str | None = None


class InferenceProbeResponse(_Model):
    checks: list[InferenceProbeCheckDto]
    embed_dimensions: UInt64 | None = None
    embed_model: str | None = None
    endpoint_fingerprint: str
    passed: bool
    probe_id: str
    provider_config: str
    rerank_model: str | None = None


class InferenceReportResponse(_Model):
    endpoints: list[EndpointReport]
    from_: str = Field(alias="from")
    next_cursor: str | None = None
    to: str


class InferenceRerankSettings(_Model):
    instruction: str | None = None
    max_candidates: UInt64 | None = None
    max_document_bytes: UInt64 | None = None
    model: str
    policy: str | None = None


class InferenceRevisionRequest(_Model):
    expected_revision: UInt64


class InferenceShadowSettings(_Model):
    rerank: bool | None = None
    semantic_index: bool | None = None


class InferenceStageStatusDto(_Model):
    identity: str | None = None
    model: str
    policy: str
    reason: str | None = None
    stage: str
    state: str


class InferenceStatusResponse(_Model):
    comparison: list[ModelComparison]
    host: str
    inference_enabled: bool
    models: StatusCheck_ServedModels
    provider_config: str
    readiness: StatusCheck_Readiness
    scheme: str


class InferenceUsageDto(_Model):
    accounted_units: UInt64
    accounted_units_exact: str | None = None
    attempts: UInt64
    missing_usage: UInt64
    purpose: str


class IngestBatchRequest(_Model):
    files: list[IngestFileRequest]


class IngestBatchResponse(_Model):
    results: list[IngestResultDto]


class IngestFileRequest(_Model):
    collections: list[str] | None = None
    content_base64: str
    document_date: str | None = None
    filename: str
    media_type: str
    sha256: str | None = None


class IngestResultDto(_Model):
    bound_to: list[str]
    document_date: str | None = None
    document_date_removed: bool | None = None
    error: str | None = None
    existed: bool
    filename: str
    sha256: str | None = None
    source_id: str | None = None


class InterviewQuestionDto(_Model):
    choices: list[str] | None = None
    default: Any | None = None
    guidance: str
    id: str
    kind: str
    maps_to: str
    prompt: str
    required: bool


class InterviewSectionDto(_Model):
    doc_ref: str
    id: str
    questions: list[InterviewQuestionDto]
    title: str


class IssueTokenRequest(_Model):
    access_level: int
    compartments: list[str] | None = None
    mcp_sets: list[str] | None = None
    runbook_refs: list[str] | None = None
    scopes: list[str]
    ttl_secs: UInt64 | None = None
    uid: str


class IssueTokenResponse(_Model):
    expires_at: str
    jti: str
    token: str


class LayerOutcomeDto(_Model):
    block: str
    elapsed_ms: UInt64
    evidence_id: str | None = None
    layer: str
    refusal_code: str | None = None
    requirement: str
    role: str
    supports_completeness: bool
    truncated: bool | None = None


class LegalHoldRequest(_Model):
    hold: bool


class LimitReport(_Model):
    limits: list[LimitRow]


class LimitRow(_Model):
    class_: str = Field(alias="class")
    default: UInt64 | None = None
    description: str
    fixed: bool
    maximum: UInt64 | None = None
    minimum: UInt64
    name: str
    out_of_range: str
    owner: str
    scope: str
    source: str
    unit: str
    used: UInt64 | None = None
    value: UInt64 | None = None


class LineageResponse(_Model):
    version_ids: list[str]


class LiveReplica(_Model):
    capabilities: list[str]
    instance_id: str
    mcp_generation_policy_sha256: str | None = None
    mcp_set_policy_sha256: str | None = None
    mcp_tool_sets_file_sha256: str | None = None
    plane: str
    replica_count: UInt32
    replica_id: str
    seconds_since_heartbeat: float
    version: str


class LiveSearchServer(_Model):
    group: str | None = None
    instance_id: str
    ready: bool
    zone: str | None = None


class LockAnchorRequest(_Model):
    evidence: Any | None = None
    key: str
    scope_path: str | None = None
    subject: str
    value: str


class MatrixDataViewDto(_Model):
    access_level: int
    contract: str
    name: str
    runbook_ref: str


class MatrixReportResponse(_Model):
    circuit_open: bool
    configured: bool
    consecutive_failures: UInt64
    data_views: list[MatrixDataViewDto]
    next_cursor: str | None = None


class MaxTokensBudgets(_Model):
    authoring_assist: UInt32
    complete_default: UInt32
    healthai_probe: UInt32
    hierarchy_classifier: UInt32
    hierarchy_intent: UInt32
    query_expansion: UInt32
    runbook_advisory: UInt32
    turn_completion: UInt32


class MaxTokensResponse(_Model):
    authoring_assist: UInt32
    complete_default: UInt32
    healthai_probe: UInt32
    hierarchy_classifier: UInt32
    hierarchy_intent: UInt32
    query_expansion: UInt32
    runbook_advisory: UInt32
    source: str
    turn_completion: UInt32
    updated_at: str | None = None


class MemoryPlan(_Model):
    audit_bytes: UInt64
    caches: list[CacheUse]
    container_bytes: UInt64 | None = None
    fits: bool | None = None
    planned_bytes: UInt64
    request_bytes: UInt64
    small_bodies_bytes: UInt64


class ModelComparison(_Model):
    model: str
    reason: str | None = None
    stage: str


class ModelContextDto(_Model):
    estimate: str | None = None
    passages_omitted: UInt32
    passages_sent: UInt32
    reserved_output_tokens: UInt32
    window: str
    window_tokens: UInt32 | None = None


class ModelOverrideDto(_Model):
    model: str | None = None
    provider: str | None = None
    tier: str | None = None


class MonetaryAttempt(_Model):
    accounted_units: str
    calculation: MonetaryCalculation
    id: str
    invocation_id: str
    model: str
    provider: str
    revision: int
    route: str
    submitted_at: str
    unresolved: bool
    usage: MonetaryUsage


class MonetaryCalculation(_Model):
    currency: str | None = None
    micro_units: str | None = None
    missing_price: bool
    missing_usage: bool
    price_id: str | None = None
    unknown_categories: bool


class MonetaryCoverage(_Model):
    attempts: UInt64
    missing_price: UInt64
    missing_usage: UInt64
    priced: UInt64
    unknown_categories: UInt64
    unresolved: UInt64


class MonetaryObservation(_Model):
    accounted_units: UInt64
    attempt_id: str
    evidence_ref: str
    id: str
    previous_revision: UInt64
    price_id: str | None = None
    resolved: bool
    usage: MonetaryUsage


class MonetaryPrice(_Model):
    basis: MonetaryBasis
    currency: str
    id: str
    model: str
    provider: str
    rates: dict[str, MonetaryRate]
    route: str
    valid_from: str
    valid_until: str


class MonetaryPriceReceipt(_Model):
    id: str


class MonetaryRate(_Model):
    micro_units: UInt64
    per_tokens: UInt64


class MonetaryReport(_Model):
    accounted_units: str
    attempts: list[MonetaryAttempt]
    coverage: MonetaryCoverage
    entire_tenant_bill: bool
    known_subtotals_micro_units: dict[str, str]
    next_cursor: str | None = None
    observed_input_tokens: str
    observed_output_tokens: str
    scope: str
    totals_scope: str | None = None
    unrecorded_attempts: UInt64 | None = None


class MonetaryUsage(_Model):
    cache_read: UInt64 | None = None
    cache_write: UInt64 | None = None
    context: UInt64 | None = None
    input: UInt64 | None = None
    output: UInt64 | None = None
    reasoning: UInt64 | None = None
    unknown_categories: bool


class MultiCollectionDto(_Model):
    compared: list[str]
    conflicts: list[CollectionConflictDto]
    exhaustive: bool
    not_searched: list[str]
    partial: bool
    statements: list[AttributedStatementDto]
    unverified: UInt32


class NamedYamlDto(_Model):
    name: str
    yaml: str


class OkResponse(_Model):
    ok: bool


class OpenPromiseRequest(_Model):
    description: str
    due_scope: str | None = None
    key: str
    kind: str
    origin_scope: str | None = None


class PageRegion(_Model):
    height: float
    width: float
    x: float
    y: float


class PatternDetailResponse(_Model):
    decision_notes: list[str]
    description: str
    guidance: str
    has_completion: bool
    id: str
    name: str
    runbook_yaml: str
    shapes: list[NamedYamlDto]
    start_from: str


class PatternSummaryDto(_Model):
    description: str
    guidance: str
    has_completion: bool
    id: str
    name: str
    start_from: str


class PatternsResponse(_Model):
    patterns: list[PatternSummaryDto]


class PostgresFeature(_Model):
    description: str
    id: str
    support: StoreSupport


class Problem(_Model):
    actual: UInt64 | None = None
    detail: str | None = None
    expected: UInt64 | None = None
    gate_findings: list[GateFindingDto] | None = None
    id: str | None = None
    kind: str | None = None
    policy_citation: str | None = None
    retry_action: str | None = None
    retryable: bool | None = None
    shape_ref: str | None = None
    status: UInt32
    title: str
    type: str


class PromiseDto(_Model):
    description: str
    due_scope: str | None = None
    fulfilled_seq: UInt64 | None = None
    id: str
    key: str
    kind: str
    origin_scope: str | None = None
    seq: UInt64
    status: str
    version_id: str


class PromisesResponse(_Model):
    overdue_findings: list[GateFindingDto] | None = None
    promises: list[PromiseDto]


class ProposeClaimRequest(_Model):
    claim_type: ClaimTypeDto
    confidence: float | None = None
    entity_id: str | None = None
    evidence: Any | None = None
    expected_head: UInt64 | None = None
    key: str
    origin: ClaimOriginDto | None = None
    provenance: ProvenanceDto | None = None
    scope_path: str | None = None
    shape_ref: str | None = None
    subject: str
    supersedes_id: str | None = None
    value: str


class ProposeClaimResponse(_Model):
    claim: ClaimDto
    findings: list[GateFindingDto]
    head_seq: UInt64


class ProvenanceEnvelopeDto(_Model):
    chunk_ids: list[str]
    event_watermark: UInt64
    index_version: str
    provider_fingerprint: str | None = None
    source_content_hashes: list[str]
    source_ids: list[str]
    source_paths: list[str]


class ProviderDiagnosticsResponse(_Model):
    config_name: str
    credential_alias: str | None = None
    credential_ok: bool
    credential_source: str
    provider: str


class ProviderHealthResponse(_Model):
    detail: str
    endpoint_fingerprint: str
    healthy: bool
    provider: str


class ProviderListResponse(_Model):
    providers: list[ProviderModelsDto]


class ProviderModelsDto(_Model):
    capable: str | None = None
    credential_ok: bool
    fast: str | None = None
    frontier: str | None = None
    name: str
    provider: str
    source: str


class Publication(_Model):
    collection: str
    document_id: str
    effective_from: str
    effective_until: str | None = None
    id: str
    index_version: str
    published_at: str
    source_content_hash: str
    source_id: str
    state: str


class PurgeEvidenceResponse(_Model):
    evidence_id: str
    purged: bool
    state: str


class PutSourceResponse(_Model):
    already_existed: bool
    bytes_len: UInt64
    content_hash: str
    document_date: str | None = None
    document_date_removed: bool | None = None
    source_id: str


class QueryPolicy(_Model):
    allow_external_processing: bool | None = None
    candidates_per_index: UInt64 | None = None
    enabled: bool | None = None
    historical_access_level: int | None = None
    max_context_characters: UInt64 | None = None
    max_output_tokens: UInt32 | None = None
    max_passages: UInt64 | None = None
    model_routes: list[AccessModelRoute] | None = None
    provider: str | None = None
    retrieval_concurrency: UInt64 | None = None
    tier: str | None = None


class QuotaChange(_Model):
    application_id: str | None = None
    clear: bool | None = None
    quota: str
    revision: int
    value: int | None = None


class ReadExecutionDto(_Model):
    stages: list[SearchStageDto]
    version: UInt32


class ReadyLimits(_Model):
    max_batch_tokens: UInt64
    max_body_bytes: UInt64
    max_input_tokens: UInt64
    max_items: UInt64


class ReadyStage(_Model):
    backend: str
    dimensions: UInt64 | None = None
    limits: ReadyLimits
    manifest_sha256: str | None = None
    model: str
    retrieval_model: bool
    stage: str


class RecordContent(_Model):
    answer: FeedbackSnapshot | None = None
    vocabulary: VocabularyProposal | None = None


class RecordCountsRequest(_Model):
    budget: UInt64 | None = None
    count: UInt64
    key: str
    scope_path: str


class RecordFindingsRequest(_Model):
    findings: list[GateFindingDto]


class RecordFindingsResponse(_Model):
    recorded: UInt64
    seq: UInt64
    skipped_duplicates: UInt64


class RecordIngestRequest(_Model):
    content_hash: str | None = None
    shape_ref: str | None = None


class RecordIngestResponse(_Model):
    event_id: str
    seq: UInt64


class RecordLink(_Model):
    corrects: int | None = None
    withdraws: int | None = None


class Registration(_Model):
    access_level: int
    compartments: list[str]
    expires_at: int
    grant_kind: GrantKind | None = None
    max_ttl_secs: UInt64
    name: str
    owner: str
    runbooks: list[str]
    scopes: list[str]


class RemovalConfirmRequest(_Model):
    removal_id: str


class RemovalConfirmResponse(_Model):
    runbook_ref: str
    status: str


class RemovalRequestResponse(_Model):
    expires_at: str
    removal_id: str
    runbook_ref: str


class ReplicaMembership(_Model):
    environment_id: str
    exceeds_configured: bool | None = None
    mcp_generation_policy_mismatch: bool | None = None
    mcp_set_policy_mismatch: bool | None = None
    mcp_tool_sets_file_mismatch: bool | None = None
    quota_configuration_mismatch: bool | None = None
    quota_setting_missing: list[str] | None = None
    reason: str | None = None
    replicas: list[LiveReplica]
    status: str
    unconfirmed: list[LiveReplica] | None = None


class Report(_Model):
    next_cursor: str | None = None
    rows: list[ConsoleAction]


class RetrievalRolloutDto(_Model):
    generation: int
    prewarm_staged: bool
    required_versions_policy: str
    scope_id: str
    scope_kind: str
    serving: str


class RetrievalRolloutSetRequest(_Model):
    expected_generation: int | None = None
    prewarm_staged: bool | None = None
    reason: str | None = None
    required_versions_policy: str | None = None
    scope_id: str
    scope_kind: str
    serving: str


class ReviewAction(_Model):
    action: str
    actor: str
    actor_kind: IdentityKind | None = None
    asserted: bool
    at: str
    author_kind: IdentityKind | None = None
    author_unknown: bool
    decision: str | None = None
    expected_head: int
    head: int
    issuer: str | None = None
    reason: str | None = None
    separation_checked: bool
    superseding_claim: str | None = None
    vocabulary_revision: int | None = None


class ReviewChange(_Model):
    action: str
    decision: str | None = None
    expected_head: int
    reason: str | None = None
    superseding_claim: str | None = None
    vocabulary_revision: int | None = None


class ReviewDetail(_Model):
    history: list[ReviewAction]
    item: ReviewItem
    next_before: int | None = None
    subject: Any


class ReviewItem(_Model):
    assignee: str | None = None
    author: str | None = None
    author_kind: IdentityKind
    author_unknown: bool
    collections: list[str]
    ended_by: str | None = None
    head: int
    id: str
    kind: str
    separation_checked: bool
    state: str
    version_id: str | None = None


class ReviewPage(_Model):
    items: list[ReviewItem]
    next_cursor: str | None = None


class RevokeTokenResponse(_Model):
    jti: str
    revocation_check_enabled: bool
    revoked: bool


class RunStatusResponse(_Model):
    run_id: str
    runbook_ref: str
    state: str
    steps: list[RunbookStepDto]
    version_id: str | None = None


class RunbookCollectionDto(_Model):
    access_level: int
    active_index: str | None = None
    collection_id: str | None = None
    compartments: list[str]
    name: str
    shape_ref: str
    source_count: int


class RunbookInfoResponse(_Model):
    collections: list[RunbookCollectionDto]
    created_at: str
    has_completion: bool
    models: Any | None = None
    name: str
    retrieval: Any
    runbook_ref: str
    status: str
    version: UInt32
    versions: list[str]


class RunbookReportResponse(_Model):
    runs: list[RunbookRunsRow]
    steps: list[RunbookStepsRow]
    window: str


class RunbookRunResponse(_Model):
    run_id: str
    state: str


class RunbookRunsRow(_Model):
    avg_wall_ms: float | None = None
    runs: int
    state: str


class RunbookStepDto(_Model):
    detail: Any | None = None
    name: str
    ordinal: UInt32
    state: str


class RunbookStepsRow(_Model):
    state: str
    steps: int


class RunbookSummaryDto(_Model):
    collections: list[RunbookCollectionDto]
    created_at: str
    min_access_level: int
    name: str
    runbook_ref: str
    status: str
    version: UInt32


class RunbooksResponse(_Model):
    runbooks: list[RunbookSummaryDto]


class Sampling(_Model):
    balance_document_types: bool | None = None
    characters_per_document: UInt64 | None = None
    document_count: UInt64 | None = None
    media_types: list[str] | None = None


class ScaleReport(_Model):
    admission: list[AdmissionPoolUsage]
    build_queue: BuildQueueReport
    builder_enabled: bool
    db_pool: DbPoolUsage | None = None
    instance_id: str
    memory: MemoryPlan
    next_cursor: str | None = None
    observed_replicas: UInt32 | None = None
    replica_count: UInt32
    replica_membership: ReplicaMembership
    search_servers: SearchServersReport | None = None
    sizing: Sizing | None = None
    version: str


class SealEvidenceRequest(_Model):
    bytes_base64: str | None = None
    manifest: Any


class SealEvidenceResponse(_Model):
    created: bool
    evidence_id: str
    grant: EvidenceGrantDto | None = None
    state: str


class SearchExecutionDto(_Model):
    engine: str
    legs: list[SearchLegDto]
    lexical_domain: str
    stages: list[SearchStageDto] | None = None
    version: UInt32


class SearchGroup(_Model):
    bytes: int
    free_disk_bytes: int | None = None
    largest_part_bytes: int | None = None
    listed: UInt32
    name: str
    ready: UInt32


class SearchGroupList(_Model):
    complete: bool
    digest: str
    name: str


class SearchHitDto(_Model):
    chunk_id: str
    lexical_rank: UInt32 | None = None
    lexical_score: float | None = None
    metadata: Any | None = None
    score: float
    source_content_hash: str
    source_id: str
    source_path: str
    text: str
    vector_distance: float | None = None
    vector_rank: UInt32 | None = None


class SearchLegDto(_Model):
    candidate_limit: UInt64 | None = None
    exhausted: bool | None = None
    fetched: UInt64 | None = None
    leg: str


class SearchRequest(_Model):
    disclose_execution: bool | None = None
    filter: Any | None = None
    index_version: str | None = None
    query: str | None = None
    shape_ref: str | None = None
    top_k: UInt32 | None = None


class SearchResponse(_Model):
    envelope: ProvenanceEnvelopeDto
    hits: list[SearchHitDto]


class SearchServersReport(_Model):
    groups: list[SearchGroup]
    listed: UInt32 | None = None
    lists: list[SearchGroupList]
    live: list[LiveSearchServer]
    status: str
    waiting: list[WaitingVersion]
    warnings: list[str]


class SearchStageDto(_Model):
    applied: bool
    collection: str | None = None
    fallback: str | None = None
    identity: str | None = None
    policy: str
    policy_revision: UInt64
    reason: str | None = None
    scored: UInt64 | None = None
    stage: str
    state: str


class SectionDto(_Model):
    body: str
    title: str


class ServedModel(_Model):
    dimensions: UInt64 | None = None
    id: str
    retrieval_model: bool | None = None
    stage: str | None = None


class SessionHoldList(_Model):
    holds: list[SessionHoldRecord]
    next: str | None = None


class SessionHoldRecord(_Model):
    end_reason: str | None = None
    ended_at: str | None = None
    ended_by: str | None = None
    reason: str
    session_id: str
    set_at: str
    set_by: str


class SessionHoldRequest(_Model):
    action: str
    reason: str
    session_id: str


class SessionResponse(_Model):
    access_level: int
    compartments: list[str]
    created_at: str
    runbook_ref: str
    session_id: str
    state: str
    turns: list[SessionTurnDto]
    uid: str


class SessionTurnDto(_Model):
    collections_searched: list[str]
    completion: Any | None = None
    created_at: str
    envelope: Any
    hits: Any
    ordinal: UInt32
    query: str
    skipped: list[SkippedCollectionDto] | None = None


class SessionsBucket(_Model):
    active_uids: int
    bucket: str
    sessions_opened: int
    turns: int


class SessionsReportResponse(_Model):
    bucket_seconds: int
    buckets: list[SessionsBucket]
    window: str


class Sizing(_Model):
    database: ConnectionPlan | None = None
    processors: UInt32
    requests_per_plane: UInt64
    requests_source: str


class SkippedCollectionDto(_Model):
    collection: str
    reason: str


class SourceInfoDto(_Model):
    blob_uri: str | None = None
    bytes_len: UInt64
    content_hash: str
    created_at: str
    document_date: str | None = None
    extraction_method: str | None = None
    extraction_status: str | None = None
    filename: str
    media_type: str
    source_id: str
    storage_backend: str


class SourceReference(_Model):
    chunk_id: str
    collection_id: str
    collection_name: str
    id: str
    index_version: str
    metadata: Any | None = None
    page: UInt64 | None = None
    page_basis: str | None = None
    page_missing: str | None = None
    parent_collection_id: str | None = None
    publication_id: str | None = None
    region: PageRegion | None = None
    region_missing: str | None = None
    regions: list[PageRegion] | None = None
    source_content_hash: str
    source_id: str
    source_path: str


class SourceRetentionList(_Model):
    next: str | None = None
    records: list[SourceRetentionRecord]


class SourceRetentionRecord(_Model):
    cleanup_blocked: str | None = None
    cleanup_state: str
    denied: bool
    hold: bool
    path: str
    source_id: str
    updated_at: str


class SourceRetentionRequest(_Model):
    action: str
    path: str


class StandbyPlan(_Model):
    planned_connections: UInt64
    pool_connections: UInt32
    update_connections: UInt64


class StatementLimitsDto(_Model):
    supported: float
    weak: float


class StatementResultDto(_Model):
    end: UInt32
    limits: StatementLimitsDto | None = None
    model_revision: str | None = None
    passages: UInt32
    reason: str | None = None
    result: str
    start: UInt32


class StatementSupportDto(_Model):
    mode: str
    not_checked: UInt32
    not_statement: UInt32
    refused: bool
    results: list[StatementResultDto]
    supported: UInt32
    unsupported: UInt32
    weak: UInt32


class StatusCheck_Readiness(_Model):
    data: StatusCheck_ReadinessData | None = None
    detail: str | None = None
    reason: str | None = None
    state: StatusState


class StatusCheck_ReadinessData(_Model):
    stages: list[ReadyStage] | None = None
    version: str | None = None


class StatusCheck_ServedModels(_Model):
    data: StatusCheck_ServedModelsData | None = None
    detail: str | None = None
    reason: str | None = None
    state: StatusState


class StatusCheck_ServedModelsData(_Model):
    data: list[ServedModel]


class StoredFindingDto(_Model):
    finding: GateFindingDto
    seq: UInt64


class SuggestionDto(_Model):
    patch_hint: str | None = None
    rationale: str
    title: str


class TimeseriesBucket(_Model):
    bucket: str
    errors_4xx: int
    errors_5xx: int
    p50_latency_ms: float | None = None
    p95_latency_ms: float | None = None
    requests: int


class TimeseriesResponse(_Model):
    bucket_seconds: int
    buckets: list[TimeseriesBucket]
    plane: str | None = None
    window: str


class TokenInfoDto(_Model):
    access_level: int
    compartments: list[str]
    expires_at: str
    issued_at: str
    issued_by: str
    jti: str
    mcp_sets: list[str] | None = None
    revoked_at: str | None = None
    runbook_refs: list[str] | None = None
    scopes: list[str]
    uid: str


class TokensResponse(_Model):
    tokens: list[TokenInfoDto]
    truncated: bool | None = None


class TurnCompletionDto(_Model):
    certification: CertificationDto | None = None
    input_tokens: UInt64
    model: str
    model_context: ModelContextDto | None = None
    multi_collection: MultiCollectionDto | None = None
    output_tokens: UInt64
    provider: str
    statement_support: StatementSupportDto | None = None
    text: str
    verification: TurnVerificationDto | None = None
    was_override: bool


class TurnCoverageDto(_Model):
    complete: bool
    members: list[CollectionOutcomeDto]
    policy: CollectionAvailabilityDto
    withheld_claims: list[str]


class TurnHitDto(_Model):
    chunk_id: str
    collection: str
    score: float
    source_content_hash: str
    source_id: str
    source_path: str
    text: str


class TurnIndex(_Model):
    collection: str
    index_version: str


class TurnProgressEvent(_Model):
    attempt: UInt32 | None = None
    block: str | None = None
    checks: list[str] | None = None
    collection: str | None = None
    collections: list[str] | None = None
    completeness_available: bool | None = None
    context_chars: UInt32 | None = None
    disclosed_conflicts: UInt32 | None = None
    elapsed_ms: UInt64 | None = None
    hits: UInt32 | None = None
    input_tokens: UInt64 | None = None
    intent_explicit: bool | None = None
    intent_kind: str | None = None
    layer: str | None = None
    layers: list[str] | None = None
    layers_dropped: list[str] | None = None
    layers_used: UInt32 | None = None
    model: str | None = None
    outcome: str | None = None
    output_tokens: UInt64 | None = None
    probed: UInt32 | None = None
    profile: str | None = None
    provider: str | None = None
    reason: str | None = None
    refusal_code: str | None = None
    requirement: str | None = None
    role: str | None = None
    selected: UInt32 | None = None
    skipped: bool | None = None
    source: str | None = None
    stage: str
    supports_completeness: bool | None = None
    terms: list[str] | None = None
    tier: str | None = None
    truncated: bool | None = None
    violations: UInt32 | None = None
    was_override: bool | None = None


class TurnRequest(_Model):
    collection_availability: CollectionAvailabilityDto | None = None
    complete: bool | None = None
    decline_certified: bool | None = None
    filter: Any | None = None
    model_override: ModelOverrideDto | None = None
    query: str
    research_profile: str | None = None
    top_k: UInt32 | None = None


class TurnResponse(_Model):
    collections_searched: list[str]
    completion: TurnCompletionDto | None = None
    envelopes: list[CollectionEnvelopeDto]
    hierarchy: EvidenceHierarchyDecisionDto | None = None
    hits: list[TurnHitDto]
    ordinal: UInt32
    session_id: str
    shortened_stages: list[str] | None = None
    skipped: list[str] | None = None


class TurnVerificationDto(_Model):
    checks: list[str]
    first_pass_violations: list[str]
    retries: UInt32
    violations: list[str]


class UpdateAnswersRequest(_Model):
    answers: Any
    materialize: bool | None = None


class Usage(_Model):
    quota: str
    revision: int
    used: int
    value: int | None = None


class UsageResponse(_Model):
    from_: str | None = Field(None, alias="from")
    group_by: str
    next_cursor: str | None = None
    rows: list[UsageRow]
    to: str | None = None
    turns_complete_from: str | None = None


class UsageRow(_Model):
    avg_latency_ms: float | None = None
    certified_answers: int | None = None
    completion_input_tokens: int
    completion_input_tokens_exact: str | None = None
    completion_output_tokens: int
    completion_output_tokens_exact: str | None = None
    interactions: int
    key: str
    turns: int


class ValidateRunbookResponse(_Model):
    findings: list[ValidationFindingDto]
    suggest_note: str | None = None
    suggestions: list[SuggestionDto] | None = None
    valid: bool


class ValidationFindingDto(_Model):
    code: str
    message: str
    path: str
    severity: str


class VersionInfo(_Model):
    name: str
    planes: Any
    version: str


class Vocabulary(_Model):
    auto_generate: bool | None = None
    corpus_fingerprint: str | None = None
    enabled: bool | None = None
    groups: list[list[str]] | None = None
    origin: str | None = None
    revision: int | None = None
    sampled_sources: list[str] | None = None
    sampling: Sampling | None = None
    status: str | None = None


class VocabularyPatch(_Model):
    auto_generate: bool | None = None
    enabled: bool | None = None
    group_offset: UInt64 | None = None
    group_remove_count: UInt64 | None = None
    groups: list[list[str]] | None = None
    revision: int


class VocabularyProposal(_Model):
    collection_id: str
    groups: list[list[str]]
    link: RecordLink | None = None
    reason: str
    revision: int


class VocabularyRefresh(_Model):
    revision: int
    source_ids: list[str] | None = None


class VocabularyRevision(_Model):
    revision: int


class VocabularySearchRequest(_Model):
    collection: str
    disclose_execution: bool | None = None
    filter: Any | None = None
    index_version: str | None = None
    query: str
    top_k: UInt32 | None = None
    vocabulary_collection: str | None = None


class VocabularySearchResponse(_Model):
    documents_without_metadata_left_out: bool | None = None
    envelope: ProvenanceEnvelopeDto
    execution: SearchExecutionDto | None = None
    expanded_query: str
    filter: Any | None = None
    hits: list[SearchHitDto]
    shortened_stages: list[str] | None = None
    vocabulary_revision: int
    vocabulary_truncated: bool | None = None


class VocabularySettings(_Model):
    auto_generate: bool | None = None
    max_groups: UInt64 | None = None
    provider: str | None = None
    revision: int | None = None
    sampling: Sampling | None = None
    tier: str | None = None


class VocabularyUpdate(_Model):
    auto_generate: bool | None = None
    enabled: bool
    groups: list[list[str]]
    revision: int
    sampling: Sampling | None = None


class WaitingVersion(_Model):
    activates: bool
    ended_because: str | None = None
    index_version_id: str
    scope_id: str
    scope_kind: str
    seconds: float


class WithdrawAnswer(_Model):
    reason: str


class WorkloadBinding(_Model):
    authorized_party: str | None = None
    expires_at: int
    issuer: str
    stable_id: str
    subject: str


for _model in _Model.__subclasses__():
    _model.model_rebuild()
