-- SPDX-License-Identifier: Apache-2.0
-- The requests and estimated tokens of the current minute for each provider
-- configuration with an rpm or tpm limit. All replicas count in the same row.
CREATE TABLE provider_rate_windows (
    tenant_id text NOT NULL,
    config_name text NOT NULL,
    started_at timestamptz NOT NULL,
    requests bigint NOT NULL,
    tokens bigint NOT NULL,
    PRIMARY KEY (tenant_id, config_name)
) WITH (fillfactor = 50);
