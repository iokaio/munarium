// SPDX-License-Identifier: Apache-2.0
// Complete evidence pages: every page field is required, on the real REST
// transport, so an incomplete reply can never read as an empty or a final
// page. No server: a scripted HttpMessageHandler answers each request.

using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Text.Json;
using System.Text.Json.Nodes;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class EvidenceTableTests
{
    private const string EvidenceId = "ev-table-1";

    /// <summary>Answers each request from the script and keeps its query.</summary>
    private sealed class ScriptedHandler(Func<int, (HttpStatusCode, string)> reply) : HttpMessageHandler
    {
        public List<string> Queries { get; } = [];

        protected override Task<HttpResponseMessage> SendAsync(
            HttpRequestMessage request, CancellationToken ct)
        {
            ct.ThrowIfCancellationRequested();
            Queries.Add(request.RequestUri!.Query);
            var (status, body) = reply(Queries.Count - 1);
            return Task.FromResult(new HttpResponseMessage(status)
            {
                Content = new StringContent(body, Encoding.UTF8, "application/json"),
            });
        }
    }

    private static MunariumClient RestOver(ScriptedHandler handler) =>
        MunariumClient.Rest(
            new MunariumClientOptions
            {
                Endpoint = "http://127.0.0.1:1",
                Token = "devtoken",
                Uid = "user-1",
                ReadRetries = 0,
            },
            new HttpClient(handler));

    private static JsonObject Page(int from, string rows, int total, bool hasMore) => new()
    {
        ["evidence_id"] = EvidenceId,
        ["from"] = from,
        ["rows"] = JsonNode.Parse(rows),
        ["total"] = total,
        ["has_more"] = hasMore,
    };

    private static async Task<UnexpectedServerException> RefusedPageAsync(JsonObject body)
    {
        await using var client = RestOver(new ScriptedHandler(_ => (HttpStatusCode.OK, body.ToJsonString())));
        return await Assert.ThrowsAsync<UnexpectedServerException>(
            () => client.Evidence.RowsAsync(EvidenceId));
    }

    [Theory]
    [InlineData("evidence_id")]
    [InlineData("from")]
    [InlineData("rows")]
    [InlineData("total")]
    [InlineData("has_more")]
    public async Task APageWithoutOneOfItsFieldsIsRefused(string field)
    {
        var body = Page(0, "[]", 0, false);
        Assert.True(body.Remove(field));
        await RefusedPageAsync(body);
    }

    [Theory]
    [InlineData("evidence_id", "null")]
    [InlineData("evidence_id", "7")]
    [InlineData("from", "null")]
    [InlineData("from", "-1")]
    [InlineData("from", "\"0\"")]
    [InlineData("from", "0.0")]
    [InlineData("rows", "null")]
    [InlineData("rows", "{}")]
    [InlineData("rows", "[\"cell-text-1\"]")]
    [InlineData("rows", "[null]")]
    [InlineData("rows", "[[]]")]
    [InlineData("total", "null")]
    [InlineData("total", "-1")]
    [InlineData("total", "\"0\"")]
    [InlineData("total", "0.0")]
    [InlineData("has_more", "null")]
    [InlineData("has_more", "\"false\"")]
    [InlineData("has_more", "0")]
    public async Task APageFieldThatIsNullOrOfTheWrongKindIsRefused(string field, string value)
    {
        var body = Page(0, "[]", 0, false);
        body[field] = JsonNode.Parse(value);
        var refused = await RefusedPageAsync(body);
        Assert.DoesNotContain("cell-text-1", refused.Message);
    }

    [Fact]
    public void AnEvidenceRowsValueCanStillBeBuiltWithoutEveryField()
    {
        // Callers that build a page for their own tests keep compiling.
        var built = new EvidenceRows { EvidenceId = EvidenceId };
        Assert.Empty(built.Rows);
        Assert.Null(built.Total);
    }

    // -- Whole-table read (AllRowsAsync) and count (CountRowsAsync) --

    private static ScriptedHandler Scripted(params (HttpStatusCode Status, string Body)[] replies) =>
        new(i => i < replies.Length
            ? replies[i]
            : throw new InvalidOperationException($"unexpected request #{i + 1} past scripted replies"));

    private static (HttpStatusCode, string) OkPage(int from, string rows, int total, bool hasMore) =>
        (HttpStatusCode.OK, Page(from, rows, total, hasMore).ToJsonString());

    private static async Task RunHelperAsync(
        MunariumClient client, string helper, int? pageSize = null, CancellationToken ct = default)
    {
        if (helper == "all")
        {
            _ = await client.Evidence.AllRowsAsync(EvidenceId, pageSize, ct);
        }
        else
        {
            _ = await client.Evidence.CountRowsAsync(EvidenceId, pageSize, ct);
        }
    }

    private sealed class MinimalEvidencePlane(Func<int?, int?, EvidenceRows> rows) : IEvidencePlane
    {
        public Task<JsonElement> GetAsync(string evidenceId, CancellationToken ct = default) =>
            throw new NotSupportedException();

        public Task<EvidenceRows> RowsAsync(
            string evidenceId, int? from = null, int? limit = null, CancellationToken ct = default) =>
            Task.FromResult(rows(from, limit));
    }

    [Fact]
    public async Task MinimalEvidencePlaneInheritsWholeTableDefaultMethods()
    {
        IEvidencePlane plane = new MinimalEvidencePlane((from, _) => new EvidenceRows
        {
            EvidenceId = EvidenceId,
            From = from ?? 0,
            Rows = [JsonDocument.Parse("""{"id":"0"}""").RootElement.Clone()],
            Total = 1,
            HasMore = false,
        });

        var all = await plane.AllRowsAsync(EvidenceId);
        Assert.Single(all);
        Assert.Equal("0", all[0].GetProperty("id").GetString());
        Assert.Equal(1, await plane.CountRowsAsync(EvidenceId));
    }

    [Fact]
    public async Task ContiguousPagesAssembleRowsAndVerifyCount()
    {
        (HttpStatusCode, string)[] replies =
        [
            OkPage(0, """[{"id":"0"},{"id":"1"}]""", 5, true),
            OkPage(2, """[{"id":"2"},{"id":"3"}]""", 5, true),
            OkPage(4, """[{"id":"4"}]""", 5, false),
        ];

        var allHandler = Scripted(replies);
        await using (var client = RestOver(allHandler))
        {
            var rows = await client.Evidence.AllRowsAsync(EvidenceId, pageSize: 2);
            Assert.Equal(["0", "1", "2", "3", "4"], rows.Select(r => r.GetProperty("id").GetString()));
            Assert.Equal(["?from=0&limit=2", "?from=2&limit=2", "?from=4&limit=2"], allHandler.Queries);
        }

        var countHandler = Scripted(replies);
        await using (var client = RestOver(countHandler))
        {
            var count = await client.Evidence.CountRowsAsync(EvidenceId, pageSize: 2);
            Assert.Equal(5, count);
            Assert.Equal(3, countHandler.Queries.Count);
        }
    }

    [Fact]
    public async Task DefaultPageSizeAndServerClampedPagesAdvanceByRowsReceived()
    {
        (HttpStatusCode, string)[] replies =
        [
            OkPage(0, """[{"id":"0"},{"id":"1"}]""", 3, true),
            OkPage(2, """[{"id":"2"}]""", 3, false),
        ];

        var defaultHandler = Scripted(replies);
        await using (var client = RestOver(defaultHandler))
        {
            var rows = await client.Evidence.AllRowsAsync(EvidenceId);
            Assert.Equal(3, rows.Count);
            Assert.Equal(["?from=0&limit=1000", "?from=2&limit=1000"], defaultHandler.Queries);
        }

        var largeHandler = Scripted(replies);
        await using (var client = RestOver(largeHandler))
        {
            var count = await client.Evidence.CountRowsAsync(EvidenceId, pageSize: 10_000);
            Assert.Equal(3, count);
            Assert.Equal(["?from=0&limit=10000", "?from=2&limit=10000"], largeHandler.Queries);
        }
    }

    [Fact]
    public async Task VerifiedEmptyTableReturnsEmptyAndZero()
    {
        var allHandler = Scripted(OkPage(0, "[]", 0, false));
        await using (var client = RestOver(allHandler))
        {
            var rows = await client.Evidence.AllRowsAsync(EvidenceId);
            Assert.Empty(rows);
            Assert.Single(allHandler.Queries);
        }

        var countHandler = Scripted(OkPage(0, "[]", 0, false));
        await using (var client = RestOver(countHandler))
        {
            Assert.Equal(0, await client.Evidence.CountRowsAsync(EvidenceId));
            Assert.Single(countHandler.Queries);
        }
    }

    [Fact]
    public async Task SealedNullsEmptyStringsAndQuotedLineBreaksSurvivePaging()
    {
        var handler = Scripted(
            OkPage(0, """[{"region":"EMEA","amount":"10.00","note":null},{"region":"AMER","amount":null,"note":""}]""", 3, true),
            OkPage(2, """[{"region":"APAC","amount":"0.00","note":"line 1\n\"quoted\""}]""", 3, false));
        await using (var client = RestOver(handler))
        {
            var rows = await client.Evidence.AllRowsAsync(EvidenceId, pageSize: 2);
            Assert.Equal(3, rows.Count);
            Assert.Equal(JsonValueKind.Null, rows[0].GetProperty("note").ValueKind);
            Assert.Equal(JsonValueKind.Null, rows[1].GetProperty("amount").ValueKind);
            Assert.Equal(JsonValueKind.String, rows[1].GetProperty("note").ValueKind);
            Assert.Equal("", rows[1].GetProperty("note").GetString());
            Assert.Equal("line 1\n\"quoted\"", rows[2].GetProperty("note").GetString());
        }

        var oneColHandler = Scripted(
            OkPage(0, """[{"text":null}]""", 2, true),
            OkPage(1, """[{"text":""}]""", 2, false));
        await using (var client = RestOver(oneColHandler))
        {
            var rows = await client.Evidence.AllRowsAsync(EvidenceId, pageSize: 1);
            Assert.Equal(2, rows.Count);
            Assert.Equal(JsonValueKind.Null, rows[0].GetProperty("text").ValueKind);
            Assert.Equal("", rows[1].GetProperty("text").GetString());
        }
    }

    public static TheoryData<string, string, int, int, string[]> MalformedSequences()
    {
        var missingHasMore = Page(2, """[{"a":"3"},{"a":"4"}]""", 4, false);
        missingHasMore.Remove("has_more");

        var wrongIdFirst = Page(0, """[{"a":"1"}]""", 1, false);
        wrongIdFirst["evidence_id"] = "ev-other";

        var wrongIdMiddle = Page(1, """[{"a":"2"}]""", 2, false);
        wrongIdMiddle["evidence_id"] = "ev-other";

        var cases = new (string Name, int PageSize, int ExpectedRequests, string[] Bodies)[]
        {
            ("unverified_empty_table", 2, 1, [Page(0, "[]", 2, false).ToJsonString()]),
            ("changed_total_smaller", 2, 2, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, true).ToJsonString(),
                Page(2, """[{"a":"3"}]""", 3, false).ToJsonString(),
            ]),
            ("changed_total_larger", 2, 2, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, true).ToJsonString(),
                Page(2, """[{"a":"3"},{"a":"4"}]""", 5, true).ToJsonString(),
            ]),
            ("final_false_short_of_total", 2, 1, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, false).ToJsonString(),
            ]),
            ("has_more_true_at_total", 2, 1, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 2, true).ToJsonString(),
            ]),
            ("non_zero_first_page", 2, 1, [
                Page(1, """[{"a":"2"}]""", 2, false).ToJsonString(),
            ]),
            ("lost_page_gap", 2, 2, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 6, true).ToJsonString(),
                Page(4, """[{"a":"5"},{"a":"6"}]""", 6, false).ToJsonString(),
            ]),
            ("duplicate_page_reply", 2, 2, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, true).ToJsonString(),
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, true).ToJsonString(),
            ]),
            ("changed_total_on_a_page_that_fills_the_first_total", 2, 2, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, true).ToJsonString(),
                Page(2, """[{"a":"3"},{"a":"4"}]""", 5, false).ToJsonString(),
            ]),
            ("repeated_page_that_fills_the_total", 2, 2, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, true).ToJsonString(),
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, false).ToJsonString(),
            ]),
            ("shifted_first_page_that_fills_the_total", 2, 1, [
                Page(1, """[{"a":"2"},{"a":"3"}]""", 2, false).ToJsonString(),
            ]),
            ("empty_page_with_has_more_on_first", 2, 1, [
                Page(0, "[]", 2, true).ToJsonString(),
            ]),
            ("empty_page_with_has_more_in_middle", 2, 2, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, true).ToJsonString(),
                Page(2, "[]", 4, true).ToJsonString(),
            ]),
            ("overfull_page_exceeds_page_size", 2, 1, [
                Page(0, """[{"a":"1"},{"a":"2"},{"a":"3"}]""", 3, false).ToJsonString(),
            ]),
            ("rows_exceed_total", 5, 1, [
                Page(0, """[{"a":"1"},{"a":"2"},{"a":"3"}]""", 2, false).ToJsonString(),
            ]),
            ("different_evidence_id_on_first", 2, 1, [wrongIdFirst.ToJsonString()]),
            ("different_evidence_id_in_middle", 1, 2, [
                Page(0, """[{"a":"1"}]""", 2, true).ToJsonString(),
                wrongIdMiddle.ToJsonString(),
            ]),
            ("malformed_page_in_middle_missing_has_more", 2, 2, [
                Page(0, """[{"a":"1"},{"a":"2"}]""", 4, true).ToJsonString(),
                missingHasMore.ToJsonString(),
            ]),
        };

        var data = new TheoryData<string, string, int, int, string[]>();
        foreach (var helper in new[] { "all", "count" })
        {
            foreach (var c in cases)
            {
                data.Add(helper, c.Name, c.PageSize, c.ExpectedRequests, c.Bodies);
            }
        }
        return data;
    }

    [Theory]
    [MemberData(nameof(MalformedSequences))]
    public async Task MalformedSequenceFailsWholeReadWithBoundedRequests(
        string helper, string name, int pageSize, int expectedRequests, string[] bodies)
    {
        _ = name;
        var replies = bodies.Select(b => (HttpStatusCode.OK, b)).ToArray();
        var handler = Scripted(replies);
        await using var client = RestOver(handler);

        var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
            () => RunHelperAsync(client, helper, pageSize));
        Assert.False(caught.Transient);
        Assert.Equal(expectedRequests, handler.Queries.Count);
    }

    [Fact]
    public async Task SequenceErrorOmitsRowValues()
    {
        var handler = Scripted(OkPage(0, """[{"note":"cell-value-99"}]""", 2, false));
        await using var client = RestOver(handler);

        var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
            () => client.Evidence.AllRowsAsync(EvidenceId, pageSize: 2));
        Assert.DoesNotContain("cell-value-99", caught.Message);
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task RefusalBetweenPagesPassesThroughUnchanged(string helper)
    {
        const string problem = """
            {"type":"https://munarium.ioka.io/problems/forbidden","title":"forbidden",
             "status":403,"detail":"access withdrawn"}
            """;
        var handler = Scripted(
            OkPage(0, """[{"a":"1"}]""", 2, true),
            (HttpStatusCode.Forbidden, problem));
        await using var client = RestOver(handler);

        await Assert.ThrowsAsync<ForbiddenException>(() => RunHelperAsync(client, helper, pageSize: 1));
        Assert.Equal(2, handler.Queries.Count);
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task WithdrawnEvidenceAccessBetweenPagesKeepsItsStatus(string helper)
    {
        // The registry has no typed error for this slug, so the status carries it.
        const string problem = """
            {"type":"https://munarium.ioka.io/problems/evidence-forbidden",
             "title":"evidence-forbidden","status":403,"detail":"clearance withdrawn"}
            """;
        var handler = Scripted(
            OkPage(0, """[{"a":"1"}]""", 2, true),
            (HttpStatusCode.Forbidden, problem));
        await using var client = RestOver(handler);

        var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
            () => RunHelperAsync(client, helper, pageSize: 1));
        Assert.Equal(403, caught.Status);
        Assert.Contains("clearance withdrawn", caught.Message);
        Assert.Equal(2, handler.Queries.Count);
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task CallerCancellationBetweenPagesStopsWithoutPartialResult(string helper)
    {
        using var cts = new CancellationTokenSource();
        var handler = new ScriptedHandler(i =>
        {
            if (i == 0)
            {
                cts.Cancel();
                return OkPage(0, """[{"a":"1"}]""", 2, true);
            }
            return OkPage(1, """[{"a":"2"}]""", 2, false);
        });
        await using var client = RestOver(handler);

        await Assert.ThrowsAnyAsync<OperationCanceledException>(
            () => RunHelperAsync(client, helper, pageSize: 1, ct: cts.Token));
        Assert.Single(handler.Queries);
    }

    [Theory]
    [InlineData("all", 0)]
    [InlineData("all", -1)]
    [InlineData("count", 0)]
    [InlineData("count", -1)]
    public async Task InvalidPageSizeIsRefusedBeforeAnyRequest(string helper, int badSize)
    {
        var handler = Scripted();
        await using var client = RestOver(handler);

        await Assert.ThrowsAsync<InvalidInputException>(() => RunHelperAsync(client, helper, badSize));
        Assert.Empty(handler.Queries);
    }

    [Fact]
    public async Task GrpcTransportFaultsWholeTableHelpersAtAwait()
    {
        await using var client = MunariumClient.Grpc(
            new MunariumClientOptions { Endpoint = "http://127.0.0.1:1", Token = "t" });

        var all = client.Evidence.AllRowsAsync(EvidenceId);
        var count = client.Evidence.CountRowsAsync(EvidenceId);

        var e1 = await Assert.ThrowsAsync<UnsupportedTransportException>(() => all);
        var e2 = await Assert.ThrowsAsync<UnsupportedTransportException>(() => count);
        Assert.Contains("/v1/evidence/{id}/rows", e1.Message);
        Assert.Contains("/v1/evidence/{id}/rows", e2.Message);
    }

    // -- Custom plane defensive checks (point 6) --

    private static async Task RunPlaneHelperAsync(IEvidencePlane plane, string helper)
    {
        if (helper == "all")
        {
            _ = await plane.AllRowsAsync(EvidenceId);
        }
        else
        {
            _ = await plane.CountRowsAsync(EvidenceId);
        }
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task CustomPlaneNullPageIsRefused(string helper)
    {
        IEvidencePlane plane = new MinimalEvidencePlane((_, _) => null!);
        var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
            () => RunPlaneHelperAsync(plane, helper));
        Assert.False(caught.Transient);
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task CustomPlaneNullRowsIsRefused(string helper)
    {
        IEvidencePlane plane = new MinimalEvidencePlane((_, _) => new EvidenceRows
        {
            EvidenceId = EvidenceId,
            From = 0,
            Rows = null!,
            Total = 0,
            HasMore = false,
        });
        var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
            () => RunPlaneHelperAsync(plane, helper));
        Assert.False(caught.Transient);
    }

    [Theory]
    [InlineData("all", "\"cell-text-1\"")]
    [InlineData("all", "7")]
    [InlineData("all", "null")]
    [InlineData("all", "[]")]
    [InlineData("count", "\"cell-text-1\"")]
    [InlineData("count", "7")]
    [InlineData("count", "null")]
    [InlineData("count", "[]")]
    public async Task CustomPlaneNonObjectRowIsRefused(string helper, string rowJson)
    {
        JsonElement badRow;
        using (var doc = JsonDocument.Parse(rowJson))
        {
            badRow = doc.RootElement.Clone();
        }
        IEvidencePlane plane = new MinimalEvidencePlane((_, _) => new EvidenceRows
        {
            EvidenceId = EvidenceId,
            From = 0,
            Rows = [badRow],
            Total = 1,
            HasMore = false,
        });
        var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
            () => RunPlaneHelperAsync(plane, helper));
        Assert.False(caught.Transient);
        Assert.DoesNotContain("cell-text-1", caught.Message);
    }

    [Theory]
    [InlineData("all", 0, 0)]
    [InlineData("all", 2, 0)]
    [InlineData("all", 2, 1)]
    [InlineData("count", 0, 0)]
    [InlineData("count", 2, 0)]
    [InlineData("count", 2, 1)]
    public async Task CustomPlanePageWithoutATotalIsRefused(string helper, int tableRows, int badPage)
    {
        var row = JsonSerializer.SerializeToElement(new { a = "cell-text-1" });
        // One row per page, or one empty page for an empty table.
        var pages = Enumerable.Range(0, Math.Max(1, tableRows)).Select(i => new EvidenceRows
        {
            EvidenceId = EvidenceId,
            From = i,
            Rows = tableRows == 0 ? [] : [row],
            Total = tableRows,
            HasMore = i + 1 < tableRows,
        }).ToArray();
        var starts = new List<int?>();
        IEvidencePlane plane = new MinimalEvidencePlane((from, _) =>
        {
            starts.Add(from);
            return pages[starts.Count - 1];
        });
        Assert.Equal(tableRows, helper == "all"
            ? (await plane.AllRowsAsync(EvidenceId)).Count
            : await plane.CountRowsAsync(EvidenceId));

        // The same table with one total removed, so nothing else is wrong with it.
        starts.Clear();
        pages[badPage] = pages[badPage] with { Total = null };
        var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
            () => RunPlaneHelperAsync(plane, helper));
        Assert.Equal("malformed evidence page sequence: a page has no total", caught.Message);
        Assert.False(caught.Transient);
        Assert.Equal(Enumerable.Range(0, badPage + 1).Select(i => (int?)i), starts);
    }

    // -- Empty/null bodies, cut-off replies, retries, and in-flight cancellation --

    [Theory]
    [InlineData("rows", "")]
    [InlineData("rows", "null")]
    [InlineData("rows", "[]")]
    [InlineData("all", "")]
    [InlineData("all", "null")]
    [InlineData("all", "[]")]
    [InlineData("count", "")]
    [InlineData("count", "null")]
    [InlineData("count", "[]")]
    public async Task SuccessReplyWithoutAPageIsRefused(string op, string body)
    {
        var handler = new ScriptedHandler(_ => (HttpStatusCode.OK, body));
        await using var client = RestOver(handler);

        var caught = await Assert.ThrowsAsync<UnexpectedServerException>(async () =>
        {
            if (op == "rows")
            {
                _ = await client.Evidence.RowsAsync(EvidenceId);
            }
            else
            {
                await RunHelperAsync(client, op);
            }
        });
        Assert.False(caught.Transient);
        Assert.Single(handler.Queries);
    }

    private sealed class AsyncScriptedHandler(
        Func<int, CancellationToken, Task<(HttpStatusCode, string)>> reply) : HttpMessageHandler
    {
        public List<string> Queries { get; } = [];

        protected override async Task<HttpResponseMessage> SendAsync(
            HttpRequestMessage request, CancellationToken ct)
        {
            ct.ThrowIfCancellationRequested();
            Queries.Add(request.RequestUri!.Query);
            var (status, body) = await reply(Queries.Count - 1, ct).ConfigureAwait(false);
            return new HttpResponseMessage(status)
            {
                Content = new StringContent(body, Encoding.UTF8, "application/json"),
            };
        }
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task CancellingReadInFlightStopsWithoutPartialResult(string helper)
    {
        var secondInFlight = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        using var cts = new CancellationTokenSource();
        var handler = new AsyncScriptedHandler(async (i, ct) =>
        {
            if (i == 0)
            {
                return OkPage(0, """[{"a":"1"}]""", 2, true);
            }
            secondInFlight.TrySetResult();
            await Task.Delay(Timeout.InfiniteTimeSpan, ct).ConfigureAwait(false);
            return OkPage(1, """[{"a":"2"}]""", 2, false);
        });
        await using var client = MunariumClient.Rest(
            new MunariumClientOptions
            {
                Endpoint = "http://127.0.0.1:1",
                Token = "devtoken",
                Uid = "user-1",
                ReadRetries = 0,
            },
            new HttpClient(handler));

        var task = RunHelperAsync(client, helper, pageSize: 1, ct: cts.Token);
        await secondInFlight.Task.WaitAsync(TimeSpan.FromSeconds(5));
        cts.Cancel();

        await Assert.ThrowsAnyAsync<OperationCanceledException>(() => task);
        Assert.Equal(2, handler.Queries.Count);
    }

    private static byte[] RawReply(JsonObject body, bool cut = false, bool sized = true)
    {
        var data = Encoding.UTF8.GetBytes(body.ToJsonString());
        var sizeHeader = sized ? $"content-length: {data.Length}\r\n" : "";
        var head = Encoding.ASCII.GetBytes(
            $"HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n{sizeHeader}connection: close\r\n\r\n");
        var bodyLen = cut ? data.Length / 2 : data.Length;
        var raw = new byte[head.Length + bodyLen];
        Buffer.BlockCopy(head, 0, raw, 0, head.Length);
        Buffer.BlockCopy(data, 0, raw, head.Length, bodyLen);
        return raw;
    }

    private static async Task WithLoopbackAsync(
        byte[][] replies, int readRetries, Func<MunariumClient, List<string>, Task> check)
    {
        var queries = new List<string>();
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        listener.Start();
        var port = ((IPEndPoint)listener.LocalEndpoint).Port;
        using var stop = new CancellationTokenSource();

        var serverTask = Task.Run(async () =>
        {
            foreach (var raw in replies)
            {
                TcpClient conn;
                try
                {
                    conn = await listener.AcceptTcpClientAsync(stop.Token).ConfigureAwait(false);
                }
                catch (OperationCanceledException)
                {
                    return;
                }
                catch (SocketException)
                {
                    return;
                }
                using (conn)
                await using (var stream = conn.GetStream())
                {
                    var headBuf = new MemoryStream();
                    var chunk = new byte[1024];
                    while (true)
                    {
                        var n = await stream.ReadAsync(chunk, stop.Token).ConfigureAwait(false);
                        if (n <= 0)
                        {
                            break;
                        }
                        headBuf.Write(chunk, 0, n);
                        if (Encoding.ASCII.GetString(headBuf.ToArray()).Contains("\r\n\r\n", StringComparison.Ordinal))
                        {
                            break;
                        }
                    }
                    var requestLine = Encoding.ASCII.GetString(headBuf.ToArray())
                        .Split("\r\n", 2)[0];
                    var target = requestLine.Split(' ')[1];
                    var qIndex = target.IndexOf('?');
                    queries.Add(qIndex >= 0 ? target[qIndex..] : "");
                    await stream.WriteAsync(raw, stop.Token).ConfigureAwait(false);
                    await stream.FlushAsync(stop.Token).ConfigureAwait(false);
                    conn.Client.Shutdown(SocketShutdown.Both);
                }
            }
        });

        try
        {
            await using var client = MunariumClient.Rest(new MunariumClientOptions
            {
                Endpoint = $"http://127.0.0.1:{port}",
                Token = "devtoken",
                Uid = "user-1",
                ReadRetries = readRetries,
            });
            await check(client, queries).ConfigureAwait(false);
        }
        finally
        {
            // The listener closes after the wait: an accept on a stopped one throws.
            stop.Cancel();
            try
            {
                await serverTask.WaitAsync(TimeSpan.FromSeconds(5)).ConfigureAwait(false);
            }
            catch (OperationCanceledException)
            {
            }
        }
    }

    [Theory]
    [InlineData("all", false)]
    [InlineData("all", true)]
    [InlineData("count", false)]
    [InlineData("count", true)]
    public async Task PageCutOffInTransitFailsWholeRead(string helper, bool onLaterPage)
    {
        var first = Page(0, """[{"a":"1"}]""", 2, true);
        var last = Page(1, """[{"a":"2"}]""", 2, false);
        var replies = onLaterPage
            ? new[] { RawReply(first), RawReply(last, cut: true) }
            : new[] { RawReply(first, cut: true) };

        await WithLoopbackAsync(replies, readRetries: 0, async (client, queries) =>
        {
            await Assert.ThrowsAsync<MunariumTransportException>(
                () => RunHelperAsync(client, helper, pageSize: 1));
            Assert.Equal(onLaterPage ? 2 : 1, queries.Count);
        });
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task CutPageWithoutLengthFailsWholeRead(string helper)
    {
        var first = Page(0, """[{"a":"1"}]""", 2, true);
        var last = Page(1, """[{"a":"2"}]""", 2, false);
        var replies = new[] { RawReply(first), RawReply(last, cut: true, sized: false) };

        await WithLoopbackAsync(replies, readRetries: 0, async (client, queries) =>
        {
            var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
                () => RunHelperAsync(client, helper, pageSize: 1));
            Assert.False(caught.Transient);
            Assert.Equal(["?from=0&limit=1", "?from=1&limit=1"], queries);
        });
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task RetriedPageIsCountedOnce(string helper)
    {
        var first = Page(0, """[{"a":"1"}]""", 2, true);
        var last = Page(1, """[{"a":"2"}]""", 2, false);
        var replies = new[] { RawReply(first), RawReply(last, cut: true), RawReply(last) };

        await WithLoopbackAsync(replies, readRetries: 1, async (client, queries) =>
        {
            if (helper == "all")
            {
                var rows = await client.Evidence.AllRowsAsync(EvidenceId, pageSize: 1);
                Assert.Equal(["1", "2"], rows.Select(r => r.GetProperty("a").GetString()));
            }
            else
            {
                Assert.Equal(2, await client.Evidence.CountRowsAsync(EvidenceId, pageSize: 1));
            }
            Assert.Equal(["?from=0&limit=1", "?from=1&limit=1", "?from=1&limit=1"], queries);
        });
    }

    [Theory]
    [InlineData("all")]
    [InlineData("count")]
    public async Task MalformedPageIsNotRetried(string helper)
    {
        var first = Page(0, """[{"a":"1"}]""", 2, true);
        var missingTotal = Page(0, """[{"a":"1"}]""", 2, true);
        missingTotal.Remove("total");
        var replies = new[] { RawReply(missingTotal), RawReply(first) };

        await WithLoopbackAsync(replies, readRetries: 2, async (client, queries) =>
        {
            var caught = await Assert.ThrowsAsync<UnexpectedServerException>(
                () => RunHelperAsync(client, helper, pageSize: 1));
            Assert.False(caught.Transient);
            Assert.Equal(["?from=0&limit=1"], queries);
        });
    }
}
