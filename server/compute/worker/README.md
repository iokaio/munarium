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
unready and logs the readiness change. It retains the last usable files
and keeps established connections. Overlap trust roots while changing CAs.

A queue connection lasts at most 600 seconds. Server starts replacement
at 540 seconds. When the worker loads a changed certificate chain or trust
bundle, it refuses new Bind requests on the old connections immediately
and reports rotation on Control. Bound runs keep their original channel
for results and Cleanup. The worker closes those connections within
60 seconds of detecting the change, even if no replacement arrives.
Protocol 1 retains its 60 second lifetime.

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

A protocol 1 connection closes after 60 seconds, when its calls have ended. The client
then opens a new one under the rules above.

## Queue service (protocol 2)

Set both `COMPUTE_ENVIRONMENT` and `COMPUTE_QUEUE` to the installation and
queue names used by Server. Each is a nonempty UTF-8 string of at most
1,024 bytes without leading or trailing whitespace. The worker rejects
a partial pair or a mismatch on the authenticated connection. During the
transition, leaving both unset selects only the protocol 1 service. A
failed connection never changes protocols.

Set `COMPUTE_CONNECTIONS` to the number of established TLS connections
the worker can hold, including overlap during rotation. The default is 16.
For each additional connection reserve another descriptor and 2 MiB of
parent memory. Startup requires at least 96 descriptors plus the extra
connections and eight per run. A large run requires 47 seconds remaining.
Allow two connections per serving Server including rollout surge. Upgrade
Server first. Until a worker advertises the new lifetime, keep the larger
budget for short connections. Revert workers first on rollback. The Control
reply limit in bytes is the greater of 4,096 and 32 plus 18 times
`COMPUTE_CONNECTIONS`. Use the same limit on Server. For each byte above
4,096 the parent also reserves four bytes per queued reply on every
connection. Startup rejects a Membership exceeding the gRPC length field
or the available memory and descriptor budgets.
Watch `compute_connections_refused_total` for an exhausted budget.
The parent also allows 16 calls waiting for a first frame. Control requests
are limited to 4 KiB with a backlog of 32 replies per connection. The
worker checks liveness before listing an owner. Rotate connections early.
A new Bind needs more than 17 seconds left on a standard connection or
47 seconds for large. Bound calls stay on the original connection.

Each worker offers one ticket at a time for at most 750 ms. Capacity
precedes the offer. Only its designated peer looks up work. A reply
naming an owner permits that owner alone to bind the ticket once, on
its authenticated connection with its own nonce. A late answer cannot
change a newer ticket. No answer increases the lookup timeout from
100 ms to 200, 400 and finally 750 ms. Each retry gets a new ticket.
The worker excludes an unresponsive owner for one ticket, doubling on
further misses. Set positive `COMPUTE_EXCLUDE_TICKETS` (default 8) and
`COMPUTE_EXCLUDE_MS` (default 3000) to bound that exclusion. The first
bound reached ends it. The worker always keeps an eligible owner if
one is live. Binding resets that owner's penalty.

An empty lookup parks the worker. The selected owner may cancel its
claim with an empty reply before Bind without incurring a penalty or parking the worker. Demand during lookup leaves one wake
pending. A waiting owner also gets a fallback check after 100–250 ms.
When a large request has waited a second the worker may volunteer to
drain. Only a grant pauses standard offers. The worker asks for renewal
every 500 ms and resumes normal offers on expiry after 1.5 seconds, on
loss of the waiter or on a large admission.

Bind reserves the profile before Ready. Server has at most one second
to authorize and send Open. Evidence follows Admitted. After Open any
refusal ends this attempt. The worker holds the reservation through
upload, hashing, execution and confirmed cleanup. It sends Cleanup on
the original control connection with the ticket and generation, even
during rotation or shutdown while that stream remains usable. A lost
notification requires Server recovery. Withdrawing an offer never frees
a database reservation. On shutdown allow at least 48 seconds for drain.

