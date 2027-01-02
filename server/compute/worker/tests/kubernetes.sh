#!/usr/bin/env bash
# SPDX-License-Identifier: Apache-2.0
# Run on the Linux node, or set CM4_NODE_CONTAINER for a local kind node.
# Set CM4_CONTEXT to an isolated single-node containerd cluster and provide a loaded image.
set -euo pipefail
if [[ ${1:-} == -h ]]; then
  echo 'CM4_CONTEXT=context [CM4_NODE_CONTAINER=kind-control-plane] bash worker/tests/kubernetes.sh repo:tag [all|seven|eight|large|mixed]'
  exit 0
fi
image=${1:?worker image with tag}
selected=${2:-all}
case $selected in all|seven|eight|large|mixed) ;; *) exit 2 ;; esac
[[ $image == *:* && $image != *@* ]] || { echo 'Use a locally loaded image tag'; exit 2; }
: "${CM4_CONTEXT:?select a disposable cluster context}"
here=$(cd -- "$(dirname -- "$0")" && pwd)
chart="$here/../../../deploy/helm/munarium"
kube=(kubectl --context "$CM4_CONTEXT")
node_command() {
  if [[ -n ${CM4_NODE_CONTAINER:-} ]]; then
    docker exec "$CM4_NODE_CONTAINER" "$@"
  else
    "$@"
  fi
}

version=$(node_command stat -fc %T /sys/fs/cgroup)
echo "node cgroup filesystem: $version"
[[ $version == cgroup2fs ]] || { echo 'The Kubernetes memory check requires cgroup version 2'; exit 1; }
cores=$(node_command nproc)
memory=$(node_command awk '/^MemAvailable:/ { print $2 }' /proc/meminfo)
echo "node CPUs=$cores available memory KiB=$memory"
[[ $cores =~ ^[0-9]+$ && $memory =~ ^[0-9]+$ ]] || exit 1

dir=$(mktemp -d)
namespace=cm4-$(basename "$dir" | tr -cd 'a-z0-9' | cut -c1-16)
owned=false
forward=
cleanup() {
  if [[ -n $forward ]]; then
    kill "$forward" 2>/dev/null || true
    wait "$forward" 2>/dev/null || true
  fi
  if $owned; then
    "${kube[@]}" delete namespace "$namespace" --wait=false
  fi
  rm -f "$dir"/{ca.crt,tls.crt,tls.key,server.crt,server.key,other.crt,other.key,port.log,test.log}
  rmdir "$dir"
}
trap cleanup EXIT

export COMPUTE_TEST_DIR=$dir
export CARGO_BUILD_JOBS=${CARGO_BUILD_JOBS:-2}
step() {
  cargo test --locked --release --manifest-path "$here/../Cargo.toml" --test image -- \
    --ignored --exact --nocapture "$1" 2>&1 | tee "$dir/test.log" || return $?
  grep -Fq 'test result: ok. 1 passed' "$dir/test.log"
}

step write_certificates
"${kube[@]}" create namespace "$namespace"
owned=true
"${kube[@]}" label namespace "$namespace" pod-security.kubernetes.io/enforce=restricted
ns=("${kube[@]}" -n "$namespace")
"${ns[@]}" create secret generic munarium-compute-tls \
  --from-file="$dir/ca.crt" --from-file="$dir/tls.crt" --from-file="$dir/tls.key"

pod_identity() {
  "${ns[@]}" get pod "$pod" -o jsonpath='{.metadata.uid} {.status.containerStatuses[0].containerID} {.status.containerStatuses[0].restartCount}'
}

