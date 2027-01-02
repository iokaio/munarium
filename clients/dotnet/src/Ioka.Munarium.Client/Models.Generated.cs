// SPDX-License-Identifier: Apache-2.0
// Generated from OpenAPI by scripts/generate_client_models.py.
#nullable enable
using System.Text.Json;
using System.Text.Json.Serialization;

namespace Ioka.Munarium.Client.Generated;

public sealed record AccessModelRoute
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("enabled")] public required bool Enabled { get; init; }
    [JsonPropertyName("max_context_characters")] public required ulong MaxContextCharacters { get; init; }
    [JsonPropertyName("max_output_tokens")] public required uint MaxOutputTokens { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("tier")] public required string Tier { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Action
{
    [JsonPropertyName("action")] public required string ActionValue { get; init; }
    [JsonPropertyName("after")] public string? After { get; init; }
    [JsonPropertyName("jti")] public string? Jti { get; init; }
    [JsonPropertyName("operation_id")] public string? OperationId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AdmissionPoolUsage
{
    [JsonPropertyName("capacity")] public required ulong Capacity { get; init; }
    [JsonPropertyName("in_use")] public required ulong InUse { get; init; }
    [JsonPropertyName("plane")] public required string Plane { get; init; }
    [JsonPropertyName("pool")] public required string Pool { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnchorDto
{
    [JsonPropertyName("detail_key")] public required string DetailKey { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("locked_at_scope")] public string? LockedAtScope { get; init; }
    [JsonPropertyName("locked_value")] public required string LockedValue { get; init; }
    [JsonPropertyName("seq")] public required ulong Seq { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("version_id")] public required string VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnchorsResponse
{
    [JsonPropertyName("anchors")] public required List<AnchorDto> Anchors { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnswerCitation
{
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("quote")] public required string Quote { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnswerContent
{
    [JsonPropertyName("answer")] public required string Answer { get; init; }
    [JsonPropertyName("citations")] public required List<AnswerCitation> Citations { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnswerFeedback
{
    [JsonPropertyName("category")] public required string Category { get; init; }
    [JsonPropertyName("link")] public RecordLink? Link { get; init; }
    [JsonPropertyName("note")] public string? Note { get; init; }
    [JsonPropertyName("ordinal")] public required int Ordinal { get; init; }
    [JsonPropertyName("session_id")] public required string SessionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnswerPage
{
    [JsonPropertyName("items")] public required List<AnswerReview> Items { get; init; }
    [JsonPropertyName("next_after")] public long? NextAfter { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnswerRequest
{
    [JsonPropertyName("expected_model")] public string? ExpectedModel { get; init; }
    [JsonPropertyName("expected_provider")] public string? ExpectedProvider { get; init; }
    [JsonPropertyName("multi_collection")] public bool? MultiCollection { get; init; }
    [JsonPropertyName("question")] public required string Question { get; init; }
    [JsonPropertyName("sources")] public required List<AnswerSource> Sources { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnswerResponse
{
    [JsonPropertyName("api_version")] public required string ApiVersion { get; init; }
    [JsonPropertyName("content")] public required AnswerContent Content { get; init; }
    [JsonPropertyName("input_tokens")] public required ulong InputTokens { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("model_context")] public ModelContextDto? ModelContext { get; init; }
    [JsonPropertyName("multi_collection")] public MultiCollectionDto? MultiCollection { get; init; }
    [JsonPropertyName("output_tokens")] public required ulong OutputTokens { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("references")] public required List<SourceReference> References { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnswerReview
{
    [JsonPropertyName("answer")] public JsonElement? Answer { get; init; }
    [JsonPropertyName("author")] public required string Author { get; init; }
    [JsonPropertyName("collections")] public required List<string> Collections { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("ended_at")] public string? EndedAt { get; init; }
    [JsonPropertyName("history")] public required List<JsonElement> History { get; init; }
    [JsonPropertyName("id")] public required long Id { get; init; }
    [JsonPropertyName("question")] public string? Question { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("reviewed_at")] public string? ReviewedAt { get; init; }
    [JsonPropertyName("reviewer")] public string? Reviewer { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("withdrawal")] public string? Withdrawal { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AnswerSource
{
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("index_version")] public required string IndexVersion { get; init; }
    [JsonPropertyName("source_content_hash")] public required string SourceContentHash { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonPropertyName("source_path")] public required string SourcePath { get; init; }
    [JsonPropertyName("text")] public required string Text { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AppendEventsRequest
{
    [JsonPropertyName("candidate_text")] public string? CandidateText { get; init; }
    [JsonPropertyName("claims")] public required List<ProposeClaimRequest> Claims { get; init; }
    [JsonPropertyName("expected_head")] public ulong? ExpectedHead { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AppendEventsResponse
{
    [JsonPropertyName("claims")] public required List<ClaimDto> Claims { get; init; }
    [JsonPropertyName("findings")] public required List<GateFindingDto> Findings { get; init; }
    [JsonPropertyName("head_seq")] public required ulong HeadSeq { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ApplicationCommand
{
    [JsonPropertyName("action")] public required string Action { get; init; }
    [JsonPropertyName("application_id")] public string? ApplicationId { get; init; }
    [JsonPropertyName("expires_at")] public long? ExpiresAt { get; init; }
    [JsonPropertyName("jti")] public string? Jti { get; init; }
    [JsonPropertyName("key_id")] public string? KeyId { get; init; }
    [JsonPropertyName("operation_id")] public string? OperationId { get; init; }
    [JsonPropertyName("registration")] public Registration? Registration { get; init; }
    [JsonPropertyName("revision")] public long? Revision { get; init; }
    [JsonPropertyName("state")] public string? State { get; init; }
    [JsonPropertyName("workload")] public WorkloadBinding? Workload { get; init; }
    [JsonPropertyName("workload_id")] public string? WorkloadId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ApplicationExchange
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("application_id")] public required string ApplicationId { get; init; }
    [JsonPropertyName("compartments")] public required List<string> Compartments { get; init; }
    [JsonPropertyName("grant")] public GrantRequest? Grant { get; init; }
    [JsonPropertyName("operation_id")] public required string OperationId { get; init; }
    [JsonPropertyName("runbooks")] public required List<string> Runbooks { get; init; }
    [JsonPropertyName("scopes")] public required List<string> Scopes { get; init; }
    [JsonPropertyName("tenant")] public required string Tenant { get; init; }
    [JsonPropertyName("ttl_secs")] public required ulong TtlSecs { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AppliedDocDto
{
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("path")] public required string Path { get; init; }
    [JsonPropertyName("ref")] public required string Ref { get; init; }
    [JsonPropertyName("yaml_hash")] public required string YamlHash { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ApplyChronologyRulesResponse
{
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("rule_count")] public required ulong RuleCount { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ApplyDraftResponse
{
    [JsonPropertyName("applied")] public required List<AppliedDocDto> Applied { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ApplyProviderConfigResponse
{
    [JsonPropertyName("config_name")] public required string ConfigName { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ApplyRunbookResponse
{
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ApplyShapeResponse
{
    [JsonPropertyName("event_id")] public string? EventId { get; init; }
    [JsonPropertyName("shape_ref")] public required string ShapeRef { get; init; }
    [JsonPropertyName("yaml_hash")] public required string YamlHash { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AssistDraftRequest
{
    [JsonPropertyName("description")] public string? Description { get; init; }
    [JsonPropertyName("instructions")] public string? Instructions { get; init; }
    [JsonPropertyName("model")] public string? Model { get; init; }
    [JsonPropertyName("provider")] public string? Provider { get; init; }
    [JsonPropertyName("tier")] public string? Tier { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AssistDraftResponse
{
    [JsonPropertyName("assist_note")] public string? AssistNote { get; init; }
    [JsonPropertyName("documents")] public required List<DraftDocumentDto> Documents { get; init; }
    [JsonPropertyName("suggestions")] public List<SuggestionDto>? Suggestions { get; init; }
    [JsonPropertyName("validation")] public required DraftValidationResponse Validation { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AttributedStatementDto
{
    [JsonPropertyName("citations")] public required List<CollectionCitationDto> Citations { get; init; }
    [JsonPropertyName("end")] public required uint End { get; init; }
    [JsonPropertyName("start")] public required uint Start { get; init; }
    [JsonPropertyName("uncited")] public required bool Uncited { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AuditEntryDto
{
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("latency_ms")] public int? LatencyMs { get; init; }
    [JsonPropertyName("method")] public required string Method { get; init; }
    [JsonPropertyName("plane")] public required string Plane { get; init; }
    [JsonPropertyName("request")] public JsonElement? Request { get; init; }
    [JsonPropertyName("request_id")] public string? RequestId { get; init; }
    [JsonPropertyName("response")] public JsonElement? Response { get; init; }
    [JsonPropertyName("runbook_ref")] public string? RunbookRef { get; init; }
    [JsonPropertyName("session_id")] public string? SessionId { get; init; }
    [JsonPropertyName("status")] public int? Status { get; init; }
    [JsonPropertyName("token_jti")] public string? TokenJti { get; init; }
    [JsonPropertyName("uid")] public required string Uid { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record AuditResponse
{
    [JsonPropertyName("entries")] public required List<AuditEntryDto> Entries { get; init; }
    [JsonPropertyName("next_before")] public string? NextBefore { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BudgetAdjustment
{
    [JsonPropertyName("correction")] public required BudgetCorrection Correction { get; init; }
    [JsonPropertyName("previous")] public required BudgetEvidence Previous { get; init; }
    [JsonPropertyName("result")] public required BudgetEvidence Result { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BudgetCorrection
{
    [JsonPropertyName("accounted_units")] public required string AccountedUnits { get; init; }
    [JsonPropertyName("evidence_ref")] public required string EvidenceRef { get; init; }
    [JsonPropertyName("expected_revision")] public required string ExpectedRevision { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("usage")] public required BudgetUsage Usage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BudgetEvidence
{
    [JsonPropertyName("accounted_units")] public required string AccountedUnits { get; init; }
    [JsonPropertyName("config")] public required string Config { get; init; }
    [JsonPropertyName("day")] public required string Day { get; init; }
    [JsonPropertyName("estimator_revision")] public string? EstimatorRevision { get; init; }
    [JsonPropertyName("original_units")] public string? OriginalUnits { get; init; }
    [JsonPropertyName("reservation_id")] public required string ReservationId { get; init; }
    [JsonPropertyName("revision")] public required string Revision { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("tier")] public required string Tier { get; init; }
    [JsonPropertyName("usage")] public BudgetUsage? Usage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BudgetReportResponse
{
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("rows")] public required List<BudgetRow> Rows { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BudgetRow
{
    [JsonPropertyName("config")] public required string Config { get; init; }
    [JsonPropertyName("day")] public required string Day { get; init; }
    [JsonPropertyName("held_tokens")] public required long HeldTokens { get; init; }
    [JsonPropertyName("held_tokens_exact")] public string? HeldTokensExact { get; init; }
    [JsonPropertyName("limit")] public long? Limit { get; init; }
    [JsonPropertyName("remaining")] public long? Remaining { get; init; }
    [JsonPropertyName("reservations")] public required long Reservations { get; init; }
    [JsonPropertyName("settled_tokens")] public required long SettledTokens { get; init; }
    [JsonPropertyName("settled_tokens_exact")] public string? SettledTokensExact { get; init; }
    [JsonPropertyName("tier")] public required string Tier { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BudgetUsage
{
    [JsonPropertyName("input_tokens")] public string? InputTokens { get; init; }
    [JsonPropertyName("output_tokens")] public string? OutputTokens { get; init; }
    [JsonPropertyName("source")] public required string Source { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BudgetUsageReport
{
    [JsonPropertyName("complete_observations")] public required ulong CompleteObservations { get; init; }
    [JsonPropertyName("day")] public required string Day { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("partial_observations")] public required ulong PartialObservations { get; init; }
    [JsonPropertyName("reservations")] public required List<BudgetEvidence> Reservations { get; init; }
    [JsonPropertyName("scope")] public required string Scope { get; init; }
    [JsonPropertyName("totals_scope")] public string? TotalsScope { get; init; }
    [JsonPropertyName("unknown_observations")] public required ulong UnknownObservations { get; init; }
    [JsonPropertyName("unrecorded_invocations")] public ulong? UnrecordedInvocations { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BuildQueueBacklog
{
    [JsonPropertyName("oldest_pending_age_seconds")] public double? OldestPendingAgeSeconds { get; init; }
    [JsonPropertyName("pending")] public required long Pending { get; init; }
    [JsonPropertyName("running")] public required long Running { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BuildQueueReport
{
    [JsonPropertyName("backlog")] public BuildQueueBacklog? Backlog { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkChunkRequest
{
    [JsonPropertyName("files")] public required List<IngestFileRequest> Files { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkChunkResponse
{
    [JsonPropertyName("bulk_id")] public required string BulkId { get; init; }
    [JsonPropertyName("failed")] public required ulong Failed { get; init; }
    [JsonPropertyName("pending")] public required ulong Pending { get; init; }
    [JsonPropertyName("results")] public required List<IngestResultDto> Results { get; init; }
    [JsonPropertyName("skipped_existing")] public required ulong SkippedExisting { get; init; }
    [JsonPropertyName("stored")] public required ulong Stored { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkCompleteResponse
{
    [JsonPropertyName("bulk_id")] public required string BulkId { get; init; }
    [JsonPropertyName("mismatched")] public required List<string> Mismatched { get; init; }
    [JsonPropertyName("mismatched_count")] public required ulong MismatchedCount { get; init; }
    [JsonPropertyName("missing")] public required List<string> Missing { get; init; }
    [JsonPropertyName("missing_count")] public required ulong MissingCount { get; init; }
    [JsonPropertyName("skipped_existing")] public required ulong SkippedExisting { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("stored")] public required ulong Stored { get; init; }
    [JsonPropertyName("total")] public required ulong Total { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkFileErrorDto
{
    [JsonPropertyName("error")] public required string Error { get; init; }
    [JsonPropertyName("filename")] public required string Filename { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkManifestEntry
{
    [JsonPropertyName("bytes_len")] public required ulong BytesLen { get; init; }
    [JsonPropertyName("document_date")] public string? DocumentDate { get; init; }
    [JsonPropertyName("filename")] public required string Filename { get; init; }
    [JsonPropertyName("media_type")] public required string MediaType { get; init; }
    [JsonPropertyName("sha256")] public required string Sha256 { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkManifestProgress
{
    [JsonPropertyName("bulk_id")] public required string BulkId { get; init; }
    [JsonPropertyName("received")] public required ulong Received { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("total")] public required ulong Total { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkManifestRequest
{
    [JsonPropertyName("label")] public string? Label { get; init; }
    [JsonPropertyName("total")] public required ulong Total { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkNeededPage
{
    [JsonPropertyName("needed")] public required List<string> Needed { get; init; }
    [JsonPropertyName("next_after")] public string? NextAfter { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkOpenRequest
{
    [JsonPropertyName("files")] public required List<BulkManifestEntry> Files { get; init; }
    [JsonPropertyName("label")] public string? Label { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkOpenResponse
{
    [JsonPropertyName("already_present")] public required ulong AlreadyPresent { get; init; }
    [JsonPropertyName("bulk_id")] public required string BulkId { get; init; }
    [JsonPropertyName("needed")] public required List<string> Needed { get; init; }
    [JsonPropertyName("total")] public required ulong Total { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkPartRequest
{
    [JsonPropertyName("files")] public required List<BulkManifestEntry> Files { get; init; }
    [JsonPropertyName("part")] public required uint Part { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BulkStatusResponse
{
    [JsonPropertyName("bulk_id")] public required string BulkId { get; init; }
    [JsonPropertyName("completed_at")] public string? CompletedAt { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("expires_at")] public required string ExpiresAt { get; init; }
    [JsonPropertyName("failed")] public required ulong Failed { get; init; }
    [JsonPropertyName("failures")] public required List<BulkFileErrorDto> Failures { get; init; }
    [JsonPropertyName("label")] public string? Label { get; init; }
    [JsonPropertyName("needed")] public List<string>? Needed { get; init; }
    [JsonPropertyName("next_part")] public uint? NextPart { get; init; }
    [JsonPropertyName("next_parts_after")] public uint? NextPartsAfter { get; init; }
    [JsonPropertyName("part_sizes")] public List<uint>? PartSizes { get; init; }
    [JsonPropertyName("pending")] public required ulong Pending { get; init; }
    [JsonPropertyName("received")] public ulong? Received { get; init; }
    [JsonPropertyName("skipped_existing")] public required ulong SkippedExisting { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("stored")] public required ulong Stored { get; init; }
    [JsonPropertyName("total")] public required ulong Total { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BundleToolDto
{
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("version")] public required string Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record BundleValidationDto
{
    [JsonPropertyName("errors")] public required ulong Errors { get; init; }
    [JsonPropertyName("infos")] public required ulong Infos { get; init; }
    [JsonPropertyName("valid")] public required bool Valid { get; init; }
    [JsonPropertyName("warns")] public required ulong Warns { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CacheUse
{
    [JsonPropertyName("cache")] public required string Cache { get; init; }
    [JsonPropertyName("limit_bytes")] public required ulong LimitBytes { get; init; }
    [JsonPropertyName("used_bytes")] public required ulong UsedBytes { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CapabilityObservation
{
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("observed_at")] public required string ObservedAt { get; init; }
    [JsonPropertyName("reason")] public required string Reason { get; init; }
    [JsonPropertyName("stale")] public required bool Stale { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("version")] public required uint Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CapabilityReport
{
    [JsonPropertyName("capabilities")] public required List<CapabilityObservation> Capabilities { get; init; }
    [JsonPropertyName("catalogue_version")] public required uint CatalogueVersion { get; init; }
    [JsonPropertyName("component_versions")] public required ComponentVersions ComponentVersions { get; init; }
    [JsonPropertyName("configuration_revision")] public required string ConfigurationRevision { get; init; }
    [JsonPropertyName("continuity")] public required string Continuity { get; init; }
    [JsonPropertyName("coverage")] public required string Coverage { get; init; }
    [JsonPropertyName("installation_id")] public required string InstallationId { get; init; }
    [JsonPropertyName("observed_at")] public required string ObservedAt { get; init; }
    [JsonPropertyName("postgres_features")] public required List<PostgresFeature> PostgresFeatures { get; init; }
    [JsonPropertyName("recovery_epoch")] public long? RecoveryEpoch { get; init; }
    [JsonPropertyName("report_version")] public required uint ReportVersion { get; init; }
    [JsonPropertyName("tenant_id")] public required string TenantId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CertificationDto
{
    [JsonPropertyName("id")] public required long Id { get; init; }
    [JsonPropertyName("reviewed_at")] public required string ReviewedAt { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CertifiedSetting
{
    [JsonPropertyName("enabled")] public required bool Enabled { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CertifyAnswer
{
    [JsonPropertyName("id")] public required long Id { get; init; }
    [JsonPropertyName("reason")] public required string Reason { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CitationIdentity
{
    [JsonPropertyName("chunk_id")] public required string ChunkId { get; init; }
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("source_content_hash")] public required string SourceContentHash { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonPropertyName("source_path")] public required string SourcePath { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ClaimDto
{
    [JsonPropertyName("claim_type")] public required string ClaimType { get; init; }
    [JsonPropertyName("confidence")] public double? Confidence { get; init; }
    [JsonPropertyName("entity_id")] public string? EntityId { get; init; }
    [JsonPropertyName("evidence")] public JsonElement? Evidence { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("normalized_text")] public required string NormalizedText { get; init; }
    [JsonPropertyName("origin")] public ClaimOriginDto? Origin { get; init; }
    [JsonPropertyName("provenance")] public required string Provenance { get; init; }
    [JsonPropertyName("scope_path")] public string? ScopePath { get; init; }
    [JsonPropertyName("seq")] public required ulong Seq { get; init; }
    [JsonPropertyName("shape_ref")] public string? ShapeRef { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("subject")] public required string Subject { get; init; }
    [JsonPropertyName("supersedes_id")] public string? SupersedesId { get; init; }
    [JsonPropertyName("value")] public required string Value { get; init; }
    [JsonPropertyName("version_id")] public required string VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ClaimOriginDto
{
    [JsonPropertyName("event_position")] public string? EventPosition { get; init; }
    [JsonPropertyName("evidence_id")] public string? EvidenceId { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("mapping_version")] public required string MappingVersion { get; init; }
    [JsonPropertyName("observed_at")] public string? ObservedAt { get; init; }
    [JsonPropertyName("row_key")] public required string RowKey { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionCitationDto
{
    [JsonPropertyName("chunk_id")] public required string ChunkId { get; init; }
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("index_version")] public required string IndexVersion { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionConflictDto
{
    [JsonPropertyName("left")] public required ConflictSideDto Left { get; init; }
    [JsonPropertyName("right")] public required ConflictSideDto Right { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionDto
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("active_index")] public string? ActiveIndex { get; init; }
    [JsonPropertyName("compartments")] public required List<string> Compartments { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("description")] public string? Description { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("shape_ref")] public required string ShapeRef { get; init; }
    [JsonPropertyName("source_count")] public required long SourceCount { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionEnvelopeDto
{
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("documents_without_metadata_left_out")] public bool? DocumentsWithoutMetadataLeftOut { get; init; }
    [JsonPropertyName("envelope")] public required ProvenanceEnvelopeDto Envelope { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionGovernance
{
    [JsonPropertyName("publications")] public List<Publication>? Publications { get; init; }
    [JsonPropertyName("query")] public QueryPolicy? Query { get; init; }
    [JsonPropertyName("relations")] public List<DocumentRelation>? Relations { get; init; }
    [JsonPropertyName("revision")] public long? Revision { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionIndexActivateRequest
{
    [JsonPropertyName("expected_active")] public string? ExpectedActive { get; init; }
    [JsonPropertyName("index_version_id")] public required string IndexVersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionIndexActivateResponse
{
    [JsonPropertyName("activated")] public required bool Activated { get; init; }
    [JsonPropertyName("active")] public string? Active { get; init; }
    [JsonPropertyName("waits")] public bool? Waits { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionInferenceDto
{
    [JsonPropertyName("active_index_id")] public string? ActiveIndexId { get; init; }
    [JsonPropertyName("collection_id")] public required string CollectionId { get; init; }
    [JsonPropertyName("embedding")] public InferenceEmbeddingSettings? Embedding { get; init; }
    [JsonPropertyName("placement")] public InferencePlacementRequirement? Placement { get; init; }
    [JsonPropertyName("prior_index_id")] public string? PriorIndexId { get; init; }
    [JsonPropertyName("provider_config")] public string? ProviderConfig { get; init; }
    [JsonPropertyName("rerank")] public InferenceRerankSettings? Rerank { get; init; }
    [JsonPropertyName("revision")] public required ulong Revision { get; init; }
    [JsonPropertyName("semantic_chunks")] public ulong? SemanticChunks { get; init; }
    [JsonPropertyName("semantic_index_id")] public string? SemanticIndexId { get; init; }
    [JsonPropertyName("semantic_vectors")] public ulong? SemanticVectors { get; init; }
    [JsonPropertyName("shadow")] public InferenceShadowSettings? Shadow { get; init; }
    [JsonPropertyName("stages")] public required List<InferenceStageStatusDto> Stages { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("timeout_ms")] public ulong? TimeoutMs { get; init; }
    [JsonPropertyName("usage")] public required List<InferenceUsageDto> Usage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionOutcomeDto
{
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("hits")] public uint? Hits { get; init; }
    [JsonPropertyName("layer")] public string? Layer { get; init; }
    [JsonPropertyName("outcome")] public required string Outcome { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("stage")] public required string Stage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionQuery
{
    [JsonPropertyName("collections")] public required List<string> Collections { get; init; }
    [JsonPropertyName("decline_certified")] public bool? DeclineCertified { get; init; }
    [JsonPropertyName("effective_on")] public string? EffectiveOn { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonPropertyName("multi_collection")] public bool? MultiCollection { get; init; }
    [JsonPropertyName("question")] public required string Question { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionQueryResponse
{
    [JsonPropertyName("api_version")] public required string ApiVersion { get; init; }
    [JsonPropertyName("certification")] public CertificationDto? Certification { get; init; }
    [JsonPropertyName("content")] public required AnswerContent Content { get; init; }
    [JsonPropertyName("documents_without_metadata_left_out")] public bool? DocumentsWithoutMetadataLeftOut { get; init; }
    [JsonPropertyName("effective_on")] public required string EffectiveOn { get; init; }
    [JsonPropertyName("execution")] public ReadExecutionDto? Execution { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonPropertyName("governance_revisions")] public required Dictionary<string, long> GovernanceRevisions { get; init; }
    [JsonPropertyName("input_tokens")] public required ulong InputTokens { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("model_context")] public ModelContextDto? ModelContext { get; init; }
    [JsonPropertyName("multi_collection")] public MultiCollectionDto? MultiCollection { get; init; }
    [JsonPropertyName("output_tokens")] public required ulong OutputTokens { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("references")] public required List<SourceReference> References { get; init; }
    [JsonPropertyName("shortened_stages")] public List<string>? ShortenedStages { get; init; }
    [JsonPropertyName("vocabulary_revisions")] public required Dictionary<string, long> VocabularyRevisions { get; init; }
    [JsonPropertyName("vocabulary_truncated")] public bool? VocabularyTruncated { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CollectionsResponse
{
    [JsonPropertyName("collections")] public required List<CollectionDto> Collections { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CommandRecoveryPolicy
{
    [JsonPropertyName("mode")] public required string Mode { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CommandRecoveryReceipt
{
    [JsonPropertyName("completed_at")] public string? CompletedAt { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("operation")] public required string Operation { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CommitEvidenceResponse
{
    [JsonPropertyName("committed")] public required bool Committed { get; init; }
    [JsonPropertyName("evidence_id")] public required string EvidenceId { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CompleteRequest
{
    [JsonPropertyName("max_tokens")] public uint? MaxTokens { get; init; }
    [JsonPropertyName("model")] public string? Model { get; init; }
    [JsonPropertyName("prompt")] public string? Prompt { get; init; }
    [JsonPropertyName("provider")] public string? Provider { get; init; }
    [JsonPropertyName("system")] public string? System { get; init; }
    [JsonPropertyName("temperature")] public double? Temperature { get; init; }
    [JsonPropertyName("tier")] public string? Tier { get; init; }
    [JsonPropertyName("version_id")] public string? VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CompleteResponse
{
    [JsonPropertyName("input_tokens")] public required ulong InputTokens { get; init; }
    [JsonPropertyName("invocation_event_id")] public string? InvocationEventId { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("output_tokens")] public required ulong OutputTokens { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("stop_reason")] public required string StopReason { get; init; }
    [JsonPropertyName("text")] public required string Text { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ComponentVersions
{
    [JsonPropertyName("matrix_contract")] public required string MatrixContract { get; init; }
    [JsonPropertyName("server")] public required string Server { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ComposedContextDto
{
    [JsonPropertyName("as_of_seq")] public required ulong AsOfSeq { get; init; }
    [JsonPropertyName("content_hash")] public required string ContentHash { get; init; }
    [JsonPropertyName("estimated_tokens")] public required ulong EstimatedTokens { get; init; }
    [JsonPropertyName("sections")] public required List<SectionDto> Sections { get; init; }
    [JsonPropertyName("text")] public required string Text { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ConflictSideDto
{
    [JsonPropertyName("chunk_id")] public required string ChunkId { get; init; }
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("index_version")] public required string IndexVersion { get; init; }
    [JsonPropertyName("quote")] public required string Quote { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ConnectionPlan
{
    [JsonPropertyName("fits")] public bool? Fits { get; init; }
    [JsonPropertyName("other_connections")] public required List<ConnectionUse> OtherConnections { get; init; }
    [JsonPropertyName("permitted_connections")] public uint? PermittedConnections { get; init; }
    [JsonPropertyName("planned_connections")] public required uint PlannedConnections { get; init; }
    [JsonPropertyName("planned_servers")] public required uint PlannedServers { get; init; }
    [JsonPropertyName("pool_connections")] public required uint PoolConnections { get; init; }
    [JsonPropertyName("pool_source")] public required string PoolSource { get; init; }
    [JsonPropertyName("standby")] public StandbyPlan? Standby { get; init; }
    [JsonPropertyName("through_pooler")] public required bool ThroughPooler { get; init; }
    [JsonPropertyName("update_connections")] public required uint UpdateConnections { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ConnectionUse
{
    [JsonPropertyName("connections")] public required uint Connections { get; init; }
    [JsonPropertyName("part")] public required string Part { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ConsoleAction
{
    [JsonPropertyName("action")] public required string Action { get; init; }
    [JsonPropertyName("at")] public required string At { get; init; }
    [JsonPropertyName("auth_kind")] public required string AuthKind { get; init; }
    [JsonPropertyName("decision_id")] public string? DecisionId { get; init; }
    [JsonPropertyName("detail")] public string? Detail { get; init; }
    [JsonPropertyName("display_name")] public string? DisplayName { get; init; }
    [JsonPropertyName("duration_ms")] public long? DurationMs { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("instance_id")] public required string InstanceId { get; init; }
    [JsonPropertyName("issuer")] public string? Issuer { get; init; }
    [JsonPropertyName("outcome")] public required string Outcome { get; init; }
    [JsonPropertyName("product")] public required string Product { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("refusal_code")] public string? RefusalCode { get; init; }
    [JsonPropertyName("session_id")] public string? SessionId { get; init; }
    [JsonPropertyName("subject")] public string? Subject { get; init; }
    [JsonPropertyName("target")] public string? Target { get; init; }
    [JsonPropertyName("tenant_id")] public required string TenantId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CostResponse
{
    [JsonPropertyName("from")] public string? From { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("rows")] public required List<CostRow> Rows { get; init; }
    [JsonPropertyName("to")] public string? To { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CostRow
{
    [JsonPropertyName("input_tokens")] public required long InputTokens { get; init; }
    [JsonPropertyName("input_tokens_exact")] public string? InputTokensExact { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("output_tokens")] public required long OutputTokens { get; init; }
    [JsonPropertyName("output_tokens_exact")] public string? OutputTokensExact { get; init; }
    [JsonPropertyName("overridden_turns")] public required long OverriddenTurns { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("turns")] public required long Turns { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CounterDto
{
    [JsonPropertyName("budget")] public ulong? Budget { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("total")] public required ulong Total { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CountersResponse
{
    [JsonPropertyName("counters")] public required List<CounterDto> Counters { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CoveredTurnResponse
{
    [JsonPropertyName("collections_searched")] public required List<string> CollectionsSearched { get; init; }
    [JsonPropertyName("completion")] public TurnCompletionDto? Completion { get; init; }
    [JsonPropertyName("coverage")] public TurnCoverageDto? Coverage { get; init; }
    [JsonPropertyName("documents_without_metadata_left_out")] public bool? DocumentsWithoutMetadataLeftOut { get; init; }
    [JsonPropertyName("envelopes")] public required List<CollectionEnvelopeDto> Envelopes { get; init; }
    [JsonPropertyName("execution")] public ReadExecutionDto? Execution { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonPropertyName("hierarchy")] public EvidenceHierarchyDecisionDto? Hierarchy { get; init; }
    [JsonPropertyName("hits")] public required List<TurnHitDto> Hits { get; init; }
    [JsonPropertyName("ordinal")] public required uint Ordinal { get; init; }
    [JsonPropertyName("session_id")] public required string SessionId { get; init; }
    [JsonPropertyName("shortened_stages")] public List<string>? ShortenedStages { get; init; }
    [JsonPropertyName("skipped")] public List<string>? Skipped { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CreateCollectionRequest
{
    [JsonPropertyName("access_level")] public int? AccessLevel { get; init; }
    [JsonPropertyName("compartments")] public List<string>? Compartments { get; init; }
    [JsonPropertyName("description")] public string? Description { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("shape_ref")] public required string ShapeRef { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CreateDraftRequest
{
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("pattern_id")] public string? PatternId { get; init; }
    [JsonPropertyName("seed_from_exemplar")] public bool? SeedFromExemplar { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CreateSessionResponse
{
    [JsonPropertyName("permitted_collections")] public required List<string> PermittedCollections { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonPropertyName("session_id")] public required string SessionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CreateVersionRequest
{
    [JsonPropertyName("metadata")] public JsonElement? Metadata { get; init; }
    [JsonPropertyName("parent_version_id")] public string? ParentVersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CreateVersionResponse
{
    [JsonPropertyName("version_id")] public required string VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CurationPage
{
    [JsonPropertyName("next_after")] public long? NextAfter { get; init; }
    [JsonPropertyName("records")] public required List<CurationRecord> Records { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record CurationRecord
{
    [JsonPropertyName("author")] public required string Author { get; init; }
    [JsonPropertyName("author_kind")] public string? AuthorKind { get; init; }
    [JsonPropertyName("content")] public required RecordContent Content { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("id")] public required long Id { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DbPoolUsage
{
    [JsonPropertyName("idle")] public required uint Idle { get; init; }
    [JsonPropertyName("in_use")] public required uint InUse { get; init; }
    [JsonPropertyName("max_connections")] public required uint MaxConnections { get; init; }
    [JsonPropertyName("open")] public required uint Open { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DigestDto
{
    [JsonPropertyName("built_from_seq")] public required ulong BuiltFromSeq { get; init; }
    [JsonPropertyName("content")] public required string Content { get; init; }
    [JsonPropertyName("content_hash")] public required string ContentHash { get; init; }
    [JsonPropertyName("scope_path")] public required string ScopePath { get; init; }
    [JsonPropertyName("tier")] public required uint Tier { get; init; }
    [JsonPropertyName("version_id")] public required string VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DigestsResponse
{
    [JsonPropertyName("digests")] public required List<DigestDto> Digests { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DisclosedSearchResponse
{
    [JsonPropertyName("documents_without_metadata_left_out")] public bool? DocumentsWithoutMetadataLeftOut { get; init; }
    [JsonPropertyName("envelope")] public required ProvenanceEnvelopeDto Envelope { get; init; }
    [JsonPropertyName("execution")] public SearchExecutionDto? Execution { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonPropertyName("hits")] public required List<SearchHitDto> Hits { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DocumentFindingsDto
{
    [JsonPropertyName("findings")] public required List<ValidationFindingDto> Findings { get; init; }
    [JsonPropertyName("path")] public required string Path { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DocumentRelation
{
    [JsonPropertyName("effective_from")] public required string EffectiveFrom { get; init; }
    [JsonPropertyName("effective_until")] public string? EffectiveUntil { get; init; }
    [JsonPropertyName("from_document")] public required string FromDocument { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("to_document")] public required string ToDocument { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DraftDeleteResponse
{
    [JsonPropertyName("draft_id")] public required string DraftId { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DraftDocumentDto
{
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("path")] public required string Path { get; init; }
    [JsonPropertyName("sha256")] public required string Sha256 { get; init; }
    [JsonPropertyName("yaml")] public required string Yaml { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DraftResponse
{
    [JsonPropertyName("answers")] public required JsonElement Answers { get; init; }
    [JsonPropertyName("assist_note")] public string? AssistNote { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("created_by")] public required string CreatedBy { get; init; }
    [JsonPropertyName("documents")] public required List<DraftDocumentDto> Documents { get; init; }
    [JsonPropertyName("draft_id")] public required string DraftId { get; init; }
    [JsonPropertyName("interview")] public required List<InterviewSectionDto> Interview { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("pattern_id")] public string? PatternId { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("todos")] public List<string>? Todos { get; init; }
    [JsonPropertyName("updated_at")] public required string UpdatedAt { get; init; }
    [JsonPropertyName("validation")] public DraftValidationResponse? Validation { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DraftSummaryDto
{
    [JsonPropertyName("created_by")] public required string CreatedBy { get; init; }
    [JsonPropertyName("draft_id")] public required string DraftId { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("pattern_id")] public string? PatternId { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("updated_at")] public required string UpdatedAt { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DraftValidationResponse
{
    [JsonPropertyName("documents")] public required List<DocumentFindingsDto> Documents { get; init; }
    [JsonPropertyName("set_findings")] public required List<ValidationFindingDto> SetFindings { get; init; }
    [JsonPropertyName("todos")] public List<string>? Todos { get; init; }
    [JsonPropertyName("valid")] public required bool Valid { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record DraftsResponse
{
    [JsonPropertyName("drafts")] public required List<DraftSummaryDto> Drafts { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EmbedRequest
{
    [JsonPropertyName("inputs")] public List<string>? Inputs { get; init; }
    [JsonPropertyName("model")] public string? Model { get; init; }
    [JsonPropertyName("provider")] public string? Provider { get; init; }
    [JsonPropertyName("version_id")] public string? VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EmbedResponse
{
    [JsonPropertyName("cache_hit")] public required bool CacheHit { get; init; }
    [JsonPropertyName("dimensions")] public required ulong Dimensions { get; init; }
    [JsonPropertyName("invocation_event_id")] public string? InvocationEventId { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("vectors")] public required List<List<double>> Vectors { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EndpointReport
{
    [JsonPropertyName("attempt_reasons")] public required Dictionary<string, long> AttemptReasons { get; init; }
    [JsonPropertyName("attempts")] public required long Attempts { get; init; }
    [JsonPropertyName("fallback_reasons")] public required Dictionary<string, long> FallbackReasons { get; init; }
    [JsonPropertyName("fallbacks")] public required long Fallbacks { get; init; }
    [JsonPropertyName("latency_samples")] public required long LatencySamples { get; init; }
    [JsonPropertyName("outcomes")] public required Dictionary<string, long> Outcomes { get; init; }
    [JsonPropertyName("p50_latency_ms")] public double? P50LatencyMs { get; init; }
    [JsonPropertyName("p95_latency_ms")] public double? P95LatencyMs { get; init; }
    [JsonPropertyName("provider_config")] public required string ProviderConfig { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EndpointRow
{
    [JsonPropertyName("avg_latency_ms")] public double? AvgLatencyMs { get; init; }
    [JsonPropertyName("error_rate")] public required double ErrorRate { get; init; }
    [JsonPropertyName("method")] public required string Method { get; init; }
    [JsonPropertyName("p95_latency_ms")] public double? P95LatencyMs { get; init; }
    [JsonPropertyName("requests")] public required long Requests { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EndpointsResponse
{
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("rows")] public required List<EndpointRow> Rows { get; init; }
    [JsonPropertyName("window")] public required string Window { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Evaluation
{
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("created_by")] public required string CreatedBy { get; init; }
    [JsonPropertyName("delete_keys")] public required bool DeleteKeys { get; init; }
    [JsonPropertyName("done")] public required long Done { get; init; }
    [JsonPropertyName("failed")] public required long Failed { get; init; }
    [JsonPropertyName("finished_at")] public string? FinishedAt { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("keys_deleted_at")] public string? KeysDeletedAt { get; init; }
    [JsonPropertyName("parallel")] public required int Parallel { get; init; }
    [JsonPropertyName("passed")] public required long Passed { get; init; }
    [JsonPropertyName("plan")] public required JsonElement Plan { get; init; }
    [JsonPropertyName("questions")] public required long Questions { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonPropertyName("started_at")] public string? StartedAt { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("stop")] public required string Stop { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvaluationList
{
    [JsonPropertyName("evaluations")] public required List<Evaluation> Evaluations { get; init; }
    [JsonPropertyName("next_before")] public string? NextBefore { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvaluationResult
{
    [JsonPropertyName("evaluation")] public required Evaluation Evaluation { get; init; }
    [JsonPropertyName("next_after")] public int? NextAfter { get; init; }
    [JsonPropertyName("result")] public JsonElement? Result { get; init; }
    [JsonPropertyName("rows")] public required List<JsonElement> Rows { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvidenceAccessDto
{
    [JsonPropertyName("at")] public required string At { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("outcome")] public required string Outcome { get; init; }
    [JsonPropertyName("row_from")] public long? RowFrom { get; init; }
    [JsonPropertyName("row_limit")] public long? RowLimit { get; init; }
    [JsonPropertyName("uid")] public required string Uid { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvidenceAccessesResponse
{
    [JsonPropertyName("accesses")] public required List<EvidenceAccessDto> Accesses { get; init; }
    [JsonPropertyName("evidence_id")] public required string EvidenceId { get; init; }
    [JsonPropertyName("truncated")] public bool? Truncated { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvidenceGrantDto
{
    [JsonPropertyName("expires_at")] public required string ExpiresAt { get; init; }
    [JsonPropertyName("grant_id")] public required string GrantId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvidenceHierarchyDecisionDto
{
    [JsonPropertyName("completeness_available")] public required bool CompletenessAvailable { get; init; }
    [JsonPropertyName("conflicts_policy")] public required string ConflictsPolicy { get; init; }
    [JsonPropertyName("disclosed_conflicts")] public uint? DisclosedConflicts { get; init; }
    [JsonPropertyName("intent_explicit")] public required bool IntentExplicit { get; init; }
    [JsonPropertyName("intent_kind")] public string? IntentKind { get; init; }
    [JsonPropertyName("layers")] public required List<LayerOutcomeDto> Layers { get; init; }
    [JsonPropertyName("profile")] public required string Profile { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvidenceLayerStatsDto
{
    [JsonPropertyName("complete")] public required long Complete { get; init; }
    [JsonPropertyName("layer")] public required string Layer { get; init; }
    [JsonPropertyName("p50_ms")] public required long P50Ms { get; init; }
    [JsonPropertyName("p95_ms")] public required long P95Ms { get; init; }
    [JsonPropertyName("profile")] public required string Profile { get; init; }
    [JsonPropertyName("refusal_codes")] public required List<string> RefusalCodes { get; init; }
    [JsonPropertyName("refusals")] public required long Refusals { get; init; }
    [JsonPropertyName("turns")] public required long Turns { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvidenceReportResponse
{
    [JsonPropertyName("completeness_available")] public required long CompletenessAvailable { get; init; }
    [JsonPropertyName("hierarchy_turns")] public required long HierarchyTurns { get; init; }
    [JsonPropertyName("layers")] public required List<EvidenceLayerStatsDto> Layers { get; init; }
    [JsonPropertyName("legacy_turns")] public required long LegacyTurns { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("turns_complete_from")] public string? TurnsCompleteFrom { get; init; }
    [JsonPropertyName("window")] public required string Window { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record EvidenceRowsResponse
{
    [JsonPropertyName("evidence_id")] public required string EvidenceId { get; init; }
    [JsonPropertyName("from")] public required ulong From { get; init; }
    [JsonPropertyName("has_more")] public required bool HasMore { get; init; }
    [JsonPropertyName("rows")] public required List<JsonElement> Rows { get; init; }
    [JsonPropertyName("total")] public required ulong Total { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ExportDraftResponse
{
    [JsonPropertyName("apiVersion")] public required string ApiVersion { get; init; }
    [JsonPropertyName("apply_order")] public required List<string> ApplyOrder { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("draft_id")] public required string DraftId { get; init; }
    [JsonPropertyName("files")] public required JsonElement Files { get; init; }
    [JsonPropertyName("hashes")] public required JsonElement Hashes { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("manifest_hash")] public required string ManifestHash { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("tool")] public required BundleToolDto Tool { get; init; }
    [JsonPropertyName("validation")] public required BundleValidationDto Validation { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record FactsResponse
{
    [JsonPropertyName("as_of_seq")] public required ulong AsOfSeq { get; init; }
    [JsonPropertyName("facts")] public required List<ClaimDto> Facts { get; init; }
    [JsonPropertyName("head_seq")] public required ulong HeadSeq { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record FeedbackSnapshot
{
    [JsonPropertyName("citations")] public required List<CitationIdentity> Citations { get; init; }
    [JsonPropertyName("collections_searched")] public required List<string> CollectionsSearched { get; init; }
    [JsonPropertyName("feedback")] public required AnswerFeedback Feedback { get; init; }
    [JsonPropertyName("indexes")] public required List<TurnIndex> Indexes { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonPropertyName("source_ids")] public required List<string> SourceIds { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record FindingsResponse
{
    [JsonPropertyName("findings")] public required List<StoredFindingDto> Findings { get; init; }
    [JsonPropertyName("truncated")] public bool? Truncated { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record FulfillPromiseResponse
{
    [JsonPropertyName("fulfilled")] public required bool Fulfilled { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record GateFindingDto
{
    [JsonPropertyName("detail")] public JsonElement? Detail { get; init; }
    [JsonPropertyName("message")] public required string Message { get; init; }
    [JsonPropertyName("rule_id")] public required string RuleId { get; init; }
    [JsonPropertyName("scope_path")] public string? ScopePath { get; init; }
    [JsonPropertyName("severity")] public required string Severity { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record GetClaimResponse
{
    [JsonPropertyName("claim")] public required ClaimDto Claim { get; init; }
    [JsonPropertyName("superseded")] public required bool Superseded { get; init; }
    [JsonPropertyName("superseded_by")] public string? SupersededBy { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record GrantCommand
{
    [JsonPropertyName("action")] public required string Action { get; init; }
    [JsonPropertyName("after")] public string? After { get; init; }
    [JsonPropertyName("application_id")] public required string ApplicationId { get; init; }
    [JsonPropertyName("jti")] public string? Jti { get; init; }
    [JsonPropertyName("operation_id")] public string? OperationId { get; init; }
    [JsonPropertyName("tenant")] public required string Tenant { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record GrantRequest
{
    [JsonPropertyName("identity_token")] public string? IdentityToken { get; init; }
    [JsonPropertyName("purpose")] public required string Purpose { get; init; }
    [JsonPropertyName("rule_id")] public required string RuleId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record HeadResponse
{
    [JsonPropertyName("head_seq")] public required ulong HeadSeq { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record HealthAiCheck
{
    [JsonPropertyName("detail")] public required string Detail { get; init; }
    [JsonPropertyName("latency_ms")] public ulong? LatencyMs { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("ok")] public required bool Ok { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("skipped")] public required bool Skipped { get; init; }
    [JsonPropertyName("tier")] public required string Tier { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record HealthAiResponse
{
    [JsonPropertyName("checks")] public required List<HealthAiCheck> Checks { get; init; }
    [JsonPropertyName("healthy")] public required bool Healthy { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactBackfillRequest
{
    [JsonPropertyName("collection_id")] public required string CollectionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactBackfillResponse
{
    [JsonPropertyName("collection_id")] public required string CollectionId { get; init; }
    [JsonPropertyName("complete")] public required bool Complete { get; init; }
    [JsonPropertyName("policy")] public required string Policy { get; init; }
    [JsonPropertyName("versions")] public required List<IndexArtifactBackfillVersionDto> Versions { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactBackfillVersionDto
{
    [JsonPropertyName("error")] public string? Error { get; init; }
    [JsonPropertyName("index_version_id")] public required string IndexVersionId { get; init; }
    [JsonPropertyName("outcome")] public required string Outcome { get; init; }
    [JsonPropertyName("reason")] public required string Reason { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactBindRequest
{
    [JsonPropertyName("artifact_id")] public required string ArtifactId { get; init; }
    [JsonPropertyName("expected_generation")] public long? ExpectedGeneration { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("slot")] public required string Slot { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactBindingDto
{
    [JsonPropertyName("artifact_id")] public required string ArtifactId { get; init; }
    [JsonPropertyName("generation")] public required long Generation { get; init; }
    [JsonPropertyName("slot")] public required string Slot { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactBuildDto
{
    [JsonPropertyName("artifact_id")] public string? ArtifactId { get; init; }
    [JsonPropertyName("bound_staged")] public required bool BoundStaged { get; init; }
    [JsonPropertyName("chunks")] public required ulong Chunks { get; init; }
    [JsonPropertyName("index_version_id")] public required string IndexVersionId { get; init; }
    [JsonPropertyName("outcome")] public required string Outcome { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactDto
{
    [JsonPropertyName("artifact_id")] public required string ArtifactId { get; init; }
    [JsonPropertyName("artifact_plan_sha256")] public required string ArtifactPlanSha256 { get; init; }
    [JsonPropertyName("bytes_len")] public required long BytesLen { get; init; }
    [JsonPropertyName("engine_id")] public required string EngineId { get; init; }
    [JsonPropertyName("file_count")] public required int FileCount { get; init; }
    [JsonPropertyName("format_version")] public required int FormatVersion { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactPromoteRequest
{
    [JsonPropertyName("expected_serving_generation")] public long? ExpectedServingGeneration { get; init; }
    [JsonPropertyName("expected_staged_generation")] public required long ExpectedStagedGeneration { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactStatusDto
{
    [JsonPropertyName("artifacts")] public required List<IndexArtifactDto> Artifacts { get; init; }
    [JsonPropertyName("bindings")] public required List<IndexArtifactBindingDto> Bindings { get; init; }
    [JsonPropertyName("index_version_id")] public required string IndexVersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactVerifyDto
{
    [JsonPropertyName("artifact_id")] public required string ArtifactId { get; init; }
    [JsonPropertyName("detail")] public string? Detail { get; init; }
    [JsonPropertyName("verified")] public required bool Verified { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexArtifactVerifyResponse
{
    [JsonPropertyName("index_version_id")] public required string IndexVersionId { get; init; }
    [JsonPropertyName("results")] public required List<IndexArtifactVerifyDto> Results { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexBuildJobDto
{
    [JsonPropertyName("attempts")] public required int Attempts { get; init; }
    [JsonPropertyName("claimed_by")] public string? ClaimedBy { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("error")] public string? Error { get; init; }
    [JsonPropertyName("error_code")] public string? ErrorCode { get; init; }
    [JsonPropertyName("index_version_id")] public string? IndexVersionId { get; init; }
    [JsonPropertyName("job_id")] public required string JobId { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("result")] public JsonElement? Result { get; init; }
    [JsonPropertyName("scope_id")] public string? ScopeId { get; init; }
    [JsonPropertyName("scope_kind")] public string? ScopeKind { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexBuildJobEventDto
{
    [JsonPropertyName("claimed_by")] public string? ClaimedBy { get; init; }
    [JsonPropertyName("from_state")] public string? FromState { get; init; }
    [JsonPropertyName("generation")] public required int Generation { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("phase")] public string? Phase { get; init; }
    [JsonPropertyName("recorded_at")] public required string RecordedAt { get; init; }
    [JsonPropertyName("seq")] public required long Seq { get; init; }
    [JsonPropertyName("to_state")] public required string ToState { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexBuildJobEventsResponse
{
    [JsonPropertyName("events")] public required List<IndexBuildJobEventDto> Events { get; init; }
    [JsonPropertyName("gap")] public required bool Gap { get; init; }
    [JsonPropertyName("job_id")] public required string JobId { get; init; }
    [JsonPropertyName("next_cursor")] public required string NextCursor { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexBuildJobListResponse
{
    [JsonPropertyName("jobs")] public required List<IndexBuildJobDto> Jobs { get; init; }
    [JsonPropertyName("truncated")] public bool? Truncated { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexBuildJobProgressDto
{
    [JsonPropertyName("generation")] public required int Generation { get; init; }
    [JsonPropertyName("job_id")] public required string JobId { get; init; }
    [JsonPropertyName("last_advance_at")] public string? LastAdvanceAt { get; init; }
    [JsonPropertyName("phase")] public string? Phase { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("units_done")] public long? UnitsDone { get; init; }
    [JsonPropertyName("units_total")] public long? UnitsTotal { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexBuildJobRequest
{
    [JsonPropertyName("collection_id")] public string? CollectionId { get; init; }
    [JsonPropertyName("correlation_id")] public string? CorrelationId { get; init; }
    [JsonPropertyName("index_version_id")] public string? IndexVersionId { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("max_chars")] public ulong? MaxChars { get; init; }
    [JsonPropertyName("watermark_seq")] public ulong? WatermarkSeq { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexBuildJobVersionDto
{
    [JsonPropertyName("artifact_id")] public string? ArtifactId { get; init; }
    [JsonPropertyName("attempt_generation")] public int? AttemptGeneration { get; init; }
    [JsonPropertyName("attempt_id")] public string? AttemptId { get; init; }
    [JsonPropertyName("attempt_state")] public string? AttemptState { get; init; }
    [JsonPropertyName("attempts")] public required long Attempts { get; init; }
    [JsonPropertyName("catalog")] public string? Catalog { get; init; }
    [JsonPropertyName("committed_generation")] public int? CommittedGeneration { get; init; }
    [JsonPropertyName("disposition")] public string? Disposition { get; init; }
    [JsonPropertyName("index_version_id")] public required string IndexVersionId { get; init; }
    [JsonPropertyName("logical_version")] public required string LogicalVersion { get; init; }
    [JsonPropertyName("manifest")] public required string Manifest { get; init; }
    [JsonPropertyName("selected_ordinal")] public int? SelectedOrdinal { get; init; }
    [JsonPropertyName("staged_bound")] public required bool StagedBound { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexBuildJobVersionsResponse
{
    [JsonPropertyName("history")] public required string History { get; init; }
    [JsonPropertyName("job_id")] public required string JobId { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("versions")] public required List<IndexBuildJobVersionDto> Versions { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IndexStatusResponse
{
    [JsonPropertyName("active")] public required bool Active { get; init; }
    [JsonPropertyName("event_watermark")] public required ulong EventWatermark { get; init; }
    [JsonPropertyName("index_version")] public required string IndexVersion { get; init; }
    [JsonPropertyName("manifest")] public required JsonElement Manifest { get; init; }
    [JsonPropertyName("shape_ref")] public required string ShapeRef { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceBindingRequest
{
    [JsonPropertyName("embedding")] public InferenceEmbeddingSettings? Embedding { get; init; }
    [JsonPropertyName("expected_revision")] public required ulong ExpectedRevision { get; init; }
    [JsonPropertyName("placement")] public InferencePlacementRequirement? Placement { get; init; }
    [JsonPropertyName("provider_config")] public required string ProviderConfig { get; init; }
    [JsonPropertyName("rerank")] public InferenceRerankSettings? Rerank { get; init; }
    [JsonPropertyName("shadow")] public InferenceShadowSettings? Shadow { get; init; }
    [JsonPropertyName("timeout_ms")] public ulong? TimeoutMs { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceEmbeddingSettings
{
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("passage_instruction")] public string? PassageInstruction { get; init; }
    [JsonPropertyName("policy")] public string? Policy { get; init; }
    [JsonPropertyName("query_instruction")] public string? QueryInstruction { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferencePlacementRequirement
{
    [JsonPropertyName("isolation")] public required string Isolation { get; init; }
    [JsonPropertyName("processing")] public Dictionary<string, string>? Processing { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceProbeCheckDto
{
    [JsonPropertyName("check")] public required string Check { get; init; }
    [JsonPropertyName("passed")] public required bool Passed { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceProbeResponse
{
    [JsonPropertyName("checks")] public required List<InferenceProbeCheckDto> Checks { get; init; }
    [JsonPropertyName("embed_dimensions")] public ulong? EmbedDimensions { get; init; }
    [JsonPropertyName("embed_model")] public string? EmbedModel { get; init; }
    [JsonPropertyName("endpoint_fingerprint")] public required string EndpointFingerprint { get; init; }
    [JsonPropertyName("passed")] public required bool Passed { get; init; }
    [JsonPropertyName("probe_id")] public required string ProbeId { get; init; }
    [JsonPropertyName("provider_config")] public required string ProviderConfig { get; init; }
    [JsonPropertyName("rerank_model")] public string? RerankModel { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceReportResponse
{
    [JsonPropertyName("endpoints")] public required List<EndpointReport> Endpoints { get; init; }
    [JsonPropertyName("from")] public required string From { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("to")] public required string To { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceRerankSettings
{
    [JsonPropertyName("instruction")] public string? Instruction { get; init; }
    [JsonPropertyName("max_candidates")] public ulong? MaxCandidates { get; init; }
    [JsonPropertyName("max_document_bytes")] public ulong? MaxDocumentBytes { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("policy")] public string? Policy { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceRevisionRequest
{
    [JsonPropertyName("expected_revision")] public required ulong ExpectedRevision { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceShadowSettings
{
    [JsonPropertyName("rerank")] public bool? Rerank { get; init; }
    [JsonPropertyName("semantic_index")] public bool? SemanticIndex { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceStageStatusDto
{
    [JsonPropertyName("identity")] public string? Identity { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("policy")] public required string Policy { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("stage")] public required string Stage { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceStatusResponse
{
    [JsonPropertyName("comparison")] public required List<ModelComparison> Comparison { get; init; }
    [JsonPropertyName("host")] public required string Host { get; init; }
    [JsonPropertyName("inference_enabled")] public required bool InferenceEnabled { get; init; }
    [JsonPropertyName("models")] public required StatusCheckServedModels Models { get; init; }
    [JsonPropertyName("provider_config")] public required string ProviderConfig { get; init; }
    [JsonPropertyName("readiness")] public required StatusCheckReadiness Readiness { get; init; }
    [JsonPropertyName("scheme")] public required string Scheme { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InferenceUsageDto
{
    [JsonPropertyName("accounted_units")] public required ulong AccountedUnits { get; init; }
    [JsonPropertyName("accounted_units_exact")] public string? AccountedUnitsExact { get; init; }
    [JsonPropertyName("attempts")] public required ulong Attempts { get; init; }
    [JsonPropertyName("missing_usage")] public required ulong MissingUsage { get; init; }
    [JsonPropertyName("purpose")] public required string Purpose { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IngestBatchRequest
{
    [JsonPropertyName("files")] public required List<IngestFileRequest> Files { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IngestBatchResponse
{
    [JsonPropertyName("results")] public required List<IngestResultDto> Results { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IngestFileRequest
{
    [JsonPropertyName("collections")] public List<string>? Collections { get; init; }
    [JsonPropertyName("content_base64")] public required string ContentBase64 { get; init; }
    [JsonPropertyName("document_date")] public string? DocumentDate { get; init; }
    [JsonPropertyName("filename")] public required string Filename { get; init; }
    [JsonPropertyName("media_type")] public required string MediaType { get; init; }
    [JsonPropertyName("sha256")] public string? Sha256 { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IngestResultDto
{
    [JsonPropertyName("bound_to")] public required List<string> BoundTo { get; init; }
    [JsonPropertyName("document_date")] public string? DocumentDate { get; init; }
    [JsonPropertyName("document_date_removed")] public bool? DocumentDateRemoved { get; init; }
    [JsonPropertyName("error")] public string? Error { get; init; }
    [JsonPropertyName("existed")] public required bool Existed { get; init; }
    [JsonPropertyName("filename")] public required string Filename { get; init; }
    [JsonPropertyName("sha256")] public string? Sha256 { get; init; }
    [JsonPropertyName("source_id")] public string? SourceId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InterviewQuestionDto
{
    [JsonPropertyName("choices")] public List<string>? Choices { get; init; }
    [JsonPropertyName("default")] public JsonElement? Default { get; init; }
    [JsonPropertyName("guidance")] public required string Guidance { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("maps_to")] public required string MapsTo { get; init; }
    [JsonPropertyName("prompt")] public required string Prompt { get; init; }
    [JsonPropertyName("required")] public required bool Required { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record InterviewSectionDto
{
    [JsonPropertyName("doc_ref")] public required string DocRef { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("questions")] public required List<InterviewQuestionDto> Questions { get; init; }
    [JsonPropertyName("title")] public required string Title { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IssueTokenRequest
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("compartments")] public List<string>? Compartments { get; init; }
    [JsonPropertyName("mcp_sets")] public List<string>? McpSets { get; init; }
    [JsonPropertyName("runbook_refs")] public List<string>? RunbookRefs { get; init; }
    [JsonPropertyName("scopes")] public required List<string> Scopes { get; init; }
    [JsonPropertyName("ttl_secs")] public ulong? TtlSecs { get; init; }
    [JsonPropertyName("uid")] public required string Uid { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record IssueTokenResponse
{
    [JsonPropertyName("expires_at")] public required string ExpiresAt { get; init; }
    [JsonPropertyName("jti")] public required string Jti { get; init; }
    [JsonPropertyName("token")] public required string Token { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record LayerOutcomeDto
{
    [JsonPropertyName("block")] public required string Block { get; init; }
    [JsonPropertyName("elapsed_ms")] public required ulong ElapsedMs { get; init; }
    [JsonPropertyName("evidence_id")] public string? EvidenceId { get; init; }
    [JsonPropertyName("layer")] public required string Layer { get; init; }
    [JsonPropertyName("refusal_code")] public string? RefusalCode { get; init; }
    [JsonPropertyName("requirement")] public required string Requirement { get; init; }
    [JsonPropertyName("role")] public required string Role { get; init; }
    [JsonPropertyName("supports_completeness")] public required bool SupportsCompleteness { get; init; }
    [JsonPropertyName("truncated")] public bool? Truncated { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record LegalHoldRequest
{
    [JsonPropertyName("hold")] public required bool Hold { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record LimitReport
{
    [JsonPropertyName("limits")] public required List<LimitRow> Limits { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record LimitRow
{
    [JsonPropertyName("class")] public required string Class { get; init; }
    [JsonPropertyName("default")] public ulong? Default { get; init; }
    [JsonPropertyName("description")] public required string Description { get; init; }
    [JsonPropertyName("fixed")] public required bool Fixed { get; init; }
    [JsonPropertyName("maximum")] public ulong? Maximum { get; init; }
    [JsonPropertyName("minimum")] public required ulong Minimum { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("out_of_range")] public required string OutOfRange { get; init; }
    [JsonPropertyName("owner")] public required string Owner { get; init; }
    [JsonPropertyName("scope")] public required string Scope { get; init; }
    [JsonPropertyName("source")] public required string Source { get; init; }
    [JsonPropertyName("unit")] public required string Unit { get; init; }
    [JsonPropertyName("used")] public ulong? Used { get; init; }
    [JsonPropertyName("value")] public ulong? Value { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record LineageResponse
{
    [JsonPropertyName("version_ids")] public required List<string> VersionIds { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record LiveReplica
{
    [JsonPropertyName("capabilities")] public required List<string> Capabilities { get; init; }
    [JsonPropertyName("instance_id")] public required string InstanceId { get; init; }
    [JsonPropertyName("mcp_generation_policy_sha256")] public string? McpGenerationPolicySha256 { get; init; }
    [JsonPropertyName("mcp_set_policy_sha256")] public string? McpSetPolicySha256 { get; init; }
    [JsonPropertyName("mcp_tool_sets_file_sha256")] public string? McpToolSetsFileSha256 { get; init; }
    [JsonPropertyName("plane")] public required string Plane { get; init; }
    [JsonPropertyName("replica_count")] public required uint ReplicaCount { get; init; }
    [JsonPropertyName("replica_id")] public required string ReplicaId { get; init; }
    [JsonPropertyName("seconds_since_heartbeat")] public required double SecondsSinceHeartbeat { get; init; }
    [JsonPropertyName("version")] public required string Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record LiveSearchServer
{
    [JsonPropertyName("group")] public string? Group { get; init; }
    [JsonPropertyName("instance_id")] public required string InstanceId { get; init; }
    [JsonPropertyName("ready")] public required bool Ready { get; init; }
    [JsonPropertyName("zone")] public string? Zone { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record LockAnchorRequest
{
    [JsonPropertyName("evidence")] public JsonElement? Evidence { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("scope_path")] public string? ScopePath { get; init; }
    [JsonPropertyName("subject")] public required string Subject { get; init; }
    [JsonPropertyName("value")] public required string Value { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MatrixDataViewDto
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("contract")] public required string Contract { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MatrixReportResponse
{
    [JsonPropertyName("circuit_open")] public required bool CircuitOpen { get; init; }
    [JsonPropertyName("configured")] public required bool Configured { get; init; }
    [JsonPropertyName("consecutive_failures")] public required ulong ConsecutiveFailures { get; init; }
    [JsonPropertyName("data_views")] public required List<MatrixDataViewDto> DataViews { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MaxTokensBudgets
{
    [JsonPropertyName("authoring_assist")] public required uint AuthoringAssist { get; init; }
    [JsonPropertyName("complete_default")] public required uint CompleteDefault { get; init; }
    [JsonPropertyName("healthai_probe")] public required uint HealthaiProbe { get; init; }
    [JsonPropertyName("hierarchy_classifier")] public required uint HierarchyClassifier { get; init; }
    [JsonPropertyName("hierarchy_intent")] public required uint HierarchyIntent { get; init; }
    [JsonPropertyName("query_expansion")] public required uint QueryExpansion { get; init; }
    [JsonPropertyName("runbook_advisory")] public required uint RunbookAdvisory { get; init; }
    [JsonPropertyName("turn_completion")] public required uint TurnCompletion { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MaxTokensResponse
{
    [JsonPropertyName("authoring_assist")] public required uint AuthoringAssist { get; init; }
    [JsonPropertyName("complete_default")] public required uint CompleteDefault { get; init; }
    [JsonPropertyName("healthai_probe")] public required uint HealthaiProbe { get; init; }
    [JsonPropertyName("hierarchy_classifier")] public required uint HierarchyClassifier { get; init; }
    [JsonPropertyName("hierarchy_intent")] public required uint HierarchyIntent { get; init; }
    [JsonPropertyName("query_expansion")] public required uint QueryExpansion { get; init; }
    [JsonPropertyName("runbook_advisory")] public required uint RunbookAdvisory { get; init; }
    [JsonPropertyName("source")] public required string Source { get; init; }
    [JsonPropertyName("turn_completion")] public required uint TurnCompletion { get; init; }
    [JsonPropertyName("updated_at")] public string? UpdatedAt { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MemoryPlan
{
    [JsonPropertyName("audit_bytes")] public required ulong AuditBytes { get; init; }
    [JsonPropertyName("caches")] public required List<CacheUse> Caches { get; init; }
    [JsonPropertyName("container_bytes")] public ulong? ContainerBytes { get; init; }
    [JsonPropertyName("fits")] public bool? Fits { get; init; }
    [JsonPropertyName("planned_bytes")] public required ulong PlannedBytes { get; init; }
    [JsonPropertyName("request_bytes")] public required ulong RequestBytes { get; init; }
    [JsonPropertyName("small_bodies_bytes")] public required ulong SmallBodiesBytes { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ModelComparison
{
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("stage")] public required string Stage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ModelContextDto
{
    [JsonPropertyName("estimate")] public string? Estimate { get; init; }
    [JsonPropertyName("passages_omitted")] public required uint PassagesOmitted { get; init; }
    [JsonPropertyName("passages_sent")] public required uint PassagesSent { get; init; }
    [JsonPropertyName("reserved_output_tokens")] public required uint ReservedOutputTokens { get; init; }
    [JsonPropertyName("window")] public required string Window { get; init; }
    [JsonPropertyName("window_tokens")] public uint? WindowTokens { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ModelOverrideDto
{
    [JsonPropertyName("model")] public string? Model { get; init; }
    [JsonPropertyName("provider")] public string? Provider { get; init; }
    [JsonPropertyName("tier")] public string? Tier { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryAttempt
{
    [JsonPropertyName("accounted_units")] public required string AccountedUnits { get; init; }
    [JsonPropertyName("calculation")] public required MonetaryCalculation Calculation { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("invocation_id")] public required string InvocationId { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("revision")] public required long Revision { get; init; }
    [JsonPropertyName("route")] public required string Route { get; init; }
    [JsonPropertyName("submitted_at")] public required string SubmittedAt { get; init; }
    [JsonPropertyName("unresolved")] public required bool Unresolved { get; init; }
    [JsonPropertyName("usage")] public required MonetaryUsage Usage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryCalculation
{
    [JsonPropertyName("currency")] public string? Currency { get; init; }
    [JsonPropertyName("micro_units")] public string? MicroUnits { get; init; }
    [JsonPropertyName("missing_price")] public required bool MissingPrice { get; init; }
    [JsonPropertyName("missing_usage")] public required bool MissingUsage { get; init; }
    [JsonPropertyName("price_id")] public string? PriceId { get; init; }
    [JsonPropertyName("unknown_categories")] public required bool UnknownCategories { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryCoverage
{
    [JsonPropertyName("attempts")] public required ulong Attempts { get; init; }
    [JsonPropertyName("missing_price")] public required ulong MissingPrice { get; init; }
    [JsonPropertyName("missing_usage")] public required ulong MissingUsage { get; init; }
    [JsonPropertyName("priced")] public required ulong Priced { get; init; }
    [JsonPropertyName("unknown_categories")] public required ulong UnknownCategories { get; init; }
    [JsonPropertyName("unresolved")] public required ulong Unresolved { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryObservation
{
    [JsonPropertyName("accounted_units")] public required ulong AccountedUnits { get; init; }
    [JsonPropertyName("attempt_id")] public required string AttemptId { get; init; }
    [JsonPropertyName("evidence_ref")] public required string EvidenceRef { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("previous_revision")] public required ulong PreviousRevision { get; init; }
    [JsonPropertyName("price_id")] public string? PriceId { get; init; }
    [JsonPropertyName("resolved")] public required bool Resolved { get; init; }
    [JsonPropertyName("usage")] public required MonetaryUsage Usage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryPrice
{
    [JsonPropertyName("basis")] public required string Basis { get; init; }
    [JsonPropertyName("currency")] public required string Currency { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("rates")] public required Dictionary<string, MonetaryRate> Rates { get; init; }
    [JsonPropertyName("route")] public required string Route { get; init; }
    [JsonPropertyName("valid_from")] public required string ValidFrom { get; init; }
    [JsonPropertyName("valid_until")] public required string ValidUntil { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryPriceReceipt
{
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryRate
{
    [JsonPropertyName("micro_units")] public required ulong MicroUnits { get; init; }
    [JsonPropertyName("per_tokens")] public required ulong PerTokens { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryReport
{
    [JsonPropertyName("accounted_units")] public required string AccountedUnits { get; init; }
    [JsonPropertyName("attempts")] public required List<MonetaryAttempt> Attempts { get; init; }
    [JsonPropertyName("coverage")] public required MonetaryCoverage Coverage { get; init; }
    [JsonPropertyName("entire_tenant_bill")] public required bool EntireTenantBill { get; init; }
    [JsonPropertyName("known_subtotals_micro_units")] public required Dictionary<string, string> KnownSubtotalsMicroUnits { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("observed_input_tokens")] public required string ObservedInputTokens { get; init; }
    [JsonPropertyName("observed_output_tokens")] public required string ObservedOutputTokens { get; init; }
    [JsonPropertyName("scope")] public required string Scope { get; init; }
    [JsonPropertyName("totals_scope")] public string? TotalsScope { get; init; }
    [JsonPropertyName("unrecorded_attempts")] public ulong? UnrecordedAttempts { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MonetaryUsage
{
    [JsonPropertyName("cache_read")] public ulong? CacheRead { get; init; }
    [JsonPropertyName("cache_write")] public ulong? CacheWrite { get; init; }
    [JsonPropertyName("context")] public ulong? Context { get; init; }
    [JsonPropertyName("input")] public ulong? Input { get; init; }
    [JsonPropertyName("output")] public ulong? Output { get; init; }
    [JsonPropertyName("reasoning")] public ulong? Reasoning { get; init; }
    [JsonPropertyName("unknown_categories")] public required bool UnknownCategories { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record MultiCollectionDto
{
    [JsonPropertyName("compared")] public required List<string> Compared { get; init; }
    [JsonPropertyName("conflicts")] public required List<CollectionConflictDto> Conflicts { get; init; }
    [JsonPropertyName("exhaustive")] public required bool Exhaustive { get; init; }
    [JsonPropertyName("not_searched")] public required List<string> NotSearched { get; init; }
    [JsonPropertyName("partial")] public required bool Partial { get; init; }
    [JsonPropertyName("statements")] public required List<AttributedStatementDto> Statements { get; init; }
    [JsonPropertyName("unverified")] public required uint Unverified { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record NamedYamlDto
{
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("yaml")] public required string Yaml { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record OkResponse
{
    [JsonPropertyName("ok")] public required bool Ok { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record OpenPromiseRequest
{
    [JsonPropertyName("description")] public required string Description { get; init; }
    [JsonPropertyName("due_scope")] public string? DueScope { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("origin_scope")] public string? OriginScope { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PageRegion
{
    [JsonPropertyName("height")] public required double Height { get; init; }
    [JsonPropertyName("width")] public required double Width { get; init; }
    [JsonPropertyName("x")] public required double X { get; init; }
    [JsonPropertyName("y")] public required double Y { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PatternDetailResponse
{
    [JsonPropertyName("decision_notes")] public required List<string> DecisionNotes { get; init; }
    [JsonPropertyName("description")] public required string Description { get; init; }
    [JsonPropertyName("guidance")] public required string Guidance { get; init; }
    [JsonPropertyName("has_completion")] public required bool HasCompletion { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("runbook_yaml")] public required string RunbookYaml { get; init; }
    [JsonPropertyName("shapes")] public required List<NamedYamlDto> Shapes { get; init; }
    [JsonPropertyName("start_from")] public required string StartFrom { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PatternSummaryDto
{
    [JsonPropertyName("description")] public required string Description { get; init; }
    [JsonPropertyName("guidance")] public required string Guidance { get; init; }
    [JsonPropertyName("has_completion")] public required bool HasCompletion { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("start_from")] public required string StartFrom { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PatternsResponse
{
    [JsonPropertyName("patterns")] public required List<PatternSummaryDto> Patterns { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PostgresFeature
{
    [JsonPropertyName("description")] public required string Description { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("support")] public required string Support { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Problem
{
    [JsonPropertyName("actual")] public ulong? Actual { get; init; }
    [JsonPropertyName("detail")] public string? Detail { get; init; }
    [JsonPropertyName("expected")] public ulong? Expected { get; init; }
    [JsonPropertyName("gate_findings")] public List<GateFindingDto>? GateFindings { get; init; }
    [JsonPropertyName("id")] public string? Id { get; init; }
    [JsonPropertyName("kind")] public string? Kind { get; init; }
    [JsonPropertyName("policy_citation")] public string? PolicyCitation { get; init; }
    [JsonPropertyName("retry_action")] public string? RetryAction { get; init; }
    [JsonPropertyName("retryable")] public bool? Retryable { get; init; }
    [JsonPropertyName("shape_ref")] public string? ShapeRef { get; init; }
    [JsonPropertyName("status")] public required uint Status { get; init; }
    [JsonPropertyName("title")] public required string Title { get; init; }
    [JsonPropertyName("type")] public required string Type { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PromiseDto
{
    [JsonPropertyName("description")] public required string Description { get; init; }
    [JsonPropertyName("due_scope")] public string? DueScope { get; init; }
    [JsonPropertyName("fulfilled_seq")] public ulong? FulfilledSeq { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("origin_scope")] public string? OriginScope { get; init; }
    [JsonPropertyName("seq")] public required ulong Seq { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("version_id")] public required string VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PromisesResponse
{
    [JsonPropertyName("overdue_findings")] public List<GateFindingDto>? OverdueFindings { get; init; }
    [JsonPropertyName("promises")] public required List<PromiseDto> Promises { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ProposeClaimRequest
{
    [JsonPropertyName("claim_type")] public required string ClaimType { get; init; }
    [JsonPropertyName("confidence")] public double? Confidence { get; init; }
    [JsonPropertyName("entity_id")] public string? EntityId { get; init; }
    [JsonPropertyName("evidence")] public JsonElement? Evidence { get; init; }
    [JsonPropertyName("expected_head")] public ulong? ExpectedHead { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("origin")] public ClaimOriginDto? Origin { get; init; }
    [JsonPropertyName("provenance")] public string? Provenance { get; init; }
    [JsonPropertyName("scope_path")] public string? ScopePath { get; init; }
    [JsonPropertyName("shape_ref")] public string? ShapeRef { get; init; }
    [JsonPropertyName("subject")] public required string Subject { get; init; }
    [JsonPropertyName("supersedes_id")] public string? SupersedesId { get; init; }
    [JsonPropertyName("value")] public required string Value { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ProposeClaimResponse
{
    [JsonPropertyName("claim")] public required ClaimDto Claim { get; init; }
    [JsonPropertyName("findings")] public required List<GateFindingDto> Findings { get; init; }
    [JsonPropertyName("head_seq")] public required ulong HeadSeq { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ProvenanceEnvelopeDto
{
    [JsonPropertyName("chunk_ids")] public required List<string> ChunkIds { get; init; }
    [JsonPropertyName("event_watermark")] public required ulong EventWatermark { get; init; }
    [JsonPropertyName("index_version")] public required string IndexVersion { get; init; }
    [JsonPropertyName("provider_fingerprint")] public string? ProviderFingerprint { get; init; }
    [JsonPropertyName("source_content_hashes")] public required List<string> SourceContentHashes { get; init; }
    [JsonPropertyName("source_ids")] public required List<string> SourceIds { get; init; }
    [JsonPropertyName("source_paths")] public required List<string> SourcePaths { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ProviderDiagnosticsResponse
{
    [JsonPropertyName("config_name")] public required string ConfigName { get; init; }
    [JsonPropertyName("credential_alias")] public string? CredentialAlias { get; init; }
    [JsonPropertyName("credential_ok")] public required bool CredentialOk { get; init; }
    [JsonPropertyName("credential_source")] public required string CredentialSource { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ProviderHealthResponse
{
    [JsonPropertyName("detail")] public required string Detail { get; init; }
    [JsonPropertyName("endpoint_fingerprint")] public required string EndpointFingerprint { get; init; }
    [JsonPropertyName("healthy")] public required bool Healthy { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ProviderListResponse
{
    [JsonPropertyName("providers")] public required List<ProviderModelsDto> Providers { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ProviderModelsDto
{
    [JsonPropertyName("capable")] public string? Capable { get; init; }
    [JsonPropertyName("credential_ok")] public required bool CredentialOk { get; init; }
    [JsonPropertyName("fast")] public string? Fast { get; init; }
    [JsonPropertyName("frontier")] public string? Frontier { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("source")] public required string Source { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Publication
{
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("document_id")] public required string DocumentId { get; init; }
    [JsonPropertyName("effective_from")] public required string EffectiveFrom { get; init; }
    [JsonPropertyName("effective_until")] public string? EffectiveUntil { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("index_version")] public required string IndexVersion { get; init; }
    [JsonPropertyName("published_at")] public required string PublishedAt { get; init; }
    [JsonPropertyName("source_content_hash")] public required string SourceContentHash { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PurgeEvidenceResponse
{
    [JsonPropertyName("evidence_id")] public required string EvidenceId { get; init; }
    [JsonPropertyName("purged")] public required bool Purged { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record PutSourceResponse
{
    [JsonPropertyName("already_existed")] public required bool AlreadyExisted { get; init; }
    [JsonPropertyName("bytes_len")] public required ulong BytesLen { get; init; }
    [JsonPropertyName("content_hash")] public required string ContentHash { get; init; }
    [JsonPropertyName("document_date")] public string? DocumentDate { get; init; }
    [JsonPropertyName("document_date_removed")] public bool? DocumentDateRemoved { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record QueryPolicy
{
    [JsonPropertyName("allow_external_processing")] public bool? AllowExternalProcessing { get; init; }
    [JsonPropertyName("candidates_per_index")] public ulong? CandidatesPerIndex { get; init; }
    [JsonPropertyName("enabled")] public bool? Enabled { get; init; }
    [JsonPropertyName("historical_access_level")] public int? HistoricalAccessLevel { get; init; }
    [JsonPropertyName("max_context_characters")] public ulong? MaxContextCharacters { get; init; }
    [JsonPropertyName("max_output_tokens")] public uint? MaxOutputTokens { get; init; }
    [JsonPropertyName("max_passages")] public ulong? MaxPassages { get; init; }
    [JsonPropertyName("model_routes")] public List<AccessModelRoute>? ModelRoutes { get; init; }
    [JsonPropertyName("provider")] public string? Provider { get; init; }
    [JsonPropertyName("retrieval_concurrency")] public ulong? RetrievalConcurrency { get; init; }
    [JsonPropertyName("tier")] public string? Tier { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record QuotaChange
{
    [JsonPropertyName("application_id")] public string? ApplicationId { get; init; }
    [JsonPropertyName("clear")] public bool? Clear { get; init; }
    [JsonPropertyName("quota")] public required string Quota { get; init; }
    [JsonPropertyName("revision")] public required long Revision { get; init; }
    [JsonPropertyName("value")] public long? Value { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReadExecutionDto
{
    [JsonPropertyName("stages")] public required List<SearchStageDto> Stages { get; init; }
    [JsonPropertyName("version")] public required uint Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReadyLimits
{
    [JsonPropertyName("max_batch_tokens")] public required ulong MaxBatchTokens { get; init; }
    [JsonPropertyName("max_body_bytes")] public required ulong MaxBodyBytes { get; init; }
    [JsonPropertyName("max_input_tokens")] public required ulong MaxInputTokens { get; init; }
    [JsonPropertyName("max_items")] public required ulong MaxItems { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReadyStage
{
    [JsonPropertyName("backend")] public required string Backend { get; init; }
    [JsonPropertyName("dimensions")] public ulong? Dimensions { get; init; }
    [JsonPropertyName("limits")] public required ReadyLimits Limits { get; init; }
    [JsonPropertyName("manifest_sha256")] public string? ManifestSha256 { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("retrieval_model")] public required bool RetrievalModel { get; init; }
    [JsonPropertyName("stage")] public required string Stage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RecordContent
{
    [JsonPropertyName("answer")] public FeedbackSnapshot? Answer { get; init; }
    [JsonPropertyName("vocabulary")] public VocabularyProposal? Vocabulary { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RecordCountsRequest
{
    [JsonPropertyName("budget")] public ulong? Budget { get; init; }
    [JsonPropertyName("count")] public required ulong Count { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("scope_path")] public required string ScopePath { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RecordFindingsRequest
{
    [JsonPropertyName("findings")] public required List<GateFindingDto> Findings { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RecordFindingsResponse
{
    [JsonPropertyName("recorded")] public required ulong Recorded { get; init; }
    [JsonPropertyName("seq")] public required ulong Seq { get; init; }
    [JsonPropertyName("skipped_duplicates")] public required ulong SkippedDuplicates { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RecordIngestRequest
{
    [JsonPropertyName("content_hash")] public string? ContentHash { get; init; }
    [JsonPropertyName("shape_ref")] public string? ShapeRef { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RecordIngestResponse
{
    [JsonPropertyName("event_id")] public required string EventId { get; init; }
    [JsonPropertyName("seq")] public required ulong Seq { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RecordLink
{
    [JsonPropertyName("corrects")] public long? Corrects { get; init; }
    [JsonPropertyName("withdraws")] public long? Withdraws { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Registration
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("compartments")] public required List<string> Compartments { get; init; }
    [JsonPropertyName("expires_at")] public required long ExpiresAt { get; init; }
    [JsonPropertyName("grant_kind")] public string? GrantKind { get; init; }
    [JsonPropertyName("max_ttl_secs")] public required ulong MaxTtlSecs { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("owner")] public required string Owner { get; init; }
    [JsonPropertyName("runbooks")] public required List<string> Runbooks { get; init; }
    [JsonPropertyName("scopes")] public required List<string> Scopes { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RemovalConfirmRequest
{
    [JsonPropertyName("removal_id")] public required string RemovalId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RemovalConfirmResponse
{
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RemovalRequestResponse
{
    [JsonPropertyName("expires_at")] public required string ExpiresAt { get; init; }
    [JsonPropertyName("removal_id")] public required string RemovalId { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReplicaMembership
{
    [JsonPropertyName("environment_id")] public required string EnvironmentId { get; init; }
    [JsonPropertyName("exceeds_configured")] public bool? ExceedsConfigured { get; init; }
    [JsonPropertyName("mcp_generation_policy_mismatch")] public bool? McpGenerationPolicyMismatch { get; init; }
    [JsonPropertyName("mcp_set_policy_mismatch")] public bool? McpSetPolicyMismatch { get; init; }
    [JsonPropertyName("mcp_tool_sets_file_mismatch")] public bool? McpToolSetsFileMismatch { get; init; }
    [JsonPropertyName("quota_configuration_mismatch")] public bool? QuotaConfigurationMismatch { get; init; }
    [JsonPropertyName("quota_setting_missing")] public List<string>? QuotaSettingMissing { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("replicas")] public required List<LiveReplica> Replicas { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("unconfirmed")] public List<LiveReplica>? Unconfirmed { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Report
{
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("rows")] public required List<ConsoleAction> Rows { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RetrievalRolloutDto
{
    [JsonPropertyName("generation")] public required long Generation { get; init; }
    [JsonPropertyName("prewarm_staged")] public required bool PrewarmStaged { get; init; }
    [JsonPropertyName("required_versions_policy")] public required string RequiredVersionsPolicy { get; init; }
    [JsonPropertyName("scope_id")] public required string ScopeId { get; init; }
    [JsonPropertyName("scope_kind")] public required string ScopeKind { get; init; }
    [JsonPropertyName("serving")] public required string Serving { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RetrievalRolloutSetRequest
{
    [JsonPropertyName("expected_generation")] public long? ExpectedGeneration { get; init; }
    [JsonPropertyName("prewarm_staged")] public bool? PrewarmStaged { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("required_versions_policy")] public string? RequiredVersionsPolicy { get; init; }
    [JsonPropertyName("scope_id")] public required string ScopeId { get; init; }
    [JsonPropertyName("scope_kind")] public required string ScopeKind { get; init; }
    [JsonPropertyName("serving")] public required string Serving { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReviewAction
{
    [JsonPropertyName("action")] public required string Action { get; init; }
    [JsonPropertyName("actor")] public required string Actor { get; init; }
    [JsonPropertyName("actor_kind")] public string? ActorKind { get; init; }
    [JsonPropertyName("asserted")] public required bool Asserted { get; init; }
    [JsonPropertyName("at")] public required string At { get; init; }
    [JsonPropertyName("author_kind")] public string? AuthorKind { get; init; }
    [JsonPropertyName("author_unknown")] public required bool AuthorUnknown { get; init; }
    [JsonPropertyName("decision")] public string? Decision { get; init; }
    [JsonPropertyName("expected_head")] public required long ExpectedHead { get; init; }
    [JsonPropertyName("head")] public required long Head { get; init; }
    [JsonPropertyName("issuer")] public string? Issuer { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("separation_checked")] public required bool SeparationChecked { get; init; }
    [JsonPropertyName("superseding_claim")] public string? SupersedingClaim { get; init; }
    [JsonPropertyName("vocabulary_revision")] public long? VocabularyRevision { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReviewChange
{
    [JsonPropertyName("action")] public required string Action { get; init; }
    [JsonPropertyName("decision")] public string? Decision { get; init; }
    [JsonPropertyName("expected_head")] public required long ExpectedHead { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("superseding_claim")] public string? SupersedingClaim { get; init; }
    [JsonPropertyName("vocabulary_revision")] public long? VocabularyRevision { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReviewDetail
{
    [JsonPropertyName("history")] public required List<ReviewAction> History { get; init; }
    [JsonPropertyName("item")] public required ReviewItem Item { get; init; }
    [JsonPropertyName("next_before")] public long? NextBefore { get; init; }
    [JsonPropertyName("subject")] public required JsonElement Subject { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReviewItem
{
    [JsonPropertyName("assignee")] public string? Assignee { get; init; }
    [JsonPropertyName("author")] public string? Author { get; init; }
    [JsonPropertyName("author_kind")] public required string AuthorKind { get; init; }
    [JsonPropertyName("author_unknown")] public required bool AuthorUnknown { get; init; }
    [JsonPropertyName("collections")] public required List<string> Collections { get; init; }
    [JsonPropertyName("ended_by")] public string? EndedBy { get; init; }
    [JsonPropertyName("head")] public required long Head { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("kind")] public required string Kind { get; init; }
    [JsonPropertyName("separation_checked")] public required bool SeparationChecked { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("version_id")] public string? VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ReviewPage
{
    [JsonPropertyName("items")] public required List<ReviewItem> Items { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RevokeTokenResponse
{
    [JsonPropertyName("jti")] public required string Jti { get; init; }
    [JsonPropertyName("revocation_check_enabled")] public required bool RevocationCheckEnabled { get; init; }
    [JsonPropertyName("revoked")] public required bool Revoked { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunStatusResponse
{
    [JsonPropertyName("run_id")] public required string RunId { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("steps")] public required List<RunbookStepDto> Steps { get; init; }
    [JsonPropertyName("version_id")] public string? VersionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbookCollectionDto
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("active_index")] public string? ActiveIndex { get; init; }
    [JsonPropertyName("collection_id")] public string? CollectionId { get; init; }
    [JsonPropertyName("compartments")] public required List<string> Compartments { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("shape_ref")] public required string ShapeRef { get; init; }
    [JsonPropertyName("source_count")] public required long SourceCount { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbookInfoResponse
{
    [JsonPropertyName("collections")] public required List<RunbookCollectionDto> Collections { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("has_completion")] public required bool HasCompletion { get; init; }
    [JsonPropertyName("models")] public JsonElement? Models { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("retrieval")] public required JsonElement Retrieval { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("version")] public required uint Version { get; init; }
    [JsonPropertyName("versions")] public required List<string> Versions { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbookReportResponse
{
    [JsonPropertyName("runs")] public required List<RunbookRunsRow> Runs { get; init; }
    [JsonPropertyName("steps")] public required List<RunbookStepsRow> Steps { get; init; }
    [JsonPropertyName("window")] public required string Window { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbookRunResponse
{
    [JsonPropertyName("run_id")] public required string RunId { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbookRunsRow
{
    [JsonPropertyName("avg_wall_ms")] public double? AvgWallMs { get; init; }
    [JsonPropertyName("runs")] public required long Runs { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbookStepDto
{
    [JsonPropertyName("detail")] public JsonElement? Detail { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("ordinal")] public required uint Ordinal { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbookStepsRow
{
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("steps")] public required long Steps { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbookSummaryDto
{
    [JsonPropertyName("collections")] public required List<RunbookCollectionDto> Collections { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("min_access_level")] public required int MinAccessLevel { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("version")] public required uint Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record RunbooksResponse
{
    [JsonPropertyName("runbooks")] public required List<RunbookSummaryDto> Runbooks { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Sampling
{
    [JsonPropertyName("balance_document_types")] public bool? BalanceDocumentTypes { get; init; }
    [JsonPropertyName("characters_per_document")] public ulong? CharactersPerDocument { get; init; }
    [JsonPropertyName("document_count")] public ulong? DocumentCount { get; init; }
    [JsonPropertyName("media_types")] public List<string>? MediaTypes { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ScaleReport
{
    [JsonPropertyName("admission")] public required List<AdmissionPoolUsage> Admission { get; init; }
    [JsonPropertyName("build_queue")] public required BuildQueueReport BuildQueue { get; init; }
    [JsonPropertyName("builder_enabled")] public required bool BuilderEnabled { get; init; }
    [JsonPropertyName("db_pool")] public DbPoolUsage? DbPool { get; init; }
    [JsonPropertyName("instance_id")] public required string InstanceId { get; init; }
    [JsonPropertyName("memory")] public required MemoryPlan Memory { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("observed_replicas")] public uint? ObservedReplicas { get; init; }
    [JsonPropertyName("replica_count")] public required uint ReplicaCount { get; init; }
    [JsonPropertyName("replica_membership")] public required ReplicaMembership ReplicaMembership { get; init; }
    [JsonPropertyName("search_servers")] public SearchServersReport? SearchServers { get; init; }
    [JsonPropertyName("sizing")] public Sizing? Sizing { get; init; }
    [JsonPropertyName("version")] public required string Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SealEvidenceRequest
{
    [JsonPropertyName("bytes_base64")] public string? BytesBase64 { get; init; }
    [JsonPropertyName("manifest")] public required JsonElement Manifest { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SealEvidenceResponse
{
    [JsonPropertyName("created")] public required bool Created { get; init; }
    [JsonPropertyName("evidence_id")] public required string EvidenceId { get; init; }
    [JsonPropertyName("grant")] public EvidenceGrantDto? Grant { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchExecutionDto
{
    [JsonPropertyName("engine")] public required string Engine { get; init; }
    [JsonPropertyName("legs")] public required List<SearchLegDto> Legs { get; init; }
    [JsonPropertyName("lexical_domain")] public required string LexicalDomain { get; init; }
    [JsonPropertyName("stages")] public List<SearchStageDto>? Stages { get; init; }
    [JsonPropertyName("version")] public required uint Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchGroup
{
    [JsonPropertyName("bytes")] public required long Bytes { get; init; }
    [JsonPropertyName("free_disk_bytes")] public long? FreeDiskBytes { get; init; }
    [JsonPropertyName("largest_part_bytes")] public long? LargestPartBytes { get; init; }
    [JsonPropertyName("listed")] public required uint Listed { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("ready")] public required uint Ready { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchGroupList
{
    [JsonPropertyName("complete")] public required bool Complete { get; init; }
    [JsonPropertyName("digest")] public required string Digest { get; init; }
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchHitDto
{
    [JsonPropertyName("chunk_id")] public required string ChunkId { get; init; }
    [JsonPropertyName("lexical_rank")] public uint? LexicalRank { get; init; }
    [JsonPropertyName("lexical_score")] public double? LexicalScore { get; init; }
    [JsonPropertyName("metadata")] public JsonElement? Metadata { get; init; }
    [JsonPropertyName("score")] public required double Score { get; init; }
    [JsonPropertyName("source_content_hash")] public required string SourceContentHash { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonPropertyName("source_path")] public required string SourcePath { get; init; }
    [JsonPropertyName("text")] public required string Text { get; init; }
    [JsonPropertyName("vector_distance")] public double? VectorDistance { get; init; }
    [JsonPropertyName("vector_rank")] public uint? VectorRank { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchLegDto
{
    [JsonPropertyName("candidate_limit")] public ulong? CandidateLimit { get; init; }
    [JsonPropertyName("exhausted")] public bool? Exhausted { get; init; }
    [JsonPropertyName("fetched")] public ulong? Fetched { get; init; }
    [JsonPropertyName("leg")] public required string Leg { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchRequest
{
    [JsonPropertyName("disclose_execution")] public bool? DiscloseExecution { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonPropertyName("index_version")] public string? IndexVersion { get; init; }
    [JsonPropertyName("query")] public string? Query { get; init; }
    [JsonPropertyName("shape_ref")] public string? ShapeRef { get; init; }
    [JsonPropertyName("top_k")] public uint? TopK { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchResponse
{
    [JsonPropertyName("envelope")] public required ProvenanceEnvelopeDto Envelope { get; init; }
    [JsonPropertyName("hits")] public required List<SearchHitDto> Hits { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchServersReport
{
    [JsonPropertyName("groups")] public required List<SearchGroup> Groups { get; init; }
    [JsonPropertyName("listed")] public uint? Listed { get; init; }
    [JsonPropertyName("lists")] public required List<SearchGroupList> Lists { get; init; }
    [JsonPropertyName("live")] public required List<LiveSearchServer> Live { get; init; }
    [JsonPropertyName("status")] public required string Status { get; init; }
    [JsonPropertyName("waiting")] public required List<WaitingVersion> Waiting { get; init; }
    [JsonPropertyName("warnings")] public required List<string> Warnings { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SearchStageDto
{
    [JsonPropertyName("applied")] public required bool Applied { get; init; }
    [JsonPropertyName("collection")] public string? Collection { get; init; }
    [JsonPropertyName("fallback")] public string? Fallback { get; init; }
    [JsonPropertyName("identity")] public string? Identity { get; init; }
    [JsonPropertyName("policy")] public required string Policy { get; init; }
    [JsonPropertyName("policy_revision")] public required ulong PolicyRevision { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("scored")] public ulong? Scored { get; init; }
    [JsonPropertyName("stage")] public required string Stage { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SectionDto
{
    [JsonPropertyName("body")] public required string Body { get; init; }
    [JsonPropertyName("title")] public required string Title { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ServedModel
{
    [JsonPropertyName("dimensions")] public ulong? Dimensions { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("retrieval_model")] public bool? RetrievalModel { get; init; }
    [JsonPropertyName("stage")] public string? Stage { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SessionHoldList
{
    [JsonPropertyName("holds")] public required List<SessionHoldRecord> Holds { get; init; }
    [JsonPropertyName("next")] public string? Next { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SessionHoldRecord
{
    [JsonPropertyName("end_reason")] public string? EndReason { get; init; }
    [JsonPropertyName("ended_at")] public string? EndedAt { get; init; }
    [JsonPropertyName("ended_by")] public string? EndedBy { get; init; }
    [JsonPropertyName("reason")] public required string Reason { get; init; }
    [JsonPropertyName("session_id")] public required string SessionId { get; init; }
    [JsonPropertyName("set_at")] public required string SetAt { get; init; }
    [JsonPropertyName("set_by")] public required string SetBy { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SessionHoldRequest
{
    [JsonPropertyName("action")] public required string Action { get; init; }
    [JsonPropertyName("reason")] public required string Reason { get; init; }
    [JsonPropertyName("session_id")] public required string SessionId { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SessionResponse
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("compartments")] public required List<string> Compartments { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("runbook_ref")] public required string RunbookRef { get; init; }
    [JsonPropertyName("session_id")] public required string SessionId { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonPropertyName("turns")] public required List<SessionTurnDto> Turns { get; init; }
    [JsonPropertyName("uid")] public required string Uid { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SessionTurnDto
{
    [JsonPropertyName("collections_searched")] public required List<string> CollectionsSearched { get; init; }
    [JsonPropertyName("completion")] public JsonElement? Completion { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("envelope")] public required JsonElement Envelope { get; init; }
    [JsonPropertyName("hits")] public required JsonElement Hits { get; init; }
    [JsonPropertyName("ordinal")] public required uint Ordinal { get; init; }
    [JsonPropertyName("query")] public required string Query { get; init; }
    [JsonPropertyName("skipped")] public List<SkippedCollectionDto>? Skipped { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SessionsBucket
{
    [JsonPropertyName("active_uids")] public required long ActiveUids { get; init; }
    [JsonPropertyName("bucket")] public required string Bucket { get; init; }
    [JsonPropertyName("sessions_opened")] public required long SessionsOpened { get; init; }
    [JsonPropertyName("turns")] public required long Turns { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SessionsReportResponse
{
    [JsonPropertyName("bucket_seconds")] public required long BucketSeconds { get; init; }
    [JsonPropertyName("buckets")] public required List<SessionsBucket> Buckets { get; init; }
    [JsonPropertyName("window")] public required string Window { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Sizing
{
    [JsonPropertyName("database")] public ConnectionPlan? Database { get; init; }
    [JsonPropertyName("processors")] public required uint Processors { get; init; }
    [JsonPropertyName("requests_per_plane")] public required ulong RequestsPerPlane { get; init; }
    [JsonPropertyName("requests_source")] public required string RequestsSource { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SkippedCollectionDto
{
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("reason")] public required string Reason { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SourceInfoDto
{
    [JsonPropertyName("blob_uri")] public string? BlobUri { get; init; }
    [JsonPropertyName("bytes_len")] public required ulong BytesLen { get; init; }
    [JsonPropertyName("content_hash")] public required string ContentHash { get; init; }
    [JsonPropertyName("created_at")] public required string CreatedAt { get; init; }
    [JsonPropertyName("document_date")] public string? DocumentDate { get; init; }
    [JsonPropertyName("extraction_method")] public string? ExtractionMethod { get; init; }
    [JsonPropertyName("extraction_status")] public string? ExtractionStatus { get; init; }
    [JsonPropertyName("filename")] public required string Filename { get; init; }
    [JsonPropertyName("media_type")] public required string MediaType { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonPropertyName("storage_backend")] public required string StorageBackend { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SourceReference
{
    [JsonPropertyName("chunk_id")] public required string ChunkId { get; init; }
    [JsonPropertyName("collection_id")] public required string CollectionId { get; init; }
    [JsonPropertyName("collection_name")] public required string CollectionName { get; init; }
    [JsonPropertyName("id")] public required string Id { get; init; }
    [JsonPropertyName("index_version")] public required string IndexVersion { get; init; }
    [JsonPropertyName("metadata")] public JsonElement? Metadata { get; init; }
    [JsonPropertyName("page")] public ulong? Page { get; init; }
    [JsonPropertyName("page_basis")] public string? PageBasis { get; init; }
    [JsonPropertyName("page_missing")] public string? PageMissing { get; init; }
    [JsonPropertyName("parent_collection_id")] public string? ParentCollectionId { get; init; }
    [JsonPropertyName("publication_id")] public string? PublicationId { get; init; }
    [JsonPropertyName("region")] public PageRegion? Region { get; init; }
    [JsonPropertyName("region_missing")] public string? RegionMissing { get; init; }
    [JsonPropertyName("regions")] public List<PageRegion>? Regions { get; init; }
    [JsonPropertyName("source_content_hash")] public required string SourceContentHash { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonPropertyName("source_path")] public required string SourcePath { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SourceRetentionList
{
    [JsonPropertyName("next")] public string? Next { get; init; }
    [JsonPropertyName("records")] public required List<SourceRetentionRecord> Records { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SourceRetentionRecord
{
    [JsonPropertyName("cleanup_blocked")] public string? CleanupBlocked { get; init; }
    [JsonPropertyName("cleanup_state")] public required string CleanupState { get; init; }
    [JsonPropertyName("denied")] public required bool Denied { get; init; }
    [JsonPropertyName("hold")] public required bool Hold { get; init; }
    [JsonPropertyName("path")] public required string Path { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonPropertyName("updated_at")] public required string UpdatedAt { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SourceRetentionRequest
{
    [JsonPropertyName("action")] public required string Action { get; init; }
    [JsonPropertyName("path")] public required string Path { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StandbyPlan
{
    [JsonPropertyName("planned_connections")] public required ulong PlannedConnections { get; init; }
    [JsonPropertyName("pool_connections")] public required uint PoolConnections { get; init; }
    [JsonPropertyName("update_connections")] public required ulong UpdateConnections { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StatementLimitsDto
{
    [JsonPropertyName("supported")] public required double Supported { get; init; }
    [JsonPropertyName("weak")] public required double Weak { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StatementResultDto
{
    [JsonPropertyName("end")] public required uint End { get; init; }
    [JsonPropertyName("limits")] public StatementLimitsDto? Limits { get; init; }
    [JsonPropertyName("model_revision")] public string? ModelRevision { get; init; }
    [JsonPropertyName("passages")] public required uint Passages { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("result")] public required string Result { get; init; }
    [JsonPropertyName("start")] public required uint Start { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StatementSupportDto
{
    [JsonPropertyName("mode")] public required string Mode { get; init; }
    [JsonPropertyName("not_checked")] public required uint NotChecked { get; init; }
    [JsonPropertyName("not_statement")] public required uint NotStatement { get; init; }
    [JsonPropertyName("refused")] public required bool Refused { get; init; }
    [JsonPropertyName("results")] public required List<StatementResultDto> Results { get; init; }
    [JsonPropertyName("supported")] public required uint Supported { get; init; }
    [JsonPropertyName("unsupported")] public required uint Unsupported { get; init; }
    [JsonPropertyName("weak")] public required uint Weak { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StatusCheckReadiness
{
    [JsonPropertyName("data")] public StatusCheckReadinessData? Data { get; init; }
    [JsonPropertyName("detail")] public string? Detail { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StatusCheckReadinessData
{
    [JsonPropertyName("stages")] public List<ReadyStage>? Stages { get; init; }
    [JsonPropertyName("version")] public string? Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StatusCheckServedModels
{
    [JsonPropertyName("data")] public StatusCheckServedModelsData? Data { get; init; }
    [JsonPropertyName("detail")] public string? Detail { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("state")] public required string State { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StatusCheckServedModelsData
{
    [JsonPropertyName("data")] public required List<ServedModel> Data { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record StoredFindingDto
{
    [JsonPropertyName("finding")] public required GateFindingDto Finding { get; init; }
    [JsonPropertyName("seq")] public required ulong Seq { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record SuggestionDto
{
    [JsonPropertyName("patch_hint")] public string? PatchHint { get; init; }
    [JsonPropertyName("rationale")] public required string Rationale { get; init; }
    [JsonPropertyName("title")] public required string Title { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TimeseriesBucket
{
    [JsonPropertyName("bucket")] public required string Bucket { get; init; }
    [JsonPropertyName("errors_4xx")] public required long Errors4xx { get; init; }
    [JsonPropertyName("errors_5xx")] public required long Errors5xx { get; init; }
    [JsonPropertyName("p50_latency_ms")] public double? P50LatencyMs { get; init; }
    [JsonPropertyName("p95_latency_ms")] public double? P95LatencyMs { get; init; }
    [JsonPropertyName("requests")] public required long Requests { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TimeseriesResponse
{
    [JsonPropertyName("bucket_seconds")] public required long BucketSeconds { get; init; }
    [JsonPropertyName("buckets")] public required List<TimeseriesBucket> Buckets { get; init; }
    [JsonPropertyName("plane")] public string? Plane { get; init; }
    [JsonPropertyName("window")] public required string Window { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TokenInfoDto
{
    [JsonPropertyName("access_level")] public required int AccessLevel { get; init; }
    [JsonPropertyName("compartments")] public required List<string> Compartments { get; init; }
    [JsonPropertyName("expires_at")] public required string ExpiresAt { get; init; }
    [JsonPropertyName("issued_at")] public required string IssuedAt { get; init; }
    [JsonPropertyName("issued_by")] public required string IssuedBy { get; init; }
    [JsonPropertyName("jti")] public required string Jti { get; init; }
    [JsonPropertyName("mcp_sets")] public List<string>? McpSets { get; init; }
    [JsonPropertyName("revoked_at")] public string? RevokedAt { get; init; }
    [JsonPropertyName("runbook_refs")] public List<string>? RunbookRefs { get; init; }
    [JsonPropertyName("scopes")] public required List<string> Scopes { get; init; }
    [JsonPropertyName("uid")] public required string Uid { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TokensResponse
{
    [JsonPropertyName("tokens")] public required List<TokenInfoDto> Tokens { get; init; }
    [JsonPropertyName("truncated")] public bool? Truncated { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TurnCompletionDto
{
    [JsonPropertyName("certification")] public CertificationDto? Certification { get; init; }
    [JsonPropertyName("input_tokens")] public required ulong InputTokens { get; init; }
    [JsonPropertyName("model")] public required string Model { get; init; }
    [JsonPropertyName("model_context")] public ModelContextDto? ModelContext { get; init; }
    [JsonPropertyName("multi_collection")] public MultiCollectionDto? MultiCollection { get; init; }
    [JsonPropertyName("output_tokens")] public required ulong OutputTokens { get; init; }
    [JsonPropertyName("provider")] public required string Provider { get; init; }
    [JsonPropertyName("statement_support")] public StatementSupportDto? StatementSupport { get; init; }
    [JsonPropertyName("text")] public required string Text { get; init; }
    [JsonPropertyName("verification")] public TurnVerificationDto? Verification { get; init; }
    [JsonPropertyName("was_override")] public required bool WasOverride { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TurnCoverageDto
{
    [JsonPropertyName("complete")] public required bool Complete { get; init; }
    [JsonPropertyName("members")] public required List<CollectionOutcomeDto> Members { get; init; }
    [JsonPropertyName("policy")] public required string Policy { get; init; }
    [JsonPropertyName("withheld_claims")] public required List<string> WithheldClaims { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TurnHitDto
{
    [JsonPropertyName("chunk_id")] public required string ChunkId { get; init; }
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("score")] public required double Score { get; init; }
    [JsonPropertyName("source_content_hash")] public required string SourceContentHash { get; init; }
    [JsonPropertyName("source_id")] public required string SourceId { get; init; }
    [JsonPropertyName("source_path")] public required string SourcePath { get; init; }
    [JsonPropertyName("text")] public required string Text { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TurnIndex
{
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("index_version")] public required string IndexVersion { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TurnProgressEvent
{
    [JsonPropertyName("attempt")] public uint? Attempt { get; init; }
    [JsonPropertyName("block")] public string? Block { get; init; }
    [JsonPropertyName("checks")] public List<string>? Checks { get; init; }
    [JsonPropertyName("collection")] public string? Collection { get; init; }
    [JsonPropertyName("collections")] public List<string>? Collections { get; init; }
    [JsonPropertyName("completeness_available")] public bool? CompletenessAvailable { get; init; }
    [JsonPropertyName("context_chars")] public uint? ContextChars { get; init; }
    [JsonPropertyName("disclosed_conflicts")] public uint? DisclosedConflicts { get; init; }
    [JsonPropertyName("elapsed_ms")] public ulong? ElapsedMs { get; init; }
    [JsonPropertyName("hits")] public uint? Hits { get; init; }
    [JsonPropertyName("input_tokens")] public ulong? InputTokens { get; init; }
    [JsonPropertyName("intent_explicit")] public bool? IntentExplicit { get; init; }
    [JsonPropertyName("intent_kind")] public string? IntentKind { get; init; }
    [JsonPropertyName("layer")] public string? Layer { get; init; }
    [JsonPropertyName("layers")] public List<string>? Layers { get; init; }
    [JsonPropertyName("layers_dropped")] public List<string>? LayersDropped { get; init; }
    [JsonPropertyName("layers_used")] public uint? LayersUsed { get; init; }
    [JsonPropertyName("model")] public string? Model { get; init; }
    [JsonPropertyName("outcome")] public string? Outcome { get; init; }
    [JsonPropertyName("output_tokens")] public ulong? OutputTokens { get; init; }
    [JsonPropertyName("probed")] public uint? Probed { get; init; }
    [JsonPropertyName("profile")] public string? Profile { get; init; }
    [JsonPropertyName("provider")] public string? Provider { get; init; }
    [JsonPropertyName("reason")] public string? Reason { get; init; }
    [JsonPropertyName("refusal_code")] public string? RefusalCode { get; init; }
    [JsonPropertyName("requirement")] public string? Requirement { get; init; }
    [JsonPropertyName("role")] public string? Role { get; init; }
    [JsonPropertyName("selected")] public uint? Selected { get; init; }
    [JsonPropertyName("skipped")] public bool? Skipped { get; init; }
    [JsonPropertyName("source")] public string? Source { get; init; }
    [JsonPropertyName("stage")] public required string Stage { get; init; }
    [JsonPropertyName("supports_completeness")] public bool? SupportsCompleteness { get; init; }
    [JsonPropertyName("terms")] public List<string>? Terms { get; init; }
    [JsonPropertyName("tier")] public string? Tier { get; init; }
    [JsonPropertyName("truncated")] public bool? Truncated { get; init; }
    [JsonPropertyName("violations")] public uint? Violations { get; init; }
    [JsonPropertyName("was_override")] public bool? WasOverride { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TurnRequest
{
    [JsonPropertyName("collection_availability")] public string? CollectionAvailability { get; init; }
    [JsonPropertyName("complete")] public bool? Complete { get; init; }
    [JsonPropertyName("decline_certified")] public bool? DeclineCertified { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonPropertyName("model_override")] public ModelOverrideDto? ModelOverride { get; init; }
    [JsonPropertyName("query")] public required string Query { get; init; }
    [JsonPropertyName("research_profile")] public string? ResearchProfile { get; init; }
    [JsonPropertyName("top_k")] public uint? TopK { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TurnResponse
{
    [JsonPropertyName("collections_searched")] public required List<string> CollectionsSearched { get; init; }
    [JsonPropertyName("completion")] public TurnCompletionDto? Completion { get; init; }
    [JsonPropertyName("envelopes")] public required List<CollectionEnvelopeDto> Envelopes { get; init; }
    [JsonPropertyName("hierarchy")] public EvidenceHierarchyDecisionDto? Hierarchy { get; init; }
    [JsonPropertyName("hits")] public required List<TurnHitDto> Hits { get; init; }
    [JsonPropertyName("ordinal")] public required uint Ordinal { get; init; }
    [JsonPropertyName("session_id")] public required string SessionId { get; init; }
    [JsonPropertyName("shortened_stages")] public List<string>? ShortenedStages { get; init; }
    [JsonPropertyName("skipped")] public List<string>? Skipped { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record TurnVerificationDto
{
    [JsonPropertyName("checks")] public required List<string> Checks { get; init; }
    [JsonPropertyName("first_pass_violations")] public required List<string> FirstPassViolations { get; init; }
    [JsonPropertyName("retries")] public required uint Retries { get; init; }
    [JsonPropertyName("violations")] public required List<string> Violations { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record UpdateAnswersRequest
{
    [JsonPropertyName("answers")] public required JsonElement Answers { get; init; }
    [JsonPropertyName("materialize")] public bool? Materialize { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Usage
{
    [JsonPropertyName("quota")] public required string Quota { get; init; }
    [JsonPropertyName("revision")] public required long Revision { get; init; }
    [JsonPropertyName("used")] public required long Used { get; init; }
    [JsonPropertyName("value")] public long? Value { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record UsageResponse
{
    [JsonPropertyName("from")] public string? From { get; init; }
    [JsonPropertyName("group_by")] public required string GroupBy { get; init; }
    [JsonPropertyName("next_cursor")] public string? NextCursor { get; init; }
    [JsonPropertyName("rows")] public required List<UsageRow> Rows { get; init; }
    [JsonPropertyName("to")] public string? To { get; init; }
    [JsonPropertyName("turns_complete_from")] public string? TurnsCompleteFrom { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record UsageRow
{
    [JsonPropertyName("avg_latency_ms")] public double? AvgLatencyMs { get; init; }
    [JsonPropertyName("certified_answers")] public long? CertifiedAnswers { get; init; }
    [JsonPropertyName("completion_input_tokens")] public required long CompletionInputTokens { get; init; }
    [JsonPropertyName("completion_input_tokens_exact")] public string? CompletionInputTokensExact { get; init; }
    [JsonPropertyName("completion_output_tokens")] public required long CompletionOutputTokens { get; init; }
    [JsonPropertyName("completion_output_tokens_exact")] public string? CompletionOutputTokensExact { get; init; }
    [JsonPropertyName("interactions")] public required long Interactions { get; init; }
    [JsonPropertyName("key")] public required string Key { get; init; }
    [JsonPropertyName("turns")] public required long Turns { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ValidateRunbookResponse
{
    [JsonPropertyName("findings")] public required List<ValidationFindingDto> Findings { get; init; }
    [JsonPropertyName("suggest_note")] public string? SuggestNote { get; init; }
    [JsonPropertyName("suggestions")] public List<SuggestionDto>? Suggestions { get; init; }
    [JsonPropertyName("valid")] public required bool Valid { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record ValidationFindingDto
{
    [JsonPropertyName("code")] public required string Code { get; init; }
    [JsonPropertyName("message")] public required string Message { get; init; }
    [JsonPropertyName("path")] public required string Path { get; init; }
    [JsonPropertyName("severity")] public required string Severity { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VersionInfo
{
    [JsonPropertyName("name")] public required string Name { get; init; }
    [JsonPropertyName("planes")] public required JsonElement Planes { get; init; }
    [JsonPropertyName("version")] public required string Version { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record Vocabulary
{
    [JsonPropertyName("auto_generate")] public bool? AutoGenerate { get; init; }
    [JsonPropertyName("corpus_fingerprint")] public string? CorpusFingerprint { get; init; }
    [JsonPropertyName("enabled")] public bool? Enabled { get; init; }
    [JsonPropertyName("groups")] public List<List<string>>? Groups { get; init; }
    [JsonPropertyName("origin")] public string? Origin { get; init; }
    [JsonPropertyName("revision")] public long? Revision { get; init; }
    [JsonPropertyName("sampled_sources")] public List<string>? SampledSources { get; init; }
    [JsonPropertyName("sampling")] public Sampling? Sampling { get; init; }
    [JsonPropertyName("status")] public string? Status { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VocabularyPatch
{
    [JsonPropertyName("auto_generate")] public bool? AutoGenerate { get; init; }
    [JsonPropertyName("enabled")] public bool? Enabled { get; init; }
    [JsonPropertyName("group_offset")] public ulong? GroupOffset { get; init; }
    [JsonPropertyName("group_remove_count")] public ulong? GroupRemoveCount { get; init; }
    [JsonPropertyName("groups")] public List<List<string>>? Groups { get; init; }
    [JsonPropertyName("revision")] public required long Revision { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VocabularyProposal
{
    [JsonPropertyName("collection_id")] public required string CollectionId { get; init; }
    [JsonPropertyName("groups")] public required List<List<string>> Groups { get; init; }
    [JsonPropertyName("link")] public RecordLink? Link { get; init; }
    [JsonPropertyName("reason")] public required string Reason { get; init; }
    [JsonPropertyName("revision")] public required long Revision { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VocabularyRefresh
{
    [JsonPropertyName("revision")] public required long Revision { get; init; }
    [JsonPropertyName("source_ids")] public List<string>? SourceIds { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VocabularyRevision
{
    [JsonPropertyName("revision")] public required long Revision { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VocabularySearchRequest
{
    [JsonPropertyName("collection")] public required string Collection { get; init; }
    [JsonPropertyName("disclose_execution")] public bool? DiscloseExecution { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonPropertyName("index_version")] public string? IndexVersion { get; init; }
    [JsonPropertyName("query")] public required string Query { get; init; }
    [JsonPropertyName("top_k")] public uint? TopK { get; init; }
    [JsonPropertyName("vocabulary_collection")] public string? VocabularyCollection { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VocabularySearchResponse
{
    [JsonPropertyName("documents_without_metadata_left_out")] public bool? DocumentsWithoutMetadataLeftOut { get; init; }
    [JsonPropertyName("envelope")] public required ProvenanceEnvelopeDto Envelope { get; init; }
    [JsonPropertyName("execution")] public SearchExecutionDto? Execution { get; init; }
    [JsonPropertyName("expanded_query")] public required string ExpandedQuery { get; init; }
    [JsonPropertyName("filter")] public JsonElement? Filter { get; init; }
    [JsonPropertyName("hits")] public required List<SearchHitDto> Hits { get; init; }
    [JsonPropertyName("shortened_stages")] public List<string>? ShortenedStages { get; init; }
    [JsonPropertyName("vocabulary_revision")] public required long VocabularyRevision { get; init; }
    [JsonPropertyName("vocabulary_truncated")] public bool? VocabularyTruncated { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VocabularySettings
{
    [JsonPropertyName("auto_generate")] public bool? AutoGenerate { get; init; }
    [JsonPropertyName("max_groups")] public ulong? MaxGroups { get; init; }
    [JsonPropertyName("provider")] public string? Provider { get; init; }
    [JsonPropertyName("revision")] public long? Revision { get; init; }
    [JsonPropertyName("sampling")] public Sampling? Sampling { get; init; }
    [JsonPropertyName("tier")] public string? Tier { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record VocabularyUpdate
{
    [JsonPropertyName("auto_generate")] public bool? AutoGenerate { get; init; }
    [JsonPropertyName("enabled")] public required bool Enabled { get; init; }
    [JsonPropertyName("groups")] public required List<List<string>> Groups { get; init; }
    [JsonPropertyName("revision")] public required long Revision { get; init; }
    [JsonPropertyName("sampling")] public Sampling? Sampling { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record WaitingVersion
{
    [JsonPropertyName("activates")] public required bool Activates { get; init; }
    [JsonPropertyName("ended_because")] public string? EndedBecause { get; init; }
    [JsonPropertyName("index_version_id")] public required string IndexVersionId { get; init; }
    [JsonPropertyName("scope_id")] public required string ScopeId { get; init; }
    [JsonPropertyName("scope_kind")] public required string ScopeKind { get; init; }
    [JsonPropertyName("seconds")] public required double Seconds { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record WithdrawAnswer
{
    [JsonPropertyName("reason")] public required string Reason { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

public sealed record WorkloadBinding
{
    [JsonPropertyName("authorized_party")] public string? AuthorizedParty { get; init; }
    [JsonPropertyName("expires_at")] public required long ExpiresAt { get; init; }
    [JsonPropertyName("issuer")] public required string Issuer { get; init; }
    [JsonPropertyName("stable_id")] public required string StableId { get; init; }
    [JsonPropertyName("subject")] public required string Subject { get; init; }
    [JsonExtensionData] public Dictionary<string, JsonElement>? AdditionalFields { get; set; }
}

[JsonSourceGenerationOptions(DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull, GenerationMode = JsonSourceGenerationMode.Metadata)]
[JsonSerializable(typeof(AccessModelRoute))]
[JsonSerializable(typeof(Action))]
[JsonSerializable(typeof(AdmissionPoolUsage))]
[JsonSerializable(typeof(AnchorDto))]
[JsonSerializable(typeof(AnchorsResponse))]
[JsonSerializable(typeof(AnswerCitation))]
[JsonSerializable(typeof(AnswerContent))]
[JsonSerializable(typeof(AnswerFeedback))]
[JsonSerializable(typeof(AnswerPage))]
[JsonSerializable(typeof(AnswerRequest))]
[JsonSerializable(typeof(AnswerResponse))]
[JsonSerializable(typeof(AnswerReview))]
[JsonSerializable(typeof(AnswerSource))]
[JsonSerializable(typeof(AppendEventsRequest))]
[JsonSerializable(typeof(AppendEventsResponse))]
[JsonSerializable(typeof(ApplicationCommand))]
[JsonSerializable(typeof(ApplicationExchange))]
[JsonSerializable(typeof(AppliedDocDto))]
[JsonSerializable(typeof(ApplyChronologyRulesResponse))]
[JsonSerializable(typeof(ApplyDraftResponse))]
[JsonSerializable(typeof(ApplyProviderConfigResponse))]
[JsonSerializable(typeof(ApplyRunbookResponse))]
[JsonSerializable(typeof(ApplyShapeResponse))]
[JsonSerializable(typeof(AssistDraftRequest))]
[JsonSerializable(typeof(AssistDraftResponse))]
[JsonSerializable(typeof(AttributedStatementDto))]
[JsonSerializable(typeof(AuditEntryDto))]
[JsonSerializable(typeof(AuditResponse))]
[JsonSerializable(typeof(BudgetAdjustment))]
[JsonSerializable(typeof(BudgetCorrection))]
[JsonSerializable(typeof(BudgetEvidence))]
[JsonSerializable(typeof(BudgetReportResponse))]
[JsonSerializable(typeof(BudgetRow))]
[JsonSerializable(typeof(BudgetUsage))]
[JsonSerializable(typeof(BudgetUsageReport))]
[JsonSerializable(typeof(BuildQueueBacklog))]
[JsonSerializable(typeof(BuildQueueReport))]
[JsonSerializable(typeof(BulkChunkRequest))]
[JsonSerializable(typeof(BulkChunkResponse))]
[JsonSerializable(typeof(BulkCompleteResponse))]
[JsonSerializable(typeof(BulkFileErrorDto))]
[JsonSerializable(typeof(BulkManifestEntry))]
[JsonSerializable(typeof(BulkManifestProgress))]
[JsonSerializable(typeof(BulkManifestRequest))]
[JsonSerializable(typeof(BulkNeededPage))]
[JsonSerializable(typeof(BulkOpenRequest))]
[JsonSerializable(typeof(BulkOpenResponse))]
[JsonSerializable(typeof(BulkPartRequest))]
[JsonSerializable(typeof(BulkStatusResponse))]
[JsonSerializable(typeof(BundleToolDto))]
[JsonSerializable(typeof(BundleValidationDto))]
[JsonSerializable(typeof(CacheUse))]
[JsonSerializable(typeof(CapabilityObservation))]
[JsonSerializable(typeof(CapabilityReport))]
[JsonSerializable(typeof(CertificationDto))]
[JsonSerializable(typeof(CertifiedSetting))]
[JsonSerializable(typeof(CertifyAnswer))]
[JsonSerializable(typeof(CitationIdentity))]
[JsonSerializable(typeof(ClaimDto))]
[JsonSerializable(typeof(ClaimOriginDto))]
[JsonSerializable(typeof(CollectionCitationDto))]
[JsonSerializable(typeof(CollectionConflictDto))]
[JsonSerializable(typeof(CollectionDto))]
[JsonSerializable(typeof(CollectionEnvelopeDto))]
[JsonSerializable(typeof(CollectionGovernance))]
[JsonSerializable(typeof(CollectionIndexActivateRequest))]
[JsonSerializable(typeof(CollectionIndexActivateResponse))]
[JsonSerializable(typeof(CollectionInferenceDto))]
[JsonSerializable(typeof(CollectionOutcomeDto))]
[JsonSerializable(typeof(CollectionQuery))]
[JsonSerializable(typeof(CollectionQueryResponse))]
[JsonSerializable(typeof(CollectionsResponse))]
[JsonSerializable(typeof(CommandRecoveryPolicy))]
[JsonSerializable(typeof(CommandRecoveryReceipt))]
[JsonSerializable(typeof(CommitEvidenceResponse))]
[JsonSerializable(typeof(CompleteRequest))]
[JsonSerializable(typeof(CompleteResponse))]
[JsonSerializable(typeof(ComponentVersions))]
[JsonSerializable(typeof(ComposedContextDto))]
[JsonSerializable(typeof(ConflictSideDto))]
[JsonSerializable(typeof(ConnectionPlan))]
[JsonSerializable(typeof(ConnectionUse))]
[JsonSerializable(typeof(ConsoleAction))]
[JsonSerializable(typeof(CostResponse))]
[JsonSerializable(typeof(CostRow))]
[JsonSerializable(typeof(CounterDto))]
[JsonSerializable(typeof(CountersResponse))]
[JsonSerializable(typeof(CoveredTurnResponse))]
[JsonSerializable(typeof(CreateCollectionRequest))]
[JsonSerializable(typeof(CreateDraftRequest))]
[JsonSerializable(typeof(CreateSessionResponse))]
[JsonSerializable(typeof(CreateVersionRequest))]
[JsonSerializable(typeof(CreateVersionResponse))]
[JsonSerializable(typeof(CurationPage))]
[JsonSerializable(typeof(CurationRecord))]
[JsonSerializable(typeof(DbPoolUsage))]
[JsonSerializable(typeof(DigestDto))]
[JsonSerializable(typeof(DigestsResponse))]
[JsonSerializable(typeof(DisclosedSearchResponse))]
[JsonSerializable(typeof(DocumentFindingsDto))]
[JsonSerializable(typeof(DocumentRelation))]
[JsonSerializable(typeof(DraftDeleteResponse))]
[JsonSerializable(typeof(DraftDocumentDto))]
[JsonSerializable(typeof(DraftResponse))]
[JsonSerializable(typeof(DraftSummaryDto))]
[JsonSerializable(typeof(DraftValidationResponse))]
[JsonSerializable(typeof(DraftsResponse))]
[JsonSerializable(typeof(EmbedRequest))]
[JsonSerializable(typeof(EmbedResponse))]
[JsonSerializable(typeof(EndpointReport))]
[JsonSerializable(typeof(EndpointRow))]
[JsonSerializable(typeof(EndpointsResponse))]
[JsonSerializable(typeof(Evaluation))]
[JsonSerializable(typeof(EvaluationList))]
[JsonSerializable(typeof(EvaluationResult))]
[JsonSerializable(typeof(EvidenceAccessDto))]
[JsonSerializable(typeof(EvidenceAccessesResponse))]
[JsonSerializable(typeof(EvidenceGrantDto))]
[JsonSerializable(typeof(EvidenceHierarchyDecisionDto))]
[JsonSerializable(typeof(EvidenceLayerStatsDto))]
[JsonSerializable(typeof(EvidenceReportResponse))]
[JsonSerializable(typeof(EvidenceRowsResponse))]
[JsonSerializable(typeof(ExportDraftResponse))]
[JsonSerializable(typeof(FactsResponse))]
[JsonSerializable(typeof(FeedbackSnapshot))]
[JsonSerializable(typeof(FindingsResponse))]
[JsonSerializable(typeof(FulfillPromiseResponse))]
[JsonSerializable(typeof(GateFindingDto))]
[JsonSerializable(typeof(GetClaimResponse))]
[JsonSerializable(typeof(GrantCommand))]
[JsonSerializable(typeof(GrantRequest))]
[JsonSerializable(typeof(HeadResponse))]
[JsonSerializable(typeof(HealthAiCheck))]
[JsonSerializable(typeof(HealthAiResponse))]
[JsonSerializable(typeof(IndexArtifactBackfillRequest))]
[JsonSerializable(typeof(IndexArtifactBackfillResponse))]
[JsonSerializable(typeof(IndexArtifactBackfillVersionDto))]
[JsonSerializable(typeof(IndexArtifactBindRequest))]
[JsonSerializable(typeof(IndexArtifactBindingDto))]
[JsonSerializable(typeof(IndexArtifactBuildDto))]
[JsonSerializable(typeof(IndexArtifactDto))]
[JsonSerializable(typeof(IndexArtifactPromoteRequest))]
[JsonSerializable(typeof(IndexArtifactStatusDto))]
[JsonSerializable(typeof(IndexArtifactVerifyDto))]
[JsonSerializable(typeof(IndexArtifactVerifyResponse))]
[JsonSerializable(typeof(IndexBuildJobDto))]
[JsonSerializable(typeof(IndexBuildJobEventDto))]
[JsonSerializable(typeof(IndexBuildJobEventsResponse))]
[JsonSerializable(typeof(IndexBuildJobListResponse))]
[JsonSerializable(typeof(IndexBuildJobProgressDto))]
[JsonSerializable(typeof(IndexBuildJobRequest))]
[JsonSerializable(typeof(IndexBuildJobVersionDto))]
[JsonSerializable(typeof(IndexBuildJobVersionsResponse))]
[JsonSerializable(typeof(IndexStatusResponse))]
[JsonSerializable(typeof(InferenceBindingRequest))]
[JsonSerializable(typeof(InferenceEmbeddingSettings))]
[JsonSerializable(typeof(InferencePlacementRequirement))]
[JsonSerializable(typeof(InferenceProbeCheckDto))]
[JsonSerializable(typeof(InferenceProbeResponse))]
[JsonSerializable(typeof(InferenceReportResponse))]
[JsonSerializable(typeof(InferenceRerankSettings))]
[JsonSerializable(typeof(InferenceRevisionRequest))]
[JsonSerializable(typeof(InferenceShadowSettings))]
[JsonSerializable(typeof(InferenceStageStatusDto))]
[JsonSerializable(typeof(InferenceStatusResponse))]
[JsonSerializable(typeof(InferenceUsageDto))]
[JsonSerializable(typeof(IngestBatchRequest))]
[JsonSerializable(typeof(IngestBatchResponse))]
[JsonSerializable(typeof(IngestFileRequest))]
[JsonSerializable(typeof(IngestResultDto))]
[JsonSerializable(typeof(InterviewQuestionDto))]
[JsonSerializable(typeof(InterviewSectionDto))]
[JsonSerializable(typeof(IssueTokenRequest))]
[JsonSerializable(typeof(IssueTokenResponse))]
[JsonSerializable(typeof(LayerOutcomeDto))]
[JsonSerializable(typeof(LegalHoldRequest))]
[JsonSerializable(typeof(LimitReport))]
[JsonSerializable(typeof(LimitRow))]
[JsonSerializable(typeof(LineageResponse))]
[JsonSerializable(typeof(LiveReplica))]
[JsonSerializable(typeof(LiveSearchServer))]
[JsonSerializable(typeof(LockAnchorRequest))]
[JsonSerializable(typeof(MatrixDataViewDto))]
[JsonSerializable(typeof(MatrixReportResponse))]
[JsonSerializable(typeof(MaxTokensBudgets))]
[JsonSerializable(typeof(MaxTokensResponse))]
[JsonSerializable(typeof(MemoryPlan))]
[JsonSerializable(typeof(ModelComparison))]
[JsonSerializable(typeof(ModelContextDto))]
[JsonSerializable(typeof(ModelOverrideDto))]
[JsonSerializable(typeof(MonetaryAttempt))]
[JsonSerializable(typeof(MonetaryCalculation))]
[JsonSerializable(typeof(MonetaryCoverage))]
[JsonSerializable(typeof(MonetaryObservation))]
[JsonSerializable(typeof(MonetaryPrice))]
[JsonSerializable(typeof(MonetaryPriceReceipt))]
[JsonSerializable(typeof(MonetaryRate))]
[JsonSerializable(typeof(MonetaryReport))]
[JsonSerializable(typeof(MonetaryUsage))]
[JsonSerializable(typeof(MultiCollectionDto))]
[JsonSerializable(typeof(NamedYamlDto))]
[JsonSerializable(typeof(OkResponse))]
[JsonSerializable(typeof(OpenPromiseRequest))]
[JsonSerializable(typeof(PageRegion))]
[JsonSerializable(typeof(PatternDetailResponse))]
[JsonSerializable(typeof(PatternSummaryDto))]
[JsonSerializable(typeof(PatternsResponse))]
[JsonSerializable(typeof(PostgresFeature))]
[JsonSerializable(typeof(Problem))]
[JsonSerializable(typeof(PromiseDto))]
[JsonSerializable(typeof(PromisesResponse))]
[JsonSerializable(typeof(ProposeClaimRequest))]
[JsonSerializable(typeof(ProposeClaimResponse))]
[JsonSerializable(typeof(ProvenanceEnvelopeDto))]
[JsonSerializable(typeof(ProviderDiagnosticsResponse))]
[JsonSerializable(typeof(ProviderHealthResponse))]
[JsonSerializable(typeof(ProviderListResponse))]
[JsonSerializable(typeof(ProviderModelsDto))]
[JsonSerializable(typeof(Publication))]
[JsonSerializable(typeof(PurgeEvidenceResponse))]
[JsonSerializable(typeof(PutSourceResponse))]
[JsonSerializable(typeof(QueryPolicy))]
[JsonSerializable(typeof(QuotaChange))]
[JsonSerializable(typeof(ReadExecutionDto))]
[JsonSerializable(typeof(ReadyLimits))]
[JsonSerializable(typeof(ReadyStage))]
[JsonSerializable(typeof(RecordContent))]
[JsonSerializable(typeof(RecordCountsRequest))]
[JsonSerializable(typeof(RecordFindingsRequest))]
[JsonSerializable(typeof(RecordFindingsResponse))]
[JsonSerializable(typeof(RecordIngestRequest))]
[JsonSerializable(typeof(RecordIngestResponse))]
[JsonSerializable(typeof(RecordLink))]
[JsonSerializable(typeof(Registration))]
[JsonSerializable(typeof(RemovalConfirmRequest))]
[JsonSerializable(typeof(RemovalConfirmResponse))]
[JsonSerializable(typeof(RemovalRequestResponse))]
[JsonSerializable(typeof(ReplicaMembership))]
[JsonSerializable(typeof(Report))]
[JsonSerializable(typeof(RetrievalRolloutDto))]
[JsonSerializable(typeof(RetrievalRolloutSetRequest))]
[JsonSerializable(typeof(ReviewAction))]
[JsonSerializable(typeof(ReviewChange))]
[JsonSerializable(typeof(ReviewDetail))]
[JsonSerializable(typeof(ReviewItem))]
[JsonSerializable(typeof(ReviewPage))]
[JsonSerializable(typeof(RevokeTokenResponse))]
[JsonSerializable(typeof(RunStatusResponse))]
[JsonSerializable(typeof(RunbookCollectionDto))]
[JsonSerializable(typeof(RunbookInfoResponse))]
[JsonSerializable(typeof(RunbookReportResponse))]
[JsonSerializable(typeof(RunbookRunResponse))]
[JsonSerializable(typeof(RunbookRunsRow))]
[JsonSerializable(typeof(RunbookStepDto))]
[JsonSerializable(typeof(RunbookStepsRow))]
[JsonSerializable(typeof(RunbookSummaryDto))]
[JsonSerializable(typeof(RunbooksResponse))]
[JsonSerializable(typeof(Sampling))]
[JsonSerializable(typeof(ScaleReport))]
[JsonSerializable(typeof(SealEvidenceRequest))]
[JsonSerializable(typeof(SealEvidenceResponse))]
[JsonSerializable(typeof(SearchExecutionDto))]
[JsonSerializable(typeof(SearchGroup))]
[JsonSerializable(typeof(SearchGroupList))]
[JsonSerializable(typeof(SearchHitDto))]
[JsonSerializable(typeof(SearchLegDto))]
[JsonSerializable(typeof(SearchRequest))]
[JsonSerializable(typeof(SearchResponse))]
[JsonSerializable(typeof(SearchServersReport))]
[JsonSerializable(typeof(SearchStageDto))]
[JsonSerializable(typeof(SectionDto))]
[JsonSerializable(typeof(ServedModel))]
[JsonSerializable(typeof(SessionHoldList))]
[JsonSerializable(typeof(SessionHoldRecord))]
[JsonSerializable(typeof(SessionHoldRequest))]
[JsonSerializable(typeof(SessionResponse))]
[JsonSerializable(typeof(SessionTurnDto))]
[JsonSerializable(typeof(SessionsBucket))]
[JsonSerializable(typeof(SessionsReportResponse))]
[JsonSerializable(typeof(Sizing))]
[JsonSerializable(typeof(SkippedCollectionDto))]
[JsonSerializable(typeof(SourceInfoDto))]
[JsonSerializable(typeof(SourceReference))]
[JsonSerializable(typeof(SourceRetentionList))]
[JsonSerializable(typeof(SourceRetentionRecord))]
[JsonSerializable(typeof(SourceRetentionRequest))]
[JsonSerializable(typeof(StandbyPlan))]
[JsonSerializable(typeof(StatementLimitsDto))]
[JsonSerializable(typeof(StatementResultDto))]
[JsonSerializable(typeof(StatementSupportDto))]
[JsonSerializable(typeof(StatusCheckReadiness))]
[JsonSerializable(typeof(StatusCheckReadinessData))]
[JsonSerializable(typeof(StatusCheckServedModels))]
[JsonSerializable(typeof(StatusCheckServedModelsData))]
[JsonSerializable(typeof(StoredFindingDto))]
[JsonSerializable(typeof(SuggestionDto))]
[JsonSerializable(typeof(TimeseriesBucket))]
[JsonSerializable(typeof(TimeseriesResponse))]
[JsonSerializable(typeof(TokenInfoDto))]
[JsonSerializable(typeof(TokensResponse))]
[JsonSerializable(typeof(TurnCompletionDto))]
[JsonSerializable(typeof(TurnCoverageDto))]
[JsonSerializable(typeof(TurnHitDto))]
[JsonSerializable(typeof(TurnIndex))]
[JsonSerializable(typeof(TurnProgressEvent))]
[JsonSerializable(typeof(TurnRequest))]
[JsonSerializable(typeof(TurnResponse))]
[JsonSerializable(typeof(TurnVerificationDto))]
[JsonSerializable(typeof(UpdateAnswersRequest))]
[JsonSerializable(typeof(Usage))]
[JsonSerializable(typeof(UsageResponse))]
[JsonSerializable(typeof(UsageRow))]
[JsonSerializable(typeof(ValidateRunbookResponse))]
[JsonSerializable(typeof(ValidationFindingDto))]
[JsonSerializable(typeof(VersionInfo))]
[JsonSerializable(typeof(Vocabulary))]
[JsonSerializable(typeof(VocabularyPatch))]
[JsonSerializable(typeof(VocabularyProposal))]
[JsonSerializable(typeof(VocabularyRefresh))]
[JsonSerializable(typeof(VocabularyRevision))]
[JsonSerializable(typeof(VocabularySearchRequest))]
[JsonSerializable(typeof(VocabularySearchResponse))]
[JsonSerializable(typeof(VocabularySettings))]
[JsonSerializable(typeof(VocabularyUpdate))]
[JsonSerializable(typeof(WaitingVersion))]
[JsonSerializable(typeof(WithdrawAnswer))]
[JsonSerializable(typeof(WorkloadBinding))]
public partial class OpenApiJsonContext : JsonSerializerContext { }
