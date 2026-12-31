// SPDX-License-Identifier: Apache-2.0
using System.Net.Security;
using System.Security.Cryptography;
using System.Security.Cryptography.X509Certificates;

namespace Ioka.Munarium.Client;

internal static class ClientTls
{
    internal static MunariumClientOptions Normalize(MunariumClientOptions options)
    {
        var input = options.Endpoint;
        var endpoint = input.Contains("://", StringComparison.Ordinal) ? input : "https://" + input;
        if (input.StartsWith('/') || !Uri.TryCreate(endpoint, UriKind.Absolute, out var uri) ||
            uri.Host.Length == 0 || uri.Scheme is not ("http" or "https"))
        {
            throw new InvalidInputException("Endpoint must use http or https and include a host.");
        }
        return options with { Endpoint = uri.AbsoluteUri };
    }

    internal static SocketsHttpHandler CreateHandler(
        MunariumClientOptions options, bool grpc = false, CertificateRefusals? refusals = null)
    {
        var handler = new SocketsHttpHandler
        {
            ConnectTimeout = options.ConnectTimeout,
            AllowAutoRedirect = false,
            EnableMultipleHttp2Connections = grpc,
        };
        if (options.CaBundleFile is not { } path ||
            !options.Endpoint.StartsWith("https://", StringComparison.OrdinalIgnoreCase))
        {
            return handler;
        }

        var roots = new X509Certificate2Collection();
        try
        {
            var pem = File.ReadAllText(path);
            var lines = pem.Split('\n');
            roots.ImportFromPem(pem);
            if (roots.Count == 0 ||
                lines.Count(line => line.TrimEnd('\r') == "-----BEGIN CERTIFICATE-----") != roots.Count ||
                lines.Count(line => line.TrimEnd('\r') == "-----END CERTIFICATE-----") != roots.Count)
            {
                throw new CryptographicException("Incomplete or empty CA bundle.");
            }
        }
        catch (Exception error) when (error is IOException or UnauthorizedAccessException or CryptographicException or ArgumentException)
        {
            foreach (var root in roots) root.Dispose();
            handler.Dispose();
            throw new InvalidInputException("Unreadable or invalid PEM CA bundle.");
        }

        handler.SslOptions.RemoteCertificateValidationCallback = (_, certificate, platformChain, errors) =>
        {
            if (errors == SslPolicyErrors.None)
            {
                return true;
            }
            // SslStream still matches the hostname. Only a chain failure can be
            // answered by the bundle.
            if (!errors.HasFlag(SslPolicyErrors.RemoteCertificateChainErrors) ||
                certificate is not X509Certificate2 leaf)
            {
                refusals?.Refused(errors, null);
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
            // Building the chain also shows whether a certificate for another
            // host at least comes from a trusted authority.
            if (chain.Build(leaf) && errors == SslPolicyErrors.RemoteCertificateChainErrors)
            {
                return true;
            }
            refusals?.Refused(errors, chain);
            return false;
        };
        return handler;
    }
}
