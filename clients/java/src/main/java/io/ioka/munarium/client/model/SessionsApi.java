// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.model;

import com.fasterxml.jackson.databind.JsonNode;
import java.util.List;

/** Multiturn sessions over a runbook's access-permitted collections. */
public final class SessionsApi {
    private SessionsApi() {}

    /**
     * API-level model override — honored only under the runbook's
     * {@code models.allowOverrides} policy; a disallowed override draws the
     * typed 403, never a silent downgrade. Server 1.1.1 applies it to query
     * expansion and completion; nonempty overrides require a completing turn.
     * Provider names refer to configured providers, including named Ollama configs.
     */
    public record ModelOverride(String provider, String model, String tier) {
        public static ModelOverride tier(String tier) {
            return new ModelOverride(null, null, tier);
        }

        public static ModelOverride provider(String provider) {
            return new ModelOverride(provider, null, null);
        }
    }

    public record CreateSessionResult(
            String sessionId, String runbookRef, List<String> permittedCollections) {}

    public record TurnHit(
            String collection,
            String chunkId,
            String sourceId,
            String sourcePath,
            String sourceContentHash,
            String text,
            double score) {}

    public record CollectionEnvelope(String collection, Retrieval.ProvenanceEnvelope envelope,
            JsonNode filter, Boolean documentsWithoutMetadataLeftOut) {
        public CollectionEnvelope(
                String collection, Retrieval.ProvenanceEnvelope envelope) {
            this(collection, envelope, null, null);
        }
    }

    /** Deterministic turn-verification outcome (empty violations = verified). */
    public record TurnVerification(
            List<String> checks,
            int retries,
            List<String> firstPassViolations,
            List<String> violations) {}

    public record StatementLimits(double weak, double supported) {}

    /** Half-open UTF-8 byte range of the original answer. */
    public record StatementResult(
            int start, int end, String result, int passages,
            String reason, String modelRevision, StatementLimits limits) {}

    public record StatementSupport(
            String mode, boolean refused, int supported, int weak, int unsupported,
            int notChecked, int notStatement, List<StatementResult> results) {}

    public record CollectionCitation(
            String collection,
            String chunkId,
            String indexVersion) {}

    public record AttributedStatement(
            int start,
            int end,
            boolean uncited,
            List<CollectionCitation> citations) {}

    public record ConflictSide(
            String collection,
            String chunkId,
            String indexVersion,
            String quote) {}

    public record CollectionConflict(
            ConflictSide left,
            ConflictSide right) {}

    public record MultiCollection(
            List<String> compared,
            List<String> notSearched,
            boolean partial,
            boolean exhaustive,
            int unverified,
            List<AttributedStatement> statements,
            List<CollectionConflict> conflicts) {}

    public record ModelContext(
            String window, Long windowTokens, String estimate, long passagesSent,
            long passagesOmitted, long reservedOutputTokens) {}

    public record Certification(long id, String reviewedAt) {}

    public record TurnCompletion(
            String provider,
            String model,
            boolean wasOverride,
            String text,
            long inputTokens,
            long outputTokens,
            TurnVerification verification,
            StatementSupport statementSupport,
            MultiCollection multiCollection,
            ModelContext modelContext,
            Certification certification) {
        public TurnCompletion(String provider, String model, boolean wasOverride, String text,
                long inputTokens, long outputTokens, TurnVerification verification,
                StatementSupport support, MultiCollection multiCollection, ModelContext modelContext) {
            this(provider, model, wasOverride, text, inputTokens, outputTokens, verification,
                    support, multiCollection, modelContext, null);
        }

        public TurnCompletion(String provider, String model, boolean wasOverride, String text,
                long inputTokens, long outputTokens, TurnVerification verification,
                StatementSupport support, MultiCollection multiCollection) {
            this(provider, model, wasOverride, text, inputTokens, outputTokens, verification,
                    support, multiCollection, null);
        }

        public TurnCompletion(String provider, String model, boolean wasOverride, String text,
                long inputTokens, long outputTokens, TurnVerification verification, StatementSupport support) {
            this(provider, model, wasOverride, text, inputTokens, outputTokens, verification, support, null);
        }

        public TurnCompletion(String provider, String model, boolean wasOverride, String text,
                long inputTokens, long outputTokens, TurnVerification verification) {
            this(provider, model, wasOverride, text, inputTokens, outputTokens, verification, null);
        }
    }

    /**
     * What one evidence layer produced. {@code role} is
     * {@code supporting | primary | controlling}, {@code requirement} is
     * {@code required | optional | fallback}, and {@code block} is
     * {@code document_hits | complete_table | count | fact_slice | refusal}
     * — modeled as strings, not enums, so a newer server's vocabulary
     * arrives readable instead of throwing.
     */
    public record LayerOutcome(
            String layer,
            String role,
            String requirement,
            String block,
            String evidenceId,
            boolean supportsCompleteness,
            String refusalCode,
            long elapsedMs) {}

