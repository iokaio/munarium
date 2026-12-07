#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
psql -v ON_ERROR_STOP=1 -v reader_password="$SOURCE_READER_PASSWORD" --username "$POSTGRES_USER" --dbname "$POSTGRES_DB" <<'SQL'
CREATE ROLE reader LOGIN REPLICATION PASSWORD :'reader_password';
GRANT USAGE ON SCHEMA public TO reader;
GRANT SELECT ON support_tickets TO reader;
ALTER TABLE customers ENABLE ROW LEVEL SECURITY;
ALTER TABLE contracts ENABLE ROW LEVEL SECURITY;
ALTER TABLE support_tickets ENABLE ROW LEVEL SECURITY;
CREATE POLICY lab_reader ON support_tickets FOR SELECT TO reader USING (true);
-- The filter mirrors the reader's SELECT policy; logical decoding bypasses RLS.
CREATE PUBLICATION munarium_matrix_tickets FOR TABLE support_tickets WHERE (true);
SELECT pg_create_logical_replication_slot('munarium_matrix_tickets', 'pgoutput');
SQL