Watch `compute_capacity_ready`, `compute_capacity_shrunk`,
`compute_memory_pressure`, `compute_slots_quarantined` and
`compute_draining` on the loopback listener. Pressure suspends offers.
An uncertain cleanup also makes the worker unready. Compare
`compute_reserved_bytes` and `compute_reserved_millicores` with
`compute_usable_bytes` and `compute_usable_millicores`. Usable amounts
already exclude the parent. `compute_reserved_runs` counts live
reservations and `compute_control_peers` counts connected owners.

## Run lifecycle

In protocol 1 a call must begin with Open within 5 seconds. Until then it holds no slot.
Admission checks the declared sizes before it accepts any other byte and
before anything runs. The answer names the limit:

| Declared in Open | Above | Refusal |
|---|---:|---|
| `table_bytes` | 33,554,432 | `evidence-not-computable`, limit `table_bytes` |
| `expected_rows` | 100,000 | `evidence-not-computable`, limit `rows` |
| `program_bytes` | 8,192 | `program-limit`, limit `program_bytes` |
| `output_bytes` | 32,768 | `program-limit`, limit `output` |

With [large tables](#large-tables) the first two numbers are those of the
profile in Open.

`program-limit` therefore does not always mean that a program ran. A refusal
carries no fuel, memory or row count.

In protocol 1 each of two slots covers upload, execution and cleanup. Clients wait for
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
shared mappings or file-backed read-only pages to the data segment. The engine
limits the address space (`RLIMIT_AS`) to 1 GiB. Children took up to 382 MiB of
it in the tests, and 938 MiB with large tables. The parent also samples the
resident high-water mark (`VmHWM`) plus the page tables (`VmPTE`) in procfs every
10 milliseconds and ends a child above 256 MiB. It checks this once more while a
child with a complete response waits to exit.
The reported peak is an observation. Budget the container separately
for both children, the parent and the two input buffers. Core dumps are
disabled. Linux must provide procfs, `close_range` and seccomp. The worker
refuses to start when `/proc/thread-self/children` is missing, that is, on a
kernel built without `CONFIG_PROC_CHILDREN`.

## Large tables

`COMPUTE_LARGE=enabled` adds a second profile, `large`. It is off by default,
and any value other than `enabled` or `disabled` stops the start. The worker
offers the profile in Welcome for protocol 2 or Describe for protocol 1. Without the setting it refuses an Open that
names it and runs nothing.

| | Standard | Large |
|---|---:|---:|
| Rows | 100,000 | 1,000,000 |
| `table_bytes` | 33,554,432 | 268,435,456 |
| Memory of the guest | 128 MiB | 512 MiB |
| `RLIMIT_DATA`, and resident peak with page tables, of the child | 256 MiB | 1 GiB |
| `RLIMIT_AS` of the child | 1 GiB | 2 GiB |
| Time for the child, including startup | 10 seconds | 30 seconds |
| Time for the request | 15 seconds | 45 seconds |
| Slots taken in protocol 1 | one of two | both |

The child starts with the name of its profile and prepares that guest, memory
and time before it reads any input. It ends if Open names another profile. In protocol 1 a
large run takes both slots in one step, so it starts only when nothing else
runs, and a run that comes during it is refused.

For large in protocol 2 allow at least 1,600 MiB and 1.25 cores.
For protocol 1 give the container at least 1536 MiB of memory. That covers the child, the table
that the parent holds and a margin. The worker reads the limit of its control
group and does not start below this amount, because the kernel would otherwise
end the whole worker during a run. Where no control group shows a limit, as
outside a container, it starts with a warning. Allow more than 45 seconds before
forcing termination.

On 1 January 2027 a worker container of 1536 MiB and one processor ran large
tables one after the other for ten minutes. The processor was a Threadripper PRO
5975WX under Docker on Windows. Server and PostgreSQL ran beside the worker, and
each run read the same table of 256 MiB and 1,000,000 rows from PostgreSQL. All
49 runs ended as expected:

| Program | Runs | Whole request, seconds (median, longest) |
|---|---:|---:|
| Group by one column | 10 | 8.0, 8.9 |
| Group, sort and count distinct values | 10 | 10.0, 10.4 |
| Endless loop, ends at the work limit | 10 | 13.9, 16.3 |
| Fills its memory, ends at the memory limit | 10 | 5.0, 5.1 |
| Slowest mix, ends at the work limit | 9 | 26.3, 27.4 |

The child reached 788 MiB. The container reached 1,037 MiB in samples taken every
few seconds. The memory of Server rose by at most 7 MiB during a run. Server was
a test build.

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

For protocol 1 give the container 1 GiB of memory and at least one processor. The memory
covers two children at their limit of 256 MiB each, two tables of 32 MiB held
by the parent, the parent itself and a margin. With less than one processor for
two slots, a program within every other limit can reach the 10 second limit.

The second command starts the image with these restrictions and amounts on a
network without a way out. It runs the worked example, a program that reaches
the work limit, one that reaches the memory limit, two tables of the largest
size at the same time and a table of 300 columns and 100,000 rows, while probes
run in the container. It then stops the container and expects a clean exit. It
then does the same with large tables: 1536 MiB, one table of the largest size, a
second caller that is refused, and a container of 1535 MiB that must not start.

The Server release builds, checks, signs and publishes this image together with
the Server image. See
[Releasing a Server image](../../docs/guides/releasing.md#the-code-mode-worker).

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

## Measuring capacity for protocol 2

Protocol 2 admits overlapping runs, including large ones, when the
following budgets permit. The direct child checks below isolate resource
use from TLS and upload costs. The service checks include both.

Use a dedicated Linux cgroup with a memory limit and a CPU quota. Reserve
that memory and CPU on the node too. A shared ancestor can take away time
or space without warning. For an unlimited dimension set a finite positive
`COMPUTE_MEMORY_BYTES` or `COMPUTE_CPU_MILLICORES`. A smaller value lowers
the operating budget. A value above the visible limit fails startup. Set
`COMPUTE_PARALLELISM` to lower the number of simultaneous runs. CPU periods
above 100 ms leave too little time for cleanup. Drain before lowering limits.
A live reduction sets `Snapshot.shrunk` and suspends admission until limits
are restored or the process restarts with its new budget.
Cgroup membership and mounts must stay stable. The worker reads visible
ancestors only. Check hidden ancestors on the host.

The estimate reserves 192 MiB for the parent plus 64 MiB for safety.
Keep that safety allowance free at admission. In addition to the hard
reservation, an offer needs space for the new run in every limiting
ancestor. The live check can discount inactive file cache only after
subtracting dirty, writeback, mapped, locked and shared pages. Full memory
stalls averaging at least one percent over the last ten seconds stop new offers where Linux reports them.

| Per run | Standard | Large |
| --- | ---: | ---: |
| Child data limit | 256 MiB | 1,024 MiB |
| One parent table buffer | 32 MiB | 256 MiB |
| Additional allowance | 32 MiB | 64 MiB |
| Total | 320 MiB | 1,344 MiB |

The estimate assumes the supplied engine and runtime. The supervisor
limits the main stack to 8 MiB and the child limits addresses to 1 or
2 GiB. At 4 KiB per page, dense leaf page tables for those address spaces
use 2 or 4 MiB. Sparse mappings can cost more. The child also maps the
fixed interpreter and shared executable. The allowance must cover private
read-only mappings, stacks, page tables, pipes, metadata and framing.
The parent allocates exactly the declared table length on the first chunk.
A fixed glibc mmap threshold of 128 KiB returns large buffers on release.
Neither a sampled peak nor the data limit bounds all kernel charges.
For a single run at a time set `COMPUTE_PARALLELISM=1`.

Reserve 250 millicores for the parent. Each child needs 500 millicores
by default, rising to 1,000 for **every** child whenever one is large.
Linux shares a single quota among busy processes. Raise the per-run amounts
with `COMPUTE_STANDARD_MILLICORES` and `COMPUTE_LARGE_MILLICORES` on a
slower machine. Keep the large amount at least as high as the standard one.
Also allow four process IDs and eight descriptors per run beyond the
parent allowance. A reservation survives cancellation until the owner
explicitly confirms cleanup. An abandoned reservation quarantines the
worker. Drain and replace that process.

Run the following from `server/compute` on Linux. Compile first. Run
the resulting test executable in a fresh container with the build path
mounted at the same location. Use one container per point so its peak
and limit events belong to that point.

```console
cargo test --locked -p worker --test room --no-run --release
cargo test --locked -p worker --test room --no-run --features test-engine
COMPUTE_MIX=ls <room-test-binary> --ignored --exact simultaneous --nocapture
<room-test-binary> --ignored --exact turnover --nocapture
```

Use `s` for standard and `l` for large. Try ss at 896 MiB and 1.25 cores,
ls and sl at 1,920 MiB and 2.25 cores, lls at 3,264 MiB and 3.25 cores,
and seven standard at 2,496 MiB and 3.75 cores. At 895 MiB ss must fail
before spawning. The debug stand-in holds each full parent buffer and
fills the child to within 20 MiB of its data limit. Release runs send
a full table to the real child and execute the full reads program to
its work limit. The check includes pipes and 10 ms sampling. The elapsed
limit is 80% of the profile time from spawn, after table preparation.
In mixed release runs the standard child is replaced until the large runs
end. Turnover checks 200 changing buffer sizes with two reservations at
once and requires less than 16 MiB of anonymous growth. Compare with
`default_allocator` in a fresh process. The debug-only `insufficient_memory`
control requires a dedicated 480 MiB cgroup and deliberately expects the
measurement to fail. Never run this control in a shared cgroup.
Read memory peak, limit events, OOM kills and CPU throttling in the
container's cgroup as well as the per-child measurements.

### Service measurements

On a Threadripper PRO 5975WX the release worker handled full uploads
over mutual TLS with one, two and four scripted Server connections.
Measured sets included one, two and seven standard runs, one large alone,
one large and one standard in both admission orders, two large with one
standard and one large with three standard. The standard runs were
replaced while a large run remained. The last set used a 2,560 MiB
worker budget and 4.25 cores. The enclosing 6 GiB cgroup also held
the test clients. These were local cgroup v1 runs. Larger sets are
calculated. Repeat with separate clients and the deployed cgroup limits
before relying on these amounts. The image test adds two simultaneous
standard uploads at 896 MiB and 1.25 cores on the hosted cgroup v2 runner.

The full reads program exhausts its work budget. It took about 22 to 24
of the 30 seconds available even alone in direct child measurements.
One earlier mixed measurement took 24.069 seconds, missing the 24 second
test margin. The slowest recorded successful program took 10.9 seconds.
At 20 to 27 percent lower processor speed, full reads can time out before
the work limit. The 30 seconds are fixed in the large profile. An operator
cannot increase that deadline. Reserve CPU on the node, raise the CPU
debits to reduce contention or lower `COMPUTE_PARALLELISM`. More quota
cannot speed up a single busy thread. Check large runs alone on the target
processor and keep large disabled if they need more time than it allows.

To measure a service set in an isolated Linux container with CPU and
memory limits, run from `server/compute` with enough memory for the
clients in addition to the worker. For example, use a 6 GiB container
with 2.25 cores for this case.

```console
COMPUTE_LINKS=2 COMPUTE_MIX=ls cargo test --locked --release -p worker --test queue -- --ignored --exact full_service --nocapture
```
