// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.conformance;

import com.fasterxml.jackson.databind.ObjectMapper;
import io.ioka.munarium.client.Munarium;
import io.ioka.munarium.client.MunariumClient;
import io.ioka.munarium.client.MunariumClientOptions;
import io.ioka.munarium.client.ServerApiClient;
import io.ioka.munarium.client.ServerApiTransport.ApiRequest;
import io.ioka.munarium.client.errors.ForbiddenException;
import io.ioka.munarium.client.errors.InvalidInputException;
import io.ioka.munarium.client.errors.MunariumTransportException;
import io.ioka.munarium.client.errors.NotFoundException;
import java.net.URI;
import java.nio.charset.StandardCharsets;
import java.nio.file.Path;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import static org.junit.jupiter.api.Assertions.*;

class ServerApiTest {
    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void operatorConformance(boolean grpc) throws Exception {
        String endpoint = grpc ? Env.GRPC_URL : Env.REST_URL;
        String other = System.getenv("MUNARIUM_OTHER_MGMT_TOKEN");
        String provider = System.getenv("MUNARIUM_OPERATOR_PROVIDER");
        Assumptions.assumeTrue(endpoint != null && Env.MGMT_TOKEN != null && other != null && provider != null,
                "requires the operator conformance fixture and both management tokens");
        String bundle = System.getenv("MUNARIUM_TEST_CA_BUNDLE_FILE");
        var options = MunariumClientOptions.of(endpoint).withToken(Env.MGMT_TOKEN).withUid("c01-java")
                .withCaBundleFile(bundle == null ? null : Path.of(bundle));
        var statusRequest = ApiRequest.empty().withPath("name", provider);
        var auditRequest = query(List.of(Map.entry("operator", "c01-operator"), Map.entry("limit", "1")));
        var window = query(List.of(Map.entry("from", "2000-01-01T00:00:00Z"), Map.entry("to", "2000-01-02T00:00:00Z")));
        try (var admin = new ServerApiClient(options, grpc);
             var writer = new ServerApiClient(options.withToken(Env.TOKEN == null ? "devtoken" : Env.TOKEN), grpc);
             var foreign = new ServerApiClient(options.withToken(other), grpc)) {
            assertEquals(Munarium.TARGET_SERVER_VERSION, admin.versionInfo(null).json().get("version").asText());
            var status = admin.inferenceStatusAsync(statusRequest).get().json();
            assertEquals(provider, status.get("provider_config").asText());
            assertEquals("https", status.get("scheme").asText());
            assertEquals("127.0.0.1", status.get("host").asText());
            assertEquals("unreachable", status.get("readiness").get("state").asText());
            var audit = admin.consoleActionsReport(auditRequest).json();
            assertEquals(1, audit.get("rows").size());
            assertEquals("token.revoke", audit.get("rows").get(0).get("action").asText());
            String cursor = audit.get("next_cursor").asText();
            assertFalse(cursor.isEmpty());
            var secondPage = admin.consoleActionsReport(query(List.of(
                    Map.entry("operator", "c01-operator"), Map.entry("limit", "1"),
                    Map.entry("cursor", cursor)))).json();
            assertEquals(1, secondPage.get("rows").size());
            assertEquals("token.issue", secondPage.get("rows").get(0).get("action").asText());
            assertTrue(secondPage.get("next_cursor").isNull());
            var report = admin.inferenceReport(window).json();
            assertEquals(window.query().get(0).getValue(), report.get("from").asText());
            assertEquals(window.query().get(1).getValue(), report.get("to").asText());
            assertEquals(1, report.get("endpoints").size());
            var row = report.get("endpoints").get(0);
            assertEquals(provider, row.get("provider_config").asText());
            assertEquals(1, row.get("attempts").asInt());
            assertEquals(1, row.get("latency_samples").asInt());
            assertEquals(17.0, row.get("p50_latency_ms").asDouble());
            assertEquals(17.0, row.get("p95_latency_ms").asDouble());
            assertThrows(InvalidInputException.class, () -> admin.consoleActionsReport(query(List.of(Map.entry("limit", "0")))));
            assertThrows(NotFoundException.class, () -> foreign.inferenceStatus(statusRequest));
            assertThrows(ForbiddenException.class, () -> writer.inferenceStatus(statusRequest));
            assertThrows(ForbiddenException.class, () -> writer.consoleActionsReport(auditRequest));
            assertThrows(ForbiddenException.class, () -> writer.inferenceReport(window));
        }
        if (bundle != null) {
            var writerOptions = options.withToken(Env.TOKEN == null ? "devtoken" : Env.TOKEN);
            String versionId;
            try (var typed = grpc ? MunariumClient.grpc(writerOptions) : MunariumClient.rest(writerOptions)) {
                versionId = typed.commands.createVersion();
                assertEquals(0L, typed.query.head(versionId));
            }

            var url = URI.create(endpoint);
            for (String variant : List.of("HTTPS://" + url.getAuthority(), url.getAuthority())) {
                var settings = MunariumClientOptions.of(variant).withToken(writerOptions.token())
                        .withUid(writerOptions.uid()).withCaBundleFile(Path.of(bundle));
                try (var typed = grpc ? MunariumClient.grpc(settings) : MunariumClient.rest(settings);
                     var api = new ServerApiClient(settings, grpc)) {
                    assertEquals(0L, typed.query.head(versionId));
                    assertEquals(Munarium.TARGET_SERVER_VERSION, api.versionInfo(null).json().get("version").asText());
                }
            }

            var wrong = new URI(url.getScheme(), null, System.getenv("MUNARIUM_TEST_WRONG_TLS_HOST"),
                    url.getPort(), null, null, null);
            var wrongOptions = MunariumClientOptions.of(wrong.toString()).withToken(writerOptions.token())
                    .withUid(writerOptions.uid()).withCaBundleFile(Path.of(bundle)).withReadRetries(0);
            for (var bad : List.of(writerOptions.withCaBundleFile(null).withReadRetries(0), wrongOptions)) {
                try (var api = new ServerApiClient(bad, grpc);
                     var typed = grpc ? MunariumClient.grpc(bad) : MunariumClient.rest(bad)) {
                    assertThrows(MunariumTransportException.class, () -> api.versionInfo(null));
                    assertThrows(MunariumTransportException.class, () -> typed.query.head(versionId));
                }
            }
        }
    }

