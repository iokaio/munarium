#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
cd "$(dirname "$0")"
action=${1:-test}
case "$action" in
  up|test) sh ../../tools/demo_preflight.sh time-slice-evidence default ;;
  down|clean) ;;
  *) echo 'Use up, test, down or clean.' >&2; exit 2 ;;
esac
case "$(uname -s)" in
  MINGW*|MSYS*|CYGWIN*) python_command=python ;;
  *) python_command=python3 ;;
esac
exec "$python_command" local.py "$action" "${2:-demo-c-local}" "${3:-18300}"
