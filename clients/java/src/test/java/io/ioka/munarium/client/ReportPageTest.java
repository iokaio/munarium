// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client;

import java.util.List;
import java.util.Map;
import org.junit.jupiter.api.Test;
import static java.nio.charset.StandardCharsets.UTF_8;
import static org.junit.jupiter.api.Assertions.*;

class ReportPageTest {
    @Test
    void reportPagesPreserveFiltersOnBothTransports() {
        var response = new ServerApiTransport.ApiResponse(200, "application/json",
                "{\"next_cursor\":\"a_B-2\"}".getBytes(UTF_8));
        var first = new ServerApiTransport.ApiRequest(Map.of(), List.of(Map.entry("window", "1h")),
                new byte[0], "", Map.of(), null).withReportPage(1, "old");
        var page = first.withReportPage(1000, response.nextReportCursor());
        assertEquals("/v1/reports/endpoints?window=1h&limit=1000&cursor=a_B-2",
                ServerApiTransport.uri("/v1/reports/endpoints", page));
        assertEquals(page.query(), ServerApiTransport.proto(page).getQueryParametersList().stream()
                .map(p -> Map.entry(p.getName(), p.getValue())).toList());
        assertEquals("old", first.query().get(2).getValue());
        assertEquals(2, page.withReportPage(20, null).query().size());
        assertNull(new ServerApiTransport.ApiResponse(200, "application/json", "{}".getBytes(UTF_8)).nextReportCursor());
    }
}
