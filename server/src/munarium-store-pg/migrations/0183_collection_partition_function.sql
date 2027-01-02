-- SPDX-License-Identifier: Apache-2.0
-- A collection gets its partition inside the request that creates it, and only
-- the owner of collection_chunks may attach one. This function does that one
-- thing with the rights of the role that runs this migration, so that a Server
-- with another role needs no more than EXECUTE on it:
--
--     GRANT EXECUTE ON FUNCTION create_collection_partition(text) TO <role>;
--
-- It takes the ID of a collection and nothing else, and it builds every name
-- itself.
DO $migration$
DECLARE
    home text := current_schema();
BEGIN
    EXECUTE format($sql$
        CREATE FUNCTION %1$I.create_collection_partition(collection text) RETURNS void
        LANGUAGE plpgsql SECURITY DEFINER SET search_path = pg_catalog, %1$I, pg_temp AS $body$
        DECLARE
            part text;
            existing oid;
        BEGIN
            IF collection IS NULL OR collection !~ '^col-[0-9a-f]{32}$' THEN
                RAISE EXCEPTION 'not the ID of a collection'
                    USING ERRCODE = 'invalid_parameter_value';
            END IF;
            IF NOT EXISTS (SELECT FROM %1$I.collections c WHERE c.id = collection) THEN
                RAISE EXCEPTION 'unknown collection' USING ERRCODE = 'no_data_found';
            END IF;
            part := 'collection_chunks_p_' || substr(collection, 5);
            existing := to_regclass(format('%%I.%%I', %1$L, part));
            IF existing IS NOT NULL THEN
                IF EXISTS (SELECT FROM pg_inherits i JOIN pg_class c ON c.oid = i.inhrelid
                            WHERE i.inhrelid = existing
                              AND i.inhparent = to_regclass(format('%%I.collection_chunks', %1$L))
                              AND pg_get_expr(c.relpartbound, c.oid)
                                  = format('FOR VALUES IN (%%L)', collection)) THEN
                    RETURN;
                END IF;
                RAISE EXCEPTION '%% exists and is not the partition of this collection', part
                    USING ERRCODE = 'duplicate_table';
            END IF;
            -- CREATE ... PARTITION OF would lock the parent exclusively.
            EXECUTE format('CREATE TABLE %%I.%%I (LIKE %%I.collection_chunks INCLUDING ALL
                            EXCLUDING INDEXES EXCLUDING STATISTICS EXCLUDING COMMENTS)',
                           %1$L, part, %1$L);
            EXECUTE format('ALTER TABLE %%I.collection_chunks ATTACH PARTITION %%I.%%I
                            FOR VALUES IN (%%L)', %1$L, %1$L, part, collection);
        END
        $body$
    $sql$, home);
    EXECUTE format('REVOKE ALL ON FUNCTION %I.create_collection_partition(text) FROM PUBLIC', home);
END
$migration$;
