<!-- SPDX-License-Identifier: Apache-2.0 -->
# Compute worker

Run this Linux service only with the matching Server version. It accepts
the private Compute protocol on `COMPUTE_BIND` (default `0.0.0.0:50052`).
Set `COMPUTE_CA_FILE` to the PEM trust bundle for the client, and
`COMPUTE_CERT_FILE` and `COMPUTE_KEY_FILE` to the worker certificate
chain and private key. Set `COMPUTE_SERVER_NAME` to an exact DNS name in
the Server client certificate. A wildcard alone does not match. The worker
does not start without that name, and it refuses every other certificate,
also one that the same CA issued to another service.

Replace the files together. The service reloads them every two seconds
for new connections. An unreadable or mismatched pair makes the service
unready while it retains the last usable configuration. Existing calls
continue on their original connection. Overlap the old and new trust
roots while changing CAs.

The unauthenticated operations listener defaults to `127.0.0.1:9091`.
Keep `COMPUTE_OPS` on loopback. The commands `worker live` and
`worker ready` query `/live` and `/ready`. The `/metrics` endpoint
reports capacity, outcomes and the last failure codes.
At startup the worker first hashes its own executable, and `/ready` answers only
after that. Send Server to a worker only once it is ready.
A busy service remains ready and refuses excess work immediately.

## Connections before the certificate is checked

Anyone who reaches the port can open a connection and send nothing. The
worker keeps at most 64 unfinished handshakes, each for at most 3 seconds.
When all places are taken, a new connection replaces the oldest unfinished
one. That one has had at least 50 milliseconds, so a caller who answers at
once can finish. Up to 1,024 more connections wait in the listen queue. A
caller that was replaced must connect again. A connection whose certificate
was accepted is never closed to make room.

Measured with 500 silent connections: a caller always got in up to a round trip
of 40 milliseconds, and almost never at 60. Without the 50 milliseconds above it
never got in from 10 on. With up to 1,000 silent connections and a short round
trip, Server always got in within 2 seconds. From 1,080 on it can fail.

The tests hold 500 connections open and renew each one as soon as it ends.
A new connection of Server then gets through within its limit of 2 seconds,
and the worker needs at most 80 more descriptors and 32 MiB more memory.

These limits do not replace a closed network:

- A caller who reaches the port can still use up the network, or open more
  connections than the listen queue holds. The kernel then drops new ones,
  also those of Server. Let only Server reach the port. That is the first
  protection: a NetworkPolicy in Kubernetes, or a private Docker network to
  which nothing else belongs.
- A call that never sends Open holds one of 16 places for up to 5 seconds.
  Only the holder of Server's client certificate can make such a call.

A connection closes after 60 seconds, when its calls have ended. The client
then opens a new one under the rules above.

## Run lifecycle

A call must begin with Open within 5 seconds. Until then it holds no slot.
Admission checks the declared sizes before it accepts any other byte and
before anything runs. The answer names the limit:

| Declared in Open | Above | Refusal |
|---|---:|---|
| `table_bytes` | 33,554,432 | `evidence-not-computable`, limit `table_bytes` |
| `expected_rows` | 100,000 | `evidence-not-computable`, limit `rows` |
| `program_bytes` | 8,192 | `program-limit`, limit `program_bytes` |
| `output_bytes` | 32,768 | `program-limit`, limit `output` |

`program-limit` therefore does not always mean that a program ran. A refusal
carries no fuel, memory or row count.

Each of two slots covers upload, execution and cleanup. Clients wait for
admission before sending program and table chunks, then half-close the
request stream. The worker checks both lengths and digests before it
starts a fresh process. No run uses a temporary file. Only the parent
loads TLS keys. The child has an empty environment and communicates
through pipes. It prepares the engine before reading any input.

