// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.grpc;

import static org.junit.jupiter.api.Assertions.assertEquals;
import static org.junit.jupiter.api.Assertions.assertNull;

import io.ioka.munarium.client.model.Json;
import io.ioka.munarium.client.model.SessionsApi;
import java.util.List;
import mmp.v1.Session;
import org.junit.jupiter.api.Test;

/**
 * A session turn's skipped collections (Server 1.6.0). REST returns
 * {@code skipped} as an array of {@code {collection, reason}}, or omits it for
 * a turn recorded before Server 1.6.0. The typed gRPC {@code SessionTurn}
 * carries the same array as {@code skipped_json}: {@code "[]"} = none
 * skipped, {@code ""} = not recorded.
 */
class SessionSkippedMappingTest {

    private static final String LISTED =
            "[{\"collection\":\"pending\",\"reason\":\"no_active_index\"}]";

    @Test
    void grpcSkippedJsonMapsToTheRestShape() {
        var resp = Session.GetSessionResponse.newBuilder().setSessionId("s-1");
        String[] values = {LISTED, "[]", "", "not json", "[{\"collection\":\"pending\"}]"};
        for (int i = 0; i < values.length; i++) {
            resp.addTurns(Session.SessionTurn.newBuilder()
                    .setOrdinal(i + 1).setQuery("q").setSkippedJson(values[i]));
        }
        var turns = GrpcTransport.session(resp.build()).turns();

        assertEquals(List.of(new SessionsApi.SkippedCollection("pending", "no_active_index")),
                turns.get(0).skipped());
        assertEquals(List.of(), turns.get(1).skipped());
        assertNull(turns.get(2).skipped());
        assertNull(turns.get(3).skipped());
        assertNull(turns.get(4).skipped());
    }

    @Test
    void restTurnWithAndWithoutSkippedDecodes() throws Exception {
        String base = "{\"ordinal\":1,\"query\":\"q\",\"collections_searched\":[],"
                + "\"created_at\":\"t\"";
        var current = Json.MAPPER.readValue(base + ",\"skipped\":" + LISTED + "}",
                SessionsApi.SessionTurn.class);
        assertEquals("no_active_index", current.skipped().get(0).reason());
        var legacy = Json.MAPPER.readValue(base + "}", SessionsApi.SessionTurn.class);
        assertNull(legacy.skipped());
    }
}
