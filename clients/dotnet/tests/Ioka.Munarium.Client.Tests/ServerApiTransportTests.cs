// SPDX-License-Identifier: Apache-2.0
using Grpc.Core;
using Grpc.Net.Client;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class ServerApiTransportTests
{
    [Fact]
    public void ReportPagesPreserveFiltersOnBothTransports()
    {
        var response = new ApiResponse(200, "application/json", "{\"next_cursor\":\"a_B-2\"}"u8.ToArray());
        var first = new ApiRequest { Query = [new("window", "1h")] }.WithReportPage(1, "old");
        var page = first.WithReportPage(1000, response.NextReportCursor());
        Assert.Equal("/v1/reports/endpoints?window=1h&limit=1000&cursor=a_B-2",
            ServerApiClient.UriFor("/v1/reports/endpoints", page));
        Assert.Equal(page.Query, ServerApiClient.Proto(page).QueryParameters
            .Select(p => new KeyValuePair<string, string>(p.Name, p.Value)));
        Assert.Equal("old", first.Query.Last().Value);
        Assert.DoesNotContain(page.WithReportPage(20).Query, p => p.Key == "cursor");
        Assert.Null(new ApiResponse(200, "application/json", "{}"u8.ToArray()).NextReportCursor());
    }

    private sealed class DownloadHandler(string text, string digest, int status) : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken cancellationToken)
        {
            var response = new HttpResponseMessage((System.Net.HttpStatusCode)status) { Content = new StringContent(text) };
            response.Headers.Add("X-Content-Sha256", digest);
            return Task.FromResult(response);
        }
    }

    [Theory]
    [InlineData("abc", 200, true)]
    [InlineData("ab", 200, false)]
    [InlineData("abd", 200, false)]
    [InlineData("ab", 206, true)]
    [InlineData("ac", 206, false)]
    [InlineData("", 404, false)]
    public async Task OriginalRequiresThePinnedDigestAtEnd(string text, int status, bool valid)
    {
        const string hash = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        const string rangeHash = "fb8e20fc2e4c3f248c60c39bd652f3c1347298bb977b8b4d5903b85055620603";
        var partial = status == 206;
        using var http = new HttpClient(new DownloadHandler(text, partial ? rangeHash : hash, status));
        await using var api = ServerApiClient.Rest(new() { Endpoint = "https://fixture.test" }, http);
        var request = new ApiRequest
        {
            Path = new Dictionary<string, string> { ["id"] = "manual", ["source_id"] = "src-1", ["sha256"] = hash },
            Query = partial
                ? [new("index_version", "iv-1"), new("range", "bytes=0-1")]
                : [new("index_version", "iv-1")],
        };
        async Task Read()
        {
            using var body = new MemoryStream();
            await foreach (var part in api.DownloadOriginalAsync(request)) body.Write(part.Body);
            Assert.Equal(text, System.Text.Encoding.UTF8.GetString(body.ToArray()));
        }
        if (valid) await Read();
        else
        {
            var error = await Assert.ThrowsAsync<MunariumTransportException>(Read);
            if (status == 404) Assert.Contains("older Server", error.Message);
        }
    }

    [Fact]
    public void SdkOwnedRestHandlerDisablesRedirects()
    {
        using var handler = ClientTls.CreateHandler(new() { Endpoint = "https://fixture.test" });
        Assert.False(handler.AllowAutoRedirect);
    }

    [Theory]
    [InlineData("HTTPS://fixture.test:50051", "https")]
    [InlineData("fixture.test:50051", "https")]
    [InlineData("http://fixture.test:50051", "http")]
    [InlineData("HTTP://fixture.test:50051", "http")]
    public async Task EndpointsSelectTlsAndLoadTheBundleOnlyForTls(string endpoint, string scheme)
    {
        var options = new MunariumClientOptions
        {
            Endpoint = endpoint,
            CaBundleFile = Path.Combine(Path.GetTempPath(), Guid.NewGuid() + ".pem"),
        };
        Assert.Equal(scheme, new Uri(ClientTls.Normalize(options).Endpoint).Scheme);
        if (scheme == "https")
        {
            AssertInvalidBundle(options);
        }
        else
        {
            await using var rest = MunariumClient.Rest(options);
            await using var grpc = MunariumClient.Grpc(options);
            await using var restApi = ServerApiClient.Rest(options);
            await using var grpcApi = ServerApiClient.Grpc(options);
        }
    }

    [Theory]
    [InlineData("")]
    [InlineData("-----BEGIN CERTIFICATE-----\ninvalid PEM\n-----END CERTIFICATE-----")]
    public void EmptyAndMalformedBundlesAreInvalidInput(string pem)
    {
        var path = Path.GetTempFileName();
        try
        {
            File.WriteAllText(path, pem);
            AssertInvalidBundle(new() { Endpoint = "https://fixture.test:50051", CaBundleFile = path });
        }
        finally { File.Delete(path); }
    }

    private static void AssertInvalidBundle(MunariumClientOptions options)
    {
        Assert.Throws<InvalidInputException>(() => MunariumClient.Rest(options));
        Assert.Throws<InvalidInputException>(() => MunariumClient.Grpc(options));
        Assert.Throws<InvalidInputException>(() => ServerApiClient.Rest(options));
        Assert.Throws<InvalidInputException>(() => ServerApiClient.Grpc(options));
    }

    [Fact]
    public void GrpcTlsHandshakeFailureIsATransportError()
    {
        var handshake = new HttpRequestException(HttpRequestError.SecureConnectionError, "TLS handshake failed");
        var clientFailure = new RpcException(new Status(StatusCode.Internal, "connection failed", handshake));
        Assert.IsType<MunariumTransportException>(Errors.FromRpc(clientFailure));

        var serverFailure = new RpcException(new Status(StatusCode.Internal, "storage failed"));
        Assert.IsType<MunariumStorageException>(Errors.FromRpc(serverFailure));
    }

    private sealed class MissingRoute : HttpMessageHandler
    {
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken token)
            => Task.FromResult(new HttpResponseMessage(System.Net.HttpStatusCode.NotFound));
    }

    [Fact]
    public async Task OlderServerReportsMissingFeedbackRoute()
    {
        using var http = new HttpClient(new MissingRoute());
        await using var client = ServerApiClient.Rest(new MunariumClientOptions { Endpoint = "https://fixture.invalid" }, http);
        var error = await Assert.ThrowsAsync<UnexpectedServerException>(() => client.ListAnswerFeedbackAsync());
        var queue = await Assert.ThrowsAsync<UnexpectedServerException>(() => client.ListReviewsAsync());
        Assert.Contains("Server does not provide this route", queue.Message);
        Assert.Equal(404, error.Status);
        Assert.Contains("Server does not provide this route", error.Message);
    }

    private sealed class Handler : HttpMessageHandler
    {
        public bool Disposed { get; private set; }
        protected override Task<HttpResponseMessage> SendAsync(HttpRequestMessage request, CancellationToken token)
            => Task.FromResult(new HttpResponseMessage(System.Net.HttpStatusCode.OK));
        protected override void Dispose(bool disposing) { Disposed = true; base.Dispose(disposing); }
    }

    [Fact]
    public async Task BorrowedHttpClientRemainsUsable()
    {
        var handler = new Handler();
        using var http = new HttpClient(handler);
        var client = ServerApiClient.Rest(new MunariumClientOptions { Endpoint = "https://fixture.invalid" }, http);
        await client.DisposeAsync();
        Assert.False(handler.Disposed);
        using var response = await http.GetAsync("https://fixture.invalid");
        Assert.True(response.IsSuccessStatusCode);
    }

    [Fact]
    public async Task BorrowedGrpcChannelRemainsUsable()
    {
        using var channel = GrpcChannel.ForAddress("https://fixture.invalid");
        var client = ServerApiClient.Grpc(new MunariumClientOptions { Endpoint = "https://fixture.invalid" }, channel);
        await client.DisposeAsync();
        Assert.NotNull(channel.CreateCallInvoker());
    }
}
