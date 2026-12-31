// SPDX-License-Identifier: Apache-2.0
// What the caller learns when a connection fails: a refused Server
// certificate names its cause, and a reply body that ends early is a transport
// failure that only reads repeat. Every certificate is generated for the run;
// nothing is committed.

using System.Net;
using System.Net.Security;
using System.Net.Sockets;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using Grpc.Core;
using Grpc.Net.Client;
using Xunit;

namespace Ioka.Munarium.Client.Tests;

public sealed class WireFailureTests
{
    private const string Failed = "server certificate verification failed";
    private const string Untrusted = Failed + ": the authority is untrusted";
    private const string WrongName = Failed + ": the host name does not match";
    private const string Both = Failed + ": the authority is untrusted and " +
        "the host name does not match";
    // A name costs a failed IPv6 attempt per connection on some systems.
    private const string Host = "127.0.0.1";
    private const string OtherHost = "other.fixture.test";
    private const string Head = """{"head_seq":7}""";

    /// <summary>A throwaway authority and the PEM file a client is given to trust it.</summary>
    private sealed class Authority : IDisposable
    {
        private readonly ECDsa _key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        private readonly X509Certificate2 _root;
        private readonly string _path = Path.Combine(Path.GetTempPath(), $"wire-{Guid.NewGuid()}.pem");

        internal Authority()
        {
            var request = new CertificateRequest(
                $"CN=authority-marker {Guid.NewGuid()}", _key, HashAlgorithmName.SHA256);
            request.CertificateExtensions.Add(new X509BasicConstraintsExtension(true, false, 0, true));
            _root = request.CreateSelfSigned(
                DateTimeOffset.UtcNow.AddYears(-10), DateTimeOffset.UtcNow.AddDays(2));
            File.WriteAllText(_path, _root.ExportCertificatePem());
        }

        internal X509Certificate2 Leaf(string host, bool expired = false)
        {
            using var key = ECDsa.Create(ECCurve.NamedCurves.nistP256);
            var request = new CertificateRequest("CN=leaf-marker", key, HashAlgorithmName.SHA256);
            var names = new SubjectAlternativeNameBuilder();
            if (IPAddress.TryParse(host, out var address)) names.AddIpAddress(address);
            else names.AddDnsName(host);
            request.CertificateExtensions.Add(names.Build());
            var end = expired ? DateTimeOffset.UtcNow.AddDays(-1) : DateTimeOffset.UtcNow.AddDays(1);
            using var issued = request.Create(
                _root.SubjectName, X509SignatureGenerator.CreateForECDsa(_key),
                end.AddDays(-30), end, Guid.NewGuid().ToByteArray());
            using var withKey = issued.CopyWithPrivateKey(key);
            // Windows TLS cannot use an ephemeral key.
            return X509CertificateLoader.LoadPkcs12(withKey.Export(X509ContentType.Pkcs12), null);
        }

        internal MunariumClientOptions TrustedBy(string endpoint) =>
            Options(endpoint) with { CaBundleFile = _path };

        public void Dispose()
        {
            File.Delete(_path);
            _root.Dispose();
            _key.Dispose();
        }
    }

    /// <summary>Serve the replies in order, one connection each, repeating the last one.</summary>
    private sealed class Listener : IDisposable
    {
        private readonly TcpListener _tcp = new(IPAddress.Loopback, 0);
        private readonly X509Certificate2? _certificate;
        private readonly X509Certificate2? _then;
        private int _connections;
        private readonly byte[][] _replies;
        private readonly bool _http2;
        private readonly bool _askClient;
        private int _requests;

        internal Listener(
            X509Certificate2? certificate, string[] replies, bool http2 = false, bool askClient = false,
            X509Certificate2? then = null)
        {
            _certificate = certificate;
            _then = then;
            _replies = [.. replies.Select(Encoding.ASCII.GetBytes)];
            _http2 = http2;
            _askClient = askClient;
            _tcp.Start();
            _ = Task.Run(AcceptAsync);
        }

        internal int Requests => Volatile.Read(ref _requests);
        internal string Endpoint =>
            $"{(_certificate is null ? "http" : "https")}://{Host}:{((IPEndPoint)_tcp.LocalEndpoint).Port}";

