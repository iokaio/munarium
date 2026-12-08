// SPDX-License-Identifier: Apache-2.0
using Grpc.Core;
using Grpc.Net.Client;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public class ServerApiTransportTests
{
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
