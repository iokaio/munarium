# DynamoDB query documents

A DynamoDB query document captures a reviewed PartiQL result as dated,
searchable Markdown. Matrix binds the declared values, reads the table within
the query budget, seals the typed cells and uploads the document to Server.
The document cites the sealed evidence and its logical result hash.

```mermaid
flowchart LR
    A[DynamoDB Local or AWS table] --> B[Reviewed PartiQL contract]
    B --> C[Bounded pages and typed result]
    D[QueryDocument and UTC date] --> C
    C --> E[Sealed evidence]
    E --> F[Dated Markdown]
    F --> G[Server collection and index]
    G --> H[Search and evidence rows]
```

The [local fixture](../../fixtures/dynamodb-query-document/README.md) has been
run with the integrated query-document feature and a local Server 1.5.2 image.

## Reproduce the recorded Server 1.5.2 fixture run

1. Start Docker Desktop in Linux-container mode. Install PowerShell 7, Python,
   Git and this repository's Rust toolchain. Check that Docker can start Linux
   containers.
2. Obtain a clean Server 1.5.2 checkout and build its `server/` directory as
   a local image. Follow the pinned
   [Server container instructions](https://github.com/iokaio/munarium/blob/v1.5.3/server/CONTAINER.md).
   For example, set `$serverCheckout` to that checkout's absolute path and run:

   ```powershell
   $serverCheckout = 'C:/path/to/clean/munarium'
   docker build -t munarium-server:query-documents (Join-Path $serverCheckout 'server')
   ```

   The image stays local.
3. From the root of a Matrix checkout containing both features, run the
   [fixture script](../../fixtures/dynamodb-query-document/run-example.ps1),
   substituting the Server image tag:

   ```powershell
   pwsh -NoProfile -File fixtures/dynamodb-query-document/run-example.ps1 -ServerImage munarium-server:query-documents
   ```

4. Confirm that the output reports two published paths, two indexed paths
   with two evidence rows each, `query_document_history_required` for the
   historical request, and different logical hashes after the data change.
   The [fixture README](../../fixtures/dynamodb-query-document/README.md#run-through-server-search)
   shows the expected output and the files used.

The script builds Matrix, starts disposable PostgreSQL, Server and DynamoDB
Local containers, seeds fictional rows, submits the assets, captures two
documents for the current UTC day and changes an item between them. It builds
and approves a Server index, searches it, verifies the returned cells and the
derived totals of `300` and `350`, and resolves the evidence rows. It removes
its containers and network and stops its hidden Matrix process. If UTC crosses
midnight during capture, run it again.

## Declarations and limits

The complete [DataSource](../../fixtures/dynamodb-query-document/source.yaml)
declares the table, partition and sort keys, typed projection, one source-native
class and loopback-only emulator egress. For AWS credentials, item types,
connection defaults, query limits and refusals, use the
[DynamoDB adapter reference](../adapters/dynamodb.md#query-configuration-reference).
The [customer balance contract](../../fixtures/assets/valid/contract.dynamodb-customer-balance.yaml)
declares the `customer` and `as_of` parameters, the attributes read, result
keys, denied attributes, a `total_balance` derivation and a verified question.
Its statements are reviewed at authoring time; values are bound separately.

The [document template](../../fixtures/dynamodb-query-document/document.yaml)
has the following fields. The script replaces the placeholder date and uses a
distinct document name for each capture. Unknown fields are refused.

| Field | Default | Meaning and limit |
|---|---|---|
| `apiVersion`, `kind` | Required | `munarium.ioka.io/v1` and `QueryDocument`. |
| `metadata.name` | Required | A safe path segment of at most 128 ASCII characters. |
| `metadata.version` | Required | A positive asset version; applied versions are immutable. |
| `spec.outputPrefix` | Required | Relative prefix of at most 900 bytes; each segment follows the name rules, `evidence` cannot be first, and the complete output path is at most 1024 bytes. |
| `spec.authorizationClass.accessLevel` | Required | Nonnegative access level that dominates every section's source class. |
| `spec.authorizationClass.compartments` | Required | At most 64 distinct nonempty strings, each at most 128 bytes and without control characters; use `[]` when none apply. |
| `spec.slices.dates` | Required | 1–366 distinct ISO dates. There is no recurring schedule. |
| `spec.sections` | Required | 1–16 sections, rendered in declaration order. |
| `spec.sections[].name` | Required | Unique safe segment of at most 128 ASCII characters. |
| `spec.sections[].contract` | Required | A reviewed contract pinned as `name@version`, with a positive version. |
| `spec.sections[].sourceClass` | Required | An explicitly declared source class. Mode B uses that class's credential when one is declared. |
| `spec.sections[].parameters` | Required | Up to 64 named bindings. Use `{ slice: true }` for a declared date parameter or a typed literal. |
| Literal `type`, `value` | Required for a literal | A Matrix type and value, such as `{ type: string, value: customer-1 }`. |
| Literal `scale`, `elementType` | Absent | Supply when required by the value's type. |

Safe segments contain ASCII letters, digits, `-`, `_` or `.`, and cannot be
empty, `.` or `..`. The path is `<outputPrefix>/<name>/<date>.md`. The
effective execution limits are the smallest source, contract and request
limits. For DynamoDB PartiQL, `maxRows` also limits the number of pages Matrix
will request. Each request asks for at most one evaluated item, so a selective
filter can exhaust the page budget before finding `maxRows` matching rows and
can require one HTTP round trip per evaluated item. An incomplete continuation
or exceeded limit refuses the result rather than sealing a partial document.

## Consistency and history

`connection.consistentRead: true` requests strongly consistent item reads;
the default is eventual item reads. Neither choice gives a point-in-time
snapshot across pages. The sealed manifest records the read choice and states
that there is no snapshot isolation; it does not invent a snapshot token.
DynamoDB offers no query time travel. Its point-in-time recovery restores a
table and is not query isolation.

A capture-now slice uses the current UTC date; without preserved history every
Date parameter must bind to that slice. A past slice requires the reviewed
contract to declare `history.preservesHistory: true` and an effective-time
attribute, with a direct upper-bound comparison to a slice-bound Date parameter
as described in the [historical-slice rules](query-documents.md#historical-slices). The
assertion must be true of the retained data and the reviewed query, including
updates and deletions. A filter on a current-state table does not reconstruct
overwritten or removed items. The fixture therefore makes no history claim and
expects a historical request to be refused. A future date is refused even if
history is declared. Sections run independently and do not share an atomic
snapshot.

## Troubleshooting

| Result | Action |
|---|---|
| `query_document_history_required` | Capture the current UTC date, or review and declare actual historical coverage before requesting a past slice. |
| `query_document_future_slice` | Choose a declared nonfuture date. |
| `query_document_slice_changed` | Use a new document name for changed results; a reserved path cannot be replaced with a different capture. |
| `not_covered` | Check the table, partition-key equality or explicit scan declaration, supported PartiQL syntax, named parameters and source class. |
| `policy_denied` or `policy_delegation_unavailable` | Check denied attributes, egress, the document and source classes, and the selected class's credential reference. |
| `schema_drift` | Reconcile the table keys and source projection with the declared result, then reverify. |
| `budget_exceeded`, `result_too_large`, `result_truncated` or `partial_result` | Narrow the reviewed query or adjust authorized limits; inspect pagination and do not use a partial total. |
| `deadline_exceeded` | Retry with an appropriate deadline or reduce the amount read. |
| A slice remains pending | Check the Matrix sync worker and Server connection. A queued job alone does not prove publication. |
| Search has no path | Check publication, the exclusive collection prefix, index build, verification and approved cutover. |

See the [refusal registry](../errors.md) for the complete vocabulary. Server
collection access and an exclusive output prefix are operator responsibilities.
The local example does not validate live AWS IAM, KMS, capacity or managed
service behavior.
