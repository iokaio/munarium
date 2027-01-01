// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client;

import static java.nio.charset.StandardCharsets.UTF_8;
import static org.junit.jupiter.api.Assertions.assertEquals;

import com.sun.net.httpserver.HttpServer;
import io.grpc.netty.shaded.io.grpc.netty.NettyServerBuilder;
import io.grpc.stub.StreamObserver;
import io.ioka.munarium.client.planes.Params;
import java.net.InetSocketAddress;
import java.util.concurrent.TimeUnit;
import mmp.v1.Admin;
import mmp.v1.AdminServiceGrpc;
import org.junit.jupiter.api.Test;

/** A list of issued tokens says whether Server left some out. */
class TokenListTest {
    private static final Params.TokenListQuery ALL = Params.TokenListQuery.all();

    private static void check(MunariumClient client, boolean cut) {
        var list = client.tokens.listResult(ALL);
        assertEquals(cut, list.truncated());
        assertEquals("j", list.tokens().get(0).jti());
        assertEquals(list.tokens(), client.tokens.list(ALL));
    }

    @Test
    void rest() throws Exception {
        String token = "{\"jti\":\"j\",\"uid\":\"u\",\"access_level\":1,\"compartments\":[],"
                + "\"scopes\":[],\"issued_by\":\"m\",\"issued_at\":\"a\",\"expires_at\":\"b\"}";
        for (var field : new String[] {",\"truncated\":true", ",\"truncated\":false", ""}) {
            byte[] body = ("{\"tokens\":[" + token + "]" + field + "}").getBytes(UTF_8);
            var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
            server.createContext("/", exchange -> {
                exchange.getResponseHeaders().add("content-type", "application/json");
                exchange.sendResponseHeaders(200, body.length);
                try (var out = exchange.getResponseBody()) {
                    out.write(body);
                }
            });
            server.start();
            var options = MunariumClientOptions.of("http://127.0.0.1:" + server.getAddress().getPort());
            try (var client = MunariumClient.rest(options)) {
                check(client, field.contains("true"));
            } finally {
                server.stop(0);
            }
        }
    }

    @Test
    void grpc() throws Exception {
        var server = NettyServerBuilder.forAddress(new InetSocketAddress("127.0.0.1", 0))
                .addService(new AdminServiceGrpc.AdminServiceImplBase() {
                    @Override
                    public void listAccessTokens(Admin.ListAccessTokensRequest request,
                            StreamObserver<Admin.ListAccessTokensResponse> observer) {
                        observer.onNext(Admin.ListAccessTokensResponse.newBuilder().setTruncated(true)
                                .addTokens(Admin.AccessTokenInfo.newBuilder().setJti("j")).build());
                        observer.onCompleted();
                    }
                }).build().start();
        try (var client = MunariumClient.grpc(
                MunariumClientOptions.of("http://127.0.0.1:" + server.getPort()))) {
            check(client, true);
        } finally {
            server.shutdownNow().awaitTermination(5, TimeUnit.SECONDS);
        }
    }
}
