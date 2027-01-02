<!-- SPDX-License-Identifier: Apache-2.0 -->
# Export Server audit records

Use this when the security team needs a continuous copy of audit metadata.
Delivery is off by default. It requires the writable PostgreSQL primary.
There is no tenant setting or API for configuring a destination.

## Configure the deployment

Set `MUNARIUM_AUDIT_EXPORT_FILE` to a local JSON file. Validate each
address and the intended tenant list before starting. Each name starts a
new chain at registration. **No earlier history is copied.** Use the
audit report API for older records. Omitting `tenants` selects every
tenant, including future tenants. Omitting `sources` selects every supported
source. Explicit lists must be nonempty. A null list stops startup.

This file sends one JSON document per batch to an HTTPS receiver.

```json
{
  "version": 1,
  "destinations": [{
    "name": "central",
    "form": "https",
    "address": "https://audit.example/receive",
    "credential": {"env": "CENTRAL_AUDIT_KEY"},
    "tenants": ["example"],
    "sources": ["interactions", "console_actions"]
  }]
}
```

This file sends OTLP logs in JSON over HTTP with TLS. Use the full logs URL.
To combine forms, put their destination objects in the same array.

```json
{
  "version": 1,
  "destinations": [{
    "name": "collector",
    "form": "otlp",
    "address": "https://collector.example/v1/logs",
    "credential": {"file": "/run/secrets/audit-collector"}
  }]
}
```

