<!-- SPDX-License-Identifier: Apache-2.0 -->
# Upgrade Server from 1.6 to 1.7

Schedule a quiet period for the first startup against PostgreSQL. Before
you start, preserve a [tested backup](../ops/backup-restore.md) of the 1.6
database and the matching source and artifact stores. Keep the 1.6 image
and configuration. Rehearse on a restored copy with your data and storage.

[Update the data, by level](update-1.6-to-1.7.md) has the order of the steps, the times and
the locks for a small to an extra large installation.

## Shared file storage

No new setting is required for a shared `MUNARIUM_FILE_ROOT`. Keep the
mount writable and shared throughout a rolling upgrade. While a Server
without marker support is still live, upgraded Servers warn and continue
to serve reads and uploads. File-store moves and retirement require the
last older Server to stop and all file Servers to confirm mutual marker
visibility. A Server unable to create and read back its marker reports that
proof is pending. If two marked Servers disagree, the later one stays
unready even when the earlier one has the wrong directory. Check both
instances and their mounts. The [source store guide](source-stores.md) explains how to
diagnose a failed readiness check. For one Server using private files,
plan for the normal restart gap.

## Check evidence upload speed and temporary space

Server 1.7.0 adds two receive limits to raw REST evidence PUTs. Clients
must send data within 60 seconds of the previous data and complete the body
within 540 seconds. A 256 MiB upload needs about 0.5 MB/s on average.
Previously these requests had no such receive limits. After a timeout,
retry from the beginning if the grant is still valid.

