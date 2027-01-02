-- SPDX-License-Identifier: Apache-2.0
-- The refill of 0144 with blocks that grow with the limit, so that a tenant
-- with thousands of requests a second does not need hundreds of refills a
-- second. A block is at most one tenth of a second of the limit. It shrinks
-- over the last twentieth of the limit. With even traffic, N Servers then hold
-- about N blocks of 8 when the limit runs out. A Server that drew before that
-- and gets no more requests of the tenant keeps its larger block, so the bound
-- for units that stay unused is N/600 of the limit. Limits up to 4,800 a
-- minute keep the blocks of 0144.
-- Only the line with the block differs. An older Server still calls
-- quota_refill, on the same row and under the same lock.
CREATE FUNCTION quota_draw(
    for_tenant text, for_application text,
    tenant_minute bigint, tenant_revision bigint, tenant_left bigint,
    application_minute bigint, application_revision bigint, application_left bigint)
RETURNS TABLE (application_id text, revision bigint, ceiling bigint,
    minute bigint, seconds bigint, granted bigint, refused boolean)
LANGUAGE plpgsql VOLATILE SET search_path FROM CURRENT AS $$
#variable_conflict use_column
DECLARE
    at_second bigint;
    at_minute bigint;
    policy record;
    available bigint;
    block bigint;
    subjects text[] := '{}';
    blocks bigint[] := '{}';
BEGIN
    -- The key that policy changes, the activation scan and uploads use.
    PERFORM pg_advisory_xact_lock(hashtextextended('quotas/' || for_tenant, 0));
    -- The statement began before the wait, which can cross a minute.
    at_second := floor(extract(epoch FROM clock_timestamp()));
    at_minute := at_second / 60;
    FOR policy IN
        SELECT q.application_id AS subject, q.ceiling, q.window_id, q.issued,
               CASE WHEN q.application_id = ''
                    THEN tenant_minute = at_minute AND tenant_revision = q.revision AND tenant_left > 0
                    ELSE application_minute = at_minute AND application_revision = q.revision AND application_left > 0
               END AS held
          FROM quota_policies q
         WHERE q.tenant_id = for_tenant AND q.application_id IN ('', for_application)
           AND q.quota = 'requests_per_minute' AND q.ceiling IS NOT NULL
         ORDER BY q.application_id
    LOOP
        block := 0;
        IF policy.held IS NOT TRUE THEN
            IF policy.window_id > at_minute THEN
                RAISE EXCEPTION 'quota clock moved backwards';
            END IF;
            available := policy.ceiling
                - CASE WHEN policy.window_id = at_minute THEN policy.issued ELSE 0 END;
            IF available <= 0 THEN
                RETURN QUERY SELECT q.application_id, q.revision, q.ceiling, at_minute, at_second, 0::bigint, true
                  FROM quota_policies q
                 WHERE q.tenant_id = for_tenant AND q.application_id = policy.subject
                   AND q.quota = 'requests_per_minute';
                RETURN;
            END IF;
            block := least(available, greatest(2, least(policy.ceiling / 16,
                greatest(8, least(policy.ceiling / 600, available / 32)))));
        END IF;
        subjects := subjects || policy.subject;
        blocks := blocks || block;
    END LOOP;
    UPDATE quota_policies q
       SET issued = CASE WHEN q.window_id = at_minute THEN q.issued + b.block ELSE b.block END,
           grants = CASE WHEN q.window_id = at_minute THEN q.grants + 1 ELSE 1 END,
           window_id = at_minute
      FROM unnest(subjects, blocks) AS b(subject, block)
     WHERE q.tenant_id = for_tenant AND q.application_id = b.subject
       AND q.quota = 'requests_per_minute' AND b.block > 0;
    RETURN QUERY SELECT q.application_id, q.revision, q.ceiling, at_minute, at_second, b.block, false
      FROM unnest(subjects, blocks) AS b(subject, block)
      JOIN quota_policies q ON q.tenant_id = for_tenant AND q.application_id = b.subject
       AND q.quota = 'requests_per_minute'
     ORDER BY q.application_id;
END;
$$;
