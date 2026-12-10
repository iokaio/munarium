<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Code organization

This page lists the code-organization problems in Server, Matrix and Lens
that make changes slower or riskier than they need to be. It proposes a
change for each one. These are refactors: none of them changes product
behaviour, wire formats or stored data unless the entry says so.

The review read Server at `43813d1`, Matrix at
[`6c8468c`](https://github.com/iokaio/munarium-matrix/tree/6c8468c50235b74212408c44ecb193dc8b8a7e1d)
and Lens at
[`f004632`](https://github.com/iokaio/munarium-lens/tree/f0046322d45d6754eedec46d6a51ef80425da29e).
Line and file counts are measured at those revisions. The "why it slows
change" lines and the sizes (S, M, L) are judgments.

## Problems shared by all three

| Problem | Server | Matrix | Lens |
|---|---|---|---|
| Contracts between products are prose, not tests | Parses Lens replies by hand; holds hand-written Matrix management types | Console headers and journal vocabulary are outside its versioned contract | Wire profile is a proposed document only |
| One module holds most of the feature | `munarium-server` binary crate | `server/src/rest.rs` | `src/lib.rs` |
| Settings are strings read anywhere | 188 setting names, 78 in `config.rs` | 36 setting names, read in about 20 modules | Acceptable |
| The release version is copied by hand | `1.6.0` in 103 files | Same pattern | `1.6.0` 87 times in 15 files |
| Database tests are chosen by name in CI | 37 ignored tests selected by flags | 89 ignored tests selected by about 10 name filters | Not applicable |

Two of these cross product boundaries and should be planned together:

- **Machine-checked contracts between products.** Lens and Server should
  share golden request and response fixtures for every route and refusal
  code. Matrix should publish the console management headers and the
  journal `via` values as a versioned consumer profile, next to its
  existing Server consumer contract. A wire change then fails a test in
  the other repository instead of an integration run.
- **One version source per repository.** Each repository keeps the release
  version and compatibility matrix in one file, and a repository check
  verifies or templates the other mentions.

## Server

Server has about 128,500 production lines and 92,400 test lines of Rust in
21 crates. The `munarium-server` crate holds about 51% of the production
code.

### 1. The product lives in one binary crate

**Evidence.** `munarium-server` has no `lib.rs`. `main.rs` declares 82
modules in a flat namespace. The largest files are `dashboard/mod.rs`
(8,865 lines), `inference.rs` (2,997), `sessions_api.rs` (2,677) and
`runbooks_api.rs` (2,242). The longest functions are `munarium-cli`
`main` (1,037 lines), `validate_runbook` (701), `op_turn_covered` (599)
and `AppState::build` (495). The [architecture
document](../../server/docs/concepts/architecture.md) says "the server is a
thin shell; the library is the product", which the code no longer matches.

**Why it slows change.** Every edit recompiles the crate and its tests.
No other tool, such as `mmctl` or the conformance suite, can reuse its
code. Feature boundaries exist only as file names.

**Proposal.** Add a `lib.rs` so `main.rs` only wires the process together
(S). Then move features into their own crates in this order: console, MCP,
inference, evidence, sessions and runbooks (L). Each feature crate depends
on a narrow context for what it needs, not on the whole `AppState`.

### 2. SQL lives in the HTTP crate, and memory and PostgreSQL modes fork everywhere

**Evidence.** Production code in `munarium-server` makes 230 `sqlx::query`
calls in 33 files, about as many as `munarium-store-pg` itself (228). There are 239 places across 49
files that branch on memory or PostgreSQL storage, typically
`let Some(pool) = state.pg_pool() else { return; };`. The migrations are in
`munarium-store-pg`, but the server crate queries those tables directly.
Each query writes its own `WHERE tenant_id = $1`.

**Why it slows change.** A feature's schema, SQL and handler sit in two
crates with no interface between them. Memory mode loses features one at a
time, often without saying so. Each new query must get tenant scoping right
by hand.

**Proposal.** First, a CI ratchet that counts `sqlx::` uses in
`munarium-server` against a shrinking allowlist (S). Then give each feature
a store trait in a store crate, with a memory implementation or an explicit
"unsupported in memory mode" capability (M to L). Add one tenant-scoped
query helper, and evaluate PostgreSQL row-level security as a second layer
of tenant isolation.

### 3. `AppState` holds everything, and startup is two very long functions

**Evidence.** `AppState` (`state.rs`) has about 37 fields: registries,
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
`mmctl` builds 16 `/v1` paths by hand. The inference reporting commit
`c3c945a5` touched 24 files: about 8 generated, the rest hand-edited. The
regeneration steps run manually and in a fixed order.

**Proposal.** One gate-catalog command that runs the whole regeneration
chain (S). Generate the SDKs' typed models from the OpenAPI schemas (M).
Declare `ServerApiService` the canonical gRPC surface and freeze the older
typed gRPC methods (S, needs a compatibility decision). Point `mmctl` at the
generated Rust client (S).

### 5. Settings are strings read anywhere

**Evidence.** The Rust code reads 188 distinct `MUNARIUM_*` names.
`config.rs` mentions 78. Other files read the environment 98 times, with 18
reads in `dashboard/mod.rs` alone, and the console settings page lists 19
names again. No reference page lists every setting. Roles are compared as
strings (`role == "rw"`) in two places.

**Proposal.** A typed settings registry: name, type, default, whether it is
secret, whether it needs a restart, and its description. That registry
drives parsing, the console settings page and a generated reference page,
and startup can warn about unknown `MUNARIUM_*` names. Make the role an
enum (S to M; do early).

### 6. Crate dependencies do not match the documented layering

**Evidence.** Retrieval is tied to PostgreSQL:
`munarium-retrieval` → `munarium-retrieval-pg` → `munarium-store-pg`, and
the `RetrievalBackend` trait has one implementation. The server names
concrete PostgreSQL store and retrieval types 77 times in 24 files.
`munarium-store-pg` depends on the wire-type crate `munarium-api-types` for
one JSON value type. There are no dependency cycles, and `munarium-core`
and `munarium-datastore` are clean.

**Proposal.** Move the JSON value type into core or a small shared crate,
check every row of the architecture's crate table with `cargo tree` in CI,
and either route the server through the retrieval trait or drop the claim
that retrieval is pluggable (S).

### 7. Repinning Matrix requires a governed CI baseline edit

**Evidence.** `server/tools/check_gate_equivalence.py` hashes all of
`server-ci.yml` outside the catalog steps. Nine of the 13 audit notes in
`gate-ci-baseline.json` (617 lines) record that the only workflow change
was a new Matrix revision. The baseline changed in 10 commits.

**Proposal.** Have the workflow read the Matrix revision from
`matrix_pin.rs` at run time, so a repin leaves the hashed workflow
unchanged. Move the audit notes to an append-only log, and hash each job
separately (S to M; maintainer-controlled files under CONTRIBUTING.md).

### 8. Tests are compiled into the binary and named after tickets

**Evidence.** About 51,000 test lines compile inside the binary crate.
`dashboard/mod.rs` holds about 6,400 lines of tests and 46 raw SQL seeding
queries. Test files include `clearview_c1_tests.rs`, `clearview_r11_tests.rs`
and `v12_tests.rs`.

**Proposal.** After item 1, move tests into each feature crate, name them
by behaviour, and seed data through the store layer with a shared fixture
builder instead of raw SQL (M).

### 9. The console is HTML strings inside the Server binary

**Evidence.** `dashboard/` is 32 files and about 35,000 lines including
tests. It builds HTML with `format!` and 130 raw string literals in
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
1.7 connectors (SAP, Dynamics 365) and per-source cloud principals depend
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
[SAP design](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/design/sap-connectors.md)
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

**Evidence.** CI runs the 89 ignored database tests with about 10
hand-written name filters and two different database URL variables. MySQL,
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
[endpoint profile](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/docs/reference/endpoint-profile.md)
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
dimension `768` appears five times in `gte.rs`, and the pinned manifests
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

## Suggested order

1. **Quick wins (S):**
   - Server: items 5, 6 and 7, and the SQL ratchet from item 2.
   - Version sources in all three repositories.
   - Matrix item 6.
   - Lens items 5 and 6.
2. **Before the 1.7 connectors and cloud identity work:**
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
    with `cargo tree`.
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
