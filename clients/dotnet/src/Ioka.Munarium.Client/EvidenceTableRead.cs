// SPDX-License-Identifier: Apache-2.0
// The page-sequence rules behind IEvidencePlane.AllRowsAsync and
// CountRowsAsync.

using System.Text.Json;

namespace Ioka.Munarium.Client;

/// <summary>The position of one whole-table read. It accepts a page only when
/// the page continues the last one, and reports completion only on a page that
/// is marked final and reaches the total. Every other page throws, so a caller
/// never sees part of a table.</summary>
/// <remarks>
/// Servers 1.5 and 1.6 can return wrong rows and a wrong count without an
/// error. During a rolling upgrade, one read can mix pages from old and new
/// replicas. For exact sealed rows and counts, use Server 1.7.0 or later on
/// every replica.
/// </remarks>
internal sealed class EvidenceTableRead
{
    /// <summary>Rows requested per page unless the caller chooses. Every
    /// supported Server serves this many; one that serves fewer still pages
    /// correctly, because the next start follows the rows received.</summary>
    private const int DefaultPageSize = 1_000;

    private readonly string _evidenceId;
    private int? _total;

    public EvidenceTableRead(string evidenceId, int? pageSize)
    {
        if (pageSize < 1)
        {
            throw new InvalidInputException("pageSize must be at least 1");
        }
        _evidenceId = evidenceId;
        PageSize = pageSize ?? DefaultPageSize;
    }

    public int PageSize { get; }

    /// <summary>Rows accepted so far, which is also the next page's start.</summary>
    public int NextFrom { get; private set; }

    /// <summary>Check the next page. True when the table is complete. Ends in
    /// at most <c>max(1, total)</c> pages: the first page fixes the total, and
    /// a page that is not final must hold at least one row.</summary>
    public bool Accept(EvidenceRows? page)
    {
        // Another IEvidencePlane can hand over a page no transport has checked.
        if (page is null)
        {
            throw Malformed("missing row page");
        }
        if (page.EvidenceId != _evidenceId)
        {
            throw Malformed("a page names a different evidence_id");
        }
        if (page.From != NextFrom)
        {
            throw Malformed($"expected a page from row {NextFrom}, got row {page.From}");
        }
        if (page.Total is not { } total)
        {
            throw Malformed("a page has no total");
        }
        if (page.Rows is null)
        {
            throw Malformed("a page has no rows");
        }
        for (var i = 0; i < page.Rows.Count; i++)
        {
            if (page.Rows[i].ValueKind != JsonValueKind.Object)
            {
                throw Malformed($"rows[{i}] must be a JSON object");
            }
        }
        _total ??= total;
        if (total != _total)
        {
            throw Malformed($"the total changed from {_total} to {total}");
        }
        var count = page.Rows.Count;
        if (count > PageSize)
        {
            throw Malformed($"{count} rows exceed the page size of {PageSize}");
        }
        var end = (long)NextFrom + count;
        if (end > total)
        {
            throw Malformed($"rows end at {end}, past the total of {total}");
        }
        if (page.HasMore != end < total)
        {
            throw Malformed($"has_more is {page.HasMore} after row {end} of a total of {total}");
        }
        if (page.HasMore && count == 0)
        {
            throw Malformed($"an empty page at row {end} of a total of {total}");
        }
        NextFrom = (int)end;
        return !page.HasMore;
    }

    private static UnexpectedServerException Malformed(string detail) =>
        new($"malformed evidence page sequence: {detail}");
}
