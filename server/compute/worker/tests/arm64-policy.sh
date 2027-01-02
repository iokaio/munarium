#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Run the existing process-policy cases on a native ARM64 Linux runner.
set -euo pipefail
if [[ ${1:-} == -h ]]; then
  echo 'bash worker/tests/arm64-policy.sh (native ARM64 Linux)'
  exit 0
fi
arch=$(uname -m)
echo "system-call policy runner: $(uname -s) $arch"
[[ $(uname -s) == Linux && $arch == aarch64 ]]
here=$(cd -- "$(dirname -- "$0")" && pwd)
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
receipt=$(mktemp)
trap 'rm -f "$receipt"' EXIT
check() {
  cargo test --locked --release --manifest-path "$here/../../Cargo.toml" \
    -p engine --test trial -- "$1" 2>&1 | tee "$receipt"
  grep -Fq "$2" "$receipt"
}
check 'worked example' 'worked example exit status: 0 '
check 'large worked example' 'large worked example exit status: 0 '
check policy-failures 'native policy failure cases passed'
