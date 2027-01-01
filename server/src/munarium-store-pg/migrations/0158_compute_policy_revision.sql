-- SPDX-License-Identifier: Apache-2.0
-- Policy revisions are independent of the epoch that fences owners.
ALTER TABLE cq_gate ADD COLUMN policy_revision BIGINT NOT NULL DEFAULT 1
    CHECK (policy_revision > 0);

-- Registration holds the exclusive size lock before locking the gate.
-- Keep all issued places and the high water marks maintained by 0135.
CREATE FUNCTION cq_revise_v4(q BIGINT, revision BIGINT, length_input INTEGER,
    tenant_input INTEGER, token_input INTEGER, allowance INTEGER, wait_input INTEGER)
RETURNS VOID LANGUAGE plpgsql SET search_path FROM CURRENT AS $$
DECLARE
    target INTEGER;
    tenant_limit INTEGER;
    token_limit INTEGER;
BEGIN
    PERFORM pg_advisory_xact_lock(hashtextextended('cq-size/'||q,0));
    UPDATE cq_gate SET policy_revision=revision, configured_length=length_input,
        configured_tenant=tenant_input, configured_token=token_input,
        per_server=allowance, wait_ms=wait_input,
        waiting_target=coalesce(waiting_target,max_waiting),
        tenant_target=coalesce(tenant_target,tenant_max),
        token_target=coalesce(token_target,token_max)
        WHERE queue_id=q AND policy_revision<revision;
    IF NOT FOUND THEN RETURN; END IF;
    -- v3 resizes the numbered places and retires only unused surplus.
    -- A share can also change while the length stays the same.
    SELECT waiting INTO STRICT target FROM cq_resize_v3(q);
    tenant_limit := coalesce(nullif(tenant_input,0),greatest(1,target/4,token_input));
    token_limit := coalesce(nullif(token_input,0),greatest(1,tenant_limit/4));
    UPDATE cq_gate SET tenant_target=tenant_limit,token_target=token_limit,
        tenant_max=greatest(tenant_max,tenant_limit),token_max=greatest(token_max,token_limit)
        WHERE queue_id=q AND (tenant_target<>tenant_limit OR token_target<>token_limit);
END;
$$;
REVOKE EXECUTE ON FUNCTION cq_revise_v4(BIGINT,BIGINT,INTEGER,INTEGER,INTEGER,INTEGER,INTEGER) FROM PUBLIC;
