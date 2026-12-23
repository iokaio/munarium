// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix;

import java.io.IOException;
import java.net.Socket;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.GeneralSecurityException;
import java.security.KeyStore;
import java.security.cert.CertificateException;
import java.security.cert.CertificateFactory;
import java.security.cert.X509Certificate;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLEngine;
import javax.net.ssl.TrustManager;
import javax.net.ssl.TrustManagerFactory;
import javax.net.ssl.X509ExtendedTrustManager;

/** Adds private CA roots while preserving JSSE's endpoint identification. */
final class MatrixTrust extends X509ExtendedTrustManager {
    private final X509ExtendedTrustManager system;
    private final X509ExtendedTrustManager additional;

    private MatrixTrust(X509ExtendedTrustManager system, X509ExtendedTrustManager additional) {
        this.system = system;
        this.additional = additional;
    }

    static SSLContext withCaBundle(Path path) {
        try (var pem = Files.newInputStream(path)) {
            var certificates = CertificateFactory.getInstance("X.509").generateCertificates(pem);
            if (certificates.isEmpty()) {
                throw new CertificateException("CA bundle contains no certificates");
            }
            var roots = KeyStore.getInstance(KeyStore.getDefaultType());
            roots.load(null, null);
            int index = 0;
            for (var certificate : certificates) {
                roots.setCertificateEntry("matrix-ca-" + index++, certificate);
            }
            var context = SSLContext.getInstance("TLS");
            context.init(null, new TrustManager[] {new MatrixTrust(manager(null), manager(roots))}, null);
            return context;
        } catch (GeneralSecurityException | IOException error) {
            throw new IllegalArgumentException("Cannot load Matrix CA bundle", error);
        }
    }

    private static X509ExtendedTrustManager manager(KeyStore roots) throws GeneralSecurityException {
        var factory = TrustManagerFactory.getInstance(TrustManagerFactory.getDefaultAlgorithm());
        factory.init(roots);
        for (var manager : factory.getTrustManagers()) {
            if (manager instanceof X509ExtendedTrustManager x509) return x509;
        }
        throw new GeneralSecurityException("JSSE did not provide an extended X.509 trust manager");
    }

    // Pass the socket or engine to both delegates so the custom trust path
    // checks the peer name and negotiated algorithm constraints as well.
    @FunctionalInterface
    private interface ServerCheck {
        void verify(X509ExtendedTrustManager manager) throws CertificateException;
    }

    private void checkServer(ServerCheck check) throws CertificateException {
        try {
            check.verify(system);
        } catch (CertificateException error) {
            try {
                check.verify(additional);
            } catch (CertificateException additionalError) {
                additionalError.addSuppressed(error);
                throw additionalError;
            }
        }
    }

    @Override
    public void checkServerTrusted(X509Certificate[] chain, String authType, SSLEngine engine)
            throws CertificateException {
        checkServer(manager -> manager.checkServerTrusted(chain, authType, engine));
    }

    @Override
    public void checkServerTrusted(X509Certificate[] chain, String authType, Socket socket)
            throws CertificateException {
        checkServer(manager -> manager.checkServerTrusted(chain, authType, socket));
    }

    @Override
    public void checkServerTrusted(X509Certificate[] chain, String authType)
            throws CertificateException {
        checkServer(manager -> manager.checkServerTrusted(chain, authType));
    }

    @Override
    public void checkClientTrusted(X509Certificate[] chain, String authType, SSLEngine engine)
            throws CertificateException {
        system.checkClientTrusted(chain, authType, engine);
    }

    @Override
    public void checkClientTrusted(X509Certificate[] chain, String authType, Socket socket)
            throws CertificateException {
        system.checkClientTrusted(chain, authType, socket);
    }

    @Override
    public void checkClientTrusted(X509Certificate[] chain, String authType)
            throws CertificateException {
        system.checkClientTrusted(chain, authType);
    }

    @Override
    public X509Certificate[] getAcceptedIssuers() {
        return system.getAcceptedIssuers();
    }
}
