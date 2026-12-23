-- SPDX-License-Identifier: Apache-2.0

CREATE TABLE matrix.confluence_oauth_tokens (
    tenant_id TEXT NOT NULL,
    asset_kind TEXT NOT NULL DEFAULT 'DocumentSource' CHECK (asset_kind = 'DocumentSource'),
    asset_name TEXT NOT NULL,
    asset_version INTEGER NOT NULL,
    grant_id TEXT NOT NULL CHECK (octet_length(grant_id) = 64),
    key_id TEXT NOT NULL CHECK (octet_length(key_id) BETWEEN 1 AND 128),
    generation BIGINT NOT NULL DEFAULT 0 CHECK (generation >= 0),
    sealed_tokens BYTEA,
    created_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now(),
    PRIMARY KEY (tenant_id, asset_name),
    FOREIGN KEY (tenant_id, asset_kind, asset_name, asset_version)
        REFERENCES matrix.assets (tenant_id, kind, name, version) ON DELETE CASCADE,
    CHECK (
        (generation = 0 AND sealed_tokens IS NULL)
        OR (generation > 0 AND sealed_tokens IS NOT NULL
            AND octet_length(sealed_tokens) BETWEEN 29 AND 196636)
    )
);
