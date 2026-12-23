// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.matrix;

import com.fasterxml.jackson.annotation.JsonProperty;
import java.time.LocalDate;

/** The latest job and publication state for a declared date. */
public record QueryDocumentSlice(String slice, String jobId, String state, Refusal refusal,
        String path, boolean published) {
    public LocalDate date() { return LocalDate.parse(slice); }
    public record Refusal(@JsonProperty("class") String refusalClass, String code, String message) {}
}
