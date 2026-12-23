// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertInstanceOf;
import static org.junit.jupiter.api.Assertions.assertThrows;

import com.sun.net.httpserver.HttpsConfigurator;
import com.sun.net.httpserver.HttpsServer;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.CompletionException;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import javax.net.ssl.SSLHandshakeException;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;

class MatrixTlsTest {
    // Password for the disposable test keystores.
    private static final String PASSWORD = "changeit";

    @Test
    void privateCaRequiresBundleAndMatchingHost(@TempDir Path directory) throws Exception {
        keytool(directory, "-genkeypair", "-keystore", "root.p12", "-alias", "root",
                "-keyalg", "EC", "-dname", "CN=Matrix test root", "-ext", "bc:c=ca:true",
                "-ext", "ku:c=keyCertSign", "-validity", "1");
        keytool(directory, "-exportcert", "-keystore", "root.p12", "-alias", "root",
                "-rfc", "-file", "ca.pem");
        keytool(directory, "-genkeypair", "-keystore", "server.p12", "-alias", "server",
                "-keyalg", "EC", "-dname", "CN=localhost", "-validity", "1");
        keytool(directory, "-certreq", "-keystore", "server.p12", "-alias", "server",
                "-file", "server.csr");
        keytool(directory, "-gencert", "-keystore", "root.p12", "-alias", "root",
                "-infile", "server.csr", "-outfile", "server.pem", "-rfc",
                "-ext", "san=dns:localhost", "-ext", "eku=serverAuth", "-validity", "1");
        keytool(directory, "-importcert", "-keystore", "server.p12", "-alias", "root",
                "-file", "ca.pem", "-noprompt");
        keytool(directory, "-importcert", "-keystore", "server.p12", "-alias", "server",
                "-file", "server.pem", "-noprompt");

        var keys = KeyStore.getInstance(directory.resolve("server.p12").toFile(), PASSWORD.toCharArray());
        var manager = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        manager.init(keys, PASSWORD.toCharArray());
        var tls = SSLContext.getInstance("TLS");
        tls.init(manager.getKeyManagers(), null, null);
        var server = HttpsServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.setHttpsConfigurator(new HttpsConfigurator(tls));
        server.createContext("/version", exchange -> {
            try (exchange) {
                var body = """
                        {"version":"1.6.0","contract_version":"0.1.0","role":"all","lockstep_ok":true}
                        """.getBytes(StandardCharsets.UTF_8);
                exchange.getResponseHeaders().set("Content-Type", "application/json");
                exchange.sendResponseHeaders(200, body.length);
                exchange.getResponseBody().write(body);
            }
        });
        server.start();
        try {
            int port = server.getAddress().getPort();
            var untrusted = MatrixClientOptions.of("https://localhost:" + port);
            var bundle = directory.resolve("ca.pem");
            var trusted = untrusted.withCaBundleFile(bundle);
            var wrongHost = MatrixClientOptions.of("https://127.0.0.1:" + port).withCaBundleFile(bundle);
            try (var client = new MatrixClient(untrusted)) {
                assertInstanceOf(SSLHandshakeException.class,
                        assertThrows(MatrixException.class, client::version).getCause());
            }
            try (var client = new MatrixClient(trusted)) {
                assertEquals("1.6.0", client.version().version());
            }
            try (var client = new MatrixClient(wrongHost)) {
                assertInstanceOf(SSLHandshakeException.class,
                        assertThrows(MatrixException.class, client::version).getCause());
            }
            try (var client = new AsyncMatrixClient(untrusted)) {
                var failure = assertThrows(CompletionException.class, () -> client.version().join());
                assertInstanceOf(SSLHandshakeException.class, failure.getCause().getCause());
            }
            try (var client = new AsyncMatrixClient(trusted)) {
                assertEquals("1.6.0", client.version().join().version());
            }
            try (var client = new AsyncMatrixClient(wrongHost)) {
                var failure = assertThrows(CompletionException.class, () -> client.version().join());
                assertInstanceOf(SSLHandshakeException.class, failure.getCause().getCause());
            }
        } finally {
            server.stop(0);
        }
    }

    private static void keytool(Path directory, String... args) throws Exception {
        var executable = Path.of(System.getProperty("java.home"), "bin", "keytool");
        if (!Files.exists(executable)) executable = executable.resolveSibling("keytool.exe");
        var command = new ArrayList<>(List.of(executable.toString(), "-storepass", PASSWORD));
        command.addAll(List.of(args));
        var process = new ProcessBuilder(command).directory(directory.toFile())
                .redirectErrorStream(true).start();
        var output = new String(process.getInputStream().readAllBytes(), StandardCharsets.UTF_8);
        assertEquals(0, process.waitFor(), output);
    }
}