The 15 second request budget includes a maximum of 10 seconds for the
child, including startup. A disconnect cancels the run. On SIGTERM or
SIGINT the worker stops admitting runs and drains existing calls within
their budgets. Allow more than 15 seconds before forcing termination.
The parent kills the process group and confirms cleanup before returning
a result. If cleanup cannot be confirmed, it withholds the result, keeps
the slot unavailable and reports unready until cleanup succeeds. It logs
one warning when it withholds a slot and one line when the slot returns.

As process 1 of a container the worker also inherits processes it did not
start, for example one left by a debugging session. The next cleanup ends
and reaps such a process. The run that meets it returns no result, and its
slot returns as soon as the process is gone. A process that the worker may
not signal, because it belongs to another user, holds the slot until it ends.

Linux enforces a hard 256 MiB data segment limit (`RLIMIT_DATA`) for
each child. This covers heap and private writable data mappings. The
worker also sets a stack limit of 8 MiB and sets the soft and hard limits
equal, preserving stricter inherited limits. These limits do not charge
shared mappings or file-backed read-only pages to the data segment. The
parent also samples the resident high-water mark (`VmHWM`) in procfs
and checks it while a child with a complete response waits to exit.
The reported peak is an observation. Budget the container separately
for both children, the parent and the two input buffers. Core dumps are
disabled. Linux must provide procfs, `close_range` and seccomp. The worker
refuses to start when `/proc/thread-self/children` is missing, that is, on a
kernel built without `CONFIG_PROC_CHILDREN`.

## Container image

`server/compute/Dockerfile` builds the worker for Linux on glibc. Build it from
`server/`, because the worker shares the private protocol and the CSV reader
with Server:

```sh
docker build -f compute/Dockerfile -t munarium-compute-worker .
compute/worker/tests/image.sh munarium-compute-worker
```

The image holds `/worker` on a distroless Debian 12 base: no shell, no package
manager, user 65532. The base has glibc but no OpenSSL, because the worker's TLS
is rustls. The worker also needs `libgcc_s.so.1`. The build copies it from a
second pinned distroless image as two whole Debian packages, `libgcc-s1` and
`gcc-12-base`, with their package records, so that a vulnerability scan and the
software bill of materials list them.

The image needs no writable path, so run it with a read-only root file system,
without capabilities and without privilege escalation. It writes no file. Its
licenses are in `/usr/share/licenses/munarium`, those of the Debian packages in
`/usr/share/doc`.

Give the container 1 GiB of memory and at least one processor. The memory
covers two children at their limit of 256 MiB each, two tables of 32 MiB held
by the parent, the parent itself and a margin. With less than one processor for
two slots, a program within every other limit can reach the 10 second limit.

The second command starts the image with these restrictions and amounts on a
network without a way out. It runs the worked example, a program that reaches
the work limit, one that reaches the memory limit, two tables of the largest
size at the same time and a table of 300 columns and 100,000 rows, while probes
run in the container. It then stops the container and expects a clean exit.

AMD64 is tested. ARM64 is not offered yet: the Dockerfile accepts it, but no
ARM64 image has been built or run.

With `--sbom` the software bill of materials lists every package of
`compute/Cargo.lock`, of the base image and of libgcc. It does not list the C
sources in the guest, QuickJS-ng and the WASI C library. They are named with their
versions in [the guest notices](../guest/THIRD-PARTY-NOTICES.txt), which the
image also contains.

## Local verification

From `server/compute` on Linux run

```sh
cargo test --locked --release -p worker --test real
cargo test --locked -p worker --features test-engine
```

The first command uses the embedded engine for the worked example, the
memory limit, 100 mixed runs, two tables of the largest size at the same
time, an engine that a signal ends and a worker that is killed during a run.
Without `--release` it leaves out the two largest tables, whose time limit
holds for optimized code.
The second uses a debug-only stand-in to exercise process failures,
cancellation, limits, certificate replacement and 1,000 mixed runs.
Both build `target/debug/worker` or `target/release/worker`. Do not run two
commands on one target directory at once, because one replaces the worker
that the other tests.
Both suites use temporary certificate pairs and loopback sockets.
