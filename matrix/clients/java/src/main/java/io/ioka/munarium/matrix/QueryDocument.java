// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix;

import com.fasterxml.jackson.annotation.JsonInclude;
import com.fasterxml.jackson.annotation.JsonProperty;
import java.time.LocalDate;
import java.util.Collections;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

/** A typed query-document asset; Matrix validates its declarations. */
public record QueryDocument(Metadata metadata, Spec spec) {
    @JsonProperty("apiVersion") public String apiVersion() { return "munarium.ioka.io/v1"; }
    @JsonProperty("kind") public String kind() { return "QueryDocument"; }

    public record Metadata(String name, int version) {}

    public record Spec(
            @JsonProperty("outputPrefix") String outputPrefix,
            @JsonProperty("authorizationClass") AuthorizationClass authorizationClass,
            Dates slices,
            List<Section> sections) {
        public Spec { sections = List.copyOf(sections); }
    }

    public record AuthorizationClass(@JsonProperty("accessLevel") int accessLevel, List<String> compartments) {
        public AuthorizationClass { compartments = List.copyOf(compartments); }
    }

    /** Dates are encoded as ISO strings without adding a Jackson time module. */
    public record Dates(List<String> dates) {
        public Dates { dates = List.copyOf(dates); }
        public static Dates fromDates(List<LocalDate> dates) {
            return new Dates(dates.stream().map(LocalDate::toString).toList());
        }
    }

    public record Section(String name, String contract, @JsonProperty("sourceClass") String sourceClass,
            Map<String, Binding> parameters) {
        public Section { parameters = Collections.unmodifiableMap(new TreeMap<>(parameters)); }
    }

    public sealed interface Binding permits SliceBinding, LiteralBinding {}
    public record SliceBinding(boolean slice) implements Binding {
        public SliceBinding() { this(true); }
    }
    public record LiteralBinding(String type, @JsonInclude(JsonInclude.Include.ALWAYS) Object value,
            Integer scale, @JsonProperty("elementType") String elementType) implements Binding {
        public LiteralBinding(String type, Object value) { this(type, value, null, null); }
    }
}
