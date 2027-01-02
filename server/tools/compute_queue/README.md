<!-- SPDX-License-Identifier: Apache-2.0 -->
# Measuring the shared compute queue

Run from `server/tools/compute_queue` with Python 3.11 or later and
`asyncpg` (tested with 0.30.0). Use disposable local systems with fictional
data only. Keep test credentials out of arguments, logs and saved receipts.

## One joined call

Use [the Code Mode setup](../../docs/ops/code-mode.md) with a fresh database,
one Server, one worker running the real engine, PostgreSQL originals and
the standard profile. Match the environment, queue, connection count and
mTLS identities. Allow at least twice the maximum table size for download
staging. Enable MCP, the evidence set and the tenant compute switch.
Wait for automatic queue registration and a connected worker.

After migrations and before the call, install `observer.sql` once as the
owner of this disposable database. It adds triggers to the queue tables.
A temporary probe first checks detection of a harmless marker in text and
binary form. The triggers retain only invocation identifiers, states and
counts of whole text or
binary values matching the synthetic program digest. Use a separate reader
with SELECT on the queue and audit tables and `trial_seen`. Give the client
loopback forwards and these environment variables.

| Variables | Value |
| --- | --- |
| `CQ_CA`, `CQ_HTTPS_PORT` | CA file and local HTTPS port. The Server certificate must cover localhost. |
| `CQ_PG_PORT`, `CQ_DATABASE`, `CQ_READER`, `CQ_READER_PASSWORD` | Local PostgreSQL port, database and read-only test identity |
| `CQ_ENVIRONMENT`, `CQ_QUEUE`, `CQ_TENANT` | Registered environment and queue, and the enabled tenant |
| `CQ_SEALER` | Test credential authorized to seal evidence for this tenant |
| `CQ_CALLER` | Server-issued capability with the evidence set and mcp, evidence_read and evidence_code scopes |

Run `python check_live.py` once. It seals a fictional table, checks the
description and submits one run without retries. Require a correct derived
result, a new worker ticket, observed queue transitions, one completion,
one matching program audit record and removal of the run. It also searches
remaining queue columns for the program as text or hex. These probes cover
this program and these representations. They cannot prove the absence of
all encoded content. Destroy the disposable deployment including its database
and identities after the check. Keep only the redacted counts and digests.

## Scripted calls

Use Docker with Linux containers and a local copy of
`pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b`.
Each invocation creates one private 2 GiB database with durable commits and
a random loopback port (use `--prefix` to label containers), applies the checkout's migrations and fixture, and
removes the container and anonymous volume on exit. The driver checks real
PostgreSQL queue functions. Python scripts model the Server and worker,
counting sends, receives, child starts and releases outside the database.

```console
python run.py smoke --servers 2 --workers 2 --cpus 2
python run.py smoke --servers 2 --workers 2 --cpus 2 --control duplicate-start
python run.py failures
python run.py containment
```

The control must exit nonzero with `duplicate start`. Also available are
`early-send` and `stale-release`. The failure cases include lost transaction
acknowledgments, deadlines, competing tickets, interrupted transfers, owner
and child loss and missing cleanup. Containment checks include owner,
generation and worker identity, readiness, profile fit, revocation and
place accounting. Scripted checks cannot establish real child isolation,
transport behavior or the Server's authorization decisions. Verify these
separately on the joined build.

## Scale

```console
python run.py rounds
python run.py idle --seconds 60
python run.py scale --servers 16 --workers 32 --processes 4 --places 8 --depth 128 --cpus 4 --rate 150 --seconds 120 --warmup 10 --delay-ms 1
python run.py scale --servers 16 --workers 32 --processes 4 --places 8 --depth 128 --cpus 4 --rate 300 --seconds 120 --warmup 10 --delay-ms 1
python run.py scale --servers 16 --workers 32 --processes 4 --places 8 --depth 128 --cpus 4 --rate 300 --seconds 120 --warmup 10 --delay-ms 2
```

The driver seeds a waiting queue. It schedules new offers at a fixed
`--offer-rate`, by default 5% above the `--rate` target (315 offers per second
for 300 completions per second). The fixture's `--wait-ms` defaults to the
warm-up plus measurement duration plus 120 seconds, to keep even the last
seeded jobs eligible for the entire interval. This extended wait applies
only to scripted measurements.

Use `--processes` to divide the workers, connected Servers, prepared
connections and offer schedule among independent Python processes (default
one). Each needs at least one worker and one connected Server. All workers
can select jobs from all connected Servers. The parent waits for every pool
to be ready and sends a common monotonic start time. It samples the database
and reconstructs the backlog at each sample time from the combined offer,
dequeue, reservation and cleanup timestamps. It checks the combined event
order and matches the completed and waiting job IDs and tenants to PostgreSQL.
Fairness and percentiles use raw observations from all processes.

Before creating a database, the driver requires enough places for 1.5 times
the offered rate multiplied by the expected time in a place, rounded up,
both overall and for each process. Use `--expected-ms` to set that estimate.
The default is 61 ms at 1 ms delay, adjusted by eight times the difference
from 1 ms for the eight calls. At 315 offers/s and 61 ms this requires
29 places overall and at least 15 per process with two processes.

