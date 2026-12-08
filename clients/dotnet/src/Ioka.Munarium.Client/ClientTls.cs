// SPDX-License-Identifier: Apache-2.0
using System.Net.Security;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;

namespace Ioka.Munarium.Client;

internal static class ClientTls
{
    internal static SocketsHttpHandler CreateHandler(
        MunariumClientOptions options, bool allowAutoRedirect = true, bool grpc = false)
    {
        var handler = new SocketsHttpHandler
        {
            ConnectTimeout = options.ConnectTimeout,
            AllowAutoRedirect = allowAutoRedirect,
            EnableMultipleHttp2Connections = grpc,
        };
        if (options.CaBundleFile is not { } path ||
            !options.Endpoint.StartsWith("https://", StringComparison.OrdinalIgnoreCase))
        {
            return handler;
        }

        var roots = new X509Certificate2Collection();
        roots.ImportFromPemFile(path);
        if (roots.Count == 0)
        {
            throw new CryptographicException("CA bundle contains no certificates.");
        }

        handler.SslOptions.RemoteCertificateValidationCallback = (_, certificate, platformChain, errors) =>
        {
            if (errors == SslPolicyErrors.None)
            {
                return true;
            }
            // SslStream still matches the hostname. Only retry a chain-only failure.
            if (errors != SslPolicyErrors.RemoteCertificateChainErrors ||
                certificate is not X509Certificate2 leaf)
            {
                return false;
            }
            using var chain = new X509Chain();
            chain.ChainPolicy.TrustMode = X509ChainTrustMode.CustomRootTrust;
            chain.ChainPolicy.CustomTrustStore.AddRange(roots);
            chain.ChainPolicy.ApplicationPolicy.Add(new Oid("1.3.6.1.5.5.7.3.1")); // TLS server authentication
            chain.ChainPolicy.RevocationMode = handler.SslOptions.CertificateRevocationCheckMode;
            if (platformChain is not null)
            {
                chain.ChainPolicy.ExtraStore.AddRange(platformChain.ChainPolicy.ExtraStore);
                foreach (var element in platformChain.ChainElements)
                {
                    chain.ChainPolicy.ExtraStore.Add(element.Certificate);
                }
            }
            return chain.Build(leaf);
        };
        return handler;
    }
}
