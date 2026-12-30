// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.rest;

import static java.nio.charset.StandardCharsets.UTF_8;
import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertFalse;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertNull;
import static org.junit.jupiter.api.Assertions.assertSame;
import static org.junit.jupiter.api.Assertions.assertThrows;
import static org.junit.jupiter.api.Assertions.assertTrue;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.node.ObjectNode;
import com.sun.net.httpserver.HttpServer;
import io.ioka.munarium.client.AsyncMunariumClient;
import io.ioka.munarium.client.MunariumClient;
import io.ioka.munarium.client.MunariumClientOptions;
import io.ioka.munarium.client.errors.InvalidInputException;
import io.ioka.munarium.client.errors.MunariumTransportException;
import io.ioka.munarium.client.errors.UnexpectedServerException;
import io.ioka.munarium.client.errors.UnsupportedTransportException;
import io.ioka.munarium.client.model.Evidence;
import io.ioka.munarium.client.model.Json;
import io.ioka.munarium.client.planes.AsyncPlanes;
import io.ioka.munarium.client.planes.Params;
import io.ioka.munarium.client.planes.Planes;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.time.Duration;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.concurrent.CompletionException;
import java.util.concurrent.CopyOnWriteArrayList;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.ExecutionException;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.IntFunction;
import java.util.stream.IntStream;
import java.util.stream.Stream;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.Arguments;
import org.junit.jupiter.params.provider.CsvSource;
import org.junit.jupiter.params.provider.MethodSource;
import org.junit.jupiter.params.provider.ValueSource;

/**
 * Complete evidence pages: every page field is required, on the real REST
 * transport, so an incomplete reply can never read as an empty or a final
 * page. A scripted loopback server answers each request.
 */
class EvidenceTableTest {
    private static final String EVIDENCE_ID = "ev-table-1";

    /** One scripted answer. */
    private record Reply(int status, String body) {}

    /** What one check does with the options that reach the scripted server. */
    private interface Check {
        void run(MunariumClientOptions options, List<String> queries) throws Exception;
    }

