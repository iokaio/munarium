-- SPDX-License-Identifier: Apache-2.0
-- NULL marks an unbuilt index, including every document present at upgrade.
-- Bit n-1 records a nonempty n-word trigger. Zero covers disabled vocabularies.
ALTER TABLE collection_vocabularies
    ADD COLUMN indexed_revision BIGINT,
    ADD COLUMN indexed_lengths BIGINT;

CREATE TABLE vocabulary_phrases (
    tenant_id TEXT NOT NULL,
    collection_id TEXT NOT NULL,
    revision BIGINT NOT NULL,
    group_no INTEGER NOT NULL,
    phrase_no INTEGER NOT NULL,
    phrase TEXT NOT NULL,
    word_key TEXT NOT NULL,
    PRIMARY KEY (tenant_id, collection_id, revision, group_no, phrase_no),
    FOREIGN KEY (tenant_id, collection_id)
        REFERENCES collection_vocabularies(tenant_id, collection_id) ON DELETE CASCADE
);
CREATE INDEX vocabulary_lookup ON vocabulary_phrases
    (tenant_id, collection_id, revision, word_key COLLATE "C") INCLUDE (group_no);

-- Older writers and retention cutovers only know the JSON document. Clear
-- existing terms in their transaction, even when nobody asks another question.
CREATE FUNCTION clear_vocabulary_index() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.indexed_revision := NULL;
    NEW.indexed_lengths := NULL;
    DELETE FROM vocabulary_phrases
     WHERE tenant_id=OLD.tenant_id AND collection_id=OLD.collection_id;
    RETURN NEW;
END
$$;
CREATE TRIGGER vocabulary_document_changed
    BEFORE UPDATE OF vocabulary, revision ON collection_vocabularies
    FOR EACH ROW EXECUTE FUNCTION clear_vocabulary_index();

CREATE FUNCTION retire_vocabulary_index() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE collection_vocabularies SET indexed_revision=NULL, indexed_lengths=NULL
     WHERE tenant_id=NEW.tenant_id AND collection_id=NEW.id;
    DELETE FROM vocabulary_phrases WHERE tenant_id=NEW.tenant_id AND collection_id=NEW.id;
    RETURN NEW;
END
$$;
CREATE TRIGGER collection_vocabulary_retired
    AFTER UPDATE OF status ON collections
    FOR EACH ROW WHEN (NEW.status <> 'active') EXECUTE FUNCTION retire_vocabulary_index();

-- Direct cleanup of even part of the derived table requires a rebuild.
-- The document and retirement triggers above already invalidate their rows.
CREATE FUNCTION invalidate_vocabulary_index() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'TRUNCATE' THEN
        UPDATE collection_vocabularies SET indexed_revision=NULL, indexed_lengths=NULL;
    ELSIF pg_trigger_depth() = 1 THEN
        UPDATE collection_vocabularies v SET indexed_revision=NULL, indexed_lengths=NULL
          FROM (SELECT DISTINCT tenant_id, collection_id FROM removed) d
         WHERE v.tenant_id=d.tenant_id AND v.collection_id=d.collection_id
           AND v.indexed_revision IS NOT NULL;
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER vocabulary_phrases_removed AFTER DELETE ON vocabulary_phrases
    REFERENCING OLD TABLE AS removed
    FOR EACH STATEMENT EXECUTE FUNCTION invalidate_vocabulary_index();
CREATE TRIGGER vocabulary_phrases_truncated AFTER TRUNCATE ON vocabulary_phrases
    FOR EACH STATEMENT EXECUTE FUNCTION invalidate_vocabulary_index();
