-- SPDX-License-Identifier: Apache-2.0
-- 0104 (Server 1.7.0-A2, MCP tool sets): additive storage for per-tenant
-- versioned MCP tool sets, built-in enablement, audited store actions,
-- token set-claim audit, invocation set identity, and replica file digest.
-- `munarium-server migrate --prepare` can have made parts of this before.

ALTER TABLE server_replica_heartbeats
    ADD COLUMN mcp_tool_sets_file_sha256 text
    CHECK (mcp_tool_sets_file_sha256 ~ '^[0-9a-f]{64}$');

ALTER TABLE access_tokens
    ADD COLUMN IF NOT EXISTS mcp_sets text[];

ALTER TABLE mcp_invocations
    ADD COLUMN IF NOT EXISTS tool_set text;

ALTER TABLE mcp_invocations
    ADD COLUMN IF NOT EXISTS tool_set_version bigint;

ALTER TABLE mcp_invocations
    ADD COLUMN IF NOT EXISTS tool_set_source text;
DO $$
BEGIN
    IF EXISTS (SELECT FROM pg_constraint
                WHERE conrelid = 'mcp_invocations'::regclass
                  AND conname = 'mcp_invocations_tool_set_source_check') THEN
        -- Reads the rows only if the preparation did not finish.
        ALTER TABLE mcp_invocations VALIDATE CONSTRAINT mcp_invocations_tool_set_source_check;
    ELSE
        ALTER TABLE mcp_invocations ADD CONSTRAINT mcp_invocations_tool_set_source_check
            CHECK (tool_set_source IS NULL OR tool_set_source IN ('builtin', 'console', 'file'));
    END IF;
END $$;

CREATE TABLE IF NOT EXISTS mcp_tool_sets (
    tenant_id       text NOT NULL,
    name            text NOT NULL,
    current_version bigint NOT NULL CHECK (current_version >= 1),
    enabled         boolean NOT NULL DEFAULT false,
    retired         boolean NOT NULL DEFAULT false,
    created_at      timestamptz NOT NULL DEFAULT now(),
    updated_at      timestamptz NOT NULL DEFAULT now(),
    retired_at      timestamptz,
    updated_by      text NOT NULL,
    PRIMARY KEY (tenant_id, name),
    CHECK (NOT (retired AND enabled)),
    CHECK (name ~ '^[a-z][a-z0-9]*(-[a-z0-9]+)*$' AND char_length(name) <= 32),
    CHECK (
        name NOT IN ('research', 'memory', 'analyst', 'curation', 'audit', 'operator', 'evidence')
        AND name NOT LIKE 'munarium-%'
    )
);

CREATE TABLE IF NOT EXISTS mcp_tool_set_versions (
    tenant_id  text NOT NULL,
    name       text NOT NULL,
    version    bigint NOT NULL CHECK (version >= 1),
    tools      text[] NOT NULL CHECK (cardinality(tools) BETWEEN 1 AND 7),
    created_at timestamptz NOT NULL DEFAULT now(),
    created_by text NOT NULL,
    PRIMARY KEY (tenant_id, name, version),
    FOREIGN KEY (tenant_id, name) REFERENCES mcp_tool_sets (tenant_id, name)
);

CREATE TABLE IF NOT EXISTS mcp_builtin_tool_set_states (
    tenant_id  text NOT NULL,
    name       text NOT NULL
               CHECK (
                   name IN ('research', 'memory', 'analyst', 'curation', 'audit', 'operator', 'evidence')
                   OR name LIKE 'munarium-%'
               ),
    enabled    boolean NOT NULL,
    updated_at timestamptz NOT NULL DEFAULT now(),
    updated_by text NOT NULL,
    PRIMARY KEY (tenant_id, name)
);

CREATE TABLE IF NOT EXISTS mcp_tool_set_actions (
    action_id   text PRIMARY KEY,
    tenant_id   text NOT NULL,
    name        text NOT NULL,
    action      text NOT NULL CHECK (action IN ('create', 'update', 'enable', 'disable', 'retire')),
    set_version bigint NOT NULL CHECK (set_version >= 1),
    enabled     boolean NOT NULL,
    actor_uid   text NOT NULL,
    decision_id text,
    recorded_at timestamptz NOT NULL DEFAULT now()
);

CREATE INDEX IF NOT EXISTS mcp_tool_set_actions_tenant_recorded
    ON mcp_tool_set_actions (tenant_id, recorded_at DESC);
