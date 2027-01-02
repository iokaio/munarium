# Running munarium-server as a cluster (N instances, one PostgreSQL)

For Server 1.3, upgrade and drain every reader, writer and worker before relying
on guarded commands, source denial, governance profiles or new provider controls.
The older binaries do not enforce these policies even where the schema remains
readable. Follow the [1.3 upgrade guide](../guides/server-1.3.md); a historical
same-version cluster test is not qualification of a mixed-version upgrade.

Use [Measuring performance](../guides/measuring-performance.md) to establish
capacity, identify shared bottlenecks and verify the benefit of adding instances.

Since 2026-08-17 the server is correct to run as N identical instances
sharing one PostgreSQL database. This page is the operator's contract: what
is shared, what stays per-instance, how to run it, the pool math, and the
two manual procedures. The black-box proof is the cluster conformance tier
(`test.ps1 -Cluster`: two live instances, one database, five scenarios —
all green on 2026-08-17).

Scalability posture, stated honestly: this makes scale-OUT *correct*, not
yet *fast*. Many Servers can share fewer database sessions
[through PgBouncer](connection-pooler.md). Direct fact reads and word
candidates can also use a [physical standby](../guides/replica-reads.md).
Scale-UP works today: raise `MUNARIUM_DB_MAX_CONNS`
and `MUNARIUM_MAX_CONCURRENCY` on a bigger box.

## What is shared (in PostgreSQL — correct across instances by construction)

