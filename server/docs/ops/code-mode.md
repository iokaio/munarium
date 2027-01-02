<!-- SPDX-License-Identifier: Apache-2.0 -->
# Operate Code Mode

Use `compute_evidence` to run one synchronous JavaScript arrow function over
one sealed CSV table. A client first calls `describe` for the manifest, column
declarations, limits and artifact hash. It then calls `run` with the evidence
ID, that hash and the program. See the [worked example](../../../docs/roadmap/codemode.md#one-worked-example).

**Availability in Server 1.7.0.** The default Server build includes
`compute_evidence` and its connection to a separate worker. An unconfigured installation
keeps MCP off. Existing MCP clients see the same tools until an operator
configures a worker, enables a set containing the tool and turns on the tenant
switch. The built-in `evidence` set and the switch both start off. The caller
also needs the set grant and scopes below. An operator can also allow
[large tables](#large-tables), which have checks of their own. The rest of
this guide covers the standard profile.

The Tool sets page shows the Code Mode panel and the available tool and set
even before a worker is configured. Leave all four worker settings unset
or supply them together. Server rejects partial settings even with MCP off.

For a custom build without the tool, use
`cargo build --locked -p munarium-server --no-default-features` from `server/`.
An empty Docker `FEATURES` argument only omits extra features such as
`vector-diskann`. Cargo defaults still apply. The image build checks that
the Server executable contains the worker's Run method path.

Release requires containment review, a second safety review and evaluation
with real clients on the final image. See the [release checks](../../../docs/roadmap/codemode.md#before-the-tool-can-be-released).

## Read the declarations

The catalog description is fixed across tenants.

> Compute over one sealed evidence table. If a required fact, period or weight is missing, say the table cannot answer. Never substitute a similar column or assume zero. Call with mode "describe" to get the table's hash, declarations and limits. Then call with mode "run" and a JavaScript arrow function `(rows) => result`. The function runs once, synchronously, with no imports, network, clock or randomness. Return a JSON value. Program errors include a line number when it is known. If describe returns next_column_offset, call describe again with column_offset set to that value and the same artifact_hash. Work depends on the cells you read. Get column names once from the first row. Use `Object.values(r)` for whole rows. Copying rows with `{...r}`, `Object.entries` or `JSON.stringify` costs several times more.

For the first `describe`, send only `mode` and `evidence_id`.
`total_columns` counts all columns. A wide table can return several pages
of complete column declarations. Each page includes coverage and limits.

When `next_column_offset` is present, keep the same `evidence_id` and
`artifact_hash` and send its value as the nonnegative integer `column_offset`
in the next `describe`. Each page is bound to the hash. Stop when the reply
omits `next_column_offset`. If the hash differs, discard the partial list
and start again. For `run`, send `mode`, `evidence_id`, `artifact_hash` and
`program`. Paging changes only what the client sees in `describe`. The
program can still read the entire sealed table.

An offset at or beyond `total_columns` gives `invalid-input`. Read
`limits.column_declaration_bytes` for the page budget. From the configured
MCP result limit, Server subtracts 8,192 bytes for the fixed response,
the encoded coverage and the encoded JSON-RPC ID (at least 1,024 bytes).
Both the escaped text and `structuredContent` copies count against the
remaining budget. Server never splits a declaration. If one declaration
including its comments cannot fit on a page of its own, both modes return
`evidence-not-computable` with reason `column_name_too_long` and limit
`column_declaration_bytes`.

Server includes every denied column name in `coverage`. With the default
reply limit of 262,144 bytes, a table like the two-column worked example fits 485 denied
names of 256 ASCII digits each. That leaves 873 bytes for the program's JSON
output. With 486 names, every `describe` page and `run` returns
`result-too-large` before contacting the worker. The error gives the name
count and the required value of `MUNARIUM_MCP_RESULT_MAX_BYTES`. Longer
declarations or names that require escaping can lower the count. Read
`limits.output_bytes` in `describe` for the output limit on this table.

## What a result means

A computed number can hide a missing fact. Check that the table covers the
requested period and includes the facts and weights the question requires.
If it does not, say what is missing. Do not substitute a similar column or
assume that an absent period means zero activity.

In a test on fictional tables with the standard profile, six questions
asked for facts the tables could not supply. Two small models each saw
each question under two protocol revisions, giving 24 trials per method.
With the original Code Mode description, the models gave five confidently
wrong answers and three wrong answers marked uncertain. With paging,
they gave neither kind of wrong answer.

In a later test, the driver added the warning about missing facts to the
tool description. On the same six questions, the models gave seven
confidently wrong answers and two wrong answers marked uncertain in 24
trials. On 24 new questions with missing facts, the models gave 40
confidently wrong answers in 96 trials with the original wording and 32
in 96 trials with the warning. The original wording came first in each
pair. The warning did not prevent mistakes on either set.

A successful result is marked `derived: true`. It identifies the sealed
artifact, program, worker and result by digest. Server checks the caller's
access and records the worker's report. The worker verifies the input and
counts all records. A program can skip rows, misread units or return an
incorrect answer. JavaScript `Number()` can round large integers and decimal
fractions. Repeat a successful computation with the same bytes, program,
worker version and limits to compare result digests.

A client can supply the wrong evidence ID. It can also return rows verbatim
within the output limit. Grant Code Mode only to a caller allowed to see
those rows. Treat output as untrusted data. Keep it out of governed figures.
Check `coverage` for excluded rows, denied columns and masking. A null field
means the manifest did not say. A truncated table is refused.

### Check what the table can answer

A program can return a correct number for a question the table cannot
answer. Adding up charges tells you how much was billed. It cannot tell
you how much customers paid. Server cannot detect a missing business
meaning. Check the declarations, the source and the period before relying
on a result. A zero may mean that no rows matched.

A successful run can include an optional `calendar` field alongside
`result`. The worker builds it from the authorized table while checking
the CSV, independently of the rows the program uses. It leaves the result
and its hash unchanged. Each entry in `calendar.columns` identifies a
declared date column by its zero-based `column` position. Under `years`,
each `year` lists the distinct `months` observed, numbered 1 through 12.
`missing` counts nulls and `invalid` counts other values that are not
valid dates in `YYYY-MM-DD` form, including empty strings.

The summary covers at most the first four date columns and the first
eight distinct years encountered in each. `overflow` marks a column with
more years. `calendar.incomplete` is true if a date column or year was
omitted or any reported column has missing or invalid dates. Even a full
list only describes observations in this table. A month with one row
does not establish that the whole month was supplied.

The summary can be absent when the table has no declared dates, the
worker predates this feature or the existing size limits leave too little
room. Treat absent coverage as unknown.

## Install the worker

For Kubernetes, follow the [Helm instructions for the compute worker](../../deploy/helm/munarium/README.md#compute-worker).
For local development, add the [Code Mode Compose file](../../docker-compose.code-mode.yml)
to the base Compose file. If you generate the certificates yourself, use
[`munarium-server tls-init --client`](../guides/transport-security.md#docker-desktop-without-compose)
for the certificate Server presents to the worker.

1. Upgrade **every** Server replica that accepts MCP requests. Apply the
   Server migrations on PostgreSQL. Keep the tenant switch off during the
   rollout. An older catalog omits the tool from stored operator sets and
   cannot serve the new built-in set. Older replicas may reject a file with
   new names or fields at startup.
2. Deploy the matching Linux compute worker on the private service network.
   Pin its image by digest. Use a platform qualified for the release, with
   process and memory limits and an enforced network policy. Linux must
   provide procfs with `/proc/thread-self/children`, `close_range` and
   seccomp. Check that the kernel enables `CONFIG_PROC_CHILDREN`. Only Server
   should reach the worker. Deny outbound connections from the worker.
   Give it no storage, database, API or caller credentials.
3. Configure mutual TLS. Give each side its own certificate and private key
   plus the trusted CA certificate. The worker's DNS name must match the
   Server URL used to reach it. The Server certificate must carry the client
   DNS name expected by the worker. Keep keys in mounted secret files.
4. Configure every Server replica as below and restart it. Open
   **Access and audit → Tool sets** on each replica. Confirm that Code Mode
   shows the expected worker version and that the worker is reachable.
   The version identifies the executable including the guest. It differs
   from the container image digest.

On the worker, set `COMPUTE_CA_FILE` to the PEM trust bundle for
Server's client certificate. Set `COMPUTE_CERT_FILE` to the worker
certificate chain and `COMPUTE_KEY_FILE` to its private key.
`COMPUTE_SERVER_NAME` is required. Set it to the exact DNS name in
Server's client certificate. The worker rejects a wildcard alone and a
different name even if the same CA signed both certificates. `COMPUTE_BIND`
defaults to `0.0.0.0:50052`. Restrict access to the private network.
Keep the unauthenticated `COMPUTE_OPS` listener on loopback (default
`127.0.0.1:9091`). Use `worker live` and `worker ready` to check it.
A busy worker can still be ready.

The worker keeps at most 64 unfinished handshakes, each for at most
3 seconds. When all places are taken, a new connection replaces the oldest
unfinished one once it is at least 50 milliseconds old. Up to 1,024 more
connections wait in the listen queue. Once the worker accepts a certificate,
it never closes that connection to make room. A caller that can reach the
port can still fill the queue or saturate the network. The kernel can
then drop new connections from Server too. Restrict access with a network
policy or a private Docker network.

Server reconnects when a worker disconnects. A call can accept another
offer until it is sealed. Once sealed, its program is never retried.

Replace each certificate and key together. Overlap the old and new trust
roots during CA rotation. Server reads its files for each new connection.
The worker reloads its files every two seconds for new connections.
An invalid replacement marks it unready. Check readiness after rotation.
Existing calls keep their original connections. Replacing the files at
the same paths requires no restart.

Size each worker for the expected mix of standard and large runs.
Each child has an 8 MiB stack limit and core dumps disabled.
The worker samples the Linux high-water mark (`VmHWM`) and the page tables
(`VmPTE`) during execution.
Allow at least 0.5 CPU per concurrent standard run. A slow CPU
can cause `compute-timeout`. No partial result is returned. On shutdown,
allow more than 15 seconds for the worker to drain admitted requests and
finish cleanup before forcing termination.

## Worker settings

Configure all four worker settings together. Leave all four unset to run
without a worker. Partial configuration prevents startup. An unreachable
worker can leave Server running and the tool listed. A listing checks
configuration and never waits for a worker probe.

| Setting | Value on Server |
|---|---|
| `MUNARIUM_COMPUTE_URL` | Private HTTPS origin, for example `https://compute:50052` |
| `MUNARIUM_COMPUTE_CA_FILE` | File containing the CA certificate trusted for the worker |
| `MUNARIUM_COMPUTE_CERT_FILE` | Server client certificate file |
| `MUNARIUM_COMPUTE_KEY_FILE` | Server client private key file |

The queue name defaults to `default`. Server
registers the policy in PostgreSQL before serving MCP. Replicas with the same policy revision
must agree on the inputs, including the per-Server allowance when the length is
automatic. A successful registration enables the matching queue, including
one previously registered for connections only. No database command is
needed to start it. The installation and tenant switches and grants below
still govern use. With an explicit queue length you can change the MCP
request pool without changing queue policy.
All connections use protocol 2.

| Setting | Default and scope |
|---|---|
| `MUNARIUM_COMPUTE_QUEUE` | `default` within the deployment environment |
| `MUNARIUM_COMPUTE_CONNECTIONS` | `16` per worker, including overlapping connections during updates and rotation. Allow two per serving Server including rollout surge. |
| `MUNARIUM_COMPUTE_POLICY_REVISION` | `1` for the first [queue policy](#changing-queue-policy) |
| `MUNARIUM_COMPUTE_QUEUE_LENGTH` | `0` derives the queue length from live Servers times a quarter of each Server's MCP request pool, rounded down with at least one place per Server |
| `MUNARIUM_COMPUTE_QUEUE_TENANT` | `0` gives each tenant a quarter of the queue, rounded down with at least one place |
| `MUNARIUM_COMPUTE_TOKEN_RUNS` | `0` gives each token a quarter of its tenant's share, at least one, from enqueue through execution and cleanup |
| `MUNARIUM_COMPUTE_WAIT_MS` | `30000` milliseconds of waiting, separate from execution time |

Both waiting and claimed runs occupy places. A single tenant can use the
entire queue when you set both lengths to the same positive number. For an
application token shared by many users, set the token limit to the number
of concurrent calls the application may make, up to the tenant limit.
Server rejects a tenant limit above the queue length and a token limit
above the tenant limit. An explicit child limit sets a floor for an
automatic parent. Keep enough MCP requests free for other tools.

The queue counts live and unconfirmed Servers in the deployment, excluding
dedicated builders. A heartbeat remains in the count for ten minutes after
expiry by database time. An orderly sign-off removes it immediately. The
next refresh adjusts the target. Once the target falls, new admissions
respect it immediately. Existing runs keep their places. The next refresh
retires freed surplus places. The target has a minimum of one Server.

On the worker, match `COMPUTE_QUEUE`, `COMPUTE_ENVIRONMENT` and
`COMPUTE_CONNECTIONS` to the Server queue, deployment environment and
connection budget. Names must be trimmed and contain 1 to 1024 UTF-8 bytes.
Use a headless Service or a Compose alias that returns all worker addresses.
The service name must appear in the worker certificate. Server dials each
address with that name and refreshes discovery on disconnect and every
three seconds. A load-balanced virtual IP can expose just one worker.
The Control request maximum is 4096 bytes. Replies allow the greater of
4096 and 32 plus 18 bytes per configured connection. The worker's budget
limits simultaneous links to 16 by default. Leave room for rolling updates.

Use the same connection budget on Server and worker. Count the maximum
serving pods (the autoscaler maximum when enabled) plus rollout surge.
With one surge pod, 12 Servers need 26 connections per worker and 50
need 102. The latter adds 172 MiB over the 16-connection floor at 2 MiB
per extra connection.

Queue connections last up to 600 seconds. Server starts a replacement
after 540 seconds so bound runs can finish on the original connection.

Both ends check their identity and trust roots every two seconds. A valid
change stops new bindings on the affected streams. Redials spread over
ten seconds. Bound runs can finish and report cleanup on the original
stream, which closes within 60 seconds of detecting the change. A failed
file reload is logged and leaves existing connections intact. Replace the
files as a complete set and verify that the new connections succeed.

For PostgreSQL originals, half of `MUNARIUM_DOWNLOAD_DISK_BYTES` must
cover the largest enabled table. Set at least 64 MiB total for standard
tables or 512 MiB with large tables. Object storage needs no staging share.
If migrations run as a separate role, grant the Server role access to the
queue tables, the queue identity and arrival sequences, the deployment
heartbeats and the v2, v3 and v4 queue functions. Workers get no database role.

Set `MUNARIUM_MCP=enabled` and `MUNARIUM_MCP_TOOL_SETS=enabled`.
Follow the [MCP authentication and gateway instructions](mcp.md#enabling-it).
With a worker configured, `MUNARIUM_MCP_RESULT_MAX_BYTES` must be at least
106496 bytes. This setting limits the whole reply. Coverage and other
metadata must fit too. See the [Server settings reference](../reference/settings.md)
for the ordinary MCP defaults.

### Waiting for a worker

A worker offers room when the program and table fit its remaining resources.
Server holds the caller and program in memory. PostgreSQL holds references,
sizes and digests for ordering and recovery. A replica can only send work
for its own callers. Losing that replica ends those calls. The database
records the outcome, but another replica cannot resume the program.

The wait includes evidence preparation. PostgreSQL tables are staged
before a worker can claim them. Object reads start after admission.
With the default 30-second wait, allow at least 45 seconds for a standard
request or 75 seconds for a large request, plus network time on clients
and gateways. When the call deadline exceeds the execution budget, Server
reserves 15 or 45 seconds for execution and uses the remaining time for
the queue, up to the configured wait. With a shorter or equal deadline,
waiting and execution share the available time. A prompt start can still
succeed. Exhausting the call deadline returns `compute-timeout`.
Disconnecting while waiting cancels the call and frees its place.

A worker reservation gives Server up to two seconds to claim the run.
The clock starts in PostgreSQL before the reservation commits. A disk
stall of two seconds or longer can expire a claim before Server sees it.
For example, after a two- to four-second stall, recovery returns the same
invocation to the queue if the owning Server is still live and the wait
has time left. A new reservation can then serve it once. The expired claim
cannot start a second execution. A long stall can exhaust the wait itself.

For sustained queue traffic, put the PostgreSQL write-ahead log (WAL)
on a dedicated disk. Keep other heavy writers off the data disk as well.
If a managed service controls disk placement, reserve write capacity for
the database that other workloads cannot consume. Monitor write latency
and disk queue length alongside PostgreSQL waits for `WALWrite`, `WALSync`
and `DataFileExtend`. Storage stalls can delay commits even when the
database has CPU capacity to spare.

**Queue sizing example.** A [scripted trial](../../tools/compute_queue/README.md)
met the target of 300 completed runs per second for one tenant when other
work did not stall WAL writes. PostgreSQL 16 had four CPUs and synchronous
commits. Four driver processes simulated 16 Servers and 32 workers with
eight places each. The initial queue held 128 jobs. Each trial offered 315
runs per second and measured 120 seconds after a ten-second warm-up.
The trials measured queue SQL, excluding evidence reads and program
execution. The delay column shows the measured time added before each SQL
call. Pending counts are the medians of the first and last 30 seconds.

| Disk activity | Delay median / p95 (ms) | Completed runs/s | SQL calls/s | Database CPU | Pending | Expired claims |
|---|---:|---:|---:|---:|---:|---:|
| Other writers | 1.628 / 2.217 | 315.017 | 2,520.017 | 44.0% | 10 to 10 | 0 |
| Other writers | 2.791 / 3.562 | 310.658 | 2,485.600 | 45.6% | 18 to 1,796.5 | 7 |
| Quiet | 2.552 / 2.933 | 314.975 | 2,519.883 | 37.5% | 12 to 11 | 0 |
| Quiet with a one-second database pause | 1.538 / 1.924 | 315.000 | 2,520.000 | 38.0% | 9 to 9 | 0 |

The second busy-disk trial failed because pending work grew and seven
claims expired. Each affected invocation completed once. In the pause trial
the median backlog over the first 15 seconds was eight. Pending work
returned to eight within 0.78 seconds of the resume request.
The driver returned expired claims immediately. Server
waits for its next recovery pass, so a caller can wait longer.

With the same queue setup and quiet storage, the following trials measured
one tenant and 16 tenants with even arrivals. Target, offered and completed
rates are in runs per second. CPU is the share of the four database CPUs
used during the measurement interval.

| Tenants | Target | Offered | Completed | Added delay median / p95 (ms) | Database CPU | Pending | Expired claims |
|---|---:|---:|---:|---:|---:|---:|---:|
| 1 | 400 | 420 | 420.000 | 1.570 / 1.966 | 49.18% | 12 to 12 | 0 |
| 16 | 300 | 315 | 315.008 | 1.558 / 1.909 | 36.49% | 9 to 9 | 0 |
| 16 | 400 | 420 | 420.017 | 1.554 / 1.945 | 47.33% | 12 to 11.5 | 0 |
| 16 | 500 | 525 | 524.975 | 1.607 / 2.063 | 61.07% | 15 to 16 | 0 |

The 500 runs per second trial exceeded the 50% CPU usage ceiling that keeps
half the database CPU budget free. Higher rates were not run. With four
database CPUs, queue SQL met the 400 runs per second target within that
budget. The [extra-large level](../scaling/README.md#the-four-levels) calls
for 150 runs per second over an hour and 300 at the ten-minute peak. Choose
database processors for the combined load and check that half the CPU
budget remains free under representative storage activity.

A full queue, a tenant or token at its limit, or an expired wait with a linked worker returns
`overloaded` with a retry hint. Nothing ran. If no compatible worker is linked when the wait expires,
Server returns `compute-unavailable`. A worker that refuses before
`Ready` can return the claim for a later attempt. After `Ready`, Server
rechecks the evidence, rights, switch and credential under lock and commits
a record that prevents reassignment. Only then can it send `Open`, the
program or the table. If Server stops between commit and transmission,
the run is lost. It is never sent a second time. Server checks authority
again before release. Inspect the invocation before resubmitting an
uncertain outcome. A new request creates a new invocation.

### Changing queue policy

Each Server in the queue reserves [one primary connection](clustering.md#pool-math)
for claim lookup and the owner heartbeat, and two for the reservations of the
worker. The transaction that checks
authority and seals a run uses a separate share of the existing budget.
For example, a budget of 10 gives two seal connections and eight ordinary
request connections. A full request pool cannot delay a granted claim.
A cancelled claim discards its connection. The pool replaces lost
connections and never retries a claim on the request pool.
A reservation waits when commits do, for example with a synchronous standby
that is lost, so reservations use their two connections and none of the request
pool. A reservation or drain waits at most 250 ms for a lock, and the worker asks
again. One that the Server gave up keeps its connection until PostgreSQL
answers, at most 30 s, so that no more than two of them wait there in that time.
The limit frees the connections after the loss of a primary. While a standby
stays away longer, PostgreSQL can hold beyond the plan at most one waiting
reservation of each worker: the next ones end on that worker's row lock. Worker capacity updates and recovery stay on the request pool.
With transaction pooling, also allow enough backends for the dedicated clients.

Set `MUNARIUM_COMPUTE_POLICY_REVISION` to a higher positive integer
when changing the queue length, tenant share, token limit or wait.
With automatic length, also raise it when changing the MCP request
pool size per Server. An explicit length is independent of that pool.
The revision defaults to 1 and cannot exceed 9223372036854775807.

Roll out the new settings and revision together. The first Server with
the higher revision installs the policy in PostgreSQL in one transaction.
Running Servers use the stored limits for new admissions without restarting.
New calls take the stored wait. Existing calls keep their places and
deadlines. Larger limits apply immediately. After a reduction, the queue
refuses new admissions at the lower limit and retires surplus places as
they become free.

A Server with the same revision and different inputs refuses to start
and names the settings to reconcile. A Server with a lower revision
logs both revisions and joins under the stored policy. To restore old
values, deploy them with a revision higher than the current one. Rolling
back the image alone keeps the current policy.

## Enable one tenant

Open **Access and audit → Tool sets** as a management operator for the
tenant. The Code Mode panel shows the installation settings, worker,
tenant switch, last operator and the state of the built-in `evidence` set.
On an installation with PostgreSQL and no tool-set file, follow these steps.

1. Enable `evidence`. Review the change, give a decision ID and type the
   name shown to confirm. The route is `POST /mcp/evidence`. It contains
   `get_evidence` and `compute_evidence`. You can also put `compute_evidence`
   in an operator set of up to seven tools. The `research` set at `POST /mcp`
   keeps its six tools and cannot include `compute_evidence`.
2. Review turning Code Mode on, enter a decision ID and confirm the displayed
   switch name. The decision applies to every enabled set containing the tool
   in this tenant. Review the current state again if another operator changed
   it first. **Switch history** shows changes and decision IDs. The upgrade
   introducing the switch leaves it off. Subsequent upgrades keep your choice.
3. Issue a capability token naming the desired set in `mcp_sets`. Include
   `research` explicitly if the token also needs the default route. A token
   with no set claim can enter only `research`. Upgrades do not add grants.
4. Check **Credential preview** for that token at the selected URL. The
   preview uses the listing on this replica. It shows tool schemas and
   refusals. It neither runs a program nor reads evidence rows.

| Grant | What it permits |
|---|---|
| `mcp_sets: ["evidence"]` | Entry to the enabled `evidence` set |
| `mcp` | Use of MCP with an appropriate set grant |
| `evidence_read` | Reading authorized evidence with `get_evidence` |
| `evidence_code` | Both modes of `compute_evidence`, together with `mcp` and `evidence_read` |
| `evidence` | Sealing evidence and reading it on native routes. This scope alone opens neither `get_evidence` nor `compute_evidence` over MCP. |

Application and delegated grant tokens cannot use Code Mode because they cannot carry the required named tool set claim.

Both modes require the installation, switch, set grant and scopes. These
also govern listing. A call adds the fifth control, access to the specific
evidence. Always check the actual credential and tenant. Code Mode checks
revocation on entry and before release even if the deployment has disabled
the ordinary revocation check. Use a token issued by Server through
`POST /v1/access-tokens`. If its issuance record is missing, both
`describe` and `run` return `forbidden`, regardless of the token ID prefix.

### File-managed tenants

When `MUNARIUM_MCP_TOOL_SETS_FILE` is set, the file is authoritative and
the console is read-only. Server keeps no file change history. Keep the operator and decision ID with each
change and retain the file's revision history in your configuration system.
For example, this document enables the set for reading and leaves compute off.

```json
{
  "version": 1,
  "sets": [
    { "tenant": "observatory", "name": "evidence", "enabled": true }
  ],
  "compute_evidence": [
    {
      "tenant": "observatory",
      "enabled": false,
      "changed_by": "operations",
      "decision_id": "review-42"
    }
  ]
}
```

Replace the file atomically at the configured path on each replica. Use one
switch entry per tenant. Set `enabled` to `true` only after the rollout.
Server reads the switch again on listings, calls and before release. The
console's file digest and set membership reflect startup. A restart picks up the new digest, even after a switch-only update.
Changing any set for a tenant stops compute for that tenant until the replica
restarts with the changed membership. An unreadable or invalid file or
an absent switch also keeps compute off. File
updates have no transaction lock. A change after the last read takes effect
on the next call to a replica that sees the updated file.

## Limits and records

| Standard profile | Limit |
|---|---|
| Input | One complete `canon@1` CSV table, 100,000 rows, 32 MiB |
| Columns | Unique names, up to 65,536 columns, opening message up to 1 MiB |
| Program | 8 KiB of UTF-8 |
| Result | Up to 32 KiB of canonical JSON. A long list of denied columns lowers `limits.output_bytes`. Nesting depth up to 64, error text up to 1 KiB. |
| Memory | 128 MiB guest, 256 MiB per child for writable private data |
| Time | 10 seconds for the child including startup. 15 seconds for the request after any queue wait, subject to `MUNARIUM_MCP_CALL_DEADLINE_SECS` |
| Concurrency | Queue limits and available worker resources |

The worker reserves resources at `Ready` for up to one second. Before accepting any program
or table bytes, the worker checks the declared sizes.

| Field in `Open` | Maximum | Problem if exceeded | Limit name |
|---|---:|---|---|
| `table_bytes` | 33,554,432 | `evidence-not-computable` | `table_bytes` |
| `expected_rows` | 100,000 | `evidence-not-computable` | `rows` |
| `program_bytes` | 8,192 | `program-limit` | `program_bytes` |
| `output_bytes` | 32,768 | `program-limit` | `output` |

A `program-limit` error can therefore occur before execution. For these
refusals the worker reports no fuel, memory or row count.

The guest has an instruction budget based on table size. A run pays for the
cells the program reads. In the engine trials, grouping 100,000 rows by two
columns used less than a quarter of the budget. Sorting by one column also
stayed below a quarter when the program converted each value once before
sorting. Converting both values on every comparison exhausted the budget.
If you need the column names, take them once from the first row. For whole rows use
`Object.values(r)`. Copying rows with `{...r}`, `Object.entries` or
`JSON.stringify` costs several times more.

Processing every cell or every column name on every row of a wide, long
table can still return `program-limit` with limit `work`, especially when
each step does more than a simple test. In a 32 MiB trial a loop over
`Object.values(r)` counted nulls across 16.7 million one-character cells.
A loop that enumerated the names on each row and read each value reached
13.6 million. Empty cells and more work per cell can lower those counts.
See the [engine trials](../../compute/engine/README.md#reading-every-cell).

A fresh child process handles one run. It has no file access or network.
It places the validated bytes and row offsets in guest memory before execution. Cells are
text or null. An unquoted empty field is null and a quoted empty field is
empty text. The guest decodes records as the program requests them.

Server passes the stored table on to the worker in parts of 64 KiB and never
holds the whole table in memory. It checks length and digest while it reads
and keeps the last part back until both are right. The worker checks them
again before it starts the program. With sources in PostgreSQL this read
takes part in the
[allowance for original reads](admission.md#postgresql-original-reads), so
many large downloads at the same time can refuse a run as `overloaded`.

Every admitted run writes a new invocation, even when the client repeats
the same program. The read-only and idempotent hints describe its effect
on evidence. Server never retries the program on its own. Each committed
run invocation requires one completion, even on cancellation, refusal,
failure or a withheld result. Server returns no result if it cannot confirm
completion. A crash or a storage failure can leave a run without a completion.
If PostgreSQL commits but the acknowledgement is lost and the store stays
unavailable, a completion can retain a digest for a result the caller never
received. A digest alone cannot prove delivery.

`describe` records the invocation and attempts to update its outcome. It
does not run a program or write a run completion. A failed outcome update
can leave the invocation without an outcome even when the caller received
the description.

To find runs missing a completion, check the invocation ID in the Server
log against PostgreSQL. Exclude runs still in progress. For example, after
a minute, inspect these IDs for the affected tenant before repeating a run.

```sql
SELECT i.invocation_id, i.admitted_at
FROM mcp_invocations i
LEFT JOIN mcp_compute_completions c USING (tenant_id, invocation_id)
WHERE i.tenant_id = $1 AND i.tool = 'compute_evidence' AND i.form = 'compute_run'
  AND i.admitted_at < now() - interval '1 minute' AND c.invocation_id IS NULL;
```

If the program was sent and the evidence is still committed at completion,
Server stores the program separately from audit metadata as a record of
what it sent to the worker. This includes failed and cancelled runs and
runs whose result Server withheld, for example after token revocation.
If the completion transaction fails or times out before it commits, the
fallback records the outcome without saving the program. The program
digest covers the exact UTF-8 source bytes received. Version 1.7.0 exposes
no program viewer. Protect database backups as you protect the evidence.
Purging evidence deletes the associated programs. A legal hold delays
deletion until the hold is lifted. Expiry alone does not purge evidence.
With the retention sweep off, arrange an operator purge when needed.
The invocation and completion records remain subject to the
[retention inventory](retention-inventory.md). Never log programs, rows,
results or credentials.

## Large tables

A table above the standard limits is refused unless the operator allows large
tables. **Leave this off in production for now.** It stays off until its own
containment check, its load test and the accuracy evaluation have passed.

| Large profile | Limit |
|---|---|
| Input | One complete `canon@1` CSV table, 1,000,000 rows, 256 MiB |
| Memory | 512 MiB guest, 1 GiB for the child |
| Time | 30 seconds for the child including startup. 45 seconds for the request after any queue wait, subject to `MUNARIUM_MCP_CALL_DEADLINE_SECS` |
| Concurrency | Large and standard runs can share a worker when both fit |

Columns, program, result and the work for each byte of the table are the same as
in the standard profile.

Two settings must agree:

| Where | Setting | Value |
|---|---|---|
| Worker | `COMPUTE_LARGE` | `enabled`, or `disabled` (default) |
| Every Server replica | `MUNARIUM_COMPUTE_LARGE` | `enabled`, or `disabled` (default) |

1. Give each worker container at least 1600 MiB of memory and 1.25 CPUs. A
   worker with the setting does not start in a smaller container.
2. Allow a 60-second grace period for worker shutdown.
3. Set `COMPUTE_LARGE=enabled` on every worker and restart it.
4. Set `MUNARIUM_COMPUTE_LARGE=enabled` on every Server replica and restart it.
   Server does not start with this setting and without the four worker settings.
5. Set `MUNARIUM_MCP_CALL_DEADLINE_SECS` to at least 75
   seconds for the default 30-second wait plus the 45-second request.
   Increase the client and proxy deadlines to cover both and network time.

The [Helm chart](../../deploy/helm/munarium/README.md#compute-worker)
sets both sides with `compute.large`. With Docker Compose add
`docker-compose.code-mode-large.yml`.

The table decides which profile a run gets, not the caller. A table inside the
standard limits keeps them, with the same work limit, result and time. If the
manifest gives no row count, a table that could hold more than 100,000 rows gets
the large profile. `describe` reports the limits for its table.

A large run waits until a worker offers enough capacity. Check the oldest
waiting run and the available memory and processors before adding workers.
A full 256 MiB PostgreSQL table needs at least 512 MiB of download disk.

If only Server has the setting, a large table gives `compute-unavailable`, and
the message names `COMPUTE_LARGE`. If only the worker has it, Server refuses the
table as `evidence-not-computable`. Standard tables run in both cases.

To turn it off, remove the setting from Server first and then from the worker.

## Turn it off

Turn the tenant switch off and confirm the decision. The next call in
every set checks the new state. Server rechecks the switch, set, credential
and evidence before releasing a result. In PostgreSQL a release that
already holds a shared lock on the switch row finishes its transaction
before a turn-off can commit. Leave the set enabled to keep `get_evidence`.
Disabling only `evidence` leaves other enabled operator sets available.
To remove the worker, turn off all tenant switches, remove the four
settings on every Server replica, restart Server and then stop the worker.

Before rolling back, disable the switch and remove the `compute_evidence`
file member, the `evidence` set entry and references to the tool from any
operator sets in the file. Follow the [tool set rollback order](mcp.md#roll-out-and-roll-back-tool-sets)
before moving traffic to older replicas. Builds without the tool report
its name as `unlisted` when exporting earlier MCP invocation records.

## Troubleshooting

| Symptom or problem type | What to check |
|---|---|
| No Code Mode panel | Check the build and release gates. |
| `mcp-set-not-granted`, `mcp-set-unavailable` or HTTP 404 | Check the route, both MCP settings, the token's set grant, set status and replica versions. |
| `scope-missing` or only `get_evidence` appears | Check all three scopes, the switch and worker settings in Credential preview and Tool sets. |
| `mcp-tool-unavailable` | Check the switch, file state, worker configuration and set membership. With `MUNARIUM_MCP_EXECUTION=recovery-only`, `run` is disabled and `describe` remains available. |
| `compute-unavailable` | Check worker health, name, CA, certificate pair and protocol compatibility. For a large table check `COMPUTE_LARGE` on the worker. |
| `rate-limited` or `overloaded` | Check the queue, tenant and token limits and follow the retry hint. |
| Evidence access refused | Check the tenant, evidence permissions and credential status. A listing proves no access to a particular artifact. |
| `evidence-not-computable` or `evidence-incomplete` | Inspect `describe`, the declaration and the CSV header and count. Use a complete supported table. Parquet is unsupported. |
| `evidence-hash-mismatch` | Repeat `describe` to check the submitted hash. If stored bytes disagree with the manifest, stop using the artifact and investigate storage integrity. |
| `invalid-input`, `program-invalid` or `program-failed` | Correct the fields or source. Line and column refer to the supplied program and start at one. |
| `program-limit` or `compute-timeout` | Check the named limit, reduce work or output, and review worker load. A repeat is a new recorded run. |
| `mcp-audit-unavailable` or missing completion | Check PostgreSQL, migration state and the invocation ID. Investigate the missing record before resubmitting. |
