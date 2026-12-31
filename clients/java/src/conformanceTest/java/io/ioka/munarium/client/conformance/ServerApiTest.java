// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.conformance;

import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.ObjectMapper;
import com.fasterxml.jackson.databind.node.ObjectNode;
import io.ioka.munarium.client.AsyncMunariumClient;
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
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.Base64;
import java.util.HexFormat;
import java.util.List;
import java.util.Map;
import java.util.UUID;
import org.junit.jupiter.api.Assumptions;
import org.junit.jupiter.params.ParameterizedTest;
import org.junit.jupiter.params.provider.ValueSource;
import static org.junit.jupiter.api.Assertions.*;

class ServerApiTest {
    private static void checkEvidenceTable(MunariumClientOptions options, ServerApiClient writer,
            ServerApiClient admin, boolean grpc) throws Exception {
        var json = new ObjectMapper();
        var seed = json.readTree(Path.of("../conformance/evidence-table.json").toFile());
        var csv = new StringBuilder(seed.get("header").textValue());
        String suffix = seed.get("suffix").textValue();
        for (int i = 0; i < 1001; i++) {
            csv.append('"').append(i).append('"').append(suffix);
        }
        byte[] bytes = csv.toString().getBytes(StandardCharsets.UTF_8);
        byte[] hash = MessageDigest.getInstance("SHA-256").digest(bytes);
        assertEquals(seed.get("manifest").get("artifact_hash").textValue(),
                "sha256:" + HexFormat.of().formatHex(hash));
        var body = json.createObjectNode();
        body.set("manifest", seed.get("manifest"));
        body.put("bytes_base64", Base64.getEncoder().encodeToString(bytes));
        var seal = writer.seal(ApiRequest.json(body, Map.of())).json();
        assertEquals("committed", seal.get("state").textValue());
        String id = seal.get("evidence_id").textValue();

        for (boolean async : new boolean[] {false, true}) {
            List<JsonNode> rows;
            if (grpc) {
                // The complete API exposes gRPC pages. The typed helpers are REST-only.
                rows = new ArrayList<>();
                for (int start : new int[] {0, 1000}) {
                    var request = query(List.of(Map.entry("from", Integer.toString(start)),
                            Map.entry("limit", "1000"))).withPath("evidence_id", id);
                    var page = (async ? writer.getRowsAsync(request).get() : writer.getRows(request)).json();
                    assertEquals(id, page.get("evidence_id").textValue());
                    assertEquals(json.valueToTree(start), page.get("from"));
                    assertEquals(json.valueToTree(1001), page.get("total"));
                    assertEquals(json.valueToTree(start == 0), page.get("has_more"));
                    assertTrue(page.get("rows").isArray());
                    assertEquals(Math.min(1000, 1001 - start), page.get("rows").size());
                    page.get("rows").forEach(rows::add);
                }
            } else {
                var read = options.withUid("java-rest-" + UUID.randomUUID());
                var count = options.withUid("java-rest-" + UUID.randomUUID());
                if (async) {
                    try (var reader = AsyncMunariumClient.rest(read);
                         var counter = AsyncMunariumClient.rest(count)) {
                        rows = reader.evidence.allEvidenceRows(id).get();
                        assertEquals(1001, counter.evidence.countEvidenceRows(id).get());
                    }
                } else {
                    try (var reader = MunariumClient.rest(read); var counter = MunariumClient.rest(count)) {
                        rows = reader.evidence.allEvidenceRows(id);
                        assertEquals(1001, counter.evidence.countEvidenceRows(id));
                    }
                }
                var audit = admin.getAccesses(ApiRequest.empty().withPath("evidence_id", id)).json();
                for (var uid : List.of(read.uid(), count.uid())) {
                    var starts = new ArrayList<Integer>();
                    for (var entry : audit.get("accesses")) {
                        if (uid.equals(entry.get("uid").textValue())
                                && "rows".equals(entry.get("kind").textValue())
                                && "ok".equals(entry.get("outcome").textValue())
                                && entry.get("row_limit").intValue() == 1000) {
                            starts.add(entry.get("row_from").intValue());
                        }
                    }
                    assertEquals(List.of(0, 1000), starts.stream().sorted().toList());
                }
            }
            assertEquals(1001, rows.size());
            var expected = (ObjectNode) seed.get("expected").deepCopy();
            for (int i = 0; i < rows.size(); i++) {
                expected.put("position", Integer.toString(i));
                assertEquals(expected, rows.get(i), "row " + i);
            }
        }
    }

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
        var writerOptions = options.withToken(Env.TOKEN == null ? "devtoken" : Env.TOKEN);
        try (var admin = new ServerApiClient(options, grpc);
             var writer = new ServerApiClient(writerOptions, grpc);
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
            checkEvidenceTable(writerOptions, writer, admin, grpc);
        }
        if (bundle != null) {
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
