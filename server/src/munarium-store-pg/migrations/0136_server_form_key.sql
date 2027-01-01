-- SPDX-License-Identifier: Apache-2.0
-- One key for the action forms of the administration console, the same on
-- every replica. It grants nothing without a credential. An empty or missing
-- row later is an error, never a reason to make a second key.
CREATE TABLE server_form_key (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    form_key text NOT NULL CHECK (length(form_key) >= 64)
);
INSERT INTO server_form_key (form_key)
VALUES (replace(gen_random_uuid()::text || gen_random_uuid()::text, '-', ''));