        private async Task AcceptAsync()
        {
            while (true)
            {
                TcpClient socket;
                try { socket = await _tcp.AcceptTcpClientAsync(); }
                catch (Exception e) when (e is SocketException or ObjectDisposedException) { return; }
                using (socket)
                {
                    try { await ServeAsync(socket.GetStream()); }
                    catch (Exception e) when (e is IOException or AuthenticationException) { }
                }
            }
        }

        private async Task ServeAsync(Stream stream)
        {
            if (_certificate is not null)
            {
                var tls = new SslStream(stream);
                stream = tls;
                await tls.AuthenticateAsServerAsync(new SslServerAuthenticationOptions
                {
                    ServerCertificate = _connections++ == 0 ? _certificate : _then ?? _certificate,
                    ApplicationProtocols = [_http2 ? SslApplicationProtocol.Http2 : SslApplicationProtocol.Http11],
                    ClientCertificateRequired = _askClient,
                    RemoteCertificateValidationCallback = _askClient ? (_, given, _, _) => given is not null : null,
                });
            }
            await using (stream)
            {
                var request = new List<byte>();
                var one = new byte[1];
                while (request.Count < 4 || !request.TakeLast(4).SequenceEqual("\r\n\r\n"u8.ToArray()))
                {
                    if (await stream.ReadAsync(one) == 0) return;
                    request.Add(one[0]);
                }
                var length = Encoding.ASCII.GetString([.. request]).Split("\r\n")
                    .Where(line => line.StartsWith("Content-Length:", StringComparison.OrdinalIgnoreCase))
                    .Select(line => int.Parse(line["Content-Length:".Length..])).FirstOrDefault();
                await stream.ReadExactlyAsync(new byte[length]);
                var at = Interlocked.Increment(ref _requests) - 1;
                await stream.WriteAsync(_replies[Math.Min(at, _replies.Length - 1)]);
            }
        }

        public void Dispose() => _tcp.Dispose();
    }

    private static MunariumClientOptions Options(string endpoint) => new()
    {
        Endpoint = endpoint,
        Token = "token-marker",
        Uid = "user-1",
        RequestTimeout = TimeSpan.FromSeconds(10),
        ReadRetries = 0,
    };

    private static string Reply(string body, int status = 200) =>
        $"HTTP/1.1 {status} Scripted\r\nContent-Type: application/json\r\n" +
        $"Content-Length: {body.Length}\r\nConnection: close\r\n\r\n{body}";

    /// <summary>The same reply without its last bytes, although the header promises them.</summary>
    private static string Cut(string body, int status = 200) => Reply(body, status)[..^5];

    /// <summary>A chunked reply that never sends its final chunk. The JSON is
    /// complete, so only the framing shows that the reply is not.</summary>
    private static string CutChunked(string body) =>
        "HTTP/1.1 200 Scripted\r\nContent-Type: application/json\r\n" +
        $"Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n{body.Length:x}\r\n{body}\r\n";

    private static async Task<string> TransportAsync(Func<Task> call, bool reached)
    {
        var error = await Assert.ThrowsAsync<MunariumTransportException>(call);
        Assert.Equal(reached, error.MayHaveReachedServer);
        foreach (var absent in new[]
            { "://", Host, OtherHost, "marker", "/v1/", "BEGIN CERTIFICATE", "inner exception" })
        {
            Assert.DoesNotContain(absent, error.ToString().Split('\n')[0], StringComparison.Ordinal);
        }
        return error.Message;
    }

    private static async Task HeadAsync(MunariumClientOptions options)
    {
        await using var client = MunariumClient.Rest(options);
        await client.Query.HeadAsync("v");
    }

    private static async Task DrainAsync(ServerApiClient api)
    {
        var request = new ApiRequest { Path = new Dictionary<string, string> { ["id"] = "s" } };
        await foreach (var _ in api.TurnStreamAsync(request)) { }
    }