This file sends [syslog messages](https://www.rfc-editor.org/rfc/rfc5424#section-6)
over [TLS](https://www.rfc-editor.org/rfc/rfc5425#section-4). Replace
`32473`, reserved for examples, with your organization's
[private enterprise number](https://www.rfc-editor.org/rfc/rfc9371#section-3)
from 1 through 4294967294.

```json
{
  "version": 1,
  "destinations": [{
    "name": "security-log",
    "form": "syslog",
    "address": "syslog://logs.example:6514",
    "enterprise": 32473,
    "client_certificate": "/run/secrets/log-client.crt",
    "client_key": "/run/secrets/log-client.key"
  }]
}
```

For syslog, use a DNS name, IPv4 address or bracketed IPv6 address and
an optional port (default 6514). Omit paths, user information, queries
and fragments. TLS is mandatory even on loopback. Omit `credential`.
For mutual TLS, set both PEM file paths as shown. Put the client leaf
first in the chain and use its unencrypted private key. Limit each file
to 64 KiB and restrict read access to the service. Server checks both
at startup and reads them again before each attempt. Omit both for
server authentication alone. Only syslog accepts these fields and
`enterprise`. The enterprise number is part of the destination pin.
Changing the client files does not start a new chain.

Use 1 to 16 destinations. Names are unique, case sensitive and 1 to 64
ASCII letters, digits, periods, underscores or hyphens. A tenant is 1 to
256 UTF-8 bytes. Unknown members and invalid or missing credentials stop
startup. For HTTPS and OTLP, store a bearer value in the named environment variable or protected
file. Use printable ASCII without spaces, at most 8192 bytes including
any final line ending. Server reads the value before each send. Replace
the file atomically to rotate it, or restart to change the process
environment. Keep secrets out of destination names, URLs and the JSON file.

Server verifies the certificate and host name, uses the configured
`MUNARIUM_CA_BUNDLE_FILE` in addition to built-in roots, and follows
neither redirects nor system proxies. Only a numeric loopback address
with `MUNARIUM_OUTBOUND_TLS=optional` permits HTTP for local HTTPS and OTLP checks.
Keep TLS required in deployment. Startup checks local configuration
without contacting a receiver. To stop sending, unset the setting and
restart every replica. Removing a file that is still configured fails
startup. Stopping delivery preserves local history, pending bytes and cursors.

## Order, retries and storage

A background worker registers each name in PostgreSQL on its first pass.
The first committed registration pins that name to its form, parsed URL
and sorted, deduplicated tenant and source lists. URL parsing normalizes
host names and default ports. File layout, other destinations and credential
references do not affect the pin. Replicas that disagree on a pinned
field wait with failure class `configuration`. Restore the original
settings or choose a new name for a different stream.

Migration 0119 installs triggers without scanning audit history. With no
registration an insert creates no index row. A source statement must see
a registration refreshed in the last 30 days in its trigger snapshot.
Each destination receives only matching positions allocated after its
registration marker in the shared sequence. That marker is allocated inside
the registration transaction. If another stream already enables capture,
a concurrent statement can allocate a later position before registration
commits. Use the audit report API to reconcile a deployment cutover.
Startup readiness alone does not prove registration.

Every replica runs periodic cleanup, including replicas without the file.
The worker refreshes its matching registration about once a minute.
Removing the configuration from every replica stops delivery. Capture
continues for up to 30 days after the last refresh so that a short outage
can be recovered. After that, capture stops and cleanup drains the index.
The registration, chain head, counts and any one pending batch per name
survive. Reusing the same name resumes that chain.

When capture resumes, the first matching registration or refresh stores
one `capture_off` gap for each name then registered. Its UTC `start` is
30 days after the last refresh anywhere in the deployment. Its UTC `end`
is the database time of the refresh that restarts capture. The interval
identifies when capture was off. It cannot say how many records were
missed. Check the original audit report for that interval. A replica
that kept any destination active prevents a deployment-wide outage.

Cleanup checks about once a minute and drains large backlogs in chunks.
It removes positions passed by every registered cursor, including positions
in durable pending batches. At 30 days from indexing, it removes even
unread positions and counts the matches still owed to each destination.
A transaction lock excludes cleanup while a page is being read and
stored. Cleanup does not wait for the receiver. Plan for storage for up
to 30 days of metadata plus pending bytes, cleanup lag and backups.
Ordinary source deletes clear the lookup key and metadata of an indexed
event. Keep triggers enabled and avoid `TRUNCATE`, which skips row
triggers. Each configured replica can use one extra PostgreSQL connection
per destination plus one. Receiver waits use a separate pool from requests
and retention.

Server orders events by full PostgreSQL transaction ID, then by identity
within that transaction. Only writers below the current snapshot's oldest
active ID are eligible. An earlier open writer can delay later events but
cannot commit behind the cursor. This order can differ from wall time and
commit order. Rolled-back inserts add no events. A page scans up to 128
positions, including filtered records. A batch holds at most 128 records
and 256 KiB of JSON. Server commits its exact bytes and end position before
sending, then locks the destination row during each attempt. No further
page can pass a pending batch. A lost connection or a crash before
the worker records completion can repeat those bytes. Deduplicate by destination, number
and hash. A matching replica can resume after PostgreSQL releases the
lock. An in-flight request can still arrive after a connection is lost.

## What the receiver gets

The plain document has `version` 1, `number` starting at 1, `previous`,
`hash` and an array called `records`. OTLP uses one resource and one
instrumentation scope `munarium.audit`, version `1`. Its attributes are
`audit.number` (decimal intValue string), `audit.previous` and `audit.hash`
(stringValue). Each log record has the same JSON record as its body
stringValue. Preserve the original request bytes before any collector
transformation if you need to check the chain.

Each record has integer `version` 1, `source`, an opaque decimal `event`
string and UTC `at`. Source records include `tenant`. Event numbers can
skip and can go backwards. Only batch numbers are consecutive.

| Source | Additional fields when known |
|---|---|
| `interactions` | `plane`, `status`, `latency_ms` and either a REST template in `route` or a fixed gRPC name in `method`. |
| `console_actions` | `phase` is `attempt` or `finish`. Also `auth_kind`, `product`, known `action`, `outcome` and `duration_ms`. An unfinished attempt can remain unknown. |
| `mcp_invocations` | Admission time, known `tool` and `form` only. Subsequent execution outcomes are outside this stream. |
| `audit_trace_reads` | Admission metadata only, if the table exists when the migration runs. |
| `capture` | A destination-specific `gap` of `capture_dropped` or `insert_failed` and its `count`, aggregated over selected interaction tenants. Also counted gaps for `retention` and `receiver_rejected`, and a `capture_off` interval with `start` and `end`. |

For [two-person approval](../guides/console-proxy-sign-on.md#two-person-approval),
`approval.file`, `approval.approve` and `approval.decline` events carry an
opaque `approval_id` so a receiver can pair the request and decision.
Commands, reasons, operator identities and issued credentials stay out of
the export.

The export omits application IDs and grant subjects from interactions.
Application key and grant events in `application_audit` stay in the local
audit record. They identify callers and fall outside the metadata sources
listed above.

Unknown routes, methods, actions and tools appear as `unlisted`. Their
text never replaces a missing catalogue entry. When cleanup removes
unread positions, the next available batch reports `retention` and the
number of matching positions removed. The count excludes positions
already in a durable batch and positions outside the filters.

A deleted event that was not yet in a stored batch carries `gap` of
`retention` in place of its fields. An oversized tenant identifier yields
`tenant_too_long` without the identifier. A stored batch survives deletion
unchanged. Capture failures accumulate in memory on each replica until a
background write. Unflushed counts can be lost even on an orderly stop.
The interaction writer reports unconfirmed rows at shutdown in the
replica-wide drop counter. A timeout alone does not add a destination
gap. Known insert failures still count for matching destinations.
A killed process can lose its entire in-memory queue.
An uncertain commit of a count can repeat it. The chain cannot prove that
every request made it into the database.

## Receive syslog batches

Server stores the plain JSON document before connecting. It sends one
batch per TLS connection. Read the ASCII decimal byte count up to the
space, then exactly that many bytes. There is no trailing newline. Each
message is at most 2048 bytes, excluding this count and space.

The header uses priority 134 (local0, informational), version 1, the
first record's UTC time with six fractional digits or `-` when absent,
host `-`, application `munarium`, process `-` and message ID `audit`.
Structured data uses `munarium@<enterprise>`. The fields are `number`,
`position` (starting at 1), `total`, `previous` and `hash`. The message
body is standard base64 of one slice of the stored JSON, 1200 bytes
before encoding except for the last slice. This keeps field text,
including control characters, out of the header and framing.

Group frames by destination and batch number. Check that the hashes
and total agree, and that every position through the total appears.
Accept identical repeats. Investigate conflicting copies or a missing
position. Decode each slice separately and concatenate in position order.
Compare the document's number and both hashes with the structured data.
Use the reconstructed bytes unchanged for the chain check below.

**Sent means written to the TLS connection.** Syslog has no receipt.
After flushing the batch, Server sends TLS `close_notify` and allows
250 ms for a transport error. A clean TLS close or silence after that
interval completes the write. An error observed before completion or
the six-second attempt timeout leaves the batch pending. The next
connection starts at the **first byte of frame 1** of that batch, even
on another replica. A receiver may still lose data after an apparently
successful write. Compare the receiver's saved head with the sender's
chain and reconcile missing records from the original audit report.

## Check the chain

Save each raw document on one line, in receive order, for one destination.
From the repository root, run the checker with standard input redirected
from the saved file.

```sh
python server/tools/check_audit_chain.py < batches.jsonl
```

The first previous hash is 64 zeroes. Each lowercase SHA-256 digest covers
the full request body (for syslog, the reconstructed JSON) with its own digest replaced by 64 ASCII zeroes.
The checker accepts consecutive identical retries, reports the first gap,
change or broken link and exits 1 on error. A successful check prints the
last number and hash. Save that head independently. Without a trusted
head, the checker cannot detect a missing suffix or a rewritten chain.
These hashes do not authenticate the sender. After restore, reconcile the
saved head, pending bytes and database cursor before resuming. A logical
restore to a different transaction history requires rebuilding the index
and starting a new chain under database operator supervision.

## Monitor and recover

On the console Health page (`/admin/health`) and the ops listener's
`/metrics`, correlate the one-based slot with the file order. Destination
names, addresses, tenant IDs and credentials are absent. Check every
replica. The capability `server.audit.export.1` describes local
configuration only.

| Metric | Interpretation |
|---|---|
| `munarium_audit_export_delay_seconds` | Age of the first stored event, or a waiting event behind the transaction horizon. |
| `munarium_audit_export_last_success_seconds` | Unix seconds of the last full acknowledgment. Zero means none recorded and is always shown for syslog. |
| `munarium_audit_export_last_write_seconds` | Syslog only. Unix seconds of the last batch written to the TLS connection, or zero. Receipt is unknown. |
| `munarium_audit_export_stored_batches` | Zero or one pending batch. |
| `munarium_audit_export_failure` | One for the current failure class, zero for `none`. |

The HTTPS form accepts a complete 2xx response. The OTLP receiver must
return HTTP 200 with a JSON object. An empty object or a
`partialSuccess` message with zero rejected records acknowledges the
entire batch, including when the receiver returns a warning.
Responses are limited to 64 KiB. Connect time is limited to two seconds, HTTP to
five seconds and the delivery attempt including credential loading to
six seconds. Transient failures retry after 1, 2, 4, 8, 16, 32 and then
60 seconds. Server adds less than one second of random delay and honors
longer Retry-After values up to the same 60-second ceiling. Check the receiver,
network, certificate and credential for
`refused`, `network`, `timeout`, `tls` or `credential`. Correct a redirect
or malformed response at the receiver. Investigate `database` locally.

Server retries every whole-batch refusal for HTTPS and OTLP, including HTTP
400 and 401. This departs from the [OTLP retry rules](https://opentelemetry.io/docs/specs/otlp/).
A refusal can be corrected at the receiver or by renewing a credential
without restarting the sender. Keep the pending bytes, investigate a
persistent refusal and repair the configuration at the receiver. Server
never follows redirects.

When OTLP reports a positive rejected count, Server advances the chain
without retrying the partial batch. If the receiver accepted nothing
(the count equals or exceeds the number sent, including gaps), the
bounded pause grows as for whole-batch refusals. If it accepted some
records, Server resets the attempt counter to zero and schedules only
the shortest pause, one second plus less than a second of random delay.
Metrics and Health
retain `receiver_rejected` until a later full success. Last success does
not advance on the partial response.

OTLP reports a count without identifying records. Server caps that count
at the number sent, then subtracts the number of gaps in the batch,
with a minimum of zero. This gives a lower bound on rejected ordinary
events. For example, if a batch includes one gap and the receiver rejects
two records, at least one rejected record was an ordinary event. Preserve
receiver evidence to resolve which ones. A positive lower bound produces
a `receiver_rejected` gap with that count in the next batch alongside
waiting events. All entries share the record and byte limits. When no
events are ready, the gap can go alone. Rejecting that gap cannot
generate another one.
