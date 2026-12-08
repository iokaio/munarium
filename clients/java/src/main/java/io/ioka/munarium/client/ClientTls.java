// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client;

import io.grpc.Grpc;
import io.grpc.ManagedChannelBuilder;
import io.grpc.TlsChannelCredentials;
import io.ioka.munarium.client.errors.InvalidInputException;
import java.io.IOException;
import java.net.http.HttpClient;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.cert.CertificateFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509TrustManager;

/** TLS setup shared by the SDK-owned REST and gRPC transports. */
public final class ClientTls {
    private ClientTls() {}

    public static HttpClient.Builder restBuilder(MunariumClientOptions options) {
        var builder = HttpClient.newBuilder().connectTimeout(options.connectTimeout());
        if (options.caBundleFile() != null && options.endpoint().startsWith("https://")) {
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

    public static ManagedChannelBuilder<?> grpcBuilder(String target, boolean tls, Path bundle) {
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
        try (var in = Files.newInputStream(bundle)) {
            var added = CertificateFactory.getInstance("X.509").generateCertificates(in);
            if (added.isEmpty()) {
                throw new InvalidInputException("CA bundle contains no certificates");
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
