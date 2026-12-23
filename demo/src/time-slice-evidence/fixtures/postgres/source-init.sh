#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
psql -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" -v reader_password="$DEMO_SOURCE_READER_PASSWORD" <<'SQL'
CREATE ROLE slice_reader LOGIN PASSWORD :'reader_password';
REVOKE ALL ON SCHEMA public FROM PUBLIC;
\i /fixture/initial.sql
GRANT USAGE ON SCHEMA workshop TO slice_reader;
GRANT SELECT ON ALL TABLES IN SCHEMA workshop TO slice_reader;
ALTER ROLE slice_reader SET default_transaction_read_only = on;
SQL