| Concern | Mechanism |
|---|---|
| Ledger seq allocation | `lineage_heads` row lock (`SELECT … FOR UPDATE`) — the cross-process mutex; stale `expected_head` still 409s |
| Idempotency | `idempotency_keys` table; a replay via ANY instance returns the recorded response |
| Removal of old records | `cleanup_turns` gives each kind of record to one instance at a time. It removes idempotency records, completed command receipts, [MCP operation keys](mcp.md) a day after their expiry and, with `MUNARIUM_IDENTITY_RETENTION_DAYS`, [identity records](../guides/application-credentials.md#keep-tokens-and-their-history-for-a-limited-time) in batches of 1,000, and waits four times as long as each batch took. With `MUNARIUM_SESSION_IDLE_TTL_SECS` it also sets idle sessions to `expired`, in one statement. Another instance continues after five minutes if that one is lost |
| Shapes / provider configs / per-call token budgets | persisted tables + per-instance registry caches that re-read after `MUNARIUM_REGISTRY_TTL_SECS` (default 15s; see staleness contract below). The token budgets (`POST /v1/max-tokens`, 2026-09-02, one JSONB row per tenant) follow exactly the provider-config pattern: the instance that took the write answers it immediately, the others within the TTL |
| Sessions, runbook runs/steps | plain tables |
| Collection vocabularies (1.2) | tenant defaults, revisions and generation leases in PostgreSQL; `vocabulary_tenant_turns` gives each due tenant to one instance, for at most five minutes without renewal; workers use a five-minute lease and revision/source checks before publishing |
| Publication governance (1.2.1) | append-only `collection_governance` snapshots; an advisory transaction lock serializes revision-checked writes; queries re-read governance and vocabulary revisions before returning |
| Runbook execution | at most ONE instance executes a given run: a [lease](#diagnosing-a-crash-orphaned-run) on its `runbook_runs` row, renewed every five seconds. Every write for the run checks the lease in its own transaction. The loser answers 409 `run-locked` |
| Document bytes | whatever `MUNARIUM_SOURCE_STORE` names — `pg`, `az`, `s3`, `gcs` are shared; `file` only on a shared mount (the server warns); `mem` is refused in cluster mode |
| Interaction audit | every instance writes its own rows, stamped with its `instance_id`; the reports API and `/admin` dashboards aggregate across all of them |
| Provider rpm and tpm limits | one row for each provider configuration in `provider_rate_windows`, counted in one statement before each call; see [provider limits](#provider-limits) |
| Daily token budgets | one row for each tenant, configuration, tier and UTC day in `token_budget_days`; a reservation checks it and is recorded in one call under a transaction lock |
| Forms of the administration console | one form key for each database, so a form from one instance is accepted by every other one |
| `ledger_events` partitions | every instance runs the daily ensure-partitions sweep under `pg_advisory_xact_lock('munarium:partition-ddl')` — concurrent sweeps serialize |

## What stays per-instance (and why that is fine — or approximately fine)

- **Registry caches** (shapes, provider configs): pure caches over the
  tables. Staleness contract: a shape or config applied on instance A is
  visible on B within `MUNARIUM_REGISTRY_TTL_SECS` (shapes are immutable per
  ref, so this is a missing-entry delay, never a wrong entry). `0` restores
  the load-once behavior — do not use it with more than one instance.
- **Embedding cache**: per-process; N instances just means N cold caches.
- **Load-shed ceilings** (`MUNARIUM_MAX_CONCURRENCY`): per instance per plane,
  which is what you want — shed reflects each instance's own capacity. The
  opt-in control reserve and heavy bound ([admission classes](admission.md))
  are per instance per plane too.
- **`/metrics`**: per instance; give each instance its own scrape target
  and let the scraper label `instance`. Cross-instance truth lives in the
  `/v1/reports/*` views, which read the shared tables. The
  [diagnostics below](#replica-pool-and-queue-diagnostics) cover replica
  identity, pools and the build queue.

### Provider limits

All instances count the calls and estimated tokens of a provider configuration
together, so its `rpm` and `tpm` hold for any number of instances, and
instances can start and stop at any time. `MUNARIUM_REPLICA_COUNT` has no part
in it. A window lasts 60 seconds by the clock of the database and starts with
the first call after the previous one has ended.

- A call is counted before it is made, with its estimated tokens, and stays
  counted if it fails. Repeated attempts inside one call are not counted again.
  An embedding that comes from the cache is counted. A refused call is not.
- A changed limit applies at once on the instance that took the change and on
  the others within `MUNARIUM_REGISTRY_TTL_SECS`. Until then they compare the
  same count with the earlier limit. A change does not clear the count.
- Each call with such a limit adds one short statement to PostgreSQL. If the
  database does not answer, the call is refused.
- PostgreSQL confirms the count before it is on disk. After a crash of
  PostgreSQL the last moments of counting can be missing, and the limit can be
  exceeded once by that much. Token budgets and monetary caps are on disk
  before a call starts.
- Instances from before 1.7.0 still count in their own memory. While they run
  beside newer ones, more than the limit can pass: up to one share of each
  earlier instance on top of it.

## How to run it

Every instance gets identical configuration except `MUNARIUM_INSTANCE_ID`
(defaults to `HOSTNAME`, which Kubernetes and compose set uniquely), plus:

```
MUNARIUM_STORE=postgres            # cluster mode refuses the memory store
MUNARIUM_SOURCE_STORE=pg|az|s3|gcs # shared bytes (file only on a shared mount)
MUNARIUM_REPLICA_COUNT=<N>         # arms validation of shared stores
MUNARIUM_DATABASE_URL=<same for all>
```

`MUNARIUM_REPLICA_COUNT > 1` fails closed at startup on a per-process store
(memory ledger or mem source store) — a cluster of private worlds shares
nothing and the config error says so.

**Local demo** (round-robin Envoy over two instances, one postgres):

```
$env:MUNARIUM_REPLICA_COUNT = '2'
docker compose --profile cluster up
# gateway on :8443 round-robins REST and gRPC across compose-a / compose-b
```

**On Kubernetes** the Helm chart renders `MUNARIUM_REPLICA_COUNT` as the most
Server processes that may run: `replicas`, or the maximum of the autoscaler,
plus the builders. It can also create an autoscaler, a disruption budget and a
spread over nodes for the serving pods. See the chart's sections on the
[replica count](../../deploy/helm/munarium/README.md#replica-count-and-provider-limits)
and on [more serving pods](../../deploy/helm/munarium/README.md#more-serving-pods).

**Separate builders (SCALE-2).** `builder.enabled: true` adds a
`munarium-builder` Deployment with its own replicas, resources and drain
bound. It runs the build-job worker (`MUNARIUM_DATASTORE_BUILDER=enabled`),
reports plane `builder`, starts no direct gRPC listener and is selected by no
Service or gateway route, so builds and queries scale independently. Both
groups render `replicas + builder.replicas`. Add a builder by
raising `builder.replicas`; drain one by lowering it. See the
[chart's builder group](../../deploy/helm/munarium/README.md#builder-group).

**The proof harness**: `.\test.ps1 -Cluster` builds once, starts two
servers on 18082/18083 against the compose postgres with a fresh shared
tenant and `MUNARIUM_REGISTRY_TTL_SECS=1`, and runs
`mmp-conformance --cluster … --peer …`: shape convergence, provider-update
convergence (one request count for both servers, which a changed limit keeps), cross-instance
idempotency (replay + mismatch), interleaved seq allocation with a stale
`expected_head` 409, and the concurrent-approval single-executor lock.

**Rolling restarts**: the server handles SIGTERM (not just SIGINT) since
2026-08-17 — on any stop signal both planes' `/readyz` flip to 503
"draining" immediately. The listeners for REST, gRPC, search and operations then
stay open for `MUNARIUM_SHUTDOWN_DELAY_SECS` (default 0) and answer as before.
After that, no new connection is accepted and in-flight work gets
`MUNARIUM_SHUTDOWN_GRACE_SECS` (default 20) to finish.

A load balancer goes on sending requests to a Server for some seconds after the
stop signal. Without a delay those requests get no connection: the caller sees a
refused connection or waits until its own timeout. Set the delay to the time
your load balancer needs to stop sending. The Helm chart sets 10 seconds
(`shutdownDelaySecs`), one period of its readiness probe, and adds it to the
termination grace of the serving and search pods. A single Server without a load
balancer needs no delay. Builders answer no requests and have none. The gRPC
health service does not change during the delay, so a balancer must use
`/readyz`. A Server that stops because one of its listeners failed does not wait.

Allow another 500 ms for interaction writes, plus time for process exit and any
Kubernetes `preStop` hook. Without a delay, the default 30-second pod
termination window leaves 9.5 seconds for that overhead even if requests use the
entire 20 seconds. Add the delay to the window.

A PostgreSQL replica reserves audit space from
`MUNARIUM_AUDIT_MEMORY_BYTES` before dispatch. The default is one eighth of
request memory, with a minimum default of 128 MiB. A full budget refuses
work before it starts. Retry after one second. Refusal counts are grouped
by tenant, reason and minute. When a writer exits without its final flush,
the audit page warns about potentially incomplete counts for that interval.

For requests using durable capture, a read records its result before success.
An operation with an effect or model cost first commits an admission. The
result replaces it atomically. After a crash, an admission without a result
means **outcome unknown**. Check the operation before retrying it. Even reads
served by another replica need the primary to record their outcome. Protecting
acknowledged records against loss of the database host requires a synchronous
standby. The memory store provides no durable interaction history.

On shutdown the replica allows up to 500 ms for queued writes. A hard kill
can interrupt unfinished work. An outstanding admission remains visible.

If writes remain unconfirmed at shutdown, the replica adds their count to
`munarium_interactions_dropped_total` and logs the count without row contents.
A write in flight at the deadline may still commit. Check the shutdown log
because the metrics listener has already closed and a final scrape can miss
the increment. A hard kill can prevent both the count and the log.

A process running the build-job worker drains its builder on the same signal
and within the same grace window: it claims no further jobs, and a build in
flight either finishes or stops at its next safe boundary and releases its
claim. A build already past its publication intent (sealed, catalogued and
about to upload) does not stop: its claim is still current, so it finishes
the upload and binds the artifact. A build that stopped for the drain and did
not succeed is released, never recorded as failed; that includes a backfill
stopped inside its last version, and a failure that coincides with the drain,
which the next builder retries. A newer claim of the same job waits for a
sealed attempt an earlier claim left behind, rather than deferring to it. A released job keeps its state and generation with the lease expired,
so the next poll of any remaining builder reclaims it under a new generation
and the drained holder's fenced writes are refused. A release counts as one of
the job's three claims, like a crash. A build still running at the deadline is
abandoned and reclaimed once its job lease lapses. Neither path records a
failure for a routine drain, except that a drained final claim is failed with
`attempts_exhausted`.

## Planning storage for audit bodies

Small and medium installations keep audit bodies inline by default.
Migration 0168 adds a nullable reference column. It leaves all existing
rows and their JSON in place, including attached 1.6 history. The range
worker runs `ANALYZE interactions` in the background after conversion and
after each group of new partitions. This refreshes parent statistics
without taking the exclusive writer lock.

### Enable object storage for future ranges

1. Upgrade every Server and stop old writers. With the same source
   credentials and backend on every replica, set
   `MUNARIUM_INTERACTION_BODY_STORE` to a separate Azure container, S3
   bucket or GCS bucket. Keep both originals and the optional audit archive
   in other destinations. Set `MUNARIUM_RECOVERY_WINDOW_DAYS` to cover the
   oldest restorable backup. Disable bucket expiry of current objects.
2. Run `munarium-server audit-bodies provision` once with the new settings.
   The command binds this installation to the destination and creates its
   sweep counter. Start all replicas with those settings and verify that
   they are ready before running `munarium-server audit-bodies enable`.
   The switch applies to empty future ranges without admissions and to
   newly prepared ranges. A late writer with the wrong placement fails.
3. To switch back, run `munarium-server audit-bodies inline`. New ranges
   use inline storage. Already assigned ranges retain their placement.
   Keep the destination and reader configured through rollback and restore.

The row keeps the length and SHA-256 of each serialized body. Redactions,
digest summaries and protocol metadata stay inline. A body report reads
only the selected rows. If a body is missing, differs, times out or loses
its range, the page fails without a cursor. Metadata reports still work.
A range archive includes the actual bodies before its manifest is verified.

`MUNARIUM_INTERACTION_BODY_TIMEOUT_MS` defaults to 5000 and bounds an
object operation or one complete page of body reads. Keep this shorter
than the recovery window. Set `MUNARIUM_INTERACTION_BODY_COLLECT_MS` below
that timeout, with zero for immediate writes. Use
`MUNARIUM_INTERACTION_BODY_UPLOADS` to limit concurrent uploads. The
default fits three buffers per upload in a quarter of
`MUNARIUM_AUDIT_MEMORY_BYTES`. Each buffer holds the larger of 1 MiB
and twice `MUNARIUM_INTERACTION_BODY_MAX`. Account for collection and
verification within the client and database deadlines.

To count unreferenced bytes, pause writers and cleanup and run
`munarium-server audit-bodies inventory RANGE_UUID` against a closed,
still attached range. Use its prefix UUID from `interaction_body_ranges`.
The command uses PostgreSQL temporary space proportional to the number
of objects and reports missing objects separately. It removes nothing.

Before recovery, stop old sweep workers. Run
`munarium-server audit-bodies status` and compare the two counters. A
missing marker, unsupported conditional update or disagreement suspends
deletion. Reconcile the destination against every live reference and
retained backup before running `munarium-server audit-bodies resume`.
That command advances the destination counter conditionally and records
it in PostgreSQL. A destination older than the database requires separate
recovery. Without a configured recovery window, deletion remains disabled
and resume is refused. Increasing the window extends recorded deadlines.
Shortening it cannot bring an already recorded deadline forward.

Use a dedicated destination. Each immutable object holds bodies for one
installation, range and tenant. The adapter uses a digest of the tenant
identifier as a path component. It returns an offset, length and SHA-256
for each body only after verifying the whole write.

| Backend | Write verification | Automatic deletion |
|---|---|---|
| S3 | Bounded read-back and byte comparison | Requires conditional updates |
| Azure Blob | Bounded read-back and byte comparison | Requires conditional updates |
| Google Cloud Storage | Bounded read-back and byte comparison | Requires conditional updates |
| Local filesystem | Bounded read-back and byte comparison | Disabled because the adapter cannot update the counter conditionally |

The client returns no confirmed SHA-256 for these writes. An ETag alone
cannot replace verification. Object deletion addresses the current key.
Check provider version retention separately when estimating physical space.

The adapter checks the group size, concurrent uploads and memory together.
Allow three times the group byte limit per concurrent upload for encoding,
verification and descriptors, in addition to the request captures and
provider overhead. The collection delay defaults to zero. A positive
delay lets the writer collect more ready bodies for the same tenant and
range. It can reduce writes at the cost of waiting up to that delay before
upload. Measure the group sizes and latency. At three results per object,
261 million results would require 87 million uploads and as many
verification reads.

Keep the recovery window longer than the maximum whole-page read time.
Disable independent expiry. The retirement worker must wait the full
window from its first observation of a committed detach, then clear the
prefix in pages and recheck after the longest possible upload time.
Unreferenced uploads stay with the range. A counter mismatch between the
database and destination stops deletion pending explicit operator
reconciliation. Use a separate destination or read-only access for a
restore rehearsal.

## Standbys and the loss of a database machine

With one synchronous standby and required durability, losing the standby stops
every request, reads included, until the standby returns or you change the
setting: each reply commits an audit record, and that commit waits for the
standby. Where requests must go on through the loss of a database machine without
giving up the second copy, run two standbys and require one of them (`ANY 1`).
With one standby you choose between waiting (CloudNativePG `required`) and going
on with a single copy (`preferred`).

With one required standby, requests wait while it is gone. After about 45 to 90
seconds the Servers report not ready and the Service has no endpoint, and they
return by themselves within seconds after the standby. To see this time, read the
metrics from each pod: no Server answers through the Service then. In one local
trial the standby was gone for 150 seconds, no request was acknowledged for 158,
the Server on the lost machine reported not ready after 45 seconds and the other
two after 83 and 87, and every acknowledged write was there afterwards.

With two standbys and `ANY 1`, requests go on. In the same trial with this layout
the two Servers outside the lost machine stayed ready, requests that still went
to the Server on it failed for about a minute, the longest time without any
acknowledged answer was 4 seconds for new facts, 6 for reads and 16 for uploads,
and every acknowledged write was there afterwards. The trial ran at small size on
one workstation.

On an installation that has read replicas anyway, as large and extra large do,
the second candidate can be one of them, so it costs no further machine. That
replica then needs:

- to stream directly from the primary and to be named in
  `synchronous_standby_names`, for example `ANY 1 (standby, replica)`. Many
  managed database services cannot name a read replica there;
- the processors, memory, settings and disk of a standby, because the failover
  manager may promote it, and because a commit may wait for its disk, which the
  reads that it serves also use;
- a failure domain other than those of the primary and the first standby;
- to be a candidate of the failover manager. With `ANY 1` over two standbys,
  either may be the only one that has a confirmed commit. After the loss of the
  primary the manager must therefore reach both before it promotes one, unless
  the other had left the synchronous set before. CloudNativePG `failoverQuorum`
  records that set and the number required, and checks this.

Whatever the database does, the loss of a machine that runs a Server delays
requests for a while: the Kubernetes Service goes on sending requests to that
Server until Kubernetes marks it not ready, which took 40 to 53 seconds in
trials. This applies to the loss of any such machine.

## Pool math

```
Servers × (MUNARIUM_DB_MAX_CONNS + 4)
    + Servers with MUNARIUM_DATABASE_DIRECT_URL, twice with an audit archive
    + 3 × Servers participating in the Code Mode queue
    + audit export connections across all Servers
    < usable PostgreSQL connections
```

For reads from a physical standby, check the [standby connection budget](../guides/replica-reads.md)
separately, including the overlap during a rolling update.

Count the maximum during an update at every deployment level. Add groups
separately if they have different pool sizes. Each Server allows two extra
connections for its heartbeat and runbook leases, and two for its own work on
tables: one for the claims and their indexes, one for the session turns
(`table_work`). With `MUNARIUM_DATABASE_DIRECT_URL`, `table_work` has one more
for the daily work on the ledger and the audit, and another with an audit
archive. A Server with MCP enabled
and a compute worker configured reserves three more for the
[queue](code-mode.md#changing-queue-policy): one for claim lookups and two for
the reservations of the worker.

With a Code Mode worker, Server reserves one in eight of
`MUNARIUM_DB_MAX_CONNS` for seal transactions, rounded up, with a minimum of
two. At least two ordinary request connections must remain. Server refuses
to start with a worker if the budget is below four. For a budget of 10,
eight serve requests and two serve seals. Allow 17 primary connections on
that Server and 14 on each other Server before audit export.

In `GET /v1/reports/scale`, add `sizing.database.pool_connections` (ordinary
requests) and the entries in `sizing.database.other_connections`. The latter
include `compute_seals`, `compute_claims` and `compute_lookups` on a
participating Server.
The totals project the reporting Server's configuration across all Servers.
For mixed roles, count each role separately.

Each [audit export](audit-export.md) destination needs one more connection on
every Server, plus one for all of them.

If `MUNARIUM_DB_MAX_CONNS` is not set, Server chooses it at startup. It reads how
many connections PostgreSQL permits, by `max_connections` or by a limit of the
role or the database:

- Without `MUNARIUM_REPLICA_COUNT` it takes 10, as before.
- With it, Server takes four for each processor and at least 10. All Servers
  together use at most 80 % of what is permitted, also during a rolling update
  with a quarter more Servers.
- If 10 for each Server do not fit, it takes fewer, down to 2.

Set `MUNARIUM_REPLICA_COUNT` to the largest number of Servers you allow, for
example the maximum of an autoscaler. A pool is not resized later.

Server never changes a value that you set. If the planned connections do not
fit, Server 1.7.0 starts and warns in its log, on the Health page and in
`sizing.database` of `GET /v1/reports/scale`. Server 1.8 refuses to start
if they do not fit even without a rolling update. If the database permits fewer than
2 connections, Server refuses to start now.

With more Servers than the database permits, connect them [through PgBouncer](connection-pooler.md).
Server then compares nothing, because PgBouncer shares the sessions.

A request that gets no connection within 30 seconds fails with
[`database-busy`](../api/errors.md#problem-database-busy).

Runbook executions take their connections from the pool. One more connection
renews the [leases](#diagnosing-a-crash-orphaned-run) of all runs of a Server
and is open only while it executes one. Servers before 1.7.0 held one more for
each run. `MUNARIUM_DB_MAX_CONNS` has a floor of 2: the append
path holds a pool connection for its `FOR UPDATE` transaction, and a pool
of 1 deadlocks writers against any concurrent work. Two instances at the
default 10 fit comfortably under 100.

## PostgreSQL interaction history

Migration 0142 attaches the existing rows as the oldest range. If the
`interactions` heap exceeds PostgreSQL's `effective_cache_size`, both
Server startup and `munarium-server migrate` require the preparation below
before applying any pending migration. The comparison uses
`pg_relation_size`, excluding indexes and out-of-line bodies. A validated
cutoff must still be in the future. To accept the blocking work during a
maintenance window, run `munarium-server migrate --unprepared` explicitly.
This option leaves validation and the migration lock in force.

Without preparation the migration blocks audited requests while it builds
a key and checks the history. The pause grows with the number of rows and
depends on storage speed. We have no timing for a large installation.

For a large history, run the following in the Server schema **before
0142**, with autocommit on. The historical range keeps its original
primary key on `(tenant_id, id)` and a second unique index on
`(tenant_id, id, created_at)` until it retires. Budget space for both
indexes and for the build's write-ahead log. Keep
Servers running during the concurrent build and validation. Adding the
check needs a brief exclusive lock. If that lock times out, retry the
DO block and validation after the conflicting reader finishes. Record
the cutoff and finish the upgrade well before it.

```sql
CREATE UNIQUE INDEX CONCURRENTLY interactions_range_key
    ON interactions (tenant_id, id, created_at);
SET lock_timeout = '2s';
DO $$
BEGIN
    EXECUTE format('ALTER TABLE interactions ADD CONSTRAINT prior_end
        CHECK (created_at < %L::timestamptz) NOT VALID',
        clock_timestamp() + interval '7 days');
END $$;
ALTER TABLE interactions VALIDATE CONSTRAINT prior_end;
RESET lock_timeout;
SELECT pg_get_constraintdef(oid), convalidated FROM pg_constraint
WHERE conrelid='interactions'::regclass AND conname='prior_end';
```

The check immediately rejects new rows at or beyond its cutoff, even
before validation. If the upgrade slips, remove that check with
`ALTER TABLE interactions DROP CONSTRAINT prior_end` before the cutoff,
then repeat the DO block and validation with a later bound. If the cutoff
has passed, old Servers cannot record current requests until the check is
removed or the upgrade completes. For a large table, replace and validate
the cutoff before retrying. On a smaller table or with `--unprepared`,
the migration can reuse the expired bound and creates current and future
ranges before readiness.

The migration reuses each valid preparation independently. A missing or
invalid index or an unvalidated check entails work under the exclusive
lock. If validation fails, replace `prior_end` on `interactions` with a
cutoff later than every stored timestamp and the planned upgrade, validate
it and retry. Resolve unexpected definitions of the reserved names first.
The partitioned parent uses a unique constraint. If you use logical
replication for updates or deletes, configure replica identity explicitly
for the published relations that lack a primary key.
The migration waits up to two seconds for each lock and keeps the
exclusive lock from rename through attachment until commit. Rehearse on
a populated copy and retry after conflicting readers finish.

There is no default
partition. Attaching a future range therefore avoids taking an exclusive
lock on a catch-all partition that an open audit read could hold.

Before readiness, each Server makes sure at least seven days are covered.
The daily sweep adapts future range widths from one hour to one day using
the last completed range size. Health and `munarium_audit_ranges_low` warn
when fewer than two days remain. A missing range triggers one coordinated
repair and retry. A failed admission prevents dispatch.

Leave `MUNARIUM_INTERACTION_RETENTION_DAYS` unset to keep history. Use the
same positive number of days on every replica to expire whole ranges. Removal permanently deletes the database rows,
including captured bodies, and clears matching monitoring export metadata. A
range stays while any admission in its time window lacks a result or any
row is held. Database operators place a hold by inserting the original
`(tenant_id, id, created_at)` in `interaction_holds` and release it by
deleting that key. Detachment waits up to 100 ms per lock. A timeout rolls back the pass
and the sweep retries after a random five to 30 seconds. Health shows
the oldest overdue end time, including held ranges. Monitor
`munarium_audit_oldest_overdue_range_end_timestamp_seconds` and
`munarium_audit_retention_retries_total`. Once detached, the range
cannot take another hold. Export readers see empty metadata immediately
but keep their positions. Cleanup resumes after restart in batches of
512 using the child key and the existing export index. A separate
transaction drops the cleared child once its readers leave.

At the extra-large level, hourly ranges with no retention can add
8,760 partitions a year. A report without a time constraint can plan
and lock every range. Planning time and lock counts at that size
have not been measured.
Retention is independent of monitoring delivery and does not expire writer
generations or refusal totals.

## Optional archive before audit expiry

With PostgreSQL, a retention period and an Azure Blob, S3 or GCS source
store, set `MUNARIUM_INTERACTION_ARCHIVE` to a dedicated container or bucket
on the same service. Use a new destination with restricted access. It holds
records for all tenants, including captured bodies. Grant the Server write
and read access there. Configure all replicas before enabling expiry.
Archiving is off by default and runs independently of monitoring.

The first configured Server records the destination fingerprint in
`interaction_archive_policy`. Once registered, the database requires
verification before removal even if a replica starts without this setting.
Removing the setting everywhere stops new archives and leaves unverified
ranges in the database. Changing destinations requires an operator migration.
Set a separate lifecycle policy on the objects. The database sweep never
deletes them.

The worker writes numbered newline-delimited JSON parts under
`interactions/<range>/<ticket>/`, starting at `000000000000.ndjson`. The
manifest contains the row and part counts and the SHA-256 of the concatenated
parts. Each object and the manifest must read back byte for byte. Check
`interaction_archives` for the verified manifest path and retirement time.
Discard partial attempts only after checking the active lease and verified
manifest. A write to the range during export invalidates the attempt. A
hold or an outstanding admission still prevents retirement after verification.

## Replica, pool and queue diagnostics

ClearView SCALE-3. Three views read the same snapshot:

| Where | What it shows | Scope |
|---|---|---|
| `/metrics` (ops plane) | `munarium_replica_count`, `munarium_db_pool_connections` / `_idle` / `_max_connections`, `munarium_admission_slots` / `_in_use`, and the build queue: `munarium_index_build_jobs{state="pending"\|"running"}`, `munarium_index_build_oldest_pending_seconds`, `munarium_index_build_queue_up` | Process gauges per pod; the queue across all tenants, counts only |
| `GET /v1/reports/scale` (mgmt) | The answering replica's `instance_id`, version, configured count, builder flag, SQL pool and admission pools; the live replicas from their heartbeats; the caller's tenant's backlog | One replica per call for pools; the environment's heartbeats; one tenant's queue |
| Console Health page | The same report as tiles, a live-replica table and an admission table, with a warning when more replicas are live than configured | As the report |

**Counting replicas.** Each process writes an expiring heartbeat (migration
0087) at startup and every 15 seconds; a row expires 45 seconds after its last
write by the database clock. The report's
`observed_replicas` is the number of live heartbeats in the answering
replica's `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID`, shown beside its configured
`MUNARIUM_REPLICA_COUNT`. When more processes are live than the count, as
during a rollout surge, the Health page warns and
`replica_membership.exceeds_configured` is true, because the connections of
PostgreSQL are planned for that number. Nothing else depends on it. A
failed heartbeat read is `unavailable`, never 0. A v1.4 process writes no
heartbeat, so during a mixed-version rollout fewer live than configured is
expected; compare with ready pods (`kubectl get deploy munarium-server`, or
kube-state-metrics `kube_deployment_status_replicas_ready` beside
`kube_deployment_spec_replicas`) and with `count(munarium_build_info)` across
scrape targets. A process that stops in order is removed at once. One that was
interrupted stays counted until its heartbeat expires, up to 45 seconds. The
same heartbeats gate the [console cutover](../design/console-sessions.md#cutover).

### Replicas that stop or lose contact

Some changes need every replica: a [quota](quotas.md), a large
[vocabulary](../guides/collection-vocabularies.md), the larger
[document defaults](../guides/document-intelligence.md#review-document-defaults),
the first approval of
[sign-in settings](../guides/console-proxy-sign-on.md#sign-in-settings) and
[console sessions](../design/console-sessions.md#cutover). Server accepts
them with any number of replicas, as long as each live one reports that it
supports the change and none is unconfirmed.

A replica is unconfirmed when its heartbeat expired less than 10 minutes ago
and it did not sign off. Signing off is the last step of an orderly stop, after
the last request and the background work. A replica that was killed, or whose
requests ran past `MUNARIUM_SHUTDOWN_GRACE_SECS`, does not sign off. The change is
refused and names the replica. Wait until the 10 minutes have passed, or look at
your platform and confirm that the process is gone:

```console
munarium-server replicas status
munarium-server replicas confirm-stopped REPLICA_ID --actor shift-lead
```

Both commands need the database credential of Server and use
`MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID` or `--environment`. A replica that still
reports cannot be confirmed. Each confirmation is recorded in
`server_replica_confirmations` with the operator label, the time, the replica
and its last heartbeat.

A running replica can lose the database, or only its heartbeat. After 45 seconds
without one it assumes that changes were made without it. It then reads the
quotas of the tenant with each request and counts requests and uploads, even if
quotas are not configured on it. If it cannot read them, it refuses the request.
It does the same with approved sign-in settings when somebody signs in.
When the heartbeat returns, it checks once whether anything in force is missing in
its configuration. If so, it goes on counting, and the scale report
(`quota_setting_missing`) and the Health page name it until you restart it with
the setting.

- A request or upload that began before the contact was lost and runs for more
  than 10 minutes can end without being counted against a quota that was set
  meanwhile.
- A replica of 1.5 or 1.6 reports, but without the abilities of 1.7.0, so it
  holds these changes back while it is live. It does not sign off and does not
  count quotas. It cannot hold back a change that is made before it starts.
  Before you set the first quota or allow large vocabularies, check with your
  platform that none of them runs any more and that nothing starts one.
- A replica from before 1.5.0 writes no heartbeat. Replace all of them first.
- The heartbeat uses one database connection of its own, beside the pool of the
  requests, so a busy replica is not taken for a stopped one.

**Pools.** Busy request connections are `open - idle`. Add each pod's
`sizing.database.other_connections` to `db_pool.max_connections`, including
surge pods, before checking capacity (see [pool math](#pool-math)). Admission saturation shows as `in_use` at
`capacity` beside `munarium_admission_shed_total` ([admission classes](admission.md)).

**Build queue.** The read is one indexed, read-only count over
`index_build_jobs` per scrape or page load, bounded at 2 seconds including
the wait for a pool connection. Every replica reports the same shared queue,
so aggregate with `max`, not `sum`. A failed or timed-out read sets
`munarium_index_build_queue_up 0` and omits the counts; the report and
console show `unavailable`, never 0. `running` includes jobs whose lease has
lapsed and that a builder may reclaim. A growing oldest-pending age with
`running` at the number of builders means builders are the bottleneck; see
[choosing the resource to scale](../design/scale-out.md#choose-the-server-resource-to-scale).

What has not been qualified: SCALE-3-T1 drives a known queue and pool
bottleneck on a real fleet, resizes it, and compares these counts with
fleet and database observations. That run needs a cluster.

## Diagnosing a crash-orphaned run

The Server that executes a run holds a lease on it in the database and
renews it every five seconds. The lease ends when the run does, or 30 seconds
after the last renewal. What happens to a run depends on how its Server
stopped:

| Event | The run |
|---|---|
| The Server finishes, fails a step or reaches an approval | `done`, `failed` or `awaiting_approval`. The lease ends at once |
| The Server stops, or the caller disconnects | stays `running`. After at most 30 seconds the lease ends, and the next Server to look continues the run |
| The Server cannot reach the database for a short time | its work goes on, and the result of a finished step waits up to 45 seconds. It is recorded if no other Server has taken the run. Otherwise the request ends with `run-locked` and nothing is written |
| A step is interrupted four times in a row | the step and the run are `failed`, and the step's `detail` says why |

Every Server looks for such runs every 15 seconds and continues one at a
time, if it has a place for heavy work. It leaves a lease that has just ended
for another 10 seconds, so that after an outage of the database the Server
that has the run can go on. No request is needed. A transaction that a lost
Server left open can hold its rows, and so the run, for up to 60 seconds. Completed steps
are kept and the interrupted one is repeated. An interrupted step that needed
approval goes back to `awaiting_approval`, because the approval was for the
earlier attempt. Its effect can already be active, so check the collection's
index before you approve again.

A run that shows `running` for longer than two minutes after its Server
stopped has no lease if an earlier version than 1.7.0 left it behind. Server
does not continue those. Start the runbook again, which creates a new run.
To see the leases, query PostgreSQL:

```sql
SELECT tenant_id, id, state, lease_owner, lease_until, interruptions
  FROM runbook_runs WHERE state = 'running' ORDER BY lease_until NULLS FIRST;
```

Approving a step of a run that another Server executes answers 409
`run-locked`. A retry after completion is rejected as no longer awaiting
approval.

During a rolling upgrade from 1.6, a Server of either version refuses a run
that the other one is executing. Only Servers of 1.7.0 or later continue
interrupted runs.

Each new step checkpoint and, when the run has a `version_id`, its ledger
transition commit in one PostgreSQL transaction. Failure before commit leaves
neither new record; failure after commit leaves both. Runs without a version
intentionally keep only the checkpoint. The run's own state commits with the
step. This does not make index effects and checkpoints atomic or provide
exactly-once effects, so an interrupted step can take effect twice. Steps are
written for that: a repeated build finds the same version.

Historical runs may have a done checkpoint without its event. Done steps remain
skipped and their details retained; no event is fabricated or backdated to fill
the gap. An old checkpoint is not proof of complete historical transition or
approval evidence. New writes do not certify that earlier history.

No schema migration or backfill is required. Drain all older checkpoint/approval
writers before relying on atomic checkpoint/history writes. Old readers can read
the unchanged rows and wire responses, but mixed writers or rollback to an older
binary reopen the gap. Retain all history on rollback. Qualification covers
application-process death with PostgreSQL continuously running, not database
crashes, power loss, backup restore, or arbitrary external effects.

## Partition overflow (the one manual procedure)

`ledger_events` is range-partitioned on `tenant_seq` with a DEFAULT
partition. The daily sweep creates the next 10M-wide partition when the
high-water mark comes within 2M of the top bound, so overflow should never
happen. Ledger writes continue meanwhile. A sweep that fails is repeated after
five minutes. If a long read of the whole ledger is running, the ERROR log says
that the partition was postponed; end that read if the message repeats. If the
ERROR log names a partition-overlap failure, rows have already landed in
`ledger_events_default`, and no later sweep can create the range over them. The
error repeats until the manual recovery, as a DBA change ticket:

```sql
BEGIN;
SELECT pg_advisory_xact_lock(hashtext('munarium:partition-ddl'));
-- 1. detach the default so its rows can move
ALTER TABLE ledger_events DETACH PARTITION ledger_events_default;
-- 2. create the missing range partition(s) for the overflowed span
CREATE TABLE ledger_events_pN PARTITION OF ledger_events
    FOR VALUES FROM (<top_bound>) TO (<top_bound + 10000000>);
-- 3. move the rows, then re-attach an EMPTY default
INSERT INTO ledger_events SELECT * FROM ledger_events_default;
TRUNCATE ledger_events_default;
ALTER TABLE ledger_events ATTACH PARTITION ledger_events_default DEFAULT;
COMMIT;
```

Verify afterward: `SELECT count(*) FROM ledger_events_default` is 0 and
the sweep's next run logs nothing.

## What clustering does NOT include yet (design-only, architecture.md)

pgcat transaction pooling · watermark-routed replica reads ·
database-per-tenant cells · runbook execution off the
request path (tracked follow-up: today a long index build holds its HTTP
request open on the executing instance).
