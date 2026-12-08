// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client;

import io.ioka.munarium.client.errors.InvalidInputException;
import io.ioka.munarium.client.internal.ClientTls;
import java.nio.file.Files;
import java.nio.file.Path;
import org.junit.jupiter.api.Test;
import org.junit.jupiter.api.io.TempDir;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import static org.junit.jupiter.api.Assertions.*;

class ClientTlsTest {
    @TempDir Path temp;

    @ParameterizedTest
    @ValueSource(strings = {"HTTPS://fixture.test:50051", "fixture.test:50051"})
    void tlsEndPointsUseAndValidateTheBundle(String endpoint) throws Exception {
        assertEquals("https", ClientTls.endpoint(endpoint).getScheme());
        var path = temp.resolve("bundle.pem");
        var options = MunariumClientOptions.of(endpoint).withCaBundleFile(path);
        assertInvalidBundle(options);
        for (String malformed : new String[] {"", "invalid PEM",
                "-----BEGIN CERTIFICATE-----\nYWJj\n-----END CERTIFICATE-----"}) {
            Files.writeString(path, malformed);
            assertInvalidBundle(options);
        }
    }

    @ParameterizedTest
    @ValueSource(strings = {"http://fixture.test:50051", "HTTP://fixture.test:50051"})
    void explicitHttpDoesNotLoadTheBundle(String endpoint) {
        assertEquals("http", ClientTls.endpoint(endpoint).getScheme());
        var options = MunariumClientOptions.of(endpoint).withCaBundleFile(temp.resolve("missing.pem"));
        assertDoesNotThrow(() -> MunariumClient.rest(options).close());
        assertDoesNotThrow(() -> MunariumClient.grpc(options).close());
        assertDoesNotThrow(() -> new ServerApiClient(options, false).close());
        assertDoesNotThrow(() -> new ServerApiClient(options, true).close());
    }

    @Test
    void schemeRelativeEndpointIsInvalidInput() {
        var options = MunariumClientOptions.of("//127.0.0.1:50051");
        assertThrows(InvalidInputException.class, () -> new ServerApiClient(options, true));
    }

    private static void assertInvalidBundle(MunariumClientOptions options) {
        assertThrows(InvalidInputException.class, () -> MunariumClient.rest(options));
        assertThrows(InvalidInputException.class, () -> MunariumClient.grpc(options));
        assertThrows(InvalidInputException.class, () -> new ServerApiClient(options, false));
        assertThrows(InvalidInputException.class, () -> new ServerApiClient(options, true));
    }
}
