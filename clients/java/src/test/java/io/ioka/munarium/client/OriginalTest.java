// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client;

import com.sun.net.httpserver.HttpServer;
import io.ioka.munarium.client.errors.MunariumTransportException;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.net.InetSocketAddress;
import java.nio.charset.StandardCharsets;
import java.util.List;
import java.util.Map;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.CsvSource;
import static org.junit.jupiter.api.Assertions.*;

class OriginalTest {
    @ParameterizedTest
    @CsvSource({"abc,200,true", "ab,200,false", "abd,200,false", "ab,206,true", "ac,206,false", "'',404,false"})
    void originalRequiresThePinnedDigestAtEnd(String text, int status, boolean valid) throws IOException {
        var rangeHash = "fb8e20fc2e4c3f248c60c39bd652f3c1347298bb977b8b4d5903b85055620603";
        var sha = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        var server = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        server.createContext("/", x -> {
            try (x) {
                x.getResponseHeaders().add("X-Content-Sha256", status == 206 ? rangeHash : sha);
                x.sendResponseHeaders(status, text.length());
                x.getResponseBody().write(text.getBytes(StandardCharsets.UTF_8));
            }
        });
        server.start();
        var endpoint = "http://127.0.0.1:" + server.getAddress().getPort();
        try (var api = new ServerApiClient(MunariumClientOptions.of(endpoint), false)) {
            var index = Map.entry("index_version", "iv-1");
            var query = status == 206 ? List.of(index, Map.entry("range", "bytes=0-1")) : List.of(index);
            var request = new ServerApiTransport.ApiRequest(
                    Map.of("id", "manual", "source_id", "src-1", "sha256", sha),
                    query, new byte[0], "", Map.of(), null);
            var output = new ByteArrayOutputStream();
            Runnable read = () -> api.downloadOriginal(request, part -> output.writeBytes(part.body()));
            if (valid) {
                read.run();
                assertEquals(text, output.toString(StandardCharsets.UTF_8));
            } else {
                var error = assertThrows(MunariumTransportException.class, read::run);
                if (status == 404) assertTrue(error.getMessage().contains("older Server"));
            }
        } finally { server.stop(0); }
    }
}
