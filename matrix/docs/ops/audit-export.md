<!-- SPDX-License-Identifier: Apache-2.0 -->
# Export Matrix journal metadata

Use this to send new journal events to a security monitoring service.
Export is off by default. Only a deployment operator can configure it.
There is no tenant API for selecting a destination.

## Enable HTTPS

Set `MUNARIUM_MATRIX_AUDIT_EXPORT_FILE` on the `control` or `all` replicas
to the path of a local JSON file. Use the same file on every sender.
Other roles write the journal as usual. The database captures inserts
from every role once a registration is active.

```json
{
  "version": 1,
  "destinations": [{
    "name": "central",
    "form": "https",
    "address": "https://audit.example/matrix",
    "credential": {"file": "/run/secrets/matrix-audit"},
    "tenants": ["example"]
  }]
}
```

Check the address and tenant selection before starting. Omitting
`tenants` selects **every tenant, including future tenants**. An explicit
list must be nonempty. Each tenant is 1 to 256 UTF-8 bytes. Use 1 to 16
destinations with unique names of 1 to 64 ASCII letters, digits, periods,
underscores or hyphens. Unknown members, nulls and invalid credentials
stop startup before the database opens.

Use the full HTTPS address without user information, query or fragment.
Matrix verifies the certificate chain and host name using the public
roots plus `MUNARIUM_MATRIX_CA_BUNDLE_FILE`. Only numeric loopback may
use HTTP, and only with `MUNARIUM_MATRIX_OUTBOUND_TLS=optional`.
Matrix ignores proxy settings and refuses redirects.

Use a restricted bearer file or an environment reference such as
`{"env":"MATRIX_AUDIT_KEY"}`. The token must contain visible ASCII
characters without spaces. A file can end with a line break. Limit it
to 8192 bytes. Matrix reads it at startup and before each attempt.
Rotate the file atomically. Restart to change the environment or
configuration. Reusing a name with a different form, normalized address
or tenant set stops that stream with a configuration failure. Use a new
name to start another chain.

## Enable OTLP

Use `"form": "otlp"` and the full HTTPS logs address, such as
`https://collector.example/v1/logs`. The same credential, TLS, tenant
and address rules apply. Use a separate name for each form. OTLP
sends one JSON `resourceLogs` entry with one scope named `munarium.audit`
at version `1`. The scope attributes `audit.number`, `audit.previous`
and `audit.hash` hold the decimal number as an `intValue` string and the
two hashes as `stringValue`. Each `body.stringValue` is one complete
journal or gap record in JSON. Check the hash on the original request
bytes, zeroing the 64 characters in the `audit.hash` attribute value.
Store those bytes before collector transformations.

Return HTTP 200 and a JSON object within 64 KiB. An empty object or
a `partialSuccess` with zero rejected records acknowledges the batch.
A positive `rejectedLogRecords` advances the chain without replaying
accepted records. It leaves the last acknowledgment time unchanged and
sets the failure reason to `receiver_rejected`. The next batch reports
a gap for the minimum number of ordinary records known to be lost. A
collector supplies a count without identities, so Matrix subtracts all
gap records from the rejected count, bounded by the batch size. A
rejected gap alone creates no further gap. A failed attempt to send the
next batch retains the failure. A full acknowledgment clears it.

## Enable syslog over TLS

Use a separate name and replace the example `32473` with your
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

Use a DNS name, IPv4 address or bracketed IPv6 address. The port defaults
to 6514. Omit the path, query, fragment, user information and `credential`.
TLS and host name verification are mandatory, including on loopback.
Matrix uses the public roots plus `MUNARIUM_MATRIX_CA_BUNDLE_FILE`.
Only syslog takes `enterprise`, `client_certificate` and `client_key`.
The enterprise number is pinned along with the address. For mutual TLS,
supply both PEM file paths, with the client certificate first in its
chain and its unencrypted private key in a separate file. Limit each
file to 64 KiB, restrict access and rotate them together. Matrix reads
them at startup and on every attempt. Omit both to use server
authentication alone.