    /**
     * Why the model saw what it saw — about the DECISION, not the
     * content: which profile ran, which layers answered or refused, and
     * whether a completeness claim was permissible at all. No evidence rows
     * appear here; resolve those through the evidence plane.
     */
    public record EvidenceHierarchyDecision(
            String profile,
            String intentKind,
            boolean intentExplicit,
            List<LayerOutcome> layers,
            boolean completenessAvailable,
            int disclosedConflicts,
            String conflictsPolicy) {}

    /**
     * One visible member of a multi-collection read (ClearView C1). A
     * collection the session cannot see never appears. {@code stage} is
     * {@code search | probe}; {@code outcome} is {@code complete | empty |
     * unavailable}; {@code hits} is null when unavailable; {@code reason}
     * ({@code no_active_index | engine_unavailable | search_failed}) and
     * {@code layer} (the research-profile layer) are null when absent.
     */
    public record CollectionOutcome(
            String collection,
            String layer,
            String stage,
            String outcome,
            Integer hits,
            String reason) {}

    /**
     * What a multi-collection read covered, and which claims it cannot
     * support (ClearView C1). {@code policy} is {@code report | require};
     * {@code complete} is true when every visible member completed;
     * {@code withheldClaims} ({@code absence}, {@code exhaustive_coverage})
     * is empty when complete. Document hits never prove exhaustive coverage.
     */
    public record TurnCoverage(
            String policy,
            boolean complete,
            List<CollectionOutcome> members,
            List<String> withheldClaims) {}

    /**
     * {@code hierarchy} is present ONLY when a research profile ran. A legacy
     * turn leaves it null, and the shared mapper's NON_NULL inclusion keeps
     * the key out of the JSON entirely — the governing S-3.x invariant is
     * that a caller who does not use a profile sees byte-identical behaviour.
     *
     * <p>{@code coverage} (ClearView C1) is present only when the turn set
     * {@code collectionAvailability}; a v1.4 server, or a turn without a
     * policy, leaves it null.
     *
     * <p>{@code execution} (ClearView IR-3) is present only when a searched
     * member is enrolled for inference; a v1.4 server leaves it null, and the
     * typed gRPC transport always does (REST-first).
     */
    public record TurnResult(
            String sessionId,
            int ordinal,
            List<String> collectionsSearched,
            List<String> skipped,
            List<TurnHit> hits,
            List<CollectionEnvelope> envelopes,
            TurnCompletion completion,
            EvidenceHierarchyDecision hierarchy,
            TurnCoverage coverage,
            Retrieval.ReadExecution execution,
            JsonNode filter, Boolean documentsWithoutMetadataLeftOut,
            List<String> shortenedStages) {
        public TurnResult(
                String sessionId, int ordinal, List<String> collectionsSearched, List<String> skipped,
                List<TurnHit> hits, List<CollectionEnvelope> envelopes, TurnCompletion completion,
                EvidenceHierarchyDecision hierarchy, TurnCoverage coverage, Retrieval.ReadExecution execution,
                JsonNode filter, Boolean documentsWithoutMetadataLeftOut) {
            this(sessionId, ordinal, collectionsSearched, skipped, hits, envelopes, completion, hierarchy,
                    coverage, execution, filter, documentsWithoutMetadataLeftOut, null);
        }

        public TurnResult(
                String sessionId,
                int ordinal,
                List<String> collectionsSearched,
                List<String> skipped,
                List<TurnHit> hits,
                List<CollectionEnvelope> envelopes,
                TurnCompletion completion,
                EvidenceHierarchyDecision hierarchy,
                TurnCoverage coverage,
                Retrieval.ReadExecution execution) {
            this(sessionId, ordinal, collectionsSearched, skipped, hits, envelopes, completion, hierarchy, coverage, execution, null, null);
        }

        /** The component list with coverage and no execution. */
        public TurnResult(
                String sessionId,
                int ordinal,
                List<String> collectionsSearched,
                List<String> skipped,
                List<TurnHit> hits,
                List<CollectionEnvelope> envelopes,
                TurnCompletion completion,
                EvidenceHierarchyDecision hierarchy,
                TurnCoverage coverage) {
            this(sessionId, ordinal, collectionsSearched, skipped, hits, envelopes, completion,
                    hierarchy, coverage, null);
        }

        /** The 1.4 component list: no coverage. */
        public TurnResult(
                String sessionId,
                int ordinal,
                List<String> collectionsSearched,
                List<String> skipped,
                List<TurnHit> hits,
                List<CollectionEnvelope> envelopes,
                TurnCompletion completion,
                EvidenceHierarchyDecision hierarchy) {
            this(sessionId, ordinal, collectionsSearched, skipped, hits, envelopes, completion,
                    hierarchy, null, null);
        }
    }

