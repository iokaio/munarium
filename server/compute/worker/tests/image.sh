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
    "$cargo" test --locked --manifest-path "$here/Cargo.toml" --test "${suite:-image}" -- \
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
    --memory "$memory" --memory-swap "$memory" --cpus "${cores:-1}" --pids-limit 64 --stop-timeout 60 \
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
# What the kernel counted for the running container. On cgroup version 2,
# Kubernetes by default ends the whole container when its memory runs out, not
# only the run. So that must never happen. Version 1 has no such files.
group() {
  local pid path
  pid=$(docker inspect -f '{{.State.Pid}}' "$name") || return 1
  [ "$pid" -gt 0 ] || return 1
  path=$(sed -n 's/^0:://p' "/proc/$pid/cgroup") || return 1
  [[ "$path" = /* && "$path" != / ]] || return 1
  echo "/sys/fs/cgroup$path"
}
memory_stayed_below() {
  local limit=$1 cgroup
  if [ "$version" != 2 ]; then
    echo "cgroup version $version: memory of the container not checked"
    return
  fi
  cgroup=$(group)
  echo "container peak $(cat "$cgroup/memory.peak") of $(cat "$cgroup/memory.max") bytes"
  if [ "$(cat "$cgroup/memory.max")" != "$limit" ] || ! grep -qx "oom_kill 0" "$cgroup/memory.events"; then
    cat "$cgroup/memory.events" >&2
    echo "the container must have $limit bytes and never reach them" >&2
    exit 1
  fi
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
  memory_stayed_below "$2"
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

version=$(docker info -f '{{.CgroupVersion}}')
echo "cgroup version $version"
if [ "$version" != 2 ] && [ "${CI:-}" = true ]; then
  echo "the hosted check needs cgroup version 2" >&2
  exit 1
fi

docker network create --internal "$name" >/dev/null
step write_certificates
test -s "$dir/tls.key"

# The amounts of values.yaml.
cores=2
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

step_with_probes example_limits_and_two_full_tables $((1 << 30))
docker rm "$name" >/dev/null

# Large tables, with the least memory that the chart accepts for them. A
# container with less must not start.
start 1599m -e COMPUTE_LARGE=enabled
state=$(timeout 60 docker wait "$name")
if [ "$state" != 1 ] || ! docker logs "$name" 2>&1 | grep -q "at least 1600 MiB"; then
  docker logs "$name" >&2
  echo "a small container must refuse large tables: exit $state" >&2
  exit 1
fi
docker rm "$name" >/dev/null
start 1600m -e COMPUTE_LARGE=enabled
until_ready
step_with_probes a_full_large_table_runs_alone $((1600 << 20))
docker rm "$name" >/dev/null

# In this named queue, two standard reservations consume exactly 896 MiB and 1.25 cores including the parent.
cores=1.25 start 896m -e COMPUTE_ENVIRONMENT=lab -e COMPUTE_QUEUE=red
until_ready
suite=queue step_with_probes queue_image $((896 << 20))
docker rm "$name" >/dev/null

# The kernel may kill just the child or the whole worker. Docker usually
# retains the latter result after the cgroup disappears. It can also report
# only exit 137, and then the count of the whole host still shows the kill.
# That count includes other processes, so it says nothing without the exit.
# A count that cannot be read is empty and shows nothing.
host_oom_kills() {
  sed -n 's/^oom_kill \([0-9][0-9]*\)$/\1/p' /proc/vmstat 2>/dev/null || true
}
control_oom() {
  local events=$1 before=$2 after state status killed code counted=false
  for _ in {1..20}; do
    if grep -qE '^oom_kill [1-9][0-9]*$' "$events" 2>/dev/null; then
      counted=true
    fi
    state=$(docker inspect -f '{{.State.Status}} {{.State.OOMKilled}} {{.State.ExitCode}}' "$name") || return 1
    read -r status killed code <<<"$state"
    case "$status" in
      running)
        if [ "$counted" = true ]; then
          echo "96 MiB control: memory.events recorded an OOM kill"
          return 0
        fi
        # Docker can still report running while processing a container exit.
        sleep 0.1
        ;;
      exited)
        if [ "$killed" = true ]; then
          echo "96 MiB control: Docker recorded an OOM kill"
          return 0
        fi
        after=$(host_oom_kills)
        if [ "$code" = 137 ] && [ -n "$before" ] && [ -n "$after" ] && [ "$after" -gt "$before" ]; then
          echo "96 MiB control: exit 137 and the host counted an OOM kill"
          return 0
        fi
        break
        ;;
      *) break ;;
    esac
  done
  echo "96 MiB control: $status, exit $code, OOMKilled $killed" >&2
  docker logs "$name" >&2
  return 1
}

# The control must fail for lack of memory.
if [ "$version" = 2 ]; then
  # The worker rejects 96 MiB at startup. Lower the limit only after
  # both transfers have reserved their memory and before sending bytes.
  start 1g
  until_ready
  cgroup=$(group)
  events="$cgroup/memory.events"
  grep -qx 'oom_kill 0' "$events"
  step_failed=false
  step memory_control >/dev/null 2>&1 &
  control=$!
  for _ in {1..600}; do
    if [ -f "$dir/admitted" ]; then break; fi
    kill -0 "$control" || break
    sleep 0.1
  done
  test -f "$dir/admitted"
  before=$(host_oom_kills)
  docker update --memory 96m --memory-swap 96m "$name" >/dev/null
  touch "$dir/send"
  wait "$control" || step_failed=true
  if ! control_oom "$events" "$before" || [ "$step_failed" != true ]; then
    echo "the memory check does not see a container that is too small" >&2
    exit 1
  fi
fi
echo "image check passed"
