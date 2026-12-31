-- SPDX-License-Identifier: Apache-2.0
-- The migrator serializes first starts and commits the singleton with 0106.
-- An empty or missing row later is an error, never a reason to mint a new id.
CREATE TABLE server_installation (
    singleton boolean PRIMARY KEY DEFAULT true CHECK (singleton),
    installation_id uuid NOT NULL,
    recovery_epoch bigint NOT NULL CHECK (recovery_epoch >= 0)
);
INSERT INTO server_installation (installation_id, recovery_epoch)
VALUES (gen_random_uuid(), 0);
