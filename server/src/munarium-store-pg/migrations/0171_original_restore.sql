-- SPDX-License-Identifier: Apache-2.0
-- Keep the pause across process failure. Only the most recent comparison
-- for this pause can bind a different store or release the fence.
ALTER TABLE original_write_gate ADD COLUMN restore_owner uuid
    CHECK (restore_owner IS NULL OR (pause_id IS NOT NULL AND tracking_id IS NULL));

CREATE FUNCTION original_restore_fence() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE owner_token uuid;
BEGIN
    SELECT restore_owner INTO owner_token FROM original_write_gate WHERE singleton FOR SHARE;
    IF owner_token IS NOT NULL THEN
        RAISE EXCEPTION 'original store restore in progress';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER original_restore_fence BEFORE INSERT OR UPDATE ON server_replica_heartbeats
    FOR EACH ROW EXECUTE FUNCTION original_restore_fence();

-- Reuse the ledger, including its per-location retention history. A restore
-- keeps the original marker and can return to a previous physical address.
-- target_identity is a unique operation key for restores. restored_store
-- identifies the physical target. closed_at records the change of identity.
ALTER TABLE original_moves ADD COLUMN restored_store text;
ALTER TABLE original_moves ADD COLUMN restored_marker text;
CREATE TRIGGER fixed_restore_identity BEFORE UPDATE OF restored_store,restored_marker
    ON original_moves FOR EACH ROW EXECUTE FUNCTION preserve_move_identity();
CREATE INDEX original_restored_store ON original_moves(restored_store)
    WHERE restored_store IS NOT NULL;
CREATE TRIGGER original_restore_blocks_copy BEFORE INSERT ON original_moves
    FOR EACH ROW WHEN (NEW.restored_store IS NULL)
    EXECUTE FUNCTION original_restore_fence();

-- Declarations become visible with the new address. An unresolved loss
-- survives subsequent restores until a verified copy is found.
CREATE TABLE original_restore_records (
    move_id uuid NOT NULL REFERENCES original_moves,
    tenant_id text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('source','evidence')),
    object_id text NOT NULL,
    reason text NOT NULL CHECK (reason IN ('hold','lost','erased')),
    declared_by text NOT NULL,
    declared_at timestamptz NOT NULL DEFAULT clock_timestamp(),
    resolved_at timestamptz,
    PRIMARY KEY (move_id,tenant_id,kind,object_id,reason)
);
CREATE INDEX original_restore_open ON original_restore_records(tenant_id,kind,object_id)
    WHERE resolved_at IS NULL;

