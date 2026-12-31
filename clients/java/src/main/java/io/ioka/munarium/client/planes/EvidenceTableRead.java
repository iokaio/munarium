// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.planes;

import com.fasterxml.jackson.databind.JsonNode;
import io.ioka.munarium.client.errors.InvalidInputException;
import io.ioka.munarium.client.errors.UnexpectedServerException;
import io.ioka.munarium.client.model.Evidence;
import java.util.List;
import java.util.concurrent.CompletableFuture;
import java.util.function.IntFunction;

/**
 * The page-sequence rules behind {@code allEvidenceRows} and
 * {@code countEvidenceRows}, and the position of one whole-table read. It
 * accepts a page only when the page continues the last one, and reports
 * completion only on a page that is marked final and reaches the total. Every
 * other page throws, so a caller never sees part of a table.
 *
 * <p>Servers 1.5 and 1.6 can return wrong rows and a wrong count without an
 * error. During a rolling upgrade, one read can mix pages from old and new
 * replicas. For exact sealed rows and counts, use Server 1.7.0 or later on
 * every replica.
 */
final class EvidenceTableRead {
    /**
     * Rows requested per page unless the caller chooses. Every supported
     * Server serves this many; one that serves fewer still pages correctly,
     * because the next start follows the rows received.
     */
    private static final int DEFAULT_PAGE_SIZE = 1_000;

    private final String evidenceId;
    private final int pageSize;
    /** Where accepted rows go, or null to count them only. */
    private final List<JsonNode> rows;
    private Integer total;
    private int nextFrom;

    EvidenceTableRead(String evidenceId, Integer pageSize, List<JsonNode> rows) {
        if (pageSize != null && pageSize < 1) {
            throw new InvalidInputException("pageSize must be at least 1");
        }
        this.evidenceId = evidenceId;
        this.pageSize = pageSize == null ? DEFAULT_PAGE_SIZE : pageSize;
        this.rows = rows;
    }

    /** Read every page and return the number of rows. */
    int run(Planes.EvidencePlane plane) {
        while (!accept(plane.evidenceRows(evidenceId, next()))) {
            // Each accepted page moves the next start.
        }
        return nextFrom;
    }

    /** Both helpers must check the same future that the caller can cancel. */
    <T> CompletableFuture<T> run(AsyncPlanes.EvidencePlane plane, IntFunction<T> finish) {
        var result = new CompletableFuture<T>();
        advance(plane, finish, result, null);
        return result;
    }

    private <T> void advance(AsyncPlanes.EvidencePlane plane, IntFunction<T> finish,
            CompletableFuture<T> result, CompletableFuture<Evidence.EvidenceRows> ready) {
        try {
            // Consume already completed pages in a loop to keep the stack bounded.
            while (!result.isDone()) {
                var pending = ready == null ? plane.evidenceRows(evidenceId, next()) : ready;
                ready = null;
                if (!pending.isDone()) {
                    // Resume with the completed future so both paths use the
                    // same validation and exception handling below.
                    pending.whenComplete((page, failure) -> advance(plane, finish, result, pending));
                    return;
                }
                if (accept(pending.join())) {
                    result.complete(finish.apply(nextFrom));
                    return;
                }
            }
        } catch (Throwable failure) {
            // A failure escaping whenComplete would only reach its discarded future.
            result.completeExceptionally(failure);
        }
    }

    private Params.EvidenceRowsQuery next() {
        return new Params.EvidenceRowsQuery(nextFrom, pageSize);
    }

    /**
     * Check the next page. True when the table is complete. A read ends in at
     * most {@code max(1, total)} pages: the first page fixes the total, and a
     * page that is not final must hold at least one row.
     */
    private boolean accept(Evidence.EvidenceRows page) {
        if (page == null) {
            throw malformed("missing row page");
        }
        if (!evidenceId.equals(page.evidenceId())) {
            throw malformed("a page names a different evidence_id");
        }
        if (page.from() != nextFrom) {
            throw malformed("expected a page from row " + nextFrom + ", got row " + page.from());
        }
        if (page.total() == null) {
            throw malformed("a page has no total");
        }
        if (page.rows() == null) {
            throw malformed("a page has no rows");
        }
        for (int i = 0; i < page.rows().size(); i++) {
            JsonNode row = page.rows().get(i);
            if (row == null || !row.isObject()) {
                throw malformed("rows[" + i + "] must be a JSON object");
            }
        }
        if (total == null) {
            total = page.total();
        } else if (!total.equals(page.total())) {
            throw malformed("the total changed from " + total + " to " + page.total());
        }
        int count = page.rows().size();
        if (count > pageSize) {
            throw malformed(count + " rows exceed the page size of " + pageSize);
        }
        long end = (long) nextFrom + count;
        if (end > total) {
            throw malformed("rows end at " + end + ", past the total of " + total);
        }
        if (page.hasMore() != end < total) {
            throw malformed("has_more is " + page.hasMore() + " after row " + end
                    + " of a total of " + total);
        }
        if (page.hasMore() && count == 0) {
            throw malformed("an empty page at row " + end + " of a total of " + total);
        }
        if (rows != null) {
            rows.addAll(page.rows());
        }
        nextFrom = (int) end;
        return !page.hasMore();
    }

    private static UnexpectedServerException malformed(String detail) {
        return new UnexpectedServerException("malformed evidence page sequence: " + detail, null);
    }
}
