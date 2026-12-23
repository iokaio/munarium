// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix;

import static org.junit.jupiter.api.Assertions.*;

import java.util.List;
import org.junit.jupiter.api.Test;

class FolderSourceTest {
    @Test
    void buildsAnAssetUsingTheServiceScope() throws Exception {
        assertEquals("folder:5a2ec5ed1bffc0b3297c0966c7583a85c403ea14472797273f176e044014ded5",
                FolderSource.scopeId("docs", "files", "readers"));
        var target = new FolderSource.FolderTarget("fictional", "uploads/readers", "loader", "env:INGEST");
        var source = new FolderSource("docs", 2, "files", "readers", target, 4096,
                List.of("**/*.txt"), List.of("private/**"), List.of("text/plain"));
        var spec = MatrixJson.MAPPER.readTree(source.toJson()).path("spec");
        assertEquals("folder", spec.path("connector").asText());
        assertEquals("files", spec.path("connection").path("settings").path("path").asText());
        assertEquals(4096, spec.path("maxBytes").asInt());
        assertEquals("**/*.txt", spec.path("scope").path("include").get(0).asText());
        assertThrows(IllegalArgumentException.class, () -> FolderSource.scopeId("docs", "../outside", "readers"));
    }

    @Test
    void callsDocumentRoutes() throws Exception {
        try (var stub = new StubMatrix(request -> request.path().endsWith("/sync")
                ? StubMatrix.Reply.json(202, "{\"accepted\":1,\"jobs\":[\"job\"],\"detail\":\"queued\"}")
                : StubMatrix.Reply.json(200, "{\"items\":[],\"events\":[],\"ok\":true}"));
             var client = stub.client()) {
            assertEquals(1, client.syncDocuments("docs").accepted());
            client.documentStatus("docs", "folder/a & b.txt");
            client.documentSkips("docs", "a&b", 7);
            client.documentDenials("a&b", 7);
            client.acknowledgeDocumentDenial("denial");
            client.resetDocumentPass("docs");
            assertEquals(List.of("/v1/document-sources/docs/sync", "/v1/document-sources/docs/status",
                    "/v1/document-sources/docs/skips", "/v1/document-denials",
                    "/v1/document-denials/denial/acknowledge", "/v1/document-sources/docs/reset-pass"), stub.paths());
            assertEquals("itemId=folder/a+&+b.txt", stub.seen().get(1).query());
        }
    }
}
