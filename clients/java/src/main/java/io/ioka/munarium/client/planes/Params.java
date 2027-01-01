// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.planes;

import com.fasterxml.jackson.databind.JsonNode;
import io.ioka.munarium.client.model.SessionsApi.ModelOverride;
import java.io.ByteArrayInputStream;
import java.io.InputStream;
import java.util.List;

/**
 * Option records for plane methods with optional/filter arguments. Every
 * record has a minimal static factory; use the canonical constructor for the
 * long tail. {@code null} always means "not sent".
 */
public final class Params {
    private Params() {}

    /** Query options for {@code query.facts}. */
    public record FactsQuery(
            String scopePrefix, Long asOfSeq, List<String> statuses, Integer limit) {
        public static FactsQuery all() {
            return new FactsQuery(null, null, List.of(), null);
        }

        public static FactsQuery atSeq(long asOfSeq) {
            return new FactsQuery(null, asOfSeq, List.of(), null);
        }
    }

    /** Query options for {@code query.composeContext}. */
    public record ContextQuery(String scope, Long budgetTokens, Integer factLimit, Long asOfSeq) {
        public static ContextQuery defaults() {
            return new ContextQuery(null, null, null, null);
        }
    }

    /** Query options for {@code query.findings} (info | warn | block). */
    public record FindingsQuery(Long asOfSeq, String severity, String ruleId, Integer limit) {
        public static FindingsQuery all() {
            return new FindingsQuery(null, null, null, null);
        }

        public static FindingsQuery severity(String severity) {
            return new FindingsQuery(null, severity, null, null);
        }
    }

    /**
     * Hybrid search request. {@code discloseExecution} (ClearView R1): {@code true} asks the server to
     * add an {@code execution} disclosure to the result. Null is not sent, so
     * an existing caller's request bytes are unchanged.
     */
    public record SearchQuery(
            String query,
            String shapeRef,
            Integer topK,
            String indexVersion,
            JsonNode filter,
            Boolean discloseExecution) {
        /** The 1.4 component list: no execution disclosure requested. */
        public SearchQuery(
                String query, String shapeRef, Integer topK, String indexVersion, JsonNode filter) {
            this(query, shapeRef, topK, indexVersion, filter, null);
        }

        public static SearchQuery of(String query, String shapeRef) {
            return new SearchQuery(query, shapeRef, null, null, null, null);
        }

        public SearchQuery withTopK(int k) {
            return new SearchQuery(query, shapeRef, k, indexVersion, filter, discloseExecution);
        }

        /** Ask for (or explicitly decline) the R1 execution disclosure. */
        public SearchQuery withDiscloseExecution(boolean disclose) {
            return new SearchQuery(query, shapeRef, topK, indexVersion, filter, disclose);
        }
    }

    /** Create-or-update spec for a compartmentalized collection. */
    public record CollectionSpec(
            String name,
            String shapeRef,
            int accessLevel,
            List<String> compartments,
            String description) {
        public static CollectionSpec of(String name, String shapeRef) {
            return new CollectionSpec(name, shapeRef, 0, List.of(), null);
        }
    }

    /** Options for {@code runbooks.validate} — suggest spends provider tokens. */
    public record ValidateOptions(boolean suggest, String provider, String model, String tier) {
        public static ValidateOptions deterministic() {
            return new ValidateOptions(false, null, null, null);
        }
    }

    /** Filters for {@code tokens.list} (active = unexpired + unrevoked). */
    public record TokenListQuery(String uid, Boolean active) {
        public static TokenListQuery all() {
            return new TokenListQuery(null, null);
        }

        public static TokenListQuery forUid(String uid) {
            return new TokenListQuery(uid, null);
        }
    }

    /** Filters for {@code reports.usage} (groupBy: uid|session|runbook|collection). */
    public record UsageQuery(String groupBy, String from, String to) {
        public static UsageQuery byUid() {
            return new UsageQuery("uid", null, null);
        }
    }

    /** Filters for {@code reports.audit}; {@code before} is the keyset cursor. */
    public record AuditQuery(
            String uid,
            String sessionId,
            String runbook,
            String from,
            String to,
            Long limit,
            boolean bodies,
            String before) {
        public static AuditQuery forUid(String uid) {
            return new AuditQuery(uid, null, null, null, null, null, false, null);
        }
    }

    /** Metadata for a hash-verified, path-keyed source upload. */
    public record SourceMeta(
            String declaredSha256,
            String mediaType,
            String filename,
            String shapeRef,
            String documentDate) {
        public SourceMeta(
                String declaredSha256, String mediaType, String filename, String shapeRef) {
            this(declaredSha256, mediaType, filename, shapeRef, null);
        }

        /** {@code filename} is REQUIRED by the server — identity + matcher key. */
        public static SourceMeta of(String filename, String mediaType) {
            return new SourceMeta(null, mediaType, filename, null);
        }

        public SourceMeta withSha256(String hex) {
            return new SourceMeta(hex, mediaType, filename, shapeRef, documentDate);
        }

        public SourceMeta withShapeRef(String ref) {
            return new SourceMeta(declaredSha256, mediaType, filename, ref, documentDate);
        }

        /**
         * Calendar date of the document, {@code YYYY-MM-DD}. An upload without
         * one removes a date that an earlier upload of this path stated.
         */
        public SourceMeta withDocumentDate(String date) {
            return new SourceMeta(declaredSha256, mediaType, filename, shapeRef, date);
        }
    }

