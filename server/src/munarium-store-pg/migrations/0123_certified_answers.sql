-- SPDX-License-Identifier: Apache-2.0
-- Collection owners opt in explicitly. Older replicas continue ordinary reads.
CREATE TABLE certified_answer_settings (
    tenant_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    enabled BOOLEAN NOT NULL,
    actor TEXT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,collection_id),
    FOREIGN KEY (tenant_id,collection_id) REFERENCES collections(tenant_id,id)
);

-- A candidate is the immutable output of one successful first question. Its
-- contents can be erased without losing who made a review decision and when.
CREATE TABLE certified_answers (
    tenant_id TEXT NOT NULL,
    id BIGSERIAL,
    author TEXT NOT NULL,
    session_id TEXT,
    runbook_ref TEXT,
    collections TEXT[] NOT NULL CHECK (cardinality(collections)>0),
    source_ids TEXT[] NOT NULL,
    claim_ids TEXT[] NOT NULL,
    rule TEXT NOT NULL,
    match_key TEXT NOT NULL,
    contents JSONB,
    state TEXT NOT NULL DEFAULT 'candidate'
        CHECK (state IN ('candidate','certified','withdrawn','invalid')),
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    reviewer TEXT,
    reviewer_kind TEXT,
    reviewed_at TIMESTAMPTZ,
    ended_at TIMESTAMPTZ,
    PRIMARY KEY (tenant_id,id),
    CHECK (state NOT IN ('candidate','certified') OR contents IS NOT NULL),
    CHECK ((session_id IS NULL) = (runbook_ref IS NULL))
);
CREATE UNIQUE INDEX certified_answers_active ON certified_answers(tenant_id,match_key)
    WHERE state='certified';
CREATE INDEX certified_answers_notices ON certified_answers(tenant_id,id)
    WHERE state='invalid' AND reviewed_at IS NOT NULL;
CREATE INDEX certified_answers_session ON certified_answers(tenant_id,session_id)
    WHERE session_id IS NOT NULL;
CREATE INDEX certified_answers_sources ON certified_answers USING gin(source_ids);
CREATE INDEX certified_answers_claims ON certified_answers USING gin(claim_ids);

-- No question, answer, passage, filter or reason in the audit stream.
CREATE TABLE certified_answer_events (
    tenant_id TEXT NOT NULL,
    event_id BIGSERIAL,
    answer_id BIGINT,
    actor TEXT NOT NULL,
    actor_kind TEXT NOT NULL,
    action TEXT NOT NULL,
    at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp(),
    PRIMARY KEY (tenant_id,event_id)
);
CREATE INDEX certified_answer_events_history ON certified_answer_events(tenant_id,answer_id,event_id);
CREATE TABLE certified_answer_usage (
    tenant_id TEXT NOT NULL,
    answer_id BIGINT NOT NULL,
    uid TEXT NOT NULL,
    session_id TEXT,
    runbook_ref TEXT,
    collections TEXT[] NOT NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT clock_timestamp()
);
CREATE INDEX certified_answer_usage_window ON certified_answer_usage(tenant_id,created_at);

-- Retire a review once, including on writes from replicas that predate this
-- feature. The queue reads the invalid row itself. No duplicate queue insert.
CREATE FUNCTION end_certified_answer() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.state IN ('candidate','certified') AND NEW.state='invalid' THEN
        NEW.ended_at := clock_timestamp();
        INSERT INTO certified_answer_events(tenant_id,answer_id,actor,actor_kind,action)
            VALUES(OLD.tenant_id,OLD.id,'server','system','invalidated');
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER certified_answer_ended BEFORE UPDATE OF state ON certified_answers
    FOR EACH ROW EXECUTE FUNCTION end_certified_answer();

CREATE FUNCTION retire_certified_content() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    t TEXT := COALESCE(NEW.tenant_id,OLD.tenant_id);
    source TEXT;
    collection TEXT;
    session_key TEXT;
    claim TEXT;
