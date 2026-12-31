// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.model;

import com.fasterxml.jackson.annotation.JsonProperty;
import com.fasterxml.jackson.core.JsonParser;
import com.fasterxml.jackson.databind.DeserializationContext;
import com.fasterxml.jackson.databind.JsonDeserializer;
import com.fasterxml.jackson.databind.JsonNode;
import com.fasterxml.jackson.databind.annotation.JsonDeserialize;
import com.fasterxml.jackson.databind.exc.MismatchedInputException;
import java.io.IOException;
import java.util.ArrayList;
import java.util.List;

/**
 * The sealed evidence plane's read models.
 *
 * <p>The MANIFEST is deliberately not mirrored as a Java record. It is defined
 * by the cross-tree contract ({@code contract/matrix/evidence-manifest.schema.json})
 * and returned verbatim, so a hand-written mirror here would be a second
 * definition of a schema this client does not own — and the first thing to
 * drift when the contract adds an optional field. It is a {@link JsonNode}.
 *
 * <p>Rows are different: their envelope is this server's, not the contract's,
 * so it is typed.
 */
public final class Evidence {
    private Evidence() {}

    /**
     * A bounded window over a sealed artifact's rows.
     *
     * <p>Served for canonical-CSV artifacts only. A Parquet artifact is sealed
     * and replayable byte-for-byte, but the server does not decode it and says
     * so rather than pretending the rows are unavailable.
     *
     * @param evidenceId the artifact
     * @param from zero-based index of the first row returned
     * @param rows the page; each row is an object keyed by the manifest's
     *     column NAMES, not by the artifact's own header
     * @param total total rows reported by the Server, required on every page
     * @param hasMore whether more rows follow this page
     */
    @JsonDeserialize(using = EvidenceRowsDeserializer.class)
    public record EvidenceRows(
            @JsonProperty("evidence_id") String evidenceId,
            @JsonProperty("from") int from,
            List<JsonNode> rows,
            Integer total,
            @JsonProperty("has_more") boolean hasMore) {}

    static final class EvidenceRowsDeserializer extends JsonDeserializer<EvidenceRows> {
        @Override
        public EvidenceRows deserialize(JsonParser parser, DeserializationContext ctx)
                throws IOException {
            JsonNode node = parser.getCodec().readTree(parser);
            if (node == null || !node.isObject()) {
                throw MismatchedInputException.from(
                        parser, EvidenceRows.class, "evidence rows page must be a JSON object");
            }
            JsonNode idNode = node.get("evidence_id");
            if (idNode == null || !idNode.isTextual()) {
                throw MismatchedInputException.from(
                        parser, EvidenceRows.class, "evidence_id must be a string");
            }
            int from = requireNonNegativeInt(parser, node, "from");
            JsonNode rowsNode = node.get("rows");
            if (rowsNode == null || !rowsNode.isArray()) {
                throw MismatchedInputException.from(
                        parser, EvidenceRows.class, "rows must be a JSON array");
            }
            var rows = new ArrayList<JsonNode>(rowsNode.size());
            for (int i = 0; i < rowsNode.size(); i++) {
                JsonNode item = rowsNode.get(i);
                if (item == null || !item.isObject()) {
                    throw MismatchedInputException.from(
                            parser, EvidenceRows.class, "rows[" + i + "] must be a JSON object");
                }
                rows.add(item);
            }
            int total = requireNonNegativeInt(parser, node, "total");
            JsonNode moreNode = node.get("has_more");
            if (moreNode == null || !moreNode.isBoolean()) {
                throw MismatchedInputException.from(
                        parser, EvidenceRows.class, "has_more must be a boolean");
            }
            return new EvidenceRows(
                    idNode.textValue(), from, List.copyOf(rows), total, moreNode.booleanValue());
        }

        private static int requireNonNegativeInt(JsonParser parser, JsonNode node, String field)
                throws IOException {
            JsonNode value = node.get(field);
            if (value == null
                    || !value.isIntegralNumber()
                    || !value.canConvertToInt()
                    || value.intValue() < 0) {
                throw MismatchedInputException.from(
                        parser, EvidenceRows.class, field + " must be a non-negative integer");
            }
            return value.intValue();
        }
    }
}