One TLS connection carries one batch of
[RFC 5424 messages](https://www.rfc-editor.org/rfc/rfc5424#section-6)
with [RFC 5425 framing](https://www.rfc-editor.org/rfc/rfc5425#section-4).
Read the decimal octet count, one space and that many message octets
(up to 2048). Structured data `munarium@<enterprise>` carries `number`,
one-based `position`, `total`, `previous` and `hash`. Decode the base64
message bodies in position order and join the bytes to recover the
exact HTTPS document described below. Each slice is 1200 bytes except
possibly the last. The frame timestamp is the first event time when
representable, otherwise `-`. Check every position and verify the
document's number, previous hash and digest against the frames.

**Sent means written to the TLS connection.** Syslog has no application
receipt. Matrix flushes the frames and sends a TLS close notification.
A clean close or 250 ms of silence counts as sent. If a connection error
is observed during the attempt, Matrix retries from the first byte of
the first frame. A failure after the local write can still go undetected.
Deduplicate repeats and monitor the receiver for missing batches.

## Check batches

For the HTTPS form, Matrix posts one JSON document with `version` 1, `number` starting at
1, `previous`, `hash` and an array of `records`. Keep the original bytes.
To check the lowercase SHA-256 digest, replace the 64 characters of the
top-level `hash` value with 64 ASCII zeros, leaving every other byte
unchanged. The first `previous` is 64 zeros. Later values must match the
preceding hash. Check consecutive numbers and keep a trusted copy of
the last number and hash. These hashes detect changes relative to that
copy. They provide no signature.

The [Server chain checker](../../../server/tools/check_audit_chain.py) reads
both products and both document forms. Save each raw HTTPS or OTLP body, or
each document recovered from syslog, on one line in receive order, one file
per destination. From the repository root, run:

```sh
python server/tools/check_audit_chain.py < batches.jsonl
```

It names the first missing or changed batch and exits 1. Run it after every
stored batch to learn of a gap as soon as the next batch arrives. A loss at
the end of the file shows only when a later batch comes, so also watch for
silence.

A journal record has `version` 1, `source` set to `journal`, an opaque
decimal `event` string, the UTC time `at` and `tenant`. Event numbers
can skip or decrease. Matrix includes recognized `kind`, `outcome` and
`via` values, using `unlisted` for unknown values. It includes
`redacted`, the six defined refusal classes as `class` when applicable,
and available counts and timings (`rows_out`, `bytes_out`, `duration_ms`,
`source_ms`, `seal_ms`). Unknown classes and all refusal codes are
omitted. Payloads, revealed data, source names, identities, asset and
request references, decision details and journal IDs stay out of export.

For the HTTPS form, return a complete 2xx response with at most 64 KiB of body after accepting
the whole batch. A failure retries with backoff and jitter up to 60
seconds, taking account of `Retry-After`. The attempt deadline is six
seconds. A lost response or crash before completion can repeat an entire
batch. Deduplicate by destination name, number and hash.

## Ordering, recovery and retention

Migration 0023 adds the capture index and delivery state in schema
`matrix`. Registration runs after listener startup. There is no backfill.
Use the journal to reconcile the cutover. A destination starts after its
registration marker in the shared sequence. An insert must see an active
registration. Another active destination can enable capture while a new
registration is still committing.

Each destination reads in full transaction ID order, then identity order
within each transaction. A long transaction can delay later events.
Only transactions older than the snapshot's oldest active writer qualify.
The worker stores the cursor and exact bytes of one batch of up to 128
records and 256 KiB before delivery. Replicas lock that destination
during a send. After a restart the next replica can resume the pending
batch as soon as the lock is released. Budget a separate pool of one
connection per destination plus one for cleanup per control or all replica.
A receiver outage leaves request and retention connections available.

Journal deletion clears the indexed metadata and key, leaving a
`retention` gap. Keep triggers enabled and avoid `TRUNCATE`. A tenant
longer than 256 bytes produces a `tenant_too_long` gap without the tenant.
Cleanup removes positions passed by every destination and expires unread
positions after 30 days, reporting their count as a `retention` gap
with source `capture`. Removal of the file on every sender and a restart
stop delivery. Registration refreshes about once a minute. After 30 days
without any refresh, capture stops and cleanup drains the index. On
resumption a `capture_off` gap reports the interval. Keep a control or
all replica running for cleanup. Plan disk for 30 days of metadata,
cleanup lag, backups and one pending batch per name. Pending bytes survive
journal deletion and index expiry until delivery succeeds.

Watch the following gauges at `/metrics`. The `slot` label counts from
one in configuration order. A zero acknowledgment time means no success
has been observed.

| Gauge | Meaning |
|---|---|
| `munarium_matrix_audit_export_pending` | One stored batch awaits delivery |
| `munarium_matrix_audit_export_lag_seconds` | Age of the oldest observed pending position |
| `munarium_matrix_audit_export_last_success_seconds` | Last receiver acknowledgment in Unix seconds |
| `munarium_matrix_audit_export_last_write_seconds` | Syslog only. Last write in Unix seconds. The acknowledgment gauge stays zero for this form. |
| `munarium_matrix_audit_export_failure` | One on failure, with a bounded `reason` label |

A rising `munarium_matrix_audit_export_cleanup_failures_total` calls for
checking the database and disk capacity. Check each destination for gaps
even after the failure gauge returns to zero.