    private static ApiRequest query(List<Map.Entry<String, String>> parameters) {
        return new ApiRequest(Map.of(), parameters, new byte[0], "", Map.of(), null);
    }

    @ParameterizedTest
    @ValueSource(booleans = {false, true})
    void vocabularyAcrossTransports(boolean grpc) throws Exception {
        var endpoint = grpc ? Env.GRPC_URL : Env.REST_URL;
        Assumptions.assumeTrue(endpoint != null, "live Server endpoint unset");
        var options = MunariumClientOptions.of(endpoint).withToken(Env.TOKEN == null ? "devtoken" : Env.TOKEN).withUid("api-java-conformance");
        var json = new ObjectMapper();
        try (var api = new ServerApiClient(options, grpc)) {
            assertEquals(Munarium.TARGET_SERVER_VERSION, api.versionInfoAsync(null).get().json().get("version").asText());
            var shape = "apiVersion: munarium.ioka.io/v1\nkind: Shape\nmetadata: {name: api-java-docs, version: 1}\nspec:\n  fact:\n    schema: {type: object}\n";
            api.applyShape(new ApiRequest(Map.of(), List.of(), shape.getBytes(StandardCharsets.UTF_8), "text/yaml", Map.of(), null));
            var name = "api-java-" + UUID.randomUUID().toString();
            var collection = api.createCollection(ApiRequest.json(json.valueToTree(Map.of("name", name, "shape_ref", "api-java-docs@1", "access_level", 0, "compartments", List.of())), Map.of())).json();
            var path = Map.of("id", collection.get("id").asText());
            var first = api.getCollectionVocabulary(ApiRequest.empty().withPath("id", path.get("id"))).json();
            var body = json.createObjectNode().put("revision", first.get("revision").asLong()).put("enabled", true).put("auto_generate", false).putNull("sampling");
            body.putArray("groups").addArray().add("purchase order").add("procurement request");
            var input = ApiRequest.json(body, path);
            var saved = api.replaceCollectionVocabulary(input).json();
            assertTrue(saved.get("sampling").isNull());
            assertThrows(InvalidInputException.class, () -> api.replaceCollectionVocabulary(input));
            var patch = json.createObjectNode().put("revision", saved.get("revision").asLong()).put("enabled", false);
            assertFalse(api.updateCollectionVocabularyAsync(ApiRequest.json(patch, path)).get().json().get("enabled").asBoolean());
            assertThrows(NotFoundException.class, () -> api.getSource(ApiRequest.empty().withPath("source_id", "src-absent")));
        }
    }
}
