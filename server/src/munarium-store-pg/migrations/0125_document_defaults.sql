-- SPDX-License-Identifier: Apache-2.0
-- These are database-wide deployment choices. Cache admission does not
-- change the extraction profile. Accepting new worker settings can.
CREATE TABLE document_defaults (
    singleton BOOLEAN PRIMARY KEY CHECK (singleton),
    larger_cache BOOLEAN NOT NULL,
    larger_workers BOOLEAN NOT NULL
);

-- Snapshot once, before another writer can register a source or a build.
-- An empty database gets the new defaults. Deletion of a collection later
-- never opts an existing deployment into a new extraction identity.
LOCK TABLE sources, collections, index_versions, extraction_cache IN SHARE MODE;
INSERT INTO document_defaults (singleton, larger_cache, larger_workers)
SELECT true, fresh, fresh
  FROM (SELECT NOT EXISTS (SELECT FROM sources)
           AND NOT EXISTS (SELECT FROM collections)
           AND NOT EXISTS (SELECT FROM index_versions)
           AND NOT EXISTS (SELECT FROM extraction_cache) AS fresh) AS installation;

-- The old checks imply the new checks. Replace them in one statement,
-- keeping the payload, source links and primary key intact.
ALTER TABLE extraction_cache
    DROP CONSTRAINT extraction_cache_text_bytes_check,
    ADD CONSTRAINT extraction_cache_text_bytes_check CHECK (octet_length(text_bytes) <= 134217728),
    DROP CONSTRAINT extraction_cache_coordinates_check,
    ADD CONSTRAINT extraction_cache_coordinates_check CHECK (octet_length(coordinates) <= 16777216);
