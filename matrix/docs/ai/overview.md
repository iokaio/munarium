# Overview for AI agents

Part of the [agent documentation](README.md). Describes the Matrix 1.6.0 checkout.

## What Matrix is

Munarium Matrix is the structured-evidence plane of Munarium. Munarium Server
reasons over documents; Matrix gives it governed access to formal data sources
such as databases and document stores. It is one Rust binary
(`munarium-matrix`), shipped as one container image, that runs in one of five
roles. Its own state lives in PostgreSQL.

Source: [README.md](../../README.md), [architecture](../concepts/architecture.md).

## Why it exists

An answer that quotes a number from a database needs the same governance as an
answer that quotes a document: who was allowed to read it, exactly what was
read, and whether the same result can be shown again. Matrix provides that by
construction:

- Everything it can do is declared in advance in an immutable, versioned asset.
  Runtime input fills declared parameters and cannot widen a query.
- Every result is sealed into the Server as typed evidence with an identity, so
  an answer cites `evidence/<id>` and a reader can resolve it.
- Anything it cannot do correctly is a typed refusal, never a best-effort answer.

## Three modes

| Mode | Name | What it does |
|---|---|---|
| A | Materialize | Renders source rows into a governed record collection, uploaded to the Server as documents with a coverage statement. |
| B | Query | Executes a pre-declared contract or semantic view and seals the typed result. |
| C | Reconcile | Observes the source, compares it with the Server's ledger and files findings; once promoted, proposes claims. |

Guides: [mode A](../guides/mode-a-materialize.md), [mode B](../guides/mode-b-query.md),
[mode C](../guides/mode-c-reconcile.md).

Two further ways to deliver documents sit beside the modes:

- **Document sync** uploads files from a document source as version-pinned
  documents. From 1.5.2 the registered `folder` connector reads a directory
  mounted read-only under `MUNARIUM_MATRIX_FOLDER_ROOT`
  ([local folder](../adapters/local-folder.md)).
