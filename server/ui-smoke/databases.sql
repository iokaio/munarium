-- SPDX-License-Identifier: Apache-2.0
CREATE DATABASE matrix;
CREATE DATABASE source;
\connect source
\getenv reader_password SMOKE_SOURCE_PASSWORD
CREATE ROLE reader LOGIN PASSWORD :'reader_password';
ALTER ROLE reader SET default_transaction_read_only = on;
CREATE TABLE piers (id integer PRIMARY KEY, name text NOT NULL, opened timestamptz NOT NULL);
INSERT INTO piers VALUES (1, 'North Pier', '2026-01-15T12:00:00Z');
ALTER TABLE piers ENABLE ROW LEVEL SECURITY;
CREATE POLICY read_piers ON piers FOR SELECT TO reader USING (true);
GRANT SELECT ON piers TO reader;
