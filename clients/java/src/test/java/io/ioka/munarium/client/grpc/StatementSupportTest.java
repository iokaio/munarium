// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.grpc;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;

import io.ioka.munarium.client.model.Json;
import io.ioka.munarium.client.model.SessionsApi;
import mmp.v1.Session;
import org.junit.jupiter.api.Test;

class StatementSupportTest {
    @Test
    void multiCollectionMatchesRest() throws Exception {
        var turn = Session.TurnResponse.newBuilder()
                .setCompletion(Session.TurnCompletion.getDefaultInstance());
        assertNull(GrpcTransport.turnResult(turn.build()).completion().multiCollection());
        var report = Session.MultiCollection.newBuilder().setPartial(true)
                .addCompared("north").addCompared("south").addNotSearched("west")
                .addConflicts(Session.CollectionConflict.newBuilder()
                        .setLeft(Session.ConflictSide.newBuilder().setCollection("north")
                                .setChunkId("doc").setIndexVersion("v").setQuote("12"))
                        .setRight(Session.ConflictSide.newBuilder().setCollection("south")
                                .setChunkId("doc").setIndexVersion("v").setQuote("20")));
        turn.getCompletionBuilder().setMultiCollection(report);
        var grpc = GrpcTransport.turnResult(turn.build()).completion().multiCollection();
        var rest = Json.MAPPER.readValue("""
                {"multi_collection":{"compared":["north","south"],"not_searched":["west"],
                "partial":true,"exhaustive":false,"unverified":0,"statements":[],"conflicts":[{
                "left":{"collection":"north","chunk_id":"doc","index_version":"v","quote":"12"},
                "right":{"collection":"south","chunk_id":"doc","index_version":"v","quote":"20"}}]}}
                """, SessionsApi.TurnCompletion.class);
        assertEquals(rest.multiCollection(), grpc);
    }

    @Test
    void certifiedCompletionMatchesRest() throws Exception {
        var turn = Session.TurnResponse.newBuilder()
                .setCompletion(Session.TurnCompletion.getDefaultInstance());
        assertNull(GrpcTransport.turnResult(turn.build()).completion().certification());
        turn.getCompletionBuilder().setCertification(Session.Certification.newBuilder()
                .setId(42).setReviewedAt("2027-01-05T14:02:00Z"));
        var rest = Json.MAPPER.readValue("""
                {"certification":{"id":42,"reviewed_at":"2027-01-05T14:02:00Z"}}
                """, SessionsApi.TurnCompletion.class);
        assertEquals(42, rest.certification().id());
        assertEquals(rest.certification(), GrpcTransport.turnResult(turn.build()).completion().certification());
    }

    @Test
    void modelContextMatchesRest() throws Exception {
        var turn = Session.TurnResponse.newBuilder()
                .setCompletion(Session.TurnCompletion.getDefaultInstance());
        assertNull(GrpcTransport.turnResult(turn.build()).completion().modelContext());
        turn.addShortenedStages("lexical");
        assertEquals(java.util.List.of("lexical"), GrpcTransport.turnResult(turn.build()).shortenedStages());
        turn.getCompletionBuilder().setModelContext(Session.ModelContext.newBuilder()
                .setWindow("known").setWindowTokens(8192).setEstimate("utf8_bytes_plus_32")
                .setPassagesSent(2).setPassagesOmitted(1).setReservedOutputTokens(1024));
        var rest = Json.MAPPER.readValue("""
                {"model_context":{"window":"known","window_tokens":8192,
                "estimate":"utf8_bytes_plus_32","passages_sent":2,"passages_omitted":1,
                "reserved_output_tokens":1024}}
                """, SessionsApi.TurnCompletion.class);
        assertEquals(rest.modelContext(), GrpcTransport.turnResult(turn.build()).completion().modelContext());
    }

    @Test
    void optionalReceiptMatchesRest() throws Exception {
        var turn = Session.TurnResponse.newBuilder()
                .setCompletion(Session.TurnCompletion.getDefaultInstance());
        assertNull(GrpcTransport.turnResult(turn.build()).completion().statementSupport());
        var receipt = Session.StatementSupport.newBuilder()
                .setMode("disclose").setNotChecked(1)
                .addResults(Session.StatementResult.newBuilder()
                        .setEnd(8).setResult("not_checked").setPassages(1).setReason("timeout")
                        .setModelRevision("fixed-v1")
                        .setLimits(Session.StatementLimits.newBuilder().setWeak(0.2).setSupported(0.8)));
        turn.getCompletionBuilder().setStatementSupport(receipt);
        var grpc = GrpcTransport.turnResult(turn.build()).completion().statementSupport();
        var rest = Json.MAPPER.readValue("""
                {"statement_support":{"mode":"disclose","refused":false,"supported":0,"weak":0,
                "unsupported":0,"not_checked":1,"not_statement":0,"results":[{"start":0,"end":8,
                "result":"not_checked","passages":1,"reason":"timeout","model_revision":"fixed-v1",
                "limits":{"weak":0.2,"supported":0.8}}]}}
                """, SessionsApi.TurnCompletion.class);
        assertEquals(rest.statementSupport(), grpc);
        var legacy = new SessionsApi.TurnCompletion("provider", "model", false, "", 0, 0, null);
        assertNull(legacy.statementSupport());
    }
}