    /** Serve scripted replies by request index and record each query string. */
    private static void serving(IntFunction<Reply> script, Check check) throws Exception {
        var queries = new CopyOnWriteArrayList<String>();
        var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/", exchange -> {
            queries.add(String.valueOf(exchange.getRequestURI().getQuery()));
            var reply = script.apply(queries.size() - 1);
            byte[] bytes = reply.body().getBytes(UTF_8);
            exchange.getResponseHeaders().set("Content-Type", "application/json");
            exchange.sendResponseHeaders(reply.status(), bytes.length);
            try (var out = exchange.getResponseBody()) { out.write(bytes); }
        });
        server.start();
        try {
            check.run(MunariumClientOptions.of(
                    "http://127.0.0.1:" + server.getAddress().getPort()), queries);
        } finally {
            server.stop(0);
        }
    }

    private static ObjectNode page(int from, String rows, int total, boolean hasMore)
            throws Exception {
        var body = Json.MAPPER.createObjectNode();
        body.put("evidence_id", EVIDENCE_ID);
        body.put("from", from);
        body.set("rows", Json.MAPPER.readTree(rows));
        body.put("total", total);
        body.put("has_more", hasMore);
        return body;
    }

    private static UnexpectedServerException refusedPage(ObjectNode body) throws Exception {
        var refused = new UnexpectedServerException[1];
        serving(i -> new Reply(200, body.toString()), (options, queries) -> {
            try (var transport = new RestTransport(options)) {
                refused[0] = assertThrows(UnexpectedServerException.class,
                        () -> transport.evidenceRows(EVIDENCE_ID, Params.EvidenceRowsQuery.all()));
            }
        });
        return refused[0];
    }

    @ParameterizedTest
    @ValueSource(strings = {"evidence_id", "from", "rows", "total", "has_more"})
    void aPageWithoutOneOfItsFieldsIsRefused(String field) throws Exception {
        var body = page(0, "[]", 0, false);
        body.remove(field);
        refusedPage(body);
    }

    @ParameterizedTest
    @CsvSource(delimiter = '|', quoteCharacter = '`', value = {
        "evidence_id | null",
        "evidence_id | 7",
        "from        | null",
        "from        | -1",
        "from        | \"0\"",
        "from        | 0.0",
        "from        | false",
        "rows        | null",
        "rows        | {}",
        "rows        | [\"cell-text-1\"]",
        "rows        | [null]",
        "total       | null",
        "total       | -1",
        "total       | \"0\"",
        "has_more    | null",
        "has_more    | \"false\"",
        "has_more    | 0",
    })
    void aPageFieldThatIsNullOrOfTheWrongKindIsRefused(String field, String value)
            throws Exception {
        var body = page(0, "[]", 0, false);
        body.set(field, Json.MAPPER.readTree(value));
        var refused = refusedPage(body);
        assertFalse(refused.getMessage().contains("cell-text-1"), refused.getMessage());
    }

    @Test
    void anEvidenceRowsValueCanStillBeBuiltDirectly() {
        // Callers that build a page for their own tests keep working.
        var built = new Evidence.EvidenceRows(EVIDENCE_ID, 0, List.of(), null, false);
        assertEquals(List.of(), built.rows());
        assertNull(built.total());
    }

    // -- Whole-table read (allEvidenceRows) and count (countEvidenceRows) --

    private static IntFunction<Reply> scripted(List<Reply> replies) {
        return i -> i < replies.size()
                ? replies.get(i)
                : new Reply(500, "{\"detail\":\"unexpected request past scripted replies\"}");
    }

    private static Reply okPage(int from, String rows, int total, boolean hasMore)
            throws Exception {
        return new Reply(200, page(from, rows, total, hasMore).toString());
    }

    private static List<JsonNode> callAll(
            String mode, MunariumClientOptions options, Integer pageSize) {
        if ("sync".equals(mode)) {
            try (var client = MunariumClient.rest(options)) {
                return pageSize == null
                        ? client.evidence.allEvidenceRows(EVIDENCE_ID)
                        : client.evidence.allEvidenceRows(EVIDENCE_ID, pageSize);
            }
        }
        try (var client = AsyncMunariumClient.rest(options)) {
            var future = pageSize == null
                    ? client.evidence.allEvidenceRows(EVIDENCE_ID)
                    : client.evidence.allEvidenceRows(EVIDENCE_ID, pageSize);
            return joinUnwrapped(future);
        }
    }

    private static int callCount(
            String mode, MunariumClientOptions options, Integer pageSize) {
        if ("sync".equals(mode)) {
            try (var client = MunariumClient.rest(options)) {
                return pageSize == null
                        ? client.evidence.countEvidenceRows(EVIDENCE_ID)
                        : client.evidence.countEvidenceRows(EVIDENCE_ID, pageSize);
            }
        }
        try (var client = AsyncMunariumClient.rest(options)) {
            var future = pageSize == null
                    ? client.evidence.countEvidenceRows(EVIDENCE_ID)
                    : client.evidence.countEvidenceRows(EVIDENCE_ID, pageSize);
            return joinUnwrapped(future);
        }
    }

    private static <T> T joinUnwrapped(CompletableFuture<T> future) {
        try {
            return future.join();
        } catch (CompletionException e) {
            if (e.getCause() instanceof RuntimeException runtime) {
                throw runtime;
            }
            throw e;
        }
    }

    private static void runHelper(
            String mode, String helper, MunariumClientOptions options, Integer pageSize) {
        if ("all".equals(helper)) {
            callAll(mode, options, pageSize);
        } else {
            callCount(mode, options, pageSize);
        }
    }

    @Test
    void emptyAndNullSuccessBodiesFailEveryTypedRead() throws Exception {
        for (String body : List.of("", "null", "[]")) {
            serving(i -> new Reply(200, body), (options, queries) -> {
                var query = Params.EvidenceRowsQuery.all();
                try (var sync = MunariumClient.rest(options);
                     var async = AsyncMunariumClient.rest(options)) {
                    assertThrows(UnexpectedServerException.class,
                            () -> sync.evidence.evidenceRows(EVIDENCE_ID, query));
                    assertThrows(UnexpectedServerException.class,
                            () -> joinUnwrapped(async.evidence.evidenceRows(EVIDENCE_ID, query)));
                }
                for (String mode : List.of("sync", "async")) {
                    for (String helper : List.of("all", "count")) {
                        assertThrows(UnexpectedServerException.class,
                                () -> runHelper(mode, helper, options, 1));
                    }
                }
                assertEquals(6, queries.size());
            });
        }
    }

    @ParameterizedTest
    @ValueSource(strings = {"all", "count"})
    void cancellingAnOffloadedReadStopsAfterTheInFlightPage(String helper) throws Exception {
        var started = new CountDownLatch(1);
        var release = new CountDownLatch(1);
        var first = okPage(0, "[{}]", 2, true);
        var last = okPage(1, "[{}]", 2, false);
        serving(i -> {
            if (i != 0) {
                return last;
            }
            started.countDown();
            try {
                if (!release.await(5, TimeUnit.SECONDS)) {
                    return new Reply(500, "{}");
                }
            } catch (InterruptedException e) {
                Thread.currentThread().interrupt();
                return new Reply(500, "{}");
            }
            return first;
        }, (options, queries) -> {
            try (var client = AsyncMunariumClient.rest(options)) {
                var read = "all".equals(helper)
                        ? client.evidence.allEvidenceRows(EVIDENCE_ID, 1)
                        : client.evidence.countEvidenceRows(EVIDENCE_ID, 1);
                try {
                    assertTrue(started.await(5, TimeUnit.SECONDS));
                    assertTrue(read.cancel(false));
                } finally {
                    release.countDown();
                }
            } // close drains the offloaded read before checking the request count.
            assertEquals(1, queries.size());
        });
    }

    @ParameterizedTest
    @ValueSource(strings = {"all", "count"})
    void defaultAsyncReadStopsAfterCancellationAndRefusesNullPages(String helper) {
        var requests = new AtomicInteger();
        var pending = new CompletableFuture<Evidence.EvidenceRows>();
        var plane = new AsyncPlanes.EvidencePlane() {
            @Override
            public CompletableFuture<JsonNode> evidence(String id) {
                throw new UnsupportedOperationException();
            }

            @Override
            public CompletableFuture<Evidence.EvidenceRows> evidenceRows(
                    String id, Params.EvidenceRowsQuery query) {
                return requests.incrementAndGet() == 1
                        ? pending : CompletableFuture.completedFuture(null);
            }
        };
        var read = "all".equals(helper)
                ? plane.allEvidenceRows(EVIDENCE_ID) : plane.countEvidenceRows(EVIDENCE_ID);
        assertTrue(read.cancel(true));
        pending.complete(new Evidence.EvidenceRows(EVIDENCE_ID, 0,
                List.of(Json.MAPPER.createObjectNode()), 2, true));
        assertEquals(1, requests.get());
        var missing = "all".equals(helper)
                ? plane.allEvidenceRows(EVIDENCE_ID) : plane.countEvidenceRows(EVIDENCE_ID);
        assertThrows(UnexpectedServerException.class, () -> joinUnwrapped(missing));
    }

    @ParameterizedTest
    @ValueSource(strings = {"all", "count"})
    void defaultAsyncReadPropagatesErrorAfterPendingPage(String helper) {
        var first = new CompletableFuture<Evidence.EvidenceRows>();
        var failure = new AssertionError("second page failed");
        var plane = new AsyncPlanes.EvidencePlane() {
            @Override
            public CompletableFuture<JsonNode> evidence(String id) {
                throw new UnsupportedOperationException();
            }

            @Override
            public CompletableFuture<Evidence.EvidenceRows> evidenceRows(
                    String id, Params.EvidenceRowsQuery query) {
                if (query.from() == 0) {
                    return first;
                }
                throw failure;
            }
        };
        var read = "all".equals(helper)
                ? plane.allEvidenceRows(EVIDENCE_ID, 1) : plane.countEvidenceRows(EVIDENCE_ID, 1);
        first.complete(new Evidence.EvidenceRows(EVIDENCE_ID, 0,
                List.of(Json.MAPPER.createObjectNode()), 2, true));
        var error = assertThrows(CompletionException.class, () -> read.getNow(null));
        assertSame(failure, error.getCause());
    }

    @Test
    void defaultAsyncReadResumesAndValidatesPendingPages() {
        var first = new CompletableFuture<Evidence.EvidenceRows>();
        var last = new CompletableFuture<Evidence.EvidenceRows>();
        var plane = new AsyncPlanes.EvidencePlane() {
            @Override
            public CompletableFuture<JsonNode> evidence(String id) {
                throw new UnsupportedOperationException();
            }

            @Override
            public CompletableFuture<Evidence.EvidenceRows> evidenceRows(
                    String id, Params.EvidenceRowsQuery query) {
                return query.from() == 0 ? first : last;
            }
        };
        var rows = plane.allEvidenceRows(EVIDENCE_ID, 1);
        var count = plane.countEvidenceRows(EVIDENCE_ID, 1);
        var row = Json.MAPPER.createObjectNode().put("id", 1);
        first.complete(new Evidence.EvidenceRows(EVIDENCE_ID, 0, List.of(row), 2, true));
        assertFalse(rows.isDone());
        assertFalse(count.isDone());
        assertTrue(rows.cancel(false));
        last.complete(new Evidence.EvidenceRows(EVIDENCE_ID, 1, List.of(row), 2, false));
        assertTrue(rows.isCancelled());
        assertEquals(2, count.getNow(-1));
    }

    @Test
    void minimalSyncAndAsyncEvidencePlaneImplementersInheritWholeTableDefaults() throws Exception {
        var row0 = Json.MAPPER.readTree("{\"id\":\"0\"}");
        var row1 = Json.MAPPER.readTree("{\"id\":\"1\"}");
        var row2 = Json.MAPPER.readTree("{\"id\":\"2\"}");
        var pages = List.of(
                new Evidence.EvidenceRows(EVIDENCE_ID, 0, List.of(row0), 3, true),
                new Evidence.EvidenceRows(EVIDENCE_ID, 1, List.of(row1), 3, true),
                new Evidence.EvidenceRows(EVIDENCE_ID, 2, List.of(row2), 3, false));

        Planes.EvidencePlane syncOnly = new Planes.EvidencePlane() {
            @Override
            public JsonNode evidence(String evidenceId) {
                throw new UnsupportedOperationException();
            }

            @Override
            public Evidence.EvidenceRows evidenceRows(
                    String evidenceId, Params.EvidenceRowsQuery q) {
                int start = q.from() == null ? 0 : q.from();
                return pages.get(start);
            }
        };

        assertEquals(List.of(row0, row1, row2), syncOnly.allEvidenceRows(EVIDENCE_ID));
        assertEquals(3, syncOnly.countEvidenceRows(EVIDENCE_ID));
        assertEquals(List.of(row0, row1, row2), syncOnly.allEvidenceRows(EVIDENCE_ID, 1));
        assertEquals(3, syncOnly.countEvidenceRows(EVIDENCE_ID, 1));

        AsyncPlanes.EvidencePlane asyncOnly = new AsyncPlanes.EvidencePlane() {
            @Override
            public CompletableFuture<JsonNode> evidence(String evidenceId) {
                return CompletableFuture.failedFuture(new UnsupportedOperationException());
            }

            @Override
            public CompletableFuture<Evidence.EvidenceRows> evidenceRows(
                    String evidenceId, Params.EvidenceRowsQuery q) {
                int start = q.from() == null ? 0 : q.from();
                return CompletableFuture.completedFuture(pages.get(start));
            }
        };

        assertEquals(List.of(row0, row1, row2), asyncOnly.allEvidenceRows(EVIDENCE_ID).join());
        assertEquals(3, asyncOnly.countEvidenceRows(EVIDENCE_ID).join());
        assertEquals(List.of(row0, row1, row2), asyncOnly.allEvidenceRows(EVIDENCE_ID, 1).join());
        assertEquals(3, asyncOnly.countEvidenceRows(EVIDENCE_ID, 1).join());
    }

    /** An async plane that serves one-row pages whose futures are already complete. */
    private static AsyncPlanes.EvidencePlane completedPages(int total, int lastServed) {
        var row = Json.MAPPER.createObjectNode().put("a", "1");
        return new AsyncPlanes.EvidencePlane() {
            @Override
            public CompletableFuture<JsonNode> evidence(String evidenceId) {
                return CompletableFuture.failedFuture(new UnsupportedOperationException());
            }

            @Override
            public CompletableFuture<Evidence.EvidenceRows> evidenceRows(
                    String evidenceId, Params.EvidenceRowsQuery q) {
                return CompletableFuture.completedFuture(new Evidence.EvidenceRows(
                        EVIDENCE_ID, q.from(), List.of(row), total, q.from() < lastServed));
            }
        };
    }

    @Test
    void aLongTableOfCompletedAsyncPagesIsCounted() {
        int total = 100_000;
        assertEquals(total,
                completedPages(total, total - 1).countEvidenceRows(EVIDENCE_ID, 1).join());
    }

    @Test
    void anAsyncDefaultReportsFailuresThroughItsFuture() {
        var early = completedPages(3, 1).allEvidenceRows(EVIDENCE_ID, 1);
        assertInstanceOf(UnexpectedServerException.class,
                assertThrows(CompletionException.class, early::join).getCause());
        var badSize = completedPages(3, 2).countEvidenceRows(EVIDENCE_ID, 0);
        assertInstanceOf(InvalidInputException.class,
                assertThrows(CompletionException.class, badSize::join).getCause());
    }

    @ParameterizedTest
    @ValueSource(strings = {"sync", "async"})
    void contiguousPagesAssembleRowsAndVerifyCount(String mode) throws Exception {
        var replies = List.of(
                okPage(0, "[{\"id\":\"0\"},{\"id\":\"1\"}]", 5, true),
                okPage(2, "[{\"id\":\"2\"},{\"id\":\"3\"}]", 5, true),
                okPage(4, "[{\"id\":\"4\"}]", 5, false));

        serving(scripted(replies), (options, queries) -> {
            var rows = callAll(mode, options, 2);
            assertEquals(
                    List.of("0", "1", "2", "3", "4"),
                    rows.stream().map(r -> r.get("id").asText()).toList());
            assertEquals(List.of("from=0&limit=2", "from=2&limit=2", "from=4&limit=2"), queries);
        });

        serving(scripted(replies), (options, queries) -> {
            assertEquals(5, callCount(mode, options, 2));
            assertEquals(3, queries.size(), "count must verify every page");
        });
    }

    @ParameterizedTest
    @ValueSource(strings = {"sync", "async"})
    void defaultPageSizeAndServerClampedPagesAdvanceByRowsReceived(String mode) throws Exception {
        var replies = List.of(
                okPage(0, "[{\"id\":\"0\"},{\"id\":\"1\"}]", 3, true),
                okPage(2, "[{\"id\":\"2\"}]", 3, false));

        serving(scripted(replies), (options, queries) -> {
            var rows = callAll(mode, options, null);
            assertEquals(3, rows.size());
            assertEquals(List.of("from=0&limit=1000", "from=2&limit=1000"), queries);
        });

        serving(scripted(replies), (options, queries) -> {
            assertEquals(3, callCount(mode, options, 10_000));
            assertEquals(List.of("from=0&limit=10000", "from=2&limit=10000"), queries);
        });
    }

    @ParameterizedTest
    @ValueSource(strings = {"sync", "async"})
    void verifiedEmptyTableReturnsEmptyAndZero(String mode) throws Exception {
        var replies = List.of(okPage(0, "[]", 0, false));

        serving(scripted(replies), (options, queries) -> {
            assertEquals(List.of(), callAll(mode, options, null));
            assertEquals(1, queries.size());
        });

        serving(scripted(replies), (options, queries) -> {
            assertEquals(0, callCount(mode, options, null));
            assertEquals(1, queries.size());
        });
    }

    @ParameterizedTest
    @ValueSource(strings = {"sync", "async"})
    void sealedNullsEmptyStringsAndQuotedLineBreaksSurvivePaging(String mode) throws Exception {
        var replies = List.of(
                okPage(0,
                        "[{\"region\":\"EMEA\",\"amount\":\"10.00\",\"note\":null},"
                                + "{\"region\":\"AMER\",\"amount\":null,\"note\":\"\"}]",
                        3, true),
                okPage(2,
                        "[{\"region\":\"APAC\",\"amount\":\"0.00\","
                                + "\"note\":\"line 1\\n\\\"quoted\\\"\"}]",
                        3, false));

        serving(scripted(replies), (options, queries) -> {
            var rows = callAll(mode, options, 2);
            assertEquals(3, rows.size());
            assertTrue(rows.get(0).get("note").isNull());
            assertTrue(rows.get(1).get("amount").isNull());
            assertTrue(rows.get(1).get("note").isTextual());
            assertEquals("", rows.get(1).get("note").asText());
            assertEquals("line 1\n\"quoted\"", rows.get(2).get("note").asText());
        });

        var oneColReplies = List.of(
                okPage(0, "[{\"text\":null}]", 2, true),
                okPage(1, "[{\"text\":\"\"}]", 2, false));
        serving(scripted(oneColReplies), (options, queries) -> {
            var rows = callAll(mode, options, 1);
            assertEquals(2, rows.size());
            assertTrue(rows.get(0).get("text").isNull());
            assertEquals("", rows.get(1).get("text").asText());
        });
    }

    private record BadSequence(
            String name, int pageSize, int expectedRequests, List<Reply> replies) {}

    private static Stream<Arguments> malformedSequences() throws Exception {
        var missingHasMore = page(2, "[{\"a\":\"3\"},{\"a\":\"4\"}]", 4, false);
        missingHasMore.remove("has_more");

        var wrongIdFirst = page(0, "[{\"a\":\"1\"}]", 1, false);
        wrongIdFirst.put("evidence_id", "ev-other");

        var wrongIdMiddle = page(1, "[{\"a\":\"2\"}]", 2, false);
        wrongIdMiddle.put("evidence_id", "ev-other");

        var cases = List.of(
                new BadSequence("unverified_empty_table", 2, 1,
                        List.of(okPage(0, "[]", 2, false))),
                new BadSequence("changed_total_smaller", 2, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, true),
                        okPage(2, "[{\"a\":\"3\"}]", 3, false))),
                new BadSequence("changed_total_larger", 2, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, true),
                        okPage(2, "[{\"a\":\"3\"},{\"a\":\"4\"}]", 5, true))),
                new BadSequence("final_false_short_of_total", 2, 1,
                        List.of(okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, false))),
                new BadSequence("has_more_true_at_total", 2, 1,
                        List.of(okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 2, true))),
                new BadSequence("non_zero_first_page", 2, 1,
                        List.of(okPage(1, "[{\"a\":\"2\"}]", 2, false))),
                new BadSequence("lost_page_gap", 2, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 6, true),
                        okPage(4, "[{\"a\":\"5\"},{\"a\":\"6\"}]", 6, false))),
                new BadSequence("duplicate_page_reply", 2, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, true),
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, true))),
                new BadSequence("changed_total_on_a_page_that_fills_the_first_total", 2, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, true),
                        okPage(2, "[{\"a\":\"3\"},{\"a\":\"4\"}]", 5, false))),
                new BadSequence("repeated_page_that_fills_the_total", 2, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, true),
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, false))),
                new BadSequence("shifted_first_page_that_fills_the_total", 2, 1,
                        List.of(okPage(1, "[{\"a\":\"2\"},{\"a\":\"3\"}]", 2, false))),
                new BadSequence("empty_page_with_has_more_on_first", 2, 1,
                        List.of(okPage(0, "[]", 2, true))),
                new BadSequence("empty_page_with_has_more_in_middle", 2, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, true),
                        okPage(2, "[]", 4, true))),
                new BadSequence("overfull_page_exceeds_page_size", 2, 1,
                        List.of(okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"},{\"a\":\"3\"}]", 3, false))),
                new BadSequence("rows_exceed_total", 5, 1,
                        List.of(okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"},{\"a\":\"3\"}]", 2, false))),
                new BadSequence("different_evidence_id_on_first", 2, 1,
                        List.of(new Reply(200, wrongIdFirst.toString()))),
                new BadSequence("different_evidence_id_in_middle", 1, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"}]", 2, true),
                        new Reply(200, wrongIdMiddle.toString()))),
                new BadSequence("malformed_page_in_middle_missing_has_more", 2, 2, List.of(
                        okPage(0, "[{\"a\":\"1\"},{\"a\":\"2\"}]", 4, true),
                        new Reply(200, missingHasMore.toString()))));

        return Stream.of("sync", "async").flatMap(mode ->
                Stream.of("all", "count").flatMap(helper ->
                        cases.stream().map(c -> Arguments.of(
                                mode, helper, c.name(), c.pageSize(),
                                c.expectedRequests(), c.replies()))));
    }

    @ParameterizedTest(name = "{0} {1} {2}")
    @MethodSource("malformedSequences")
    void malformedSequenceFailsWholeReadWithBoundedRequests(
            String mode, String helper, String name, int pageSize,
            int expectedRequests, List<Reply> replies) throws Exception {
        serving(scripted(replies), (options, queries) -> {
            var caught = assertThrows(UnexpectedServerException.class,
                    () -> runHelper(mode, helper, options, pageSize));
            assertFalse(caught.isTransient());
            assertEquals(expectedRequests, queries.size(), name);
        });
    }

    @Test
    void sequenceErrorOmitsRowValues() throws Exception {
        var replies = List.of(okPage(0, "[{\"note\":\"cell-value-99\"}]", 2, false));
        serving(scripted(replies), (options, queries) -> {
            var caught = assertThrows(UnexpectedServerException.class,
                    () -> callAll("sync", options, 2));
            assertFalse(caught.getMessage().contains("cell-value-99"), caught.getMessage());
        });
    }

    @ParameterizedTest
    @CsvSource({"sync,all", "sync,count", "async,all", "async,count"})
    void evidenceForbiddenBetweenPagesPassesThroughWithStatus403(String mode, String helper)
            throws Exception {
        String problem = "{\"type\":\"https://munarium.ioka.io/problems/evidence-forbidden\","
                + "\"title\":\"evidence-forbidden\",\"status\":403,"
                + "\"detail\":\"clearance withdrawn\"}";
        var replies = List.of(
                okPage(0, "[{\"a\":\"1\"}]", 2, true),
                new Reply(403, problem));
        serving(scripted(replies), (options, queries) -> {
            var caught = assertThrows(UnexpectedServerException.class,
                    () -> runHelper(mode, helper, options, 1));
            assertEquals(403, caught.status());
            assertEquals(2, queries.size());
        });
    }

    @ParameterizedTest
    @CsvSource({
        "sync,all,0", "sync,all,-1",
        "sync,count,0", "sync,count,-1",
        "async,all,0", "async,all,-1",
        "async,count,0", "async,count,-1",
    })
    void invalidPageSizeIsRefusedBeforeAnyRequest(String mode, String helper, int badSize)
            throws Exception {
        serving(scripted(List.of()), (options, queries) -> {
            assertThrows(InvalidInputException.class,
                    () -> runHelper(mode, helper, options, badSize));
            assertTrue(queries.isEmpty());
        });
    }

    @Test
    void grpcClientRefusesWholeTableHelpersSyncAndAsync() {
        var grpcOpts = MunariumClientOptions.of("127.0.0.1:1").withToken("t").withUid("u");
        try (var sync = MunariumClient.grpc(grpcOpts)) {
            var e1 = assertThrows(UnsupportedTransportException.class,
                    () -> sync.evidence.allEvidenceRows(EVIDENCE_ID));
            var e2 = assertThrows(UnsupportedTransportException.class,
                    () -> sync.evidence.countEvidenceRows(EVIDENCE_ID));
            assertTrue(e1.getMessage().contains("/v1/evidence/{id}/rows"), e1.getMessage());
            assertTrue(e2.getMessage().contains("/v1/evidence/{id}/rows"), e2.getMessage());
        }
        try (var async = AsyncMunariumClient.grpc(grpcOpts)) {
            var c1 = assertThrows(CompletionException.class,
                    () -> async.evidence.allEvidenceRows(EVIDENCE_ID).join());
            var c2 = assertThrows(CompletionException.class,
                    () -> async.evidence.countEvidenceRows(EVIDENCE_ID).join());
            assertInstanceOf(UnsupportedTransportException.class, c1.getCause());
            assertInstanceOf(UnsupportedTransportException.class, c2.getCause());
        }
    }

    // -- Pages from a plane other than the REST transport --

    /** Read or count through a plane that hands over the same page every time. */
    private static void runOnPlane(String mode, String helper, Evidence.EvidenceRows page) {
        if ("sync".equals(mode)) {
            var plane = new Planes.EvidencePlane() {
                @Override
                public JsonNode evidence(String id) {
                    throw new UnsupportedOperationException();
                }

                @Override
                public Evidence.EvidenceRows evidenceRows(
                        String id, Params.EvidenceRowsQuery query) {
                    return page;
                }
            };
            if ("all".equals(helper)) {
                plane.allEvidenceRows(EVIDENCE_ID);
            } else {
                plane.countEvidenceRows(EVIDENCE_ID);
            }
            return;
        }
        var plane = new AsyncPlanes.EvidencePlane() {
            @Override
            public CompletableFuture<JsonNode> evidence(String id) {
                throw new UnsupportedOperationException();
            }

            @Override
            public CompletableFuture<Evidence.EvidenceRows> evidenceRows(
                    String id, Params.EvidenceRowsQuery query) {
                return CompletableFuture.completedFuture(page);
            }
        };
        CompletableFuture<?> read = "all".equals(helper)
                ? plane.allEvidenceRows(EVIDENCE_ID) : plane.countEvidenceRows(EVIDENCE_ID);
        joinUnwrapped(read);
    }

    @ParameterizedTest
    @CsvSource({"sync,all", "sync,count", "async,all", "async,count"})
    void aPlanePageWithoutObjectRowsIsRefused(String mode, String helper) throws Exception {
        assertThrows(UnexpectedServerException.class, () -> runOnPlane(mode, helper, null));
        assertThrows(UnexpectedServerException.class, () -> runOnPlane(mode, helper,
                new Evidence.EvidenceRows(EVIDENCE_ID, 0, null, 0, false)));
        for (JsonNode row : Arrays.asList(null, Json.MAPPER.readTree("null"),
                Json.MAPPER.readTree("[]"), Json.MAPPER.readTree("\"cell-text-1\""))) {
            var refused = assertThrows(UnexpectedServerException.class,
                    () -> runOnPlane(mode, helper, new Evidence.EvidenceRows(
                            EVIDENCE_ID, 0, Arrays.asList(row), 1, false)),
                    () -> "row " + row);
            assertFalse(refused.getMessage().contains("cell-text-1"));
        }
    }

    @ParameterizedTest
    @CsvSource({
        "sync,  all,   0, 0",
        "sync,  all,   2, 0",
        "sync,  all,   2, 1",
        "sync,  count, 0, 0",
        "sync,  count, 2, 0",
        "sync,  count, 2, 1",
        "async, all,   0, 0",
        "async, all,   2, 0",
        "async, all,   2, 1",
        "async, count, 0, 0",
        "async, count, 2, 0",
        "async, count, 2, 1",
    })
    void aPlanePageWithoutATotalIsRefused(String mode, String helper, int tableRows, int badPage) {
        var row = Json.MAPPER.createObjectNode().put("a", "cell-text-1");
        int pageCount = Math.max(1, tableRows);
        var pages = new ArrayList<Evidence.EvidenceRows>(pageCount);
        for (int i = 0; i < pageCount; i++) {
            pages.add(new Evidence.EvidenceRows(
                    EVIDENCE_ID, i, tableRows == 0 ? List.of() : List.of(row),
                    tableRows, i + 1 < tableRows));
        }
        var starts = new ArrayList<Integer>();
        var syncPlane = new Planes.EvidencePlane() {
            @Override
            public JsonNode evidence(String id) {
                throw new UnsupportedOperationException();
            }

            @Override
            public Evidence.EvidenceRows evidenceRows(String id, Params.EvidenceRowsQuery query) {
                starts.add(query.from());
                return pages.get(starts.size() - 1);
            }
        };
        var asyncPlane = new AsyncPlanes.EvidencePlane() {
            @Override
            public CompletableFuture<JsonNode> evidence(String id) {
                return CompletableFuture.failedFuture(new UnsupportedOperationException());
            }

            @Override
            public CompletableFuture<Evidence.EvidenceRows> evidenceRows(
                    String id, Params.EvidenceRowsQuery query) {
                starts.add(query.from());
                return CompletableFuture.completedFuture(pages.get(starts.size() - 1));
            }
        };

        // Control: the valid table returns the full rows or count.
        int validCount;
        if ("sync".equals(mode)) {
            validCount = "all".equals(helper)
                    ? syncPlane.allEvidenceRows(EVIDENCE_ID).size()
                    : syncPlane.countEvidenceRows(EVIDENCE_ID);
        } else {
            validCount = "all".equals(helper)
                    ? asyncPlane.allEvidenceRows(EVIDENCE_ID).join().size()
                    : asyncPlane.countEvidenceRows(EVIDENCE_ID).join();
        }
        assertEquals(tableRows, validCount);
        assertEquals(IntStream.range(0, pageCount).boxed().toList(), starts);

        // The same table with one total removed, so nothing else is wrong with it.
        starts.clear();
        var original = pages.get(badPage);
        pages.set(badPage, new Evidence.EvidenceRows(
                original.evidenceId(), original.from(), original.rows(),
                null, original.hasMore()));

        UnexpectedServerException caught;
        if ("sync".equals(mode)) {
            caught = assertThrows(UnexpectedServerException.class, () -> {
                if ("all".equals(helper)) {
                    syncPlane.allEvidenceRows(EVIDENCE_ID);
                } else {
                    syncPlane.countEvidenceRows(EVIDENCE_ID);
                }
            });
        } else {
            CompletableFuture<?> read = "all".equals(helper)
                    ? asyncPlane.allEvidenceRows(EVIDENCE_ID)
                    : asyncPlane.countEvidenceRows(EVIDENCE_ID);
            var completion = assertThrows(CompletionException.class, read::join);
            caught = assertInstanceOf(UnexpectedServerException.class, completion.getCause());
        }
        assertEquals("malformed evidence page sequence: a page has no total", caught.getMessage());
        assertNull(caught.status());
        assertFalse(caught.isTransient());
        assertEquals(IntStream.range(0, badPage + 1).boxed().toList(), starts);
    }

    @ParameterizedTest
    @ValueSource(strings = {"all", "count"})
    void aFailedPageFutureReachesTheCallerWithItsOwnCause(String helper) {
        var refusal = new UnexpectedServerException("access withdrawn", 403);
        var pending = new CompletableFuture<Evidence.EvidenceRows>();
        var plane = new AsyncPlanes.EvidencePlane() {
            @Override
            public CompletableFuture<JsonNode> evidence(String id) {
                throw new UnsupportedOperationException();
            }

            @Override
            public CompletableFuture<Evidence.EvidenceRows> evidenceRows(
                    String id, Params.EvidenceRowsQuery query) {
                return pending;
            }
        };
        CompletableFuture<?> read = "all".equals(helper)
                ? plane.allEvidenceRows(EVIDENCE_ID) : plane.countEvidenceRows(EVIDENCE_ID);
        pending.completeExceptionally(refusal);
        assertSame(refusal, assertThrows(ExecutionException.class, read::get).getCause());
        assertSame(refusal, assertThrows(CompletionException.class, read::join).getCause());
    }

    // -- Replies cut off in transit, and retries --

    /** One raw reply. A cut reply closes the connection halfway through its body. */
    private static byte[] raw(ObjectNode body, boolean cut, boolean sized) {
        byte[] data = body.toString().getBytes(UTF_8);
        var out = new ByteArrayOutputStream();
        out.writeBytes(("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n"
                + (sized ? "Content-Length: " + data.length + "\r\n" : "")
                + "Connection: close\r\n\r\n").getBytes(UTF_8));
        out.write(data, 0, cut ? data.length / 2 : data.length);
        return out.toByteArray();
    }

    /** Serve raw replies in order, one connection each, and record each query string. */
    private static void servingRaw(List<byte[]> replies, Check check) throws Exception {
        var queries = new CopyOnWriteArrayList<String>();
        Thread server;
        try (var listener = new ServerSocket(0, 50, InetAddress.getLoopbackAddress())) {
            server = Thread.ofVirtual().start(() -> {
                try {
                    for (byte[] reply : replies) {
                        try (var socket = listener.accept()) {
                            var in = socket.getInputStream();
                            var head = new ByteArrayOutputStream();
                            while (!head.toString(UTF_8).endsWith("\r\n\r\n")) {
                                int next = in.read();
                                if (next < 0) {
                                    return;
                                }
                                head.write(next);
                            }
                            queries.add(head.toString(UTF_8).split(" ", 3)[1].split("\\?", 2)[1]);
                            socket.getOutputStream().write(reply);
                            socket.shutdownOutput();
                        }
                    }
                } catch (IOException closed) {
                    // The check has finished and closed the listener.
                }
            });
            check.run(MunariumClientOptions.of("http://127.0.0.1:" + listener.getLocalPort()),
                    queries);
        }
        assertTrue(server.join(Duration.ofSeconds(5)));
    }

    @ParameterizedTest
    @CsvSource({"sync,all", "sync,count", "async,all", "async,count"})
    void aPageCutOffInTransitFailsTheWholeRead(String mode, String helper) throws Exception {
        var first = page(0, "[{\"a\":\"1\"}]", 2, true);
        var last = page(1, "[{\"a\":\"2\"}]", 2, false);
        servingRaw(List.of(raw(first, true, true)), (options, queries) -> {
            assertThrows(MunariumTransportException.class,
                    () -> runHelper(mode, helper, options.withReadRetries(0), 1));
            assertEquals(List.of("from=0&limit=1"), queries);
        });
        servingRaw(List.of(raw(first, false, true), raw(last, true, true)), (options, queries) -> {
            assertThrows(MunariumTransportException.class,
                    () -> runHelper(mode, helper, options.withReadRetries(0), 1));
            assertEquals(List.of("from=0&limit=1", "from=1&limit=1"), queries);
        });
        servingRaw(List.of(raw(first, false, true), raw(last, true, false)), (options, queries) -> {
            assertThrows(UnexpectedServerException.class,
                    () -> runHelper(mode, helper, options.withReadRetries(0), 1));
            assertEquals(List.of("from=0&limit=1", "from=1&limit=1"), queries);
        });
    }

    @ParameterizedTest
    @ValueSource(strings = {"sync", "async"})
    void aRetriedPageIsCountedOnceAndAMalformedPageIsNotRetried(String mode) throws Exception {
        var first = page(0, "[{\"a\":\"1\"}]", 2, true);
        var last = page(1, "[{\"a\":\"2\"}]", 2, false);
        var replies = List.of(raw(first, false, true), raw(last, true, true), raw(last, false, true));
        var asked = List.of("from=0&limit=1", "from=1&limit=1", "from=1&limit=1");
        servingRaw(replies, (options, queries) -> {
            var rows = callAll(mode, options.withReadRetries(1), 1);
            assertEquals(List.of("1", "2"), rows.stream().map(r -> r.get("a").asText()).toList());
            assertEquals(asked, queries);
        });
        servingRaw(replies, (options, queries) -> {
            assertEquals(2, callCount(mode, options.withReadRetries(1), 1));
            assertEquals(asked, queries);
        });
        var noTotal = page(0, "[{\"a\":\"1\"}]", 2, true);
        noTotal.remove("total");
        for (String helper : List.of("all", "count")) {
            servingRaw(List.of(raw(noTotal, false, true), raw(first, false, true)),
                    (options, queries) -> {
                        assertThrows(UnexpectedServerException.class,
                                () -> runHelper(mode, helper, options.withReadRetries(2), 1));
                        assertEquals(List.of("from=0&limit=1"), queries);
                    });
        }
    }
}