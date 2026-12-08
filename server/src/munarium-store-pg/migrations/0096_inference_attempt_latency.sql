-- SPDX-License-Identifier: Apache-2.0
-- Existing and unfinished attempts have no measured duration.
ALTER TABLE inference_attempts
    ADD COLUMN latency_ms BIGINT CHECK (latency_ms >= 0);
