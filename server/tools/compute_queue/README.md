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
python run.py idle --seconds 60
python run.py scale --servers 16 --workers 32 --depth 128 --cpus 4 --rate 300 --seconds 60 --warmup 10 --delay-ms 1
python run.py scale --servers 16 --workers 32 --depth 128 --cpus 4 --rate 300 --seconds 60 --warmup 10 --delay-ms 2
```

The driver seeds a waiting queue. It schedules new offers at a fixed
`--offer-rate`, by default 5% above the `--rate` target (315 offers per second
for 300 completions per second). The fixture's `--wait-ms` defaults to the
warm-up plus measurement duration plus 120 seconds, to keep even the last
seeded jobs eligible for the entire interval. This extended wait applies
only to scripted measurements.
Each worker uses a separate connection and waits the selected delay before
each prepared call. This models added request latency. The reported SQL
latencies exclude the injected delay. The cycle includes scheduling lag and
all calls through cleanup. The steady interval excludes warm-up and drain.
Inspect the per-second samples. Growth means the median pending count
in the final ten seconds exceeds the first ten seconds by more than one
cycle. A shorter run uses two disjoint half-windows. The receipt reports
actual added delay in milliseconds. Before warm-up the driver estimates
wakeup overhead from 16 samples and subtracts at most 0.5 ms from the
sleep request. The measured delay includes that overhead. The run is invalid when its median
misses the request by over 0.5 ms or p95 exceeds the request by over 1 ms.
A saturated driver, missing samples or a stop overrun of 100 ms also
invalidate the run. Use a host with sufficient timer precision and CPU.
A target run requires at least 300 completed cycles per second for at least
60 seconds after warm-up with 16 owners and one busy tenant, no growing
backlog or expired rows, and at least half the database CPU budget free.

The JSON receipt includes the SQL fingerprint, database cgroup CPU time per
completion, WAL and transaction counts, active wait samples and a first
resource estimate. CPU includes background work and the sampling command.
The separate idle run measures that baseline. Statement execution times
include waits. Treat the resource estimate as a hypothesis to check against
CPU, waits, scheduling lag and the effect of changing one resource at a time.

Use `--tenants even` for 16 tenants or `--tenants mixed` for half the offers
to one tenant and the rest shared among 15. Check the two-second peer spread.
Use `--depth 10000 --unfit` to put 1,000 wrong-profile and 1,000 unreachable
owner jobs at the front. Use `--snapshot --seconds 600` to hold an old
snapshot. Include failed cells and the measured limits in the report.
