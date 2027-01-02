# Tenant and application quotas

Set separate limits on requests per minute, bytes ingested per UTC day
and stored bytes. Each limit can cover a tenant or one application. A tenant limit covers
all its applications together and callers using static credentials. Each
request with a registered application's token must fit both limits. Other
credentials count against the tenant only.

## Enable quotas

1. Run the additive database migrations, including 0122, on PostgreSQL.
   All values start unset. A value of zero refuses the first counted call.
2. For each tenant that will use quotas, select one dedicated static
   management credential held by the deployment operator. Set
   `MUNARIUM_QUOTA_OPERATORS` to a comma-separated list of the lowercase
   hexadecimal SHA-256 fingerprints of the exact token bytes, without
   the `Bearer ` prefix or a newline. Keep the token private. Never grant
   a tenant manager access to its operator's credential.
3. Configure the same selection on every replica and restart them. The set
   operation checks that every live replica of the deployment environment
   reports the quota capability for the selected tenants. Their number does
   not matter. If a replica stopped reporting without signing off, the
   operation is refused for 10 minutes or until you
   [confirm that it has stopped](clustering.md#replicas-that-stop-or-lose-contact).
   Drain processes of earlier versions before the first quota. A stopped
   heartbeat alone cannot prevent an old binary receiving traffic.
4. Before a rollback, clear the quotas while the new processes are still
   running. A process that finds active values for tenants outside its
   configuration refuses startup.

If a missing operator prevents startup, restore the operator selection
on every replica, restart the replicas and clear the affected tenant's
limits before removing its operator again.
If the old credential is lost, replace it with a new static management
credential for the same tenant, select its fingerprint on every replica,
restart and use the new credential to clear the limits before removing
the operator.

With no operators configured, admission does no quota SQL while the replica
reports to the others. After it
[lost contact](clustering.md#replicas-that-stop-or-lose-contact) it counts
like an enabled process. On an enabled
process each eligible request reads current policy and PostgreSQL time,
including for tenants without a policy.
A database error returns the usual storage error, including on a replica
with unspent capacity. A local clock difference cannot start a new minute.

## Set and inspect a limit

Send the usual bearer and `x-munarium-uid` headers. The tenant comes
from authentication. With the operator's management token, read
`GET /v1/quotas` and use its revision in `PUT /v1/quotas`. For example,
to set the first limit to 300 requests per minute, send this JSON body.

```json
{"quota":"requests_per_minute","revision":0,"value":300}
```

For a byte limit, specify the unit in the quota name. This example
allows one GiB of content in the tenant's catalog.

```json
{"quota":"stored_bytes","revision":0,"value":1073741824}
```

Read it with `GET /v1/quotas?quota=stored_bytes`. Use
`ingested_bytes_per_day` for the daily limit. On gRPC, use
`ServerApiService.GetQuotas` with the same query parameters or
`ServerApiService.SetQuota` with the same JSON body.

The response gives the new revision, the value and current use. A stale
revision fails. Read the current version before deciding on a new change.
The update and its audit record commit together. The restricted
`quota_changes` table records the caller UID, authority, subject, revision,
old and new values and time.

A tenant's management credential can set a lower limit on a registered
application in that tenant. Only the deployment operator can raise or
clear an application limit. For example, supply the application ID from
registration in place of the illustrative ID below.

```json
{"quota":"requests_per_minute","application_id":"app-example","revision":0,"value":30}
```

Read the application with `GET /v1/quotas?application_id=app-example`.
To remove a value, omit `value` and send `"clear":true` with the current
revision. Clearing and setting a value again preserves the grants already
issued in that minute.

The **Limits** panel under **Settings** and [GET /v1/limits](../api/rest.md#server-limits)
show the caller's tenant. The rows `quota.requests_per_minute`,
`quota.ingested_bytes_per_day` and `quota.stored_bytes` report
`used` against `value` while active. No tenant, application or user name
appears in metric labels.

## How requests count

The [route inventory](quota-routes.tsv) lists each method and its reason.
HEAD follows GET. The gRPC bridge and an MCP tool's internal REST calls
use the decision for the outer call. An authenticated MCP envelope counts
once, including discovery and notifications. A [Code Mode](code-mode.md) call
counts once too, also when its arguments are invalid or Server refuses it.
Health checks, public metadata,
console sign-in and sign-out, and quota changes stay available when the
allowance runs out. Reading a quota counts.

The normal decision follows authentication and precedes the request body.
Two operations need identity information from the body.

* **Application exchange and grant management** need a tenant and application
  ID from the bounded body. The Server verifies the application key on
  both routes. For a new delegated grant it also verifies the grant rule
  and any required identity proof. A failed proof charges neither scope.
  Before locking the registration, the Server charges the tenant and
  application once. Repeating an operation ID still counts. A stored
  receipt needs only the application key, even when the issuer is offline.
  Listing grants, reading receipts and revoking grants count the same way.
  A quota refusal issues no token and changes no grant. Requests made with
  a delegated token count against both its tenant and its application.
* **Platform RPCs** identify the tenant in a bounded parameter prefix. The
  Server checks the peer's authority over that tenant, then charges it before
  reading the rest. The REST path already carries the tenant. A denied peer
  uses no quota.

## How uploads count

A declared REST body reserves its full length before collection. This
includes JSON and base64 overhead. Allow room for the envelope, even on
a repeat call. After storage, only the actual content counts. A mismatched
length fails before the handler runs.

**Unknown-length uploads** include REST without `Content-Length` and
gRPC, whose transport length includes framing. The minute decision still
precedes the stream. The Server reserves bytes as data arrives, before
retaining each block. It requests at least one MiB at a time when there
is room. Near the limit it can take the exact remainder. Native gRPC counts
file content or source chunks and the bridge counts its REST body.
Exceeding the allowance or failing partway through the stream releases
the reservation and writes no content.

An upload reserves against both scopes on the UTC day when it starts,
even across midnight. The displayed byte count covers committed use.
Outstanding reservations also reduce the available space. The Server
releases unused capacity on return and requests cleanup on cancellation.
After a restart the next upload can reclaim an expired reservation ten
minutes after the last allocation. A late writer cannot convert that
expired reservation into new metadata. For a spent evidence grant, the
Server checks for the object first and counts a successful upload even
if its completion reply was lost.

Each successful file in a batch counts separately. A stored source can
remain even when a later binding fails. Repeating the same source path
and hash or replaying a seal uses no additional bytes after correction.
The repeat must still fit at admission. Replacing a path charges the new
content to the intake day and replaces the previous stored balance.
A successful source cleanup or evidence purge frees stored bytes. It
does not refund the intake day. These limits cover current source and
evidence records, excluding indexes, extracted data and orphan objects.

### First activation

Enabling the first byte limit for a tenant scans source and evidence
metadata in one transaction. A pending evidence grant with a recorded
spend needs an object existence check. The Server refuses activation
if there are over 1,000 such checks or uploads in progress. Retry after
those operations settle. Existing content without application ownership
counts toward the tenant only. Content already over the limit stays
available. New additions must fit.

The scan has a five-second timeout. During it, uploads, policy changes
and minute refills for that tenant wait for the same lock. A timeout
rolls back activation. Other tenants have independent locks.

## Understand current use and refusals

Replicas draw blocks from one PostgreSQL counter per subject and UTC
minute. Up to a limit of 4,800, a block contains one sixteenth of the
limit rounded down, bounded to two through eight requests. Above it, a
block grows to 1/600 of the limit, a tenth of a second of it. It is never
larger than 1/32 of the remaining capacity or eight requests, whichever
is more, and never exceeds the remaining capacity. A tenant and an
application draw together in one statement. A replica spends its own
grants locally. No grant can increase total issued capacity above the
limit in effect when issued. When the limit is used up, a replica
remembers that until the next minute or the next change of the limit.

`used` counts issued units. Each live replica can hold up to one block
less one request unused per subject. A replica may refuse early while
others hold those units. With even traffic that is about eight requests
per replica. Above a limit of 4,800, with uneven traffic, it is at most
1/600 of the limit per replica. A restart, eviction or policy revision can strand
as much again per discarded balance. A lost commit acknowledgment, or a caller
that leaves during a draw, can strand a whole block. Stranded units
expire at the next minute. Lowering a value below already issued use
stops new grants and invalidates old balances.

A refusal returns HTTP 429 [quota-exceeded](../api/errors.md#problem-quota-exceeded)
and `Retry-After` in seconds. gRPC returns `RESOURCE_EXHAUSTED` with
`ErrorInfo` and `RetryInfo`. For `requests_per_minute` the wait is one
through sixty seconds. The SDKs repeat only operations that already
allow overload retries. They check the wait against the configured
attempt timeout where one applies. Content-addressed uploads retain
their existing retry policy. Keep any overall caller deadline in force.

The daily wait runs to the next UTC midnight. For stored bytes, the
60-second wait is a suggestion to check again after cleanup or a limit
change. Neither byte refusal triggers an automatic retry. [Admission overload](admission.md) is a separate
per-instance decision. Work already admitted keeps its reply.
