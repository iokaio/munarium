#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
exec python3 "$(dirname "$0")/local.py" python "${1:-test}" "${2:-demo-d-python}" "${3:-18400}"