    /**
     * One progress event on the streaming turn plane. Modeled permissively —
     * {@link #stage} names the stage ({@code retrieval}/{@code merge}/
     * {@code model}/{@code completion}/{@code verify}, plus this
     * hierarchy stages {@code profile}/{@code layer_start}/
     * {@code layer_source}/{@code layer_complete}/{@code coverage}/
     * {@code compose}) and the other members are populated per stage; a
     * NEWER server may add stages this build cannot name, and they must flow
     * through rather than break the stream (progress is informational).
     *
     * <p>Every member is a BOXED type on purpose: an absent field must read
     * as null, never as a confident {@code 0}/{@code false} the server never
     * sent — a {@code coverage} event that failed to carry
     * {@code completeness_available} must not look like a denial.
     *
     * <p>The hierarchy stages are appended, not interleaved: the existing
     * stages' members keep their positions so a caller reading
     * {@code progress.hits()} is unaffected.
     */
    public record TurnProgress(
            String stage,
            String collection,
            Integer hits,
            Boolean skipped,
            String provider,
            String model,
            String tier,
            Boolean wasOverride,
            Integer attempt,
            Long inputTokens,
            Long outputTokens,
            List<String> checks,
            Integer violations,
            // verify (optional) + layer_start/layer_source/layer_complete
            String layer,
            // layer_start
            String role,
            String requirement,
            // layer_source; it also reuses `provider` above, which there names
            // the EVIDENCE provider (documents | facts | matrix), not a model vendor
            String source,
            // layer_complete
            String block,
            Boolean supportsCompleteness,
            String refusalCode,
            Long elapsedMs,
            // profile
            String profile,
            List<String> layers,
            String intentKind,
            Boolean intentExplicit,
            // coverage
            Boolean completenessAvailable,
            Integer disclosedConflicts,
            // compose
            Integer layersUsed,
            Integer contextChars,
            List<String> layersDropped,
            // selection / expansion (server-side since 2026-08-25, added here
            // 2026-08-29). APPENDED rather than grouped with the other legacy
            // stages above, because a record's components are positional and
            // inserting one silently renumbers every caller's constructor
            // call. Correct grouping is not worth a source break.
            //
            // Until now these events decoded with only `stage` set and
            // everything worth emitting dropped — and a caller reading
            // `probed == null` could not tell "the server did not send it"
            // from "this client cannot see it".
            //
            // selection: permitted collections probed with the original query,
            // and how many won the deep expanded search. The unselected ones
            // still contribute their probe pools to the merge.
            Integer probed,
            Integer selected,
            List<String> collections,
            // expansion: the accepted lexical variants. Possibly EMPTY, in
            // which case the original query searched alone — so an empty list
            // and a null are different readings. The paid call itself rides on
            // `provider`/`model`/`inputTokens`/`outputTokens` above.
            List<String> terms,
            // probe / retrieval, ClearView C1: `complete | empty | unavailable`
            // and a content-free reason for `unavailable`, sent only when the
            // turn selected a collection_availability policy. Appended for the
            // same positional reason as above.
            String outcome,
            String reason) {
        /** The 1.4 component list: no C1 outcome or reason. */
        public TurnProgress(
                String stage, String collection, Integer hits, Boolean skipped,
                String provider, String model, String tier, Boolean wasOverride,
                Integer attempt, Long inputTokens, Long outputTokens, List<String> checks,
                Integer violations, String layer, String role, String requirement,
                String source, String block, Boolean supportsCompleteness, String refusalCode,
                Long elapsedMs, String profile, List<String> layers, String intentKind,
                Boolean intentExplicit, Boolean completenessAvailable,
                Integer disclosedConflicts, Integer layersUsed, Integer contextChars,
                List<String> layersDropped, Integer probed, Integer selected,
                List<String> collections, List<String> terms) {
            this(stage, collection, hits, skipped, provider, model, tier, wasOverride, attempt,
                    inputTokens, outputTokens, checks, violations, layer, role, requirement,
                    source, block, supportsCompleteness, refusalCode, elapsedMs, profile, layers,
                    intentKind, intentExplicit, completenessAvailable, disclosedConflicts,
                    layersUsed, contextChars, layersDropped, probed, selected, collections,
                    terms, null, null);
        }
    }

    /**
     * A permitted collection a turn did not search, and why (Server 1.6.0).
     * {@code reason} is {@code no_active_index} today — a string, not an
     * enum, so a newer server's code arrives readable.
     */
    public record SkippedCollection(String collection, String reason) {}

    /**
     * One stored transcript row (JSON-shaped fields ride verbatim).
     *
     * <p>{@code skipped} (Server 1.6.0) lists the permitted collections the
     * turn skipped, each with its reason: empty = none skipped; null = not
     * recorded, for a turn from before Server 1.6.0 or an older server.
     */
    public record SessionTurn(
            int ordinal,
            String query,
            List<String> collectionsSearched,
            JsonNode hits,
            JsonNode envelope,
            JsonNode completion,
            String createdAt,
            List<SkippedCollection> skipped) {
        /** The 1.5 component list: no skipped collections. */
        public SessionTurn(
                int ordinal,
                String query,
                List<String> collectionsSearched,
                JsonNode hits,
                JsonNode envelope,
                JsonNode completion,
                String createdAt) {
            this(ordinal, query, collectionsSearched, hits, envelope, completion, createdAt,
                    null);
        }
    }

    public record Session(
            String sessionId,
            String uid,
            String runbookRef,
            int accessLevel,
            List<String> compartments,
            String state,
            String createdAt,
            List<SessionTurn> turns) {}
}
