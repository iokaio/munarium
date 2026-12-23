# Munarium Matrix history

This page records where the code and documentation stand and how they got
there. It is written from public sources only: this repository's Git history,
tags, merged pull requests, changelogs and documents, and the public package
registries. Statements that the sources do not settle are marked
**Uncertain**.

Last updated 6 December 2026, at `main` commit `ca85443`. Release dates follow
the repository's own records; pull request merge times are given in UTC where
the two differ.

## Current state

### What Matrix is

Munarium Matrix is the structured-evidence plane of Munarium: a separately
deployed, read-only Rust service that registers data sources, materializes
governed record collections from them, executes pre-declared query contracts,
seals the typed evidence an answer used into Munarium Server, and produces typed
observations the Server reconciles. See the
[architecture](concepts/architecture.md).

### Components

| Component | Location | Role |
|---|---|---|
| Kernel | `src/munarium-matrix-core` | Evidence identity (`canon@1`), refusals, the SQL and semantic compilers. No runtime or driver dependency. |
| Types | `src/munarium-matrix-types` | The asset grammar, contract data types and validators. |
| Adapter interface | `src/munarium-matrix-adapter` | The public `SourceAdapter` seam that every adapter implements. |
| Adapters | `src/munarium-matrix-adapter-landing`, `-postgres`, `-mysql`, `-sqlserver`, `-cosmos`, `-dynamodb` | The adapter crates in this repository. Version 1.5.0 added Cosmos DB and DynamoDB as mode A sources; 1.5.2 added mode B queries for both. The [support matrix](adapters/build-matrix.md) lists what each can do. |
| Document connectors | `src/munarium-matrix-docsource` and `-docsource-box`, `-confluence`, `-dropbox`, `-folder`, `-gdrive`, `-msgraph`, `-objstore` | The connector interface and the ten [document connectors](adapters/document-sources.md). Six are registered: Dropbox, Confluence Cloud, Azure Blob Storage, Amazon S3, Google Cloud Storage and, from 1.5.2, the [local folder](adapters/local-folder.md). |
| Server client | `src/munarium-matrix-server-client` | A thin REST client for Munarium Server, with a mock. |
| Store | `src/munarium-matrix-store` | PostgreSQL persistence in schema `matrix`; additive migrations 0001–0022. |
| Workers | `src/munarium-matrix-workers` | The sync (mode A), query (mode B) and reconcile (mode C) roles, document sync and query-document capture. |
| Service | `src/munarium-matrix-server` | The `munarium-matrix` binary: REST, gRPC, MCP, and the ops listener. |
| Rust client and CLI | `src/munarium-matrix-client`, `src/munarium-matrix-cli` | The Rust client and `mxctl`. |
| Wire contract | `contract/` | JSON Schemas and examples shared with the Server; contract version `0.1.0`. |
| Conformance | `conformance/` | The scenario registry; [SCENARIOS.md](../conformance/SCENARIOS.md) is generated from it. |
| Clients | `clients/python`, `clients/dotnet`, `clients/java` | REST clients for Python, .NET and Java. |
| Fixtures | `fixtures/` | The adversarial T0 fixture, annotated assets, and runnable examples for the local folder source, query documents, DynamoDB query documents and Cosmos queries. All data is fictional. |
| Deployment | `Dockerfile`, `docker-compose.yml`, `deploy/helm/munarium-matrix` | The container image, the development stack and the Helm chart (chart `0.4.0`). |

### Documentation layout

The layout after the December 2026 reorganization. The [index](README.md)
describes every document; the [move map](reorg-map.md) records what moved.

| Path | Contents |
|---|---|
| `docs/README.md` | The index, with reading paths by role. |
| `docs/getting-started/` | The user guide. |
| `docs/guides/` | The use-case guide, the three mode guides, the query-document guides, the console removal guide and the technical guide. |
| `docs/concepts/` | The architecture. |
| `docs/api/`, `docs/adapters/`, `docs/errors.md` | Reference: the API surfaces, the adapters and connectors, and the refusal registry. |
| `docs/ops/` | Operations and release: runbooks, the upgrade guide and the image release guide. |
| `docs/security/` | Operator identity and transport security. |
| `docs/design/` | Design records: the ClearView transfer inventory and the query-document coordination note. |
| `docs/ai/` | Pages written for AI agents, also indexed by the root `llms.txt`. |
| `docs/HISTORY.md`, `docs/reorg-map.md` | This page and the move map. |
| `CONTAINER.md` (repository root) | The Docker Hub README for the image. Its path is fixed and its links are absolute, because its text is pasted into Docker Hub. |

