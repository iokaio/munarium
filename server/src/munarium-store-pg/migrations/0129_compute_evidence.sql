-- SPDX-License-Identifier: Apache-2.0
-- A replica may replace a lease only after its deadline. The invocation id
-- distinguishes a late release from a release by the current holder.
CREATE TABLE mcp_compute_leases (
    tenant_id TEXT NOT NULL,
    token_jti TEXT NOT NULL CHECK (token_jti <> ''),
    invocation_id TEXT NOT NULL,
    expires_at TIMESTAMPTZ NOT NULL,
    PRIMARY KEY (tenant_id, token_jti)
);

-- Failures before Done have no worker measurements. Keep the outcome even
-- when there is no result, or when authority changed before release.
CREATE TABLE mcp_compute_completions (
    invocation_id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    evidence_id TEXT NOT NULL,
    artifact_hash TEXT NOT NULL,
    program_sha256 TEXT NOT NULL,
    result_sha256 TEXT,
    worker TEXT,
    fuel_used BIGINT,
    peak_memory_bytes BIGINT,
    rows_read BIGINT,
    worker_ms BIGINT,
    elapsed_ms BIGINT NOT NULL,
    outcome TEXT NOT NULL,
    completed_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    CHECK (outcome <> 'completed' OR (
        result_sha256 IS NOT NULL AND worker IS NOT NULL AND fuel_used IS NOT NULL
        AND peak_memory_bytes IS NOT NULL AND rows_read IS NOT NULL AND worker_ms IS NOT NULL
    ))
);

-- Exact UTF-8, including any U+0000 in source. The program has the lifetime
-- of its evidence, independently of the content-free completion record.
CREATE TABLE mcp_compute_programs (
    invocation_id TEXT PRIMARY KEY,
    tenant_id TEXT NOT NULL,
    evidence_id TEXT NOT NULL,
    program BYTEA NOT NULL CHECK (octet_length(program) BETWEEN 1 AND 8192),
    FOREIGN KEY (tenant_id, evidence_id) REFERENCES evidence_artifacts (tenant_id, evidence_id)
);
CREATE INDEX mcp_compute_programs_by_evidence
    ON mcp_compute_programs (tenant_id, evidence_id);

-- Serialize insertion with purges, including a purge by an older replica.
CREATE FUNCTION mcp_compute_check_evidence() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    PERFORM 1 FROM evidence_artifacts
     WHERE tenant_id = NEW.tenant_id AND evidence_id = NEW.evidence_id
       AND state = 'committed' AND purged_at IS NULL FOR SHARE;
    IF NOT FOUND THEN
        RAISE EXCEPTION 'compute requires committed evidence' USING ERRCODE = '23514';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER mcp_compute_before_program
    BEFORE INSERT OR UPDATE ON mcp_compute_programs
    FOR EACH ROW EXECUTE FUNCTION mcp_compute_check_evidence();

-- A hold can arrive between deletion of the object and the purge marker.
-- Keep the program in that case until the hold is lifted.
CREATE FUNCTION mcp_compute_purge_programs() RETURNS trigger
LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
BEGIN
    DELETE FROM mcp_compute_programs
     WHERE tenant_id = NEW.tenant_id AND evidence_id = NEW.evidence_id;
    RETURN NEW;
END;
$$;
CREATE TRIGGER mcp_compute_after_purge
    AFTER UPDATE OF state, purged_at, legal_hold ON evidence_artifacts
    FOR EACH ROW WHEN ((NEW.state = 'purged' OR NEW.purged_at IS NOT NULL) AND NOT NEW.legal_hold)
    EXECUTE FUNCTION mcp_compute_purge_programs();
