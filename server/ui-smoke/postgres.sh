#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail
install -m 0600 -o postgres /tls/postgres.key /tmp/smoke-postgres.key
exec docker-entrypoint.sh postgres \
  -c ssl=on -c ssl_cert_file=/tls/postgres.crt -c ssl_key_file=/tmp/smoke-postgres.key "$@"
