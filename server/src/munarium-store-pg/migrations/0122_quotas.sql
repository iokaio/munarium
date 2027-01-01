-- SPDX-License-Identifier: Apache-2.0
-- Empty application_id identifies the whole tenant. Registered IDs are nonempty.
-- Keep disabled rows to preserve revisions and issued capacity across changes.
CREATE TABLE quota_policies (
    tenant_id text NOT NULL,
    application_id text NOT NULL,
    quota text NOT NULL CHECK (quota IN ('requests_per_minute','ingested_bytes_per_day','stored_bytes')),
    ceiling bigint CHECK (ceiling >= 0),
    revision bigint NOT NULL CHECK (revision > 0),
    window_id bigint NOT NULL DEFAULT 0,
    issued bigint NOT NULL DEFAULT 0 CHECK (issued >= 0),
    grants bigint NOT NULL DEFAULT 0 CHECK (grants >= 0),
    PRIMARY KEY (tenant_id, application_id, quota)
);

CREATE TABLE quota_changes (
    tenant_id text NOT NULL,
    application_id text NOT NULL,
    quota text NOT NULL,
    revision bigint NOT NULL,
    actor text NOT NULL,
    operator_change boolean NOT NULL,
    previous_ceiling bigint,
    ceiling bigint,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id, application_id, quota, revision)
);

-- One row per live upload. Capacity belongs to its admission day, even if
-- the caller finishes after midnight. A new grant never revives an old lease.
CREATE TABLE quota_holds (
    tenant_id text NOT NULL,
    ticket uuid NOT NULL,
    application_id text NOT NULL,
    day_id bigint NOT NULL,
    remaining bigint NOT NULL CHECK (remaining >= 0),
    expires_at timestamptz NOT NULL,
    evidence_id text,
    PRIMARY KEY (tenant_id, ticket)
);
CREATE INDEX quota_holds_expiry ON quota_holds (tenant_id, expires_at);

-- Only current objects live here. Source paths can be replaced. An empty
-- application identifies static callers and content from before activation.
CREATE TABLE quota_content (
    tenant_id text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('source','evidence')),
    content_id text NOT NULL,
    digest text NOT NULL,
    application_id text NOT NULL,
    bytes_len bigint NOT NULL CHECK (bytes_len >= 0),
    PRIMARY KEY (tenant_id, kind, content_id)
);

-- Bucket -1 holds stored bytes. Other buckets are UTC days since the epoch.
CREATE TABLE quota_bytes (
    tenant_id text NOT NULL,
    application_id text NOT NULL,
    bucket bigint NOT NULL,
    used bigint NOT NULL CHECK (used >= 0),
    PRIMARY KEY (tenant_id, application_id, bucket)
);
