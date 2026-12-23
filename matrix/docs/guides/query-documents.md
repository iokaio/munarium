# Query documents

A `QueryDocument` publishes one dated Markdown document from one or more
reviewed `QueryContract`s. Each section executes independently, seals its own
evidence, and records its own snapshot and capture time. The document can be
indexed by Server and found through a collection; readers can use the evidence
ID and logical result hash to check its figures.

```mermaid
flowchart LR
    D[QueryDocument and date] --> Q[Sync job]
    Q --> A[Contract: section one]
    Q --> B[Contract: section two]
    A --> E1[Sealed evidence one]
    B --> E2[Sealed evidence two]
    E1 --> R[Render dated Markdown]
    E2 --> R
    R --> P[Reserve path and bulk ingest]
    P --> S[Server collection and index]
    S --> L[Search and citations]
```

## Declaration

The [fictional fixture](../../fixtures/query-documents/README.md) supplies a
source declaration and two staged SQL inputs. Its [document](../../fixtures/query-documents/document.yaml) uses
[joined](../../fixtures/query-documents/joined-contract.yaml) and
[event](../../fixtures/query-documents/events-contract.yaml) contracts against
the [PostgreSQL fixture tables](../../fixtures/t0/sql/06-query-documents.sql).
The first joins events to account regions; the second renders events separately.
The `as_of` binding supplies the same slice date to both, but each section's
read and evidence are separate. A common date is not an atomic cross-source
snapshot. A document can use contracts for different adapters; adapter support
is the Mode B support shown in the [build matrix](../adapters/build-matrix.md).

Every field below is required unless its default is stated. Unknown fields are
refused. Asset versions are immutable once applied.

| Field | Meaning and limit |
|---|---|
| `apiVersion` | `munarium.ioka.io/v1`. |
| `kind` | `QueryDocument`. |
| `metadata.name` | Document name and path segment, at most 128 ASCII characters. |
| `metadata.version` | Positive asset version. |
| `spec.outputPrefix` | Relative slash-separated prefix, at most 900 bytes. Segments follow the name rules; `evidence` cannot be the first segment. The final path is at most 1024 bytes. |
| `spec.authorizationClass.accessLevel` | Explicit nonnegative integer; no default. |
| `spec.authorizationClass.compartments` | Explicit list, including `[]` when appropriate; at most 64 distinct, nonempty strings of at most 128 bytes, without control characters. |
| `spec.slices.dates` | 1–366 distinct ISO `YYYY-MM-DD` dates. There is no recurring rule or default. |
| `spec.sections` | 1–16 sections, rendered in this order. |
| `spec.sections[].name` | Distinct safe path-style segment, at most 128 ASCII characters. |
| `spec.sections[].contract` | Reviewed contract pinned as `name@version`, with positive version. |
| `spec.sections[].sourceClass` | Explicitly declared authorization class on the source. The document class must dominate it. |
| `spec.sections[].parameters` | Up to 64 named bindings, keyed by the contract parameter names. Use `{ slice: true }` for a date parameter, or a typed literal. No default bindings. |
| Literal `type`, `value` | Required typed value, as in Mode B; for example `{ type: int64, value: "1" }`. |
| Literal `scale`, `elementType` | Optional; default absent. Use when required by the declared value type. |

Safe segments use ASCII letters, digits, `-`, `_` and `.`, and cannot be empty,
`.` or `..`. The path is `<outputPrefix>/<name>/<date>.md`. Each section uses
its contract's result schema, declared order, derivations, denied-column policy
and execution limits. Runtime input never supplies a statement.

## Historical slices

