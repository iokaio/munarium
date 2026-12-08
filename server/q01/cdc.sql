-- SPDX-License-Identifier: Apache-2.0
\connect source
-- Match the fixture's declared projection and SELECT policy.
CREATE PUBLICATION munarium_matrix_harbour_register
    FOR TABLE public.piers (id, name, opened) WHERE (true);
ALTER ROLE reader REPLICATION;
SELECT pg_create_logical_replication_slot('munarium_matrix_harbour_register', 'pgoutput');
