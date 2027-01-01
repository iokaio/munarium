# Runbooks

Connect directly to Matrix when the Server console is unavailable. This guide
maps console actions to `mxctl` and covers resnapshotting, retention, the
circuit breaker and database limits.

---

## Connect to Matrix

Starting in 1.6.0, `mxctl` uses `https://localhost:8180` by default. Set
`MUNARIUM_MATRIX_URL` to use another endpoint. Use a host name covered by
the Matrix certificate and set `MUNARIUM_MATRIX_CA_BUNDLE_FILE` to the PEM
bundle if the endpoint uses a private CA.

```powershell
$env:MUNARIUM_MATRIX_URL = 'https://matrix.example:8180'
$env:MUNARIUM_MATRIX_CA_BUNDLE_FILE = 'ca.pem'
mxctl version
```

When upgrading automation, configure the URL and trust where the caller
runs. Rust callers can use `MatrixClient::with_ca_bundle_file`. For other
clients, see the [Python](../../clients/python/README.md#trust-a-private-ca),
[.NET](../../clients/dotnet/README.md#trust-a-private-ca) and
[Java](../../clients/java/README.md#trust-a-private-ca) options. HTTP tools
such as curl can use `--cacert ca.pem` to verify the deployment CA.
For an explicitly plaintext listener, set the caller's URL to `http://`.
See [transport security](../security/transport.md) for listener configuration.

## Operate Matrix when Server is unavailable

Set `MUNARIUM_MATRIX_TOKEN` to a Matrix token for the tenant and role you
need. When roles run separately, send verification to the query listener and
management reads to the control listener. Point `MUNARIUM_MATRIX_URL` at
the HTTPS listener for each command. Probe and introspection require Matrix
to have `MUNARIUM_MATRIX_SERVER_URL` set. Work that seals evidence or updates
canon still needs a reachable Server.

| Server console action | Direct fallback | Matrix role |
|---|---|---|
| Probe source | `mxctl probe <source>` | `rw` |
| Introspect source | `mxctl introspect <source>` | `rw` |
| Seed a contract draft | `mxctl introspect <source> --draft` prints editable YAML. | `rw` |
| Sync source | `mxctl sync <source>` | `rw` |
| Run a query-document slice (`matrix.querydoc.run`) | `mxctl query-documents run <name> --slice <YYYY-MM-DD>` | `rw` |
| Sync document source | `mxctl sync-documents <source>` | `rw` |
| Reset document enumeration | `mxctl reset-document-pass <source>` | `mgmt` |
| Acknowledge a document denial | `mxctl document-denials acknowledge <id>` | `mgmt` |
| Verify a contract | `mxctl verify <contract>` | `rw` |
| Verify a metric view | `mxctl verify-view <view> --kind metricviews` | `rw` |
| Verify a data view | `mxctl verify-view <view> --kind dataviews` | `rw` |
| Run a mapping | `mxctl reconcile <mapping>` | `rw` |
| Promote a mapping | `mxctl mappings promote <mapping> --decision <id> [--reason <text>]` | `rw` |
| Demote a mapping | `mxctl mappings demote <mapping> --decision <id>` | `rw` |
| Roll back a mapping | `mxctl mappings rollback <mapping> --decision <id>` | `rw` |
| Validate a draft | `mxctl validate -f <file> --remote`. Omit `--remote` to validate locally. | Any authenticated role for remote validation |
| Export a draft | `mxctl export -f <file>` prints the manifest line. Commit the local YAML and the manifest together. | Local |
| Apply a draft | `mxctl apply -f <file> [--request-id <id>]` makes an API apply. It does not raise drift and clears an existing flag for the asset. Server console applies raise the drift flag. | `rw` |

Use `mxctl info <kind> <name>` to retrieve the currently applied YAML for
comparison with a local draft. Pass a decision or change ID as
`--request-id` to correlate an API apply with its Matrix journal entry.
Read the entry with `mxctl journal --kind apply --json` and match
`request_id`.

| Console panel | Direct reads |
|---|---|
| Status and identity | `mxctl ready`, `mxctl version --json`, `mxctl whoami`, `mxctl queues` |
| Jobs and sync history | `mxctl jobs list`, `mxctl jobs get <id>`, `mxctl reports sync-runs`, `mxctl reports checkpoints` |
| Document sources | `mxctl document-status <source> --item-id <id>`, `mxctl document-skips <source>`, `mxctl document-denials list`, `mxctl query-documents slices <name>` |
| Journal and verification history | `mxctl journal --json`, `mxctl reports verifications` |
| Mapping gates | `mxctl mappings status <name>`, `mxctl mappings history <name>` |
| Registry and drift | `mxctl list <kind> --all`, `mxctl info <kind> <name>`, `mxctl reports drift` |
| Activity, refusals and budgets | `mxctl reports activity`, `mxctl reports refusals`, `mxctl reports budgets` |
| Effective configuration | `mxctl config` |

Jobs, reports, the journal, document status, document skips and effective configuration
require a `mgmt` credential. Pass a job list's `next_cursor` as
`mxctl jobs list --cursor <cursor>` with the same filters. See
[`mxctl` commands](../ai/apis-and-clients.md#mxctl) and the
[REST reference](../api/rest.md) for related operations.

## 1. Resnapshot a collection

**Symptom.** A sync run refuses `checkpoint_gap`, `cdc_checkpoint_gap` or
`cdf_checkpoint_gap`, or `mxctl reports checkpoints` shows a checkpoint whose position the
source can no longer replay.

**What it means.** The incremental position Matrix holds is behind what the
source still has. A watermark moved past retention, a Delta version was
vacuumed, a replication slot was dropped and recreated. **Matrix refuses rather
than continuing**, because continuing from a gap produces a collection that
reports coverage it does not have — and a collection that overstates coverage
is worse than one that is late.

**Do NOT** hand-edit the checkpoint to an earlier position. It will appear to
work: the run completes and rows arrive. What it silently loses is everything
that changed in the gap, and nothing downstream can tell.

**The fix.**

1. Confirm the gap is real, not a transient outage:
   ```
   mmctl matrix journal --limit 50
   ```
   A `checkpoint_gap` beside a run of `source_unavailable` is usually the
   source having been down; wait for it to come back before resnapshotting.

2. Drop the checkpoint for that source and entity. There is no CLI verb for
   this on purpose — it discards a position — so it is a deliberate SQL
   statement against the `matrix` schema as `matrix_owner`:
   ```sql
   DELETE FROM matrix.sync_checkpoints
    WHERE tenant_id = :tenant AND source_name = :source AND entity = :entity;
   ```

3. Re-run the sync. With no checkpoint the worker takes a fresh snapshot:
   ```
   mmctl matrix sync <source>
   ```

4. Watch it with `mxctl jobs`. A resnapshot re-renders every row, so
   `records_rendered` will match the source's full count and
   `documents_skipped` will be high — the server's idempotency store recognises
   bytes it already holds.

**The CDF and CDC cases do this for you.** A `cdf_checkpoint_gap` or
`cdc_checkpoint_gap` makes the worker resnapshot on its own rather than report
coverage it lacks. The manual path above is for the watermark modes.

---

## 2. Retention: evidence, and what a legal hold does

**Retention is the server's, not Matrix's.** Matrix seals evidence *into*
munarium-server; the artifacts, their expiry, the purge janitor and legal holds
all live there. This runbook is how an operator of Matrix reaches them.

**Setting it.** A contract or view declares `retentionDays`, and an intent may
override it downward. There is no ambient default that quietly keeps regulated
bytes forever.

**The janitor is OFF unless configured.** `MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS`
defaults to **0**, meaning never. That is deliberate: a janitor nobody
configured, deleting regulated data on a schedule nobody chose, is worse than
one that never runs.

**Checking what is due.**
```
GET /v1/reports/evidence          # on the SERVER, mgmt role
```

**Placing a legal hold.**
```
POST /v1/evidence/{id}/legal-hold  # on the SERVER, mgmt role
```
A hold **blocks deletion and never blocks reading**. An artifact under hold
cannot be purged and cannot be deleted by hand; a request to delete it is
refused `evidence-on-hold`, which is a reachable refusal precisely because the
hold route exists.

**Deletion order, and why it matters.** Bytes are deleted **before** the row is
marked purged. The other order leaves an artifact reporting itself purged while
its regulated bytes remain, and no later sweep revisits it. This order is
briefly untidy and self-healing.

**Do NOT** delete evidence to reclaim space during an incident. A sealed
manifest is what an answer's citation resolves to; removing it turns every
`[evidence/<id>#<row>]` in a past answer into a dangling reference.

---

## 3. The circuit breaker

**Symptom.** `/admin/matrix` on the **server** shows `circuit open`, or turns
come back thin with a Matrix layer refusing.

**What it is.** Per **instance**, per provider, shared by every tenant. It
trips after consecutive failures and refuses immediately for a cool-off, so a
Matrix outage costs one timeout rather than one per turn.

**It carries no tenant label anywhere, on purpose.** A shared breaker reported
per tenant would let one tenant's scrape reveal another's traffic.

**Reading it.**
```
GET /v1/reports/matrix   # on the SERVER: configured?, circuit_open, consecutive_failures
```
`configured: false` and `circuit_open: true` must never read the same. The
first is a deployment that does not use Matrix; the second is an outage.

Server uses `MUNARIUM_MATRIX_BASE_URL` and `MUNARIUM_MATRIX_TOKEN` for the
service-to-service connection. Verify `GET /version` on that peer from the
Server network and check the authenticated report for the expected data views.

Transport failures and Matrix 5xx responses count toward the breaker.
Matrix 4xx responses report a governed refusal or
`source-request-rejected` when there is no typed refusal. Check the runbook,
token and Matrix journal for these outcomes. They leave the shared breaker
available to other data views.

**Resetting it.** There is no reset button, and that is the design: the breaker
closes on its own when the cool-off elapses and a call succeeds. A manual reset
would let an operator re-open a path to a source that is still down, turning
one timeout per cool-off back into one per turn.

**The fix is upstream.** Find why calls failed:

1. `POST /v1/datasources/{name}/probe` on Matrix — reachable, right now?
2. `mxctl journal --refusals` — what refusal, and how often?
3. If the refusals are `budget_exceeded`, the source's `budgetPerHour` is spent.
   Check the budget ledger for that source. Use the consecutive failure count
   to diagnose a simultaneously open circuit.
4. If they are `schema_drift`, the source changed under a verified contract.
   **Verify the contract again** — that is the intended response, and it is
   what re-records the fingerprint an execute compares against.

**The flag worth watching** is on the server's `/admin/matrix`: a layer
refusing on at least half its turns is badged red. Those turns **still return
200**. The answers get thinner, the runbook keeps claiming the layer, and
nothing else on any dashboard goes red — which is the whole reason that page
exists.

---

## 4. Database limits

Matrix sets these limits on each connection to its own database. A shorter
limit that you set for the role, the database or in
`MUNARIUM_MATRIX_DATABASE_URL` stays in force. Only the renewal of a Confluence
token always uses 25 seconds for a transaction whose client sends nothing.

| PostgreSQL setting | Matrix sets | Effect |
|---|---|---|
| `idle_in_transaction_session_timeout` | 60 seconds | Ends a transaction whose client sends nothing, and with it its locks. 120 seconds while Matrix uploads a query document to Server. |
| `tcp_keepalives_idle`, `_interval`, `_count` | 60 s, 10 s, 3 | On Linux, PostgreSQL finds a node that has gone within about 90 seconds. It cannot see a node behind a proxy that stays up. |

A page of a document sync has no idle limit from Matrix, because its
transaction stays open while the worker lists, downloads and uploads. If the
worker vanishes behind a proxy that keeps the connection open, the next sync
and a new version of this document source wait. Find the session and end it:

```sql
SELECT pid, state_change, client_addr FROM pg_stat_activity
 WHERE state = 'idle in transaction' AND state_change < now() - interval '30 minutes';
SELECT pg_terminate_backend(<pid>);
```

Connections to the databases that Matrix reads as sources are not affected.
