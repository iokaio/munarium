// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client;

import static org.junit.jupiter.api.Assertions.*;

import com.sun.net.httpserver.HttpsConfigurator;
import com.sun.net.httpserver.HttpsServer;
import io.grpc.netty.shaded.io.grpc.netty.GrpcSslContexts;
import io.grpc.netty.shaded.io.grpc.netty.NettyServerBuilder;
import io.grpc.netty.shaded.io.netty.handler.ssl.SslContextBuilder;
import io.grpc.netty.shaded.io.netty.handler.ssl.SslProvider;
import io.grpc.stub.StreamObserver;
import io.ioka.munarium.client.errors.MunariumTransportException;
import java.net.InetSocketAddress;
import java.nio.file.Files;
import java.nio.file.Path;
import java.security.KeyStore;
import java.time.Duration;
import java.util.Base64;
import java.util.UUID;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;
import javax.net.ssl.KeyManagerFactory;
import javax.net.ssl.SSLContext;
import mmp.v1.Query;
import mmp.v1.QueryServiceGrpc;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;

class CertificateMessagesTest {
    private static final String FAILED = "server certificate verification failed";
    private static final String HOST = FAILED + ": the host name does not match";
    private static final String AUTHORITY = FAILED + ": the authority is untrusted";

    @TempDir Path temp;
    private final AtomicInteger calls = new AtomicInteger();

    private KeyManagerFactory identity(String address, Path bundle) throws Exception {
        var file = temp.resolve("listener.p12");
        var password = UUID.randomUUID().toString();
        var keytool = Path.of(System.getProperty("java.home"), "bin",
                java.io.File.separatorChar == '\\' ? "keytool.exe" : "keytool");
        var generate = new ProcessBuilder(keytool.toString(), "-genkeypair", "-alias", "loopback",
                "-keyalg", "RSA", "-keysize", "2048", "-validity", "1", "-dname", "CN=fixture.invalid",
                "-ext", "SAN=ip:" + address, "-storetype", "PKCS12", "-keystore", file.toString(),
                "-storepass:env", "TEST_STORE_PASSWORD", "-noprompt");
        generate.environment().put("TEST_STORE_PASSWORD", password);
        assertEquals(0, generate.inheritIO().start().waitFor());
        var store = KeyStore.getInstance(file.toFile(), password.toCharArray());
        byte[] der = store.getCertificate("loopback").getEncoded();
        Files.writeString(bundle, "-----BEGIN CERTIFICATE-----\n"
                + Base64.getMimeEncoder().encodeToString(der) + "\n-----END CERTIFICATE-----\n");
        var kmf = KeyManagerFactory.getInstance(KeyManagerFactory.getDefaultAlgorithm());
        kmf.init(store, password.toCharArray());
        return kmf;
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void rest(boolean wrongHost) throws Exception {
        var bundle = temp.resolve("cert.pem");
        var kmf = identity(wrongHost ? "127.0.0.2" : "127.0.0.1", bundle);
        var context = SSLContext.getInstance("TLS");
        context.init(kmf.getKeyManagers(), null, null);
        var server = HttpsServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.setHttpsConfigurator(new HttpsConfigurator(context));
        server.createContext("/", exchange -> {
            try (exchange) {
                calls.incrementAndGet();
                byte[] body = "{\"head_seq\":7}".getBytes(java.nio.charset.StandardCharsets.UTF_8);
                exchange.sendResponseHeaders(200, body.length);
                exchange.getResponseBody().write(body);
            }
        });
        server.start();
        try {
            check(server.getAddress().getPort(), false, wrongHost, bundle);
        } finally {
            server.stop(0);
        }
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void grpc(boolean wrongHost) throws Exception {
        var bundle = temp.resolve("cert.pem");
        var kmf = identity(wrongHost ? "127.0.0.2" : "127.0.0.1", bundle);
        var tls = GrpcSslContexts.configure(SslContextBuilder.forServer(kmf), SslProvider.JDK).build();
        var server = NettyServerBuilder.forAddress(new InetSocketAddress("127.0.0.1", 0))
                .sslContext(tls).addService(new QueryServiceGrpc.QueryServiceImplBase() {
                    @Override public void getHead(Query.GetHeadRequest request,
                            StreamObserver<Query.GetHeadResponse> observer) {
                        calls.incrementAndGet();
                        observer.onNext(Query.GetHeadResponse.newBuilder().setHeadSeq(7).build());
                        observer.onCompleted();
                    }
                }).build().start();
        try {
            check(server.getPort(), true, wrongHost, bundle);
        } finally {
            server.shutdownNow().awaitTermination(5, TimeUnit.SECONDS);
        }
    }

    private void check(int port, boolean rpc, boolean wrongHost, Path bundle) {
        var options = MunariumClientOptions.of("https://127.0.0.1:" + port)
                .withReadRetries(0).withRequestTimeout(Duration.ofSeconds(5));
        var trusted = options.withCaBundleFile(bundle);
        if (!wrongHost) {
            try (var good = rpc ? MunariumClient.grpc(trusted) : MunariumClient.rest(trusted)) {
                assertEquals(7, good.query.head("v"));
                assertEquals(1, calls.getAndSet(0));
            }
        }
        var refused = wrongHost ? trusted : options;
        try (var client = rpc ? MunariumClient.grpc(refused) : MunariumClient.rest(refused);
                var api = new ServerApiClient(refused, rpc)) {
            var error = assertThrows(MunariumTransportException.class, () -> client.query.head("v"));
            assertEquals(rpc, error.mayHaveReachedServer());
            assertEquals(wrongHost ? HOST : AUTHORITY, error.getMessage());
            var bridge = assertThrows(MunariumTransportException.class, () -> api.versionInfo(null));
            assertTrue(bridge.mayHaveReachedServer());
            assertEquals(error.getMessage(), bridge.getMessage());
            assertEquals(0, calls.get());
        }
    }
}
