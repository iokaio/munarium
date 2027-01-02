<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Code organization

This page lists the code-organization problems in Server, Matrix and Lens
that make changes slower or riskier than they need to be. It proposes a
change for each one. These are refactors: none of them changes product
behavior, wire formats or stored data unless the entry says so. The
section [Where roadmap features live](#where-roadmap-features-live) then places
every feature from the other roadmap pages in that target layout.

The review read Server at `467e087`, Matrix at
[`6c8468c`](https://github.com/iokaio/munarium-matrix/tree/6c8468c50235b74212408c44ecb193dc8b8a7e1d)
and Lens at
[`f004632`](https://github.com/iokaio/munarium-lens/tree/f0046322d45d6754eedec46d6a51ef80425da29e).
Line and file counts are measured at those revisions. The "why it slows
change" lines and the sizes (S, M, L) are judgments.

## Problems shared by all three

| Problem | Server | Matrix | Lens |
|---|---|---|---|
| Contracts between products are prose, not tests | Parses Lens replies by hand; holds hand-written Matrix management types | Console headers and journal vocabulary are outside its versioned contract | Wire profile is a proposed document only |
| One module holds most of the feature | `munarium-server` library crate | `server/src/rest.rs` | `src/lib.rs` |
| Settings are strings read anywhere | 188 setting names, 78 in `config.rs` | 36 setting names, read in about 20 modules | Acceptable |
| The release version is copied by hand | `1.6.0` in 94 files under `server/` (142 across the repository) | Same pattern | `1.6.0` 91 times in 19 files |
| Database tests are chosen by name in CI | 37 ignored tests selected by flags | 89 ignored tests in `src/` (plus 56 in `conformance/`), selected by 10 CI commands | Not applicable |

Two of these cross product boundaries and should be planned together:

- **Machine-checked contracts between products.** Lens and Server should
  share golden request and response fixtures for every route and refusal
  code. Matrix should publish the console management headers and the
  journal `via` values as a versioned consumer profile, next to its
  existing Server consumer contract. A wire change then fails a test in
  the consuming component before an integration run.
- **One version source per product.** Each product keeps the release
  version and compatibility matrix in one file, and a repository check
  verifies or templates the other mentions.

## Server

Server has about 128,500 production lines and 92,400 test lines of Rust in
21 crates under `server/src/` (plus `conformance`). The `munarium-server` crate holds about 51% of the production
code.

<a id="1-the-product-lives-in-one-binary-crate"></a>

### 1. Server features share one library crate

**Evidence.** The [binary](../../server/src/munarium-server/src/main.rs)
handles the isolated PDF child first and calls `munarium_server::run` for
other invocations. The [internal library](../../server/src/munarium-server/src/lib.rs)
owns startup and declares the feature modules. Only the process entry point
is public.

**Why it slows change.** A feature edit still recompiles the same library
and its unit tests. Other tools cannot reuse an individual feature through
the process entry point.

**Proposal.** Move features into their own crates in this order (L). Start
with the console, then MCP, inference, evidence, sessions and runbooks.
Give each feature a narrow context instead of the whole `AppState`.

### 2. SQL lives in the HTTP crate, and memory and PostgreSQL modes fork everywhere

**Current state.** The HTTP crate still queries tables whose migrations
live in `munarium-store-pg`. Feature code chooses the storage backend
and supplies its own tenant conditions. The
[SQL inventory](../../server/src/munarium-server/src/test_support/sql_inventory.txt)
records the allowed number of production SQLx query sites in each file.
The [Server test](../../server/src/munarium-server/src/test_support/sql_inventory.rs)
rejects new sites and requires the list to shrink when sites disappear.
It counts direct query paths and builder constructors. It cannot resolve
aliases, expand macros or verify the SQL inside a call.

In `munarium-store-pg`, [`tenant_query`](../../server/src/munarium-store-pg/src/lib.rs)
starts a single-table statement with a bound tenant condition.
[`PgSourceStore`](../../server/src/munarium-store-pg/src/sources.rs)
uses it to read, check and delete blobs by tenant and name.

The [tenant inventory](../../server/src/munarium-server/src/test_support/tenant_inventory.rs)
reads the SQL of the three crates that hold queries. Each query on a table
with a tenant column must compare that column with a bound value, for every
such table in it. Otherwise it needs a row with a reason in the
[list](../../server/src/munarium-server/src/test_support/tenant_inventory.txt),
for example a cleanup job over all tenants. The test cannot tell whether the
bound value is the caller's tenant.

The audit of console actions is the first feature behind a store trait.
[`ConsoleAuditStore`](../../server/src/munarium-core/src/console_audit.rs)
has one implementation for each mode, and
[one set of checks](../../server/src/munarium-store-pg/tests/console_audit.rs)
runs against both.

The features that still need PostgreSQL stand in
[one list](../../server/src/munarium-server/src/postgres_only.rs). Their
errors and a field of the
[capability report](../../server/docs/api/capabilities.md#features-that-need-postgresql)
come from it. A test calls every documented route on the memory store and
fails if the list and the answers differ. Its
[header](../../server/src/munarium-server/src/postgres_only_tests.rs) names
what it cannot see. A feature leaves the list with its memory store.

**Why it slows change.** A feature's schema, SQL and handler sit in two
crates with no interface between them. Memory mode loses features one at a
time. Most features still supply tenant conditions
by hand.

**Proposal.** Give each feature a store trait in a store crate, with a
memory implementation or an explicit "unsupported in memory mode"
capability (M to L). Evaluate PostgreSQL row-level security as a second
layer of tenant isolation.

### 3. `AppState` holds everything, and startup is two very long functions

**Evidence.** `AppState` (`state.rs`) has 36 fields: registries,
stores, the inference runtime, metrics, the Matrix client and circuit
breaker, admission, console sessions, fleet and MCP. Some fields exist only
for memory mode, and several are filled after construction through
`OnceLock` because a factory needs a built `AppState`. `AppState::build` is
495 lines and `main::serve` is 446. `main.rs` changed in 23 commits since
August, more than any other source file.

**Why it slows change.** Every subsystem edits the same three functions,
construction order is implicit, and any handler can reach any subsystem.

**Proposal.** Give each subsystem an initialize, start-workers and shut-down
interface with its own handle, and build `AppState` from those handles (M).
This is a prerequisite for item 1's crate split and for item 9.

### 4. One endpoint change touches about 24 files across three API surfaces

**Evidence.** Server has three API surfaces: REST (128 routes in
`rest.rs`), 151 `ServerApiService` gRPC methods generated from
`openapi.json`, and 49 older typed gRPC methods in 8 proto files with their
own idempotency handling. Each of the four SDKs has a generated layer plus
hand-written typed models (Python `models.py` alone is 1,375 lines).
`mmctl` uses the blocking Rust client generated from the same operations as
the SDKs. The inference reporting commit
`c3c945a5` touched 24 files: about 8 generated, the rest hand-edited. The
generated files depend on a fixed order.

**Regeneration.** From `server/`, run `python tools/gate_catalog.py regenerate`
to update the API documents, generated proto, Server bridge, client catalog,
four SDK method layers, OpenAPI models and Python stubs. Add `--check` to list
drift without writing. The [inventory and selection guide](../../server/docs/guides/validation.md#regenerate-the-server-api-files)
explains which changes still require manual review.

**gRPC compatibility.** [`ServerApiService`](../../server/docs/api/grpc.md#services)
is the canonical surface. The older typed services keep their methods and
fields and receive corrections. New methods go on `ServerApiService`.

**Typed models.** Regeneration produces OpenAPI models alongside the released
facades in [Python](../../clients/python/README.md#openapi-models-in-this-checkout),
[Rust](../../clients/rust/README.md#openapi-models-in-this-checkout),
[.NET](../../clients/dotnet/README.md#openapi-models-in-this-checkout) and
[Java](../../clients/java/README.md#openapi-models-in-this-checkout).
The client guides list the retained types and explain how each handles new
fields and enum labels.

### 5. Settings are strings read anywhere

**Evidence.** The Rust code reads 188 distinct `MUNARIUM_*` names.
`config.rs` mentions 78. Other files read the environment 98 times, with 18
reads in `dashboard/mod.rs` alone, and the console settings page lists 19
names again. No reference page lists every setting. Server roles are compared as
strings (`self.role == "rw"`) in two places, and Matrix roles in two more.

**Proposal.** A typed settings registry: name, type, default, whether it is
secret, whether it needs a restart, and its description. That registry
drives parsing, the console settings page and a generated reference page,
and startup can warn about unknown `MUNARIUM_*` names. Make the role an
enum (S to M; do early).

### 6. Crate dependencies do not match the documented layering

**Implemented by the 1.7.1-B5 change, not yet released.**
`munarium-store-pg` took one JSON value type from the wire-type crate
`munarium-api-types`. It now uses `munarium_core::json`. The published wire
crate keeps its own copy, because it may not depend on core, and a test
requires the same source text in both.

The [crate table](../../server/docs/concepts/architecture.md#3-rust-workspace)
has one row for each crate, and `boundaries.crates` compares every row with
the resolved graph. There are no dependency cycles.

Retrieval is not pluggable, and the architecture page no longer says that it
is. The `RetrievalBackend` trait had one implementation and covered only the
older search by shape, so it is gone. `munarium-retrieval` coordinates the
PostgreSQL and datastore engines by name. [Metadata
filters](core.md#work-units) extend the collection search there and do not
need a trait. The server still names `munarium-store-pg` in 24 files;
[item 2](#2-sql-lives-in-the-http-crate-and-memory-and-postgresql-modes-fork-everywhere)
covers that.

### 7. Repinning Matrix requires a governed CI baseline edit

**Evidence.** `server/tools/check_gate_equivalence.py` hashes all of
`server-ci.yml` outside the catalog steps. Nine of the 12 top-level audit notes in
`gate-ci-baseline.json` (617 lines) record that the only workflow change
was a new Matrix revision. The baseline changed in 10 commits.

**Proposal.** Have the workflow read the Matrix revision from
`matrix_pin.rs` at run time, so a repin leaves the hashed workflow
unchanged. Move the audit notes to an append-only log, and hash each job
separately (S to M; maintainer-controlled files under CONTRIBUTING.md).

<a id="8-tests-are-compiled-into-the-binary-and-named-after-tickets"></a>

### 8. Feature tests share a library target and use ticket names

**Evidence.** The Server module tests run together in the library target.
`dashboard/mod.rs` holds about 6,400 lines of tests and 46 raw SQL seeding
queries. Test files include `clearview_c1_tests.rs`, `clearview_r11_tests.rs`
and `v12_tests.rs`.

**Proposal.** After item 1, move tests into each feature crate, name them
by behavior, and seed data through the store layer with a shared fixture
builder instead of raw SQL (M).

### 9. The console is HTML strings inside the Server binary

**Evidence.** `dashboard/` is 32 files and about 32,000 lines including
tests. It builds HTML with `format!` and about 130 raw string literals in
`mod.rs`, without a template engine. `matrix_mgmt/dto.rs` holds 715
hand-written lines of Matrix management types. The 1.6.0 console commit
`b260682b` touched 323 files.

**Proposal.** Move the console into a `munarium-console` crate that uses
templates and calls Server through its admin API (L, after item 3). Take
the Matrix management types from Matrix's published contract (see the
shared contracts above). Running the console as a separate process can be
decided later.

## Matrix

Matrix has about 126,000 lines of Rust, about 35,000 of them tests. The
planned connectors (SAP, Dynamics 365) and per-source cloud principals depend
on items 1 to 3.

### 1. No shared cloud identity layer, and identity is per process

**Evidence.** Azure managed identity is written three times: in the Cosmos
transport, the object-store connector's
[`auth/azure.rs`](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-docsource-objstore/src/auth/azure.rs)
and the Microsoft Graph connector's `auth.rs`. The landing adapter uses a
fourth path through `object_store`. The AWS credential chain is written
twice, once by hand with its own request signing in the DynamoDB
transport. All of them read process-wide environment variables, so every
source in a deployment shares one identity.

**Why it slows change.** Per-source Entra service principals, assumed IAM
roles and Google service account impersonation cannot be expressed. Adding
them today means parallel edits in five or six crates.

**Proposal.** A `munarium-matrix-identity` crate with a typed credential
specification (static secret, Entra client credentials or certificate,
workload identity, AWS assumed role, Google impersonation) and a token
provider with per-source caching. Port Cosmos, DynamoDB, object store and
Microsoft Graph to it, then add per-source principals (L; first).

### 2. No shared HTTP transport for adapters

**Evidence.** `munarium-matrix-docsource/src/http.rs` (1,035 lines) already
provides egress policy, retries and token handling, but only three
connectors use it, and the database adapters cannot because it lives in the
document-source crate. Cosmos (874 lines), DynamoDB (1,720), Microsoft
Graph (363), Box and Confluence each have their own transport. Egress is
checked three different ways. The
[SAP design](../../matrix/docs/design/sap-connectors.md)
budgets a unit to build a transport again.

**Proposal.** Move `http.rs` into a `munarium-matrix-transport` crate that
depends only on core, make it the required path for the SAP and Dynamics
365 connectors, and move Cosmos and DynamoDB to it later (M; with item 1).

### 3. Adapter kinds are a closed list hard-coded in the server

**Evidence.** `AdapterKind` in
[`types/src/assets.rs`](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-types/src/assets.rs#L50)
is a closed enum. `open_adapter` in the server's `runtime.rs` matches on it,
and the PostgreSQL, MySQL and SQL Server arms repeat the same 30-line
credential block. The adapter registry is used only for kinds that match
does not handle, and its factories receive the whole server state.
DynamoDB names appear in 65 files outside its own crate, including core's
query modules. `DocumentConnector` is a second closed enum.

**Proposal.** Register every adapter through the factory registry, pass
factories a narrow context (configuration and the identity resolver from
item 1), and move each kind's connection checks into its own crate. Make
the enums non-exhaustive at the next major version of the adapter
interface (M).

### 4. Connection settings are an untyped map

**Evidence.** An asset's `connection` is a JSON map read with
`connection_str(doc, "host")` and similar calls. Each kind is validated in
the central `validate.rs` (1,735 lines). About 20 modules read the
environment directly.

**Proposal.** A typed connection struct per adapter, parsed in the
adapter's crate, and all environment reads through `Config` (M; with
item 3).

### 5. A new connector needs server modules and a migration

**Evidence.** Confluence added about 1,400 lines to the server crate for
its OAuth handling, plus a store migration and a types module. The SAP
design also plans a connector-specific migration.

**Proposal.** A generic encrypted connector-state table keyed by source and
a generic provenance column, so a connector ships in its own crate without
server or schema changes (M).

### 6. Three connectors are built and tested but not shipped

**Evidence.** The Microsoft Graph (7,000 lines), Google Drive (6,400) and
Box (4,900) crates are workspace members, but their registration is
commented out and the README calls them unregistered. They cost compile and
CI time on every push and hold their own copies of token and paging code.

**Proposal.** Either register them once items 1 and 2 land, or remove them
from the default workspace members until then (S).

### 7. The contract version does not move

**Evidence.** `contract/VERSION` is still `0.1.0` after 1.5 and 1.6. When
Matrix and Server disagree on the version, Matrix CI only prints a notice.
Response shapes are kept in the DTOs, the OpenAPI document, the proto
mirror, the JSON schemas and four hand-written clients.

**Proposal.** Version the contract on each change, fail CI when a re-vendor
is pending beyond a grace period, publish the console profile described in
the shared section, and consider generating clients from OpenAPI (M).

### 8. CI runs database tests by name and no emulator tiers

**Evidence.** Matrix has 89 ignored tests in `src/` and 56 in
`conformance/`. CI runs the PostgreSQL ones through 10 hand-written test
commands and two different database URL variables. MySQL,
SQL Server, Cosmos emulator, Azurite, MinIO and Google Cloud Storage
emulator tests run only through local scripts. `conformance/src/scenarios.rs`
is one 5,207-line file.

**Proposal.** One marker for tests that need PostgreSQL, with CI running
the whole group; a nightly job for the emulator tiers; and
`scenarios.rs` split by guarantee (S to M).

### 9. `rest.rs` holds every route

**Evidence.** The server's `rest.rs` is 3,436 lines with 50 routes and
about 920 lines of inline tests, and changed in 15 of the repository's 38
commits.

**Proposal.** One router module per resource: assets, jobs, query,
document sources, reports (S to M).

## Lens

Lens is small (about 3,350 source lines), so its problems are early-stage
ones and cheap to fix now. Its runtime is ONNX Runtime (`ort`).

### 1. The wire profile has no machine-checked contract

**Evidence.** The
[endpoint profile](../../lens/docs/reference/endpoint-profile.md)
is marked proposed. Lens defines its wire types as private structs in
`src/lib.rs`, and Server parses the replies by hand in
`munarium-providers/src/openai_compatible.rs`. The two already differ on
refusal codes: Server does not list Lens's `service_auth_required` and
handles it only through the 401 status, and it maps codes Lens never
sends.

**Proposal.** Versioned golden fixtures, one per route and refusal code,
that Lens tests against and Server vendors at a pinned revision (M; first;
see the shared contracts above).

### 2. `lib.rs` does everything

**Evidence.** `src/lib.rs` (923 lines) holds the wire types, error mapping,
stage state, model loading, startup probes, all handlers, authentication,
the router and the transport. `embed` and `rerank` repeat the same
pipeline, and each stage is a named field listed by hand in three places.

**Proposal.** Split into API types, one stage pipeline used by every
endpoint, stage loading and the server transport, and hold stages in a
collection rather than named fields. A completions endpoint then adds a
stage instead of a third copy (M; alongside item 1).

### 3. The model family is wired in

**Evidence.** The device-to-precision rule is written twice, the
dimension `768` appears five times in `gte.rs` production code (eight including tests), and the pinned manifests
compile in from `docs/design/gte-manifests`, so both Dockerfiles copy
`docs/`. Replacing Qwen3 with gte touched 57 files.

**Proposal.** A model catalog with one row per family, stage, precision
and device, behind a loading trait, with manifests moved out of `docs/`
(M; after item 2).

### 4. Concurrency limits overstate real parallelism

**Evidence.** Each stage runs one ONNX session behind a mutex and scores
inputs one at a time, while admission allows four requests in flight per
stage.

**Proposal.** Resolve an execution target (provider and precision) once at
startup, and size a session pool to the admission limit or derive the
limit from the backend. Batching can follow separately (S to M).

### 5. Pull requests never build the images

**Evidence.** PR CI builds and tests the default and CUDA features but
never builds a Dockerfile or the build without default features, and never
runs the two real-model tests. Image builds happen only in the release
workflow, in near-duplicate CPU and CUDA jobs.

**Proposal.** A PR job that builds both images' builder stage and a
no-default-features check, and one multi-target Dockerfile (S to M).

### 6. Limits and load failures are coarse

**Evidence.** Both stages share one set of limits, though the docs describe
per-stage limits. Load failures are printed with `eprintln!` and lost
before readiness can report them.

**Proposal.** Per-stage limit overrides, a small logging layer, and a
failure category kept on the failed stage for `/readyz` (S).

## Where roadmap features live

The refactors above make room for the roadmap features. This section shows,
for every page of the roadmap, which component owns each feature, which
crate, module or service holds its code, and the boundary it must keep.
Names marked *new* do not exist yet. Feature placement follows the target
layout below, so a feature does not add to the structures that items 1 to
9 propose to break up.

### Component map

```text
                 Applications, SDKs and agent frameworks
                                     │
                   munarium-integrations (proposed)
                  Framework packages and OAuth gateway
                                     │  public REST, gRPC, MCP, OData only
 ┌───────────────────────────────── Server ──────────────────────────────────┐
 │ munarium-server (thin process: wiring, routes, auth)                      │
 │   feature crates: console · mcp · inference · evidence · sessions ·       │
 │   runbooks · agents* · reports* · usage* · learning* · intake* ·          │
 │   admin* · review*                                                        │
 │ munarium-core (no I/O) · munarium-access · munarium-retrieval(-pg) ·      │
 │ munarium-extract · munarium-providers · store traits + store-pg/-mem      │
 │ agent-worker* (optional process, same repository, MCP + run API only)     │
 └───────────────▲──────────────────────────────────────────▲───────────────┘
                 │ pinned Matrix wire contract               │ Lens golden fixtures
 ┌────────────── Matrix ─────────────────┐        ┌────────── Lens ──────────┐
 │ server (routes split by area)         │        │ api types · stage        │
 │ identity* · transport*                │        │ pipeline · model catalog*│
 │ adapters and connectors, registered   │        │ · loaders · transport    │
 │ through the factory registry          │        └──────────────────────────┘
 └───────────────────────────────────────┘
       munarium-bench (proposed independent benchmark)
```

An asterisk in the map marks a component that does not exist yet.

Rules for every feature below:

- **Core stays pure.** Domain rules go in `munarium-core` or a feature
  crate with no HTTP, database or provider dependency. Storage goes behind
  a store trait with PostgreSQL and memory implementations, or an explicit
  "not available in memory mode" error ([item 2](#2-sql-lives-in-the-http-crate-and-memory-and-postgresql-modes-fork-everywhere)).
- **One service, every surface.** A new endpoint is added once to the
  shared API service and generated for REST, gRPC and the SDKs ([item
  4](#4-one-endpoint-change-touches-about-24-files-across-three-api-surfaces)).
- **Typed settings.** New settings are fields in a typed settings section,
  never `env::var` calls in feature code ([item
  5](#5-settings-are-strings-read-anywhere)).
- **Contracts at product boundaries.** Server reaches Matrix only through
  the pinned wire contract, and Lens only through the golden fixtures.
  New repositories reach the suite only through public APIs, MCP or
  published contracts, never through crate dependencies on Server
  internals.
- **Additive storage.** New tables come with additive migrations.

### Operations pages

| Page | Feature | Owner | Code location | Boundary |
|---|---|---|---|---|
| [Telemetry](telemetry.md) | Log format, request ID, metrics, optional traces | All three | A `telemetry` module in each product (Server: in `munarium-server` startup, later a small `munarium-telemetry` crate inside the Server workspace); profile document plus conformance test in each workspace | No shared crate across workspaces, as decided |
| [Deployment](deployment.md) | Charts, suite chart, offline install, OpenShift, deployment designs | Server (suite chart), each product (own chart) | `deploy/helm/` under each product directory; the suite chart in Server's `server/deploy/` depending on published product charts | Charts consume published images only |
| [Deployment](deployment.md) | Several Matrix deployments per Server | Server | Matrix connection registry in the console crate's admin API and a store table; the Matrix client keyed by deployment ID | One contract version per connection |
| [Identity](identity.md) | Cloud identity for Server | Server | `munarium-platform-identity` grows a provider trait with Azure, AWS and Google Cloud implementations; `munarium-azure-auth` becomes one implementation | Feature crates ask for a token by purpose, never by provider |
| [Identity](identity.md) | Service principals for Matrix sources | Matrix | *New* `munarium-matrix-identity` ([Matrix item 1](#1-no-shared-cloud-identity-layer-and-identity-is-per-process)) | Adapters receive a resolver, never raw environment |
| [Identity](identity.md) | Direct sign-in, provisioning, custom roles, credential lifecycle | Server | `munarium-access` for roles and policy; *new* `auth` feature module for OIDC sign-in and SCIM | Every decision goes through `munarium-access` |
| [Data protection](data-protection.md) | Secret stores, customer-managed keys | Server, Matrix | A `SecretSource` trait and a `KeyProvider` trait next to the identity provider trait in each product | Secrets never cross the wire contract |
| [Data protection](data-protection.md) | Residency, legal hold, erasure | Server | Hold and erasure rules in `munarium-core`; execution in `munarium-evidence` and the stores | Erasure is recorded in the ledger, never a silent delete |
| [Data protection](data-protection.md) | FIPS 140 | All three | A build feature selecting the FIPS crypto provider in each product | One build switch per product |
| [Operations](operations.md) | HA and DR qualification, upgrades, regions, sizing | Server, with each product | Test plans and scripts under each product's `deploy/` and `tools/`; no product code beyond readiness and drain hooks | Qualification runs only when authorized |
| [Operations](operations.md) | Rate limits and quotas | Server | A `quota` module in `munarium-access` with counters behind a store trait | Applied once in the shared API service |
| [Server limits](limits.md) | Typed limits, memory budget, streaming storage and larger documents, answers and evidence | Server; clients and Matrix where noted | The limits table in the typed settings section ([item 5](#5-settings-are-strings-read-anywhere)); the memory budget beside admission; streaming in the source store trait | Each limit is defined once and checked in the shared API service |
| [Scaling](scaling.md) | Replica coordination, read routing, tenant placement, bounded workers, Lens session pools and batching, capacity signals, autoscaling | Server, Matrix, Lens | Server store traits in `munarium-store-pg` and `munarium-retrieval-pg`; Matrix `roles.rs`, queue store and adapter factory; Lens stage pipeline and `gte.rs`; load scenarios in `munarium-bench`; policies in each product's chart | Scaling never relaxes tenant isolation, ledger ordering, point-in-time reads or access checks |
| [Alternative databases](alt-db.md) | Managed PostgreSQL qualification; a second store backend | Server, then Matrix | Guarantee traits and a conformance suite beside the store traits; one crate per engine, such as `munarium-store-mssql`, with its own migrations | PostgreSQL stays the reference; a backend is supported only when it passes the same conformance and frozen evaluations |
| [ONNX Runtime or Candle](onnx-v-candle.md) | A Candle backend for Lens on CUDA | Lens | A Candle backend behind the existing embedding and rerank traits in `src/backend.rs`, with runtime, storage and compute precision as model catalog fields; selected by build feature | No silent fallback between runtimes; a changed embedding needs a new model identity and a re-index |
| [Compliance](compliance.md) | Audit export, compliance mapping, supply chain | Server, Matrix; all three for supply chain | Audit exporter in `munarium-evidence` (Server) and Matrix's journal store; mapping documents in `docs/`; release workflows for supply chain | Exports read the audit store; they never write to it |
| [Administration](administration.md) | Tenant lifecycle, configuration as code, events and webhooks | Server | *New* `munarium-admin` feature crate; configuration bundles parsed in `munarium-authoring`; an outbound event dispatcher with a delivery table | Bundles go through normal validation and approval |
| [Lifecycle](lifecycle.md) | Support policy, edition boundary and handbook | All three | Documentation and version metadata | State compatibility against tested product versions |
| [Lifecycle](lifecycle.md) | Console accessibility and translation | Server | Templates and message catalogs in `munarium-console` | Strings live in catalogs, not in Rust |
| [Lifecycle](lifecycle.md) | Lens on GPUs | Lens | The execution target from [Lens item 4](#4-concurrency-limits-overstate-real-parallelism) and the CUDA image | Qualification only when authorized |
| [Models](models.md) | Microsoft Foundry model access | Server | A provider in `munarium-providers` using the identity provider trait | Same provider interface as other models |
| [Console](console.md) | Built-in console help | Server | Help content and templates in `munarium-console` | Help never reveals hidden objects |
| [Maintenance](maintenance.md) | Token validation library update | Server, Matrix | Isolated behind each product's token verifier module | No change to token semantics |

### Data and content pages

| Page | Feature | Owner | Code location | Boundary |
|---|---|---|---|---|
| [Connectors](connectors.md) | SAP, Dynamics 365, ServiceNow, Salesforce, Jira, Zendesk | Matrix | One crate per connector, registered through the factory registry ([Matrix item 3](#3-adapter-kinds-are-a-closed-list-hard-coded-in-the-server)), built on `munarium-matrix-transport` and `munarium-matrix-identity`, with state in the generic connector-state table ([Matrix item 5](#5-a-new-connector-needs-server-modules-and-a-migration)) | No server module or migration per connector |
| [Connectors](connectors.md) | Ship Graph, Drive and Box | Matrix | Existing connector crates; registration only ([Matrix item 6](#6-three-connectors-are-built-and-tested-but-not-shipped)) | Same registry as above |
| [Connectors](connectors.md) | Source permissions carried into Server | Matrix, Server | Permission mapping in each connector crate to the contract's access classes; Server applies them in `munarium-access` | Mapping travels in the wire contract; unmapped permissions are held back |
| [Connectors](connectors.md) | Mail and messages | Matrix | Connector crates as above, with opt-in scope settings | Personal data is opt-in per mailbox or channel |
| [Content](content.md) | Multilingual retrieval | Lens, Server | A model family row in the Lens model catalog; language detection in `munarium-extract`; answer language in `munarium-sessions` | Each language needs frozen cases before it is listed |
| [Content](content.md) | Tables, forms, transcripts, images | Server | Extractors in `munarium-extract` behind its extractor trait; paid or remote steps in `munarium-providers` | Generated text is marked as generated |

### Answering and governance pages

| Page | Feature | Owner | Code location | Boundary |
|---|---|---|---|---|
| [Core](core.md) | MCP tool sets and the seven-tool rule | Server, Matrix | Set definitions in `munarium-core`; the set registry and listing in the `munarium-mcp` feature crate; the editor in `munarium-console`; Matrix serves its `analyst` tools through its own MCP module | The seven-tool limit is checked where a listing is built |
| [Core](core.md) | Statement support, turn-time parameters, review queue, feedback, filters | Server | Rules in `munarium-core`; the review queue in a *new* `munarium-review` feature crate shared with agents and reports; retrieval filters in `munarium-retrieval` | One review queue for all proposals |
| [Agents](agentic.md) | Registry, run controller, credential broker, approvals, scheduler, evaluation | Server | *New* `munarium-agents` feature crate, with run state behind store traits | Authority is the intersection from D3, checked in `munarium-access` |
| [Agents](agentic.md) | Agent worker | Server workspace, separate process | *New* `agent-worker` binary in the Server workspace with no dependency on `munarium-server` | Reaches the suite only through MCP and the run API |
| [Reporting](reporting.md) | Report definitions, checked narrative, protected results, Explain API and data service | Server | *New* `munarium-reports` feature crate with an OData module | Numbers come only from sealed Matrix results |
| [Reporting](reporting.md) | BI semantic layers as Matrix sources | Matrix | Adapter crates as for connectors | Same registry |
| [Usage](usage.md) | Usage store, rollups, scorecard, timings, advisor, privacy | Server | *New* `munarium-usage` feature crate, with rollups behind a store trait; Matrix and Lens send figures through their existing report and metrics interfaces | Usage data follows its own retention and privacy settings |
| [Learning](learning.md) | Growing evaluation sets, certified answers, vocabulary learning, gap loop, self-tuning, memory consolidation | Server | *New* `munarium-learning` feature crate that produces candidates; promotion reuses the existing cutover and approval code | Learning never promotes its own candidates |
| [Learning](learning.md) | Domain-tuned Lens models | Lens | A training tool outside the serving binary, producing a manifest for the model catalog | The serving binary never trains |
| [Quality](quality.md) | Frozen evaluation runner | Server | Frozen evaluation code, a console page and an `mmctl` command | Answer keys stay outside searchable prefixes |
| [Quality](quality.md) | Public benchmark | `munarium-bench` (*new* repository) | Corpora, grader, baseline pipeline and results | Runs against published releases only |
| [Code Mode](codemode.md) | The `compute_evidence` tool and compute worker, planned for release 1.7.0 | Server workspace, separate process | Checks and completion record in the evidence and MCP feature crates; a *new* `compute-worker` binary with its own image | The worker holds no database, storage or caller credentials |
| [Assurance](ai-assurance-and-governance.md) | Unscheduled citation, regression, permission and evidence proposals | Server | Reuse retrieval, evaluation, access and evidence services | Preserve per-caller scope and report coverage |

### Adoption pages

| Page | Feature | Owner | Code location | Boundary |
|---|---|---|---|---|
| [Onboarding](onboarding.md) | Trial bundle | All three | A compose file and sample data under Server's `docs/`, using published images | No trial-only code paths in the products |
| [Onboarding](onboarding.md) | Setup wizard, console authoring, template library | Server | Wizard and editors in `munarium-console`; template format and validation in `munarium-authoring` | Editors save through the same validation as the API |
| [Integrations](integrations.md) | Framework packages, Foundry, OAuth gateway | `munarium-integrations` (*new* repository) | One package per framework or product | Public APIs and MCP only |
| [Integrations](integrations.md) | A2A inbound and outbound | Server | A module in the `munarium-agents` crate | Uses agent authority rules |
| [Integrations](integrations.md) | Sensitivity labels and lineage | Matrix, Server, `munarium-integrations` | Label mapping in connector crates; lineage export in Matrix; catalog clients in `munarium-integrations` | Unmapped labels are held back |
| [Administration](administration.md#versioned-configuration-installation-sp1) | Versioned bundle installation | Server | Compatibility checks in `munarium-authoring` | Apply ordinary definitions with review |
| [Application APIs](application-apis.md) | Originals, locators, intake, multi-collection answers, progress, shape changes, shared results and evidence row reads | Server and clients | Evidence and extraction, intake and review, sessions and runbooks | Check current permissions on each read, audit access and preserve immutable shares |

### New repositories

| Repository | Holds | Depends on |
|---|---|---|
| `munarium-integrations` | Agent framework packages, Foundry registrations, OAuth gateway, catalog clients | Server and Matrix public APIs, MCP |
| `munarium-bench` | Public benchmark corpora, grader and results | Published releases |

Each new repository has its own release cycle, license check and CI, and
states the suite versions it was tested with. None of them is needed to
build or test Server, Matrix or Lens.

### Order relative to the refactors

- **Before features in a crate.** Server item 1's `lib.rs` and the first
  feature crates (console, MCP) come before the tool sets, console
  authoring and the setup wizard. Item 3 comes before the new feature
  crates (`munarium-agents`, `munarium-reports`, `munarium-usage`,
  `munarium-learning`).
- **Before new connectors.** Matrix items 1, 2, 3 and 5 come before SAP,
  Dynamics 365 and the business application connectors.
- **Before new Lens families.** Lens items 2 and 3 come before
  multilingual models and domain-tuned models.
- **Independent.** The new repositories can start at any time, because
  they depend only on published interfaces.

The [release plan](PRIORITIES.md#what-this-plan-changes) departs from the
first rule. It builds tool sets and Code Mode in release 1.7.0, before the MCP
crate is extracted, to ship on a fixed cadence. New MCP and evidence code
should go in modules shaped for the later move.

## Suggested order

1. **Quick wins (S):**
   - Server: items 5, 6 and 7, and the SQL ratchet from item 2.
   - Version sources in all three product directories.
   - Matrix item 6.
   - Lens items 5 and 6.
2. **Before the planned connectors and cloud identity work:**
   - Matrix items 1 and 2, then 3 and 4.
   - Lens items 1 and 2 with the Server side of the Lens fixtures.
3. **Server structure:** item 3, then `lib.rs`, then item 2's store traits
   and item 4's regeneration and typed SDK models.
4. **Larger moves:** Server items 1, 8 and 9; Matrix items 5, 7, 8 and 9;
   Lens items 3 and 4.

## Keep

These choices work and the proposals above build on them.

- **Server:**
  - `munarium-core` and `munarium-datastore` stay independent, checked
    against the resolved dependency graph.
  - Matrix is reached only through its pinned wire contract.
  - OpenAPI is generated from code with drift checks.
  - `ServerApiService` keeps REST and gRPC in step.
  - The `docs_coverage` tests keep API references current.
  - Migrations are additive.
  - Test hooks are compiled only into tests.
- **Matrix:**
  - Core has no internal dependencies, enforced by `scripts/boundaries.py`.
  - Workers depend only on the adapter trait.
  - REST and gRPC share one execution path.
  - OpenAPI, proto and contract have drift checks.
  - The document connector registry and `docsource/http.rs` are the right
    patterns to generalize.
- **Lens:**
  - The narrow backend traits, with output validated before replying.
  - Manifest verification is its own tested module.
  - Small separate modules for admission, TLS and service authentication.
  - Configuration is read through an injectable lookup.
  - Replies never echo request content.
  - Startup probes gate readiness.
  - Base images are pinned by digest.