- **Query documents** (1.5.2) run reviewed mode B contracts for a declared date
  and publish one immutable Markdown document per time slice
  ([query documents](../guides/query-documents.md)). See
  [Point-in-time query documents](#point-in-time-query-documents).

Why and when to use each is in the
[use-case guide](../guides/maximizing-munarium.md).

## Architecture

```text
caller (Server, CLI, client, MCP agent)
        │  REST :8180   gRPC :50151   MCP POST /mcp on :8180
        ▼
munarium-matrix (role: control | query | sync | reconcile | all)
        │                         │                         │
        ▼                         ▼                         ▼
PostgreSQL schema `matrix`   customer sources          Munarium Server
(registry, journal, jobs)    (read-only, via adapters) (seal evidence, ingest documents)
```

- **Roles.** `control` serves the registry, validation, journal and reports. `query` serves execute, verify, gRPC and `/mcp`. `sync` runs mode A
  jobs. `reconcile` runs mode C passes. `all` runs everything in one process. A
  role does not mount routes it does not serve, so they answer 404. The sync
  worker also runs document sync and query-document slices.
  Source: `src/munarium-matrix-server/src/config.rs`, [architecture](../concepts/architecture.md#runtime-roles).
- **Adapters** read sources through one public interface, the `SourceAdapter`
  trait in `src/munarium-matrix-adapter`.
- **The Server boundary** is the wire contract in `contract/`. Matrix and the
  Server share no crate; Matrix calls the Server over REST.

## How a query flows (mode B)

```text
intent → tenant check → budget reserve → load asset
       → compile (allowlist walk over a parsed SQL AST)
       → adapter.execute
       → declared result shape applied
       → seal into Munarium Server
       → EvidenceBlock returned, journal row written
```

REST, gRPC and MCP all call the same execution path
(`src/munarium-matrix-server/src/execute.rs`), so policy cannot differ by
transport. Source: [architecture](../concepts/architecture.md#how-a-query-actually-flows).

## Point-in-time query documents

Added in 1.5.2. A `QueryDocument` names 1 to 16 sections, each a reviewed
contract pinned as `name@version`, and 1 to 366 explicit slice dates. Running a
slice queues a job on the sync worker:

```text
run (document, slice date) → sync job
       → each section: execute its contract (mode B path) → seal its own evidence
       → render one Markdown document
       → reserve the path <outputPrefix>/<name>/<date>.md → bulk ingest into the Server
```

- **Sources.** A section's contract can be SQL over PostgreSQL, MySQL or SQL
  Server, DynamoDB PartiQL or Cosmos SQL. A shared date is not an atomic
  snapshot across sections.
- **A slice is immutable.** A rerun with the same result keeps the first
  capture. A different result for a reserved path is refused with
  `query_document_slice_changed`. A future date is refused with
  `query_document_future_slice`.
- **Nothing is scheduled.** A caller submits each date. A job id is not proof of
  publication; read the slice status until it reports `published: true`.
- **Current date by default.** Without a history declaration, a section runs
  only for the current UTC date and every Date parameter must bind to the slice.

The **past-slice statement guard** decides whether an earlier date may run. A
contract must declare `spec.history.preservesHistory: true` and an
`effectiveTimeFields` map from each source table to its effective-time field.
Then, in both the reviewed statement and the compiled one:

- every table reference is bounded by a direct comparison between its
  effective-time field and a slice-bound Date parameter, at or before the slice;
- filters stay inside an allowlisted grammar: comparisons, `AND`, parentheses,
  `IS NULL`, `IS NOT NULL` and `IN` with a literal list. `OR`, `BETWEEN`,
  `CASE`, `LIKE`, functions, arithmetic, subqueries, set operations, `HAVING`
  and outer or cross joins are refused;
- comments are refused in every form, along with string escapes and quoting
  forms that engines read differently.

A statement that fails is refused with `query_document_history_required`. The
declaration is an assertion by the contract's reviewer; Matrix does not prove
that the source really preserves its history. Do not paraphrase these rules when
writing a contract: read
[Historical slices](../guides/query-documents.md#historical-slices).

Sources: [query documents](../guides/query-documents.md),
`src/munarium-matrix-core/src/query_document.rs`,
`src/munarium-matrix-workers/src/query_document.rs`.

## Authorization classes and credentials

A source declares its authorization classes, each with an access level and
compartments. From 1.5.2:

- **A class can name its own credential.** Matrix selects the class before it
  connects, and queries, sync and reconcile read the source with that class's
  credential. A class or credential that cannot be used is refused with
  `policy_delegation_unavailable`; there is no fallback to a source-wide
  credential.
- **One class is chosen, or the request is refused.** Interactive mode B reads
  under the highest-level class the session dominates. Contract and view
  verification run as the source's highest class. From 1.5.3, two or more
  classes tied at that highest level are refused with
  `class_selection_ambiguous` before Matrix connects; 1.5.2 used the first
  one declared. A caller cannot name a class. Sync, reconcile and
  query-document sections match their class by exact name. See
  [how a class is chosen](../guides/mode-b-query.md#how-a-class-is-chosen).
- **Support differs by adapter.** PostgreSQL, MySQL and SQL Server open a
  separate connection per class. Cosmos DB and DynamoDB use class credentials
  for mode B only. PostgreSQL CDC refuses one
  (`cdc_class_credentials_not_supported`), and `landing` refuses class
  credential binding. Probe and introspection describe the DataSource principal.
- **Multi-class mode A to a shared destination is refused.** A collection
  carries one class, and this release cannot verify a separate Server
  destination for each class of one source, so a multi-class mode A sync is
  refused with `sync_destination_not_isolated`. Give each class its own
  destination or split the source. Single-class sync is unchanged.

Sources: [support matrix](../adapters/build-matrix.md),
[mode A guide](../guides/mode-a-materialize.md), [errors.md](../errors.md),
`src/munarium-matrix-workers/src/classes.rs`.

## Assets

All behaviour is declared as YAML assets with `apiVersion: munarium.ioka.io/v1`.
An applied version is immutable; a correction is a new version.

| Kind | Declares |
|---|---|
| `DataSource` | Adapter kind, connection metadata, a credential reference, egress allowlist, required role posture, limits, sync policy. |
| `DocumentSource` | A document connector, credential references, egress, scope, byte limit and Server ingest targets. |
| `QueryContract` | One reviewed statement per dialect (SQL, DynamoDB PartiQL or Cosmos SQL), typed parameters, the tables and columns it may read, the result schema, verified questions and, optionally, a history declaration. |
| `QueryDocument` | Ordered sections that each pin a contract, parameter bindings, explicit slice dates, an output prefix and an authorization class. |
| `DataView`, `MetricView` | Closed lists of measures and dimensions. |
| `ClaimMapping` | Row identity and how source rows map to claims, in shadow or authoritative mode. |

Complete annotated examples are in `fixtures/assets/valid/`. Each file in
`fixtures/assets/invalid/` shows one rule and is named for the finding it
produces. Source: [user guide](../getting-started/user-guide.md#the-assets).

## Rules that never bend

Treat these as invariants when writing code against Matrix or changing it.

1. **Read-only.** Matrix never issues DDL or DML against a customer source,
   never calls a model provider and never writes a Server table.
2. **Refuse, do not degrade.** Every failure is a typed refusal with a closed
   `class` (six values: `not_covered`, `unavailable`, `denied`, `incomplete`,
   `invalid`, `exhausted`) and an open `code`. Clients switch on `class` and
   fall back to it for an unknown `code`. Registry: [errors.md](../errors.md).
3. **Two hashes.** `logical_result_hash` identifies the answer;
   `artifact_hash` identifies the stored bytes. The rule is `canon@1`
   (`contract/canonicalization.schema.json`, implemented in
   `src/munarium-matrix-core/src/canon.rs`).
4. **A result must name its rows.** A contract declares key columns or a total
   `orderBy`; otherwise it is refused when applied.
5. **No free SQL.** A contract's SQL is parsed and checked against declared
   tables, columns and deterministic functions. `SELECT *`, subqueries, `now()`
   and any non-`SELECT` statement are refused. A denied column is refused in
   every clause. Parameters are bound, never concatenated.
6. **Authorization is the source's.** The source role's posture is read from the
   database catalog; a superuser, an owner or a role holding DML is refused.
7. **Tenancy.** Every token belongs to one tenant, and every operation runs
   within the caller's tenant. An evidence manifest declares its tenant, and the
   Server refuses a manifest whose tenant differs from the sealing token's.
8. **Secrets are references.** Assets and configuration hold a reference
   (`env:NAME`, `file:PATH` or a bare name), never a secret value.
9. **Migrations are additive** and applied at startup
   (`src/munarium-matrix-store/migrations/`).
10. **The Enterprise boundary.** Adapters for Databricks, BigQuery, Snowflake,
    Cube and dbt are Munarium Matrix Enterprise, a separate proprietary product.
    An asset naming one validates here and is refused at execution with
    `adapter_not_available`. That is intended behaviour.

Sources: [README.md](../../README.md#the-five-ideas-worth-knowing),
[architecture](../concepts/architecture.md#seven-guarantees), [AGENTS.md](../../AGENTS.md).

## Where the truth lives

| Topic | Path |
|---|---|
| Configuration and defaults | `src/munarium-matrix-server/src/config.rs` |
| Startup, migrations, Server version check | `src/munarium-matrix-server/src/lib.rs`, `src/munarium-matrix-server/src/compat.rs` |
| REST routes | `src/munarium-matrix-server/src/rest.rs`; generated spec in `docs/api/openapi.json` |
| Execution path | `src/munarium-matrix-server/src/execute.rs` |
| gRPC | `src/munarium-matrix-server/src/grpc.rs`, `proto/matrix/v1/matrix.proto` |
| MCP | `src/munarium-matrix-server/src/mcp.rs` |
| Ops listener (`/healthz`, `/readyz`, `/metrics`) | `src/munarium-matrix-server/src/ops.rs` |
| Refusals | `src/munarium-matrix-core/src/refusal.rs`, `docs/errors.md` |
| Evidence identity | `src/munarium-matrix-core/src/canon.rs`, `contract/canonicalization.schema.json` |
| Asset grammar and validators | `src/munarium-matrix-types/` |
| Adapter interface | `src/munarium-matrix-adapter/` |
| Adapters | `src/munarium-matrix-adapter-landing/`, `-postgres/`, `-mysql/`, `-sqlserver/`, `-cosmos/`, `-dynamodb/` |
| Document connectors | `src/munarium-matrix-docsource/` (interface) and `src/munarium-matrix-docsource-*/`, wired in `src/munarium-matrix-server/src/document_sources/`; [document sources](../adapters/document-sources.md) |
| Local folder source | `src/munarium-matrix-docsource-folder/`, [local folder](../adapters/local-folder.md), example in `fixtures/local-folder/` |
| Query documents | `src/munarium-matrix-core/src/query_document.rs`, `src/munarium-matrix-server/src/query_documents.rs`, `src/munarium-matrix-workers/src/query_document.rs`; examples in `fixtures/query-documents/` and `fixtures/dynamodb-query-document/` |
| Class selection and class credentials | `src/munarium-matrix-workers/src/classes.rs` |
| Mode A, B and C workers | `src/munarium-matrix-workers/` |
| Persistence and migrations | `src/munarium-matrix-store/` |
| Wire contract | `contract/*.schema.json`, `contract/examples/`, `contract/VERSION` |
| Tested behaviour | `conformance/src/scenarios.rs`, `conformance/SCENARIOS.md` |
| CLI | `src/munarium-matrix-cli/src/main.rs` |
| Image build | `Dockerfile` |
| Development stack | `docker-compose.yml` |
| Helm chart | `deploy/helm/munarium-matrix/` |
| Boundary rules | `scripts/boundaries.py` |
