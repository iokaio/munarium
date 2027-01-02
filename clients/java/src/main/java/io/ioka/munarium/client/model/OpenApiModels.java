// SPDX-License-Identifier: Apache-2.0
// Generated from OpenAPI by scripts/generate_client_models.py.
package io.ioka.munarium.client.model;

import com.fasterxml.jackson.annotation.JsonIgnoreProperties;
import com.fasterxml.jackson.annotation.JsonProperty;
import com.fasterxml.jackson.databind.JsonNode;
import java.math.BigInteger;
import java.util.List;
import java.util.Map;

public final class OpenApiModels {
    private OpenApiModels() {}

    private static void checkUnsigned(BigInteger value) {
        if (value != null && (value.signum() < 0 || value.bitLength() > 64)) {
            throw new IllegalArgumentException("Expected uint64");
        }
    }

    private static void checkUnsigned(Long value) {
        if (value != null && (value < 0 || value > 0xffff_ffffL)) {
            throw new IllegalArgumentException("Expected uint32");
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AccessModelRoute(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("enabled") Boolean enabled,
            @JsonProperty("max_context_characters") BigInteger maxContextCharacters,
            @JsonProperty("max_output_tokens") Long maxOutputTokens,
            @JsonProperty("provider") String provider,
            @JsonProperty("tier") String tier) {
        public AccessModelRoute {
            checkUnsigned(maxContextCharacters);
            checkUnsigned(maxOutputTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Action(
            @JsonProperty("action") String action,
            @JsonProperty("after") String after,
            @JsonProperty("jti") String jti,
            @JsonProperty("operation_id") String operationId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AdmissionPoolUsage(
            @JsonProperty("capacity") BigInteger capacity,
            @JsonProperty("in_use") BigInteger inUse,
            @JsonProperty("plane") String plane,
            @JsonProperty("pool") String pool) {
        public AdmissionPoolUsage {
            checkUnsigned(capacity);
            checkUnsigned(inUse);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnchorDto(
            @JsonProperty("detail_key") String detailKey,
            @JsonProperty("id") String id,
            @JsonProperty("locked_at_scope") String lockedAtScope,
            @JsonProperty("locked_value") String lockedValue,
            @JsonProperty("seq") BigInteger seq,
            @JsonProperty("status") String status,
            @JsonProperty("version_id") String versionId) {
        public AnchorDto {
            checkUnsigned(seq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnchorsResponse(
            @JsonProperty("anchors") List<AnchorDto> anchors) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnswerCitation(
            @JsonProperty("id") String id,
            @JsonProperty("quote") String quote) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnswerContent(
            @JsonProperty("answer") String answer,
            @JsonProperty("citations") List<AnswerCitation> citations,
            @JsonProperty("status") String status) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnswerFeedback(
            @JsonProperty("category") String category,
            @JsonProperty("link") RecordLink link,
            @JsonProperty("note") String note,
            @JsonProperty("ordinal") Integer ordinal,
            @JsonProperty("session_id") String sessionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnswerPage(
            @JsonProperty("items") List<AnswerReview> items,
            @JsonProperty("next_after") Long nextAfter) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnswerRequest(
            @JsonProperty("expected_model") String expectedModel,
            @JsonProperty("expected_provider") String expectedProvider,
            @JsonProperty("multi_collection") Boolean multiCollection,
            @JsonProperty("question") String question,
            @JsonProperty("sources") List<AnswerSource> sources) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnswerResponse(
            @JsonProperty("api_version") String apiVersion,
            @JsonProperty("content") AnswerContent content,
            @JsonProperty("input_tokens") BigInteger inputTokens,
            @JsonProperty("model") String model,
            @JsonProperty("model_context") ModelContextDto modelContext,
            @JsonProperty("multi_collection") MultiCollectionDto multiCollection,
            @JsonProperty("output_tokens") BigInteger outputTokens,
            @JsonProperty("provider") String provider,
            @JsonProperty("references") List<SourceReference> references) {
        public AnswerResponse {
            checkUnsigned(inputTokens);
            checkUnsigned(outputTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnswerReview(
            @JsonProperty("answer") JsonNode answer,
            @JsonProperty("author") String author,
            @JsonProperty("collections") List<String> collections,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("ended_at") String endedAt,
            @JsonProperty("history") List<JsonNode> history,
            @JsonProperty("id") Long id,
            @JsonProperty("question") String question,
            @JsonProperty("reason") String reason,
            @JsonProperty("reviewed_at") String reviewedAt,
            @JsonProperty("reviewer") String reviewer,
            @JsonProperty("state") String state,
            @JsonProperty("withdrawal") String withdrawal) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AnswerSource(
            @JsonProperty("collection") String collection,
            @JsonProperty("id") String id,
            @JsonProperty("index_version") String indexVersion,
            @JsonProperty("source_content_hash") String sourceContentHash,
            @JsonProperty("source_id") String sourceId,
            @JsonProperty("source_path") String sourcePath,
            @JsonProperty("text") String text) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AppendEventsRequest(
            @JsonProperty("candidate_text") String candidateText,
            @JsonProperty("claims") List<ProposeClaimRequest> claims,
            @JsonProperty("expected_head") BigInteger expectedHead) {
        public AppendEventsRequest {
            checkUnsigned(expectedHead);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AppendEventsResponse(
            @JsonProperty("claims") List<ClaimDto> claims,
            @JsonProperty("findings") List<GateFindingDto> findings,
            @JsonProperty("head_seq") BigInteger headSeq) {
        public AppendEventsResponse {
            checkUnsigned(headSeq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ApplicationCommand(
            @JsonProperty("action") String action,
            @JsonProperty("application_id") String applicationId,
            @JsonProperty("expires_at") Long expiresAt,
            @JsonProperty("jti") String jti,
            @JsonProperty("key_id") String keyId,
            @JsonProperty("operation_id") String operationId,
            @JsonProperty("registration") Registration registration,
            @JsonProperty("revision") Long revision,
            @JsonProperty("state") String state,
            @JsonProperty("workload") WorkloadBinding workload,
            @JsonProperty("workload_id") String workloadId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ApplicationExchange(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("application_id") String applicationId,
            @JsonProperty("compartments") List<String> compartments,
            @JsonProperty("grant") GrantRequest grant,
            @JsonProperty("operation_id") String operationId,
            @JsonProperty("runbooks") List<String> runbooks,
            @JsonProperty("scopes") List<String> scopes,
            @JsonProperty("tenant") String tenant,
            @JsonProperty("ttl_secs") BigInteger ttlSecs) {
        public ApplicationExchange {
            checkUnsigned(ttlSecs);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AppliedDocDto(
            @JsonProperty("kind") String kind,
            @JsonProperty("path") String path,
            @JsonProperty("ref") String ref,
            @JsonProperty("yaml_hash") String yamlHash) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ApplyChronologyRulesResponse(
            @JsonProperty("name") String name,
            @JsonProperty("rule_count") BigInteger ruleCount) {
        public ApplyChronologyRulesResponse {
            checkUnsigned(ruleCount);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ApplyDraftResponse(
            @JsonProperty("applied") List<AppliedDocDto> applied) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ApplyProviderConfigResponse(
            @JsonProperty("config_name") String configName) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ApplyRunbookResponse(
            @JsonProperty("runbook_ref") String runbookRef) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ApplyShapeResponse(
            @JsonProperty("event_id") String eventId,
            @JsonProperty("shape_ref") String shapeRef,
            @JsonProperty("yaml_hash") String yamlHash) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AssistDraftRequest(
            @JsonProperty("description") String description,
            @JsonProperty("instructions") String instructions,
            @JsonProperty("model") String model,
            @JsonProperty("provider") String provider,
            @JsonProperty("tier") String tier) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AssistDraftResponse(
            @JsonProperty("assist_note") String assistNote,
            @JsonProperty("documents") List<DraftDocumentDto> documents,
            @JsonProperty("suggestions") List<SuggestionDto> suggestions,
            @JsonProperty("validation") DraftValidationResponse validation) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AttributedStatementDto(
            @JsonProperty("citations") List<CollectionCitationDto> citations,
            @JsonProperty("end") Long end,
            @JsonProperty("start") Long start,
            @JsonProperty("uncited") Boolean uncited) {
        public AttributedStatementDto {
            checkUnsigned(end);
            checkUnsigned(start);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AuditEntryDto(
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("id") String id,
            @JsonProperty("latency_ms") Integer latencyMs,
            @JsonProperty("method") String method,
            @JsonProperty("plane") String plane,
            @JsonProperty("request") JsonNode request,
            @JsonProperty("request_id") String requestId,
            @JsonProperty("response") JsonNode response,
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("session_id") String sessionId,
            @JsonProperty("status") Integer status,
            @JsonProperty("token_jti") String tokenJti,
            @JsonProperty("uid") String uid) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record AuditResponse(
            @JsonProperty("entries") List<AuditEntryDto> entries,
            @JsonProperty("next_before") String nextBefore,
            @JsonProperty("next_cursor") String nextCursor) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BudgetAdjustment(
            @JsonProperty("correction") BudgetCorrection correction,
            @JsonProperty("previous") BudgetEvidence previous,
            @JsonProperty("result") BudgetEvidence result) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BudgetCorrection(
            @JsonProperty("accounted_units") String accountedUnits,
            @JsonProperty("evidence_ref") String evidenceRef,
            @JsonProperty("expected_revision") String expectedRevision,
            @JsonProperty("id") String id,
            @JsonProperty("usage") BudgetUsage usage) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BudgetEvidence(
            @JsonProperty("accounted_units") String accountedUnits,
            @JsonProperty("config") String config,
            @JsonProperty("day") String day,
            @JsonProperty("estimator_revision") String estimatorRevision,
            @JsonProperty("original_units") String originalUnits,
            @JsonProperty("reservation_id") String reservationId,
            @JsonProperty("revision") String revision,
            @JsonProperty("state") String state,
            @JsonProperty("tier") String tier,
            @JsonProperty("usage") BudgetUsage usage) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BudgetReportResponse(
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("rows") List<BudgetRow> rows) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BudgetRow(
            @JsonProperty("config") String config,
            @JsonProperty("day") String day,
            @JsonProperty("held_tokens") Long heldTokens,
            @JsonProperty("held_tokens_exact") String heldTokensExact,
            @JsonProperty("limit") Long limit,
            @JsonProperty("remaining") Long remaining,
            @JsonProperty("reservations") Long reservations,
            @JsonProperty("settled_tokens") Long settledTokens,
            @JsonProperty("settled_tokens_exact") String settledTokensExact,
            @JsonProperty("tier") String tier) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BudgetUsage(
            @JsonProperty("input_tokens") String inputTokens,
            @JsonProperty("output_tokens") String outputTokens,
            @JsonProperty("source") String source) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BudgetUsageReport(
            @JsonProperty("complete_observations") BigInteger completeObservations,
            @JsonProperty("day") String day,
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("partial_observations") BigInteger partialObservations,
            @JsonProperty("reservations") List<BudgetEvidence> reservations,
            @JsonProperty("scope") String scope,
            @JsonProperty("totals_scope") String totalsScope,
            @JsonProperty("unknown_observations") BigInteger unknownObservations,
            @JsonProperty("unrecorded_invocations") BigInteger unrecordedInvocations) {
        public BudgetUsageReport {
            checkUnsigned(completeObservations);
            checkUnsigned(partialObservations);
            checkUnsigned(unknownObservations);
            checkUnsigned(unrecordedInvocations);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BuildQueueBacklog(
            @JsonProperty("oldest_pending_age_seconds") Double oldestPendingAgeSeconds,
            @JsonProperty("pending") Long pending,
            @JsonProperty("running") Long running) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BuildQueueReport(
            @JsonProperty("backlog") BuildQueueBacklog backlog,
            @JsonProperty("reason") String reason,
            @JsonProperty("status") String status) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkChunkRequest(
            @JsonProperty("files") List<IngestFileRequest> files) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkChunkResponse(
            @JsonProperty("bulk_id") String bulkId,
            @JsonProperty("failed") BigInteger failed,
            @JsonProperty("pending") BigInteger pending,
            @JsonProperty("results") List<IngestResultDto> results,
            @JsonProperty("skipped_existing") BigInteger skippedExisting,
            @JsonProperty("stored") BigInteger stored) {
        public BulkChunkResponse {
            checkUnsigned(failed);
            checkUnsigned(pending);
            checkUnsigned(skippedExisting);
            checkUnsigned(stored);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkCompleteResponse(
            @JsonProperty("bulk_id") String bulkId,
            @JsonProperty("mismatched") List<String> mismatched,
            @JsonProperty("mismatched_count") BigInteger mismatchedCount,
            @JsonProperty("missing") List<String> missing,
            @JsonProperty("missing_count") BigInteger missingCount,
            @JsonProperty("skipped_existing") BigInteger skippedExisting,
            @JsonProperty("status") String status,
            @JsonProperty("stored") BigInteger stored,
            @JsonProperty("total") BigInteger total) {
        public BulkCompleteResponse {
            checkUnsigned(mismatchedCount);
            checkUnsigned(missingCount);
            checkUnsigned(skippedExisting);
            checkUnsigned(stored);
            checkUnsigned(total);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkFileErrorDto(
            @JsonProperty("error") String error,
            @JsonProperty("filename") String filename) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkManifestEntry(
            @JsonProperty("bytes_len") BigInteger bytesLen,
            @JsonProperty("document_date") String documentDate,
            @JsonProperty("filename") String filename,
            @JsonProperty("media_type") String mediaType,
            @JsonProperty("sha256") String sha256) {
        public BulkManifestEntry {
            checkUnsigned(bytesLen);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkManifestProgress(
            @JsonProperty("bulk_id") String bulkId,
            @JsonProperty("received") BigInteger received,
            @JsonProperty("status") String status,
            @JsonProperty("total") BigInteger total) {
        public BulkManifestProgress {
            checkUnsigned(received);
            checkUnsigned(total);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkManifestRequest(
            @JsonProperty("label") String label,
            @JsonProperty("total") BigInteger total) {
        public BulkManifestRequest {
            checkUnsigned(total);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkNeededPage(
            @JsonProperty("needed") List<String> needed,
            @JsonProperty("next_after") String nextAfter) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkOpenRequest(
            @JsonProperty("files") List<BulkManifestEntry> files,
            @JsonProperty("label") String label) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkOpenResponse(
            @JsonProperty("already_present") BigInteger alreadyPresent,
            @JsonProperty("bulk_id") String bulkId,
            @JsonProperty("needed") List<String> needed,
            @JsonProperty("total") BigInteger total) {
        public BulkOpenResponse {
            checkUnsigned(alreadyPresent);
            checkUnsigned(total);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkPartRequest(
            @JsonProperty("files") List<BulkManifestEntry> files,
            @JsonProperty("part") Long part) {
        public BulkPartRequest {
            checkUnsigned(part);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BulkStatusResponse(
            @JsonProperty("bulk_id") String bulkId,
            @JsonProperty("completed_at") String completedAt,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("expires_at") String expiresAt,
            @JsonProperty("failed") BigInteger failed,
            @JsonProperty("failures") List<BulkFileErrorDto> failures,
            @JsonProperty("label") String label,
            @JsonProperty("needed") List<String> needed,
            @JsonProperty("next_part") Long nextPart,
            @JsonProperty("next_parts_after") Long nextPartsAfter,
            @JsonProperty("part_sizes") List<Long> partSizes,
            @JsonProperty("pending") BigInteger pending,
            @JsonProperty("received") BigInteger received,
            @JsonProperty("skipped_existing") BigInteger skippedExisting,
            @JsonProperty("status") String status,
            @JsonProperty("stored") BigInteger stored,
            @JsonProperty("total") BigInteger total) {
        public BulkStatusResponse {
            checkUnsigned(failed);
            checkUnsigned(nextPart);
            checkUnsigned(nextPartsAfter);
            if (partSizes != null) partSizes.forEach(OpenApiModels::checkUnsigned);
            checkUnsigned(pending);
            checkUnsigned(received);
            checkUnsigned(skippedExisting);
            checkUnsigned(stored);
            checkUnsigned(total);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BundleToolDto(
            @JsonProperty("name") String name,
            @JsonProperty("version") String version) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record BundleValidationDto(
            @JsonProperty("errors") BigInteger errors,
            @JsonProperty("infos") BigInteger infos,
            @JsonProperty("valid") Boolean valid,
            @JsonProperty("warns") BigInteger warns) {
        public BundleValidationDto {
            checkUnsigned(errors);
            checkUnsigned(infos);
            checkUnsigned(warns);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CacheUse(
            @JsonProperty("cache") String cache,
            @JsonProperty("limit_bytes") BigInteger limitBytes,
            @JsonProperty("used_bytes") BigInteger usedBytes) {
        public CacheUse {
            checkUnsigned(limitBytes);
            checkUnsigned(usedBytes);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CapabilityObservation(
            @JsonProperty("id") String id,
            @JsonProperty("observed_at") String observedAt,
            @JsonProperty("reason") String reason,
            @JsonProperty("stale") Boolean stale,
            @JsonProperty("status") String status,
            @JsonProperty("version") Long version) {
        public CapabilityObservation {
            checkUnsigned(version);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CapabilityReport(
            @JsonProperty("capabilities") List<CapabilityObservation> capabilities,
            @JsonProperty("catalogue_version") Long catalogueVersion,
            @JsonProperty("component_versions") ComponentVersions componentVersions,
            @JsonProperty("configuration_revision") String configurationRevision,
            @JsonProperty("continuity") String continuity,
            @JsonProperty("coverage") String coverage,
            @JsonProperty("installation_id") String installationId,
            @JsonProperty("observed_at") String observedAt,
            @JsonProperty("postgres_features") List<PostgresFeature> postgresFeatures,
            @JsonProperty("recovery_epoch") Long recoveryEpoch,
            @JsonProperty("report_version") Long reportVersion,
            @JsonProperty("tenant_id") String tenantId) {
        public CapabilityReport {
            checkUnsigned(catalogueVersion);
            checkUnsigned(reportVersion);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CertificationDto(
            @JsonProperty("id") Long id,
            @JsonProperty("reviewed_at") String reviewedAt) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CertifiedSetting(
            @JsonProperty("enabled") Boolean enabled) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CertifyAnswer(
            @JsonProperty("id") Long id,
            @JsonProperty("reason") String reason) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CitationIdentity(
            @JsonProperty("chunk_id") String chunkId,
            @JsonProperty("collection") String collection,
            @JsonProperty("source_content_hash") String sourceContentHash,
            @JsonProperty("source_id") String sourceId,
            @JsonProperty("source_path") String sourcePath) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ClaimDto(
            @JsonProperty("claim_type") String claimType,
            @JsonProperty("confidence") Double confidence,
            @JsonProperty("entity_id") String entityId,
            @JsonProperty("evidence") JsonNode evidence,
            @JsonProperty("id") String id,
            @JsonProperty("key") String key,
            @JsonProperty("normalized_text") String normalizedText,
            @JsonProperty("origin") ClaimOriginDto origin,
            @JsonProperty("provenance") String provenance,
            @JsonProperty("scope_path") String scopePath,
            @JsonProperty("seq") BigInteger seq,
            @JsonProperty("shape_ref") String shapeRef,
            @JsonProperty("status") String status,
            @JsonProperty("subject") String subject,
            @JsonProperty("supersedes_id") String supersedesId,
            @JsonProperty("value") String value,
            @JsonProperty("version_id") String versionId) {
        public ClaimDto {
            checkUnsigned(seq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ClaimOriginDto(
            @JsonProperty("event_position") String eventPosition,
            @JsonProperty("evidence_id") String evidenceId,
            @JsonProperty("kind") String kind,
            @JsonProperty("mapping_version") String mappingVersion,
            @JsonProperty("observed_at") String observedAt,
            @JsonProperty("row_key") String rowKey,
            @JsonProperty("source_id") String sourceId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionCitationDto(
            @JsonProperty("chunk_id") String chunkId,
            @JsonProperty("collection") String collection,
            @JsonProperty("index_version") String indexVersion) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionConflictDto(
            @JsonProperty("left") ConflictSideDto left,
            @JsonProperty("right") ConflictSideDto right) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionDto(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("active_index") String activeIndex,
            @JsonProperty("compartments") List<String> compartments,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("description") String description,
            @JsonProperty("id") String id,
            @JsonProperty("name") String name,
            @JsonProperty("shape_ref") String shapeRef,
            @JsonProperty("source_count") Long sourceCount,
            @JsonProperty("status") String status) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionEnvelopeDto(
            @JsonProperty("collection") String collection,
            @JsonProperty("documents_without_metadata_left_out") Boolean documentsWithoutMetadataLeftOut,
            @JsonProperty("envelope") ProvenanceEnvelopeDto envelope,
            @JsonProperty("filter") JsonNode filter) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionGovernance(
            @JsonProperty("publications") List<Publication> publications,
            @JsonProperty("query") QueryPolicy query,
            @JsonProperty("relations") List<DocumentRelation> relations,
            @JsonProperty("revision") Long revision) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionIndexActivateRequest(
            @JsonProperty("expected_active") String expectedActive,
            @JsonProperty("index_version_id") String indexVersionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionIndexActivateResponse(
            @JsonProperty("activated") Boolean activated,
            @JsonProperty("active") String active,
            @JsonProperty("waits") Boolean waits) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionInferenceDto(
            @JsonProperty("active_index_id") String activeIndexId,
            @JsonProperty("collection_id") String collectionId,
            @JsonProperty("embedding") InferenceEmbeddingSettings embedding,
            @JsonProperty("placement") InferencePlacementRequirement placement,
            @JsonProperty("prior_index_id") String priorIndexId,
            @JsonProperty("provider_config") String providerConfig,
            @JsonProperty("rerank") InferenceRerankSettings rerank,
            @JsonProperty("revision") BigInteger revision,
            @JsonProperty("semantic_chunks") BigInteger semanticChunks,
            @JsonProperty("semantic_index_id") String semanticIndexId,
            @JsonProperty("semantic_vectors") BigInteger semanticVectors,
            @JsonProperty("shadow") InferenceShadowSettings shadow,
            @JsonProperty("stages") List<InferenceStageStatusDto> stages,
            @JsonProperty("state") String state,
            @JsonProperty("timeout_ms") BigInteger timeoutMs,
            @JsonProperty("usage") List<InferenceUsageDto> usage) {
        public CollectionInferenceDto {
            checkUnsigned(revision);
            checkUnsigned(semanticChunks);
            checkUnsigned(semanticVectors);
            checkUnsigned(timeoutMs);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionOutcomeDto(
            @JsonProperty("collection") String collection,
            @JsonProperty("hits") Long hits,
            @JsonProperty("layer") String layer,
            @JsonProperty("outcome") String outcome,
            @JsonProperty("reason") String reason,
            @JsonProperty("stage") String stage) {
        public CollectionOutcomeDto {
            checkUnsigned(hits);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionQuery(
            @JsonProperty("collections") List<String> collections,
            @JsonProperty("decline_certified") Boolean declineCertified,
            @JsonProperty("effective_on") String effectiveOn,
            @JsonProperty("filter") JsonNode filter,
            @JsonProperty("multi_collection") Boolean multiCollection,
            @JsonProperty("question") String question) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionQueryResponse(
            @JsonProperty("api_version") String apiVersion,
            @JsonProperty("certification") CertificationDto certification,
            @JsonProperty("content") AnswerContent content,
            @JsonProperty("documents_without_metadata_left_out") Boolean documentsWithoutMetadataLeftOut,
            @JsonProperty("effective_on") String effectiveOn,
            @JsonProperty("execution") ReadExecutionDto execution,
            @JsonProperty("filter") JsonNode filter,
            @JsonProperty("governance_revisions") Map<String, Long> governanceRevisions,
            @JsonProperty("input_tokens") BigInteger inputTokens,
            @JsonProperty("model") String model,
            @JsonProperty("model_context") ModelContextDto modelContext,
            @JsonProperty("multi_collection") MultiCollectionDto multiCollection,
            @JsonProperty("output_tokens") BigInteger outputTokens,
            @JsonProperty("provider") String provider,
            @JsonProperty("references") List<SourceReference> references,
            @JsonProperty("shortened_stages") List<String> shortenedStages,
            @JsonProperty("vocabulary_revisions") Map<String, Long> vocabularyRevisions,
            @JsonProperty("vocabulary_truncated") Boolean vocabularyTruncated) {
        public CollectionQueryResponse {
            checkUnsigned(inputTokens);
            checkUnsigned(outputTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CollectionsResponse(
            @JsonProperty("collections") List<CollectionDto> collections) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CommandRecoveryPolicy(
            @JsonProperty("mode") String mode) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CommandRecoveryReceipt(
            @JsonProperty("completed_at") String completedAt,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("key") String key,
            @JsonProperty("operation") String operation,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CommitEvidenceResponse(
            @JsonProperty("committed") Boolean committed,
            @JsonProperty("evidence_id") String evidenceId,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CompleteRequest(
            @JsonProperty("max_tokens") Long maxTokens,
            @JsonProperty("model") String model,
            @JsonProperty("prompt") String prompt,
            @JsonProperty("provider") String provider,
            @JsonProperty("system") String system,
            @JsonProperty("temperature") Double temperature,
            @JsonProperty("tier") String tier,
            @JsonProperty("version_id") String versionId) {
        public CompleteRequest {
            checkUnsigned(maxTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CompleteResponse(
            @JsonProperty("input_tokens") BigInteger inputTokens,
            @JsonProperty("invocation_event_id") String invocationEventId,
            @JsonProperty("model") String model,
            @JsonProperty("output_tokens") BigInteger outputTokens,
            @JsonProperty("provider") String provider,
            @JsonProperty("stop_reason") String stopReason,
            @JsonProperty("text") String text) {
        public CompleteResponse {
            checkUnsigned(inputTokens);
            checkUnsigned(outputTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ComponentVersions(
            @JsonProperty("matrix_contract") String matrixContract,
            @JsonProperty("server") String server) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ComposedContextDto(
            @JsonProperty("as_of_seq") BigInteger asOfSeq,
            @JsonProperty("content_hash") String contentHash,
            @JsonProperty("estimated_tokens") BigInteger estimatedTokens,
            @JsonProperty("sections") List<SectionDto> sections,
            @JsonProperty("text") String text) {
        public ComposedContextDto {
            checkUnsigned(asOfSeq);
            checkUnsigned(estimatedTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ConflictSideDto(
            @JsonProperty("chunk_id") String chunkId,
            @JsonProperty("collection") String collection,
            @JsonProperty("index_version") String indexVersion,
            @JsonProperty("quote") String quote) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ConnectionPlan(
            @JsonProperty("fits") Boolean fits,
            @JsonProperty("other_connections") List<ConnectionUse> otherConnections,
            @JsonProperty("permitted_connections") Long permittedConnections,
            @JsonProperty("planned_connections") Long plannedConnections,
            @JsonProperty("planned_servers") Long plannedServers,
            @JsonProperty("pool_connections") Long poolConnections,
            @JsonProperty("pool_source") String poolSource,
            @JsonProperty("standby") StandbyPlan standby,
            @JsonProperty("through_pooler") Boolean throughPooler,
            @JsonProperty("update_connections") Long updateConnections) {
        public ConnectionPlan {
            checkUnsigned(permittedConnections);
            checkUnsigned(plannedConnections);
            checkUnsigned(plannedServers);
            checkUnsigned(poolConnections);
            checkUnsigned(updateConnections);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ConnectionUse(
            @JsonProperty("connections") Long connections,
            @JsonProperty("part") String part) {
        public ConnectionUse {
            checkUnsigned(connections);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ConsoleAction(
            @JsonProperty("action") String action,
            @JsonProperty("at") String at,
            @JsonProperty("auth_kind") String authKind,
            @JsonProperty("decision_id") String decisionId,
            @JsonProperty("detail") String detail,
            @JsonProperty("display_name") String displayName,
            @JsonProperty("duration_ms") Long durationMs,
            @JsonProperty("id") String id,
            @JsonProperty("instance_id") String instanceId,
            @JsonProperty("issuer") String issuer,
            @JsonProperty("outcome") String outcome,
            @JsonProperty("product") String product,
            @JsonProperty("reason") String reason,
            @JsonProperty("refusal_code") String refusalCode,
            @JsonProperty("session_id") String sessionId,
            @JsonProperty("subject") String subject,
            @JsonProperty("target") String target,
            @JsonProperty("tenant_id") String tenantId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CostResponse(
            @JsonProperty("from") String from,
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("rows") List<CostRow> rows,
            @JsonProperty("to") String to) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CostRow(
            @JsonProperty("input_tokens") Long inputTokens,
            @JsonProperty("input_tokens_exact") String inputTokensExact,
            @JsonProperty("model") String model,
            @JsonProperty("output_tokens") Long outputTokens,
            @JsonProperty("output_tokens_exact") String outputTokensExact,
            @JsonProperty("overridden_turns") Long overriddenTurns,
            @JsonProperty("provider") String provider,
            @JsonProperty("turns") Long turns) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CounterDto(
            @JsonProperty("budget") BigInteger budget,
            @JsonProperty("key") String key,
            @JsonProperty("total") BigInteger total) {
        public CounterDto {
            checkUnsigned(budget);
            checkUnsigned(total);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CountersResponse(
            @JsonProperty("counters") List<CounterDto> counters) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CoveredTurnResponse(
            @JsonProperty("collections_searched") List<String> collectionsSearched,
            @JsonProperty("completion") TurnCompletionDto completion,
            @JsonProperty("coverage") TurnCoverageDto coverage,
            @JsonProperty("documents_without_metadata_left_out") Boolean documentsWithoutMetadataLeftOut,
            @JsonProperty("envelopes") List<CollectionEnvelopeDto> envelopes,
            @JsonProperty("execution") ReadExecutionDto execution,
            @JsonProperty("filter") JsonNode filter,
            @JsonProperty("hierarchy") EvidenceHierarchyDecisionDto hierarchy,
            @JsonProperty("hits") List<TurnHitDto> hits,
            @JsonProperty("ordinal") Long ordinal,
            @JsonProperty("session_id") String sessionId,
            @JsonProperty("shortened_stages") List<String> shortenedStages,
            @JsonProperty("skipped") List<String> skipped) {
        public CoveredTurnResponse {
            checkUnsigned(ordinal);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CreateCollectionRequest(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("compartments") List<String> compartments,
            @JsonProperty("description") String description,
            @JsonProperty("name") String name,
            @JsonProperty("shape_ref") String shapeRef) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CreateDraftRequest(
            @JsonProperty("name") String name,
            @JsonProperty("pattern_id") String patternId,
            @JsonProperty("seed_from_exemplar") Boolean seedFromExemplar) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CreateSessionResponse(
            @JsonProperty("permitted_collections") List<String> permittedCollections,
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("session_id") String sessionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CreateVersionRequest(
            @JsonProperty("metadata") JsonNode metadata,
            @JsonProperty("parent_version_id") String parentVersionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CreateVersionResponse(
            @JsonProperty("version_id") String versionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CurationPage(
            @JsonProperty("next_after") Long nextAfter,
            @JsonProperty("records") List<CurationRecord> records) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record CurationRecord(
            @JsonProperty("author") String author,
            @JsonProperty("author_kind") String authorKind,
            @JsonProperty("content") RecordContent content,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("id") Long id) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DbPoolUsage(
            @JsonProperty("idle") Long idle,
            @JsonProperty("in_use") Long inUse,
            @JsonProperty("max_connections") Long maxConnections,
            @JsonProperty("open") Long open) {
        public DbPoolUsage {
            checkUnsigned(idle);
            checkUnsigned(inUse);
            checkUnsigned(maxConnections);
            checkUnsigned(open);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DigestDto(
            @JsonProperty("built_from_seq") BigInteger builtFromSeq,
            @JsonProperty("content") String content,
            @JsonProperty("content_hash") String contentHash,
            @JsonProperty("scope_path") String scopePath,
            @JsonProperty("tier") Long tier,
            @JsonProperty("version_id") String versionId) {
        public DigestDto {
            checkUnsigned(builtFromSeq);
            checkUnsigned(tier);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DigestsResponse(
            @JsonProperty("digests") List<DigestDto> digests) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DisclosedSearchResponse(
            @JsonProperty("documents_without_metadata_left_out") Boolean documentsWithoutMetadataLeftOut,
            @JsonProperty("envelope") ProvenanceEnvelopeDto envelope,
            @JsonProperty("execution") SearchExecutionDto execution,
            @JsonProperty("filter") JsonNode filter,
            @JsonProperty("hits") List<SearchHitDto> hits) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DocumentFindingsDto(
            @JsonProperty("findings") List<ValidationFindingDto> findings,
            @JsonProperty("path") String path) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DocumentRelation(
            @JsonProperty("effective_from") String effectiveFrom,
            @JsonProperty("effective_until") String effectiveUntil,
            @JsonProperty("from_document") String fromDocument,
            @JsonProperty("kind") String kind,
            @JsonProperty("to_document") String toDocument) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DraftDeleteResponse(
            @JsonProperty("draft_id") String draftId,
            @JsonProperty("status") String status) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DraftDocumentDto(
            @JsonProperty("kind") String kind,
            @JsonProperty("path") String path,
            @JsonProperty("sha256") String sha256,
            @JsonProperty("yaml") String yaml) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DraftResponse(
            @JsonProperty("answers") JsonNode answers,
            @JsonProperty("assist_note") String assistNote,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("created_by") String createdBy,
            @JsonProperty("documents") List<DraftDocumentDto> documents,
            @JsonProperty("draft_id") String draftId,
            @JsonProperty("interview") List<InterviewSectionDto> interview,
            @JsonProperty("name") String name,
            @JsonProperty("pattern_id") String patternId,
            @JsonProperty("state") String state,
            @JsonProperty("todos") List<String> todos,
            @JsonProperty("updated_at") String updatedAt,
            @JsonProperty("validation") DraftValidationResponse validation) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DraftSummaryDto(
            @JsonProperty("created_by") String createdBy,
            @JsonProperty("draft_id") String draftId,
            @JsonProperty("name") String name,
            @JsonProperty("pattern_id") String patternId,
            @JsonProperty("state") String state,
            @JsonProperty("updated_at") String updatedAt) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DraftValidationResponse(
            @JsonProperty("documents") List<DocumentFindingsDto> documents,
            @JsonProperty("set_findings") List<ValidationFindingDto> setFindings,
            @JsonProperty("todos") List<String> todos,
            @JsonProperty("valid") Boolean valid) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record DraftsResponse(
            @JsonProperty("drafts") List<DraftSummaryDto> drafts) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EmbedRequest(
            @JsonProperty("inputs") List<String> inputs,
            @JsonProperty("model") String model,
            @JsonProperty("provider") String provider,
            @JsonProperty("version_id") String versionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EmbedResponse(
            @JsonProperty("cache_hit") Boolean cacheHit,
            @JsonProperty("dimensions") BigInteger dimensions,
            @JsonProperty("invocation_event_id") String invocationEventId,
            @JsonProperty("model") String model,
            @JsonProperty("provider") String provider,
            @JsonProperty("vectors") List<List<Double>> vectors) {
        public EmbedResponse {
            checkUnsigned(dimensions);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EndpointReport(
            @JsonProperty("attempt_reasons") Map<String, Long> attemptReasons,
            @JsonProperty("attempts") Long attempts,
            @JsonProperty("fallback_reasons") Map<String, Long> fallbackReasons,
            @JsonProperty("fallbacks") Long fallbacks,
            @JsonProperty("latency_samples") Long latencySamples,
            @JsonProperty("outcomes") Map<String, Long> outcomes,
            @JsonProperty("p50_latency_ms") Double p50LatencyMs,
            @JsonProperty("p95_latency_ms") Double p95LatencyMs,
            @JsonProperty("provider_config") String providerConfig) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EndpointRow(
            @JsonProperty("avg_latency_ms") Double avgLatencyMs,
            @JsonProperty("error_rate") Double errorRate,
            @JsonProperty("method") String method,
            @JsonProperty("p95_latency_ms") Double p95LatencyMs,
            @JsonProperty("requests") Long requests) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EndpointsResponse(
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("rows") List<EndpointRow> rows,
            @JsonProperty("window") String window) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Evaluation(
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("created_by") String createdBy,
            @JsonProperty("delete_keys") Boolean deleteKeys,
            @JsonProperty("done") Long done,
            @JsonProperty("failed") Long failed,
            @JsonProperty("finished_at") String finishedAt,
            @JsonProperty("id") String id,
            @JsonProperty("keys_deleted_at") String keysDeletedAt,
            @JsonProperty("parallel") Integer parallel,
            @JsonProperty("passed") Long passed,
            @JsonProperty("plan") JsonNode plan,
            @JsonProperty("questions") Long questions,
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("started_at") String startedAt,
            @JsonProperty("state") String state,
            @JsonProperty("stop") String stop) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvaluationList(
            @JsonProperty("evaluations") List<Evaluation> evaluations,
            @JsonProperty("next_before") String nextBefore) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvaluationResult(
            @JsonProperty("evaluation") Evaluation evaluation,
            @JsonProperty("next_after") Integer nextAfter,
            @JsonProperty("result") JsonNode result,
            @JsonProperty("rows") List<JsonNode> rows) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvidenceAccessDto(
            @JsonProperty("at") String at,
            @JsonProperty("kind") String kind,
            @JsonProperty("outcome") String outcome,
            @JsonProperty("row_from") Long rowFrom,
            @JsonProperty("row_limit") Long rowLimit,
            @JsonProperty("uid") String uid) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvidenceAccessesResponse(
            @JsonProperty("accesses") List<EvidenceAccessDto> accesses,
            @JsonProperty("evidence_id") String evidenceId,
            @JsonProperty("truncated") Boolean truncated) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvidenceGrantDto(
            @JsonProperty("expires_at") String expiresAt,
            @JsonProperty("grant_id") String grantId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvidenceHierarchyDecisionDto(
            @JsonProperty("completeness_available") Boolean completenessAvailable,
            @JsonProperty("conflicts_policy") String conflictsPolicy,
            @JsonProperty("disclosed_conflicts") Long disclosedConflicts,
            @JsonProperty("intent_explicit") Boolean intentExplicit,
            @JsonProperty("intent_kind") String intentKind,
            @JsonProperty("layers") List<LayerOutcomeDto> layers,
            @JsonProperty("profile") String profile) {
        public EvidenceHierarchyDecisionDto {
            checkUnsigned(disclosedConflicts);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvidenceLayerStatsDto(
            @JsonProperty("complete") Long complete,
            @JsonProperty("layer") String layer,
            @JsonProperty("p50_ms") Long p50Ms,
            @JsonProperty("p95_ms") Long p95Ms,
            @JsonProperty("profile") String profile,
            @JsonProperty("refusal_codes") List<String> refusalCodes,
            @JsonProperty("refusals") Long refusals,
            @JsonProperty("turns") Long turns) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvidenceReportResponse(
            @JsonProperty("completeness_available") Long completenessAvailable,
            @JsonProperty("hierarchy_turns") Long hierarchyTurns,
            @JsonProperty("layers") List<EvidenceLayerStatsDto> layers,
            @JsonProperty("legacy_turns") Long legacyTurns,
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("turns_complete_from") String turnsCompleteFrom,
            @JsonProperty("window") String window) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record EvidenceRowsResponse(
            @JsonProperty("evidence_id") String evidenceId,
            @JsonProperty("from") BigInteger from,
            @JsonProperty("has_more") Boolean hasMore,
            @JsonProperty("rows") List<JsonNode> rows,
            @JsonProperty("total") BigInteger total) {
        public EvidenceRowsResponse {
            checkUnsigned(from);
            checkUnsigned(total);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ExportDraftResponse(
            @JsonProperty("apiVersion") String apiVersion,
            @JsonProperty("apply_order") List<String> applyOrder,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("draft_id") String draftId,
            @JsonProperty("files") JsonNode files,
            @JsonProperty("hashes") JsonNode hashes,
            @JsonProperty("kind") String kind,
            @JsonProperty("manifest_hash") String manifestHash,
            @JsonProperty("name") String name,
            @JsonProperty("tool") BundleToolDto tool,
            @JsonProperty("validation") BundleValidationDto validation) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record FactsResponse(
            @JsonProperty("as_of_seq") BigInteger asOfSeq,
            @JsonProperty("facts") List<ClaimDto> facts,
            @JsonProperty("head_seq") BigInteger headSeq) {
        public FactsResponse {
            checkUnsigned(asOfSeq);
            checkUnsigned(headSeq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record FeedbackSnapshot(
            @JsonProperty("citations") List<CitationIdentity> citations,
            @JsonProperty("collections_searched") List<String> collectionsSearched,
            @JsonProperty("feedback") AnswerFeedback feedback,
            @JsonProperty("indexes") List<TurnIndex> indexes,
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("source_ids") List<String> sourceIds) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record FindingsResponse(
            @JsonProperty("findings") List<StoredFindingDto> findings,
            @JsonProperty("truncated") Boolean truncated) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record FulfillPromiseResponse(
            @JsonProperty("fulfilled") Boolean fulfilled) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record GateFindingDto(
            @JsonProperty("detail") JsonNode detail,
            @JsonProperty("message") String message,
            @JsonProperty("rule_id") String ruleId,
            @JsonProperty("scope_path") String scopePath,
            @JsonProperty("severity") String severity) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record GetClaimResponse(
            @JsonProperty("claim") ClaimDto claim,
            @JsonProperty("superseded") Boolean superseded,
            @JsonProperty("superseded_by") String supersededBy) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record GrantCommand(
            @JsonProperty("action") String action,
            @JsonProperty("after") String after,
            @JsonProperty("application_id") String applicationId,
            @JsonProperty("jti") String jti,
            @JsonProperty("operation_id") String operationId,
            @JsonProperty("tenant") String tenant) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record GrantRequest(
            @JsonProperty("identity_token") String identityToken,
            @JsonProperty("purpose") String purpose,
            @JsonProperty("rule_id") String ruleId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record HeadResponse(
            @JsonProperty("head_seq") BigInteger headSeq) {
        public HeadResponse {
            checkUnsigned(headSeq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record HealthAiCheck(
            @JsonProperty("detail") String detail,
            @JsonProperty("latency_ms") BigInteger latencyMs,
            @JsonProperty("model") String model,
            @JsonProperty("ok") Boolean ok,
            @JsonProperty("provider") String provider,
            @JsonProperty("skipped") Boolean skipped,
            @JsonProperty("tier") String tier) {
        public HealthAiCheck {
            checkUnsigned(latencyMs);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record HealthAiResponse(
            @JsonProperty("checks") List<HealthAiCheck> checks,
            @JsonProperty("healthy") Boolean healthy) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactBackfillRequest(
            @JsonProperty("collection_id") String collectionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactBackfillResponse(
            @JsonProperty("collection_id") String collectionId,
            @JsonProperty("complete") Boolean complete,
            @JsonProperty("policy") String policy,
            @JsonProperty("versions") List<IndexArtifactBackfillVersionDto> versions) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactBackfillVersionDto(
            @JsonProperty("error") String error,
            @JsonProperty("index_version_id") String indexVersionId,
            @JsonProperty("outcome") String outcome,
            @JsonProperty("reason") String reason) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactBindRequest(
            @JsonProperty("artifact_id") String artifactId,
            @JsonProperty("expected_generation") Long expectedGeneration,
            @JsonProperty("reason") String reason,
            @JsonProperty("slot") String slot) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactBindingDto(
            @JsonProperty("artifact_id") String artifactId,
            @JsonProperty("generation") Long generation,
            @JsonProperty("slot") String slot) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactBuildDto(
            @JsonProperty("artifact_id") String artifactId,
            @JsonProperty("bound_staged") Boolean boundStaged,
            @JsonProperty("chunks") BigInteger chunks,
            @JsonProperty("index_version_id") String indexVersionId,
            @JsonProperty("outcome") String outcome) {
        public IndexArtifactBuildDto {
            checkUnsigned(chunks);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactDto(
            @JsonProperty("artifact_id") String artifactId,
            @JsonProperty("artifact_plan_sha256") String artifactPlanSha256,
            @JsonProperty("bytes_len") Long bytesLen,
            @JsonProperty("engine_id") String engineId,
            @JsonProperty("file_count") Integer fileCount,
            @JsonProperty("format_version") Integer formatVersion,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactPromoteRequest(
            @JsonProperty("expected_serving_generation") Long expectedServingGeneration,
            @JsonProperty("expected_staged_generation") Long expectedStagedGeneration,
            @JsonProperty("reason") String reason) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactStatusDto(
            @JsonProperty("artifacts") List<IndexArtifactDto> artifacts,
            @JsonProperty("bindings") List<IndexArtifactBindingDto> bindings,
            @JsonProperty("index_version_id") String indexVersionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactVerifyDto(
            @JsonProperty("artifact_id") String artifactId,
            @JsonProperty("detail") String detail,
            @JsonProperty("verified") Boolean verified) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexArtifactVerifyResponse(
            @JsonProperty("index_version_id") String indexVersionId,
            @JsonProperty("results") List<IndexArtifactVerifyDto> results) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexBuildJobDto(
            @JsonProperty("attempts") Integer attempts,
            @JsonProperty("claimed_by") String claimedBy,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("error") String error,
            @JsonProperty("error_code") String errorCode,
            @JsonProperty("index_version_id") String indexVersionId,
            @JsonProperty("job_id") String jobId,
            @JsonProperty("kind") String kind,
            @JsonProperty("result") JsonNode result,
            @JsonProperty("scope_id") String scopeId,
            @JsonProperty("scope_kind") String scopeKind,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexBuildJobEventDto(
            @JsonProperty("claimed_by") String claimedBy,
            @JsonProperty("from_state") String fromState,
            @JsonProperty("generation") Integer generation,
            @JsonProperty("kind") String kind,
            @JsonProperty("phase") String phase,
            @JsonProperty("recorded_at") String recordedAt,
            @JsonProperty("seq") Long seq,
            @JsonProperty("to_state") String toState) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexBuildJobEventsResponse(
            @JsonProperty("events") List<IndexBuildJobEventDto> events,
            @JsonProperty("gap") Boolean gap,
            @JsonProperty("job_id") String jobId,
            @JsonProperty("next_cursor") String nextCursor) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexBuildJobListResponse(
            @JsonProperty("jobs") List<IndexBuildJobDto> jobs,
            @JsonProperty("truncated") Boolean truncated) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexBuildJobProgressDto(
            @JsonProperty("generation") Integer generation,
            @JsonProperty("job_id") String jobId,
            @JsonProperty("last_advance_at") String lastAdvanceAt,
            @JsonProperty("phase") String phase,
            @JsonProperty("state") String state,
            @JsonProperty("units_done") Long unitsDone,
            @JsonProperty("units_total") Long unitsTotal) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexBuildJobRequest(
            @JsonProperty("collection_id") String collectionId,
            @JsonProperty("correlation_id") String correlationId,
            @JsonProperty("index_version_id") String indexVersionId,
            @JsonProperty("kind") String kind,
            @JsonProperty("max_chars") BigInteger maxChars,
            @JsonProperty("watermark_seq") BigInteger watermarkSeq) {
        public IndexBuildJobRequest {
            checkUnsigned(maxChars);
            checkUnsigned(watermarkSeq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexBuildJobVersionDto(
            @JsonProperty("artifact_id") String artifactId,
            @JsonProperty("attempt_generation") Integer attemptGeneration,
            @JsonProperty("attempt_id") String attemptId,
            @JsonProperty("attempt_state") String attemptState,
            @JsonProperty("attempts") Long attempts,
            @JsonProperty("catalog") String catalog,
            @JsonProperty("committed_generation") Integer committedGeneration,
            @JsonProperty("disposition") String disposition,
            @JsonProperty("index_version_id") String indexVersionId,
            @JsonProperty("logical_version") String logicalVersion,
            @JsonProperty("manifest") String manifest,
            @JsonProperty("selected_ordinal") Integer selectedOrdinal,
            @JsonProperty("staged_bound") Boolean stagedBound) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexBuildJobVersionsResponse(
            @JsonProperty("history") String history,
            @JsonProperty("job_id") String jobId,
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("state") String state,
            @JsonProperty("versions") List<IndexBuildJobVersionDto> versions) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IndexStatusResponse(
            @JsonProperty("active") Boolean active,
            @JsonProperty("event_watermark") BigInteger eventWatermark,
            @JsonProperty("index_version") String indexVersion,
            @JsonProperty("manifest") JsonNode manifest,
            @JsonProperty("shape_ref") String shapeRef) {
        public IndexStatusResponse {
            checkUnsigned(eventWatermark);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceBindingRequest(
            @JsonProperty("embedding") InferenceEmbeddingSettings embedding,
            @JsonProperty("expected_revision") BigInteger expectedRevision,
            @JsonProperty("placement") InferencePlacementRequirement placement,
            @JsonProperty("provider_config") String providerConfig,
            @JsonProperty("rerank") InferenceRerankSettings rerank,
            @JsonProperty("shadow") InferenceShadowSettings shadow,
            @JsonProperty("timeout_ms") BigInteger timeoutMs) {
        public InferenceBindingRequest {
            checkUnsigned(expectedRevision);
            checkUnsigned(timeoutMs);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceEmbeddingSettings(
            @JsonProperty("model") String model,
            @JsonProperty("passage_instruction") String passageInstruction,
            @JsonProperty("policy") String policy,
            @JsonProperty("query_instruction") String queryInstruction) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferencePlacementRequirement(
            @JsonProperty("isolation") String isolation,
            @JsonProperty("processing") Map<String, String> processing) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceProbeCheckDto(
            @JsonProperty("check") String check,
            @JsonProperty("passed") Boolean passed,
            @JsonProperty("reason") String reason) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceProbeResponse(
            @JsonProperty("checks") List<InferenceProbeCheckDto> checks,
            @JsonProperty("embed_dimensions") BigInteger embedDimensions,
            @JsonProperty("embed_model") String embedModel,
            @JsonProperty("endpoint_fingerprint") String endpointFingerprint,
            @JsonProperty("passed") Boolean passed,
            @JsonProperty("probe_id") String probeId,
            @JsonProperty("provider_config") String providerConfig,
            @JsonProperty("rerank_model") String rerankModel) {
        public InferenceProbeResponse {
            checkUnsigned(embedDimensions);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceReportResponse(
            @JsonProperty("endpoints") List<EndpointReport> endpoints,
            @JsonProperty("from") String from,
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("to") String to) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceRerankSettings(
            @JsonProperty("instruction") String instruction,
            @JsonProperty("max_candidates") BigInteger maxCandidates,
            @JsonProperty("max_document_bytes") BigInteger maxDocumentBytes,
            @JsonProperty("model") String model,
            @JsonProperty("policy") String policy) {
        public InferenceRerankSettings {
            checkUnsigned(maxCandidates);
            checkUnsigned(maxDocumentBytes);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceRevisionRequest(
            @JsonProperty("expected_revision") BigInteger expectedRevision) {
        public InferenceRevisionRequest {
            checkUnsigned(expectedRevision);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceShadowSettings(
            @JsonProperty("rerank") Boolean rerank,
            @JsonProperty("semantic_index") Boolean semanticIndex) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceStageStatusDto(
            @JsonProperty("identity") String identity,
            @JsonProperty("model") String model,
            @JsonProperty("policy") String policy,
            @JsonProperty("reason") String reason,
            @JsonProperty("stage") String stage,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceStatusResponse(
            @JsonProperty("comparison") List<ModelComparison> comparison,
            @JsonProperty("host") String host,
            @JsonProperty("inference_enabled") Boolean inferenceEnabled,
            @JsonProperty("models") StatusCheckServedModels models,
            @JsonProperty("provider_config") String providerConfig,
            @JsonProperty("readiness") StatusCheckReadiness readiness,
            @JsonProperty("scheme") String scheme) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InferenceUsageDto(
            @JsonProperty("accounted_units") BigInteger accountedUnits,
            @JsonProperty("accounted_units_exact") String accountedUnitsExact,
            @JsonProperty("attempts") BigInteger attempts,
            @JsonProperty("missing_usage") BigInteger missingUsage,
            @JsonProperty("purpose") String purpose) {
        public InferenceUsageDto {
            checkUnsigned(accountedUnits);
            checkUnsigned(attempts);
            checkUnsigned(missingUsage);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IngestBatchRequest(
            @JsonProperty("files") List<IngestFileRequest> files) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IngestBatchResponse(
            @JsonProperty("results") List<IngestResultDto> results) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IngestFileRequest(
            @JsonProperty("collections") List<String> collections,
            @JsonProperty("content_base64") String contentBase64,
            @JsonProperty("document_date") String documentDate,
            @JsonProperty("filename") String filename,
            @JsonProperty("media_type") String mediaType,
            @JsonProperty("sha256") String sha256) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IngestResultDto(
            @JsonProperty("bound_to") List<String> boundTo,
            @JsonProperty("document_date") String documentDate,
            @JsonProperty("document_date_removed") Boolean documentDateRemoved,
            @JsonProperty("error") String error,
            @JsonProperty("existed") Boolean existed,
            @JsonProperty("filename") String filename,
            @JsonProperty("sha256") String sha256,
            @JsonProperty("source_id") String sourceId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InterviewQuestionDto(
            @JsonProperty("choices") List<String> choices,
            @JsonProperty("default") JsonNode defaultValue,
            @JsonProperty("guidance") String guidance,
            @JsonProperty("id") String id,
            @JsonProperty("kind") String kind,
            @JsonProperty("maps_to") String mapsTo,
            @JsonProperty("prompt") String prompt,
            @JsonProperty("required") Boolean required) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record InterviewSectionDto(
            @JsonProperty("doc_ref") String docRef,
            @JsonProperty("id") String id,
            @JsonProperty("questions") List<InterviewQuestionDto> questions,
            @JsonProperty("title") String title) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IssueTokenRequest(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("compartments") List<String> compartments,
            @JsonProperty("mcp_sets") List<String> mcpSets,
            @JsonProperty("runbook_refs") List<String> runbookRefs,
            @JsonProperty("scopes") List<String> scopes,
            @JsonProperty("ttl_secs") BigInteger ttlSecs,
            @JsonProperty("uid") String uid) {
        public IssueTokenRequest {
            checkUnsigned(ttlSecs);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record IssueTokenResponse(
            @JsonProperty("expires_at") String expiresAt,
            @JsonProperty("jti") String jti,
            @JsonProperty("token") String token) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record LayerOutcomeDto(
            @JsonProperty("block") String block,
            @JsonProperty("elapsed_ms") BigInteger elapsedMs,
            @JsonProperty("evidence_id") String evidenceId,
            @JsonProperty("layer") String layer,
            @JsonProperty("refusal_code") String refusalCode,
            @JsonProperty("requirement") String requirement,
            @JsonProperty("role") String role,
            @JsonProperty("supports_completeness") Boolean supportsCompleteness,
            @JsonProperty("truncated") Boolean truncated) {
        public LayerOutcomeDto {
            checkUnsigned(elapsedMs);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record LegalHoldRequest(
            @JsonProperty("hold") Boolean hold) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record LimitReport(
            @JsonProperty("limits") List<LimitRow> limits) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record LimitRow(
            @JsonProperty("class") String classValue,
            @JsonProperty("default") BigInteger defaultValue,
            @JsonProperty("description") String description,
            @JsonProperty("fixed") Boolean fixed,
            @JsonProperty("maximum") BigInteger maximum,
            @JsonProperty("minimum") BigInteger minimum,
            @JsonProperty("name") String name,
            @JsonProperty("out_of_range") String outOfRange,
            @JsonProperty("owner") String owner,
            @JsonProperty("scope") String scope,
            @JsonProperty("source") String source,
            @JsonProperty("unit") String unit,
            @JsonProperty("used") BigInteger used,
            @JsonProperty("value") BigInteger value) {
        public LimitRow {
            checkUnsigned(defaultValue);
            checkUnsigned(maximum);
            checkUnsigned(minimum);
            checkUnsigned(used);
            checkUnsigned(value);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record LineageResponse(
            @JsonProperty("version_ids") List<String> versionIds) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record LiveReplica(
            @JsonProperty("capabilities") List<String> capabilities,
            @JsonProperty("instance_id") String instanceId,
            @JsonProperty("mcp_generation_policy_sha256") String mcpGenerationPolicySha256,
            @JsonProperty("mcp_set_policy_sha256") String mcpSetPolicySha256,
            @JsonProperty("mcp_tool_sets_file_sha256") String mcpToolSetsFileSha256,
            @JsonProperty("plane") String plane,
            @JsonProperty("replica_count") Long replicaCount,
            @JsonProperty("replica_id") String replicaId,
            @JsonProperty("seconds_since_heartbeat") Double secondsSinceHeartbeat,
            @JsonProperty("version") String version) {
        public LiveReplica {
            checkUnsigned(replicaCount);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record LiveSearchServer(
            @JsonProperty("group") String group,
            @JsonProperty("instance_id") String instanceId,
            @JsonProperty("ready") Boolean ready,
            @JsonProperty("zone") String zone) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record LockAnchorRequest(
            @JsonProperty("evidence") JsonNode evidence,
            @JsonProperty("key") String key,
            @JsonProperty("scope_path") String scopePath,
            @JsonProperty("subject") String subject,
            @JsonProperty("value") String value) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MatrixDataViewDto(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("contract") String contract,
            @JsonProperty("name") String name,
            @JsonProperty("runbook_ref") String runbookRef) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MatrixReportResponse(
            @JsonProperty("circuit_open") Boolean circuitOpen,
            @JsonProperty("configured") Boolean configured,
            @JsonProperty("consecutive_failures") BigInteger consecutiveFailures,
            @JsonProperty("data_views") List<MatrixDataViewDto> dataViews,
            @JsonProperty("next_cursor") String nextCursor) {
        public MatrixReportResponse {
            checkUnsigned(consecutiveFailures);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MaxTokensBudgets(
            @JsonProperty("authoring_assist") Long authoringAssist,
            @JsonProperty("complete_default") Long completeDefault,
            @JsonProperty("healthai_probe") Long healthaiProbe,
            @JsonProperty("hierarchy_classifier") Long hierarchyClassifier,
            @JsonProperty("hierarchy_intent") Long hierarchyIntent,
            @JsonProperty("query_expansion") Long queryExpansion,
            @JsonProperty("runbook_advisory") Long runbookAdvisory,
            @JsonProperty("turn_completion") Long turnCompletion) {
        public MaxTokensBudgets {
            checkUnsigned(authoringAssist);
            checkUnsigned(completeDefault);
            checkUnsigned(healthaiProbe);
            checkUnsigned(hierarchyClassifier);
            checkUnsigned(hierarchyIntent);
            checkUnsigned(queryExpansion);
            checkUnsigned(runbookAdvisory);
            checkUnsigned(turnCompletion);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MaxTokensResponse(
            @JsonProperty("authoring_assist") Long authoringAssist,
            @JsonProperty("complete_default") Long completeDefault,
            @JsonProperty("healthai_probe") Long healthaiProbe,
            @JsonProperty("hierarchy_classifier") Long hierarchyClassifier,
            @JsonProperty("hierarchy_intent") Long hierarchyIntent,
            @JsonProperty("query_expansion") Long queryExpansion,
            @JsonProperty("runbook_advisory") Long runbookAdvisory,
            @JsonProperty("source") String source,
            @JsonProperty("turn_completion") Long turnCompletion,
            @JsonProperty("updated_at") String updatedAt) {
        public MaxTokensResponse {
            checkUnsigned(authoringAssist);
            checkUnsigned(completeDefault);
            checkUnsigned(healthaiProbe);
            checkUnsigned(hierarchyClassifier);
            checkUnsigned(hierarchyIntent);
            checkUnsigned(queryExpansion);
            checkUnsigned(runbookAdvisory);
            checkUnsigned(turnCompletion);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MemoryPlan(
            @JsonProperty("audit_bytes") BigInteger auditBytes,
            @JsonProperty("caches") List<CacheUse> caches,
            @JsonProperty("container_bytes") BigInteger containerBytes,
            @JsonProperty("fits") Boolean fits,
            @JsonProperty("planned_bytes") BigInteger plannedBytes,
            @JsonProperty("request_bytes") BigInteger requestBytes,
            @JsonProperty("small_bodies_bytes") BigInteger smallBodiesBytes) {
        public MemoryPlan {
            checkUnsigned(auditBytes);
            checkUnsigned(containerBytes);
            checkUnsigned(plannedBytes);
            checkUnsigned(requestBytes);
            checkUnsigned(smallBodiesBytes);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ModelComparison(
            @JsonProperty("model") String model,
            @JsonProperty("reason") String reason,
            @JsonProperty("stage") String stage) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ModelContextDto(
            @JsonProperty("estimate") String estimate,
            @JsonProperty("passages_omitted") Long passagesOmitted,
            @JsonProperty("passages_sent") Long passagesSent,
            @JsonProperty("reserved_output_tokens") Long reservedOutputTokens,
            @JsonProperty("window") String window,
            @JsonProperty("window_tokens") Long windowTokens) {
        public ModelContextDto {
            checkUnsigned(passagesOmitted);
            checkUnsigned(passagesSent);
            checkUnsigned(reservedOutputTokens);
            checkUnsigned(windowTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ModelOverrideDto(
            @JsonProperty("model") String model,
            @JsonProperty("provider") String provider,
            @JsonProperty("tier") String tier) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryAttempt(
            @JsonProperty("accounted_units") String accountedUnits,
            @JsonProperty("calculation") MonetaryCalculation calculation,
            @JsonProperty("id") String id,
            @JsonProperty("invocation_id") String invocationId,
            @JsonProperty("model") String model,
            @JsonProperty("provider") String provider,
            @JsonProperty("revision") Long revision,
            @JsonProperty("route") String route,
            @JsonProperty("submitted_at") String submittedAt,
            @JsonProperty("unresolved") Boolean unresolved,
            @JsonProperty("usage") MonetaryUsage usage) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryCalculation(
            @JsonProperty("currency") String currency,
            @JsonProperty("micro_units") String microUnits,
            @JsonProperty("missing_price") Boolean missingPrice,
            @JsonProperty("missing_usage") Boolean missingUsage,
            @JsonProperty("price_id") String priceId,
            @JsonProperty("unknown_categories") Boolean unknownCategories) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryCoverage(
            @JsonProperty("attempts") BigInteger attempts,
            @JsonProperty("missing_price") BigInteger missingPrice,
            @JsonProperty("missing_usage") BigInteger missingUsage,
            @JsonProperty("priced") BigInteger priced,
            @JsonProperty("unknown_categories") BigInteger unknownCategories,
            @JsonProperty("unresolved") BigInteger unresolved) {
        public MonetaryCoverage {
            checkUnsigned(attempts);
            checkUnsigned(missingPrice);
            checkUnsigned(missingUsage);
            checkUnsigned(priced);
            checkUnsigned(unknownCategories);
            checkUnsigned(unresolved);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryObservation(
            @JsonProperty("accounted_units") BigInteger accountedUnits,
            @JsonProperty("attempt_id") String attemptId,
            @JsonProperty("evidence_ref") String evidenceRef,
            @JsonProperty("id") String id,
            @JsonProperty("previous_revision") BigInteger previousRevision,
            @JsonProperty("price_id") String priceId,
            @JsonProperty("resolved") Boolean resolved,
            @JsonProperty("usage") MonetaryUsage usage) {
        public MonetaryObservation {
            checkUnsigned(accountedUnits);
            checkUnsigned(previousRevision);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryPrice(
            @JsonProperty("basis") String basis,
            @JsonProperty("currency") String currency,
            @JsonProperty("id") String id,
            @JsonProperty("model") String model,
            @JsonProperty("provider") String provider,
            @JsonProperty("rates") Map<String, MonetaryRate> rates,
            @JsonProperty("route") String route,
            @JsonProperty("valid_from") String validFrom,
            @JsonProperty("valid_until") String validUntil) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryPriceReceipt(
            @JsonProperty("id") String id) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryRate(
            @JsonProperty("micro_units") BigInteger microUnits,
            @JsonProperty("per_tokens") BigInteger perTokens) {
        public MonetaryRate {
            checkUnsigned(microUnits);
            checkUnsigned(perTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryReport(
            @JsonProperty("accounted_units") String accountedUnits,
            @JsonProperty("attempts") List<MonetaryAttempt> attempts,
            @JsonProperty("coverage") MonetaryCoverage coverage,
            @JsonProperty("entire_tenant_bill") Boolean entireTenantBill,
            @JsonProperty("known_subtotals_micro_units") Map<String, String> knownSubtotalsMicroUnits,
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("observed_input_tokens") String observedInputTokens,
            @JsonProperty("observed_output_tokens") String observedOutputTokens,
            @JsonProperty("scope") String scope,
            @JsonProperty("totals_scope") String totalsScope,
            @JsonProperty("unrecorded_attempts") BigInteger unrecordedAttempts) {
        public MonetaryReport {
            checkUnsigned(unrecordedAttempts);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MonetaryUsage(
            @JsonProperty("cache_read") BigInteger cacheRead,
            @JsonProperty("cache_write") BigInteger cacheWrite,
            @JsonProperty("context") BigInteger context,
            @JsonProperty("input") BigInteger input,
            @JsonProperty("output") BigInteger output,
            @JsonProperty("reasoning") BigInteger reasoning,
            @JsonProperty("unknown_categories") Boolean unknownCategories) {
        public MonetaryUsage {
            checkUnsigned(cacheRead);
            checkUnsigned(cacheWrite);
            checkUnsigned(context);
            checkUnsigned(input);
            checkUnsigned(output);
            checkUnsigned(reasoning);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record MultiCollectionDto(
            @JsonProperty("compared") List<String> compared,
            @JsonProperty("conflicts") List<CollectionConflictDto> conflicts,
            @JsonProperty("exhaustive") Boolean exhaustive,
            @JsonProperty("not_searched") List<String> notSearched,
            @JsonProperty("partial") Boolean partial,
            @JsonProperty("statements") List<AttributedStatementDto> statements,
            @JsonProperty("unverified") Long unverified) {
        public MultiCollectionDto {
            checkUnsigned(unverified);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record NamedYamlDto(
            @JsonProperty("name") String name,
            @JsonProperty("yaml") String yaml) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record OkResponse(
            @JsonProperty("ok") Boolean ok) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record OpenPromiseRequest(
            @JsonProperty("description") String description,
            @JsonProperty("due_scope") String dueScope,
            @JsonProperty("key") String key,
            @JsonProperty("kind") String kind,
            @JsonProperty("origin_scope") String originScope) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PageRegion(
            @JsonProperty("height") Double height,
            @JsonProperty("width") Double width,
            @JsonProperty("x") Double x,
            @JsonProperty("y") Double y) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PatternDetailResponse(
            @JsonProperty("decision_notes") List<String> decisionNotes,
            @JsonProperty("description") String description,
            @JsonProperty("guidance") String guidance,
            @JsonProperty("has_completion") Boolean hasCompletion,
            @JsonProperty("id") String id,
            @JsonProperty("name") String name,
            @JsonProperty("runbook_yaml") String runbookYaml,
            @JsonProperty("shapes") List<NamedYamlDto> shapes,
            @JsonProperty("start_from") String startFrom) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PatternSummaryDto(
            @JsonProperty("description") String description,
            @JsonProperty("guidance") String guidance,
            @JsonProperty("has_completion") Boolean hasCompletion,
            @JsonProperty("id") String id,
            @JsonProperty("name") String name,
            @JsonProperty("start_from") String startFrom) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PatternsResponse(
            @JsonProperty("patterns") List<PatternSummaryDto> patterns) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PostgresFeature(
            @JsonProperty("description") String description,
            @JsonProperty("id") String id,
            @JsonProperty("support") String support) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Problem(
            @JsonProperty("actual") BigInteger actual,
            @JsonProperty("detail") String detail,
            @JsonProperty("expected") BigInteger expected,
            @JsonProperty("gate_findings") List<GateFindingDto> gateFindings,
            @JsonProperty("id") String id,
            @JsonProperty("kind") String kind,
            @JsonProperty("policy_citation") String policyCitation,
            @JsonProperty("retry_action") String retryAction,
            @JsonProperty("retryable") Boolean retryable,
            @JsonProperty("shape_ref") String shapeRef,
            @JsonProperty("status") Long status,
            @JsonProperty("title") String title,
            @JsonProperty("type") String type) {
        public Problem {
            checkUnsigned(actual);
            checkUnsigned(expected);
            checkUnsigned(status);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PromiseDto(
            @JsonProperty("description") String description,
            @JsonProperty("due_scope") String dueScope,
            @JsonProperty("fulfilled_seq") BigInteger fulfilledSeq,
            @JsonProperty("id") String id,
            @JsonProperty("key") String key,
            @JsonProperty("kind") String kind,
            @JsonProperty("origin_scope") String originScope,
            @JsonProperty("seq") BigInteger seq,
            @JsonProperty("status") String status,
            @JsonProperty("version_id") String versionId) {
        public PromiseDto {
            checkUnsigned(fulfilledSeq);
            checkUnsigned(seq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PromisesResponse(
            @JsonProperty("overdue_findings") List<GateFindingDto> overdueFindings,
            @JsonProperty("promises") List<PromiseDto> promises) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ProposeClaimRequest(
            @JsonProperty("claim_type") String claimType,
            @JsonProperty("confidence") Double confidence,
            @JsonProperty("entity_id") String entityId,
            @JsonProperty("evidence") JsonNode evidence,
            @JsonProperty("expected_head") BigInteger expectedHead,
            @JsonProperty("key") String key,
            @JsonProperty("origin") ClaimOriginDto origin,
            @JsonProperty("provenance") String provenance,
            @JsonProperty("scope_path") String scopePath,
            @JsonProperty("shape_ref") String shapeRef,
            @JsonProperty("subject") String subject,
            @JsonProperty("supersedes_id") String supersedesId,
            @JsonProperty("value") String value) {
        public ProposeClaimRequest {
            checkUnsigned(expectedHead);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ProposeClaimResponse(
            @JsonProperty("claim") ClaimDto claim,
            @JsonProperty("findings") List<GateFindingDto> findings,
            @JsonProperty("head_seq") BigInteger headSeq) {
        public ProposeClaimResponse {
            checkUnsigned(headSeq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ProvenanceEnvelopeDto(
            @JsonProperty("chunk_ids") List<String> chunkIds,
            @JsonProperty("event_watermark") BigInteger eventWatermark,
            @JsonProperty("index_version") String indexVersion,
            @JsonProperty("provider_fingerprint") String providerFingerprint,
            @JsonProperty("source_content_hashes") List<String> sourceContentHashes,
            @JsonProperty("source_ids") List<String> sourceIds,
            @JsonProperty("source_paths") List<String> sourcePaths) {
        public ProvenanceEnvelopeDto {
            checkUnsigned(eventWatermark);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ProviderDiagnosticsResponse(
            @JsonProperty("config_name") String configName,
            @JsonProperty("credential_alias") String credentialAlias,
            @JsonProperty("credential_ok") Boolean credentialOk,
            @JsonProperty("credential_source") String credentialSource,
            @JsonProperty("provider") String provider) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ProviderHealthResponse(
            @JsonProperty("detail") String detail,
            @JsonProperty("endpoint_fingerprint") String endpointFingerprint,
            @JsonProperty("healthy") Boolean healthy,
            @JsonProperty("provider") String provider) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ProviderListResponse(
            @JsonProperty("providers") List<ProviderModelsDto> providers) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ProviderModelsDto(
            @JsonProperty("capable") String capable,
            @JsonProperty("credential_ok") Boolean credentialOk,
            @JsonProperty("fast") String fast,
            @JsonProperty("frontier") String frontier,
            @JsonProperty("name") String name,
            @JsonProperty("provider") String provider,
            @JsonProperty("source") String source) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Publication(
            @JsonProperty("collection") String collection,
            @JsonProperty("document_id") String documentId,
            @JsonProperty("effective_from") String effectiveFrom,
            @JsonProperty("effective_until") String effectiveUntil,
            @JsonProperty("id") String id,
            @JsonProperty("index_version") String indexVersion,
            @JsonProperty("published_at") String publishedAt,
            @JsonProperty("source_content_hash") String sourceContentHash,
            @JsonProperty("source_id") String sourceId,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PurgeEvidenceResponse(
            @JsonProperty("evidence_id") String evidenceId,
            @JsonProperty("purged") Boolean purged,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record PutSourceResponse(
            @JsonProperty("already_existed") Boolean alreadyExisted,
            @JsonProperty("bytes_len") BigInteger bytesLen,
            @JsonProperty("content_hash") String contentHash,
            @JsonProperty("document_date") String documentDate,
            @JsonProperty("document_date_removed") Boolean documentDateRemoved,
            @JsonProperty("source_id") String sourceId) {
        public PutSourceResponse {
            checkUnsigned(bytesLen);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record QueryPolicy(
            @JsonProperty("allow_external_processing") Boolean allowExternalProcessing,
            @JsonProperty("candidates_per_index") BigInteger candidatesPerIndex,
            @JsonProperty("enabled") Boolean enabled,
            @JsonProperty("historical_access_level") Integer historicalAccessLevel,
            @JsonProperty("max_context_characters") BigInteger maxContextCharacters,
            @JsonProperty("max_output_tokens") Long maxOutputTokens,
            @JsonProperty("max_passages") BigInteger maxPassages,
            @JsonProperty("model_routes") List<AccessModelRoute> modelRoutes,
            @JsonProperty("provider") String provider,
            @JsonProperty("retrieval_concurrency") BigInteger retrievalConcurrency,
            @JsonProperty("tier") String tier) {
        public QueryPolicy {
            checkUnsigned(candidatesPerIndex);
            checkUnsigned(maxContextCharacters);
            checkUnsigned(maxOutputTokens);
            checkUnsigned(maxPassages);
            checkUnsigned(retrievalConcurrency);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record QuotaChange(
            @JsonProperty("application_id") String applicationId,
            @JsonProperty("clear") Boolean clear,
            @JsonProperty("quota") String quota,
            @JsonProperty("revision") Long revision,
            @JsonProperty("value") Long value) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReadExecutionDto(
            @JsonProperty("stages") List<SearchStageDto> stages,
            @JsonProperty("version") Long version) {
        public ReadExecutionDto {
            checkUnsigned(version);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReadyLimits(
            @JsonProperty("max_batch_tokens") BigInteger maxBatchTokens,
            @JsonProperty("max_body_bytes") BigInteger maxBodyBytes,
            @JsonProperty("max_input_tokens") BigInteger maxInputTokens,
            @JsonProperty("max_items") BigInteger maxItems) {
        public ReadyLimits {
            checkUnsigned(maxBatchTokens);
            checkUnsigned(maxBodyBytes);
            checkUnsigned(maxInputTokens);
            checkUnsigned(maxItems);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReadyStage(
            @JsonProperty("backend") String backend,
            @JsonProperty("dimensions") BigInteger dimensions,
            @JsonProperty("limits") ReadyLimits limits,
            @JsonProperty("manifest_sha256") String manifestSha256,
            @JsonProperty("model") String model,
            @JsonProperty("retrieval_model") Boolean retrievalModel,
            @JsonProperty("stage") String stage) {
        public ReadyStage {
            checkUnsigned(dimensions);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RecordContent(
            @JsonProperty("answer") FeedbackSnapshot answer,
            @JsonProperty("vocabulary") VocabularyProposal vocabulary) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RecordCountsRequest(
            @JsonProperty("budget") BigInteger budget,
            @JsonProperty("count") BigInteger count,
            @JsonProperty("key") String key,
            @JsonProperty("scope_path") String scopePath) {
        public RecordCountsRequest {
            checkUnsigned(budget);
            checkUnsigned(count);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RecordFindingsRequest(
            @JsonProperty("findings") List<GateFindingDto> findings) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RecordFindingsResponse(
            @JsonProperty("recorded") BigInteger recorded,
            @JsonProperty("seq") BigInteger seq,
            @JsonProperty("skipped_duplicates") BigInteger skippedDuplicates) {
        public RecordFindingsResponse {
            checkUnsigned(recorded);
            checkUnsigned(seq);
            checkUnsigned(skippedDuplicates);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RecordIngestRequest(
            @JsonProperty("content_hash") String contentHash,
            @JsonProperty("shape_ref") String shapeRef) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RecordIngestResponse(
            @JsonProperty("event_id") String eventId,
            @JsonProperty("seq") BigInteger seq) {
        public RecordIngestResponse {
            checkUnsigned(seq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RecordLink(
            @JsonProperty("corrects") Long corrects,
            @JsonProperty("withdraws") Long withdraws) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Registration(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("compartments") List<String> compartments,
            @JsonProperty("expires_at") Long expiresAt,
            @JsonProperty("grant_kind") String grantKind,
            @JsonProperty("max_ttl_secs") BigInteger maxTtlSecs,
            @JsonProperty("name") String name,
            @JsonProperty("owner") String owner,
            @JsonProperty("runbooks") List<String> runbooks,
            @JsonProperty("scopes") List<String> scopes) {
        public Registration {
            checkUnsigned(maxTtlSecs);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RemovalConfirmRequest(
            @JsonProperty("removal_id") String removalId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RemovalConfirmResponse(
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("status") String status) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RemovalRequestResponse(
            @JsonProperty("expires_at") String expiresAt,
            @JsonProperty("removal_id") String removalId,
            @JsonProperty("runbook_ref") String runbookRef) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReplicaMembership(
            @JsonProperty("environment_id") String environmentId,
            @JsonProperty("exceeds_configured") Boolean exceedsConfigured,
            @JsonProperty("mcp_generation_policy_mismatch") Boolean mcpGenerationPolicyMismatch,
            @JsonProperty("mcp_set_policy_mismatch") Boolean mcpSetPolicyMismatch,
            @JsonProperty("mcp_tool_sets_file_mismatch") Boolean mcpToolSetsFileMismatch,
            @JsonProperty("quota_configuration_mismatch") Boolean quotaConfigurationMismatch,
            @JsonProperty("quota_setting_missing") List<String> quotaSettingMissing,
            @JsonProperty("reason") String reason,
            @JsonProperty("replicas") List<LiveReplica> replicas,
            @JsonProperty("status") String status,
            @JsonProperty("unconfirmed") List<LiveReplica> unconfirmed) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Report(
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("rows") List<ConsoleAction> rows) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RetrievalRolloutDto(
            @JsonProperty("generation") Long generation,
            @JsonProperty("prewarm_staged") Boolean prewarmStaged,
            @JsonProperty("required_versions_policy") String requiredVersionsPolicy,
            @JsonProperty("scope_id") String scopeId,
            @JsonProperty("scope_kind") String scopeKind,
            @JsonProperty("serving") String serving) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RetrievalRolloutSetRequest(
            @JsonProperty("expected_generation") Long expectedGeneration,
            @JsonProperty("prewarm_staged") Boolean prewarmStaged,
            @JsonProperty("reason") String reason,
            @JsonProperty("required_versions_policy") String requiredVersionsPolicy,
            @JsonProperty("scope_id") String scopeId,
            @JsonProperty("scope_kind") String scopeKind,
            @JsonProperty("serving") String serving) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReviewAction(
            @JsonProperty("action") String action,
            @JsonProperty("actor") String actor,
            @JsonProperty("actor_kind") String actorKind,
            @JsonProperty("asserted") Boolean asserted,
            @JsonProperty("at") String at,
            @JsonProperty("author_kind") String authorKind,
            @JsonProperty("author_unknown") Boolean authorUnknown,
            @JsonProperty("decision") String decision,
            @JsonProperty("expected_head") Long expectedHead,
            @JsonProperty("head") Long head,
            @JsonProperty("issuer") String issuer,
            @JsonProperty("reason") String reason,
            @JsonProperty("separation_checked") Boolean separationChecked,
            @JsonProperty("superseding_claim") String supersedingClaim,
            @JsonProperty("vocabulary_revision") Long vocabularyRevision) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReviewChange(
            @JsonProperty("action") String action,
            @JsonProperty("decision") String decision,
            @JsonProperty("expected_head") Long expectedHead,
            @JsonProperty("reason") String reason,
            @JsonProperty("superseding_claim") String supersedingClaim,
            @JsonProperty("vocabulary_revision") Long vocabularyRevision) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReviewDetail(
            @JsonProperty("history") List<ReviewAction> history,
            @JsonProperty("item") ReviewItem item,
            @JsonProperty("next_before") Long nextBefore,
            @JsonProperty("subject") JsonNode subject) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReviewItem(
            @JsonProperty("assignee") String assignee,
            @JsonProperty("author") String author,
            @JsonProperty("author_kind") String authorKind,
            @JsonProperty("author_unknown") Boolean authorUnknown,
            @JsonProperty("collections") List<String> collections,
            @JsonProperty("ended_by") String endedBy,
            @JsonProperty("head") Long head,
            @JsonProperty("id") String id,
            @JsonProperty("kind") String kind,
            @JsonProperty("separation_checked") Boolean separationChecked,
            @JsonProperty("state") String state,
            @JsonProperty("version_id") String versionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ReviewPage(
            @JsonProperty("items") List<ReviewItem> items,
            @JsonProperty("next_cursor") String nextCursor) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RevokeTokenResponse(
            @JsonProperty("jti") String jti,
            @JsonProperty("revocation_check_enabled") Boolean revocationCheckEnabled,
            @JsonProperty("revoked") Boolean revoked) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunStatusResponse(
            @JsonProperty("run_id") String runId,
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("state") String state,
            @JsonProperty("steps") List<RunbookStepDto> steps,
            @JsonProperty("version_id") String versionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbookCollectionDto(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("active_index") String activeIndex,
            @JsonProperty("collection_id") String collectionId,
            @JsonProperty("compartments") List<String> compartments,
            @JsonProperty("name") String name,
            @JsonProperty("shape_ref") String shapeRef,
            @JsonProperty("source_count") Long sourceCount) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbookInfoResponse(
            @JsonProperty("collections") List<RunbookCollectionDto> collections,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("has_completion") Boolean hasCompletion,
            @JsonProperty("models") JsonNode models,
            @JsonProperty("name") String name,
            @JsonProperty("retrieval") JsonNode retrieval,
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("status") String status,
            @JsonProperty("version") Long version,
            @JsonProperty("versions") List<String> versions) {
        public RunbookInfoResponse {
            checkUnsigned(version);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbookReportResponse(
            @JsonProperty("runs") List<RunbookRunsRow> runs,
            @JsonProperty("steps") List<RunbookStepsRow> steps,
            @JsonProperty("window") String window) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbookRunResponse(
            @JsonProperty("run_id") String runId,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbookRunsRow(
            @JsonProperty("avg_wall_ms") Double avgWallMs,
            @JsonProperty("runs") Long runs,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbookStepDto(
            @JsonProperty("detail") JsonNode detail,
            @JsonProperty("name") String name,
            @JsonProperty("ordinal") Long ordinal,
            @JsonProperty("state") String state) {
        public RunbookStepDto {
            checkUnsigned(ordinal);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbookStepsRow(
            @JsonProperty("state") String state,
            @JsonProperty("steps") Long steps) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbookSummaryDto(
            @JsonProperty("collections") List<RunbookCollectionDto> collections,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("min_access_level") Integer minAccessLevel,
            @JsonProperty("name") String name,
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("status") String status,
            @JsonProperty("version") Long version) {
        public RunbookSummaryDto {
            checkUnsigned(version);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record RunbooksResponse(
            @JsonProperty("runbooks") List<RunbookSummaryDto> runbooks) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Sampling(
            @JsonProperty("balance_document_types") Boolean balanceDocumentTypes,
            @JsonProperty("characters_per_document") BigInteger charactersPerDocument,
            @JsonProperty("document_count") BigInteger documentCount,
            @JsonProperty("media_types") List<String> mediaTypes) {
        public Sampling {
            checkUnsigned(charactersPerDocument);
            checkUnsigned(documentCount);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ScaleReport(
            @JsonProperty("admission") List<AdmissionPoolUsage> admission,
            @JsonProperty("build_queue") BuildQueueReport buildQueue,
            @JsonProperty("builder_enabled") Boolean builderEnabled,
            @JsonProperty("db_pool") DbPoolUsage dbPool,
            @JsonProperty("instance_id") String instanceId,
            @JsonProperty("memory") MemoryPlan memory,
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("observed_replicas") Long observedReplicas,
            @JsonProperty("replica_count") Long replicaCount,
            @JsonProperty("replica_membership") ReplicaMembership replicaMembership,
            @JsonProperty("search_servers") SearchServersReport searchServers,
            @JsonProperty("sizing") Sizing sizing,
            @JsonProperty("version") String version) {
        public ScaleReport {
            checkUnsigned(observedReplicas);
            checkUnsigned(replicaCount);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SealEvidenceRequest(
            @JsonProperty("bytes_base64") String bytesBase64,
            @JsonProperty("manifest") JsonNode manifest) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SealEvidenceResponse(
            @JsonProperty("created") Boolean created,
            @JsonProperty("evidence_id") String evidenceId,
            @JsonProperty("grant") EvidenceGrantDto grant,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchExecutionDto(
            @JsonProperty("engine") String engine,
            @JsonProperty("legs") List<SearchLegDto> legs,
            @JsonProperty("lexical_domain") String lexicalDomain,
            @JsonProperty("stages") List<SearchStageDto> stages,
            @JsonProperty("version") Long version) {
        public SearchExecutionDto {
            checkUnsigned(version);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchGroup(
            @JsonProperty("bytes") Long bytes,
            @JsonProperty("free_disk_bytes") Long freeDiskBytes,
            @JsonProperty("largest_part_bytes") Long largestPartBytes,
            @JsonProperty("listed") Long listed,
            @JsonProperty("name") String name,
            @JsonProperty("ready") Long ready) {
        public SearchGroup {
            checkUnsigned(listed);
            checkUnsigned(ready);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchGroupList(
            @JsonProperty("complete") Boolean complete,
            @JsonProperty("digest") String digest,
            @JsonProperty("name") String name) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchHitDto(
            @JsonProperty("chunk_id") String chunkId,
            @JsonProperty("lexical_rank") Long lexicalRank,
            @JsonProperty("lexical_score") Double lexicalScore,
            @JsonProperty("metadata") JsonNode metadata,
            @JsonProperty("score") Double score,
            @JsonProperty("source_content_hash") String sourceContentHash,
            @JsonProperty("source_id") String sourceId,
            @JsonProperty("source_path") String sourcePath,
            @JsonProperty("text") String text,
            @JsonProperty("vector_distance") Double vectorDistance,
            @JsonProperty("vector_rank") Long vectorRank) {
        public SearchHitDto {
            checkUnsigned(lexicalRank);
            checkUnsigned(vectorRank);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchLegDto(
            @JsonProperty("candidate_limit") BigInteger candidateLimit,
            @JsonProperty("exhausted") Boolean exhausted,
            @JsonProperty("fetched") BigInteger fetched,
            @JsonProperty("leg") String leg) {
        public SearchLegDto {
            checkUnsigned(candidateLimit);
            checkUnsigned(fetched);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchRequest(
            @JsonProperty("disclose_execution") Boolean discloseExecution,
            @JsonProperty("filter") JsonNode filter,
            @JsonProperty("index_version") String indexVersion,
            @JsonProperty("query") String query,
            @JsonProperty("shape_ref") String shapeRef,
            @JsonProperty("top_k") Long topK) {
        public SearchRequest {
            checkUnsigned(topK);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchResponse(
            @JsonProperty("envelope") ProvenanceEnvelopeDto envelope,
            @JsonProperty("hits") List<SearchHitDto> hits) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchServersReport(
            @JsonProperty("groups") List<SearchGroup> groups,
            @JsonProperty("listed") Long listed,
            @JsonProperty("lists") List<SearchGroupList> lists,
            @JsonProperty("live") List<LiveSearchServer> live,
            @JsonProperty("status") String status,
            @JsonProperty("waiting") List<WaitingVersion> waiting,
            @JsonProperty("warnings") List<String> warnings) {
        public SearchServersReport {
            checkUnsigned(listed);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SearchStageDto(
            @JsonProperty("applied") Boolean applied,
            @JsonProperty("collection") String collection,
            @JsonProperty("fallback") String fallback,
            @JsonProperty("identity") String identity,
            @JsonProperty("policy") String policy,
            @JsonProperty("policy_revision") BigInteger policyRevision,
            @JsonProperty("reason") String reason,
            @JsonProperty("scored") BigInteger scored,
            @JsonProperty("stage") String stage,
            @JsonProperty("state") String state) {
        public SearchStageDto {
            checkUnsigned(policyRevision);
            checkUnsigned(scored);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SectionDto(
            @JsonProperty("body") String body,
            @JsonProperty("title") String title) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ServedModel(
            @JsonProperty("dimensions") BigInteger dimensions,
            @JsonProperty("id") String id,
            @JsonProperty("retrieval_model") Boolean retrievalModel,
            @JsonProperty("stage") String stage) {
        public ServedModel {
            checkUnsigned(dimensions);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SessionHoldList(
            @JsonProperty("holds") List<SessionHoldRecord> holds,
            @JsonProperty("next") String next) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SessionHoldRecord(
            @JsonProperty("end_reason") String endReason,
            @JsonProperty("ended_at") String endedAt,
            @JsonProperty("ended_by") String endedBy,
            @JsonProperty("reason") String reason,
            @JsonProperty("session_id") String sessionId,
            @JsonProperty("set_at") String setAt,
            @JsonProperty("set_by") String setBy) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SessionHoldRequest(
            @JsonProperty("action") String action,
            @JsonProperty("reason") String reason,
            @JsonProperty("session_id") String sessionId) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SessionResponse(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("compartments") List<String> compartments,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("runbook_ref") String runbookRef,
            @JsonProperty("session_id") String sessionId,
            @JsonProperty("state") String state,
            @JsonProperty("turns") List<SessionTurnDto> turns,
            @JsonProperty("uid") String uid) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SessionTurnDto(
            @JsonProperty("collections_searched") List<String> collectionsSearched,
            @JsonProperty("completion") JsonNode completion,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("envelope") JsonNode envelope,
            @JsonProperty("hits") JsonNode hits,
            @JsonProperty("ordinal") Long ordinal,
            @JsonProperty("query") String query,
            @JsonProperty("skipped") List<SkippedCollectionDto> skipped) {
        public SessionTurnDto {
            checkUnsigned(ordinal);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SessionsBucket(
            @JsonProperty("active_uids") Long activeUids,
            @JsonProperty("bucket") String bucket,
            @JsonProperty("sessions_opened") Long sessionsOpened,
            @JsonProperty("turns") Long turns) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SessionsReportResponse(
            @JsonProperty("bucket_seconds") Long bucketSeconds,
            @JsonProperty("buckets") List<SessionsBucket> buckets,
            @JsonProperty("window") String window) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Sizing(
            @JsonProperty("database") ConnectionPlan database,
            @JsonProperty("processors") Long processors,
            @JsonProperty("requests_per_plane") BigInteger requestsPerPlane,
            @JsonProperty("requests_source") String requestsSource) {
        public Sizing {
            checkUnsigned(processors);
            checkUnsigned(requestsPerPlane);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SkippedCollectionDto(
            @JsonProperty("collection") String collection,
            @JsonProperty("reason") String reason) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SourceInfoDto(
            @JsonProperty("blob_uri") String blobUri,
            @JsonProperty("bytes_len") BigInteger bytesLen,
            @JsonProperty("content_hash") String contentHash,
            @JsonProperty("created_at") String createdAt,
            @JsonProperty("document_date") String documentDate,
            @JsonProperty("extraction_method") String extractionMethod,
            @JsonProperty("extraction_status") String extractionStatus,
            @JsonProperty("filename") String filename,
            @JsonProperty("media_type") String mediaType,
            @JsonProperty("source_id") String sourceId,
            @JsonProperty("storage_backend") String storageBackend) {
        public SourceInfoDto {
            checkUnsigned(bytesLen);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SourceReference(
            @JsonProperty("chunk_id") String chunkId,
            @JsonProperty("collection_id") String collectionId,
            @JsonProperty("collection_name") String collectionName,
            @JsonProperty("id") String id,
            @JsonProperty("index_version") String indexVersion,
            @JsonProperty("metadata") JsonNode metadata,
            @JsonProperty("page") BigInteger page,
            @JsonProperty("page_basis") String pageBasis,
            @JsonProperty("page_missing") String pageMissing,
            @JsonProperty("parent_collection_id") String parentCollectionId,
            @JsonProperty("publication_id") String publicationId,
            @JsonProperty("region") PageRegion region,
            @JsonProperty("region_missing") String regionMissing,
            @JsonProperty("regions") List<PageRegion> regions,
            @JsonProperty("source_content_hash") String sourceContentHash,
            @JsonProperty("source_id") String sourceId,
            @JsonProperty("source_path") String sourcePath) {
        public SourceReference {
            checkUnsigned(page);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SourceRetentionList(
            @JsonProperty("next") String next,
            @JsonProperty("records") List<SourceRetentionRecord> records) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SourceRetentionRecord(
            @JsonProperty("cleanup_blocked") String cleanupBlocked,
            @JsonProperty("cleanup_state") String cleanupState,
            @JsonProperty("denied") Boolean denied,
            @JsonProperty("hold") Boolean hold,
            @JsonProperty("path") String path,
            @JsonProperty("source_id") String sourceId,
            @JsonProperty("updated_at") String updatedAt) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SourceRetentionRequest(
            @JsonProperty("action") String action,
            @JsonProperty("path") String path) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StandbyPlan(
            @JsonProperty("planned_connections") BigInteger plannedConnections,
            @JsonProperty("pool_connections") Long poolConnections,
            @JsonProperty("update_connections") BigInteger updateConnections) {
        public StandbyPlan {
            checkUnsigned(plannedConnections);
            checkUnsigned(poolConnections);
            checkUnsigned(updateConnections);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StatementLimitsDto(
            @JsonProperty("supported") Double supported,
            @JsonProperty("weak") Double weak) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StatementResultDto(
            @JsonProperty("end") Long end,
            @JsonProperty("limits") StatementLimitsDto limits,
            @JsonProperty("model_revision") String modelRevision,
            @JsonProperty("passages") Long passages,
            @JsonProperty("reason") String reason,
            @JsonProperty("result") String result,
            @JsonProperty("start") Long start) {
        public StatementResultDto {
            checkUnsigned(end);
            checkUnsigned(passages);
            checkUnsigned(start);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StatementSupportDto(
            @JsonProperty("mode") String mode,
            @JsonProperty("not_checked") Long notChecked,
            @JsonProperty("not_statement") Long notStatement,
            @JsonProperty("refused") Boolean refused,
            @JsonProperty("results") List<StatementResultDto> results,
            @JsonProperty("supported") Long supported,
            @JsonProperty("unsupported") Long unsupported,
            @JsonProperty("weak") Long weak) {
        public StatementSupportDto {
            checkUnsigned(notChecked);
            checkUnsigned(notStatement);
            checkUnsigned(supported);
            checkUnsigned(unsupported);
            checkUnsigned(weak);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StatusCheckReadiness(
            @JsonProperty("data") StatusCheckReadinessData data,
            @JsonProperty("detail") String detail,
            @JsonProperty("reason") String reason,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StatusCheckReadinessData(
            @JsonProperty("stages") List<ReadyStage> stages,
            @JsonProperty("version") String version) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StatusCheckServedModels(
            @JsonProperty("data") StatusCheckServedModelsData data,
            @JsonProperty("detail") String detail,
            @JsonProperty("reason") String reason,
            @JsonProperty("state") String state) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StatusCheckServedModelsData(
            @JsonProperty("data") List<ServedModel> data) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record StoredFindingDto(
            @JsonProperty("finding") GateFindingDto finding,
            @JsonProperty("seq") BigInteger seq) {
        public StoredFindingDto {
            checkUnsigned(seq);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record SuggestionDto(
            @JsonProperty("patch_hint") String patchHint,
            @JsonProperty("rationale") String rationale,
            @JsonProperty("title") String title) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TimeseriesBucket(
            @JsonProperty("bucket") String bucket,
            @JsonProperty("errors_4xx") Long errors4xx,
            @JsonProperty("errors_5xx") Long errors5xx,
            @JsonProperty("p50_latency_ms") Double p50LatencyMs,
            @JsonProperty("p95_latency_ms") Double p95LatencyMs,
            @JsonProperty("requests") Long requests) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TimeseriesResponse(
            @JsonProperty("bucket_seconds") Long bucketSeconds,
            @JsonProperty("buckets") List<TimeseriesBucket> buckets,
            @JsonProperty("plane") String plane,
            @JsonProperty("window") String window) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TokenInfoDto(
            @JsonProperty("access_level") Integer accessLevel,
            @JsonProperty("compartments") List<String> compartments,
            @JsonProperty("expires_at") String expiresAt,
            @JsonProperty("issued_at") String issuedAt,
            @JsonProperty("issued_by") String issuedBy,
            @JsonProperty("jti") String jti,
            @JsonProperty("mcp_sets") List<String> mcpSets,
            @JsonProperty("revoked_at") String revokedAt,
            @JsonProperty("runbook_refs") List<String> runbookRefs,
            @JsonProperty("scopes") List<String> scopes,
            @JsonProperty("uid") String uid) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TokensResponse(
            @JsonProperty("tokens") List<TokenInfoDto> tokens,
            @JsonProperty("truncated") Boolean truncated) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TurnCompletionDto(
            @JsonProperty("certification") CertificationDto certification,
            @JsonProperty("input_tokens") BigInteger inputTokens,
            @JsonProperty("model") String model,
            @JsonProperty("model_context") ModelContextDto modelContext,
            @JsonProperty("multi_collection") MultiCollectionDto multiCollection,
            @JsonProperty("output_tokens") BigInteger outputTokens,
            @JsonProperty("provider") String provider,
            @JsonProperty("statement_support") StatementSupportDto statementSupport,
            @JsonProperty("text") String text,
            @JsonProperty("verification") TurnVerificationDto verification,
            @JsonProperty("was_override") Boolean wasOverride) {
        public TurnCompletionDto {
            checkUnsigned(inputTokens);
            checkUnsigned(outputTokens);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TurnCoverageDto(
            @JsonProperty("complete") Boolean complete,
            @JsonProperty("members") List<CollectionOutcomeDto> members,
            @JsonProperty("policy") String policy,
            @JsonProperty("withheld_claims") List<String> withheldClaims) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TurnHitDto(
            @JsonProperty("chunk_id") String chunkId,
            @JsonProperty("collection") String collection,
            @JsonProperty("score") Double score,
            @JsonProperty("source_content_hash") String sourceContentHash,
            @JsonProperty("source_id") String sourceId,
            @JsonProperty("source_path") String sourcePath,
            @JsonProperty("text") String text) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TurnIndex(
            @JsonProperty("collection") String collection,
            @JsonProperty("index_version") String indexVersion) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TurnProgressEvent(
            @JsonProperty("attempt") Long attempt,
            @JsonProperty("block") String block,
            @JsonProperty("checks") List<String> checks,
            @JsonProperty("collection") String collection,
            @JsonProperty("collections") List<String> collections,
            @JsonProperty("completeness_available") Boolean completenessAvailable,
            @JsonProperty("context_chars") Long contextChars,
            @JsonProperty("disclosed_conflicts") Long disclosedConflicts,
            @JsonProperty("elapsed_ms") BigInteger elapsedMs,
            @JsonProperty("hits") Long hits,
            @JsonProperty("input_tokens") BigInteger inputTokens,
            @JsonProperty("intent_explicit") Boolean intentExplicit,
            @JsonProperty("intent_kind") String intentKind,
            @JsonProperty("layer") String layer,
            @JsonProperty("layers") List<String> layers,
            @JsonProperty("layers_dropped") List<String> layersDropped,
            @JsonProperty("layers_used") Long layersUsed,
            @JsonProperty("model") String model,
            @JsonProperty("outcome") String outcome,
            @JsonProperty("output_tokens") BigInteger outputTokens,
            @JsonProperty("probed") Long probed,
            @JsonProperty("profile") String profile,
            @JsonProperty("provider") String provider,
            @JsonProperty("reason") String reason,
            @JsonProperty("refusal_code") String refusalCode,
            @JsonProperty("requirement") String requirement,
            @JsonProperty("role") String role,
            @JsonProperty("selected") Long selected,
            @JsonProperty("skipped") Boolean skipped,
            @JsonProperty("source") String source,
            @JsonProperty("stage") String stage,
            @JsonProperty("supports_completeness") Boolean supportsCompleteness,
            @JsonProperty("terms") List<String> terms,
            @JsonProperty("tier") String tier,
            @JsonProperty("truncated") Boolean truncated,
            @JsonProperty("violations") Long violations,
            @JsonProperty("was_override") Boolean wasOverride) {
        public TurnProgressEvent {
            checkUnsigned(attempt);
            checkUnsigned(contextChars);
            checkUnsigned(disclosedConflicts);
            checkUnsigned(elapsedMs);
            checkUnsigned(hits);
            checkUnsigned(inputTokens);
            checkUnsigned(layersUsed);
            checkUnsigned(outputTokens);
            checkUnsigned(probed);
            checkUnsigned(selected);
            checkUnsigned(violations);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TurnRequest(
            @JsonProperty("collection_availability") String collectionAvailability,
            @JsonProperty("complete") Boolean complete,
            @JsonProperty("decline_certified") Boolean declineCertified,
            @JsonProperty("filter") JsonNode filter,
            @JsonProperty("model_override") ModelOverrideDto modelOverride,
            @JsonProperty("query") String query,
            @JsonProperty("research_profile") String researchProfile,
            @JsonProperty("top_k") Long topK) {
        public TurnRequest {
            checkUnsigned(topK);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TurnResponse(
            @JsonProperty("collections_searched") List<String> collectionsSearched,
            @JsonProperty("completion") TurnCompletionDto completion,
            @JsonProperty("envelopes") List<CollectionEnvelopeDto> envelopes,
            @JsonProperty("hierarchy") EvidenceHierarchyDecisionDto hierarchy,
            @JsonProperty("hits") List<TurnHitDto> hits,
            @JsonProperty("ordinal") Long ordinal,
            @JsonProperty("session_id") String sessionId,
            @JsonProperty("shortened_stages") List<String> shortenedStages,
            @JsonProperty("skipped") List<String> skipped) {
        public TurnResponse {
            checkUnsigned(ordinal);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record TurnVerificationDto(
            @JsonProperty("checks") List<String> checks,
            @JsonProperty("first_pass_violations") List<String> firstPassViolations,
            @JsonProperty("retries") Long retries,
            @JsonProperty("violations") List<String> violations) {
        public TurnVerificationDto {
            checkUnsigned(retries);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record UpdateAnswersRequest(
            @JsonProperty("answers") JsonNode answers,
            @JsonProperty("materialize") Boolean materialize) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Usage(
            @JsonProperty("quota") String quota,
            @JsonProperty("revision") Long revision,
            @JsonProperty("used") Long used,
            @JsonProperty("value") Long value) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record UsageResponse(
            @JsonProperty("from") String from,
            @JsonProperty("group_by") String groupBy,
            @JsonProperty("next_cursor") String nextCursor,
            @JsonProperty("rows") List<UsageRow> rows,
            @JsonProperty("to") String to,
            @JsonProperty("turns_complete_from") String turnsCompleteFrom) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record UsageRow(
            @JsonProperty("avg_latency_ms") Double avgLatencyMs,
            @JsonProperty("certified_answers") Long certifiedAnswers,
            @JsonProperty("completion_input_tokens") Long completionInputTokens,
            @JsonProperty("completion_input_tokens_exact") String completionInputTokensExact,
            @JsonProperty("completion_output_tokens") Long completionOutputTokens,
            @JsonProperty("completion_output_tokens_exact") String completionOutputTokensExact,
            @JsonProperty("interactions") Long interactions,
            @JsonProperty("key") String key,
            @JsonProperty("turns") Long turns) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ValidateRunbookResponse(
            @JsonProperty("findings") List<ValidationFindingDto> findings,
            @JsonProperty("suggest_note") String suggestNote,
            @JsonProperty("suggestions") List<SuggestionDto> suggestions,
            @JsonProperty("valid") Boolean valid) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record ValidationFindingDto(
            @JsonProperty("code") String code,
            @JsonProperty("message") String message,
            @JsonProperty("path") String path,
            @JsonProperty("severity") String severity) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VersionInfo(
            @JsonProperty("name") String name,
            @JsonProperty("planes") JsonNode planes,
            @JsonProperty("version") String version) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record Vocabulary(
            @JsonProperty("auto_generate") Boolean autoGenerate,
            @JsonProperty("corpus_fingerprint") String corpusFingerprint,
            @JsonProperty("enabled") Boolean enabled,
            @JsonProperty("groups") List<List<String>> groups,
            @JsonProperty("origin") String origin,
            @JsonProperty("revision") Long revision,
            @JsonProperty("sampled_sources") List<String> sampledSources,
            @JsonProperty("sampling") Sampling sampling,
            @JsonProperty("status") String status) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VocabularyPatch(
            @JsonProperty("auto_generate") Boolean autoGenerate,
            @JsonProperty("enabled") Boolean enabled,
            @JsonProperty("group_offset") BigInteger groupOffset,
            @JsonProperty("group_remove_count") BigInteger groupRemoveCount,
            @JsonProperty("groups") List<List<String>> groups,
            @JsonProperty("revision") Long revision) {
        public VocabularyPatch {
            checkUnsigned(groupOffset);
            checkUnsigned(groupRemoveCount);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VocabularyProposal(
            @JsonProperty("collection_id") String collectionId,
            @JsonProperty("groups") List<List<String>> groups,
            @JsonProperty("link") RecordLink link,
            @JsonProperty("reason") String reason,
            @JsonProperty("revision") Long revision) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VocabularyRefresh(
            @JsonProperty("revision") Long revision,
            @JsonProperty("source_ids") List<String> sourceIds) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VocabularyRevision(
            @JsonProperty("revision") Long revision) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VocabularySearchRequest(
            @JsonProperty("collection") String collection,
            @JsonProperty("disclose_execution") Boolean discloseExecution,
            @JsonProperty("filter") JsonNode filter,
            @JsonProperty("index_version") String indexVersion,
            @JsonProperty("query") String query,
            @JsonProperty("top_k") Long topK,
            @JsonProperty("vocabulary_collection") String vocabularyCollection) {
        public VocabularySearchRequest {
            checkUnsigned(topK);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VocabularySearchResponse(
            @JsonProperty("documents_without_metadata_left_out") Boolean documentsWithoutMetadataLeftOut,
            @JsonProperty("envelope") ProvenanceEnvelopeDto envelope,
            @JsonProperty("execution") SearchExecutionDto execution,
            @JsonProperty("expanded_query") String expandedQuery,
            @JsonProperty("filter") JsonNode filter,
            @JsonProperty("hits") List<SearchHitDto> hits,
            @JsonProperty("shortened_stages") List<String> shortenedStages,
            @JsonProperty("vocabulary_revision") Long vocabularyRevision,
            @JsonProperty("vocabulary_truncated") Boolean vocabularyTruncated) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VocabularySettings(
            @JsonProperty("auto_generate") Boolean autoGenerate,
            @JsonProperty("max_groups") BigInteger maxGroups,
            @JsonProperty("provider") String provider,
            @JsonProperty("revision") Long revision,
            @JsonProperty("sampling") Sampling sampling,
            @JsonProperty("tier") String tier) {
        public VocabularySettings {
            checkUnsigned(maxGroups);
        }
    }

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record VocabularyUpdate(
            @JsonProperty("auto_generate") Boolean autoGenerate,
            @JsonProperty("enabled") Boolean enabled,
            @JsonProperty("groups") List<List<String>> groups,
            @JsonProperty("revision") Long revision,
            @JsonProperty("sampling") Sampling sampling) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record WaitingVersion(
            @JsonProperty("activates") Boolean activates,
            @JsonProperty("ended_because") String endedBecause,
            @JsonProperty("index_version_id") String indexVersionId,
            @JsonProperty("scope_id") String scopeId,
            @JsonProperty("scope_kind") String scopeKind,
            @JsonProperty("seconds") Double seconds) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record WithdrawAnswer(
            @JsonProperty("reason") String reason) {}

    @JsonIgnoreProperties(ignoreUnknown = true)
    public record WorkloadBinding(
            @JsonProperty("authorized_party") String authorizedParty,
            @JsonProperty("expires_at") Long expiresAt,
            @JsonProperty("issuer") String issuer,
            @JsonProperty("stable_id") String stableId,
            @JsonProperty("subject") String subject) {}
}
