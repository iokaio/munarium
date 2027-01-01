# Mode A — materialize

Render rows from a formal source into a **governed record collection** the
server can retrieve over, with a coverage statement attached.

Use it when the answer needs the *records themselves* in the retrieval corpus —
a cap table, a holdings register, an opportunity list — rather than an
aggregate computed on demand. For aggregates, use [mode B](mode-b-query.md).

## What you declare

A `sync:` block on the `DataSource`:

```yaml
spec:
  sync:
    entity:
      table: opportunities
      key: [id]
    mode: watermark
    watermark:
      column: updated_at
      tieBreak: id
    projection: [id, name, amount, region, updated_at]
```

**`entity.key` defines the record path.** Matrix percent-encodes the key
values, joins composite key parts with `~` and writes under
`<source>/<entity>/`. Keeping the source, entity and keys preserves the path
when switching adapters.

**`projection` is an allowlist for rendered fields.** Include the key columns
so each record gets a stable path. SQL adapters request the projected columns
from the source. Landing opens the entire file to verify its hash and decodes
only the projected fields for materialization. Apply any data-access restrictions
before making the export available to Matrix.

## Running it

```
mxctl sync <source>        # enqueues the source's sync job
```

It **enqueues**. A sync takes minutes and must survive the caller hanging up,
so the call returns job ids and the work happens on the `sync` role. Watch it
with `mxctl jobs` or `GET /v1/journal`.

Each collection carries one authorization class. This release cannot verify
distinct Server destinations for the classes of one source, so it refuses
multi-class Mode A sync with `sync_destination_not_isolated`. Give each class
its own destination, or split the source into separately configured sources.
Single-class sync is unchanged. Class-specific record paths are not supported
in this release; existing record paths and collection bindings remain in use.

## Which mode, and why it matters

| Mode | Position it keeps | Sees a delete? |
|---|---|---|
| `Snapshot` | none — reads everything | n/a |
| `Manifest` | the landing export's `snapshotId` | No |
| `Watermark` | a column value + tie-break | **No** |
| `Cdf` | the Delta version | Yes |
| `Cdc` | the WAL LSN | Yes |

**A watermark cannot see a delete.** It re-reads rows whose watermark moved;
a row that was removed simply stops appearing, and nothing in the run says so.
That is why Databricks mode A refuses `sync_not_covered` without the Change
Data Feed: a collection built by watermark would report coverage it does not
have.

Where a change feed exists, a delete arrives as a **tombstone document** at the
row's own path, so the collection records the removal rather than quietly
lacking the row.

## Materializing a filesystem export

The [ClearView examples](../../fixtures/clearview/README.md) exercise the
worker directly. The service cannot bind a landing export to a class
credential. Even with one class and a read-only mount, requesting sync of
these assets returns HTTP 403 (`policy_delegation_unavailable`) without
queueing a job. Do not remove the class or substitute source-native policy.
For the direct tests, provide the worker with the correct isolated export.

Publish an immutable CSV or JSONL export and its manifest together. Declare
stable keys, column types, a distinct `snapshotId` for each revision, and a
SHA-256 for each file. Configure one landing DataSource and one authorization
class per export, with a distinct principal and destination for each class.
The filesystem permissions or worker mounts must enforce that separation.
Matrix uses the configured export for the whole run. Class labels describe
the source and destination boundary, and the adapter provides no per-document
ACL evaluation or synchronization.

For service operations that open the adapter, set
`MUNARIUM_MATRIX_FILE_ROOT` to the read-only export mount. With
`connection.store: file`, specify `connection.manifest` relative to the root
and use root-relative paths inside the manifest. For example, a manifest at
`exports/manifest.json` can name `exports/rows.csv`. File `connection.prefix`
does not scope data paths and a value without a trailing slash is concatenated
directly with `manifest.json` when `manifest` is omitted. The
[landing adapter](../adapters/build-matrix.md#landing) describes the Azure variant.

After a partial upload, retry with the same checkpoint. The worker returns
`partial_result` and seals no count for the failed run. The retry can reuse
documents the peer already accepted. A successful run seals the count and
coverage before returning the next checkpoint. A rerun from the current
snapshot checkpoint has no new work. Renaming the DataSource gives the
documents new paths under the new source name. Manage the prior paths through
the destination's retention workflow.

The Server can reuse an existing seal for the same logical count in the same
tenant and class. Check the evidence manifest's source and snapshot before
citing it as coverage for a specific run.

A changed file under its declared hash or an incompatible type fails with
`schema_drift` before upload. When a row limit excludes records, the count
describes the materialized rows and its manifest reports the excluded rows.
An advanced checkpoint identifies the snapshot even when a row limit excluded
part of it. Configure a limit that covers the whole export when full coverage
is required.

[Fictional fixtures and qualification commands](../../fixtures/clearview/README.md)

## Reading the coverage statement

Every run reports four numbers, and they are separate on purpose:

- `records_read` — what the source returned
- `records_rendered` — what became a document
- **`records_excluded`** — dropped by policy or drift
- `documents_uploaded` / `documents_skipped`

`records_excluded` is never folded into a total. **G4 says a collection states
the rows it covers AND the rows it excludes**, and a page that summed them away
would be undoing the guarantee.

`documents_skipped` being high is normal on a resnapshot: the server's
idempotency store recognises bytes it already holds.

## When it refuses

| | |
|---|---|
| `sync_not_covered` | The adapter cannot materialize in the mode asked for. |
| `checkpoint_gap`, `cdc_checkpoint_gap`, `cdf_checkpoint_gap` | The position is behind what the source can replay. See [the resnapshot runbook](../ops/runbooks.md#1-resnapshot-a-collection). |
| `schema_drift` | The source's shape moved. Fail-closed by design. |

Full vocabulary: [errors.md](../errors.md).

## What mode A does not do

It does not compare anything to canon — that is [mode C](mode-c-reconcile.md).
It does not compute aggregates — that is [mode B](mode-b-query.md). And it
never issues DDL or DML against the source; the posture is proven read-only at
connect time and refuses a role holding DML.
