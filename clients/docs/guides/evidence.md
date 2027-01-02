# Sealed evidence: resolving a citation

This guide describes the existing typed client interfaces. For Server 1.2's
complete REST/gRPC surface, including methods described below as unsupported
in the older gRPC interfaces, use [ServerApiClient](server-1.2.md).

A structured answer from Munarium cites rows, not documents:
`[evidence/<id>#<row>]`. The `<id>` is a sealed evidence artifact —
typed rows Munarium Matrix executed against a governed source and sealed
into the server with two hashes (the logical result and the stored bytes) —
and `<row>` is a row identity inside it (the key columns joined with `|`, or
a position when the result declared no keys). This guide is how a client
reads one back through the historical typed client. Server 1.2's complete
`ServerApiClient` also exposes sealing, retention and legal-hold operations
over both transports. A manifest is a statement about work the sealer actually
performed: permission to call the API does not establish truthful provenance.

For inline sealing, Server 1.7.0 accepts up to 8 MiB of decoded bytes in
a 13,281,964-byte JSON body. Check the [Server and Matrix limits](../../../server/docs/api/rest.md#sealing-results-from-matrix)
before increasing result sizes.

## The two reads

Every client exposes an **evidence plane** with two operations, both
tenant-scoped, both audited on the server (a resolution records that a read
happened, never what was read), and both refused unless the caller's
capability token **dominates** the authorization class the manifest declares.

| Operation | Route | Returns |
|---|---|---|
| get the manifest | `GET /v1/evidence/{id}` | the contract's `EvidenceManifest`, unwrapped — kind, source, contract or semantic-provider version, snapshot marker, completeness, the two hashes, retention |
| read rows | `GET /v1/evidence/{id}/rows?from=&limit=` | CSV rows in sealed order. Server 1.7.0 defaults to 100 rows and caps pages at 10,000 |

Server 1.7.0 returns JSON `null` for sealed NULL and `""` for an empty string.
All four SDKs represent both values. [Server row reference](../../../server/docs/api/rest.md#evidence-row-pages)

The typed evidence clients require five fields on every successful row page
under contract major 1, including the last page and an empty table.
If `evidence_id`, `from`, `rows`, `total` or `has_more` is missing, null or
of the wrong type, the read fails. The lower-level `ServerApiClient` returns
raw replies without these page checks.

A `200` on the manifest already means *committed*: a pending artifact answers
`409`, a purged one `410` (`evidence-expired`) — the metadata survives a purge
so a citation keeps resolving to *what this was* rather than to nothing. A
legal hold blocks deletion and never reading.

The mgmt-only `GET /v1/evidence/{id}/accesses` (who resolved it, and how it
went) and the `evidence` **report** (`GET /v1/reports/evidence?window=` —
per-layer refusals and completeness) sit beside the plane in each client's
reports surface.

## Read or count a whole table

Use the whole-table helpers when an answer depends on every row. They read page
by page from row 0 and check that:

- every page belongs to the requested artifact and starts where the last ended;
- `total` is the same on every page;
- no page holds more rows than requested, and an empty page is never followed
  by more;
- the last page is marked final, and the rows received add up to `total`.

A page that breaks a rule fails the whole call with the client's
unexpected-response error, and a refusal on any page fails it with that refusal.
The helpers discard partial results. A verified empty table returns no rows
and counts as 0.

Servers 1.5 and 1.6 can return wrong rows and a wrong count without an
error. During a rolling upgrade, one read can mix pages from old and new
replicas. For exact sealed rows and counts, use Server 1.7.0 or later on
every replica.

These older versions can drop blank lines (including a NULL in a single
column), split a quoted value at a line break, return NULL as empty text
and merge columns with the same name. They compute `total` from the same interpretation
of the file. The pages can agree even when the rows or count are wrong.

| Client | Read every row | Count the rows |
|---|---|---|
| Rust | `all_evidence_rows(id, page_size)` | `count_evidence_rows(id, page_size)` |
| Python, sync and async | `all_rows(id, page_size=)` | `count_rows(id, page_size=)` |
| .NET | `AllRowsAsync(id, pageSize, ct)` | `CountRowsAsync(id, pageSize, ct)` |
| Java, sync and async | `allEvidenceRows(id, pageSize)` | `countEvidenceRows(id, pageSize)` |

The page size is optional, at least 1, and defaults to 1,000 rows. A Server with
a lower cap returns shorter pages, which the helpers follow. The count reads
every page too, but does not keep the rows. The read helper holds the whole
table in memory. Server checks access and records an audit entry for each page.
In Java, cancelling the future for a whole-table read or count stops subsequent
page requests. A request already in progress can still finish, including
automatic retries of the current page.

A complete read covers the whole *sealed* table. If the result was truncated
before it was sealed, only the manifest's `completeness` says so.

## Per language

The plane is the same shape in all four clients; only the accessor differs.

```rust
// Rust — the EvidencePlane trait on the client
let manifest = client.evidence.evidence("ev-52b58e0a52c64723b56013647b49d28d").await?;
let query = EvidenceRowsQuery { from: Some(0), limit: Some(200) };
let page = client.evidence.evidence_rows("ev-52b5…", query).await?;
let table = client.evidence.all_evidence_rows("ev-52b5…", None).await?;
```

```python
# Python — client.evidence, sync and async
manifest = client.evidence.get("ev-52b58e0a52c64723b56013647b49d28d")
page = client.evidence.rows("ev-52b5…", from_=0, limit=200)
table = client.evidence.all_rows("ev-52b5…")
```

```csharp
// .NET — IEvidencePlane
var manifest = await client.Evidence.GetAsync("ev-52b5…", ct);
var page = await client.Evidence.RowsAsync("ev-52b5…", 0, 200, ct);
var table = await client.Evidence.AllRowsAsync("ev-52b5…", ct: ct);
```

```java
// Java — synchronous and CompletableFuture forms
var query = new Params.EvidenceRowsQuery(0, 200);
Evidence.EvidenceRows page = client.evidence.evidenceRows("ev-52b5…", query);
List<JsonNode> table = client.evidence.allEvidenceRows("ev-52b5…");
Reports.EvidenceReport report = client.reports.evidenceReport("7d");
```

The typed evidence plane is **REST-only**. On the gRPC transport the manifest
read, the row read and the whole-table helpers all raise the client's
unsupported error. The complete [ServerApiClient](server-1.2.md) serves the
manifest and row routes over gRPC.

## Reading a citation end to end

1. Parse `[evidence/<id>#<row>]` from the answer (or take `evidence_refs`
   from its typed assertions block).
2. Get the manifest. Check `completeness` before quoting a total: a
   `truncated` result supports "at least", never "exactly".
3. Read rows from the cited row's neighbourhood, or the whole table with the
   [whole-table helpers](#read-or-count-a-whole-table) when it is small; the
   row id in the CSV is the `#<row>` you started from.
4. Keep the manifest's `logical_result_hash` beside anything you persist —
   it is the identity a later reader will compare against, and it does not
   change when the same logical result is re-serialised.

## What the manifest tells you about *how* the rows were produced

- `versions.query_contract` — a verified query contract executed the
  statement the contract's author wrote; the model never wrote SQL.
- `versions.semantic_provider` — a **metric view** or a **native data view**
  answered a bounded semantic intent (measures, dimensions, equality
  filters chosen from a closed list); the definition it ran under was
  fingerprinted at verification and re-read before this execution, so a
  changed definition could not have produced these rows unnoticed.
- `snapshot_marker` — the engine position the rows were read at when the
  source can state one (`pg_current_snapshot()` on Postgres, a Delta version
  on a change-feed read); `None` where a read cannot honestly pin one.
- `replay_level` — what re-running would give you: `sealed_result` (these
  bytes), `source_time_travel` (the source can answer the same question at
  the same position), or less.

## Refusals you will meet

| Problem type | Meaning |
|---|---|
| `not-found` | no artifact by that id in this tenant |
| `evidence-forbidden` | your token does not dominate the manifest's class |
| `evidence-not-committed` | sealed but not yet committed |
| `evidence-expired` | purged after its retention, or by an operator |
| `evidence-malformed` | Row reads on Server 1.7.0 or later fail for invalid UTF-8, malformed CSV, a missing header, the wrong number of fields in a header or row, or duplicate column names in the manifest. |
| `evidence-hash-mismatch` | Row reads on Server 1.7.0 or later fail if the length or hash of the stored bytes differs from the manifest. |
| `evidence-on-hold` | (mgmt delete only) a legal hold blocks the purge |

The clients map `not-found` to their dedicated not-found error.
An `evidence-forbidden` refusal gives the unexpected-response error with
HTTP status 403. An incomplete or out-of-order page also raises the
unexpected-response error.

Retries change nothing about these: an evidence id is immutable, and the
answer to "may I read it" depends only on your token and the artifact's state.
