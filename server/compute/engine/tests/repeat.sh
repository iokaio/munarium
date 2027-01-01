#!/bin/sh
# SPDX-License-Identifier: Apache-2.0
# Invoke inside a disposable container. Each trial checks the result digest or
# exact limit and full budget, and fails even if a child signals after output.
set -eu
case "$1" in
    repeat)
        for i in $(seq 1 100); do
            "$2" 'worked example'
            "$2" 'work: endless'
        done
        ;;
    stress)
        # Four concurrent processes need a larger *parent* cgroup. The same
        # per-child limits and syscall filter apply in both modes.
        seq 1 1000 | xargs -P 4 -n 1 sh -ec '"$1" "worked example"' sh "$2"
        ;;
    *) exit 2 ;;
esac