Check the temporary volume before upgrading. [Raw uploads](../ops/admission.md#raw-evidence-uploads)
now share `MUNARIUM_DOWNLOAD_DISK_BYTES` with original downloads. Include
the manifest length of each concurrent upload when sizing the volume.
Allow memory for publication after each file arrives. Older replicas
continue buffering uploads in memory during a rolling upgrade.

With the Helm chart, upgrade the chart together with the image. The root
filesystem of its pods is read-only, and the chart of 1.6 mounts no writable
`/tmp`, so raw uploads and original downloads would fail with HTTP 500. The
new chart mounts one from the node's disk. Its value `downloadDiskBytes`, 16
GiB by default, sets `MUNARIUM_DOWNLOAD_DISK_BYTES` for each Server pod.
Check that your nodes have that much free disk, and raise the value if clients
get `overloaded` for `download.disk_bytes`.
[Details](../../deploy/helm/munarium/README.md#temporary-disk)

## Check the version of Envoy Gateway

The chart's gateway now needs Envoy Gateway 1.8 or later, with its resource
definitions. Upgrade those first if yours is older. Then upgrade the chart.
You do not delete a route by hand. If you added your own route or policy
because gRPC or requests of more than 15 seconds failed in 1.6, remove it
afterwards. [Gateway](../../deploy/helm/munarium/README.md#gateway)

## Check the version of PostgreSQL

Server 1.7.0 is tested with PostgreSQL 16 only and supports no other major
version. At each start on another one, the log has a warning that begins with
`the database is PostgreSQL` and the version. Server continues. Plan a move to
PostgreSQL 16 if you see it.

## Check database limits and connection poolers

A Server that vanishes without closing its connections now loses its locks
after a short time. Every connection of Server sets
`idle_in_transaction_session_timeout` to 60 seconds. PostgreSQL then ends
a transaction in which the client sends nothing for that time. A shorter
limit that you set for the database, the role or in the connection string
stays in force. A longer one or none is replaced.

- Before the upgrade, look for a shorter limit of your own. It must leave
  time for the slowest pause between two statements. One part of a bulk
  upload may pause for up to five minutes, and the two index builds have
  only your own limit. They read documents inside their transaction.
- A transaction that PostgreSQL ends saves nothing. The caller gets the
  `storage-error` of any database fault, and the log gives the reason.
- The lock for migrations ends after 60 seconds without a statement.
  Waiting for a long migration does not count. A shorter
  `idle_session_timeout` of your own applies instead. Inside a migration
  only the limit for transactions applies.
- On Linux database servers, Server also asks PostgreSQL to check silent
  TCP connections after 60 seconds.
- PgBouncer in transaction mode is now supported. It needs a
  [second address and two values on the role](../ops/connection-pooler.md).

## Check open sessions after a token change

In 1.6, an ordinary turn could still search a collection after the caller
switched to a token without access to it. In 1.7, document searches require
both the opening clearance and the current token. Existing sessions pick
up the rule on their next turn. Check clients that renew tokens with fewer
compartments or a lower level. They can receive fewer passages or a 403
if the token excludes every otherwise permitted collection. A wider token
cannot expand an existing session. Open a new session to use the added
rights. Static credentials keep their previous behavior.

Multi-collection and statement-support reports still require the full
opening clearance. A narrower token can receive a 403 on these paths
even if it permits some of the collections. Applications and MCP also
keep their stricter session checks.

The [transcript access rules](../api/rest.md#session-transcripts) also
apply to turns stored before the upgrade.

## Allow for blocked queries

[Update the database first](../ops/deployment-runbook.md#update-the-database-first),
with `munarium-server migrate` or the job of the Helm chart. With `--check` it shows
which large tables the migrations read, before anything changes, and with `--prepare`
it does most of the long work [beside the running Servers](../ops/deployment-runbook.md#prepare-large-tables).
If `interactions` is larger than `effective_cache_size` and 0142 is pending,
[prepare its index and cutoff](../ops/clustering.md#postgresql-interaction-history)
first. Otherwise the upgrade stops before the first change. Only use
`migrate --unprepared` when the maintenance window allows the blocking work.

Two migrations held locks for seconds in a local PostgreSQL 16.15 upgrade
from migration 0103 through 0120. These measurements describe one run
with synthetic data. Table size, storage and competing transactions can
change both the duration and how long callers wait. They were made without the
preparation, which takes the long work out of both.

- **0116 took 4.3 seconds.** It builds indexes on `runbook_runs`
  (1,000,001 rows), `index_build_jobs`, `command_receipts` and
  `mcp_operations` (1,000,000 rows each). Each table blocks writes from
  the start of its index build until the transaction commits. Writes to
  those tables waited about 4.3, 3.4, 1.6 and 0.85 seconds respectively.
  Ordinary reads continued. The migration also alters the replica
  heartbeat table under an exclusive lock.
- **0118 took 2.2 seconds.** Adding finding IDs and building the unique
  index blocked both reads and writes on `gate_findings` (1,000,001 rows)
  for about 2.2 seconds. A [separate local run](../ops/backup-restore.md#upgrading-and-restoring-gate-findings)
  took 3.51 seconds.

Allow for shorter interruptions too. For example, 0119 installs audit
triggers and blocks writes to `interactions`, `console_actions`,
`mcp_invocations` and `audit_trace_reads`. The migration took 24 ms with
1,000,112 interactions. Reads of those tables can continue.

## Expect interrupted runs to continue

In 1.6 a run stayed `running` for good if its Server stopped or its caller
disconnected. In 1.7 [another Server continues it](../ops/clustering.md#diagnosing-a-crash-orphaned-run)
within about a minute, including calls to a model or embedding provider that
its steps make. A step that needs approval is never repeated without a new
approval. Runs that 1.6 left behind are not continued.

Upgrading one Server after the other is safe. A Server of either version
refuses a run that the other one is executing with 409 `run-locked`.

## Find a request in the audit trail

Searching Server logs by user ID no longer works. Update saved searches
and support procedures to use `request_id`. For an HTTP request, copy
`x-munarium-request-id` from the response when present. Search for that
value in the logs and in the tenant's PostgreSQL `interactions` records.
The matching row still contains the user ID in `uid`. Use the tenant and
request time to distinguish attempts. The caller can supply the request ID,
and the audit row does not record who chose it. Callers can reuse an ID.
Use the audit record's own identifier to distinguish individual operations.
A request ID alone proves neither identity nor authorization.

Upgrade Matrix and Lens first, then Server. Older Matrix can journal a
request ID. Older Lens cannot correlate one, and older Server creates a new
ID and omits it on the Lens call. Expect gaps until both ends are upgraded.
For continuous traces, keep public ingress untrusted and set
`MUNARIUM_TRACE_TRUST_INBOUND=true` only on isolated internal receivers.
See [Following a request](../../../docs/reference/telemetry-profile.md#following-a-request)
for header validation and console compatibility.

Check each `openai-compatible` inference endpoint before upgrading. Server
sends the correlation headers to every configured implementation of the
[Lens endpoint profile](inference-endpoints.md), including on readiness
and model inventory reads. Other model providers receive none of them.

To join the logs by `trace_id`, set
`MUNARIUM_LOG=info,munarium_requests=debug` on Server and Matrix. This
enables request completion events, including health checks. Refusals
remain at INFO. Look for the same trace ID in Lens diagnostics.

The memory store discards interaction records. Its debug log keeps the
request ID, so you can correlate events, but it cannot identify the user.

## Check that stored claims can be read

After the first start, one Server adds the constraint `claims_readable_1` to the
table `claims` and checks the stored rows with it. Reads and writes go on
meanwhile. The check of a million claims took about a second in a test. From then
on PostgreSQL refuses a claim with a type, status, provenance, origin or evidence
that Server cannot read, and [fact reads with a limit or a
scope](../api/rest.md#time-of-a-fact-read) no longer read the whole version. The
log has `stored claims are checked`, and the metric `munarium_claims_checked` is 1.

Until then nothing changes except that these reads stay slow. Server tries again
every ten minutes. A warning in the log gives the reason:

- `the database role may not change the table claims`: the role of Server does not
  own the table, for example because you run migrations under another role. Run the
  statements below as the owner. Server accepts the result within ten minutes.
- `violated by some row`: a stored claim has a value that Server does not know.
  Reads and appends of its version already fail.
- `lock timeout`: a long transaction kept Server from adding the constraint.

```sql
ALTER TABLE claims ADD CONSTRAINT claims_readable_1 CHECK ((
    seq >= 0
    AND claim_type IN ('fact', 'update', 'correction')
    AND status IN ('accepted', 'disputed')
    AND provenance IN ('witnessed', 'backfilled', 'repaired', 'emergent', 'coverage_repair')
    AND (origin IS NULL OR (
        jsonb_typeof(origin) = 'object'
        AND jsonb_typeof(origin -> 'kind') = 'string'
        AND jsonb_typeof(origin -> 'source_id') = 'string'
        AND jsonb_typeof(origin -> 'mapping_version') = 'string'
        AND jsonb_typeof(origin -> 'row_key') = 'string'
        AND coalesce(jsonb_typeof(origin -> 'event_position'), 'null') IN ('string', 'null')
        AND coalesce(jsonb_typeof(origin -> 'observed_at'), 'null') IN ('string', 'null')
        AND coalesce(jsonb_typeof(origin -> 'evidence_id'), 'null') IN ('string', 'null')
        AND NOT origin @? 'strict $.**{127 to last} ? (@.type() == "array" || @.type() == "object")'
        AND NOT origin @? 'strict $.** ? (@ >= 1.7976931348623156225e308 || @ <= -1.7976931348623156225e308)'))
    AND (evidence IS NULL OR (
        NOT evidence @? 'strict $.**{127 to last} ? (@.type() == "array" || @.type() == "object")'
        AND NOT evidence @? 'strict $.** ? (@ >= 1.7976931348623156225e308 || @ <= -1.7976931348623156225e308)'))
    ) IS TRUE) NOT VALID;
ALTER TABLE claims VALIDATE CONSTRAINT claims_readable_1;
```

Do not change the text: Server compares it. A later version that can read more
values replaces the constraint in a migration before it writes one. During such a
rolling upgrade, older Servers go back to slow reads.

## Claims in parts

Server 1.7.0 divides the table `claims` by lineage: every version that descends from one first
version has its new claims in one part. Each part has its own indexes, so they stay small and their upkeep can run
side by side. Requests and responses do not change.

**Before the upgrade, choose the number of parts.** `MUNARIUM_CLAIM_PARTS` is 16 if unset, and the
table has one part more for the claims that it has now. Server reads the setting once, when it divides the table. A later
change has no effect and gives a warning. As a starting point, which we have
not measured at this size, keep each part below about 100 million claims: 16 parts are then enough for more than a
thousand million claims. Set the same value on every Server before the first
start of 1.7.0. A few reads, such as a search for disputes over all lineages, visit every part, so
do not choose far more than you need.

One Server divides the table in the background after the last Server of an older version has been gone
for ten minutes, and after the [stored claims are checked](#check-that-stored-claims-can-be-read). It reads the table once.
No row is written again, and reads and writes go on, except for a moment at the end. The present table
becomes the part `claims_00000`. Lineages that exist by then keep their present claims there, and their new claims
go to another part. When it is done, the log has `the table claims is in parts`, and the
metric `munarium_claim_parts` gives their number.

After that:

- Name the parts too when you dump or copy single tables, for example `pg_dump -t 'claims*'`. A dump of
  the whole database needs no change.
- The parts get the rights that roles have on `claims` at the time of the division. Give a role that you add later, for example for
  [reads from a standby](replica-reads.md), `SELECT` on `claims` and on every `claims_*` table.
- Change rights on `claims` before or after the division, not during it.
- Select from `claims` in your own statements. It has every claim.
- A 1.6 Server cannot append to lineages that were made after the division.

If the table stays as it is, a warning gives the reason. Everything works as before:

- `the database role may not change the table claims`: set `MUNARIUM_DATABASE_DIRECT_URL` with the role of
  its owner. Without a pooler, [write the same host, port and database](../ops/connection-pooler.md#the-owners-address-without-a-pooler)
  in it as in `MUNARIUM_DATABASE_URL`.
- `the ID of claim ... has the form that is reserved`: a program wrote its own claim with an ID that looks like one
  of a new part. Nothing was changed. Server looks again after six hours, or when it starts.
- `claims has additions`: your own indexes, statistics, views, triggers, publications, policies or rights on
  columns refer to the table. Remove them and create them again after the division.

## Build exact indexes again for rectangles

Citations into a PDF can return a rectangle for each cited line. Existing
`exact@1` versions, also those that 1.6 built, keep working without them, and a
citation into a PDF says `older_extraction`. A new build adds the rectangles.
Request one for each scope that needs them. The
[update guide](update-1.6-to-1.7.md#what-happens-to-each-kind-of-data) says how
long the first such build takes and what it takes from the version before.
[Citation locators](../reference/citation-locators.md#upgrade-an-exact-index-for-rectangles)
gives the conditions and the cost of the rectangles.

## Session turns in ranges

Server 1.7.0 divides the table `session_turns` by the time at which a session started.
Nothing is removed by this. It prepares the [removal of old turns](#remove-old-turns), which drops
a range and not single rows. All turns of a session are in one range, and requests and
responses do not change.

**Before the upgrade**, plan to let it finish: one Server converts the table in the background
after the last Server of an older version has been gone for ten minutes. The present table becomes
the first range. No row is written again, and reads and writes go on, except for a moment at the
end. In a test with a million turns (1.2 GB) the check of the rows took 2.6 seconds. When it is
done, the log has `session turns are in ranges and the next range is ready`, and the metric
`munarium_session_ranges_ready` is 1.

**If you stop every 1.7.0 Server before that** and only a 1.6 Server goes on, remove the check that
the conversion uses. It would refuse new sessions after the end of the next range:

```sql
SELECT format('ALTER TABLE %s DROP CONSTRAINT %I', conrelid::regclass, conname)
  FROM pg_constraint WHERE conname LIKE 'session\_ids\_%';
```

Run the statement that this returns. No row means that there is nothing to do. A 1.7.0 Server
that starts removes an old check by itself before it takes requests.

`MUNARIUM_SESSION_TURN_RANGE` sets the width of a range: `month` (default), `week` or `day`.
Keep `month` unless a month of turns is too large to remove at once. Reports that read many
sessions visit every range. PostgreSQL can also lock every range for a
prepared statement that needs only one of them. A year has 12 ranges by month and 365 by day. With `day`,
check that `max_locks_per_transaction` leaves room for them.

If the table stays as it is, a warning gives the reason. Everything works as before:

- `the database role may not change the table session_turns`: Server needs the owner's role
  for each new range. Set `MUNARIUM_DATABASE_DIRECT_URL` with that role, without a pooler at
  [the same host, port and database](../ops/connection-pooler.md#the-owners-address-without-a-pooler).
- `a session ID that Server did not make`: a program has written its own rows.
- `the sort order of the database`: the IDs begin with their time in hexadecimal digits. Most sort orders keep
  that order, among them `C`, `en_US.utf8` and ICU `en-US`. Danish and Norwegian do not, because they sort `aa` after `z`.
- `session_turns has additions`: your own indexes, statistics, views, triggers, publications, policies or
  rights on columns refer to the table. Remove them and create them again after the conversion.
  Storage parameters stay with the first range; later ranges have those of the server.

### Remove old turns

`MUNARIUM_SESSION_RETENTION_DAYS` sets for how many days after the last turn of a session its turns are
kept. It is unset by default, and then nothing is removed. **With it, Server also expires open sessions
that have been idle for this time**, as `MUNARIUM_SESSION_IDLE_TTL_SECS` does, because an open session
keeps its turns. An expired session takes no more turns.

Turns go in whole ranges. Server removes a range when its time is over, all its sessions have ended,
each has had no turn for the retention, and none has a hold. All this must have stayed so for a day. One session can
therefore keep a whole month. The log names it: `a session keeps its range of turns`. Nothing is removed while
a Server older than 1.7.0 is running or was running less than ten minutes ago.

After that the question, the answer and the evidence of these turns are gone from the database:

- The session stays in the lists. Reading it returns `session-turns-removed` (HTTP 410) with the time of the removal.
- [Certified answers](certified-answers.md) that came from these sessions are withdrawn, as when a session expires.
- Usage and evidence reports that reach back further have `turns_complete_from`, the time from which their turns are complete.
- Audit records and feedback keep what they have copied. They have their own retention.

**A hold keeps the turns of one session**, and with them its whole range. Use a management token:

```console
curl -X POST "$SERVER/v1/session-holds" -H "authorization: Bearer $MGMT_TOKEN" \
  -H "x-munarium-uid: records-office" -H "content-type: application/json" \
  -d '{"session_id":"ses-...","action":"set","reason":"case 7"}'
```

`"action":"end"` ends it. Server records who set and ended it, when and why. `GET /v1/session-holds` lists the
active holds, and with `?session_id=` all holds of one session. A hold does not stop a session from expiring. Once the
turns are removed, a hold is refused with `session-turns-removed`.

**After a restore** of a backup, holds that were set after the backup are missing, and removed turns are back. Start
Server without `MUNARIUM_SESSION_RETENTION_DAYS`, set those holds again, and then set the retention. Backups keep
removed turns for as long as you keep the backups.

## Files of old index versions

Before 1.7 no index file was ever removed from the artifact store. Server 1.7
removes the files that nothing uses, if `MUNARIUM_RECOVERY_WINDOW_DAYS` is set.
Before you set it, decide how long old versions must stay searchable: a version
that has not been in use for `MUNARIUM_DATASTORE_RETIRED_RETENTION` is given up, by
default after twice the sum of the session time and six hours. If sessions never
expire, which is the default, there is no default for the retention, and
nothing is given up until you set it. A session, a report or a person that uses an older
version by its ID is then refused. A version whose passages are not in PostgreSQL,
because they are only in the parts of its index or because `retireOld` removed
them, cannot be built again after that. The first search for unused files looks at all versions since
the first one, so an old installation can give up many at once. Nothing is given up before the
last older Server has stopped, and the files stay for the whole window after
that. See [Removal of unused index files](datastore.md#removal-of-unused-index-files).

## Going back to 1.6

Once migration 0104 has been applied, a fresh 1.6 process refuses to
start because its migration list lacks 0104. A 1.6 replica that stayed
up during migration can still serve requests, but it cannot restart on
that database.

Stop writes and account for changes made since the backup. Follow the
[MCP rollback steps](../ops/mcp.md#roll-out-and-roll-back-tool-sets)
and [restore the pre-upgrade backup](../ops/backup-restore.md#the-procedure)
in isolation before starting 1.6. Do not delete migration records.
Reconcile later revocations, denials and external effects before admitting
traffic. If you cannot recover the intervening changes, keep the upgraded
database and plan a compatible forward fix.