    /// <summary>The same refusal through every way to open a connection.</summary>
    private static async Task AssertRefusedAsync(
        X509Certificate2 certificate, Func<string, MunariumClientOptions> connect, string expected)
    {
        using (certificate)
        {
            using var rest = new Listener(certificate, [Reply(Head)]);
            Assert.Equal(expected, await TransportAsync(() => HeadAsync(connect(rest.Endpoint)), false));
            await using (var api = ServerApiClient.Rest(connect(rest.Endpoint)))
            {
                Assert.Equal(expected, await TransportAsync(() => api.VersionInfoAsync(new()), true));
                Assert.Equal(expected, await TransportAsync(() => DrainAsync(api), true));
            }
            Assert.Equal(0, rest.Requests);

            using var h2 = new Listener(certificate, [""], http2: true);
            await using var grpc = MunariumClient.Grpc(connect(h2.Endpoint));
            Assert.Equal(expected, await TransportAsync(() => grpc.Query.HeadAsync("v"), true));
            Assert.Equal(expected, await TransportAsync(
                () => grpc.Ingest.PutSourceAsync(Chunks.FromBytes(new byte[] { 1 }), ""), true));
            await using var grpcApi = ServerApiClient.Grpc(connect(h2.Endpoint));
            Assert.Equal(expected, await TransportAsync(() => grpcApi.VersionInfoAsync(new()), true));
            Assert.Equal(expected, await TransportAsync(() => DrainAsync(grpcApi), true));
        }
    }

    [Fact]
    public async Task AnUntrustedAuthorityIsNamed()
    {
        using Authority server = new(), other = new();
        await AssertRefusedAsync(server.Leaf(Host), other.TrustedBy, Untrusted);
        await AssertRefusedAsync(server.Leaf(Host), Options, Untrusted);
    }

    [Fact]
    public async Task AWrongHostNameIsNamed()
    {
        using var server = new Authority();
        await AssertRefusedAsync(server.Leaf(OtherHost), server.TrustedBy, WrongName);
        // Without the bundle the platform reports this cause alone.
        await AssertRefusedAsync(server.Leaf(OtherHost), Options, WrongName);
    }

    [Fact]
    public async Task BothCausesAreNamedTogether()
    {
        using Authority server = new(), other = new();
        await AssertRefusedAsync(server.Leaf(OtherHost), other.TrustedBy, Both);
    }

    /// <summary>One endpoint, two certificates: each call names the refusal it
    /// met. gRPC calls that wait for the same connection may give no reason,
    /// but never the reason of another certificate.</summary>
    [Fact]
    public async Task EachCallNamesItsOwnRefusal()
    {
        using Authority server = new(), other = new();
        using X509Certificate2 untrusted = other.Leaf(Host), wrongName = server.Leaf(OtherHost);

        async Task CheckAsync(bool http2, bool reached, Func<MunariumClientOptions, (IAsyncDisposable, Func<Task>[])> open)
        {
            using var listener = new Listener(untrusted, [Reply(Head)], http2, then: wrongName);
            var (client, calls) = open(server.TrustedBy(listener.Endpoint));
            await using (client)
            {
                Assert.Equal(Untrusted, await TransportAsync(calls[0], reached));
                foreach (var call in calls)
                {
                    Assert.Equal(WrongName, await TransportAsync(call, reached));
                }
                var details = await Task.WhenAll(Enumerable.Range(0, 8)
                    .Select(at => TransportAsync(calls[at % calls.Length], reached)));
                Assert.All(details, detail => Assert.Contains(
                    detail, http2 ? new[] { WrongName, Failed } : [WrongName]));
            }
        }

        await CheckAsync(false, false, options =>
        {
            var client = MunariumClient.Rest(options);
            return (client, [() => client.Query.HeadAsync("v")]);
        });
        await CheckAsync(true, true, options =>
        {
            var client = MunariumClient.Grpc(options);
            return (client, [() => client.Query.HeadAsync("v"),
                () => client.Ingest.PutSourceAsync(Chunks.FromBytes(new byte[] { 1 }), "")]);
        });
        foreach (var http2 in new[] { false, true })
        {
            await CheckAsync(http2, true, options =>
            {
                var api = http2 ? ServerApiClient.Grpc(options) : ServerApiClient.Rest(options);
                return (api, [() => api.VersionInfoAsync(new()), () => DrainAsync(api)]);
            });
        }
    }

    [Fact]
    public void AMessageThatQuotesAUrlIsReplaced()
    {
        var proxy = new HttpRequestException(HttpRequestError.ProxyTunnelError,
            "The proxy tunnel request to proxy 'http://user:secret@proxy.test/' failed.");
        Assert.Equal("connection failed (ProxyTunnelError)", CertificateFailure.WireDetail(proxy, null));
    }

    [Fact]
    public async Task AnotherCertificateFaultClaimsNoCause()
    {
        using var server = new Authority();
        await AssertRefusedAsync(server.Leaf(Host, expired: true), server.TrustedBy, Failed);
    }