    /**
     * A REPLAYABLE byte source for {@code ingest.putSource}: {@link #open()}
     * is called once per upload attempt, so the transport can retry a
     * transient failure with a fresh stream — safe because uploads are
     * idempotent by content address. The contract is the factory's: an
     * implementation that can serve only ONE fresh stream would make a
     * retried attempt upload short bytes.
     */
    @FunctionalInterface
    public interface ChunkSource {
        InputStream open();

        static ChunkSource ofBytes(byte[] bytes) {
            byte[] copy = bytes.clone();
            return () -> new ByteArrayInputStream(copy);
        }
    }

    /** One promise to open. */
    public record PromiseInput(
            String key, String kind, String description, String originScope, String dueScope) {
        public static PromiseInput of(String key, String kind, String description) {
            return new PromiseInput(key, kind, description, null, null);
        }
    }

    /** One anchor to lock. */
    public record AnchorInput(
            String subject, String key, String value, String scopePath, JsonNode evidence) {
        public static AnchorInput of(String subject, String key, String value) {
            return new AnchorInput(subject, key, value, null, null);
        }
    }

    /**
     * One session turn. {@code researchProfile} runs the turn
     * through a named evidence hierarchy; null is the legacy single-layer
     * document path and is NOT sent, so an existing caller's request bytes
     * are unchanged.
     *
     * <p>{@code collectionAvailability} (ClearView C1) is {@code report} or
     * {@code require}: how a multi-collection read treats a member that
     * cannot be searched. {@code report} returns the other members' verified
     * results with {@code TurnResult.coverage()}; {@code require} refuses the
     * turn when any visible member is unavailable. Null is not sent and keeps
     * the v1.4 behavior.
     */
    public record TurnOptions(
            String query,
            Integer topK,
            Boolean complete,
            ModelOverride modelOverride,
            String researchProfile,
            String collectionAvailability,
            JsonNode filter,
            Boolean declineCertified) {
        public TurnOptions(String query, Integer topK, Boolean complete, ModelOverride modelOverride,
                String researchProfile, String collectionAvailability, JsonNode filter) {
            this(query, topK, complete, modelOverride, researchProfile, collectionAvailability, filter, null);
        }

        public TurnOptions withDeclineCertified(boolean decline) {
            return new TurnOptions(query, topK, complete, modelOverride, researchProfile,
                    collectionAvailability, filter, decline);
        }

        public TurnOptions(String query, Integer topK, Boolean complete, ModelOverride modelOverride,
                String researchProfile, String collectionAvailability) {
            this(query, topK, complete, modelOverride, researchProfile, collectionAvailability, null);
        }

        public TurnOptions withFilter(JsonNode restriction) {
            return new TurnOptions(query, topK, complete, modelOverride, researchProfile,
                    collectionAvailability, restriction, declineCertified);
        }

        /** {@code collectionAvailability}: return what completed, report the rest. */
        public static final String COLLECTION_AVAILABILITY_REPORT = "report";
        /** {@code collectionAvailability}: refuse when any member is unavailable. */
        public static final String COLLECTION_AVAILABILITY_REQUIRE = "require";

        /** The 1.4 component list: no availability policy. */
        public TurnOptions(
                String query,
                Integer topK,
                Boolean complete,
                ModelOverride modelOverride,
                String researchProfile) {
            this(query, topK, complete, modelOverride, researchProfile, null);
        }

        public static TurnOptions of(String query) {
            return new TurnOptions(query, null, null, null, null, null);
        }

        /** Run the runbook's completion step under an optional override. */
        public TurnOptions withCompletion(ModelOverride override) {
            return new TurnOptions(
                    query, topK, true, override, researchProfile, collectionAvailability, filter, declineCertified);
        }

        /** Route this turn through a named research profile. */
        public TurnOptions withResearchProfile(String profile) {
            return new TurnOptions(
                    query, topK, complete, modelOverride, profile, collectionAvailability, filter, declineCertified);
        }

        /** Select the C1 availability policy: {@code report} or {@code require}. */
        public TurnOptions withCollectionAvailability(String policy) {
            return new TurnOptions(query, topK, complete, modelOverride, researchProfile, policy, filter, declineCertified);
        }
    }

    /** Provider completion request ({@code default} engages the fallback chain). */
    public record CompleteOptions(
            String prompt,
            String system,
            String model,
            String provider,
            String tier,
            Integer maxTokens,
            Double temperature,
            String versionId) {
        public static CompleteOptions of(String prompt) {
            return new CompleteOptions(prompt, null, null, null, null, null, null, null);
        }
    }

    /** Provider embedding request. */
    public record EmbedOptions(
            List<String> inputs, String model, String provider, String versionId) {
        public static EmbedOptions of(List<String> inputs) {
            return new EmbedOptions(List.copyOf(inputs), null, null, null);
        }
    }

    /**
     * Query options for {@code evidenceRows}. Both null = the server's
     * defaults (from 0, 100 rows). Server 1.7.0 caps pages at 10,000 rows;
     * Server 1.6 and 1.5 cap them at 1,000.
     */
    public record EvidenceRowsQuery(Integer from, Integer limit) {
        public static EvidenceRowsQuery all() {
            return new EvidenceRowsQuery(null, null);
        }
    }
}
