// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client;

import com.fasterxml.jackson.core.JsonProcessingException;
import io.ioka.munarium.client.model.Json;
import io.ioka.munarium.client.model.Ledger;
import io.ioka.munarium.client.model.OpenApiModels;
import java.math.BigInteger;
import java.util.List;
import org.junit.jupiter.api.Test;

import static org.junit.jupiter.api.Assertions.*;

class GeneratedModelsTest {
    @Test
    void labelsAreOpenAndUnsignedPinsKeepAllBits() throws Exception {
        String body = """
                {"id":"c","version_id":"v","seq":18446744073709551615,"claim_type":"future",
                 "subject":"s","key":"k","value":"v","normalized_text":"s.k=v",
                 "status":"future","provenance":"future","future_field":true}
                """;
        var claim = Json.MAPPER.readValue(body, OpenApiModels.ClaimDto.class);
        assertEquals(new BigInteger("18446744073709551615"), claim.seq());
        assertEquals("future", claim.claimType());
        assertEquals("future", claim.status());
        assertEquals("future", claim.provenance());
        assertEquals(claim, Json.MAPPER.readValue(
                Json.MAPPER.writeValueAsBytes(claim), OpenApiModels.ClaimDto.class));

        var released = Json.MAPPER.readValue(
                body.replace("18446744073709551615", "7"), Ledger.Claim.class);
        assertEquals("future", released.status());
        assertTrue(released.isDisputed());
        var finding = Json.MAPPER.readValue("""
                {"rule_id":"r","message":"m","severity":"future","extra":true}
                """, OpenApiModels.GateFindingDto.class);
        assertEquals("future", finding.severity());
        var written = Json.MAPPER.valueToTree(claim);
        assertFalse(written.has("future_field"));
        assertEquals("future", written.get("claim_type").asText());
        assertEquals("future", Json.MAPPER.valueToTree(finding).get("severity").asText());
        assertEquals("fact", Ledger.ClaimInput.fact("s", "k", "v").claimType());
        var request = Json.MAPPER.readValue("""
                {"subject":"s","key":"k","value":"v","claim_type":"future","extra":true}
                """, Ledger.ClaimInput.class);
        assertEquals("future", request.claimType());
        assertFalse(Json.MAPPER.valueToTree(request).has("extra"));
    }

    @Test
    void aReferenceNamesTheLinesOfItsPassage() throws Exception {
        var type = OpenApiModels.SourceReference.class;
        var reference = Json.MAPPER.readValue("""
                {"id":"s1","collection_id":"c","collection_name":"harbor","index_version":"i",
                 "source_id":"src","source_path":"a.pdf","source_content_hash":"00","chunk_id":"k",
                 "page":2,"page_basis":"document","region":null,"region_missing":"other_text_inside",
                 "regions":[{"x":72.0,"y":90.5,"width":400.0,"height":12.0}]}
                """, type);
        assertEquals(BigInteger.TWO, reference.page());
        assertEquals("document", reference.pageBasis());
        assertEquals(1, reference.regions().size());
        assertEquals(90.5, reference.regions().get(0).y());
        assertNull(reference.region());
        assertEquals("other_text_inside", reference.regionMissing());

        // A server from before these fields sends none of them.
        var older = Json.MAPPER.readValue("""
                {"id":"s1","collection_id":"c","collection_name":"harbor","index_version":"i",
                 "source_id":"src","source_path":"a.pdf","source_content_hash":"00","chunk_id":"k"}
                """, type);
        assertNull(older.regions());
        assertNull(older.regionMissing());
    }

    @Test
    void exactUnsignedBoundaries() throws Exception {
        var head = Json.MAPPER.readValue("""
                {"head_seq":9007199254740993}
                """, OpenApiModels.HeadResponse.class);
        assertEquals(new BigInteger("9007199254740993"), head.headSeq());
        String body = """
                {"start":0,"end":4294967295,"citations":[],"uncited":true}
                """;
        var type = OpenApiModels.AttributedStatementDto.class;
        var statement = Json.MAPPER.readValue(body, type);
        assertEquals(0L, statement.start());
        assertEquals(4294967295L, statement.end());
        for (String invalid : List.of("-1", "4294967296", "1.0", "true")) {
            assertThrows(JsonProcessingException.class, () ->
                    Json.MAPPER.readValue(body.replace("4294967295", invalid), type));
        }
    }

    @Test
    void unsignedPinsRejectNonIntegersAndOverflow() {
        for (String invalid : List.of("-1", "1.0", "true", "18446744073709551616")) {
            assertThrows(JsonProcessingException.class, () -> Json.MAPPER.readValue(
                    "{\"head_seq\":" + invalid + "}", OpenApiModels.HeadResponse.class));
        }
    }
}