BEGIN
    IF TG_TABLE_NAME='source_retention' THEN
        IF NOT (NEW.denied OR NEW.hold OR NEW.cleanup_state='completed') THEN RETURN NEW; END IF;
        source := NEW.source_id;
    ELSIF TG_TABLE_NAME='collection_sources' THEN
        source := OLD.source_id;
        collection := OLD.collection_id;
    ELSIF TG_TABLE_NAME='collections' THEN
        collection := OLD.id;
    ELSIF TG_TABLE_NAME='collection_governance' THEN
        collection := NEW.collection_id;
    ELSIF TG_TABLE_NAME='index_versions' THEN
        IF NOT OLD.active OR OLD.collection_id IS NULL THEN RETURN NULL; END IF;
        collection := OLD.collection_id;
    ELSIF TG_TABLE_NAME='sources' THEN
        source := OLD.source_id;
    ELSIF TG_TABLE_NAME='sessions' THEN
        session_key := OLD.id;
    ELSIF TG_TABLE_NAME='session_turns' THEN
        IF OLD.ordinal<>1 THEN RETURN NULL; END IF;
        session_key := OLD.session_id;
    ELSIF TG_TABLE_NAME='claims' THEN
        -- A dispute need not name a superseded claim. Retire the other
        -- assertions it contests in this transaction, even if a concurrent
        -- question has to abandon its snapshot and take the ordinary path.
        IF TG_OP='INSERT' AND NEW.status='disputed' THEN
            UPDATE certified_answers z SET contents=NULL,
                   state=CASE WHEN state='withdrawn' THEN state ELSE 'invalid' END
             WHERE z.tenant_id=t AND z.contents IS NOT NULL
               AND z.claim_ids && ARRAY(
                   SELECT c.id FROM claims c WHERE c.tenant_id=t AND c.version_id=NEW.version_id
                    AND c.subject=NEW.subject AND c.key=NEW.key AND c.status='accepted');
        END IF;
        claim := CASE WHEN TG_OP='INSERT' THEN NEW.supersedes_id ELSE OLD.id END;
        IF claim IS NULL THEN RETURN NULL; END IF;
    END IF;
    UPDATE certified_answers SET contents=NULL,
           state=CASE WHEN state='withdrawn' THEN state ELSE 'invalid' END
     WHERE tenant_id=t AND contents IS NOT NULL
       AND (collection IS NULL OR collections @> ARRAY[collection])
       AND ((collection IS NOT NULL AND source IS NULL)
         OR (source IS NOT NULL AND source_ids @> ARRAY[source])
         OR (session_key IS NOT NULL AND session_id=session_key)
         OR (claim IS NOT NULL AND claim_ids @> ARRAY[claim]));
    RETURN NULL;
END;
$$;
CREATE TRIGGER certified_source_retention AFTER INSERT OR UPDATE ON source_retention
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();
CREATE TRIGGER certified_source_removed AFTER DELETE OR UPDATE OF content_hash,filename ON sources
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();
CREATE TRIGGER certified_session_removed AFTER DELETE ON sessions
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();
CREATE TRIGGER certified_session_ended AFTER UPDATE OF state ON sessions
    FOR EACH ROW WHEN (NEW.state='expired') EXECUTE FUNCTION retire_certified_content();
CREATE TRIGGER certified_turn_changed AFTER DELETE OR UPDATE OF query,hits,envelope,completion,hierarchy ON session_turns
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();
CREATE TRIGGER certified_claim_changed AFTER INSERT OR UPDATE OR DELETE ON claims
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();

CREATE TRIGGER certified_membership_removed AFTER DELETE OR UPDATE ON collection_sources
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();
CREATE TRIGGER certified_policy_changed AFTER UPDATE OF access_level,compartments,status,shape_ref ON collections
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();
CREATE TRIGGER certified_governance_changed AFTER INSERT ON collection_governance
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();
CREATE TRIGGER certified_index_changed AFTER DELETE OR UPDATE OF active ON index_versions
    FOR EACH ROW EXECUTE FUNCTION retire_certified_content();

-- Index builds insert rows. Only already published passages need retirement,
-- once per write statement even if that statement changes many chunks.
CREATE FUNCTION retire_certified_passages() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE certified_answers z SET contents=NULL,
           state=CASE WHEN state='withdrawn' THEN state ELSE 'invalid' END
     WHERE contents IS NOT NULL AND EXISTS (
        SELECT FROM changed_chunks k
         WHERE k.tenant_id=z.tenant_id AND k.collection_id=ANY(z.collections)
           AND k.source_id=ANY(z.source_ids)
           AND z.contents->'pins'->'passages' @> jsonb_build_array(jsonb_build_object(
               'collection_id',k.collection_id,'index_version',k.index_version_id,'chunk_id',k.chunk_id)));
    RETURN NULL;
END;
$$;
CREATE TRIGGER certified_chunk_update AFTER UPDATE ON collection_chunks
    REFERENCING OLD TABLE AS changed_chunks FOR EACH STATEMENT EXECUTE FUNCTION retire_certified_passages();
CREATE TRIGGER certified_chunk_delete AFTER DELETE ON collection_chunks
    REFERENCING OLD TABLE AS changed_chunks FOR EACH STATEMENT EXECUTE FUNCTION retire_certified_passages();