CREATE FUNCTION apply_original_declaration() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE held boolean; filename text;
BEGIN
    IF NEW.kind='source' THEN
        SELECT s.filename INTO STRICT filename FROM sources s
         WHERE s.tenant_id=NEW.tenant_id AND s.source_id=NEW.object_id FOR UPDATE;
        IF NEW.reason IN ('hold','erased') THEN
            INSERT INTO source_retention(tenant_id,source_id,path,hold,denied)
                VALUES(NEW.tenant_id,NEW.object_id,filename,NEW.reason='hold',NEW.reason='erased')
              ON CONFLICT (tenant_id,source_id) DO UPDATE SET
                hold=source_retention.hold OR excluded.hold,
                denied=source_retention.denied OR excluded.denied,updated_at=clock_timestamp()
              RETURNING hold INTO held;
        END IF;
    ELSE
        SELECT legal_hold INTO STRICT held FROM evidence_artifacts
            WHERE tenant_id=NEW.tenant_id AND evidence_id=NEW.object_id AND purged_at IS NULL FOR UPDATE;
        IF NEW.reason='hold' THEN
            UPDATE evidence_artifacts SET legal_hold=true
                WHERE tenant_id=NEW.tenant_id AND evidence_id=NEW.object_id;
        ELSIF NEW.reason='erased' THEN
            INSERT INTO original_delete_retries(tenant_id,evidence_id)
              VALUES(NEW.tenant_id,NEW.object_id) ON CONFLICT DO NOTHING;
        END IF;
    END IF;
    IF NEW.reason='erased' AND held THEN
        RAISE EXCEPTION 'cannot declare erasure of an object on hold';
    END IF;
    IF NEW.reason='lost' THEN
        INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type)
        SELECT NEW.move_id,s.tenant_id,'source',s.source_id,'source',s.filename,s.bytes_len,s.content_hash,s.media_type
          FROM sources s WHERE NEW.kind='source' AND s.tenant_id=NEW.tenant_id AND s.source_id=NEW.object_id
        UNION ALL
        SELECT NEW.move_id,e.tenant_id,'evidence',e.evidence_id,'source',e.blob_path,e.bytes_len,
               regexp_replace(e.artifact_hash,'^sha256:',''),e.media_type
          FROM evidence_artifacts e WHERE NEW.kind='evidence' AND e.tenant_id=NEW.tenant_id AND e.evidence_id=NEW.object_id
        ON CONFLICT (move_id,tenant_id,kind,object_id,location) DO NOTHING;
        -- Both catalog lookups above use INTO STRICT. A retry may already
        -- have recorded the former location before the bytes disappeared.
    END IF;
    IF NEW.reason<>'hold' THEN
        UPDATE original_restore_records SET resolved_at=clock_timestamp()
          WHERE tenant_id=NEW.tenant_id AND kind=NEW.kind AND object_id=NEW.object_id
            AND resolved_at IS NULL AND reason='lost';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER apply_original_declaration BEFORE INSERT ON original_restore_records
    FOR EACH ROW EXECUTE FUNCTION apply_original_declaration();

-- A normal upload, denial or completed evidence purge settles a loss in
-- the same commit. Metadata-only URI updates do not prove an upload.
CREATE FUNCTION settle_original_loss() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_TABLE_NAME='evidence_artifacts' THEN
        UPDATE original_restore_records SET resolved_at=clock_timestamp()
         WHERE tenant_id=NEW.tenant_id AND kind='evidence' AND object_id=NEW.evidence_id
           AND reason IN ('lost','erased') AND resolved_at IS NULL;
    ELSE
        IF TG_TABLE_NAME='sources' THEN
            INSERT INTO original_move_locations(move_id,tenant_id,kind,object_id,location,path,bytes_len,sha256,media_type)
            SELECT r.move_id,r.tenant_id,r.kind,r.object_id,'target',NEW.filename,NEW.bytes_len,NEW.content_hash,NEW.media_type
              FROM original_restore_records r JOIN original_moves m USING(move_id)
              JOIN original_write_gate g ON g.singleton AND g.active_store=m.restored_store
              WHERE r.tenant_id=NEW.tenant_id AND r.kind='source' AND r.object_id=NEW.source_id
                AND r.reason='lost' AND r.resolved_at IS NULL
            ON CONFLICT DO NOTHING;
        END IF;
        UPDATE original_restore_records SET resolved_at=clock_timestamp()
         WHERE tenant_id=NEW.tenant_id AND kind='source' AND object_id=NEW.source_id
           AND reason='lost' AND resolved_at IS NULL;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER uploaded_source_settles_loss AFTER INSERT OR UPDATE OF content_hash ON sources
    FOR EACH ROW EXECUTE FUNCTION settle_original_loss();
CREATE TRIGGER denied_source_settles_loss AFTER INSERT OR UPDATE OF denied, hold ON source_retention
    FOR EACH ROW WHEN (NEW.denied AND NOT NEW.hold) EXECUTE FUNCTION settle_original_loss();
CREATE TRIGGER purged_evidence_settles_loss AFTER UPDATE OF purged_at ON evidence_artifacts
    FOR EACH ROW WHEN (NEW.purged_at IS NOT NULL) EXECUTE FUNCTION settle_original_loss();
CREATE INDEX original_restore_erased ON original_restore_records(tenant_id,object_id)
    WHERE kind='evidence' AND reason='erased' AND resolved_at IS NULL;
