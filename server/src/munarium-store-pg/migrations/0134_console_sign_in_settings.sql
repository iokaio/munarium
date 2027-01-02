-- SPDX-License-Identifier: Apache-2.0
-- Two named people decide who may sign in to the console, and with which
-- role. No row means that the requirement has never begun. The content holds
-- no credential: static tokens are fingerprints made with the key below and
-- a client secret is the name of its environment variable or file.
CREATE TABLE console_sign_in_settings (
    environment_id text PRIMARY KEY,
    revision bigint NOT NULL CHECK (revision > 0),
    required boolean NOT NULL,
    digest text NOT NULL,
    settings jsonb NOT NULL
);

-- The record of each change. An operator with the database password can end
-- the requirement alone. Such a row has no decision and no tenant operators.
CREATE TABLE console_sign_in_changes (
    environment_id text NOT NULL,
    revision bigint NOT NULL CHECK (revision > 0),
    tenant_id text NOT NULL,
    change text NOT NULL CHECK (change IN ('approved', 'ended')),
    two_people boolean NOT NULL,
    decision_id uuid,
    digest text NOT NULL,
    actor text NOT NULL,
    reason text NOT NULL,
    recorded_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (environment_id, revision),
    CHECK (two_people = (decision_id IS NOT NULL)),
    CHECK (two_people = (change = 'approved'))
);

-- Settings that a replica or the offline command has seen and nobody has
-- decided yet. Having a row here grants nothing.
CREATE TABLE console_sign_in_candidates (
    digest text PRIMARY KEY,
    environment_id text NOT NULL,
    settings jsonb NOT NULL,
    offered_by text NOT NULL,
    offered_at timestamptz NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX console_sign_in_candidates_offered ON console_sign_in_candidates (environment_id, offered_at DESC);

CREATE TABLE console_sign_in_key (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    fingerprint_key text NOT NULL
);
INSERT INTO console_sign_in_key (fingerprint_key)
VALUES (gen_random_uuid()::text || gen_random_uuid()::text);