A contract may declare `spec.history.preservesHistory: true` and
`spec.history.effectiveTimeFields`, a map from source table to the effective-time
column or attribute used by a versioned record or event item. The map defaults
to empty; past slices require each field in `reads.columns` and in a direct comparison
to a slice-bound Date parameter in each reviewed dialect statement. The
comparison must be a top-level `AND` conjunct,
without parentheses around it, and bound the field at or before the slice:
`field <= :slice`, `field < :slice`, `field = :slice`, `:slice >= field`,
`:slice > field`, or `:slice = field`. Historical `WHERE` and inner `JOIN ON`
expressions accept only comparisons, `AND`, parentheses, `IS NULL`,
`IS NOT NULL`, and `IN` with a literal list. A comparison uses `=`, `<>`, `!=`,
`<`, `<=`, `>` or `>=` between any two of a column, a literal and a parameter,
so a comparison between two columns, such as `a.id = b.id` or
`e.closed_on >= e.opened_on`, is accepted when joined with `AND`. Such a
comparison is an additional filter; only a comparison between the declared
effective-time field and a slice-bound parameter counts as the bound.
Literals are unsigned numbers, single-quoted strings, booleans
or `NULL`; parentheses may be nested at most 64 levels. The expressions do not
accept scalar functions, arithmetic, `BETWEEN`, `CASE`, `OR`, `LIKE`,
`IS DISTINCT FROM`, `IN` with a subquery or a parameter,
other uses of `NOT`, or nested paths. `HAVING`, multiple `WHERE` clauses, set operations
and file-backed statements are refused; use an
inline reviewed statement with a direct comparison. Map each table name as it
appears in the statement to its effective-time field, and declare every table
and field in `reads.tables` and `reads.columns`. Every table reference must have its own direct bound,
qualified by that reference's alias, in the top-level `WHERE` or that table's
`JOIN ON`. Reviewed and compiled identifiers require exact case and follow the
same quoting rule: double quotes are accepted for PostgreSQL and DynamoDB
PartiQL, and backticks for MySQL. Other quoted forms are refused. In particular,
double quotes are refused for MySQL and Cosmos, where they can denote strings;
SQL Server and Cosmos historical statements use bare identifiers. Unquoted
names that the SQL tokenizer treats as keywords are refused in filters except
`id`, `value`, and `stage`. The PartiQL compiler accepts bare reviewed names and
quotes table and attribute names in its compiled statement; both forms pass
the history guard.
Self-joins need a bound for each alias. Outer and cross joins are refused for
past slices; comma joins are supported.

Engines read comments, string escapes and quoting differently, so a past-slice
statement must also use a plain text form that every supported engine reads the
same way. Matrix checks it in both the reviewed and the compiled statement, for
every dialect:

- Comments are refused in every form: `--`, `/* ... */` (including `/*! ... */`
  and hint comments) and `#`. The markers `--`, `/*`, `*/` and `#` are refused
  anywhere in the statement, including inside a string literal.
- A backslash, and any control character other than tab, line feed and carriage
  return, is refused anywhere in the statement.
- Outside string literals the statement is ASCII only.
- A string literal is a plain single-quoted string. Prefixed forms such as
  `N'...'`, `E'...'` and `X'...'`, dollar-quoted strings, and a literal that
  contains a quote (written `''`) are refused.
- A quoted identifier may contain only ASCII letters, digits, `_`, spaces and
  `-`. Square brackets and braces are refused.
- A number is written with digits and an optional decimal fraction, such as
  `10` or `0.5`. Hexadecimal and exponent forms are refused.
- Semicolons are refused, including a trailing one. `@name` is accepted only as
  a Cosmos parameter. Operator characters other than `=`, `<`, `>`, `!=`, `+`,
  `-`, `*`, `/`, `%`, `||` and `::` are refused.

Bind a value that needs any refused form as a contract parameter. The one
accepted comment is the DynamoDB `/* matrix:allow-scan */ ` annotation at the
start of a statement, which Matrix removes before execution. These text rules
apply to past slices only; a capture for the current date keeps the ordinary
contract rules.

Nested SELECTs, derived tables, common table expressions and subqueries are also
refused. Single-table contracts declare a map with one entry.
For example:

```yaml
history:
  preservesHistory: true
  effectiveTimeFields: { events: effective_on, accounts: valid_from }
```

For that declaration, a joined statement can use
`WHERE e.effective_on <= :as_of AND a.valid_from <= :as_of`, with `e` and `a`
as the aliases of `events` and `accounts`. Before execution Matrix checks the
same bounds on the selected compiled statement. The assertion covers the data *and*
the reviewed query: they must reconstruct updates and deletions throughout the
requested period. The declaration does not prove that retention or the query is
correct. A current-state table filtered by `updated_at` cannot restore removed
or overwritten rows.

Without the assertion, a section can only run for the current UTC date, and
every declared Date parameter must bind to that slice. Past slices are refused.
Future dates are refused for all contracts. All sections
must meet the rule. This is dialect-neutral, including for versioned NoSQL
items. The [DynamoDB Local example](dynamodb-query-documents.md) exercises a
query document through Server search. Cosmos Mode B is covered by an emulator
capture fixture; live AWS and Cosmos service qualification remain pending.

## Run and inspect

Start Matrix with a control role and a sync worker sharing its store, and a
compatible Server reachable by the worker. Configure the fixture source and
its read-only credential, apply the source, both contracts and the document, and ensure
the document class is appropriate for the destination collection. Use a fresh
fixture tenant and an exclusive output prefix. With `MUNARIUM_MATRIX_URL` and
`MUNARIUM_MATRIX_TOKEN` set, from the repository root:

```sh
mxctl apply -f fixtures/query-documents/source.yaml
mxctl apply -f fixtures/query-documents/joined-contract.yaml
mxctl apply -f fixtures/query-documents/events-contract.yaml
mxctl apply -f fixtures/query-documents/document.yaml
mxctl query-documents run fictional-pipeline --slice 2026-09-30
mxctl query-documents run fictional-pipeline --slice 2026-10-31
mxctl query-documents slices fictional-pipeline
```

The runs enqueue jobs; a job ID is not proof of publication. Wait until the
slice status reports `published: true` and check its path. These fixture dates
require a source and contract that preserve their history. Apply a new asset
version for a different explicit date list. The same operations are available
through `POST /v1/query-documents/{name}/runs` with `{"slice":"2026-09-30"}`
and `GET /v1/query-documents/{name}/slices`; apply through `POST /v1/assets`.
The Matrix gRPC control API provides `RunQueryDocument` and
`ListQueryDocumentSlices`. A scheduler or cron must submit each date: the sync
worker processes queued jobs but does not create a recurring schedule.

Bind a Server collection to the output prefix, with access controls at least
as restrictive as the declared document class. Matrix does not send the document
class with the bulk upload; the collection configuration controls access.
Paths are unique across Matrix tenants in the shared Server namespace, so give
each tenant an exclusive prefix. Build and activate its index
before searching it. The prefix must be exclusive to this Matrix deployment:
Server bulk ingest permits path replacement, and the Matrix store cannot lock
other deployments or writers. A result contains each section's evidence ID and
logical result hash. An authorized reader can retrieve sealed rows from Server's
`GET /v1/evidence/{id}/rows` and compare the hash and figures. Document search
citations and evidence row citations refer to different objects.

The checked-in PostgreSQL integration test exercises two slices, changed input,
two sections, sealed evidence and bulk upload against a Server test double. The
[fixture instructions](../../fixtures/query-documents/README.md) also provide a
Windows Docker Desktop script that builds Matrix, starts Server 1.5.2 and
PostgreSQL, and checks indexed search and all four evidence IDs. It can also
start Lens, enroll a semantic index and verify applied embedding and reranking.
Both variants have run locally. Its optional client-example run has also
published a slice through each client against a real Matrix and Server.

The client examples show declaration, run and status handling in
[Python](../../clients/python/examples/query_document.py),
[.NET](../../clients/dotnet/examples/QueryDocumentExample.cs),
[Java](../../clients/java/examples/QueryDocumentExample.java), and
[Rust](../../src/munarium-matrix-client/examples/query_document.rs). A queued
job must still be checked for publication or a refusal.

## Refusals and troubleshooting

| Result | Action |
|---|---|
| `query_document_history_required` | Bind Date parameters to the current slice, or use a reviewed historical contract with a declared effective-time field directly compared to a slice binding. For a past slice, also remove comments and the other [refused text forms](#historical-slices) from the statement. |
| `query_document_future_slice` | Wait until the date or choose a declared nonfuture slice. |
| `query_document_slice_changed` | Preserve the reserved path; use a new document name for a different capture. |
| `result_truncated` | Narrow the reviewed query or raise authorized limits and run a new document; incomplete results are not published. |
| `policy_denied` or `policy_delegation_unavailable` | Check each declared source class and the document's access level and compartments. |
| `not_covered` or `asset_invalid` | Check the pinned contract, date and typed bindings against the declaration. |
| Upload or status remains pending | Check the worker and Server connectivity, then retry the same document version and slice. Matrix publishes the stored immutable capture without re-executing its sources or re-evaluating later contract or authorization changes. There is no operator abandon action. |

See the [refusal registry](../errors.md) for the complete vocabulary. A failed
section prevents publication of the entire document. An unconfirmed upload can
be retried using its stored bytes and evidence. Matrix does not
implement a republish or supersession operation; same-result reruns preserve the
first capture, and changed results are refused.

## Limits

Only explicit dates are supported. There is no `latest` mirror, shared atomic
snapshot across sections, automatic history verification, or recurring
scheduler. Source and contract limits still apply. Server collection access
and exclusive-prefix protection are operator responsibilities; metadata alone
is not an access control. The real-Server check used local PostgreSQL and a
locally built Server image and a separate Lens CPU run. Neither is a
managed-database or production qualification.
