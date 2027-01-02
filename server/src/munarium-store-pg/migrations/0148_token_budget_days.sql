-- SPDX-License-Identifier: Apache-2.0
-- 0148: the counted tokens of one budget and UTC day in one row, so that a
-- reservation no longer adds up all reservations of its day.
--
-- units is the sum of the held and settled reservations. It is numeric because
-- that sum can be larger than one bigint amount.
--
-- Additive, and safe while an older Server still runs beside a newer one. The
-- older one writes the same reservations, and the triggers count its changes
-- in its own transaction. It goes on adding them up for its own decision.
CREATE TABLE token_budget_days (
    tenant_id   text NOT NULL,
    config_name text NOT NULL,
    tier        text NOT NULL,
    day         date NOT NULL,
    units       numeric NOT NULL,
    PRIMARY KEY (tenant_id, config_name, tier, day)
) WITH (fillfactor = 50);

-- A day without a row is not counted yet: token_budget_reserve adds it up
-- once. Until then there is nothing to change here.
CREATE FUNCTION token_budget_count() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    change numeric := 0;
    r token_budget_reservations;
BEGIN
    IF TG_OP <> 'INSERT' THEN
        r := OLD;
        IF OLD.state <> 'released' THEN change := change - OLD.units; END IF;
    END IF;
    IF TG_OP <> 'DELETE' THEN
        r := NEW;
        IF NEW.state <> 'released' THEN change := change + NEW.units; END IF;
    END IF;
    IF change <> 0 THEN
        UPDATE token_budget_days d SET units = d.units + change
         WHERE d.tenant_id = r.tenant_id AND d.config_name = r.config_name
           AND d.tier = r.tier AND d.day = r.day;
    END IF;
    RETURN NULL;
END
$$;
CREATE TRIGGER token_budget_counted
    AFTER INSERT OR DELETE OR UPDATE OF units, state ON token_budget_reservations
    FOR EACH ROW EXECUTE FUNCTION token_budget_count();

-- One reservation in one call, so that the lock of the budget lasts for one
-- statement and its commit. The lock is the one that every Server version takes
-- before it reserves or corrects. Each statement in here sees what was
-- committed before the lock was granted.
CREATE FUNCTION token_budget_reserve(
    p_id text, p_tenant text, p_config text, p_tier text,
    p_units bigint, p_limit bigint, p_estimator text,
    OUT granted boolean, OUT used text, OUT reserved_day text
) LANGUAGE plpgsql AS $$
DECLARE
    today date := (now() AT TIME ZONE 'utc')::date;
    counted numeric;
BEGIN
    PERFORM pg_advisory_xact_lock(
        hashtextextended(p_tenant || '/' || p_config || '/' || p_tier, 0));
    SELECT d.units INTO counted FROM token_budget_days d
     WHERE d.tenant_id = p_tenant AND d.config_name = p_config
       AND d.tier = p_tier AND d.day = today
       FOR UPDATE;
    IF NOT FOUND THEN
        -- The first reservation of the day, or of a day that began before this
        -- migration. Only a held row can change without the lock above. This
        -- waits for a settlement in progress and keeps later ones waiting, so
        -- each of them is either in the sum or finds the new row.
        PERFORM FROM token_budget_reservations r
          WHERE r.tenant_id = p_tenant AND r.config_name = p_config
            AND r.tier = p_tier AND r.day = today AND r.state = 'held'
            FOR SHARE;
        INSERT INTO token_budget_days (tenant_id, config_name, tier, day, units)
        SELECT p_tenant, p_config, p_tier, today, COALESCE(sum(r.units), 0)
          FROM token_budget_reservations r
         WHERE r.tenant_id = p_tenant AND r.config_name = p_config
           AND r.tier = p_tier AND r.day = today AND r.state <> 'released'
        RETURNING units INTO counted;
    END IF;
    granted := counted + p_units <= p_limit;
    used := counted::text;
    reserved_day := today::text;
    IF granted THEN
        INSERT INTO token_budget_reservations
            (id, tenant_id, config_name, tier, day, units, state, original_units, estimator_revision)
        VALUES (p_id, p_tenant, p_config, p_tier, today, p_units, 'held', p_units, p_estimator);
    END IF;
END
$$;
