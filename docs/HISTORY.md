# Munarium history

This page records the state of the `iokaio/munarium` repository on 7 December 2026 and the
significant efforts and releases that led to it. It is written from public sources only: the Git
history, tags and merged pull requests of this repository, the changelogs, the container
publication record and the design documents. Every entry cites a tag, commit or pull request.
Where the sources disagree or do not say, the entry says so.

This is a dated record, not a reference. For current behavior read the
[documentation index](README.md). The pull-request history through #46, with diagrams, is told
in more detail in [server/docs/history](../server/docs/history/README.md).

## Current state

This section describes 7 December 2026. On 22 December Matrix, Lens, the Demo and the client
publishing tools were imported into this repository; see the
[last chronology entry](#december-2026-components-imported) and
[repository layout and migration status](monorepo.md).

### Components

| Component | Location | What it is |
|---|---|---|
| Server | [server/](../server/README.md) | The governed-memory service, written in Rust: an append-only fact ledger, governance in the write path, hybrid retrieval with a provenance envelope, declarative shapes and runbooks, bring-your-own-key model providers, REST and gRPC |
| Clients | [clients/](../clients/README.md) | The Server client libraries for Rust, Python, .NET and Java, tested against the Server by shared conformance scenarios |
| Cross-component guides | [docs/](README.md) | The governance lab, the Matrix, Server and Lens integration pilot, this history and the documentation for AI agents |
| Repository checks | `scripts/` | Licence, compatibility, private-material and link checks, evaluation runners and release checks |

Two related products live in their own repositories. Matrix
([iokaio/munarium-matrix](https://github.com/iokaio/munarium-matrix)) supplies structured
evidence from databases and file exports; its source left this repository in September 2026.
Lens ([iokaio/munarium-lens](https://github.com/iokaio/munarium-lens)) is a self-hosted embedding
and reranking endpoint that Server can call when an operator opts in. The Server depends on
Matrix only through a versioned wire contract, vendored under `server/contract/matrix/` and
pinned in `server/src/munarium-core/src/matrix_pin.rs`.

Each of the two has an index of its own documentation:
[Matrix](https://github.com/iokaio/munarium-matrix/blob/a4ed51261e9fda6245c63afc926c819c59aefb8f/docs/README.md) and [Lens](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/docs/README.md).

### Versions and release channels

| Artifact | Current published version | Channel |
|---|---|---|
| Server image | 1.5.3 | `docker.io/iokaio/munarium`, tags `1.5.3`, `1.5` and `latest`, for `linux/amd64` and `linux/arm64`. The OCI index is `sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb`. Platform digests and signing identities are in the [publication record](../server/CONTAINER.md#versions-and-verification) |
| Server source | 1.5.3 | Tag `v1.5.3` at `3518883` |
| Wire crates | 1.5.3 | `munarium-proto` and `munarium-api-types` on crates.io, tag `server-crates-v1.5.3` |
| Client libraries | 1.5.3 | crates.io, PyPI, NuGet and Maven Central, tag `clients-v1.5.3`. They support Server 1.5 and 1.4, as recorded in `clients/compatibility.json` |

Server images are built, certified, signed and promoted by this repository's
`.github/workflows/server-release.yml` since 1.5.1. Client publication runs for 1.4.0 and 1.5.0 through 1.5.3 used
[iokaio/munarium-clients-publish](https://github.com/iokaio/munarium-clients-publish), as the
[client README](../clients/README.md#installation-and-publication) and the
[client changelog](../clients/CHANGELOG.md) record. The maintainer's procedure is in
[the release guide](../server/docs/guides/releasing.md).

The companion products were published on the same day as Server 1.5.3:

| Product | Version | Channel |
|---|---|---|
| Matrix | 1.5.3 | `docker.io/iokaio/munarium-matrix`, tag `1.5.3`, index `sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a`, built from Matrix commit `a4ed512`. The Server's wire-contract pin did not move |
| Lens | 1.5.3 | `docker.io/iokaio/munarium-lens`, tags `1.5.3` (CPU) and `1.5.3-cuda`. CPU index `sha256:b12cdc96cc9b84c29cc1fcf6a4b38b3b12295ad75037023484250e232a2382be`. CUDA OCI image manifest `sha256:bc8a8de808fe0ec2eedff73e7b2619e50d518b95173ca0e55f7232d532a8554f` |

### Documentation layout

After the reorganization of 6 December 2026 ([move map](reorg-map.md)):

| Location | Contents |
|---|---|
| `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `SUPPORT.md` and the other root files | Overview, quick start with Docker, policies |
| `docs/` | The [index of all documentation](README.md), this history, the move map, the [governance lab](lab/README.md) with its [worked example](lab/example/README.md) and the [integration pilot](lab/integration/README.md), and the [pages for AI agents](ai/README.md) |
| `server/docs/guides/` | Task guides, including getting started and the per-release upgrade guides |
| `server/docs/concepts/` | Architecture and the model-evidence envelope |
| `server/docs/api/`, `server/docs/reference/` | API reference, error registry, formats and compatibility rules |
| `server/docs/ops/` | Operations: deployment, backup, clustering, MCP, troubleshooting |
| `server/docs/security/` | Authority audit and compliance worklist, beside `server/docs/security-posture.md` |
| `server/docs/design/` | Design records, including the 1.5 implementation plan and its ledger |
| `server/docs/history/` | Pull-request history through #46 with diagrams |
| `clients/docs/concepts/`, `clients/docs/guides/` | Language-independent concepts and client guides |

## Chronology

Dates are those the sources record. Tag dates come from the tag or tagged commit and reflect the
committer's local time zone; GitHub release and changelog dates are in UTC. Where the two differ
by a day, both are given.

### September 2026: first public release

**Initial import, 4 September.** The repository opened with the Server, the clients and Matrix
in one tree ([#1](https://github.com/iokaio/munarium/pull/1), merge `b82b7e3`). The private
research and operational history before this point is excluded from the repository, as the root
README states.

**Server 1.0.0, 5 September.** Tag `v1.0.0` (`154b9c4`, not an ancestor of `main`); GitHub
release dated 6 September UTC. The first public release committed to the Munarium Memory
Protocol wire contract under an N/N−1 policy, the `MUNARIUM_*` configuration contract and
additive-only migrations, and published its accepted limitations in the
[changelog](../server/CHANGELOG.md). Multi-platform images and the first deployment guides
followed in [#16](https://github.com/iokaio/munarium/pull/16), the
[Datastore guide](../server/docs/guides/datastore.md) in
[#17](https://github.com/iokaio/munarium/pull/17) and
[performance measurement](../server/docs/guides/measuring-performance.md) in
[#18](https://github.com/iokaio/munarium/pull/18).

**Server 1.1.0, 8 September.** Tag `v1.1.0` (`8564588`,
[#20](https://github.com/iokaio/munarium/pull/20)). Added the Ollama provider for local chat and
embeddings ([guide](../server/docs/guides/ollama.md)).

**Server 1.1.1, 9 September.** [#21](https://github.com/iokaio/munarium/pull/21) applied an
allowed session-turn model override to query expansion as well as answer generation. This
repository has no `v1.1.1` tag; the change is recorded in the changelog. Documentation and
clients were aligned in [#22](https://github.com/iokaio/munarium/pull/22) and
[#23](https://github.com/iokaio/munarium/pull/23).

**The governance lab, 12 September.** [#24](https://github.com/iokaio/munarium/pull/24) added
the runnable [AI memory governance lab](lab/README.md) under `docs/lab`.

**Server 1.2.0, 14 September.** Tag `v1.2.0` (`d9face7`). Added collection vocabularies, verified
file references and the complete `ServerApiService`, so that every documented REST operation has
a native gRPC call in all four SDKs. See the
[client guide to 1.2](../clients/docs/guides/server-1.2.md). These commits were pushed without
pull-request numbers in their subjects.

**Server 1.2.1, 14 September.** Tag `v1.2.1` (`c638a8e`,
[#28](https://github.com/iokaio/munarium/pull/28)). Added Server-owned collection answers,
publication governance and original-file authorization, with migration 0034, and updated rustls
for RUSTSEC-2026-0285 (`72061bd`). Publication and rollback validation were recorded in
[#29](https://github.com/iokaio/munarium/pull/29); the guide is
[collection vocabularies](../server/docs/guides/collection-vocabularies.md).

**First client registry releases, 15 September.** Pull requests
[#31](https://github.com/iokaio/munarium/pull/31) to
[#37](https://github.com/iokaio/munarium/pull/37) added a manual publishing workflow, crates.io
trusted publishing and the packaging fixes it needed. Tags `clients-v1.1.0`,
`server-crates-v1.2.1` and `clients-v1.1.1` mark the first Server client and wire-crate
releases. Tags `matrix-clients-v1.0.0` and `matrix-clients-v1.1.1` mark Matrix client releases
made from this repository before Matrix moved out.

**CI and contributor guidance, 18 to 23 September.**
[#40](https://github.com/iokaio/munarium/pull/40) and `6b39a36` moved CI to standard runners and
restored automatic validation. [#42](https://github.com/iokaio/munarium/pull/42) added the
guidance on stale pull requests and merge methods that is now in `AGENTS.md`.

### September 2026: the VCP lessons and Server 1.3.0

**Lessons from downstream use, 23 September.** A review prompted by downstream use of Munarium
produced a set of numbered recommendations (R01 to R34) and an implementation plan in slices P01
to P16 ([#45](https://github.com/iokaio/munarium/pull/45)). The two documents are
[lessons-from-vcp.md](../server/docs/design/lessons-from-vcp.md) and
[lessons-from-vcp-impl.md](../server/docs/design/lessons-from-vcp-impl.md).

**Implementation, 23 to 26 September.** The slices landed as pull requests
[#44](https://github.com/iokaio/munarium/pull/44) and
[#46](https://github.com/iokaio/munarium/pull/46) to
[#69](https://github.com/iokaio/munarium/pull/69). The main results, with the documents that
describe them:

| Slice | Pull requests | Result |
|---|---|---|
| P01, P05 | #44, #47, #48, #64, #65 | Provider usage certainty, durable reservation and usage evidence, token reconciliation and per-attempt caps |
| P02 to P04 | #46 | Truthful [validation](../server/docs/guides/validation.md) outcomes and JSON persistence qualification |
| P06 | #49 | Deterministic store dependencies and the [governance baseline](../server/docs/design/governance-baseline.md) |
| P07, P08 | #51 to #54, #67 | Retrieval characterization, crash-recovery characterization, atomic runbook checkpoints and [guarded command recovery](../server/docs/ops/command-recovery.md) |
| P09 | #55 | Persisted governance policies ([upgrade steps](../server/docs/ops/governance-policy-upgrade.md)) |
| P10 | #56 | The [authority audit](../server/docs/security/authority-audit.md), [model evidence](../server/docs/concepts/model-evidence.md) framing and the [retention inventory](../server/docs/ops/retention-inventory.md) |
| P11 | #57 | Exact wire integers and fail-closed unknown values ([wire compatibility](../server/docs/reference/wire-compatibility.md)) |
| P12, P13 | #58, #59 | Datastore filesystem permissions and [frozen evaluations](../server/docs/guides/frozen-evaluation.md) |
| P14 | #60 | Scoped [monetary accounting](../server/docs/guides/monetary-accounting.md) |
| P15 | #61, #62 | The [embedded datastore library](../server/docs/embedded-support.md) and [panic boundaries](../server/docs/panic-boundaries.md) |
| P16 | #63 | Portable gates shared by local validation and CI |
| Follow-ups | #66, #68, #69 | Managed provider probes, [source denial and cleanup](../server/docs/ops/source-retention.md), configurable Claude reasoning |

The reviewed pull-request history and its diagrams were published during this work
([#50](https://github.com/iokaio/munarium/pull/50)).

**Server 1.3.0, 26 September.** Tag `v1.3.0` (`eaa04ac`,
[#70](https://github.com/iokaio/munarium/pull/70)); wire crates tagged `server-crates-v1.3.0`.
Migrations 0035 to 0040. The [1.3 guide](../server/docs/guides/server-1.3.md) covers upgrade and
rollback, and the [1.3.0 release notes](../server/docs/guides/release-notes-1.3.0.md) review all
42 pull requests since 1.2.1. The client changelog lists client 1.3.0 as unreleased; no
`clients-v1.3.0` tag exists.

**Matrix leaves the repository, 28 September.**
[#74](https://github.com/iokaio/munarium/pull/74) removed the extracted Matrix source and
clients. Matrix has been developed and released from its own repository since, and the Server
consumes it through the wire contract. [#73](https://github.com/iokaio/munarium/pull/73)
described the Server client families for the separate publishing repository.

### October 2026: the Governance Platform stages and Server 1.4.0

**Platform Stage 1 and Stage 2, 7 October.** Three pull requests added experimental support for
the Governance Platform: authority, authenticated records and SDK transport
([#75](https://github.com/iokaio/munarium/pull/75)), governed action records with exact recovery
acknowledgements ([#76](https://github.com/iokaio/munarium/pull/76)) and an activation
participant with atomic audit custody ([#77](https://github.com/iokaio/munarium/pull/77)). The
references are [platform-stage1.md](../server/docs/reference/platform-stage1.md) and
[platform-stage2.md](../server/docs/reference/platform-stage2.md). The contracts they consume
are candidates, vendored under `server/contract/platform-stage1/` and
`server/contract/platform-stage2-v1/`. This support remains experimental and grants no execution.

**Server 1.4.0, 9 October.** Tags `v1.4.0`, `server-crates-v1.4.0` and `clients-v1.4.0`, all at
`25012c2` ([#78](https://github.com/iokaio/munarium/pull/78),
[#79](https://github.com/iokaio/munarium/pull/79)). Added Claude Haiku 5.5 compatibility,
opt-in OpenRouter reasoning controls and the platform additions above, with migrations 0041 and
0042. See the [1.4 guide](../server/docs/guides/server-1.4.md). Client packages 1.4.0 were
published through `iokaio/munarium-clients-publish`.

**After 1.4.0, 13 October.** [#82](https://github.com/iokaio/munarium/pull/82) exported pinned
retained action custody for recovery, and [#83](https://github.com/iokaio/munarium/pull/83)
replaced the unmaintained YAML parser while preserving configuration behavior.

### November to December 2026: ClearView and Server 1.5

**The ClearView plan.** Server 1.5, named ClearView, was planned in
[server/docs/design](../server/docs/design/README.md). The plan's
[implementation ledger](../server/docs/design/implementation-ledger.md) records the tasks,
maintainer decisions dated 20 and 21 November and local qualification. The work was developed on
a feature branch and reached `main` as one pull request, so this repository's `main` history
shows no commits between 13 October and 3 December.

**Server 1.5.0, 4 to 5 December.** Tags `v1.5.0`, `server-crates-v1.5.0` and `clients-v1.5.0`
at `d4e07ec` ([#85](https://github.com/iokaio/munarium/pull/85)). The tags are dated 4 December;
the changelog and the GitHub release give 5 December UTC. Migrations 0043 to 0090. All of the
following are off by default:

- semantic indexing and reranking through a self-hosted
  [inference endpoint](../server/docs/guides/inference-endpoints.md);
- an [MCP endpoint](../server/docs/ops/mcp.md) for agents, with six tools;
- scale-out build jobs with progress, cancellation and fenced publication
  ([design](../server/docs/design/scale-out.md));
- format-specific [citation locators](../server/docs/reference/citation-locators.md);
- revocable [console sessions](../server/docs/design/console-sessions.md);
- durable [artifact damage](../server/docs/ops/artifact-damage.md) handling and
  [admission by work class](../server/docs/ops/admission.md).

The release changed the MCP tool catalog incompatibly and requires a backup before upgrade,
because rollback is by restoring that backup. See the
[1.5 guide](../server/docs/guides/server-1.5.md). The Matrix consumer pin moved to Matrix 1.5.0
at `67074b7` ([receipts](../server/docs/design/matrix-switch-receipts.md)).
[#84](https://github.com/iokaio/munarium/pull/84) raised the pull-request size review trigger to
5000 lines beforehand, and [#86](https://github.com/iokaio/munarium/pull/86) recorded the
publication.

**Releasing from this repository, and Server 1.5.1, 5 to 6 December.** Through 1.5.0, Server
images were signed by a release workflow in another repository, as the certificate identities in
the [publication record](../server/CONTAINER.md#versions-and-verification) show.
[#87](https://github.com/iokaio/munarium/pull/87) moved releasing into this repository's own
protected workflow and prepared 1.5.1; [#88](https://github.com/iokaio/munarium/pull/88) to
[#93](https://github.com/iokaio/munarium/pull/93) corrected that workflow during the first
release. Tags `v1.5.1`, `server-crates-v1.5.1` and `clients-v1.5.1` identify `e535165`. The tags
are dated 5 December; the changelog and the publication record give 6 December UTC. 1.5.1 is a
maintenance release with no Server API changes, and the first image certified natively on both
AMD64 and ARM64. [#94](https://github.com/iokaio/munarium/pull/94) recorded the publication.

**Server 1.5.2, 6 December.** Tags `v1.5.2`, `server-crates-v1.5.2` and `clients-v1.5.2` at
`1d21c9a` ([#95](https://github.com/iokaio/munarium/pull/95)); the image and the client packages
were published the same day, and [#96](https://github.com/iokaio/munarium/pull/96) recorded the
publication. The wire API is unchanged. The release:

- accepts semantic embedding dimensions from 64 through 4,096 at binding. Vectors of 1,024
  dimensions keep their table and identities; other dimensions use the additive table from
  migration 0091, and changing dimension needs a new index version
  ([decision](../server/docs/design/README.md#semantic-dimensions-decision-6-december-2026),
  [sizing](../server/docs/guides/retrieval-sizing.md));
- adds the [Lens guide](../server/docs/guides/lens.md) for semantic search, deployment and
  enrollment, and makes Lens the recommended inference endpoint;
- corrects the authorization in the
  [inference endpoint](../server/docs/guides/inference-endpoints.md) procedure: an `rw` token
  applies the provider configuration and starts the build, a `mgmt` token probes, binds,
  enrolls and rolls back, and each request carries `X-Munarium-Uid`;
- corrects the storage and retention documentation. Source bytes are stored per tenant and
  logical path, so a changed upload replaces the current source. History lives in retained
  index versions, which keep their chunk text and source hashes until retirement reclaims them
  ([architecture](../server/docs/concepts/architecture.md),
  [retention inventory](../server/docs/ops/retention-inventory.md)).

Migration 0091 means an image-only rollback to 1.5.1 is not possible; rollback is by restoring a
backup taken before the upgrade. See the [1.5 guide](../server/docs/guides/server-1.5.md#server-152).

**Matrix 1.5.2 and Lens 1.5.2, 6 December.** Matrix 1.5.2 added a
[local folder source](https://github.com/iokaio/munarium-matrix/blob/matrix-clients-v1.5.2/docs/adapters/local-folder.md) and point-in-time
[query documents](https://github.com/iokaio/munarium-matrix/blob/matrix-clients-v1.5.2/docs/guides/query-documents.md): dated documents built from reviewed SQL,
DynamoDB and Cosmos queries. Its Server consumer contract is unchanged, so the pin in this
repository stayed at Matrix 1.5.0's publisher revision. Docker Hub dates the Matrix image
7 December UTC. [Lens 1.5.2](https://github.com/iokaio/munarium-lens/blob/v1.5.2/README.md) serves 768-dimension embeddings, which Server
accepts from 1.5.2. Lens production qualification is pending, as the
[Lens guide](../server/docs/guides/lens.md) states.

**Documentation reorganization, 6 December.** In [#98](https://github.com/iokaio/munarium/pull/98)
(`ffd23a8`, merged 7 December UTC), twelve loose Server documents moved into
`concepts/`, `reference/`, `security/` and `design/`; this history, the
[documentation index](README.md) and the [pages for AI agents](ai/README.md) were added. The
[move map](reorg-map.md) lists every move and every file that stayed. The branch was merged with
`main` after 1.5.2, and the documents that release added or changed sit in the new layout.

**The integration lab, 6 December.** [#97](https://github.com/iokaio/munarium/pull/97) (`44cf32a`,
merged 7 December UTC) added the [Matrix, Server and Lens integration pilot](lab/integration/README.md)
under `docs/lab/integration`, beside the governance lab's worked example. It is a disposable
local stack with fictional records: Matrix materializes PostgreSQL rows and folder documents
into Server, and a grader compares hash retrieval with Lens CPU retrieval against one evidence
key. The [recorded run](lab/integration/RECORDED-RUN.md) gives the image identities, the results
and the unresolved limitations. It is a small pilot and not a benchmark.

**Server, Matrix and Lens 1.5.3, 7 December UTC.** Server source
`3518883efcede1edb07bdf4dbf94db9618cfad03` carries `v1.5.3`, `server-crates-v1.5.3`
and `clients-v1.5.3`. [#102](https://github.com/iokaio/munarium/pull/102)
restores search on a new index version after a prefix or media-type rebuild
skips denied sources. Backfill continues past denied historical versions,
semantic indexing skips denied chunks, and migration 0092 is additive.
The [release run](https://github.com/iokaio/munarium/actions/runs/47833631582) used the tooling repinned by
[#103](https://github.com/iokaio/munarium/pull/103) at `198d11790944122620c3ced9b07a84f5c27f044c`.
The signed index and separate client registry status are in the
[publication record](../server/CONTAINER.md#last-published-image-153).

[Matrix 1.5.3](https://github.com/iokaio/munarium-matrix/blob/9d41986c6b69e88879a93896c2b8513cf1737983/CHANGELOG.md#153--released-2026-12-07)
resolves the 1.5.2 class-selection limit. When permitted classes tie at the
highest access level, Matrix returns `class_selection_ambiguous`. The
[Matrix image run](https://github.com/iokaio/munarium-matrix/actions/runs/47764652156)
and [client publish run](https://github.com/iokaio/munarium-clients-publish/actions/runs/47833547176) were separate.
[Lens 1.5.3](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/README.md)
synchronizes the version and corrects a doc comment. Its
[release run](https://github.com/iokaio/munarium-lens/actions/runs/47766586450)
published CPU and CUDA images.

### December 2026: components imported

**Matrix, Lens, the Demo and the client publishing tools, 22 December.** Their sources were
imported unchanged into `matrix/`, `lens/`, `demo/` and `clients/release-tools/`. This reverses
the September extraction of Matrix in [#74](https://github.com/iokaio/munarium/pull/74). Their CI,
image releases and package publishing did not move with the sources.
[Repository layout and migration status](monorepo.md) lists the imported revisions and what
remains in the original repositories.

## Uncertain or unrecorded

- Pull request numbers #2 to #15, #25 to #27 and #41 do not appear in the subjects of commits on
  `main`. This page does not describe them.
- The `v1.0.0` tag points at a commit that is not an ancestor of `main`. The sources do not say
  why.
- Server 1.1.1 has a changelog entry and no tag in this repository.
- Qualification statements in the per-release records were not rerun for this page. They are
  summarized from the records linked above.
