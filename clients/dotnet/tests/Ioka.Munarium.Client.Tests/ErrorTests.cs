// SPDX-License-Identifier: Apache-2.0
// Offline unit tests: error decoding, path encoding, retry-class semantics.

using Google.Protobuf;
using Google.Protobuf.WellKnownTypes;
using Grpc.Core;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class ErrorTests
{
    private static string ProblemJson(string slug, int status, string extra = "") =>
        $$"""
        {"type": "https://munarium.ioka.io/problems/{{slug}}", "title": "{{slug}}",
         "status": {{status}}, "detail": "{{slug}} detail"{{extra}}}
        """;

    [Theory]
    [InlineData("requests_per_minute", 2, true)]
    [InlineData("requests_per_minute", 0, false)]
    [InlineData("ingested_bytes_per_day", 1, false)]
    [InlineData("stored_bytes", 1, false)]
    [InlineData("unknown", 1, false)]
    public void OnlyMinuteQuotaCanRepeat(string quota, int seconds, bool repeat)
    {
        var body = ProblemJson("quota-exceeded", 429, $",\"quota\":\"{quota}\"");
        var error = Errors.FromProblem(429, body, TimeSpan.FromSeconds(seconds));
        Assert.Equal("quota-exceeded", error.Slug);
        Assert.Equal(TimeSpan.FromSeconds(seconds), error.RetryAfter);
        Assert.Equal(repeat, Retry.Retryable(RetryClass.Command, error));
        Assert.Equal(repeat, Retry.Retryable(RetryClass.Read, error));
    }

    private sealed class BusyHandler : HttpMessageHandler
    {
        public int Calls { get; private set; }

        protected override Task<HttpResponseMessage> SendAsync(
            HttpRequestMessage request, CancellationToken cancellationToken)
        {
            Calls++;
            var response = new HttpResponseMessage(System.Net.HttpStatusCode.ServiceUnavailable)
            {
                Content = new StringContent(ProblemJson("overloaded", 503)),
            };
            response.Headers.RetryAfter = new(TimeSpan.Zero);
            return Task.FromResult(response);
        }
    }

    [Fact]
    public async Task DelayedOverloadOnlyRepeatsAReadAndACommand()
    {
        var handler = new BusyHandler();
        using var http = new HttpClient(handler);
        await using var client = MunariumClient.Rest(new MunariumClientOptions
        {
            Endpoint = "http://127.0.0.1:1", Token = "test", ReadRetries = 1,
        }, http);

        async Task CheckAsync(Func<Task> send, int count)
        {
            var before = handler.Calls;
            var error = await Assert.ThrowsAsync<OverloadedException>(send);
            Assert.Equal(TimeSpan.Zero, error.RetryAfter);
            Assert.Equal(count, handler.Calls - before);
        }

        await CheckAsync(() => client.Query.HeadAsync("v"), 2);
        await CheckAsync(() => client.Commands.CreateVersionAsync(), 2);
        await CheckAsync(() => client.Sessions.TurnAsync("s", new TurnRequest { Query = "q" }), 1);
        await CheckAsync(() => client.Providers.CompleteAsync("p", "q"), 1);
    }

    private static MunariumException Refusal(string slug, long seconds)
    {
        var status = new Google.Rpc.Status();
        var hint = Any.Pack(new Google.Rpc.RetryInfo { RetryDelay = new Duration { Seconds = seconds } });
        if (seconds == -2) hint.Value = ByteString.CopyFrom(0xff);
        status.Details.Add(hint);
        status.Details.Add(Any.Pack(new Google.Rpc.ErrorInfo { Domain = "mmp.ioka.io", Reason = slug }));
        var trailers = new Metadata { { "grpc-status-details-bin", status.ToByteArray() } };
        return Errors.FromRpc(new RpcException(new Status(StatusCode.ResourceExhausted, "busy"), trailers));
    }

    [Fact]
    public void GrpcRetainsDelayAndSlug()
    {
        var limited = Assert.IsType<RateLimitedException>(Refusal("rate-limited", 60));
        Assert.Equal(TimeSpan.FromMinutes(1), limited.RetryAfter);
        Assert.Equal("daily-cap-reached", Refusal("daily-cap-reached", 86400).Slug);
    }

    [Theory]
    [InlineData("overloaded", 1, 2)]
    [InlineData("overloaded", 10, 1)]
    [InlineData("overloaded", -2, 2)]
    [InlineData("overloaded", -1, 2)]
    [InlineData("overloaded", long.MaxValue, 2)]
    [InlineData("rate-limited", 60, 1)]
    [InlineData("daily-cap-reached", 86400, 1)]
    [InlineData("run-locked", -1, 1)]
    public async Task ServerDelayOnlyPacesExistingRetries(string slug, long seconds, int expected)
    {
        foreach (var cls in new[] { RetryClass.Read, RetryClass.Command, RetryClass.Write })
        {
            var error = Refusal(slug, seconds);
            var attempts = 0;
            var waits = new List<TimeSpan>();
            var result = await Assert.ThrowsAnyAsync<MunariumException>(() =>
                Retry.RunAsync<int>(cls, 1, null, _ =>
                {
                    attempts++;
                    throw error;
                }, CancellationToken.None, TimeSpan.FromSeconds(3), (wait, _) =>
                {
                    waits.Add(wait);
                    return Task.CompletedTask;
                }));
            Assert.Same(error, result);
            Assert.Equal(slug, result.Slug);
            Assert.Equal(seconds is >= 0 and <= 86400 ? TimeSpan.FromSeconds(seconds) : null, result.RetryAfter);
            Assert.Equal(cls == RetryClass.Write ? 1 : expected, attempts);
            Assert.Equal(attempts - 1, waits.Count);
            if (waits.Count > 0)
            {
                if (seconds == 1) Assert.Equal(TimeSpan.FromSeconds(1), waits[0]);
                else Assert.InRange(waits[0].TotalMilliseconds, 50, 150);
            }
        }
    }

    [Fact]
    public void HeadConflictDecodesExtensions()
    {
        var e = Errors.FromProblem(
            409, ProblemJson("head-conflict", 409, ", \"expected\": 3, \"actual\": 7"), null);
        var conflict = Assert.IsType<HeadConflictException>(e);
        Assert.Equal(3UL, conflict.Expected);
        Assert.Equal(7UL, conflict.Actual);
    }

    [Fact]
    public void PolicyRejectionCarriesFindings()
    {
        var e = Errors.FromProblem(
            422,
            ProblemJson(
                "policy-rejection", 422,
                ", \"gate_findings\": [{\"rule_id\": \"gate.ledger-conflict\", " +
                "\"severity\": \"block\", \"message\": \"m\"}]"),
            null);
        var rejection = Assert.IsType<PolicyRejectionException>(e);
        Assert.Single(rejection.Findings);
        Assert.Equal("gate.ledger-conflict", rejection.Findings[0].RuleId);
        Assert.Equal(1UL, rejection.FindingsTotal);
        Assert.False(rejection.FindingsTruncated);
    }

    [Theory]
    [InlineData("unauthenticated", 401)]
    [InlineData("forbidden", 403)]
    public void AuthSlugsMapToTypedErrors(string slug, int status)
    {
        var e = Errors.FromProblem(status, ProblemJson(slug, status), null);
        Assert.Equal(slug, e.Slug);
    }

    [Fact]
    public void NotFoundUsesKindAndId()
    {
        var e = Errors.FromProblem(
            404, ProblemJson("not-found", 404, ", \"kind\": \"claim\", \"id\": \"c-1\""), null);
        var notFound = Assert.IsType<MunariumNotFoundException>(e);
        Assert.Equal("claim", notFound.Kind);
        Assert.Equal("c-1", notFound.Id);
        Assert.Contains("not-found detail", notFound.Message);
    }

    [Fact]
    public void OverloadedIsTypedAndTransient()
    {
        var e = Errors.FromProblem(503, ProblemJson("overloaded", 503), null);
        Assert.IsType<OverloadedException>(e);
        Assert.True(e.Transient);
        // an unknown slug on a 5xx gateway status is also transient
        var raw = Errors.FromProblem(503, "{\"type\": \"x\", \"status\": 503}", null);
        Assert.IsType<UnexpectedServerException>(raw);
        Assert.True(raw.Transient);
    }

    [Fact]
    public void RateLimitedCarriesRetryAfter()
    {
        var e = Errors.FromProblem(
            429, ProblemJson("rate-limited", 429), TimeSpan.FromSeconds(7));
        var limited = Assert.IsType<RateLimitedException>(e);
        Assert.Equal(TimeSpan.FromSeconds(7), limited.RetryAfter);
    }

    [Fact]
    public void NonJsonBodyIsUnexpected()
    {
        var e = Errors.FromProblem(500, "<html>boom</html>", null);
        Assert.IsType<UnexpectedServerException>(e);
    }

    [Fact]
    public void SegPercentEncodesPathSegments()
    {
        Assert.Equal("phase%2F1.reveal%3Fx", RestTransport.Seg("phase/1.reveal?x"));
        Assert.Equal("support-tickets%401", RestTransport.Seg("support-tickets@1"));
    }

    [Fact]
    public void DisputedIsSuccessNotError()
    {
        var outcome = new ClaimOutcome
        {
            Claim = new Claim
            {
                Id = "c-1", VersionId = "v-1", Seq = 2, ClaimType = "fact",
                Subject = "hero", Key = "eyes", Value = "blue",
                NormalizedText = "hero.eyes=blue", Status = "disputed",
                Provenance = "witnessed",
            },
            Findings =
            [
                new GateFinding
                {
                    RuleId = "gate.ledger-conflict", Severity = "block", Message = "m",
                },
            ],
            HeadSeq = 2,
        };
        Assert.True(outcome.IsDisputed);
    }
}
