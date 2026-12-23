#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu

install -d -m 0755 /tls/trust
install -m 0644 /tls/generated/ca.crt /tls/trust/ca.crt
custom=${DEMO_TLS_CUSTOM_DIR:-}
if [ -n "$custom" ]; then
    test -s "$custom/ca.crt"
    cat "$custom/ca.crt" >> /tls/trust/ca.crt
fi
for cert in /tls/generated/*.crt; do
    name=${cert##*/}
    name=${name%.crt}
    [ "$name" = ca ] && continue
    key="/tls/generated/$name.key"
    if [ -n "$custom" ] && { [ -e "$custom/$name.crt" ] || [ -e "$custom/$name.key" ]; }; then
        cert="$custom/$name.crt"
        key="$custom/$name.key"
        test -s "$cert" && test -s "$key" || exit 1
    fi
    install -d -m 0755 "/tls/$name"
    install -m 0644 "$cert" "/tls/$name/$name.crt"
    install -m 0644 /tls/trust/ca.crt "/tls/$name/ca.crt"
    install -m 0600 -o 65532 "$key" "/tls/$name/$name.key"
done
