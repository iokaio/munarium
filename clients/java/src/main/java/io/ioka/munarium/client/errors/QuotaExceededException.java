// SPDX-License-Identifier: Apache-2.0
package io.ioka.munarium.client.errors;

import java.time.Duration;

/** Tenant or application quota refusal before execution. */
public final class QuotaExceededException extends MunariumException {
    private final String quota;

    public QuotaExceededException(String detail, String quota, Duration delay) {
        super("quota-exceeded", "requests_per_minute".equals(quota) && delay != null
                && delay.isPositive() && delay.compareTo(Duration.ofMinutes(1)) <= 0, detail);
        this.quota = quota;
    }

    public String quota() {
        return quota;
    }
}
