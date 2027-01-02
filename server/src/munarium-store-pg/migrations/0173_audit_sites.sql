-- SPDX-License-Identifier: Apache-2.0
-- Existing and ordinary single-database writes remain generation zero.
-- Empty routing tables do not enable a second primary.
SET LOCAL lock_timeout='2s';
ALTER TABLE interactions ADD COLUMN audit_generation bigint NOT NULL DEFAULT 0;
ALTER TABLE interaction_admissions ADD COLUMN audit_generation bigint NOT NULL DEFAULT 0;

CREATE TABLE audit_site (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    site uuid NOT NULL DEFAULT gen_random_uuid(),
    installation uuid NOT NULL,
    work_site uuid NOT NULL,
    audit_site uuid NOT NULL,
    epoch bigint NOT NULL CHECK (epoch > 0),
    manifest uuid NOT NULL,
    generation bigint NOT NULL CHECK (generation >= 0),
    ready boolean NOT NULL DEFAULT false,
    CHECK (work_site <> audit_site AND site IN (work_site,audit_site))
);

-- Mirror the entire generation map on each primary. A mismatch fails a
-- paired read, including an interrupted handover of a verified copy.
CREATE TABLE audit_generations (
    generation bigint PRIMARY KEY CHECK (generation >= 0),
    writer uuid NOT NULL,
    owner_site uuid NOT NULL,
    sealed boolean NOT NULL DEFAULT false
);
CREATE TABLE audit_copies (
    generation bigint NOT NULL REFERENCES audit_generations,
    lower_at timestamptz NOT NULL,
    upper_at timestamptz NOT NULL,
    target_site uuid NOT NULL,
    last_at timestamptz,
    last_id text,
    copied bigint NOT NULL DEFAULT 0 CHECK (copied >= 0),
    digest bytea,
    verified boolean NOT NULL DEFAULT false,
    transferred boolean NOT NULL DEFAULT false,
    PRIMARY KEY (generation, lower_at),
    CHECK (lower_at < upper_at AND (last_at IS NULL) = (last_id IS NULL)),
    CHECK (NOT verified OR octet_length(digest) = 32 AND digest IS NOT NULL),
    CHECK (NOT transferred OR verified)
);

-- Only an effect in split mode creates a work receipt. Keep outcome
-- uncertainty separate from proof that a work transaction committed.
CREATE TABLE audit_effect_receipts (
    tenant_id text NOT NULL,
    interaction_id text NOT NULL,
    created_at timestamptz NOT NULL,
    generation bigint NOT NULL,
    effect_id text NOT NULL,
    decision text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    confirmed_at timestamptz,
    PRIMARY KEY (tenant_id, interaction_id, created_at, generation, effect_id)
);
CREATE INDEX audit_receipts_open ON audit_effect_receipts (recorded_at)
    WHERE confirmed_at IS NULL;

CREATE TABLE audit_barriers (
    barrier uuid PRIMARY KEY,
    installation uuid NOT NULL,
    epoch bigint NOT NULL,
    generation bigint NOT NULL,
    frontier uuid NOT NULL,
    body_counter bigint,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    completed_at timestamptz
);
CREATE INDEX audit_last_barrier ON audit_barriers (completed_at DESC)
    WHERE completed_at IS NOT NULL;
