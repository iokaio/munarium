# Munarium Matrix

The **structured-evidence plane** of Munarium: a separately deployed Rust
service that registers formal data sources, materializes governed record
collections from them, executes verified query contracts against them, seals
the exact typed evidence an answer used into munarium-server, and produces
typed observations the server's ledger can reconcile against document-derived
claims.

The server stays the governance authority. Matrix never talks to a model
provider, never writes a server table, and never issues DDL or DML against a
customer source.


> **Status.** Munarium Matrix **1.6.0** was published on 2026-12-09 as
> `docker.io/iokaio/munarium-matrix:1.6.0`. It serves HTTPS by default and moves
> console operations to Munarium Server 1.6.0. Use `mxctl` for direct Matrix
> operation. See the [image digest and signature check](CONTAINER.md#published-image-160),
> [release notes](CHANGELOG.md), [1.5 to 1.6 upgrade guide](docs/ops/upgrade-1.6.md)
> and [documentation index](docs/README.md).
>
> **What is validated, and how.** Every adapter row in
> [docs/adapters/build-matrix.md](docs/adapters/build-matrix.md) states what that adapter can do,
> what it refuses, and what it has actually been run against — a claim there is backed by a
> conformance tier or it is marked as not run. The refusal registry
> ([docs/errors.md](docs/errors.md)) is kept honest by a test. `SCENARIOS.md` is generated, so it
> cannot drift from what exists.
>
> **What is not in this repository.** The adapters for analytics platforms — Databricks, BigQuery,
> Snowflake, Cube and dbt — are part of **Munarium Matrix Enterprise**, a separate proprietary
> product that builds on this one through the same public adapter interface. An asset naming one of
> them validates here and is refused at execution with `adapter_not_available`, naming what it
> needs. See [NOTICE](NOTICE) and [SUPPORT.md](SUPPORT.md).
>

For image publication and signature verification, see the [image release guide](docs/ops/image-release.md). Matrix client packages publish through `iokaio/munarium-clients-publish`; the [clients page](clients/README.md#installation-and-publication) records what each registry holds.

## Why Matrix

Munarium Server answers from governed collections. Matrix is how the systems you
already run get there as **citable, reproducible evidence** rather than live,
ad hoc reads:

- **Materialized documents.** A record becomes a deterministic Markdown document
  and a file becomes a version-pinned upload, from a file store or a mounted
  [local folder](docs/adapters/local-folder.md). Server ingests both; record sync
  seals count and coverage evidence, while document sync reports journal counters.
- **Point in time, two ways.** A [query document](docs/guides/query-documents.md)
  captures reviewed multi-table SQL, DynamoDB PartiQL or Cosmos SQL as one dated,
  immutable Markdown document per time slice, with sealed evidence for each
  section. A past slice runs only when the contract declares preserved history
  and bounds every source table by the slice date. Mode A still updates a record
  document in place; Server's immutable index versions, effective-dated
  publications, ledger `as_of_seq` reads and sealed evidence keep that history.
- **Governed and read-only.** Classes carry access level and compartments, a
  source that cannot be classified is refused, each class reads its source with
  its own credential, and Matrix never writes to a source.

## Use cases

Policy and handbook corpora, incident knowledge, contract and obligation
tracking, audit evidence packs, engineering docs and runbooks, support
knowledge, project status snapshots, onboarding packs, due-diligence data rooms,
cross-system change logs, month-end snapshots from reviewed SQL over
PostgreSQL, dated captures from DynamoDB and Cosmos DB, and a team folder on a
mounted drive. Each is written up with its sources, output and
limits in [Getting the most from Munarium Server with Matrix](docs/guides/maximizing-munarium.md),
with a step-by-step how-to, five diagrams and a section on what not to
materialize. Cases that need Box, Google Drive, SharePoint, OneDrive or an
Enterprise adapter are marked not available.

## Documentation

The [documentation index](docs/README.md) lists every document by section, with
reading paths for evaluators, operators, developers, security reviewers and
release reviewers. [docs/HISTORY.md](docs/HISTORY.md) records the current state
and each release.

**AI agents:** start at [docs/ai/README.md](docs/ai/README.md), also indexed by
[llms.txt](llms.txt). Those pages describe how Matrix works, why it exists and
how to run its Docker image in another project.

## New in 1.5

- [Query documents](docs/guides/query-documents.md) render dated, multi-section
  contract results with per-section sealed evidence for Server indexing.

- Mode A materialization from [Azure Cosmos DB for NoSQL](docs/adapters/cosmos.md)
  and [DynamoDB](docs/adapters/dynamodb.md), plus [filesystem landing qualification](docs/guides/mode-a-materialize.md#materializing-a-filesystem-export).
- [DynamoDB Mode B queries](docs/adapters/dynamodb.md#mode-b-queries) use reviewed
  PartiQL with a partition key or an explicitly declared, budgeted scan. Local
  verification uses DynamoDB Local and a mock Server. Live AWS and real Server
  qualification remain open.
- The [DynamoDB query-document guide](docs/guides/dynamodb-query-documents.md)
  describes a local Server search walkthrough and its integration requirements.
- [Document sync and operator denials](docs/adapters/document-sources.md), with
  built-in [Dropbox](docs/adapters/dropbox.md), [Confluence Cloud](docs/adapters/confluence.md),
  [local folders](docs/adapters/local-folder.md), and [Azure Blob, S3 and Google Cloud Storage](docs/adapters/document-object-stores.md)
  connectors. [Box](docs/adapters/box.md), [Google Drive](docs/adapters/gdrive.md),
  and [SharePoint Online and OneDrive](docs/adapters/msgraph.md) ship as unregistered libraries.
  Vendor-service validation remains open for the new cloud integrations.
- [Document-source and denial REST operations](docs/api/rest.md#document-sources-and-denials--control-matrix-15)
  and [Matrix client compatibility](clients/README.md#compatibility).

## About this repository

This directory holds Matrix, its contract, and its Python, .NET and Java
clients ([clients/](clients/README.md)). It is part of
[iokaio/munarium](../README.md), beside [Munarium Server](../server/README.md).
Matrix was developed in `iokaio/munarium-matrix` from September to December 2026
and then imported here; its image releases and client publishing
[still run from other repositories](../docs/monorepo.md#what-has-not-moved-yet).
The service, container image, Helm app version and clients share one version.
This checkout builds 1.6.0.

Matrix and Server share no crate or path dependency. They meet only at the
versioned wire contract in [contract/](contract/).

Matrix 1.6.0 targets Server 1.6.0 by default and reports `exact` for
Server 1.6.x. For transport and upgrade sequencing, see the
[Matrix 1.6 upgrade guide](docs/ops/upgrade-1.6.md).

Build Matrix from this checkout using its Dockerfile or Rust workspace. The
Server's `iokaio/munarium` image contains Server and `mmctl`; it does not contain
Matrix or `mxctl`. Matrix's compatibility check distinguishes an exact version
match from a compatible major; see [the user guide](docs/getting-started/user-guide.md).

### Matrix in the Munarium Governance Platform

The original platform design placed Matrix in the mediation plane for governed
reads. Matrix stays read-only, never issues DDL or DML against a customer
source, never talks to a model provider, and never writes a Server table. Its
pre-declared queries, bounded parameters, schema fingerprints, result schemas,
denied columns and typed refusals were the model for the proposed Gate integration.

The original design proposed three integrations beyond Matrix 1.6.0. They
cover registering approved query capabilities with Registry, accepting the
platform's verified identity context, and assembling
evidence packets for Council. A read's consequence will be classified by what it
discloses, what it costs and where its output goes, not by the fact that the
statement is `SELECT`. The analytics adapters for Databricks, BigQuery,
Snowflake, Cube and dbt remain Munarium Matrix Enterprise. Making those
adapters open source would require a separate decision.

## What is here

```
matrix/
├── contract/          Wire contract: JSON Schemas + examples, vendored by the Server
├── src/
│   ├── munarium-matrix-core/            pure kernel — canon@1 identity, refusals, compiler, rendering
│   ├── munarium-matrix-types/           asset grammar + contract DTOs + validators
│   ├── munarium-matrix-adapter/         the SourceAdapter seam, capabilities, parameter binding
│   ├── munarium-matrix-adapter-landing/ manifest-driven immutable exports (CSV/JSONL)
│   ├── munarium-matrix-adapter-postgres/ role-posture proof, snapshot/watermark reads, execute
│   ├── munarium-matrix-adapter-mysql/    the second SQL engine behind the same seam
│   ├── munarium-matrix-adapter-sqlserver/ the third
│   ├── munarium-matrix-server-client/   thin client for munarium-server + a conformant MockServer
│   ├── munarium-matrix-store/           Postgres persistence, schema matrix.*
│   ├── munarium-matrix-workers/         sync (A), query (B), reconcile (C)
│   ├── munarium-matrix-server/          the binary: REST :8180, ops :9190
│   ├── munarium-matrix-client/          Rust client for Matrix's own API
│   └── munarium-matrix-cli/             mxctl
├── conformance/       scenarios that run in-process and over HTTP
├── clients/           the Python, .NET and Java clients for Matrix's REST API
├── deploy/            the Helm chart
├── fixtures/t0/       the adversarial fixture, with every planted trap documented
├── scripts/, tools/   boundary, documentation, notices and validation-receipt tooling
└── docs/
```

## Quickstart

Run from this directory (`matrix/`). The test scripts require PowerShell 7 and the Rust
toolchain selected by [rust-toolchain.toml](rust-toolchain.toml). Docker with
Compose is needed for the database and service checks.

```powershell
# offline: unit tests, boundary checks, contract validation. No database.
./test.ps1

# + store and conformance against an owned disposable Postgres
./test.ps1 -Postgres

# the gates a reviewer expects
./test.ps1 -Gates
```

Run the development stack. Its Compose configuration explicitly opts out of
TLS on the fixture network and local ports.

```powershell
docker compose up -d --build  # REST :8180, gRPC :50151, ops :9190
$env:MUNARIUM_MATRIX_URL = 'http://localhost:8180'
$env:MUNARIUM_MATRIX_TOKEN = 'mxdev'
cargo run -p munarium-matrix-cli -- version
cargo run -p munarium-matrix-cli -- validate -f fixtures/assets/valid/datasource.crm.yaml
cargo run -p munarium-matrix-cli -- apply -f fixtures/assets/valid/datasource.crm.yaml
cargo run -p munarium-matrix-cli -- list datasources
```

These are development credentials and ports. `cargo run` executes `mxctl` from
source; building the container does not install that command on your host.
Contracts and mappings must be applied before verification or reconciliation.
See [the user guide](docs/getting-started/user-guide.md) for the full asset workflow.

To exercise evidence sealing, configure Matrix's peer with the published
Munarium Server 1.6.0 image. Run from `matrix/`.

```powershell
$env:MUNARIUM_SERVER_IMAGE = 'docker.io/iokaio/munarium:1.6.0@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36'
$env:MUNARIUM_MATRIX_COMPOSE_SERVER_URL = 'http://munarium-server:8080'
docker compose --profile server up -d --build
```

The base stack alone can manage assets; operations that need the Server to seal
evidence fail without that peer. The optional Server publishes port 18080. To build that Server from source
instead, set `MUNARIUM_SERVER_SOURCE` to `../server` and use the `server-source`
profile. Without that variable the profile looks for a separate `munarium`
checkout beside this directory.
Matrix 1.6.0 reports `exact` for a Server 1.6.x peer.

## The five ideas worth knowing

**1. Two hashes, never conflated.** `logical_result_hash` answers "is this the
same answer?"; `artifact_hash` answers "are these the same bytes?". A CSV and a
Parquet serialization of one result share the first and differ in the second.
`canon@1` (`contract/canonicalization.schema.json`, implemented in
`munarium-matrix-core/src/canon.rs`) is the normative rule, and a test asserts
the code and the schema agree.

**2. A result that cannot name its rows cannot be sealed.** A contract declares
key columns or a total `orderBy`. Under keys the result hashes as a multiset, so
row order is irrelevant; under position it hashes as a sequence and needs a
total ordering. Declaring neither is a refusal, at apply time.

**3. Refuse before degrade.** Every failure is a typed [`Refusal`] with a
closed `class` the server switches on and an open `code` an operator reads.
There is no "best effort" path: a truncated result is marked truncated and
cannot back a completeness claim; an ambiguous identity files a finding and
merges nothing; a schema change refuses until a human records a decision id.

**4. String concatenation is not an implementation.** A contract's SQL is
parsed, walked against an allowlist of declared tables, columns and
deterministic functions, and rewritten to positional placeholders. `SELECT *`,
subqueries, `now()`, and any non-`SELECT` statement are refused. A denied
column is refused in *every* clause, not just the projection.

**5. Evidence is regulated data.** Every artifact carries an authorization
equivalence class, and a session resolving a citation must **dominate** it —
at least the access level, and every compartment. Domination is a conjunction,
tested in both directions.

## The boundary

Matrix never depends on a Munarium Server crate and the Server never depends on
a Matrix crate. The only shared thing is `contract/`, cut by
`contract/publish.py` and vendored into
[`server/contract/matrix/`](../server/contract/README.md), where a test verifies
every vendored file against its lock. `test.ps1` also compares a fresh cut with
that copy when `MUNARIUM_SERVER_CONTRACT_DIR` holds the absolute path of
`server/contract/matrix`.

The [publication guide](docs/contract-publication.md) describes the separately
versioned ClearView consumer profile and the checks for the Server handoff.

This is enforced, not asked for: `test.ps1` and CI both run a `cargo tree` grep
that fails if any server crate appears in the graph — which also catches "just
use the official Rust client", since that client path-depends on server crates.

`munarium-matrix-core` additionally depends on no runtime at all: no `sqlx`, no
`reqwest`, no `axum`, no `tokio`. That is what lets the evidence-identity rules
be tested exhaustively in milliseconds.

## Testing

Local profiles emit the same source-bound validation receipts as Server. Exit 0
means every selected requirement passed; 1 means failure; 3 means required
coverage was unavailable or the source changed. `-ReceiptPath` selects the output;
otherwise it is under `scratch/validation/<run-id>/receipt.json`.
Ignored and early-return scenarios never establish stateful coverage. The shared
[receipt contract](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/validation.md#outcomes-and-receipts)
applies to Matrix too; `tools/validation.ps1` is Matrix's copy of that
runner.

| Tier | Where | Cost | When |
|---|---|---|---|
| offline | `./test.ps1` | $0 | every change |
| PostgreSQL | `./test.ps1 -Postgres` | $0 | database changes |
| HTTP/gRPC/SQL Server | `./test.ps1 -BlackBox` | $0 for local fixtures | integration changes, and independently in CI |

`-Postgres` creates a UUID-named container from the pinned, already-loaded image,
copies only tracked fixture SQL, publishes an ephemeral loopback port, and removes
only its recorded container and anonymous volume. It never reuses or deletes a
developer's Compose database. The default workspace tier clears test environment
variables for its children and restores the caller's values afterward.

`-BlackBox` uses an explicitly prepared disposable stack. Set
`MUNARIUM_MATRIX_TEST_DATABASE_URL`, `_URL`, `_TOKEN`, `_MGMT_TOKEN`, `_GRPC`,
and `_SQLSERVER` (each with the `MUNARIUM_MATRIX_TEST` prefix). The database must
contain the tracked `fixtures/t0/sql` schema and CDC fixtures; Matrix needs a
Server peer for sealing. The runner does not provision or clean up that caller-owned
stack. For source-native queries, use a source schema containing
only tables with row-level security. On a local fixture, the existing
`crm.opportunities` table can be copied with its grants and row policy into a
separate database for the source credential. Set `MUNARIUM_MATRIX_TEST_SOURCE_DB`
to that database when preparing the fixture.

To test a TLS Matrix, set the REST and gRPC URLs to `https://` and set
`MUNARIUM_MATRIX_CA_BUNDLE_FILE` if the listener uses a private CA. Missing
configuration yields an incomplete receipt. A configured broken service fails. This replaces automatic mutation of fixed-name Compose resources.
The manually dispatched CI provisions its own stack.

`-MySql` explicitly selects the MySQL tier and requires
`MUNARIUM_MATRIX_TEST_MYSQL`; an open local port no longer silently selects it.
`-All` selects gates, PostgreSQL, black-box and MySQL. The optional measurement
campaign is explicitly `not_requested`; run its separately frozen harness when
its workload and environment are ready.
Offline adapter controls: `py -m unittest discover -s tools -p test_validation.py`.
Live analytics tiers belong to Munarium Matrix Enterprise.

## Environment

| Variable | Meaning |
|---|---|
| `MUNARIUM_MATRIX_ROLE` | `control` \| `query` \| `sync` \| `reconcile` \| `all` |
| `MUNARIUM_MATRIX_HTTP_ADDR` / `_OPS_ADDR` | listeners; default `0.0.0.0:8180` / `0.0.0.0:9190` |
| `MUNARIUM_MATRIX_GRPC_ADDR` | query-role listener; default `0.0.0.0:50151`; `disabled` turns it off |
| `MUNARIUM_MATRIX_TLS` | REST and gRPC serve TLS (default `enabled`, 1.6.0); `disabled` is the explicit plaintext opt-out. See [transport security](docs/security/transport.md). |
| `MUNARIUM_MATRIX_TLS_CERT_FILE` / `_TLS_KEY_FILE` | PEM certificate chain and key; required while TLS is enabled |
| `MUNARIUM_MATRIX_OUTBOUND_TLS` | `required` (default): Server and issuer URLs must be `https://`; `optional` accepts `http://` |
| `MUNARIUM_MATRIX_CA_BUNDLE_FILE` | extra PEM trust anchors for Server, the issuer and journal export |
| `MUNARIUM_MATRIX_AUDIT_EXPORT_FILE` | path to the operator file for [journal export](docs/ops/audit-export.md) on control and all replicas, off by default |
| `MUNARIUM_MATRIX_DATABASE_URL` | schema `matrix`, role `matrix_owner` |
| `MUNARIUM_MATRIX_DB_MAX_CONNS` | Max PostgreSQL connections per process. Default 10. Minimum 2 for `sync` and 3 for `all`. |
| `MUNARIUM_MATRIX_AUTH_MODE` | `static` (default) \| `disabled` |
| `MUNARIUM_MATRIX_STATIC_TOKENS` | `token:tenant:role,...` where role is `rw` \| `ro` \| `mgmt` |
| `MUNARIUM_MATRIX_SERVER_URL` | munarium-server base URL |
| `MUNARIUM_MATRIX_SERVER_INLINE_SEAL_BYTES` | Maximum canonical CSV bytes per inline seal. Defaults to 1,048,576. [Update Server first](docs/guides/mode-b-query.md#raising-the-inline-seal-limit) before raising it to at most 8,388,608. |
| `MUNARIUM_MATRIX_SERVER_TOKEN_REF` | reference to the server token; resolved at call time |
| `MUNARIUM_MATRIX_TARGET_SERVER_VERSION` | Lockstep target (default `1.6.0`). A major mismatch refuses to start. |
| `MUNARIUM_MATRIX_SECRET_<NAME>` | Bare credential reference, uppercased with hyphens replaced by underscores. Used for source credentials, Server ingest targets and the Confluence OAuth encryption key. |
| `MUNARIUM_MATRIX_FILE_ROOT` | Root mount for filesystem `landing` manifests and export files. |
| `MUNARIUM_MATRIX_MAX_CONCURRENCY` | per-role ceiling |
| `MUNARIUM_MATRIX_EGRESS_DEFAULT_DENY` | DataSource egress defaults to denied. Document connectors check their own `spec.egress.allowHosts`. |
| `MUNARIUM_LOG` / `MUNARIUM_LOG_FORMAT` | tracing filter (default `info`) and `text` or `json` (image default). `MUNARIUM_MATRIX_LOG`, `MUNARIUM_MATRIX_LOG_FORMAT` and `plain` remain aliases. Common names win. |
| `MUNARIUM_LOG_REDACT_TENANT` | `true` hashes tenant IDs per process in [logs and spans](../docs/reference/telemetry-profile.md#reading-server-and-matrix-logs). Default `false`. |

Roles gate the surface **structurally**: a `sync` container answers 404 on the
registry because it does not mount those routes at all.

For supported `env:` and `file:` references, ambient identity variables,
and required egress hosts, use the [connector and adapter guides](docs/adapters/build-matrix.md).
For the encryption key format and grant recovery, see
[Confluence OAuth](docs/adapters/confluence.md#oauth-bootstrap-and-recovery).

## Ports

REST 8180, gRPC 50151, ops 9190 — no clash with the server's 8080/50051/9090 on one
laptop. The compose Postgres is on 5434 for the same reason.
