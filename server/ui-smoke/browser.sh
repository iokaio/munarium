#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail

mkdir -p "$HOME/.pki/nssdb"
certutil -N --empty-password -d "sql:$HOME/.pki/nssdb"
certutil -A -d "sql:$HOME/.pki/nssdb" -n s19-local-ca -t 'C,,' -i /tls/ca.crt
export NODE_EXTRA_CA_CERTS=/tls/ca.crt
if (( $# == 0 )); then set -- /smoke/smoke.mjs; fi
exec node "$@"
