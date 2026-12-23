// SPDX-License-Identifier: Apache-2.0
using System.Net;
using System.Net.Sockets;
using System.Net.Security;
using System.Security.Authentication;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;
using System.Text;
using Xunit;

namespace Ioka.Munarium.Matrix.Client.Tests;

public sealed class TlsTests
{
    [Fact]
    public async Task PrivateCaRequiresBundleAndMatchingHost()
    {
        using var rootKey = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        var rootRequest = new CertificateRequest("CN=Matrix test root", rootKey, HashAlgorithmName.SHA256);
        rootRequest.CertificateExtensions.Add(new X509BasicConstraintsExtension(true, false, 0, true));
        rootRequest.CertificateExtensions.Add(new X509KeyUsageExtension(X509KeyUsageFlags.KeyCertSign, true));
        var start = DateTimeOffset.UtcNow.AddMinutes(-5);
        var end = start.AddDays(1);
        using var root = rootRequest.CreateSelfSigned(start, end);
        using var leafKey = ECDsa.Create(ECCurve.NamedCurves.nistP256);
        var leafRequest = new CertificateRequest("CN=localhost", leafKey, HashAlgorithmName.SHA256);
        var san = new SubjectAlternativeNameBuilder();
        san.AddDnsName("localhost");
        leafRequest.CertificateExtensions.Add(san.Build());
        leafRequest.CertificateExtensions.Add(
            new X509EnhancedKeyUsageExtension(new OidCollection { new Oid("1.3.6.1.5.5.7.3.1") }, false));
        using var signed = leafRequest.Create(root, start, end, RandomNumberGenerator.GetBytes(16));
        using var generated = signed.CopyWithPrivateKey(leafKey);
        // Schannel needs a key it can open through the platform credential store.
        using var leaf = X509CertificateLoader.LoadPkcs12(generated.Export(X509ContentType.Pkcs12), null);

        var bundle = Path.GetTempFileName();
        using var listener = new TcpListener(IPAddress.Loopback, 0);
        using var stop = new CancellationTokenSource(TimeSpan.FromSeconds(30));
        listener.Start();
        var serving = ServeAsync(listener, leaf, stop.Token);
        try
        {
            await File.WriteAllTextAsync(bundle, root.ExportCertificatePem(), stop.Token);
            var port = ((IPEndPoint)listener.LocalEndpoint).Port;
            var options = new MatrixClientOptions { Endpoint = $"https://localhost:{port}" };
            using var untrusted = new MatrixClient(options);
            var untrustedError = await Assert.ThrowsAsync<MatrixException>(() => untrusted.VersionAsync(stop.Token));
            Assert.Equal(HttpRequestError.SecureConnectionError,
                Assert.IsType<HttpRequestException>(untrustedError.InnerException).HttpRequestError);

            using var trusted = new MatrixClient(options with { CaBundleFile = bundle });
            Assert.Equal("1.6.0", (await trusted.VersionAsync(stop.Token)).Version);

            using var wrongName = new MatrixClient(options with
            {
                Endpoint = $"https://127.0.0.1:{port}",
                CaBundleFile = bundle,
            });
            var wrongNameError = await Assert.ThrowsAsync<MatrixException>(() => wrongName.VersionAsync(stop.Token));
            Assert.Equal(HttpRequestError.SecureConnectionError,
                Assert.IsType<HttpRequestException>(wrongNameError.InnerException).HttpRequestError);

            using var supplied = new HttpClient();
            Assert.Throws<ArgumentException>(() => new MatrixClient(options with { CaBundleFile = bundle }, supplied));
        }
        finally
        {
            await stop.CancelAsync();
            await serving;
            File.Delete(bundle);
        }
    }

    private static async Task ServeAsync(TcpListener listener, X509Certificate2 leaf, CancellationToken stop)
    {
        try
        {
            while (true)
            {
                using var socket = await listener.AcceptTcpClientAsync(stop);
                await using var tls = new SslStream(socket.GetStream());
                try
                {
                    await tls.AuthenticateAsServerAsync(
                        new SslServerAuthenticationOptions { ServerCertificate = leaf }, stop);
                    using var reader = new StreamReader(tls, Encoding.ASCII, leaveOpen: true);
                    var line = await reader.ReadLineAsync(stop);
                    // Some platforms finish the handshake on the server before
                    // the client sends its rejection.
                    if (line is null) continue;
                    Assert.Equal("GET /version HTTP/1.1", line);
                    while (await reader.ReadLineAsync(stop) is { Length: > 0 }) { }
                    const string body = """{"version":"1.6.0","contract_version":"0.1.0","role":"all","lockstep_ok":true}""";
                    var response = $"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {body.Length}\r\nConnection: close\r\n\r\n{body}";
                    await tls.WriteAsync(Encoding.ASCII.GetBytes(response), stop);
                }
                catch (AuthenticationException)
                {
                    // A client refused the certificate during the handshake.
                }
                catch (IOException) when (socket.Client.Poll(0, SelectMode.SelectRead) && socket.Available == 0)
                {
                    // The peer closed the connection after rejecting the certificate.
                }
            }
        }
        catch (OperationCanceledException) when (stop.IsCancellationRequested)
        {
        }
    }
}
