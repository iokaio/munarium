# Query-document declaration: coordination design

This declaration coordinates the 1.5.2 query-document and NoSQL
query-contract work. Matrix can apply and run this asset; adapter support
depends on the available Mode B implementation.

A `QueryDocument` is a separate asset with an ordered `spec.sections` list.
Each section names an existing reviewed `QueryContract` and binds its declared
parameters. A reserved slice binding supplies the same date to each section;
the other bindings are literal typed values. The declaration contains no
statement text and does not select an adapter or dialect. Each section executes
through its contract's ordinary Mode B path and seals its own evidence.

```yaml
apiVersion: munarium.ioka.io/v1
kind: QueryDocument
metadata:
  name: monthly-pipeline
  version: 1
spec:
  outputPrefix: reports/pipeline
  authorizationClass:
    accessLevel: 2
    compartments: [sales]
  slices:
    dates: ["2026-09-30", "2026-10-31"]
  sections:
    - name: opportunities
      contract: open-opportunities@1
      sourceClass: sales
      parameters:
        as_of: { slice: true }
    - name: accounts
      contract: active-accounts@1
      sourceClass: sales
      parameters:
        as_of: { slice: true }
```

The intended path is `<outputPrefix>/<document-name>/<slice>.md`. A section's
contract description, bindings, typed result, derivations, completeness,
snapshot information, evidence ID and logical result hash appear in that
section. Sections retain declaration order. Their reads may occur at different
times and have different snapshot markers; the document must not claim a
shared atomic snapshot unless that is independently established. A failure to
execute or seal any section prevents publication of the whole document.

The document class is mandatory. Each section's `sourceClass` must resolve an
explicitly declared source class under the existing authorization rules, and the document
class must dominate every section's class. A source-native fallback class is
not a declaration of a document class. Collection access must enforce the
document class; metadata alone is not an access control.

## History declaration

The optional `spec.history` on a `QueryContract` names a reviewed
historical-read capability independently of the adapter:

```yaml
spec:
  history:
    preservesHistory: true
    effectiveTimeFields: { events: effective_at }
```

`preservesHistory` asserts that the data and the reviewed statement together
can reconstruct the state for the requested slice, including updates and
deletions. `effectiveTimeFields` maps each source table to the date or timestamp
attribute or column used by a versioned-record or event-item design. A past slice
requires each field in `reads.columns` and a direct, top-level comparison to a
slice-bound Date parameter for each source alias in every reviewed statement.
Both reviewed and compiled filters must match
the allowlisted grammar in the [query-document guide](../guides/query-documents.md#historical-slices).
Comments are refused in past-slice statements, in every form and for every
dialect, together with string escapes and quoting forms that engines read
differently. The guard cannot tokenize such text exactly as each engine does,
so it refuses the text instead of interpreting it.
Engine-native historical
reads without such a field are not supported by this check. This declaration
is an operator assertion, not proof that retention, version selection or the
statement is correct. A field name alone cannot establish historical coverage;
for example, filtering current records by `updated_at` cannot recover deleted
or overwritten records. The normal contract review and adapter limits still
apply.

Without `history.preservesHistory: true`, a section may only capture the
current UTC run date, and every declared Date parameter must bind to that slice;
a past backfill is refused.
Every section must satisfy that rule independently. A truncated section is
refused; the document is not published with incomplete results presented as
complete.

## Publication and retries

Matrix records the publication decision durably and coordinates its workers
before upload. A slice path is immutable within that coordination boundary.
Re-running the same slice with the same section results is a no-op, preserving the
original captured time and evidence references. A changed result refuses rather
than overwriting the document. This avoids inventing a supersession protocol
before one exists. If an upload is not confirmed, Matrix retains its original
bytes. A retry of a pending reservation sends those bytes without re-executing
the sources, even if the source or UTC date has changed. A manifest diff does
not provide an atomic create-only operation.

Server bulk ingest permits replacement at an existing path. The Matrix
reservation can coordinate only workers sharing its store; it cannot stop an
independent Server writer or a second Matrix store. Reserve the output prefix
for one Matrix deployment and its query documents. Protect it from other
writers in Server. If that isolation cannot be established, immutable
publication cannot be guaranteed by this design.

The existing queue runs submitted work but does not establish a recurring
calendar schedule. An operator scheduler or cron can submit slices until a
recurring scheduler is implemented. The cross-repository evidence and bulk
ingest wire contract is unchanged. Matrix has its own REST and gRPC operations for submitting runs and listing
slice status.
