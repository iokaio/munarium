#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
psql -v ON_ERROR_STOP=1 -U "$POSTGRES_USER" -d "$POSTGRES_DB" -v owner_password="$DEMO_MATRIX_OWNER_PASSWORD" <<'SQL'
CREATE ROLE matrix_owner LOGIN PASSWORD :'owner_password';
CREATE SCHEMA matrix AUTHORIZATION matrix_owner;
REVOKE ALL ON SCHEMA public FROM PUBLIC;
GRANT USAGE ON SCHEMA public TO matrix_owner;
SQL
