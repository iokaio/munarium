// SPDX-License-Identifier: Apache-2.0
using System.Net.Security;
using System.Security.Authentication;
using System.Security.Cryptography.X509Certificates;

namespace Ioka.Munarium.Client;

/// <summary>Why the CA bundle callback of one handler refused Server
/// certificates. SslStream does not pass on a callback's reason, and throwing
/// from the callback would keep the TLS alert from the Server, so the callback
/// leaves the reason with the call that opened the connection.</summary>
internal sealed class CertificateRefusals
{
    private readonly AsyncLocal<CertificateRefusal?> _call = new();
    private string? _common;

    /// <summary>The reason every refusal so far has shared, or the sentence
    /// without a reason once two differ.</summary>
    internal string? Common => Volatile.Read(ref _common);

    /// <summary>Start one attempt. Call it from the async method that sends the
    /// request, so that the attempt ends with that method.</summary>
    internal CertificateRefusal Begin() => _call.Value = new CertificateRefusal(this);

    internal void Refused(SslPolicyErrors errors, X509Chain? chain)
    {
        var detail = CertificateFailure.Describe(
            // Only these two mean that no trusted authority was found. An
            // expired certificate is a chain error too.
            chain?.ChainStatus.Any(status => (status.Status &
                (X509ChainStatusFlags.UntrustedRoot | X509ChainStatusFlags.PartialChain)) != 0) == true,
            errors.HasFlag(SslPolicyErrors.RemoteCertificateNameMismatch));
        _call.Value?.Met(detail);
        var earlier = Interlocked.CompareExchange(ref _common, detail, null);
        if (earlier is not null && earlier != detail)
        {
            Volatile.Write(ref _common, CertificateFailure.Failed);
        }
    }
}

/// <summary>The refusal one attempt met. After an HTTP/2 connection fails, the
/// handler opens the next one for a waiting call in the context of the call that
/// failed. So only the first refusal seen here belongs to this attempt, and an
/// attempt that saw none uses the common reason.</summary>
internal sealed class CertificateRefusal(CertificateRefusals all)
{
    private string? _own;

    internal string? Detail => Volatile.Read(ref _own) ?? all.Common;

    internal void Met(string detail) => Interlocked.CompareExchange(ref _own, detail, null);
}

/// <summary>Messages for a failed connection. A refused Server certificate
/// gets a fixed sentence, because library text can quote the certificate.</summary>
internal static class CertificateFailure
{
    internal const string Failed = "server certificate verification failed";

    internal static string Describe(bool untrusted, bool wrongName) => (untrusted, wrongName) switch
    {
        (true, true) => Failed + ": the authority is untrusted and " +
            "the host name does not match",
        (true, false) => Failed + ": the authority is untrusted",
        (false, true) => Failed + ": the host name does not match",
        _ => Failed,
    };

    /// <summary>The sentence for a refused Server certificate, or null for any
    /// other failure. Without a CA bundle there is no <paramref name="refusal"/>:
    /// the platform's message names its findings by their enum names, and a
    /// message without them still identifies the failure.</summary>
    internal static string? Detail(Exception? error, CertificateRefusal? refusal)
    {
        for (; error is not null; error = error.InnerException)
        {
            // An alert is the Server refusing this client's certificate.
            if (error is not AuthenticationException ||
                !error.Message.Contains("certificate", StringComparison.OrdinalIgnoreCase) ||
                error.Message.Contains("alert", StringComparison.OrdinalIgnoreCase))
            {
                continue;
            }
            bool Names(string finding) => error.Message.Contains(finding, StringComparison.Ordinal);
            return refusal?.Detail ?? Describe(
                Names(nameof(X509ChainStatusFlags.UntrustedRoot)) || Names(nameof(X509ChainStatusFlags.PartialChain)),
                Names(nameof(SslPolicyErrors.RemoteCertificateNameMismatch)));
        }
        return null;
    }

    /// <summary>The message for a failure of the HTTP stack. Its own text for a
    /// TLS failure only points to an inner exception the caller never gets, and
    /// for a proxy it contains the proxy's URL.</summary>
    internal static string WireDetail(Exception error, CertificateRefusal? refusal)
    {
        if (Detail(error, refusal) is { } certificate) return certificate;
        var kind = (error as HttpRequestException)?.HttpRequestError;
        var detail = kind == HttpRequestError.SecureConnectionError
            ? $"TLS connection failed: {error.GetBaseException().Message}"
            : error.Message;
        return detail.Contains("://", StringComparison.Ordinal) ? $"connection failed ({kind})" : detail;
    }
}
