// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.internal;

import io.grpc.Grpc;
import io.grpc.ManagedChannelBuilder;
import io.grpc.TlsChannelCredentials;
import io.ioka.munarium.client.MunariumClientOptions;
import io.ioka.munarium.client.errors.InvalidInputException;
import java.io.ByteArrayInputStream;
import java.io.IOException;
import java.net.URI;
import java.net.http.HttpClient;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.cert.CertPathBuilderException;
import java.security.cert.CertPathValidatorException;
import java.security.cert.CertificateException;
import java.security.cert.CertificateFactory;
import java.security.cert.PKIXReason;
import java.util.Locale;
import javax.net.ssl.SSLContext;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;

/** TLS setup shared by the SDK-owned REST and gRPC transports. */
public final class ClientTls {
    private ClientTls() {}

    /** Classify the verifier's failure without copying its diagnostics into the message. */
    public static String wireDetail(Throwable error, String fallback) {
        String failed = "server certificate verification failed";
        boolean certificate = false;
        for (Throwable cause = error; cause != null; cause = cause.getCause()) {
            if (cause instanceof CertPathBuilderException
                    || cause instanceof CertPathValidatorException validation
                    && validation.getReason() == PKIXReason.NO_TRUST_ANCHOR) {
                return failed + ": the authority is untrusted";
            }
            if (cause instanceof CertificateException
                    || cause instanceof CertPathValidatorException
                    || cause instanceof javax.net.ssl.SSLPeerUnverifiedException) {
                certificate = true;
                // JSSE reports name mismatch through CertificateException with no reason code.
                String message = String.valueOf(cause.getMessage()).toLowerCase(Locale.ROOT);
                if (message.contains("no subject alternative")
                        || message.contains("no name matching")
                        || message.contains("hostname mismatch")
                        || message.contains("host name does not match")) {
                    return failed + ": the host name does not match";
                }
            }
        }
        return certificate ? failed : fallback;
    }

    public static URI endpoint(String input) {
        int delimiter = input.indexOf("://");
        String scheme = delimiter < 0 ? "https" : input.substring(0, delimiter).toLowerCase(Locale.ROOT);
        String address = delimiter < 0 ? input : input.substring(delimiter + 3);
        if ((!scheme.equals("https") && !scheme.equals("http")) || address.startsWith("/")) {
            throw new InvalidInputException("Endpoint must use http or https and include a host.");
        }
        try {
            URI uri = URI.create(scheme + "://" + address);
            if (uri.getHost() != null) {
                return uri;
            }
        } catch (IllegalArgumentException e) {
            throw new InvalidInputException("Invalid endpoint.");
        }
        throw new InvalidInputException("Endpoint must include a host.");
    }

    public static HttpClient.Builder restBuilder(URI endpoint, MunariumClientOptions options) {
        var builder = HttpClient.newBuilder().connectTimeout(options.connectTimeout())
                .followRedirects(HttpClient.Redirect.NEVER);
        if (options.caBundleFile() != null && endpoint.getScheme().equals("https")) {
            try {
                var context = SSLContext.getInstance("TLS");
                context.init(null, trustManagers(options.caBundleFile()), null);
                builder.sslContext(context);
            } catch (GeneralSecurityException e) {
                throw new InvalidInputException("Unable to initialize TLS: " + e.getMessage());
            }
        }
        return builder;
    }

    public static ManagedChannelBuilder<?> grpcBuilder(URI endpoint, Path bundle) {
        boolean tls = endpoint.getScheme().equals("https");
        int port = endpoint.getPort() >= 0 ? endpoint.getPort() : (tls ? 443 : 50051);
        String target = endpoint.getHost() + ":" + port;
        if (!tls) {
            return ManagedChannelBuilder.forTarget(target).usePlaintext();
        }
        if (bundle == null) {
            return ManagedChannelBuilder.forTarget(target).useTransportSecurity();
        }
        var credentials = TlsChannelCredentials.newBuilder().trustManager(trustManagers(bundle)).build();
        return Grpc.newChannelBuilder(target, credentials);
    }

    private static TrustManager[] trustManagers(Path bundle) {
        try {
            var pem = Files.readString(bundle);
            var in = new ByteArrayInputStream(pem.getBytes(StandardCharsets.UTF_8));
            var added = CertificateFactory.getInstance("X.509").generateCertificates(in);
            if (added.isEmpty()
                    || pem.lines().filter("-----BEGIN CERTIFICATE-----"::equals).count() != added.size()
                    || pem.lines().filter("-----END CERTIFICATE-----"::equals).count() != added.size()) {
                throw new InvalidInputException("Incomplete or empty PEM CA bundle");
            }
            var factory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
            factory.init((KeyStore) null);
            var trust = KeyStore.getInstance(KeyStore.getDefaultType());
            trust.load(null);
            int index = 0;
            for (var manager : factory.getTrustManagers()) {
                if (manager instanceof X509TrustManager x509) {
                    for (var cert : x509.getAcceptedIssuers()) {
                        trust.setCertificateEntry("default-" + index++, cert);
                    }
                }
            }
            for (var cert : added) {
                trust.setCertificateEntry("private-" + index++, cert);
            }
            factory.init(trust);
            return factory.getTrustManagers();
        } catch (IOException | GeneralSecurityException e) {
            throw new InvalidInputException("Unable to load CA bundle: " + e.getMessage());
        }
    }
}
