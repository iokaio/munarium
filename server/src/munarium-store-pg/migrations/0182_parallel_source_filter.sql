-- SPDX-License-Identifier: Apache-2.0
-- The function only reads. Without this mark PostgreSQL runs every statement
-- that names it on one processor, so a filtered search over many passages
-- cannot use more. CREATE OR REPLACE resets the mark: a later definition has
-- to state PARALLEL SAFE again.
ALTER FUNCTION matching_index_sources(text, text, text, jsonb) PARALLEL SAFE;
