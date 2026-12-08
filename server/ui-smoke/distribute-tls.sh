#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail
for service in server matrix lens issuer proxy postgres browser; do
  install -d -m 0755 "/tls/$service"
  install -m 0644 /tls/generated/ca.crt "/tls/$service/ca.crt"
  if [[ "$service" != browser ]]; then
    install -m 0644 "/tls/generated/$service.crt" "/tls/$service/"
    install -m 0600 -o 65532 "/tls/generated/$service.key" "/tls/$service/"
  fi
done
