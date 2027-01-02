<!-- SPDX-License-Identifier: Apache-2.0 -->
# Update the data of 1.6.0 to 1.7, by level

This page says what an update from 1.6.0 to 1.7 does to existing data, how long it takes,
what waits meanwhile and how long a way back exists. It covers all four
[scaling levels](../scaling/README.md). The [1.7 upgrade guide](server-1.7.md) has the
changes of behavior and settings. Read both before you start.

**The way back to 1.6 ends at the start of the update.** When the first migration is
applied, no Server of 1.6.0 can start on the database. One that runs goes on but cannot
restart. Then only the backup from before the update leads back, and everything written
since is lost.

**All data of 1.6.0 stays readable.** The migrations rewrite one table, `gate_findings`.
Every other format changes later, by itself in the background or when you ask for it.

Times on this page marked **(c)** are calculated, not measured. Only the data of a small
installation has been [updated at its size](#measured-on-the-data-of-a-small-installation). Of medium,
[a tenth](#measured-on-a-tenth-of-medium) has been updated. Rehearse on a restored copy and take the time there.

## The same order for every level

1. **Count.** Run [`migrate --check`](../ops/deployment-runbook.md#update-the-database-first) with the 1.7 image. It changes nothing
   and shows which large tables the migrations read, and their size.
2. **Update the others first.** Matrix and Lens go to 1.7 before Server.
3. **Back up** the database and the stores that belong to it, and
   [test the restore](../ops/backup-restore.md). Keep the image and the settings of 1.6.0. Leave `MUNARIUM_RECOVERY_WINDOW_DAYS`
   unset, so that no Server removes an object that this backup names.
4. **Prepare** large tables with [`migrate --prepare`](../ops/deployment-runbook.md#prepare-large-tables) while 1.6 Servers work. Prepare the audit
   records with [their own statements](../ops/clustering.md#postgresql-interaction-history). These set a date by which step 5 must be done. Both need free disk
   space: for `gate_findings` once more, for new indexes, and for the WAL of all this. The second
   index on the old audit records stays until their range is removed. After the date, 1.6 Servers cannot
   record requests until you finish the update or remove the check.
   `migrate --prepare` also builds the three indexes of findings by severity and time, without stopping writes. On
   9.5 million findings, half of them of gate rules and none of Matrix, they took 30 seconds to build and 0.7 GB. It
   warns if findings have a severity other than `info`, `warn` and `block`; the console's list of findings does not show
   those.
5. **Migrate** with `migrate`. Before this, set the [number of parts for claims](server-1.7.md#claims-in-parts) on
   every 1.7 Server, because it is read only once. End long transactions first, such as reports and
   `pg_dump`. The Helm chart does this step in `helm upgrade`.
   If the table of audit records is larger than `effective_cache_size` of PostgreSQL and not prepared, neither this
   command nor a 1.7 Server changes anything. Prepare it, or run `migrate --unprepared` in a maintenance window.
   Only the command accepts this option, so the chart cannot do it for you.
   Stop the 1.6 Servers before you run it. A 1.6 Server that keeps running cannot serve while the command works. In
   one run on the data of a small installation, with six requests a second, the command took 154 seconds: 168 of
   924 requests failed, and the longest wait was 45 seconds. Every write that had been acknowledged was stored once.
   One turn was answered with 500 after 30 seconds and was stored all the same, without its audit record. 1.6 takes
   no idempotency key for a turn, so look in the session before you send such a turn again. With the large tables
   prepared, no request failed: see [the measurement](#measured-on-the-data-of-a-small-installation).

   If the requests come with a role that does not own the tables, then after the migration and before the first
   1.7 Server takes requests, run as the owner the statements of the
   [list of rights](../ops/connection-pooler.md#the-owners-address-without-a-pooler). They cover the tables that
   the migration added and include this one, with your schema and role in place of `public` and `munarium`:

   ```sql
   GRANT EXECUTE ON FUNCTION public.create_collection_partition(text) TO munarium;
   ```

   Until then 1.7 Servers refuse to create a collection. With the Helm chart, run `migrate` by hand first and
   upgrade the chart after the grant. A 1.6 Server beside them does not use the function: it makes a partition by
   its own statement, which only the owner of `collection_chunks` or a member of that role can run, as before
   the update.
6. **Replace the Servers** one after the other. Both versions may run side by side, with
   the limits [below](#while-both-versions-run). Make this time short.
   On Kubernetes, read first about [requests while 1.6 pods end](#requests-while-16-pods-end-on-kubernetes).
7. **Use what is new** only when no 1.6 Server is left.

## Your level

| | Small | Medium | Large | Extra large |
|---|---|---|---|---|
| Prepare (step 4) | not needed if a pause of some minutes is acceptable, except for large audit records (step 5) | yes | yes | yes |
| Requests that wait in step 5 if you **prepared** | for moments | for moments | for moments | for moments |
| Total work under locks if you did **not**, without the audit records (c) | 1 to 4 minutes | 10 to 39 minutes | 0.7 to 3 hours | 6 to 22 hours |
| The same for 30 days of audit records (c) | 6 to 28 minutes | 1 to 5 hours | 5 to 23 hours | 33 to 163 hours |
| How to migrate | the first 1.7 Server does it at its start unless step 5 says otherwise, or step 5 | step 5, or the job of the chart | as medium, with a `--timeout` of Helm that is long enough | run `migrate` by hand, see that it is complete, then upgrade the chart |
| Parts for claims, `MUNARIUM_CLAIM_PARTS` (c) | 16, the default | 16 | 32 | 192 |
| Replace the Servers | one Server: a short stop | one after the other | serving Servers and builders one after the other | the same, zone by zone |
| Indexes | nothing to do | nothing to do | build again in parts, before you use search Servers | the same, largest collections first |

"For moments" means: each change waits at most 2 seconds for a table in use, is undone and
starts again after a pause of 5 seconds. It holds for the tables that the two preparations
cover. The migrations 0125, 0127, 0157 and 0161 read four further tables, which are
normally small: `extraction_cache`, `bulk_upload_files`, `source_retention` and
`retrieval_node_snapshots`. Look at their size in step 1.

The parts for claims are enough for five years at the full load of the level, with one
claim for each write, lineages of similar size and at most 100 million claims in a part. Count your own claims.

### How the times are calculated

They assume one year at the [full load of the level](../scaling/README.md#the-four-levels) and an unprepared database.
1.6 never removes rows from these tables, so count your own rows and multiply:

| Migration | Rows of | Seconds for a million rows (a) | What waits |
|---|---|---|---|
| 0118 | `gate_findings` | 2.2 to 10 | writes of facts that record a finding, reviews |
| 0104 | `mcp_invocations` | 0.6 to 3 | MCP calls, new tokens, and every request with a token if `MUNARIUM_TOKEN_REVOCATION_CHECK` is on |
| 0121 | `access_tokens` | 1 to 5 | new tokens, and every request with a token if `MUNARIUM_TOKEN_REVOCATION_CHECK` is on |
| 0162 | `access_tokens`, `idempotency_keys` | 1 to 3 | new tokens, writes with an idempotency key |
| 0145 | `anchors`, `promises`, `mesh_counters` | 1 to 3 | every write of facts |
| 0184 | `gate_findings` | 1 to 3 | writes of facts that record a finding |
| 0142 | `interactions` | three reads of the table at the speed of your storage | every audited request |

0114, 0116 and 0138 build indexes on `mcp_operations`, `runbook_runs`, `index_build_jobs`
and `command_receipts`, and 0175 on `index_versions`, `index_artifacts`, `index_build_attempts`
and `source_retention`. The levels give no row counts for these. In
[one test](server-1.7.md#allow-for-blocked-queries) four indexes on tables with a million rows each took 4.3 seconds.
With a million narrow test rows in each of its four tables, 0175 took 9 seconds without preparation and under
0.1 seconds with it.

### Measured on the data of a small installation

Two updates of the same data: 91 million rows with one year of history, 22 million audit records among them. The
audit table has 15 GB, and 61 GB with the bodies that PostgreSQL stores beside it. The Server was a debug build on
48 processors with an NVMe disk, other work ran on the machine, and a 1.6 Server answered six requests a second.
One run each way gives no upper limit for your machine.

| Migration | Calculated for small, not prepared | Measured, not prepared | Measured, prepared |
|---|---|---|---|
| 0118 | 0.3 to 1.6 minutes | 45 seconds | 1 second |
| 0104 | 0.1 to 0.5 minutes | 4 seconds | under 0.5 seconds |
| 0121 | 0.1 to 0.5 minutes | 2 seconds | under 0.5 seconds |
| 0162 | 0.1 to 0.3 minutes | 3 seconds | under 0.5 seconds |
| 0145 | 0.2 to 0.5 minutes | 3 seconds | under 0.5 seconds |
| 0142 | 6 to 28 minutes | 94 seconds | under 0.5 seconds |
| All migrations | | 153 seconds | 2 seconds |
| The stop: `migrate` from start to end | | 154 seconds | 4 seconds |
| Requests that failed in the stop | | 168 of 924 | none |
| The longest wait of a request | | 45 seconds | 0.7 seconds |

0142 was faster than calculated because the calculation counts the bodies, and its three reads do not touch them.

The prepared run did this before the stop, while the 1.6 Server answered: the audit index 77 seconds, the audit
constraint 3 seconds, its check 26 seconds and `migrate --prepare` 155 seconds. No request failed, and none waited
more than 0.4 seconds. The database grew from 100 to 105 GB, and the preparation and migration wrote 10 GB of WAL.

### Measured on a tenth of medium

Two updates of the same data: a tenth of a medium installation, 90 million rows, 22 million audit records among
them, in a database of 100 GB. The Server was a debug build on 48 processors with an NVMe disk, other work ran on
the machine, and a 1.6 Server answered six requests a second. One run each way gives no upper limit, and these
runs do not say how long medium takes at its full size.

| | Measured, not prepared | Measured, prepared |
|---|---|---|
| 0118 | 54 seconds | 1 second |
| 0104 | 4 seconds | under 0.5 seconds |
| 0121 | 2 seconds | under 0.5 seconds |
| 0162 | 3 seconds | under 0.5 seconds |
| 0145 | 4 seconds | under 0.5 seconds |
| 0184 | 24 seconds | under 0.5 seconds |
| 0142 | 126 seconds | under 0.5 seconds |
| All migrations | 218 seconds | 2 seconds |
| The stop: `migrate` from start to end | 221 seconds | 4 seconds |
| Requests that failed in the stop | 281 of 1,326 | none of 24 |
| The longest wait of a request | 53 seconds | 0.8 seconds |

The failed requests of the run without preparation were answered with 409 or 500, and the MCP searches among them
with a problem in the answer. None of the refused writes was stored by its first attempt.

The prepared run did this before the stop, while the 1.6 Server answered: the audit index 105 seconds, the audit
constraint 0.2 seconds, its check 26 seconds and `migrate --prepare` 275 seconds. One of 2,436 requests failed, a
write answered with 409 that succeeded when sent again, and none waited more than 1.3 seconds. The database grew
from 100 to 105 GB and took 11 GB of WAL; without preparation it grew to 102 GB and took 6 GB. The prepared run
was made before 0175 existed; on the rows of these data 0175 takes under 0.5 seconds.

The preparation at the full size of medium, large and extra large has not been measured. It does its work beside
your users, in small parts, and can take hours there. Watch free disk space, the WAL and the delay of replicas.

## What happens to each kind of data

| Data | When it changes | What you do |
|---|---|---|
| Facts | After the start, Server [checks the stored claims](server-1.7.md#check-that-stored-claims-can-be-read) without changing them | See that `munarium_claims_checked` is 1. Until then reads with a limit stay slow |
| The table of facts | In the background, after that check and ten minutes after the last 1.6 Server is gone, Server divides it [into parts](server-1.7.md#claims-in-parts). No row is written again | Choose the number of parts before step 5. See that `munarium_claim_parts` is not 0 |
| Findings, lineage numbers | In the migration, or in the preparation | Nothing |
| Audit records | In the migration, the old rows become the oldest time range. No row is written again | Prepare. Removal of old ranges stays off until you set a retention |
| Bodies of audit records | Never for existing rows. They stay in PostgreSQL until their range is removed | To store the bodies of future ranges in an object store, [enable it](../ops/clustering.md#enable-object-storage-for-future-ranges) after the update |
| Session turns | In the background, ten minutes after the last 1.6 Server is gone. No row is written again | [See that it is done](server-1.7.md#session-turns-in-ranges) |
| Indexes of words | Never by themselves. An old index stays one artifact and is read as before. The next build makes [parts](datastore.md#indexes-in-parts) and stores [only changed documents](datastore.md#changed-passages-in-postgresql) | From large on, build each collection again after the update |
| Exact indexes, cited text of PDF and Word | Never by themselves. 1.7 records where the cited text stands in the file, so such an index gets a new identity. The index of 1.6 keeps working, and its citations have no rectangles | The first build that somebody requests after the update reads every document of the collection again, so plan its time like that of a first build. Text that a document service returned and vectors of unchanged chunks are taken from the version before, if the other build settings are the same |
| Passages in PostgreSQL | Never by themselves | A very large collection can keep them [only in the parts of its index](datastore.md#passages-only-in-the-parts-of-an-index), from its next build on |
| Indexes of learned vectors | As above, but the datastore cannot serve an artifact that 1.6 made. PostgreSQL serves the collection until then | Build these collections again before you let the datastore serve them |
| Document dates | Never for existing index versions. A date filter on one is refused | Build again, then use dates |
| Originals | Never by themselves. They stay where they are | [Move them](source-stores.md) only after the update |
| Quotas and budgets | Existing rows stay. The totals of a day are made when it is first used | Set new limits after the update |
| Tokens | Existing tokens stay valid. New fields are empty | Issue tokens with new limits after the update |
| Extraction defaults | Stay as they are until you accept the new ones | [Review them](document-intelligence.md#review-document-defaults) |

## While both versions run

- The audit report of 1.6 reads and sorts all audit records for each page. On the data of a small installation,
  with 22 million records, one page took 30 to 45 seconds. 1.7.0 reads them in the order of an index, so ask a
  1.7 Server for this report.
- New index versions stay complete until the last 1.6 Server is gone, so that it can read
  them. An index in parts would be refused by 1.6.
- 1.6 does not know the new access limits. It accepts a token with a list of MCP tool sets
  and **ignores the list**, and it applies none of the new quotas and provider limits. So
  issue such tokens and set such limits only after step 6.
- 1.6 refuses tokens signed with EdDSA.
- Appends of a 1.6 Server to a lineage with many concurrent writers can take much longer than usual. Keep the
  time with both versions short, or lower the write load on busy lineages.
- On PostgreSQL with default settings a 1.6 Server cannot index a collection of about 12,500 documents or more:
  it stops with `out of shared memory`. 1.7 can. Leave such builds to the 1.7 Servers.
- During a move, a pause or a restore of originals, 1.6 cannot write them. Start none
  before step 6 is done.
- A 1.6 Server that stops cannot start again. Have enough 1.7 Servers ready before
  you begin.

## Requests while 1.6 pods end, on Kubernetes

A 1.6 Server closes its listeners as soon as its pod is told to end, and the 1.6 chart adds no delay. Kubernetes
can still send such a pod requests for some seconds, and they are refused or time out while connecting. This
happens at every rolling restart of 1.6, also without an update. Such a write did not reach Server: send it again
with its idempotency key.

To keep the old pods serving for those seconds, add a delay before the update, in a quiet period. This patch restarts
the 1.6 pods itself, and that restart can lose requests like any other:

```bash
kubectl -n <namespace> patch deployment munarium-server -p '{"spec":{"template":{"spec":{"containers":[{"name":"munarium-server","lifecycle":{"preStop":{"sleep":{"seconds":10}}}}]}}}}'
kubectl -n <namespace> rollout status deployment/munarium-server
```

Then update. In one trial on Kubernetes 1.34.11, with two pods and one write and one read every half second, no
request failed with the delay; without it, 9 did.

The delay stays on the 1.7 Deployment, and the 1.7 chart has a delay of its own: `shutdownDelaySecs`, 10 seconds by
default. The two add up. A serving pod that is told to end then waits 10 seconds in the added delay, answers for 10
more seconds, and then finishes the requests in progress for up to 20 seconds (`MUNARIUM_SHUTDOWN_GRACE_SECS`). That
is 40 seconds, the whole termination grace that the chart gives the pod, so nothing is left: a request that uses all
of the 20 seconds can be cut off. With Code Mode the grace is longer than these times by 5 seconds. Remove the added
delay when no 1.6 pod is left (this removal was not tried):

```bash
kubectl -n <namespace> patch deployment munarium-server --type=json -p '[{"op":"remove","path":"/spec/template/spec/containers/0/lifecycle"}]'
```

The `sleep` action needs Kubernetes 1.30 or later. The images have no shell, so an `exec` action does not work.

## Ways back

| From | To | How |
|---|---|---|
| 1.7 | 1.6.0 | [Restore the backup](server-1.7.md#going-back-to-16) from before the update. Later writes are lost |
| A prepared database that is not migrated | 1.6.0 | Nothing to do. 1.6 Servers run and start on it. Remove the date of the audit preparation [as described](../ops/clustering.md#postgresql-interaction-history) |
| Indexes in parts | One artifact for each version | `MUNARIUM_DATASTORE_PART_PASSAGES=off`, then build again |
| Passages only in the parts of an index | Passages in PostgreSQL | `MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM=off`, then [build again](datastore.md#passages-only-in-the-parts-of-an-index) |
| Audit bodies in an object store | In the row, for new ranges | `munarium-server audit-bodies inline`. Keep the store for the ranges that use it |
| Only changed documents | Complete index versions | `MUNARIUM_INDEX_CHANGED_ROWS_FROM=off`, then build again |

## See that it is complete

- `migrate --check` prints an empty list `pending`.
- `munarium_claims_checked` and `munarium_session_ranges_ready` are 1, and
  `munarium_claim_parts` is not 0.
- Every Server reports the new version at `/version`.
- Facts, earlier points in time, disputes, audit records, sessions and searches give the
  same answers as before. [`update_check.py`](../../tools/update_check.py) does this comparison for test data, from
  the image of 1.6.0 to an image of your choice, on a machine with Docker and Python:

  ```bash
  python server/tools/update_check.py --new iokaio/munarium:<new-tag> \
    --prepare --way-back --receipt update.json
  ```

  It works in its own containers and never touches your database. Raise `--gate-findings`,
  `--access-tokens`, `--interactions` and `--mcp-invocations` to your own row counts to see
  the time of each migration on your hardware.

## If you built a Server from `main`

Five migrations changed after they had been on the branch `main`. Such a database
[keeps working](../ops/deployment-runbook.md#a-database-from-a-build-of-main). Databases of the release 1.6.0 are not concerned.
