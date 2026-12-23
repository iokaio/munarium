-- SPDX-License-Identifier: Apache-2.0
-- Durable polling positions for configured local-folder document sources.
CREATE TABLE matrix.folder_poll_schedules (
    tenant_id TEXT NOT NULL,
    source_name TEXT NOT NULL,
    asset_version INTEGER NOT NULL,
    next_poll_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, source_name)
);

CREATE INDEX idx_folder_poll_due ON matrix.folder_poll_schedules (next_poll_at);
