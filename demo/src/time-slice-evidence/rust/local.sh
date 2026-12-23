#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
set -eu
exec python3 "$(dirname "$0")/../python/local.py" rust "${1:-test}" "${2:-demo-d-rust}" "${3:-18405}"
