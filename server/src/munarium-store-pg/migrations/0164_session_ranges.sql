-- SPDX-License-Identifier: Apache-2.0
-- Server divides session_turns into ranges by time after the upgrade, beside
-- the running Servers (munarium-store-pg/src/session_ranges.rs). A row trigger
-- then runs with the name of the range and not of the table, and the function
-- of certified_turn_changed would find no session. This one is for turns only.
CREATE FUNCTION retire_certified_turn() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF OLD.ordinal=1 THEN
        UPDATE certified_answers SET contents=NULL,
               state=CASE WHEN state='withdrawn' THEN state ELSE 'invalid' END
         WHERE tenant_id=OLD.tenant_id AND contents IS NOT NULL
           AND session_id=OLD.session_id;
    END IF;
    RETURN NULL;
END;
$$;
