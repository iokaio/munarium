# Munarium documentation

This is the index of all documentation in the `iokaio/munarium` repository. It is organized by
what a reader wants to do, not by where a file sits. Documentation for each component lives
beside its code under `server/`, `clients/`, `matrix/`, `lens/` and `demo/`; this directory holds
what spans them. Matrix, Lens and the Demo have their own indexes, listed under
[companion products](#companion-products) below. For where each component came from and what has
not moved here yet, see [repository layout and migration status](monorepo.md).

Server, Matrix and Lens 1.6.0 were published on 9 December 2026. See the [client registry status](../clients/README.md#installation-and-publication)
for 1.6.0 packages. Check [service and client compatibility](../compatibility.json)
and [how to read and update release versions](release-versions.md).

**AI agents:** read [ai/README.md](ai/README.md). It is a compact, structured description of the
product, its APIs, its configuration and how to run the Docker image inside another project.

## Start here, by role

| You are | Read, in this order |
|---|---|
| **Evaluating the product** | The [root README](../README.md) for what Munarium is and a one-command trial. [What is built and what is not](../server/README.md#what-is-built-and-what-is-not) for the capability record. [Getting started](../server/docs/guides/getting-started.md) for a first corpus. [SUPPORT.md](../SUPPORT.md) for what is supported |
| **Operating a service** | [The container guide](../server/CONTAINER.md), then the [configuration table](../server/README.md#configuration-env-vars), [deployment](../server/docs/ops/deployment-runbook.md), [backup and restore](../server/docs/ops/backup-restore.md), [clustering](../server/docs/ops/clustering.md) and [troubleshooting](../server/docs/ops/troubleshooting.md). Before an upgrade, the [1.5 guide](../server/docs/guides/server-1.5.md). For semantic search, the [Lens guide](../server/docs/guides/lens.md) |
| **Building an application or integration** | [Client concepts](../clients/docs/concepts/README.md), the [client libraries](../clients/README.md) and your language's README, then [getting started](../server/docs/guides/getting-started.md), the [platform walkthrough](../server/docs/guides/platform-features.md) and the [REST reference](../server/docs/api/rest.md) |
| **Reviewing security** | [SECURITY.md](../SECURITY.md) for reporting, then [security posture](../server/docs/security-posture.md), the [authority audit](../server/docs/security/authority-audit.md), [keys and secrets](../server/docs/guides/managing-key-and-secrets.md), the [retention inventory](../server/docs/ops/retention-inventory.md) and the [compliance worklist](../server/docs/security/compliance-readiness.md) |
| **Reviewing a release** | [The release guide](../server/docs/guides/releasing.md), the [publication record](../server/CONTAINER.md#versions-and-verification), the [Server changelog](../server/CHANGELOG.md), the [client changelog](../clients/CHANGELOG.md), the [1.5 guide](../server/docs/guides/server-1.5.md) and [validation](../server/docs/guides/validation.md) |
| **Contributing** | [CONTRIBUTING.md](../CONTRIBUTING.md), the [developer guide](../server/docs/guides/dev-guide.md), the [architecture](../server/docs/concepts/architecture.md) and [AGENTS.md](../AGENTS.md) if you work with a coding agent |

## In this directory

| Document | What it is |
|---|---|
| [roadmap/README.md](roadmap/README.md) | Planned 1.7 changes and workarounds in 1.6, by category |
| [planning/README.md](planning/README.md) | [Server evidence plan](planning/server.md) for reviewing a draft against a sealed record |
| [marketplaces.md](marketplaces.md) | Analysis for 1.7 of listing Server, Matrix and Lens on the AWS, Azure and Google Cloud marketplaces: listing types, pricing, onboarding, technical gaps and work units |
| [HISTORY.md](HISTORY.md) | The current state of the repository and a dated history of its releases and significant efforts |
| [reorg-map.md](reorg-map.md) | The move map for the reorganization of 6 December 2026: what moved, what stayed and why |
| [ai/README.md](ai/README.md) | Documentation written for AI agents |
| [lab/README.md](lab/README.md) | Build your own AI memory governance lab: a disposable Server, a slice of your documents, an answer key held by a grader, and a worked example that runs |
| [lab/integration/README.md](lab/integration/README.md) | The Matrix, Server and Lens integration pilot: a disposable local stack that materializes fictional records, compares hash and Lens retrieval, and keeps a [recorded run](lab/integration/RECORDED-RUN.md) with its limitations |

## Getting started

The shortest routes from nothing to a running Server with a searchable corpus.

| Document | What it is |
|---|---|
| [Root README](../README.md#run-with-docker) | A one-command in-memory trial and a persistent Compose file with PostgreSQL |
| [Getting started](../server/docs/guides/getting-started.md) | From the published image to a persistent corpus application: writes, a shape, a runbook, ingestion, index approval and retrieval |
| [Container guide](../server/CONTAINER.md) | The image, its ports, persistent deployment and building from source |
| [Local Ollama](../server/docs/guides/ollama.md) | Chat and embeddings from a local model, with no cloud provider key |
| [Client quickstarts](../clients/README.md#quickstarts) | A first call in Rust, Python, .NET and Java |

## Guides

How to carry out a task. Server guides are in `server/docs/guides/`, client guides in
`clients/docs/guides/`, and the governance lab and the integration pilot are in `docs/lab/`.

### Corpora, retrieval and evaluation

| Document | What it is |
|---|---|
| [Loading corpora](../server/docs/guides/loading-corpora.md) | Getting documents in: filenames as identity, upload prefixes, extraction expectations |
| [Source stores](../server/docs/guides/source-stores.md) | Where document bytes live: Azure Blob, S3, GCS, file, PostgreSQL or memory |
| [Retrieval sizing](../server/docs/guides/retrieval-sizing.md) | The arithmetic to do before writing a `retrieval:` block |
| [Collection vocabularies](../server/docs/guides/collection-vocabularies.md) | Versioned vocabularies, scoped search, collection queries, publication governance and checked answers |
| [Evidence hierarchy](../server/docs/guides/evidence-hierarchy.md) | Research profiles: how a turn reads documents, a governed Matrix table and pinned facts in declared order |
| [Document intelligence](../server/docs/guides/document-intelligence.md) | The paid OCR escalation and the isolated PDF extraction profile |
| [Semantic search with Lens](../server/docs/guides/lens.md) | When Lens helps, and how to deploy it, build a semantic index, compare in shadow, enroll and roll back |
| [Inference endpoints](../server/docs/guides/inference-endpoints.md) | Semantic indexing and reranking through a self-hosted endpoint at 64 to 4,096 dimensions, including the procedure, wire protocol, and [operator console chapter](../server/docs/guides/inference-endpoints.md#inference-in-the-operator-console) |
| [Datastore](../server/docs/guides/datastore.md) | Derived search artifacts: configuration, builds, rollout and rollback |
| [Creating a lab](../server/docs/guides/creating-a-lab.md) | Designing a corpus laboratory, without code examples |
| [The governance lab](lab/README.md) | The runnable companion, in four parts: [rig and corpus](lab/01-rig-and-corpus.md), [shape, runbook, index](lab/02-shape-runbook-index.md), [grading](lab/03-grading.md) and [memory governance](lab/04-memory-governance.md), with a [worked example](lab/example/README.md) |
| [Matrix, Server and Lens integration pilot](lab/integration/README.md) | A runnable local stack: Matrix folder and PostgreSQL sources into Server, hash against Lens CPU retrieval, governance checks and rollback, with the [recorded run](lab/integration/RECORDED-RUN.md) |
| [Frozen evaluation](../server/docs/guides/frozen-evaluation.md) | Frozen manifests, immutable outcomes and the retrieval-quality runner |
| [Public answer-quality benchmark](benchmark/README.md) | Fictional benchmark corpora, separate answer keys, and offline grading |
| [Measuring performance](../server/docs/guides/measuring-performance.md) | Metrics, repeatable benchmarks and bottleneck diagnosis |

### Platform, providers and accounting

| Document | What it is |
|---|---|
| [Operator console](../server/docs/guides/console.md) | Monitor Server, review and run Matrix actions, and manage inference, access, and audit |
| [Platform features](../server/docs/guides/platform-features.md) | The walkthrough: uid, capability tokens, collections, runbook v2, sessions, reports |
| [Managing keys and secrets](../server/docs/guides/managing-key-and-secrets.md) | Provider keys, Docker secrets, PostgreSQL passwords, rotation and revocation |
| [Monetary accounting](../server/docs/guides/monetary-accounting.md) | Optional monetary reports: tariffs, attempts, coverage and reconciliation |
| [Sample runbooks](../server/runbooks/README.md) | The runbooks shipped under `server/runbooks/` |

### Developing and validating Server

| Document | What it is |
|---|---|
| [Developer guide](../server/docs/guides/dev-guide.md) | Developing Server itself and building corpus applications: setup, test tiers, crate map, recipes, CI |
| [Validation](../server/docs/guides/validation.md) | Validation profiles, truthful exits and source receipts |
| [Conformance scenarios](../server/conformance/SCENARIOS.md) | The wire scenarios that define correct behavior, and their [recorded results](../server/conformance/results/README.md) |

### Client guides

Each has snippets in all four languages.

| Document | What it is |
|---|---|
| [Write loop](../clients/docs/guides/write-loop.md) | `expected_head`, the retry helper, idempotency keys, and why a disputed claim is a success |
| [Pins](../clients/docs/guides/pins.md) | Point-in-time reads and supersession |
| [Ingest](../clients/docs/guides/ingest.md) | Streamed content-addressed uploads and ingest events |
| [Ingest v2](../clients/docs/guides/ingest-v2.md) | The file and batch plane, collection auto-binding and bulk upload sessions |
| [Retrieval](../clients/docs/guides/retrieval.md) | Hybrid search and rendering the provenance envelope |
| [Evidence](../clients/docs/guides/evidence.md) | Reading evidence citations and manifests |
| [Runbooks](../clients/docs/guides/runbooks.md) | Shapes, runbook runs and the approval flow |
| [Sessions](../clients/docs/guides/sessions.md) | Multiturn sessions, streaming turns, model overrides, transcripts |
| [Providers](../clients/docs/guides/providers.md) | The bring-your-own-key provider gateway |
| [Tokens and reports](../clients/docs/guides/tokens-and-reports.md) | Capability tokens, the uid contract and the management reports |
| [Authoring](../clients/docs/guides/authoring.md) | Guided runbook authoring |

## Concepts

Why the system behaves as it does.

| Document | What it is |
|---|---|
| [Architecture](../server/docs/concepts/architecture.md) | The architecture of what ships: layers, crate boundaries, data and retrieval tiers, deployment shapes |
| [Model evidence](../server/docs/concepts/model-evidence.md) | How document text reaches a model as data, and how citations are validated |
| [Client concepts](../clients/docs/concepts/README.md) | The observable behavior of the API, in seven pages: [fact ledger](../clients/docs/concepts/fact-ledger.md), [sessions and turns](../clients/docs/concepts/sessions-and-turns.md), [runbooks and access](../clients/docs/concepts/runbooks-and-access.md), [capability tokens](../clients/docs/concepts/capability-tokens.md), [evidence](../clients/docs/concepts/evidence.md), [conformance as specification](../clients/docs/concepts/conformance-as-spec.md) and [compatibility and errors](../clients/docs/concepts/compatibility-and-errors.md) |

## Reference

Material to look up. The generated files are checked for drift in CI and are never edited by
hand.

| Document | What it is |
|---|---|
| [Telemetry profile v1](reference/telemetry-profile.md) | [Cross-product reference](reference/README.md) for logs, headers, metrics and traces |
| [REST](../server/docs/api/rest.md) | Authentication, uid, idempotency and the route map |
| [gRPC](../server/docs/api/grpc.md) | Connections, metadata, plane parity and transport gaps |
| [gRPC reference](../server/docs/api/grpc-reference.md) | Generated from the protos |
| [OpenAPI](../server/docs/api/openapi.json) | Generated from the Server's wire types |
| [Errors](../server/docs/api/errors.md) | The problem-slug registry: slug, HTTP status and gRPC code |
| [Configuration](../server/README.md#configuration-env-vars) | Every `MUNARIUM_*` variable and its default |
| [Token budgets](../server/docs/tokenbudgets.md) | The eight per-call output ceilings |
| [Citation locators](../server/docs/reference/citation-locators.md) | The precision each response surface gives a citation |
| [Wire compatibility](../server/docs/reference/wire-compatibility.md) | Integer carriers, unknown-field policy and SDK boundaries |
| [Platform Stage 1](../server/docs/reference/platform-stage1.md) | The experimental `platform-v1` authority profile |
| [Platform Stage 2](../server/docs/reference/platform-stage2.md) | Experimental action records |
| [Embedded library support](../server/docs/embedded-support.md) | Which crates are supported as Rust libraries |
| [The `mmctl` CLI](../server/docs/ops/mmctl.md) | Runbook apply, list, info, validate; token issuance |
| [Contracts](../server/contract/README.md) | The published and vendored contract bundles |
| [Wire crates](../server/src/munarium-api-types/README.md) | `munarium-api-types` and [`munarium-proto`](../server/src/munarium-proto/README.md) |
| Client READMEs | [Rust](../clients/rust/README.md), [Python](../clients/python/README.md), [.NET](../clients/dotnet/README.md), [Java](../clients/java/README.md) |

## Operations

Running Server in production. These are in `server/docs/ops/`, with deployment assets documented
beside their code under `server/deploy/`.

| Document | What it is |
|---|---|
| [Deployment runbook](../server/docs/ops/deployment-runbook.md) | Gate, build, install or upgrade the chart, verify, roll back |
| [Helm chart](../server/deploy/helm/munarium/README.md) | The chart and its values |
| [Example AKS module](../server/deploy/terraform/example-aks/README.md) | An illustrative Terraform module that consumes the chart |
| [Local Ollama evaluation](../server/deploy/ollama/README.md) | An isolated local stack with a pinned model |
| [Backup and restore](../server/docs/ops/backup-restore.md) | What a database restore covers, and the point-in-time procedure |
| [Clustering](../server/docs/ops/clustering.md) | Running several instances on one PostgreSQL |
| [Admission](../server/docs/ops/admission.md) | Request ceilings, the control reserve and the heavy bound |
| [Observability](../server/docs/observability.md) | How the service reveals health and change over time |
| [Troubleshooting](../server/docs/ops/troubleshooting.md) | Symptom, check, fix |
| [MCP endpoint](../server/docs/ops/mcp.md) | Enabling and operating the opt-in MCP endpoint, and [qualifying clients](../server/docs/ops/mcp-client-qualification.md) |
| [Command recovery](../server/docs/ops/command-recovery.md) | Guarded command activation and unresolved outcomes |
| [Artifact damage](../server/docs/ops/artifact-damage.md) | Opt-in durable artifact damage handling |
| [Governance policy upgrade](../server/docs/ops/governance-policy-upgrade.md) | Moving to durable governance policies |
| [Index deletion](../server/docs/ops/index-deletion-runbook.md) | Physical deletion of a collection's data, for database administrators |
| [Retention inventory](../server/docs/ops/retention-inventory.md) | Declared retention by schema and artifact |
| [Source retention](../server/docs/ops/source-retention.md) | Source denial, holds and cleanup |

## Security

| Document | What it is |
|---|---|
| [SECURITY.md](../SECURITY.md) | How to report a vulnerability privately |
| [Security posture](../server/docs/security-posture.md) | The trust model: the API-management layer as the boundary, the uid contract, capability tokens |
| [Transport security](../server/docs/guides/transport-security.md) | TLS for Server, Matrix, and Lens, including proxy and client trust |
| [Authority audit](../server/docs/security/authority-audit.md) | How authority is constructed and rechecked, and the limits |
| [Compliance readiness](../server/docs/security/compliance-readiness.md) | A worklist for planning an assessment |
| [Panic boundaries](../server/docs/panic-boundaries.md) | The production panic policy and its enforced lints |
| [Platform identity](../server/src/munarium-platform-identity/README.md) | The identity crate used by the experimental platform profile |

## Release

| Document | What it is |
|---|---|
| [Releasing](../server/docs/guides/releasing.md) | The maintainer's procedure: rehearsal, certification, approval, promotion |
| [Publication record](../server/CONTAINER.md#versions-and-verification) | Image digests, signing identities and qualification for each release |
| [Server changelog](../server/CHANGELOG.md), [client changelog](../clients/CHANGELOG.md) | Source release notes |
| [Server 1.6](../server/docs/guides/server-1.6.md) | Upgrade from 1.5, transport paths, migrations, and rollback |
| [Server 1.5](../server/docs/guides/server-1.5.md) | Changes since 1.4.0, the 1.5.1 through [1.5.3](../server/docs/guides/server-1.5.md#server-153) releases, migrations 0043 to 0092, upgrade and rollback |
| [Server 1.4](../server/docs/guides/server-1.4.md) | Haiku 5.5, Governance Platform changes, upgrade |
| [Server 1.3](../server/docs/guides/server-1.3.md), [1.3.0 release notes](../server/docs/guides/release-notes-1.3.0.md) | Changes since 1.2.1, and all 42 pull requests in detail |
| [Clients for Server 1.2](../clients/docs/guides/server-1.2.md), [for Server 1.1.1](../clients/docs/guides/server-1.1.1.md) | Client alignment notes for older Server versions |
| [Client compatibility](../clients/README.md#compatibility) | Which client versions support which Server versions |
| Third-party notices | [Server](../server/THIRD_PARTY_NOTICES.md), [clients](../clients/THIRD_PARTY_NOTICES.md), [Python client](../clients/python/THIRD_PARTY_NOTICES.md) |

## Design

Dated design records. They explain decisions and are not the current reference; where one
disagrees with the code or the reference pages, the code is right.

| Document | What it is |
|---|---|
| [ClearView implementation plan](../server/docs/design/README.md) | The Server 1.5 plan: compatibility, phases, release gates, decision register, and the [semantic dimensions decision](../server/docs/design/README.md#semantic-dimensions-decision-6-december-2026) of 1.5.2 |
| [Implementation ledger](../server/docs/design/implementation-ledger.md) | Each planned task, its progress and its evidence |
| [Design review](../server/docs/design/design-review.md) | The consolidated 1.5 design review |
| [AIRK analysis](../server/docs/design/airk-analysis.md) | Indexing and retrieval patterns, including the inference-endpoint design |
| [MCP analysis](../server/docs/design/mcp-analysis.md) | Hosting MCP tools in Server |
| [Scale-out](../server/docs/design/scale-out.md) | Scaling Server and Lens |
| [Console sessions](../server/docs/design/console-sessions.md) | Revocable console sessions |
| [1.5.3 console review (input to the 1.6.0 plan)](../server/docs/design/console-ui-1.5.4/README.md) | Screenshots of every console page in 1.5.3, defects, gaps and the candidates that feed the 1.6.0 plan |
| [Unified console 1.6.0 plan](../server/docs/design/unified-console-1.6.0/README.md) | Proposed plan for one operator console for Server, Matrix and Lens: pages, settings, identity, work units and release |
| [Console proxy sign-on](../server/docs/design/console-proxy-sign-on.md) | 1.6.0 sign-on for the unified console through an authenticating proxy, with operator identity passed to Matrix |
| [Code Mode decision record](../server/docs/design/code-mode-decision.md) | Accepted 1.7.0 decision record (CM1): the exception for agent-written code, scope, `evidence` tool set, result contract and open decisions |
| [MCP tool sets: the shared semantics](../server/docs/design/mcp-tool-sets-decision.md) | Accepted 1.7.0 decision record (C1): the exact values for the set claim, names, routes, refusals, versions and export of MCP tool sets, and the open choices |
| [Artifact damage](../server/docs/design/artifact-damage.md) | Verifier identities, damage findings and repair clearance |
| [PDF isolation measurements](../server/docs/design/pdf-isolation-measurements.md) | Isolated PDF extraction measurements and the frozen defaults |
| [Repository handoffs](../server/docs/design/repository-handoffs.md) | Matrix reconciliation and Lens delivery |
| [Matrix switch receipts](../server/docs/design/matrix-switch-receipts.md), [Matrix packaging analysis](../server/docs/design/matrix-packaging-analysis.md) | Records of the move to a separate Matrix repository, since [reversed](monorepo.md) |
| [Competitive alignment](../server/docs/design/competitive-alignment.md), [indexing alignment](../server/docs/design/indexing-alignment.md) | Proposed comparisons and prioritized improvements |
| [Cluster qualification plan](../server/docs/design/cluster-qualification-plan.md) | The plan for deferred cluster qualification |
| [v1.4 baseline](../server/docs/design/v14-baseline.md), [compatibility receipts](../server/docs/design/compat-local-receipts.md), [Phase 3 inventory](../server/docs/design/phase3-inventory.md), [workstation handoff](../server/docs/design/handoff-128.md) | Working records of the 1.5 delivery |
| [Lessons from downstream use](../server/docs/design/lessons-from-vcp.md) | The engineering recommendations of September 2026 |
| [Implementation plan from the lessons](../server/docs/design/lessons-from-vcp-impl.md) | The slices P01 to P16 that became Server 1.3 |
| [Governance baseline](../server/docs/design/governance-baseline.md) | Injectable store dependencies and baseline measurements |

## Companion products

Matrix and Lens are separate products with their own images and documentation, kept in this
repository. The links below open the current source. For the exact source of a published image,
follow the revision in its release record.

| Document | What it is |
|---|---|
| [Matrix documentation](../matrix/docs/README.md) | The index for Matrix: structured evidence from databases and file exports |
| [Matrix local folder source](../matrix/docs/adapters/local-folder.md) | New in Matrix 1.5.2: documents from a local or mounted folder |
| [Matrix query documents](../matrix/docs/guides/query-documents.md) | New in Matrix 1.5.2: dated, point-in-time documents built from reviewed SQL, DynamoDB and Cosmos queries |
| [Lens README](../lens/README.md) | The self-hosted embedding and reranking endpoint, with CPU and `-cuda` image tags |
| [Lens documentation](../lens/docs/README.md) | The index for Lens: design, guides and operations |
| [Demo documentation](../demo/docs/README.md) | The index for the example applications and datasets |
| [Evidence hierarchy](../server/docs/guides/evidence-hierarchy.md), [Lens guide](../server/docs/guides/lens.md) | The Server's side of each integration, in this repository |
| [Integration pilot](lab/integration/README.md) | All three running together on one machine, in this repository |

## History

| Document | What it is |
|---|---|
| [HISTORY.md](HISTORY.md) | Current state and the history of releases and significant efforts |
| [monorepo.md](monorepo.md) | Where each component was imported from, and what still runs from its original repository |
| [Pull-request history](../server/docs/history/README.md) | The merged history through #46 with diagrams, and its [outline](../server/docs/history/outline.md) |

## For AI agents

| Document | What it is |
|---|---|
| [ai/README.md](ai/README.md) | The index of the agent documentation |
| [llms.txt](../llms.txt) | The pointer at the repository root |
| [AGENTS.md](../AGENTS.md) | Rules for agents that change this repository |

## How this documentation is checked

`scripts/docs_linkcheck.py` checks that every relative link in the root Markdown files and under
`docs/` resolves, and that every page under `docs/` is listed from an index. The Server's
`docs_coverage` tests check every relative link under `server/docs/` and that the REST and error
references cover what the Server serves. Both run in CI.
