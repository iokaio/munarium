-- SPDX-License-Identifier: Apache-2.0
-- 0177: functions for the table of claims once it is divided into parts. Server
-- divides it after the upgrade, beside the running Servers
-- (munarium-store-pg/src/claim_parts.rs), and puts these in place then.
--
-- A row trigger runs with the name of the part and not of the table, so the
-- function of certified_claim_changed would do nothing. This one is for claims
-- only, with the same rules. Both statements look in every part: a claim and the
-- one that replaces it can be in different ones.
CREATE FUNCTION retire_certified_claim() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    retired TEXT := CASE WHEN TG_OP = 'INSERT' THEN NEW.supersedes_id ELSE OLD.id END;
BEGIN
    -- A dispute need not name a superseded claim. Retire the other assertions it
    -- contests in this transaction.
    IF TG_OP = 'INSERT' AND NEW.status = 'disputed' THEN
        UPDATE certified_answers z SET contents = NULL,
               state = CASE WHEN state = 'withdrawn' THEN state ELSE 'invalid' END
         WHERE z.tenant_id = NEW.tenant_id AND z.contents IS NOT NULL
           AND z.claim_ids && ARRAY(
               SELECT c.id FROM claims c
                WHERE c.tenant_id = NEW.tenant_id AND c.version_id = NEW.version_id
                  AND c.subject = NEW.subject AND c.key = NEW.key AND c.status = 'accepted');
    END IF;
    IF retired IS NOT NULL THEN
        UPDATE certified_answers SET contents = NULL,
               state = CASE WHEN state = 'withdrawn' THEN state ELSE 'invalid' END
         WHERE tenant_id = COALESCE(NEW.tenant_id, OLD.tenant_id) AND contents IS NOT NULL
           AND claim_ids @> ARRAY[retired];
    END IF;
    RETURN NULL;
END;
$$;

-- Only an older Server still writes to bucket 0. That is fine for a lineage that
-- has claims there. A newer lineage has none, and its reads do not look there, so
-- such a claim would be missing from them. It is refused.
CREATE FUNCTION refuse_claim_outside_its_bucket() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF EXISTS (SELECT FROM memory_versions v JOIN lineage_heads h
                   ON h.tenant_id = v.tenant_id AND h.lineage_root_id = v.lineage_root_id
                WHERE v.tenant_id = NEW.tenant_id AND v.id = NEW.version_id
                  AND NOT h.in_bucket_0) THEN
        RAISE EXCEPTION 'this lineage needs Server 1.7.0 or later to append claims';
    END IF;
    RETURN NEW;
END;
$$;
