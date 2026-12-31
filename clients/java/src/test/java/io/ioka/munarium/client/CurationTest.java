// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client;

import com.sun.net.httpserver.HttpServer;
import io.ioka.munarium.client.errors.UnexpectedServerException;
import java.net.InetSocketAddress;
import org.junit.jupiter.api.Test;
import static org.junit.jupiter.api.Assertions.*;

class CurationTest {
    @Test
    void olderServerHasNoProposalRoute() throws Exception {
        var listener = HttpServer.create(new InetSocketAddress("127.0.0.1", 0), 0);
        listener.createContext("/v1/vocabulary-proposals", exchange -> {
            exchange.sendResponseHeaders(404, -1);
            exchange.close();
        });
        listener.createContext("/v1/reviews/flag-1", exchange -> {
            exchange.sendResponseHeaders(404, -1);
            exchange.close();
        });
        listener.start();
        var options = MunariumClientOptions.of("http://127.0.0.1:" + listener.getAddress().getPort());
        try (var client = new ServerApiClient(options, false)) {
            var error = assertThrows(UnexpectedServerException.class,
                () -> client.listVocabularyProposals(ServerApiTransport.ApiRequest.empty()));
            assertTrue(error.getMessage().contains("Server does not provide this route"));
            var queueError = assertThrows(UnexpectedServerException.class,
                () -> client.getReview(ServerApiTransport.ApiRequest.empty().withPath("id", "flag-1")));
            assertTrue(queueError.getMessage().contains("Server does not provide this route"));
        } finally {
            listener.stop(0);
        }
    }
}
