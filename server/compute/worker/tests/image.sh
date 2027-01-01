#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Checks a built worker image under the limits of the Helm chart:
#
#   docker build -f compute/Dockerfile -t munarium-compute-worker .   (in server/)
#   compute/worker/tests/image.sh munarium-compute-worker
#
# It needs Docker and Cargo on Linux. CARGO may name another command that runs
# Cargo with the same arguments, and DIR an existing empty directory that
# Docker can mount. The container gets a network without a way out.
set -euo pipefail
image=$1
here=$(cd "$(dirname "$0")/.." && pwd)
name=compute-image-test-$$
dir=${DIR:-$(mktemp -d)}
# The worker's user must read the test certificates.
chmod 755 "$dir"
cargo=${CARGO:-cargo}

clean() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker network rm "$name" >/dev/null 2>&1 || true
}
trap clean EXIT
step() {
  local out
  out=$(COMPUTE_TEST_DIR=$dir COMPUTE_TEST_ADDRESS=${address:-} COMPUTE_TEST_NETWORK=$name \
    "$cargo" test --locked --manifest-path "$here/Cargo.toml" --test image -- \
    --ignored --exact --nocapture "$1" 2>&1) || {
    echo "$out" >&2
    return 1
  }
  echo "$out"
  # Cargo also succeeds when no test has this name.
  grep -q "test result: ok. 1 passed" <<<"$out"
}

# The same restrictions as templates/compute.yaml.
start() {
  local memory=$1
  shift
  docker run -d --name "$name" --network "$name" \
    --read-only --cap-drop ALL --security-opt no-new-privileges \
    --memory "$memory" --memory-swap "$memory" --cpus 1 --pids-limit 64 --stop-timeout 60 \
    -v "$dir:/tls:ro" \
    -e COMPUTE_CA_FILE=/tls/ca.crt -e COMPUTE_CERT_FILE=/tls/tls.crt \
    -e COMPUTE_KEY_FILE=/tls/tls.key -e COMPUTE_SERVER_NAME=server.test \
    "$@" "$image" >/dev/null
}
until_ready() {
  for _ in $(seq 60); do
    docker exec "$name" /worker ready && break
    sleep 0.5
  done
  docker exec "$name" /worker ready || {
    docker logs "$name" >&2
    exit 1
  }
  address=$(docker inspect -f '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}' "$name"):50052
}
# Kubernetes starts a process in the container for each probe. Do the same
# while programs run: it must not disturb the cleanup of a run.
step_with_probes() {
  (while docker exec "$name" /worker live 2>/dev/null; do :; done) &
  local probes=$!
  step "$1"
  docker exec "$name" /worker ready
  # The loop ends with the first probe that fails.
  kill -0 "$probes" || {
    echo "a live probe failed while programs ran" >&2
    exit 1
  }
  docker stop "$name" >/dev/null
  wait "$probes" || true
  local state logs
  state=$(docker inspect -f '{{.State.ExitCode}} {{.State.OOMKilled}}' "$name")
  logs=$(docker logs "$name" 2>&1)
  echo "$logs"
  if [ "$state" != "0 false" ] || grep -q -e withheld -e stopped <<<"$logs"; then
    echo "the worker did not stay healthy: exit and OOM $state" >&2
    exit 1
  fi
}

docker network create --internal "$name" >/dev/null
step write_certificates
test -s "$dir/tls.key"

# The amounts of values.yaml.
start 1g
until_ready
docker exec "$name" /worker live

test "$(docker image inspect -f '{{.Config.User}}' "$image")" = 65532:65532
for shell in /bin/sh /bin/bash /busybox/sh; do
  if docker exec "$name" "$shell" -c true 2>/dev/null; then
    echo "the image contains $shell" >&2
    exit 1
  fi
done

step_with_probes example_limits_and_two_full_tables
docker rm "$name" >/dev/null

# Large tables, with the least memory that the chart accepts for them. A
# container with less must not start.
start 1535m -e COMPUTE_LARGE=enabled
state=$(timeout 60 docker wait "$name")
if [ "$state" != 1 ] || ! docker logs "$name" 2>&1 | grep -q "at least 1536 MiB"; then
  docker logs "$name" >&2
  echo "a small container must refuse large tables: exit $state" >&2
  exit 1
fi
docker rm "$name" >/dev/null
start 1536m -e COMPUTE_LARGE=enabled
until_ready
step_with_probes a_full_large_table_runs_alone
echo "image check passed"