Each simulated worker serves up to `--places` cycles concurrently (default 8).
A place stays occupied from dequeue through confirmed cleanup. Reservations
for one worker follow ticket order. Other steps can overlap. Each step waits
the selected delay before borrowing a prepared connection for one call.
The pool size is the smaller of total places and the larger of 32 and the
worker count. Each scale process also has one connection reserved for claims,
so waiting readies cannot use it. This gives 32 general connections and four
claim connections in the example. `claim_pool_wait` measures the separate
wait. This simulates the isolation with one claim connection per process.
Idle mode keeps one connection and one empty lookup per worker.

A cycle without retries makes eight SQL calls. Targets of 150 and 300 runs/s
correspond to 1,200 and 2,400 calls/s. The receipt counts confirmed cleanups
in `runs_per_second` and all call replies, including recovery and retries, in
`sql_calls_per_second`. Work spanning the timing boundaries can make these
rates differ slightly from an exact factor of eight. The receipt shows each
worker's peak occupancy including warm-up and drain. Fairness counts the
tenant of the head actually completed at cleanup, including seeded heads.

If a claim returns no job, the same statement records the row state,
selected and asking owners, worker, ticket and time past the deadline.
For an uncapped two-second claim the database clock gives the exact
elapsed time from reservation. The receipt also gives the time from
the start of the reserve statement, including any lock wait. An early
miss, missing row, unexpected owner, state or shortened lease stops the
run. Only an expired matching claim can return to waiting through the
guarded return used by queue recovery. The worker takes a new ticket
without a new admission or a second start of the expired job.

Inspect `empty_claims` and `longest_lost_claim_ms`. Fewer than one claim
per thousand completed cycles may be lost, both during measurement and
over the entire trial. Each recovered job must complete exactly once.
All other admissions must either complete exactly once or be among the
original depth of jobs left waiting. The driver checks their IDs and
tenants against database records after draining all offers.

In each sample, `free_places` counts tasks waiting for another offer.
`unreserved_places` counts places without a confirmed reservation. It also
includes tasks preparing, enqueueing, marking a job ready or waiting for
a ticket. Unsent offers usually occupy all available tasks immediately.
Use the latency percentiles to investigate a growing backlog. SQL steps
measure the queue and database round trip. `pool_wait` measures waiting
for a driver connection. `ticket_wait` measures waiting for the worker's
turn to reserve. Occupancy alone cannot establish the cause.

SQL latencies exclude the injected delay and pool wait. The cycle includes
scheduling lag and all calls through cleanup. The steady interval excludes warm-up and drain.
Inspect the per-second samples. Growth means the median pending count
in the final 30 seconds exceeds the first 30 seconds by more than one
cycle. A shorter run uses two disjoint half-windows. The receipt reports
the measured added delay in milliseconds. Each call waits the full
requested interval before acquiring a connection. This delay includes
timer dispatch and wakeup. Both the fifth percentile and median must
reach the requested interval, overall and for each driver process.
Longer delays are allowed. Report the measured median and p95 from
`latency_ms.added_delay` with every rate. The requested interval is a
lower bound. See `process_delay_ms` for the individual drivers.
A run is invalid if any
process uses more than 0.7 of one CPU core, misses a timing boundary by
100 ms or more, or the parent misses a sample. The CPU seconds, CPU cores
and boundary lag arrays list the parent first, followed by the drivers in
process order. The delay arrays cover only the drivers. Use a host with
sufficient timer precision and CPU.
A target run requires at least 300 completed cycles per second for at least
120 seconds after warm-up with 16 owners and one busy tenant, no growing
backlog or expired rows, and at least half the database CPU budget free.

Use `--pause` with a scale run of at least 120 seconds to freeze only the
private trial database for one second at second 45. The driver timestamps
the backlog independently of database queries. It compares pending work
every 10 ms after the resume request with the median of the preceding
30 one-second observations before the pause. Recovery must take at most
ten seconds and there must be no lost claims. The receipt includes the
request and confirmation times of both Docker operations, the largest
one-second pending sample and every failed criterion. A database pause
affects all steps together. It does not isolate the cost of flushing WAL.

The `rounds` trial applies 0179 with an old readiness transaction open.
It checks grants, the search path, a tie ordered by sequence, concurrent
allocation through both entry points, disconnection before commit and
the claim order across a gap. It times one readiness statement from
another connection while one transaction holds 300 and then 500 turns.

The JSON receipt includes the SQL fingerprint, database cgroup CPU time per
completion, WAL and transaction counts, active wait samples and a first
resource estimate. CPU includes background work and the sampling command.
The separate idle run measures that baseline.
For scale trials, compare the sampled step and wait event counts in
`waits_by_second` with cumulative checkpoint, autovacuum and WAL counters
in `storage_by_second`. Database samples can be absent during a stall.
The independent pending samples still have to cover every second. Statement execution times
include waits. Treat the resource estimate as a hypothesis to check against
CPU, waits, scheduling lag and the effect of changing one resource at a time.

Use `--tenants even` for 16 tenants or `--tenants mixed` for half the offers
to one tenant and the rest shared among 15. Check the two-second peer spread.
Use `--depth 10000 --unfit` to put 1,000 wrong-profile and 1,000 unreachable
owner jobs at the front. Use `--snapshot --seconds 600` to hold an old
snapshot. Include failed cells and the measured limits in the report.