    [Fact]
    public async Task ACallerOwnedTransportStillNamesTheFailure()
    {
        using var server = new Authority();
        using var certificate = server.Leaf(Host);
        using var rest = new Listener(certificate, [Reply(Head)]);

        // The platform's own check names its findings in the exception.
        using (var http = new HttpClient())
        {
            await using var client = MunariumClient.Rest(Options(rest.Endpoint), http);
            Assert.Equal(Untrusted, await TransportAsync(() => client.Query.HeadAsync("v"), false));
        }
        // A caller's callback gives no reason, so none is claimed.
        using (var handler = new SocketsHttpHandler())
        {
            handler.SslOptions.RemoteCertificateValidationCallback = (_, _, _, _) => false;
            using var http = new HttpClient(handler);
            await using var api = ServerApiClient.Rest(Options(rest.Endpoint), http);
            Assert.Equal(Failed, await TransportAsync(() => api.VersionInfoAsync(new()), true));
        }
        using var h2 = new Listener(certificate, [""], http2: true);
        using var channel = GrpcChannel.ForAddress(h2.Endpoint);
        await using var grpc = ServerApiClient.Grpc(Options(h2.Endpoint), channel);
        Assert.Equal(Untrusted, await TransportAsync(() => grpc.VersionInfoAsync(new()), true));
    }

    [Fact]
    public async Task AVerifiedConnectionWorks()
    {
        using var server = new Authority();
        using var certificate = server.Leaf(Host);
        using var rest = new Listener(certificate, [Reply(Head)]);
        await using var client = MunariumClient.Rest(server.TrustedBy(rest.Endpoint));
        Assert.Equal(7UL, await client.Query.HeadAsync("v"));
        await using var api = ServerApiClient.Rest(server.TrustedBy(rest.Endpoint));
        Assert.Equal(7, (await api.VersionInfoAsync(new())).Json().GetProperty("head_seq").GetInt32());

        // The gRPC request reaches the listener, which is no gRPC server.
        using var h2 = new Listener(certificate, [""], http2: true);
        await using var grpc = MunariumClient.Grpc(server.TrustedBy(h2.Endpoint));
        var error = await Assert.ThrowsAnyAsync<MunariumException>(() => grpc.Query.HeadAsync("v"));
        Assert.DoesNotContain("certificate", error.Message, StringComparison.OrdinalIgnoreCase);
        Assert.True(h2.Requests > 0);
    }

    [Fact]
    public async Task ACutBodyIsATransportFailureThatReadsRepeat()
    {
        using var server = new Authority();
        using var certificate = server.Leaf(Host);
        foreach (var body in new[] { Cut(Head), CutChunked(Head) })
        {
            foreach (var tls in new[] { null, certificate })
            {
                using var listener = new Listener(tls, [body]);
                await TransportAsync(
                    () => HeadAsync(server.TrustedBy(listener.Endpoint) with { ReadRetries = 2 }), true);
                Assert.Equal(3, listener.Requests);
            }
        }
    }

    /// <summary>An HTTP/2 answer to the first request: headers, then three bytes
    /// of a gRPC message that promises ten. The connection closes after it.</summary>
    private static readonly byte[] CutGrpc =
    [
        0, 0, 0, 4, 0, 0, 0, 0, 0, // SETTINGS
        0, 0, 20, 1, 4, 0, 0, 0, 1, 0x88, 0x0f, 0x10, 16, .. "application/grpc"u8, // HEADERS
        0, 0, 8, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 10, 1, 2, 3, // DATA
    ];

    [Fact]
    public async Task ACutGrpcReplyIsATransportFailure()
    {
        using var tcp = new TcpListener(IPAddress.Loopback, 0);
        tcp.Start();
        var requests = 0;
        _ = Task.Run(async () =>
        {
            while (true)
            {
                using var socket = await tcp.AcceptTcpClientAsync();
                var stream = socket.GetStream();
                var received = new List<byte>();
                var chunk = new byte[4096];
                // The message is a version id, "v", in its gRPC frame.
                while (received.ToArray().AsSpan().IndexOf<byte>([0, 0, 0, 0, 3, 0x0a, 1, (byte)'v']) < 0)
                {
                    var count = await stream.ReadAsync(chunk);
                    if (count == 0) break;
                    received.AddRange(chunk[..count]);
                }
                Interlocked.Increment(ref requests);
                await stream.WriteAsync(CutGrpc);
                await Task.Delay(50);
            }
        });
        var endpoint = $"http://127.0.0.1:{((IPEndPoint)tcp.LocalEndpoint).Port}";
        await using var client = MunariumClient.Grpc(Options(endpoint) with { ReadRetries = 1 });
        await TransportAsync(() => client.Query.HeadAsync("v"), true);
        Assert.Equal(2, Volatile.Read(ref requests));
    }

