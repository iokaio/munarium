#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
set -euo pipefail
archive="$RUNNER_TEMP/lens-crane.tar.gz"
curl -fsSL -o "$archive" 'https://github.com/google/go-containerregistry/releases/download/v0.21.2/go-containerregistry_Linux_x86_64.tar.gz'
echo '897e7c342db072ba76531246fc18fbf3e8e298688b6ecf98916770984b263866  '"$archive" | sha256sum -c -
tar -xzf "$archive" -C "$RUNNER_TEMP" crane
