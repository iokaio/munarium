-- SPDX-License-Identifier: Apache-2.0
-- 0149: one list of tenants from which all Servers take automatic vocabulary
-- work, so that each tenant is looked at once for the fleet and not once by
-- each Server.
--
-- due_at is the time of the next look. While a Server works for a tenant,
-- holder names that turn and due_at is the time when it expires: a Server that
-- was lost does not renew it, and any other takes the tenant then.
--
-- Additive. An older Server does not read this table and goes on looking at
-- all tenants itself. The lease of each collection still keeps two Servers
-- from generating the same vocabulary.
CREATE TABLE vocabulary_tenant_turns (
    tenant_id text PRIMARY KEY,
    due_at    timestamptz NOT NULL DEFAULT now(),
    holder    text
) WITH (fillfactor = 50);
CREATE INDEX vocabulary_tenant_turns_due ON vocabulary_tenant_turns (due_at, tenant_id);

-- Also covers a collection that an older Server creates.
CREATE FUNCTION vocabulary_tenant_turn() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO vocabulary_tenant_turns (tenant_id) VALUES (NEW.tenant_id)
    ON CONFLICT DO NOTHING;
    RETURN NULL;
END
$$;
CREATE TRIGGER vocabulary_tenant_turn
    AFTER INSERT ON collections
    FOR EACH ROW EXECUTE FUNCTION vocabulary_tenant_turn();
INSERT INTO vocabulary_tenant_turns (tenant_id)
SELECT DISTINCT tenant_id FROM collections ON CONFLICT DO NOTHING;

-- The collections of a tenant that a Server may generate a vocabulary for now.
-- The claim of a tenant and the work for it ask the same question here.
CREATE FUNCTION vocabulary_candidates(p_tenant text)
RETURNS TABLE (collection_id text, attempted_at timestamptz) LANGUAGE sql STABLE AS $$
    SELECT c.id, v.attempted_at FROM collections c
      LEFT JOIN collection_vocabularies v ON v.tenant_id = c.tenant_id AND v.collection_id = c.id
      LEFT JOIN vocabulary_settings defaults ON defaults.tenant_id = c.tenant_id
     WHERE c.tenant_id = p_tenant AND c.status = 'active'
       AND (v.attempted_at IS NULL OR v.attempted_at < now() - interval '10 minutes')
       AND COALESCE((v.vocabulary->>'enabled')::boolean, true)
       AND COALESCE((v.vocabulary->>'auto_generate')::boolean,
                    (defaults.settings->>'auto_generate')::boolean, true)
       AND COALESCE(v.vocabulary->>'origin', 'none') <> 'manual'
       AND EXISTS (SELECT FROM collection_sources cs
                    WHERE cs.tenant_id = c.tenant_id AND cs.collection_id = c.id)
       AND NOT EXISTS (SELECT FROM collection_sources cs
                        WHERE cs.tenant_id = c.tenant_id AND cs.collection_id = c.id
                          AND cs.bound_at > now() - interval '60 seconds')
$$;
