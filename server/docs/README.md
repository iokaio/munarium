# munarium-server documentation

See the [telemetry profile](../../docs/reference/telemetry-profile.md) for current log, metric and request ID coverage.
The [log event catalog](log-events.md) lists alert codes and operator actions.

Choose a starting point for your role:

- **Evaluating the product:** [repository overview](../../README.md),
  [current capabilities](../README.md#what-is-built-and-what-is-not) and
  [support](../../SUPPORT.md).
- **Building an application:** [getting started](guides/getting-started.md),
  [client libraries](../../clients/README.md) and [API reference](api/rest.md).
- **Operating a service:** [container setup](../CONTAINER.md),
  [deployment](ops/deployment-runbook.md) and [backup/restore](ops/backup-restore.md).
- **Planning capacity:** [the four scaling levels](scaling/README.md), what each
  runs on and what is tested.

For the published Server image, follow the [installation guide](guides/getting-started.md). The
[1.3 release guide](guides/server-1.3.md) records release qualification and upgrade steps. The isolated Ollama evaluation
retains its pinned 1.1.1 stack. Dated examples and measurements in the
developer guide retain their original context; consult the current configuration
and API references when applying them to a new deployment.

## Design and record

| Document | What it is |
|---|---|
| [platform-stage1.md](reference/platform-stage1.md) | Experimental platform event/replay storage, persistence checks and privileged adapter boundary |
| [platform-stage2.md](reference/platform-stage2.md) | Experimental action/activation archives and events, exact acknowledgements and bounded recovery admission |
| [governance-baseline.md](design/governance-baseline.md) | Injectable memory-store dependencies and separate governance, snapshot, serialization and growing-write measurements |
| [architecture.md](concepts/architecture.md) | The architecture of what ships: layers, crate boundaries, the data and retrieval tiers, shapes and runbooks, the deployment shapes, and the design targets the code does not yet reach. Read this before making structural decisions |
| [security-posture.md](security-posture.md) | Why the API-management layer is the security boundary; the uid contract, capability JWTs, and credential posture |
| [authority-audit.md](security/authority-audit.md) | Authority construction, transport checks, retained contexts and effect-denial coverage |
| [Compliance readiness](security/compliance-readiness.md) | Candidate control topics, repository evidence and operating receipts to collect |
| [model-evidence.md](concepts/model-evidence.md) | Model-only evidence envelopes, citation validation and adversarial boundary fixtures |
| [Citation locators](reference/citation-locators.md) | Precision and gaps for document hits, answer references, session citations and sealed evidence |
| [Settings reference](reference/settings.md) | Generated Server environment settings with types, defaults, secret handling and restart requirements |
| [wire-compatibility.md](reference/wire-compatibility.md) | Integer carriers and store limits, unknown-field/presence policy, SDK boundaries and P11 compatibility evidence |
| [panic-boundaries.md](panic-boundaries.md) | The production panic policy: the enforced lints and their two exemptions, lock-poisoning decisions, and the P15 inventory of fixed sites and silent defaults |
| [embedded-support.md](embedded-support.md) | Which crates are supported Rust libraries (D5): the embedded datastore's declared surface, feature sets, minimum compiler and how its isolated consumer qualifies them; every other crate is internal |
| [lessons-from-vcp.md](design/lessons-from-vcp.md) | Public engineering recommendations prompted by downstream use, grounded in Server sources and mapped to the implementation plan |
| [lessons-from-vcp-impl.md](design/lessons-from-vcp-impl.md) | Proposed Server improvements from the VCP lessons: source analysis, implementation slices, compatibility constraints, regression coverage, and rollout criteria |
| [v1.5 ClearView implementation plan](design/README.md) | v1.4 compatibility, delivery phases and release gates for Server, Matrix, Lens and MCP. [Decision register](design/README.md#decision-register) · [Open items](design/README.md#open-items) · [Qualification environments](design/README.md#qualification-environments) |
| [Competitive alignment](design/competitive-alignment.md) | Proposed comparison with the comparable analyst platform, Server/Matrix evidence, integration ownership and the superseded Matrix submodule decision |
| [Indexing alignment](design/indexing-alignment.md) | Proposed AIRK/Server indexing comparison, existing ClearView work, and prioritized speed and accuracy improvements with acceptance gates |
| [1.5.3 console review (input to the 1.6.0 plan)](design/console-ui-1.5.4/README.md) | Screenshots of every `/admin` page in the 1.5.3 image, observed defects and UX problems, operator tasks with no UI, and the candidate improvements that feed the 1.6.0 plan |
| [1.6 console browser captures](design/server-ui-1.6/README.md) | Desktop and phone screenshots from the local browser tier |
| [Unified console 1.6.0 plan](design/unified-console-1.6.0/README.md) | Proposed plan to make the Server console the single operator UI for Server, Matrix and Lens: navigation, [page specifications](design/unified-console-1.6.0/pages.md), [settings](design/unified-console-1.6.0/settings.md), [Matrix and Lens integration, sign-in and security](design/unified-console-1.6.0/integration.md), and the [work breakdown, tests and release plan](design/unified-console-1.6.0/work-breakdown.md) |
| [Console proxy sign-on](design/console-proxy-sign-on.md) | 1.6.0 sign-on for the unified console through an authenticating OIDC proxy, with verified tokens, explicit identity mapping, operator identity passed to Matrix, and break-glass token sign-in |
| [Code Mode decision record](design/code-mode-decision.md) | Accepted 1.7.0 decision record (CM1): the exception for agent-written code in `compute_evidence`, scope, five controls, `evidence` tool set, `derived` result contract, open decisions and withdrawal conditions |
| [Evidence row pages in Server 1.7.0](design/evidence-pages-1.7.0.md) | UX11 decision, CSV values, compatible page limits and verification |
| [MCP tool sets: the shared semantics](design/mcp-tool-sets-decision.md) | Accepted 1.7.0 decision record (C1): the `mcp_sets` claim, set names, routes, refusals, order of checks, seven-tool limit, versions, token issue, file mode and export, and the four choices the maintainer decided |
| [history/](history/README.md) | Dated pull-request history, editable diagrams, and separately labeled open follow-up work |

## API reference

| Document | What it is |
|---|---|
| [Capability report](api/capabilities.md) | Tenant-scoped observations, capability catalogue and continuity |
| [api/rest.md](api/rest.md) | The human REST guide: auth, uid, idempotency, route map |
| [api/grpc.md](api/grpc.md) | gRPC connections, metadata, plane parity, and honest transport gaps |
| [Console actions report](api/rest.md#console-actions-report) | Tenant-scoped operator action history, filters and pagination |
| [api/errors.md](api/errors.md) | The problem-slug registry: slug ↔ HTTP status ↔ gRPC code |
| [api/openapi.json](api/openapi.json) | [Generated from Server routes](guides/validation.md#regenerate-the-server-api-files), CI drift-checked — never hand-edit |
| [route-index.py](route-index.py) | **Generator** (2026-09-02) for the developers guide's Appendix F route index from `api/openapi.json`; the server crate's `docs_coverage` tests fail `cargo test` when that appendix, `api/rest.md` or `api/errors.md` fall behind the served routes and slugs |
| [api/grpc-reference.md](api/grpc-reference.md) | [Generated from proto descriptors](guides/validation.md#regenerate-the-server-api-files), CI drift-checked — never hand-edit |

## Scaling

| Document | What it is |
|---|---|
| [scaling/README.md](scaling/README.md) | The four scaling levels of Server 1.7, small to extra large: what each runs on, where it ends, the work and its state, and how a level is proved |
| [scaling/sizing.md](scaling/sizing.md) | The calculations behind the machines of each level: search indexes, the load on the primary, Code Mode workers, Lens and storage |
| [scaling/moving.md](scaling/moving.md) | Daily growth, what may be deleted, the backup rule, and moving an installation from one level to the next |
| [scaling/tests.md](scaling/tests.md) | What a level test contains, what the runner does of it today, where it can run, and its estimated machines and hours |

## Guides

| Document | What it is |
|---|---|
| [guides/releasing.md](guides/releasing.md) | Maintainer rehearsal, image certification, approvals, promotion and manual publication steps |
| [guides/update-1.6-to-1.7.md](guides/update-1.6-to-1.7.md) | Update existing data from 1.6.0 at each scaling level: order, times, locks and ways back |
| [guides/server-1.7.md](guides/server-1.7.md) | Plan the upgrade from 1.6, allow for blocked reads and writes, and restore 1.6 if needed |
| [guides/server-1.6.md](guides/server-1.6.md) | Upgrade from 1.5, configure transport, migrate databases, and plan rollback |
| [guides/server-1.5.md](guides/server-1.5.md) | Server 1.5 changes, published 1.5.1 through 1.5.3, migrations through 0092, upgrade and rollback by backup restore |
| [guides/server-1.4.md](guides/server-1.4.md) | Published 1.4.0 (2026-10-09): Haiku 5.5, Governance Platform changes, upgrade, testing, CI and release/deployment checklist |
| [guides/collection-vocabularies.md](guides/collection-vocabularies.md) | Versioned vocabulary generation, scoped search, collection queries, publication governance, checked answers, original-file authorization and upgrade/rollback |
| [guides/getting-started.md](guides/getting-started.md) | From the published Docker image to a persistent corpus application: authenticated writes, shapes, runbooks, ingestion, index approval and evidence retrieval, with optional model completion |
| [guides/certified-answers.md](guides/certified-answers.md) | Review, reuse and withdraw answers to recurring questions |
| [guides/review-queue.md](guides/review-queue.md) | Take, release, decide and reopen items in the shared review queue |
| [guides/console.md](guides/console.md) | Diagnose problems in Overview and Needs attention, operate Server, Matrix, and inference endpoints, review collection changes and capability grants, and author Matrix assets |
| [guides/console-oidc.md](guides/console-oidc.md) | Configure direct browser sign-in, switch to or from the proxy, and recover emergency access |
| [guides/console-proxy-sign-on.md](guides/console-proxy-sign-on.md) | Deploy browser proxy sign-on, configure session recovery after revocation, map operators, and configure upstream TLS or break-glass access |
| [guides/transport-security.md](guides/transport-security.md) | Configure verified TLS on listeners, upstream hops, and clients, and understand the explicit plaintext exception |
| [guides/managing-key-and-secrets.md](guides/managing-key-and-secrets.md) | Supported AI providers, environment and Docker file secrets, provider verification, rotation and revocation, PostgreSQL passwords, API tokens and capability signing keys |
| [guides/datastore.md](guides/datastore.md) | Complete Datastore configuration, Docker storage setup, artifact builds and verification, promotion, serving rollout, fleet gates, testing, rollback and links to the existing references |
| [guides/replica-reads.md](guides/replica-reads.md) | Optional fact reads and word search on a physical PostgreSQL standby, replay checks and primary fallback |
| [guides/measuring-performance.md](guides/measuring-performance.md) | Metrics and persisted performance records, repeatable benchmarks, large ingest/index workloads, retrieval and AI query scaling, bottleneck diagnosis and engineering opportunities |
| [guides/console-evaluations.md](guides/console-evaluations.md) | Run a fixed question set in the console, read its result, and where its expected answers are stored |
| [guides/evaluation-cli.md](guides/evaluation-cli.md) | Evaluate a collection with mmctl, resume an interrupted run and collect expert grades |
| [guides/frozen-evaluation.md](guides/frozen-evaluation.md) | Frozen manifests, immutable outcomes and grading receipts, scripted offline pilot, non-blocking latency reports and the I3 retrieval-quality runner |
| [guides/validation.md](guides/validation.md) | Selected validation profiles, truthful exits and source receipts, owned test resources, and JSON persistence feature qualification |
| [guides/server-1.3.md](guides/server-1.3.md) | Server 1.3 changes since the 1.2.1 image, compatibility, migrations, activation/rollback and build/release checklist |
| [guides/release-notes-1.3.0.md](guides/release-notes-1.3.0.md) | Detailed Server 1.3.0 release notes: all 42 PRs since 1.2.1, feature improvements, new APIs, upgrade actions and qualification limits |
| [guides/dev-guide.md](guides/dev-guide.md) | Developing Server itself and building corpus applications: setup, test tiers, crate map, recipes, CI and measured application patterns. Includes historical v0.1.2 transcripts; the opening version note identifies the current setup references |
| [guides/loading-corpora.md](guides/loading-corpora.md) | Getting documents in: filename-as-identity, which sample corpora are public datasets and which are not, the upload-prefix convention, extraction expectations |
| [guides/creating-a-lab.md](guides/creating-a-lab.md) | A tutorial without code examples for designing a corpus laboratory: independent answer keys, baseline and candidate shapes/runbooks, controlled experiments, failure diagnosis, acceptance and continued improvement |
| [../../docs/lab/README.md](../../docs/lab/README.md) | **Build your own AI memory governance lab**: the runnable companion to creating-a-lab.md. A disposable Server, a corpus slice, shape and runbook, an answer key held by a grader script, and the ledger's handling of a planted contradiction, with a worked example |
| [guides/retrieval-sizing.md](guides/retrieval-sizing.md) | Sizing the search over those documents (2026-08-30): why the engine defaults are a compatibility floor and not a recommendation, the topK / candidateN / contextCharBudget / maxTokens arithmetic to do before writing a `retrieval:` block, which of history-revolution's knobs are corpus-specific and must not be copied, and why a capable model's refusal is a retrieval measurement rather than a prompt bug |
| [guides/source-stores.md](guides/source-stores.md) | Where document bytes live: Azure Blob / S3 / GCS / file / pg / mem, per-backend setup and credentials |
| [guides/ollama.md](guides/ollama.md) | Local Ollama chat and embeddings, Docker Desktop setup, model routing, credential-free endpoints and integration checks |
| [guides/lens.md](guides/lens.md) | Semantic search with Lens: deployment, indexing, shadow comparison, enrollment, security and rollback |
| [Matrix, Server and Lens pilot](../../docs/lab/integration/README.md) | Disposable local materialization and retrieval comparison, with a recorded run and limitations |
| [guides/multi-collection.md](guides/multi-collection.md) | Attribute statements and compare verified quotations across collections, in a runbook turn or a single question |
| [guides/statement-support.md](guides/statement-support.md) | Configure and read a runbook turn’s sentence-level support check |
| [guides/inference-endpoints.md](guides/inference-endpoints.md) | Semantic indexing and reranking through an endpoint such as Munarium Lens, including [endpoint status and bindings in the operator console](guides/inference-endpoints.md#inference-in-the-operator-console), probes, enrollment, and rollback |
| [tokenbudgets.md](tokenbudgets.md) | **Token budgets (2026-09-02)**: the eight per-call `max_tokens` ceilings, their built-ins, the `MUNARIUM_MAX_TOKENS_*` environment, runbook precedence, and `GET`/`POST /v1/max-tokens` (whole-object replace, no partial update) with the client calls |
| [guides/document-intelligence.md](guides/document-intelligence.md) | The paid OCR escalation: why it is off by default, and how to turn it on deliberately; also the opt-in isolated PDF extraction profile |
| [design/artifact-damage.md](design/artifact-damage.md) | Proposed verifier identities, storage pins and durable damage findings; local isolation, fleet blocks, the release fence and verified repair clearance (R10, ART1, ART2) |
| [design/pdf-isolation-measurements.md](design/pdf-isolation-measurements.md) | Isolated PDF extraction measurements and the [frozen B4 production defaults](design/pdf-isolation-measurements.md#production-limits-frozen-on-21-november-2026) |
| [guides/evidence-hierarchy.md](guides/evidence-hierarchy.md) | Research profiles, evidence layers and typed assertions (S-3.x, 2026-08-28): how a turn reads documents, a governed Matrix table and pinned ledger facts in declared trust order; what each kind of evidence may be used for; and why a turn naming no profile is byte-identical to the one that ran before |
| [guides/platform-features.md](guides/platform-features.md) | The platform walkthrough: uid, capability tokens, collections, runbook v2, sessions, reports |
| [guides/monetary-accounting.md](guides/monetary-accounting.md) | Optional P14 monetary reports: immutable tariffs, durable attempts, coverage and reconciliation |

## Operations

| Document | What it is |
|---|---|
| [ops/mmctl.md](ops/mmctl.md) | The `mmctl` CLI: runbook apply/list/info/validate, token issuance |
| [ops/search-servers.md](ops/search-servers.md) | Separate Servers that hold the search indexes: settings, certificates, start, failures and the way back |
| [ops/index-deletion-runbook.md](ops/index-deletion-runbook.md) | DBA-only physical deletion of a collection's data — partitions **and** the object-store bytes |
| [ops/retention-inventory.md](ops/retention-inventory.md) | Declared retention by schema and artifact, removal modes, derived content and tested limits |
| [ops/source-retention.md](ops/source-retention.md) | Explicit source denial, bounded original cleanup, holds and restore replay |
| [ops/command-recovery.md](ops/command-recovery.md) | Guarded command activation, unresolved outcomes and compatible rollback |
| [ops/mcp.md](ops/mcp.md) | The opt-in MCP endpoint (ClearView): enabling it, authority, generation policy, operation keys, console and rollback |
| [ops/code-mode.md](ops/code-mode.md) | Install the optional worker, enable a tenant, check credentials, understand limits and troubleshoot `compute_evidence` |
| [ops/mcp-client-qualification.md](ops/mcp-client-qualification.md) | Procedure for the pending real-client MCP transcripts (A3-T2, A3-T3) |
| [ops/clustering.md](ops/clustering.md) | Running N instances on one PostgreSQL (2026-08-17): shared-vs-per-instance inventory, pool math, rolling restarts, orphaned-run diagnosis, partition-overflow recovery |
| [ops/connection-pooler.md](ops/connection-pooler.md) | Connect many Servers to one database through PgBouncer in transaction mode |
| [ops/deployment-runbook.md](ops/deployment-runbook.md) | Deploying with what ships: gate → build and push the image → install or upgrade the Helm chart (or the example AKS module) → verify the rollout, not the hostname → roll back → backups |
| [ops/artifact-damage.md](ops/artifact-damage.md) | Opt-in durable artifact damage: enabling it, reading a fleet block, preauthorizing a repair workflow and rolling back safely |
| [ops/quotas.md](ops/quotas.md) | Set tenant and application quotas and read shared use |
| [ops/admission.md](ops/admission.md) | Admission by work class: the per-plane ceiling, the opt-in control reserve and heavy bound, the route allowlist and the admission metrics |
| [ops/troubleshooting.md](ops/troubleshooting.md) | Startup and request failures, operator diagnostics, and [effective configuration in the Settings page](ops/troubleshooting.md#check-effective-configuration) |
| [ops/audit-export.md](ops/audit-export.md) | Send audit metadata over HTTPS or OTLP and check received batches |
| [ops/backup-restore.md](ops/backup-restore.md) | What a database restore covers and does not, and the point-in-time restore procedure for a managed PostgreSQL or a CNPG cell — drill it in your own environment before you need it |

Deployment documentation lives with the deployment code:
[../deploy/ollama/README.md](../deploy/ollama/README.md) (isolated local Ollama evaluation),
[../deploy/helm/munarium/README.md](../deploy/helm/munarium/README.md) (the chart) and
[../deploy/terraform/example-aks/README.md](../deploy/terraform/example-aks/README.md) (an illustrative AKS module that consumes it).