observe() {
  local identity=$1 need=$2 cpu=$3 id count pid path limit peak events quota period
  read -r _ id count <<< "$identity"
  [[ $id == containerd://* && $count == 0 ]] || { echo "unexpected pod identity: $identity"; return 1; }
  pid=$(node_command crictl inspect "${id#containerd://}" | python3 -c 'import json,sys; print(json.load(sys.stdin)["info"]["pid"])')
  [[ $pid =~ ^[1-9][0-9]*$ ]] || return 1
  path=$(node_command awk -F: '$1 == "0" {print $3}' "/proc/$pid/cgroup")
  [[ $path == /*kubepods* && $path == *"${id#containerd://}"* ]] || {
    echo 'worker cgroup scope missing for this container ID'; return 1;
  }
  limit=$(node_command cat "/sys/fs/cgroup$path/memory.max")
  peak=$(node_command cat "/sys/fs/cgroup$path/memory.peak")
  events=$(node_command cat "/sys/fs/cgroup$path/memory.events")
  read -r quota period <<< "$(node_command cat "/sys/fs/cgroup$path/cpu.max")"
  printf 'worker %s CPU quota %s/%s, memory peak %s of %s bytes\n%s\n' "$id" "$quota" "$period" "$peak" "$limit" "$events"
  [[ $limit == "$((need * 1048576))" && $peak =~ ^[1-9][0-9]*$ ]]
  [[ $quota =~ ^[0-9]+$ && $period =~ ^[1-9][0-9]*$ ]]
  ((quota * 1000 == period * ${cpu%m}))
  grep -qx 'oom_kill 0' <<< "$events"
}

run_case() {
  local case_name=$1 mib=$2 cpu=$3 request=$4 large=$5 test=$6 state port test_code=0
  # Helm validates the whole chart. Apply only its worker resources.
  helm template cm4 "$chart" --namespace "$namespace" --show-only templates/compute.yaml \
    --set compute.enabled=true --set "compute.large=$large" \
    --set-string "image.repository=${image%:*}" \
    --set-string "compute.image.repository=${image%:*}" --set-string "compute.image.tag=${image##*:}" \
    --set-string compute.tls.serverName=server.test --set downloadDiskBytes=536870912 \
    --set-string "compute.resources.requests.memory=${mib}Mi" --set-string "compute.resources.limits.memory=${mib}Mi" \
    --set-string "compute.resources.requests.cpu=$request" --set-string "compute.resources.limits.cpu=$cpu" |
    "${ns[@]}" apply -f -
  "${ns[@]}" rollout status deployment/munarium-compute --timeout=180s
  pod=$("${ns[@]}" get pod -l app=munarium-compute -o jsonpath='{.items[0].metadata.name}')
  state=$(pod_identity)
  observe "$state" "$mib" "$cpu"
  "${ns[@]}" port-forward --address 127.0.0.1 "pod/$pod" :50052 > "$dir/port.log" 2>&1 &
  forward=$!
  for _ in {1..50}; do
    port=$(sed -n 's/^Forwarding from 127\.0\.0\.1:\([0-9]*\) -> 50052$/\1/p' "$dir/port.log")
    [[ -z $port ]] || break
    kill -0 "$forward"
    sleep .1
  done
  [[ -n $port ]]
  COMPUTE_TEST_ADDRESS="127.0.0.1:$port" step "$test" || test_code=$?
  [[ $(pod_identity) == "$state" ]] || { echo 'worker restarted or was replaced'; return 1; }
  observe "$state" "$mib" "$cpu"
  ((test_code == 0)) || return "$test_code"
  kill "$forward"
  wait "$forward" || true
  forward=
  "${ns[@]}" delete deployment munarium-compute --cascade=foreground --wait=true --timeout=120s
  echo "passed $case_name"
}

missing=0
for name in seven eight large mixed; do
  [[ $selected == all || $selected == "$name" ]] || continue
  case $name in
    # At 16 connections the parent reserves 256 MiB. A standard place
    # reserves 320 MiB, so 256 + 7 * 320 = 2496 MiB fits seven exactly.
    # 3750m less the 250m parent allowance likewise gives seven 500m places.
    seven) spec=($((256 + 7 * 320)) 3750m 2500m false kubernetes_seven_full_standard_tables); minimum_cores=4 ;;
    # Include headroom for the control plane on this single-node profile.
    eight) spec=(3072 4250m 4250m false kubernetes_eight_full_standard_tables); minimum_cores=6 ;;
    large) spec=(1600 2000m 2000m true a_full_large_table_runs_alone); minimum_cores=3 ;;
    mixed) spec=(2048 2250m 2250m true kubernetes_large_beside_standard); minimum_cores=4 ;;
  esac
  if ((cores < minimum_cores || memory < (spec[0] + 2048) * 1024)); then
    echo "missing $name: need at least $minimum_cores CPUs and $((spec[0] + 2048)) MiB available; run this unchanged case on a larger native node"
    missing=1
  else
    run_case "$name" "${spec[@]}"
  fi
done
exit "$missing"
