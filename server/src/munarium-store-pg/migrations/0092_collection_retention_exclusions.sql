-- SPDX-License-Identifier: Apache-2.0
-- Binding origin is separate from membership so retention and cleanup keep
-- counting every existing owner, even after a build excludes a source.
CREATE TABLE collection_source_binding_origins (
    tenant_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    source_id TEXT NOT NULL,
    explicit BOOLEAN NOT NULL,
    PRIMARY KEY (tenant_id, collection_id, source_id),
    FOREIGN KEY (tenant_id, collection_id) REFERENCES collections (tenant_id, id)
);

-- Exclusions are keyed by source_id, the tenant-local denial journal key.
-- A legacy manifest has no exclusion map and retains its conservative rule.
CREATE FUNCTION collection_retention_denied(
    tenant TEXT, collection TEXT, exclusions JSONB
) RETURNS BOOLEAN LANGUAGE SQL STABLE AS $$
    SELECT EXISTS (
        SELECT 1 FROM source_retention r
        JOIN collection_sources c USING (tenant_id, source_id)
        LEFT JOIN collection_source_binding_origins o
            USING (tenant_id, collection_id, source_id)
        WHERE r.tenant_id = tenant AND c.collection_id = collection AND r.denied
          AND (COALESCE(o.explicit, true)
               OR NOT COALESCE(exclusions ? r.source_id, false))
    )
$$;