### Release channels and current versions

One version number names the service, its image, the Helm chart's `appVersion`
and the three clients. The checkout builds **1.6.0**. The latest published release in this record
is **1.5.3**. Matrix 1.5.1 and 1.5.0 are superseded; the table lists what
is published.

| Channel | Name | Latest | Source |
|---|---|---|---|
| Container image | `docker.io/iokaio/munarium-matrix` | `1.5.3` (also tagged `1.5` and `latest`), index digest `sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a` | [CONTAINER.md](../CONTAINER.md#published-image-153); the `1.5.3` tag resolved to this digest when pulled on 2026-12-07 |
| Python client | `munarium-matrix` on PyPI | 1.5.3 | [clients/README.md](../clients/README.md#installation-and-publication), checked 2026-12-07 |
| .NET client | `Ioka.Munarium.Matrix.Client` on NuGet | 1.5.3 | The same record |
| Java client | `io.ioka.munarium:munarium-matrix-client` on Maven Central | 1.5.3 | The same record |
| Helm chart | `deploy/helm/munarium-matrix` in this repository | chart `0.4.0`, app `1.6.0` | `Chart.yaml`. **Uncertain:** whether the chart is published outside this repository. |
| Wire contract | `contract/`, vendored by the Server | `0.1.0`, unchanged by 1.6.0 | `contract/VERSION` |

Images are published by the manual
[`matrix-release` workflow](../.github/workflows/matrix-release.yml), described
in the [image release guide](ops/image-release.md). Client packages are
published from `iokaio/munarium-clients-publish`, from `matrix-clients-v<version>`
tags in this repository.

Three things are worth knowing when reading the other documents:

- [CONTAINER.md](../CONTAINER.md) says the `1.5.0` and `1.5.1` image tags were
  removed from Docker Hub on 2026-12-07. Use `1.5.3` or its digest.
- This repository has no GitHub Releases and no service version tags. The only
  tags are the four client tags named below.
- Matrix 1.6.0 targets Server 1.6.0 by default and reports `exact` for
  Server 1.6.x. The Server consumer contract remains at `0.1.0`.

## Chronology

### Matrix 1.6.0, pending publication

Matrix defaults to verified HTTPS for its listeners and outbound calls to
Server and the operator issuer. Server 1.6.0 is the default lockstep target.
Matrix removes its own console, and Server's console takes over operator
tasks. Use `mxctl` when Server is unavailable. [Upgrade guide](ops/upgrade-1.6.md)

### Before this repository (to September 2026)

Matrix was developed inside `iokaio/munarium`, beside Munarium Server.

- **Matrix 1.0.0, the first public release.** It committed to the wire
  contract, the asset grammar, the refusal registry and the adapter interface
  under semantic versioning, with four adapters (`postgres`, `mysql`,
  `sqlserver`, `landing`) and 86 conformance scenarios across six tiers. The
  analytics-platform adapters were excluded as Munarium Matrix Enterprise. See
  [CHANGELOG.md](../CHANGELOG.md#100). **Uncertain:** the release date of the
  1.0.0 service is not recorded in this repository.
- **Client 1.0.0, 15 September 2026.** The Python, .NET and Java clients were
  first published to PyPI, NuGet and Maven Central from `iokaio/munarium`
  ([clients/CHANGELOG.md](../clients/CHANGELOG.md)).
- **Client 1.1.1.** All Munarium client packages moved to 1.1.1 together with no
  API change. The clients changelog recorded 1.1.1 on PyPI and NuGet and 1.0.0
  on Maven Central at the time; Maven Central listed a 1.1.1 on 2026-12-06.
  **Uncertain:** when the Java 1.1.1 was published.
- **Matrix 1.1 to 1.4 were never released** ([clients/README.md](../clients/README.md#compatibility)).

### The move to a standalone repository (28–29 September 2026)

- **[#1](https://github.com/iokaio/munarium-matrix/pull/1) Import prior Matrix
  work** (commit `7cc0a68`, merged 28 September). Imported the pre-release tree,
  350 files.
- **[#2](https://github.com/iokaio/munarium-matrix/pull/2) Move Matrix and its
  clients from munarium; prepare 1.2.0** (commit `2203173`, merged 29 September).
  Brought the released source, the clients, the workflows and the tooling from
  `iokaio/munarium`. Where the two trees differed, the released source won, which
  removed the pre-release Enterprise adapter arms from this repository. Version
  1.2.0 was prepared here but never released.
- **[#3](https://github.com/iokaio/munarium-matrix/pull/3) Document Matrix
  platform role and contributor guidance** (commit `643863f`, merged
  29 September). Described Matrix as the governed-read component of the Munarium
  Governance Platform, with three planned integrations that are not current
  capabilities, and added `AGENTS.md` and `CLAUDE.md`.

### ClearView isolation (4 December 2026)

- **[#4](https://github.com/iokaio/munarium-matrix/pull/4) Prepare Matrix
  isolation for Server ClearView** (commit `f8d61b6`). Added the Server consumer
  profile (`contract/server-consumer-v1.json`) and its publisher checks, so the
  Server could switch from vendored Matrix sources to a Matrix-owned export while
  the original `0.1.0` wire cut stayed byte-for-byte reproducible. See
  [contract publication](contract-publication.md) and the
  [transfer inventory](design/clearview-transfer.md).
- **[#5](https://github.com/iokaio/munarium-matrix/pull/5) Raise the pull request
  size review trigger to 5000 lines** (commit `0cc2812`). Guidance only.

### Matrix 1.5.0 (5 December 2026)

- **[#9](https://github.com/iokaio/munarium-matrix/pull/9) Matrix 1.5.0** (commit
  `67074b7`, merged 5 December). The first release from this repository, aligned
  with Munarium Server 1.5.0. It added:
  - Mode A materialization from [Azure Cosmos DB for NoSQL](adapters/cosmos.md)
    and [DynamoDB](adapters/dynamodb.md);
  - [document sources](adapters/document-sources.md) with a shared sync worker,
    operator denials and nine connectors, five of them registered (Dropbox,
    Confluence Cloud, Azure Blob Storage, Amazon S3, Google Cloud Storage) and
    four shipped as unregistered libraries (Box, Google Drive, SharePoint Online,
    OneDrive);
  - eight REST operations for document sources and denials;
  - additive migrations 0008 to 0010;
  - the move to Rust 1.100.1, and the removal of AWS-LC from both shipping
    dependency graphs.

  The changelog lists the limitations, chiefly that the new cloud integrations
  await validation against the vendors' services. See
  [CHANGELOG.md](../CHANGELOG.md#150--the-standalone-repository) and the
  [upgrade guide](ops/upgrade-1.5.md).
- **Tag `matrix-clients-v1.5.0`** on commit `67074b7`. The 1.5.0 clients reached
  PyPI on 5 December.
- **Image `1.5.0`** reached Docker Hub on 5 December. It was signed by the legacy
  `iokaio/munarium-int` release workflow, as the
  [image release guide](ops/image-release.md#verify-an-image-signature) records.
- Earlier pull requests
  [#6](https://github.com/iokaio/munarium-matrix/pull/6),
  [#7](https://github.com/iokaio/munarium-matrix/pull/7) and
  [#8](https://github.com/iokaio/munarium-matrix/pull/8) were closed without
  merging. **Uncertain:** the history does not say whether #9 carried all of
  their content, although its changelog includes the dependency updates that #7
  proposed.

### Self-published releases and Matrix 1.5.1 (5–6 December 2026)

- **[#10](https://github.com/iokaio/munarium-matrix/pull/10) Release Matrix from
  its own protected workflow; prepare 1.5.1** (commit `e91002f`, merged
  5 December). Moved image release into this repository as a manual workflow
  that builds and certifies both architectures on native runners and publishes
  only from a protected environment. Version 1.5.1 is a maintenance release with
  no API change; the default Server lockstep target became 1.5.1.
- **Tag `matrix-clients-v1.5.1`** on commit `e91002f`. The 1.5.1 clients reached
  PyPI on 5 December.
- **Release rehearsal**, 5 December:
  [workflow run 47546039482](https://github.com/iokaio/munarium-matrix/actions/runs/47546039482)
  at `e91002f` built, certified and collected evidence without publishing.
- **[#11](https://github.com/iokaio/munarium-matrix/pull/11) Log in to Docker Hub
  with the protected environment token** (commit `7f7c7be`, merged 6 December).
- **Image `1.5.1` published**, 6 December:
  [workflow run 47587809262](https://github.com/iokaio/munarium-matrix/actions/runs/47587809262)
  at `7f7c7be` pushed and signed the image and verified it on both
  architectures. It is the first image signed by this repository's workflow
  identity.
- **[#12](https://github.com/iokaio/munarium-matrix/pull/12) Retry release
  signature verification while Docker Hub indexes the referrer** (commit
  `db9eb6a`, merged 6 December). The first publish attempt failed at signature
  verification seconds after signing, before the registry listed the signature;
  a rerun succeeded. The change adds a bounded retry for that case only.

### Matrix 1.5.2 (6 December 2026)

- **[#13](https://github.com/iokaio/munarium-matrix/pull/13) Matrix 1.5.2: local
  folder source and point-in-time query documents** (commit `9b5c4e6`, merged
  6 December). It added:
  - the [local folder source](adapters/local-folder.md): the `folder` document
    connector syncs files from a directory mounted read-only under
    `MUNARIUM_MATRIX_FOLDER_ROOT`. Reads are confined to that root, a file's
    version is the SHA-256 of its bytes, and a deletion is inferred only after
    a complete scan and left as a pending denial for an operator to apply. It
    is the tenth document connector and the sixth registered one;
  - [query documents](guides/query-documents.md): a `QueryDocument` asset runs
    one or more reviewed contracts for a declared date and publishes one
    immutable Markdown document per time slice, with separately sealed evidence
    for each section. Sections can use SQL over PostgreSQL, MySQL and SQL
    Server, [DynamoDB PartiQL](adapters/dynamodb.md#mode-b-queries) or
    [Cosmos SQL](adapters/cosmos.md). It added REST routes under
    `/v1/query-documents`, two gRPC control operations, `mxctl query-documents`
    and client helpers;
  - mode B queries for DynamoDB (PartiQL, key-bounded or an explicitly
    declared, budgeted scan) and Cosmos DB (partition-bound aggregates and
    cross-partition projections). Both were mode A only in 1.5.0;
  - per-class source credentials: an authorization class can name its own
    credential, Matrix selects the class before it connects, and queries, sync
    and reconcile read the source with that class's credential. A class or
    credential that cannot be used is refused
    (`policy_delegation_unavailable`). PostgreSQL CDC refuses a class
    credential (`cdc_class_credentials_not_supported`);
  - the refusal of multi-class mode A: a source with several authorization
    classes is refused with `sync_destination_not_isolated`, because this
    release cannot verify a separate Server destination for each class.
    Single-class sync is unchanged. See the
    [mode A guide](guides/mode-a-materialize.md);
  - additive migrations 0011 to 0016, and folder and query-document helpers in
    the Python, .NET and Java clients.
- **[#14](https://github.com/iokaio/munarium-matrix/pull/14) Bound historical
  query documents by source** (commit `8e6d43d`, merged 7 December 00:51 UTC).
  The past-slice statement guard. A slice for an earlier date runs only when
  the contract declares preserved history and its `effectiveTimeFields` map
  bounds every source table by the slice date. A past-slice statement must stay
  inside an allowlisted grammar, and comments are refused. Matrix checks both
  the reviewed statement and the compiled one. A statement that fails is
  refused with `query_document_history_required`; the rules are in
  [Historical slices](guides/query-documents.md#historical-slices) and the
  [refusal registry](errors.md).
- **Image `1.5.2` published**, recorded as 6 December 2026:
  [workflow run 47726338458](https://github.com/iokaio/munarium-matrix/actions/runs/47726338458)
  built `main` at `8e6d43d`, pushed and signed the image for `linux/amd64` and
  `linux/arm64`. The index digest is
  `sha256:ca2ef662b4070eb619fe64497c90eda0d90baf23c86339f252eabc071b0cc4b0`.
  [CONTAINER.md](../CONTAINER.md#published-image-152) records the tags and the
  signature check. The run started at 01:02 UTC on 7 December, which was still
  6 December where the release was cut.
- **Tag `matrix-clients-v1.5.2`** on commit `8e6d43d`. The 1.5.2 clients are on
  PyPI and NuGet. The Java client's Maven Central release was pending when
  checked on 6 December; Maven Central held 1.5.1.
- **[#15](https://github.com/iokaio/munarium-matrix/pull/15) Record Matrix 1.5.2
  and document its use cases** (commit `ca85443`, merged 7 December 02:35 UTC).
  Documentation and checks only; it changed no version, API or image. It
  recorded the release in the changelogs and READMEs, added the use-case guide
  [Getting the most from Munarium Server with Matrix](guides/maximizing-munarium.md),
  added [CONTAINER.md](../CONTAINER.md) as the Docker Hub README, pinned Server
  links to the Server `v1.5.2` tag, and added one guard test,
  `past_slices_refuse_select_into_before_execution` in
  `src/munarium-matrix-workers/src/query_document.rs`, which asserts that a
  past-slice `SELECT ... INTO` is refused before it can run.

The 1.5.2 release notes list the fixes and the one known limit: interactive
mode B selects the first declared class when permitted classes have the same
access level. Matrix 1.5.3, prepared and not yet published, refuses such a
request instead (`class_selection_ambiguous`) and does not yet offer explicit
class selection. Before upgrading from 1.5.0 or 1.5.1, drain queued sync jobs;
see the [upgrade guide](ops/upgrade-1.5.md). Live qualification against AWS,
Cosmos DB and the cloud document vendors remains pending
([support matrix](adapters/build-matrix.md)).

### Matrix 1.5.3 (7 December 2026)

- **[#18](https://github.com/iokaio/munarium-matrix/pull/18) Refuse ambiguous
  class selection (Matrix 1.5.3)** (commit `a4ed512`, merged 7 December 06:18
  UTC). When two or more permitted authorization classes share the highest
  access level, interactive mode B refuses with the new
  `class_selection_ambiguous` code before it connects to the source, and
  contract, MetricView and DataView verification refuse the same way. Matrix
  1.5.2 read under the first class declared. A single highest class is chosen
  as before. The change resolves the known limit recorded for 1.5.2; see
  [how a class is chosen](guides/mode-b-query.md#how-a-class-is-chosen) and the
  [refusal registry](errors.md). It adds no migration and leaves the asset
  grammar, the REST and gRPC shapes and the wire contract unchanged. The
  service, image and clients moved to 1.5.3 and the Helm chart to `0.3.3`.
- **Image `1.5.3` published**, 7 December:
  [workflow run 47764652156](https://github.com/iokaio/munarium-matrix/actions/runs/47764652156)
  built `main` at `a4ed512`, pushed and signed the image for `linux/amd64` and
  `linux/arm64`, and finished at 06:47 UTC. The index digest is
  `sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a`.
  [CONTAINER.md](../CONTAINER.md#published-image-153) records the tags and the
  signature check.
- **Tag `matrix-clients-v1.5.3`** on commit `a4ed512`. The 1.5.3 clients were
  on PyPI, NuGet and Maven Central when checked on 7 December.
- **Munarium Server 1.5.3 and Munarium Lens 1.5.3** were published the same
  day from their own repositories. Matrix 1.5.3 still targets Server 1.5.2 by
  default and reports `exact` for Server 1.5.3. The fictional
  [local folder example](../fixtures/local-folder/README.md) ran with the
  published Matrix 1.5.3 and Server 1.5.3 images on 7 December.

Explicit class selection is not available yet. Before upgrading, check each
`per_class_principals` DataSource for classes that share its highest access
level; see the [upgrade guide](ops/upgrade-1.5.md).

### Documentation reorganization (December 2026)

Three documents moved into new `getting-started`, `concepts` and `design`
sections; this page, a rewritten [index](README.md), the [move map](reorg-map.md)
and the [agent pages](ai/README.md) were added. The work was written before
1.5.2 and then merged with it: the 1.5.2 documents were placed in the same
layout, and the query-document coordination note moved to `design`. No document
was reworded; only links changed.

## How to extend this page

Add an entry when a release ships or a significant effort merges. Cite the pull
request, the merge commit and any tag, link the documents that describe the
change, and update the tables under [Current state](#current-state). Keep
unreleased work out of the release tables.