    [Fact]
    public async Task ACutBodyNeverRepeatsACommand()
    {
        using var listener = new Listener(null, [Cut("""{"version_id":"v"}""")]);
        await using var client = MunariumClient.Rest(Options(listener.Endpoint) with { ReadRetries = 2 });
        await TransportAsync(() => client.Commands.CreateVersionAsync(), true);
        Assert.Equal(1, listener.Requests);
    }

    private static string Page(int from, bool more) =>
        $$"""{"evidence_id":"ev","from":{{from}},"rows":[{"n":{{from}}}],"total":2,"has_more":{{(more ? "true" : "false")}}}""";

    [Fact]
    public async Task ACutTablePageIsReadAgainAndNeverReturnedInPart()
    {
        string first = Page(0, true), second = Page(1, false);
        using (var listener = new Listener(null, [Cut(first), Reply(first), Cut(second), Reply(second)]))
        {
            await using var client = MunariumClient.Rest(Options(listener.Endpoint) with { ReadRetries = 1 });
            var rows = await client.Evidence.AllRowsAsync("ev", 1);
            Assert.Equal([0, 1], rows.Select(row => row.GetProperty("n").GetInt32()));
            Assert.Equal(4, listener.Requests);
        }
        using (var listener = new Listener(null, [Reply(first), Cut(second)]))
        {
            await using var client = MunariumClient.Rest(Options(listener.Endpoint));
            await TransportAsync(() => client.Evidence.AllRowsAsync("ev", 1), true);
            Assert.Equal(2, listener.Requests);
        }
    }

    [Fact]
    public async Task ACutErrorBodyIsATransportFailure()
    {
        using var listener = new Listener(null, [Cut("""{"type":"https://munarium.ioka.io/problems/forbidden"}""", 403)]);
        await TransportAsync(() => HeadAsync(Options(listener.Endpoint) with { ReadRetries = 1 }), true);
        Assert.Equal(2, listener.Requests);
    }

    [Fact]
    public async Task TheCompleteApiReportsACutBodyOnce()
    {
        foreach (var status in new[] { 200, 403 })
        {
            using var listener = new Listener(null, [Cut(Head, status)]);
            await using var api = ServerApiClient.Rest(Options(listener.Endpoint) with { ReadRetries = 2 });
            await TransportAsync(() => api.VersionInfoAsync(new()), true);
            Assert.Equal(1, listener.Requests);
            await TransportAsync(() => DrainAsync(api), true);
            Assert.Equal(2, listener.Requests);
        }
    }

    [Fact]
    public async Task ACompleteBodyWithBadJsonIsNotRepeated()
    {
        using var listener = new Listener(null, [Reply("{\"h")]);
        var error = await Assert.ThrowsAsync<UnexpectedServerException>(
            () => HeadAsync(Options(listener.Endpoint) with { ReadRetries = 2 }));
        Assert.Equal(200, error.Status);
        Assert.Equal(1, listener.Requests);
    }

    /// <summary>A Server that requires a client certificate refuses the
    /// client, whose own check of the Server passed.</summary>
    [Fact]
    public async Task AMissingClientCertificateIsNotAServerCertificateFailure()
    {
        using var server = new Authority();
        using var certificate = server.Leaf(Host);
        using var listener = new Listener(certificate, [Reply(Head)], askClient: true);
        var error = await Assert.ThrowsAsync<MunariumTransportException>(
            () => HeadAsync(server.TrustedBy(listener.Endpoint)));
        Assert.DoesNotContain("verification failed", error.Message, StringComparison.Ordinal);
        Assert.Equal(0, listener.Requests);
    }

    [Fact]
    public void AStatusSentByTheServerIsNeverACertificateFailure()
    {
        var sent = new RpcException(new Grpc.Core.Status(
            StatusCode.Internal, "The remote certificate is invalid: UntrustedRoot"));
        Assert.IsType<MunariumStorageException>(Errors.FromRpc(sent));
    }
}
