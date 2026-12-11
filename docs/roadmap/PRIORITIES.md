<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Priorities and build sequence

Nothing on this page is decided. Priorities and the sequence are judgments,
based on enterprise value, dependencies, risk reduction and source effort sizes.
Accepted decisions recorded on the source pages remain in force.

Start with these five pairs. They remove shared editing bottlenecks and establish
evidence before larger features:

| Step | Lane A | Lane B | Why first |
|---|---|---|---|
| 1 | Typed Server settings | Temporary Matrix workspace exclusions | Establish configuration boundaries and stop compiling unregistered connectors by default; retain explicit tests. |
| 2 | Server subsystem lifecycle | Matrix shared identity | Separate ownership before adding startup code and source credentials. |
| 3 | Server library entry point | Benchmark corpus and grader | Make features reusable and establish an independent quality measure. |
| 4 | Server store boundaries | Matrix shared transport | Keep persistence and HTTP client policy out of central handlers. |
| 5 | Console extraction and templates | Matrix factories and typed connections | Give later UI and connectors stable extension points. |

## How to read this page

A **feature** occupies one lane: a work unit or a small bundle of closely related
units from one page. Its cell names every included unit ID. Complete prerequisites
inside a bundle in the stated order. Multiple adapters or packs inside a source
unit are built one at a time.

There are **at most two active features**, lane A and lane B. Complete the active
lanes before starting the next ready step. If a gate is closed, defer that lane
and its dependents and take the next independent work. Never add a third active
feature. A pair's last column explains its separation using
[Where 1.7 features live](architecture.md#where-17-features-live); keep shared
scaffolding with the named owner.

"Needs" uses **step plus lane**, such as **34B**, even for single-lane steps.
It refers only to that feature, never to its partner. Cells list direct
prerequisites; their ancestors are implicit. They include source dependencies
and conservative ordering chosen here. For example, qualifying tool sets and
stabilizing answer shapes before framework packages reduces likely rework;
the source does not make all those edges mandatory.

**D** marks an open decision or required decision-record preparation.
**E** marks an external dependency, such as an approved environment, resource
budget or published release. An accepted semantic decision may still need a
record/export before consumer code; it is not reopened by D. "Optional" means
select only for the stated need or evidence. No lane here authorizes a paid run,
publication or deployment.

S, M and L retain source estimates, not dates or interchangeable time units.
Bundles show their component estimates. "Not sized" means no estimate is given;
"Unnumbered" means the source has no work-unit ID for that proposal.

Terms used below: business intelligence (**BI**); Model Context Protocol (**MCP**);
OpenID Connect (**OIDC**, user sign-in); Container Storage Interface (**CSI**, used
for secret mounts); Web Content Accessibility Guidelines (**WCAG**);
high availability/disaster recovery (**HA/DR**); Agent2Agent (**A2A**, an agent
interoperability protocol); and Federal Information Processing Standards
(**FIPS**, here the cryptographic validation standard). An application programming
interface (**API**) is consumed by a software development kit (**SDK**) or
command-line interface (**CLI**). Transport Layer Security (**TLS**) protects
connections. A Helm chart is a Kubernetes deployment package.

This is a snapshot of all 28 roadmap pages at Server `dd60da0`.
Matrix connector coverage was also inspected at
[`6c8468c50235b74212408c44ecb193dc8b8a7e1d`](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/document-sources.md#connector-coverage),
the roadmap's pinned revision. This plan is not evidence of new connector or
production qualification.

## Categories

Priorities describe value and urgency; dependencies determine when a feature
can actually start. P4 is the conditional tail within any category.

| Category | Priority | Roadmap items and reason |
|---|---|---|
| Foundations and refactors | P1 | [Architecture](architecture.md), [maintenance](maintenance.md) and [telemetry](telemetry.md). Stable boundaries, contracts and measurements reduce rework across the plan. |
| Trust and administration | P1 | [Identity](identity.md), [data protection](data-protection.md), [compliance](compliance.md), [administration](administration.md) and [lifecycle](lifecycle.md). These determine whether enterprise access, review and retention requirements can be met. |
| Answers and user experience | P1 | [Core](core.md), [user experience](askthefilesux.md), [content](content.md) and [console help](console.md). Supported answers, usable citations and review make the product useful; uncommon content types can follow. |
| Adoption and proof | P1 | [Onboarding](onboarding.md), [quality](quality.md) and [solution packs](solutions.md). A reproducible trial and evaluation precede claims of value; full packs wait for their templates. |
| Data and integrations | P2 | [Connectors](connectors.md), [integrations](integrations.md), [model access](models.md) and [reporting](reporting.md). Prioritize existing document connectors and governed access, then broader systems and BI packaging. |
| Scale and operations | P2 | [Scaling](scaling.md), [operations](operations.md), [deployment](deployment.md), [usage](usage.md), [alternative databases](alt-db.md) and [Lens runtime choice](onnx-v-candle.md). Measure first; add complexity only where capacity or deployment requirements justify it. |
| Automation and learning | P3 | [Agents](agentic.md) and [learning](learning.md). Build on identity, review, budgets and evaluation; higher autonomy and model tuning belong after those controls. |


The [README](README.md) says the trust/administration, scale/operations and
lifecycle pages hold the thirty enterprise-readiness items accepted on
9 December 2026. That status is preserved; it does not settle every implementation
choice or authorize qualification environments.

The README's enterprise-value grouping explains buyer value, but boundaries
must precede the features that need them. This sequence follows architecture's
[order relative to refactors](architecture.md#order-relative-to-the-refactors).
Against its [suggested order](architecture.md#suggested-order), it keeps the
temporary Matrix workspace exclusion and Lens limit/readiness fixes early,
starts identity in the second pair, and waits for permissions before connector
registration. Execution-slot changes wait for measurements. Support policy,
legal holds, answer support and metadata filters precede broad integration work.

## Milestone overview

These are suggested release slices, not accepted release commitments. A **Core
1.7 cutline** follows milestone 4 for the selected deployment and supported
surfaces. Optional models, clients, connectors and hardware in those milestones
remain individually selectable. An unavailable gate excludes its dependent
capability from the release claim; it never counts as a passed exit check.
Milestones 5–6 extend that base; 7–8 require a separate demand or evidence trigger.

| Milestone | Steps | Primary goal | Shippable outcome / exit check | Suggested tier |
|---|---|---|---|---|
| 1. Foundations, measurements and early safeguards | 1–22 | Stable boundaries and an evidence baseline | Contract fixtures, baseline retrieval, hold enforcement and no-content telemetry checks pass. | Core 1.7 |
| 2. Governed access and usable core answers | 23–48 | Enterprise access, bounded clients and reviewed answers | Credential revocation, source permissions, quotas and certified-answer invalidation pass; each claimed connector has its own receipt. | Core 1.7 |
| 3. Onboarding, content and evidence of value | 49–65 | A complete trial-to-reviewed-answer path | Trial, configuration export, source citations, review and customer evaluation work together; optional clients/content have separate acceptance. | Core 1.7 |
| 4. Measured scale and operational readiness | 66–93 | A bounded, operable deployment | Capacity, upgrade and recovery evidence matches the selected deployment; unmet environment gates remain explicit release exclusions. | Core 1.7 |
| 5. Governed reporting and structured business sources | 94–100 | Reviewed datasets and explainable reports | Report numbers, exported datasets and BI clients retain scope, provenance and approved publication. | Extended 1.7 |
| 6. Managed agents and feedback loops | 101–122 | Evaluated, budgeted automation with review | Dry runs, approvals, limits, internal outputs and template evaluations pass before packs claim supported behavior. | Extended 1.7 |
| 7. Conditional runtime and database choices | 123–129 | Qualify only a selected alternative | Frozen conformance and quality comparisons justify each selected backend/runtime; an unselected lane does not block its partner. | Conditional |
| 8. Conditional ecosystem and regulated deployments | 130–135 | Meet a named adopter or deployment requirement | Connector permissions, privacy and deployment qualification are evidenced separately; no publication or paid run is authorized by this plan. | Conditional |

## Build sequence

The linked source owns each feature's scope and acceptance criteria. Unit IDs
are assigned exactly once in these tables; the coverage index is only a lookup.
Architecture item numbers are distinct from work-unit IDs.

Overlapping proposals have one implementation owner:

- Console extraction covers Server items 1 and 9; later feature extraction
  finishes the remaining crates.
- Matrix item 6 has two explicit stages: temporary default-workspace exclusion,
  then qualified registration and restoration. Explicit connector tests remain.
- Lens item 6 owns stage limits and readiness failures early. Its execution-slot
  item 4 integrates those controls later; batching is separate.
- Capacity work includes the operations sizing method and initial baseline.
  Later scale changes rerun affected scenarios as acceptance work.
- Core indexes precede retrieval/cache integration. Chart resource controls
  precede autoscaling. Signing is workflow wiring applied to every chart revision;
  offline packaging waits for finished controls, drain behavior and upgrade hooks.
- Scoped Matrix journal reads are new work distinct from Server operator tools.
  Their contract and scoped authorization must exist before source-steward evaluation.

### 1. Foundations, measurements and early safeguards

#### 1a. Boundaries and contracts

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 1 | [Typed Server settings and role enum](architecture.md#5-settings-are-strings-read-anywhere)<br>Unnumbered · S to M | None new | [Temporarily exclude unregistered Graph/Drive/Box crates from default workspace members (Matrix item 6)](architecture.md#6-three-connectors-are-built-and-tested-but-not-shipped)<br>Unnumbered · S<br>**Keep explicit connector tests; restore default membership when registered** | None new | Server configuration and Matrix workspace membership. |
| 2 | [Server subsystem lifecycle and narrow handles](architecture.md#3-appstate-holds-everything-and-startup-is-two-very-long-functions)<br>Unnumbered · M | 1A | [Matrix shared identity resolver](architecture.md#1-no-shared-cloud-identity-layer-and-identity-is-per-process)<br>Unnumbered · L | None new | Server subsystem ownership and Matrix credential resolution. |
| 3 | [Server library entry point](architecture.md#1-the-product-lives-in-one-binary-crate)<br>Unnumbered · S | 2A | [Benchmark corpus, answer keys and grader](quality.md#work-units)<br>`QA1` · M<br>**D: benchmark repository and baseline scope** | None new | Server entry point and isolated benchmark data/tooling. |
| 4 | [SQL ratchet, feature store traits and tenant query helper; assess row-level security](architecture.md#2-sql-lives-in-the-http-crate-and-memory-and-postgresql-modes-fork-everywhere)<br>Unnumbered · S then M to L | 3A | [Matrix shared HTTP transport](architecture.md#2-no-shared-http-transport-for-adapters)<br>Unnumbered · M | 2B | Server persistence and Matrix HTTP clients. |
| 5 | [Extract console and adopt templates (Server items 1 and 9)](architecture.md#9-the-console-is-html-strings-inside-the-server-binary)<br>Unnumbered · L | 4A | [Matrix factory registry and typed connections (Matrix items 3–4)](architecture.md#3-adapter-kinds-are-a-closed-list-hard-coded-in-the-server)<br>Unnumbered · M + M<br>[Typed Matrix connections](architecture.md#4-connection-settings-are-an-untyped-map)<br>**Non-exhaustive enums wait for the next major adapter interface.** | 4B | Server console and Matrix factories. |
| 6 | [Extract MCP feature crate (Server item 1)](architecture.md#1-the-product-lives-in-one-binary-crate)<br>Unnumbered · part of L crate split | 5A | [Lens/Server golden wire fixtures (Lens item 1)](architecture.md#1-the-wire-profile-has-no-machine-checked-contract)<br>Unnumbered · M | None new | MCP crate and Lens wire fixtures; reserve provider fixture edits for B. |
| 7 | [Extract inference, evidence, sessions and runbooks (rest of Server item 1)](architecture.md#1-the-product-lives-in-one-binary-crate)<br>Unnumbered · rest of L crate split | 6A | [Generic Matrix connector state and provenance](architecture.md#5-a-new-connector-needs-server-modules-and-a-migration)<br>Unnumbered · M | 5B | Server feature crates and Matrix connector state. |
| 8 | [One API regeneration command, typed SDK models, canonical gRPC and CLI client (Server item 4)](architecture.md#4-one-endpoint-change-touches-about-24-files-across-three-api-surfaces)<br>Unnumbered · S + M + S + S<br>**D: compatibility decision before freezing older gRPC methods** | 7A | [Lens API, pipeline, loading and transport split (Lens item 2)](architecture.md#2-librs-does-everything)<br>Unnumbered · M | 6B | Server API generation and Lens internals; freeze wire fixtures first. |
| 9 | [Move Server tests by feature and share store fixtures](architecture.md#8-tests-are-compiled-into-the-binary-and-named-after-tickets)<br>Unnumbered · M | 7A | [Lens image-builder checks and multi-target Dockerfile (Lens item 5)](architecture.md#5-pull-requests-never-build-the-images)<br>Unnumbered · S to M | None new | Server tests and Lens container builds. |
| 10 | [Repair crate layering and retrieval abstraction (Server item 6)](architecture.md#6-crate-dependencies-do-not-match-the-documented-layering)<br>Unnumbered · S | 4A | [Split Matrix routes by resource](architecture.md#9-restrs-holds-every-route)<br>Unnumbered · S to M | 5B | Server retrieval boundaries and Matrix routes. |
| 11 | [Matrix pin loading and audited CI baseline structure (Server item 7)](architecture.md#7-repinning-matrix-requires-a-governed-ci-baseline-edit)<br>Unnumbered · S to M | None new | [Lens model catalog and loaders (Lens item 3)](architecture.md#3-the-model-family-is-wired-in)<br>Unnumbered · M | 8B | Server pin tooling and Lens model loading. |
| 12 | [One version source per repository and suite compatibility checks](architecture.md#problems-shared-by-all-three)<br>Unnumbered · S per repository | 9B, 11A | — | — | Single lane: avoid shared edits or wait for prerequisites. |

#### 1b. Early safeguards and telemetry

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 13 | [Token verifier library update and typed time claims](maintenance.md#token-validation-library-update)<br>Unnumbered · S | 12A | [Support/version policy and edition boundary records](lifecycle.md#support-and-version-policy)<br>Unnumbered · S + S<br>[Edition boundary](lifecycle.md#edition-and-licensing-boundary)<br>**D: maintainer/business decisions** | 12A | Verifier code and policy records; policy does not edit token contracts. |
| 14 | [Telemetry profile and conformance tests](telemetry.md#work-units)<br>`T1` · S | None new | [Baseline retrieval comparison](quality.md#work-units)<br>`QA2` · S | 3B | Telemetry contract and isolated retrieval comparison. |
| 15 | [Common logs, aliases and event catalogs](telemetry.md#work-units)<br>`T3` · S | 1A, 5B, 14A | [Lens logs, ops listener and metrics](telemetry.md#work-units)<br>`T2` · M | 8B, 14A | Server/Matrix logging and Lens logging; use the agreed profile. |
| 16 | [Residency labels and tenant/collection/source legal holds](data-protection.md#data-residency-legal-hold-and-erasure)<br>Unnumbered · S + M | 7A | [Lens per-stage limits and retained readiness failure categories (Lens item 6)](architecture.md#6-limits-and-load-failures-are-coarse)<br>Unnumbered · S | 15B | Server retention enforcement and Lens readiness. |
| 17 | [Statement support, reranker evaluation first; conditional Lens support stage](core.md#work-units)<br>`C11` · M; optional Lens stage M<br>**Optional extra stage only if frozen results require it** | 3B, 6B, 8A | [Matrix backup and restore guide](operations.md#qualified-high-availability-and-disaster-recovery)<br>Unnumbered · S<br>**Document supported procedure and its verification limits; no paid drill prerequisite** | None new | Answer support and Matrix recovery documentation. |
| 18 | [Metadata retrieval filters](core.md#work-units)<br>`C13` · M | 8A, 10A | [Matrix database test groups, emulator tiers and conformance split](architecture.md#8-ci-runs-database-tests-by-name-and-no-emulator-tiers)<br>Unnumbered · S to M | 10B | Server retrieval filters and Matrix test orchestration. |
| 19 | [Metric conventions and contract counters](telemetry.md#work-units)<br>`T5` · S | 14A | [Trial Compose wrapper, sample content and trial certificates](onboarding.md#work-units)<br>`OB1` · M<br>**D: sample licensing/certificate policy and how to supply the Try a question page without trial-only product code. Use a Compose wrapper, published images and wrapper-level loopback acknowledgement; any console addition must be reusable and follow the extracted console.** | 5A | Metric conventions and a documentation-only Compose trial wrapper. |
| 20 | [Request and trace context across the suite](telemetry.md#work-units)<br>`T4` · M | 15A, 15B | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 21 | [Optional trace export and no-content checks](telemetry.md#work-units)<br>`T6` · M | 20A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 22 | [Dashboards, alerts and telemetry values for current/planned charts](telemetry.md#work-units)<br>`T7` · M | 19A, 21A | [Template format and first ten templates](onboarding.md#work-units)<br>`OB2` · M<br>**D: generic template ownership** | 7A | Operator dashboards/chart values and Server authoring templates. |

### 2. Governed access and usable core answers

#### 2a. Identity, quotas and qualification

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 23 | [Version Matrix contracts, publish console profile and assess generated clients](architecture.md#7-the-contract-version-does-not-move)<br>Unnumbered · M<br>**D: contract version/grace policy; publisher and consumer changes together** | 7B, 8A, 10B, 11A | [Recovery-point and recovery-time targets](operations.md#qualified-high-availability-and-disaster-recovery)<br>Unnumbered · S<br>**D: state targets per deployment design; qualification remains separate** | 13B | Contract publisher/consumer tooling and recovery-target documentation. |
| 24 | [Cloud identity for Server database, stores and models](identity.md#cloud-identity-for-server-deployments)<br>Unnumbered · not sized | 8A | [CUDA distribution license review](lifecycle.md#lens-on-gpus-in-production)<br>Unnumbered · S<br>**D: maintainer license decision** | None new | Server cloud authentication and Lens distribution review. |
| 25 | [Versioned MCP tool catalog, sets, routes and claims](core.md#work-units)<br>`C1` · M<br>**D: record/export shared semantics before consumer code** | 8A | [Per-source Matrix cloud principals: Azure, then AWS and Google Cloud](identity.md#cloud-service-principals-for-matrix-data-sources)<br>Unnumbered · not sized | 5B | Server tool dispatch and Matrix per-source credentials. |
| 26 | [Direct OIDC console sign-in; retain the proxy path](identity.md#direct-sign-in-for-the-console)<br>Unnumbered · M | 5A, 13A | [Lens CPU/GPU Helm chart](deployment.md#lens-helm-chart-and-a-suite-chart)<br>Unnumbered · M<br>**GPU distribution follows license decision** | 9B, 22A, 24B | Server sign-in and Lens Helm packaging. |
| 27 | [Application credential lifecycle, asymmetric signing and revocation](identity.md#application-credential-lifecycle)<br>Unnumbered · M | 13A, 24A | [Object-store versioning and replication guidance](operations.md#qualified-high-availability-and-disaster-recovery)<br>Unnumbered · S | None new | Credential lifecycle and object-store recovery guidance. |
| 28 | [Custom roles and two-person approval](identity.md#custom-roles-and-two-person-approval)<br>Unnumbered · M | 26A, 27A | [Server chart external PostgreSQL mode and required settings](deployment.md#external-database-mode-in-the-charts)<br>Unnumbered · S to M | 24A | Server access rules and chart values/templates; keep application code in A. |
| 29 | [Tenant/application request, ingest and storage quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application)<br>Unnumbered · M | 27A | [Managed PostgreSQL service qualification](alt-db.md#work-units)<br>`DB1` · S each<br>**E: approved service test environment; full multi-cloud deployment designs are not a prerequisite** | 28B | Quota implementation and managed-PostgreSQL qualification; test an isolated frozen build. |
| 30 | [CSI secret mounts and cloud-managed encryption guidance](data-protection.md#external-secret-stores)<br>Unnumbered · S + S<br>[Cloud-managed encryption guidance](data-protection.md#customer-managed-encryption-keys) | 24A, 25B | [Console Tool sets editor and credential preview](core.md#work-units)<br>`C1a` · M | 25A | Deployment guidance and Server tool-set UI. |
| 31 | [Safe live reload of file-based secrets](data-protection.md#external-secret-stores)<br>Unnumbered · M | 16A, 30A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 32 | [Directory provisioning and group-to-role mapping](identity.md#directory-provisioning)<br>Unnumbered · M | 28A | [Matrix analyst set and bounded, filtered listings](core.md#work-units)<br>`C4` · M | 23A | Server directory mapping and Matrix analyst tools; shared identity contract is already fixed. |
| 33 | [Shared source-permission mapping, withdrawal and coverage checks](connectors.md#source-permissions-carried-into-server)<br>Unnumbered · M to L | 23A, 32A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 34 | [Qualify and register Graph, Drive and Box; restore default membership](connectors.md#ship-the-microsoft-graph-google-drive-and-box-connectors)<br>Unnumbered · M<br>**E: approved test tenants for each connector** | 1B, 25B, 33A | [Feedback and proposal records](core.md#work-units)<br>`C5` · S | 8A | Matrix registration/qualification and Server feedback records. |

#### 2b. Reviewed answers and integration contracts

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 35 | [Collection and lineage tool-set policy](core.md#work-units)<br>`C2` · S | 25A | [Suite chart wiring](deployment.md#lens-helm-chart-and-a-suite-chart)<br>Unnumbered · M | 26B, 28B | Server tool-set policy and suite chart composition. |
| 36 | [Shared review queue](core.md#work-units)<br>`C7` · M | 34B | — | — | Server review queue and chart composition. |
| 37 | [Certified answers with evidence invalidation](learning.md#work-units)<br>`LR2` · M<br>**D: exact/normalized matching first; current access still checked** | 17A, 36A | [ServiceNow knowledge and resolved incidents](connectors.md#business-application-connectors)<br>Unnumbered · M<br>**E: qualification environment** | 33A | Server certified answers and Matrix knowledge connector. |
| 38 | [Governed memory set and scoped ledger access](core.md#work-units)<br>`C3` · L | 35A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 39 | [Curation tool set](core.md#work-units)<br>`C6` · M | 34B, 35A | [Salesforce knowledge, cases and opportunities](connectors.md#business-application-connectors)<br>Unnumbered · M<br>**E: qualification environment** | 33A | Server curation and Matrix knowledge connector. |
| 40 | [Audit scope, tool set and answer trace](core.md#work-units)<br>`C8` · M | 25A | [Jira issues and comments](connectors.md#business-application-connectors)<br>Unnumbered · M<br>**E: qualification environment** | 33A | Server audit tools and Matrix issue connector. |
| 41 | [Read-only operator set](core.md#work-units)<br>`C9` · S | 25A | [Zendesk articles and solved tickets](connectors.md#business-application-connectors)<br>Unnumbered · S to M<br>**E: qualification environment** | 33A | Server operator tools and Matrix support connector. |
| 42 | [Qualify every new set on both protocol revisions](core.md#work-units)<br>`C15` · M | 30B, 32B, 38A, 39A, 40A, 41A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 43 | [Durable audit export to security monitoring](compliance.md#audit-export-to-security-monitoring)<br>Unnumbered · M | 14A, 23A | [LangChain, LangGraph and LlamaIndex packages, including memory](integrations.md#work-units)<br>`IN1` · M<br>**D: integration repository** | 13B, 17A, 18A, 29A, 42A | Suite audit producers and external framework packages; consume frozen tool contracts. |
| 44 | [Turn-time Matrix parameters and number checks](core.md#work-units)<br>`C12` · M | 23A | [Other framework packages, including memory](integrations.md#work-units)<br>`IN2` · M | 43B | Server numeric answer checks and external SDK wrappers. |
| 45 | [Fixed prompts and reference resources](core.md#work-units)<br>`C10` · S | 42A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 46 | [Tested OAuth gateway and broker example](integrations.md#work-units)<br>`IN3` · S<br>**Core gateway decision is accepted; do not add an issuer** | 26A, 29A | — | — | Single lane: avoid shared edits or wait for prerequisites. |

#### 2c. Ready client surfaces

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 47 | [Foundry Agent Service tool registration](integrations.md#work-units)<br>`IN5` · S | 42A, 46A | [Optional Microsoft Foundry model provider](models.md#microsoft-foundry-model-access)<br>Unnumbered · not sized<br>**Optional; E: configured endpoint and model budget** | 24A | External tool-registration package and Server model provider. |
| 48 | [Copilot Studio and Microsoft 365 connector](integrations.md#work-units)<br>`IN4` · M | 46A | [Declarative configuration bundles and reviewed mmctl apply](administration.md#configuration-as-code)<br>Unnumbered · M for apply; format not separately sized | 22B, 23A, 28A | External Copilot package and Server configuration bundle tooling. |

### 3. Onboarding, content and evidence of value

#### 3a. A usable answer and onboarding path

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 49 | [Customer evaluation kit](quality.md#work-units)<br>`QA3` · M | 17A | [Power BI semantic-model adapter](reporting.md#work-units)<br>`RP13` · M<br>**D/E: reviewed vendor API and authorized environment** | 7B, 25B | Server evaluation kit and Matrix semantic-model adapter. |
| 50 | [Usage store, rollups and privacy controls; store first, controls before exposure](usage.md#work-units)<br>`UR1`, `UR13` · M + S<br>**D: store location, retention and privacy defaults** | 4A, 14A | [Built-in role-aware console help](console.md#built-in-console-help)<br>Unnumbered · S to M | 5A | Usage persistence and console help content; reserve shared console scaffolding for B. |
| 51 | [Durable stage timings](usage.md#work-units)<br>`UR5` · M | 20A, 50A | [Teams and Slack apps, one package at a time](askthefilesux.md#work-units)<br>`UX8` · M each<br>**D: chat-app scope; links may use authorized source-system evidence without the reference app** | 46A | Server timing records and external chat apps. |
| 52 | [Original documents and page locators](askthefilesux.md#work-units)<br>`UX1` · M | 8A | [Word and Outlook add-ins](askthefilesux.md#work-units)<br>`UX9` · M<br>**No reference-app dependency: use public APIs and the signed-in user's authority** | 46A | Server document viewers and external Office add-ins. |
| 53 | [Answer details and real progress events](askthefilesux.md#work-units)<br>`UX2` · S to M | 51A | [Console shape and runbook editors](onboarding.md#work-units)<br>`OB4` · L | 22B | Question progress endpoints and authoring editor routes; reserve shared console navigation for B. |
| 54 | [Multi-collection answers with conflict reporting](askthefilesux.md#work-units)<br>`UX3` · M | 17A | [Console collection creation and uploads](onboarding.md#work-units)<br>`OB3` · M | 5A | Retrieval/answer logic and console collection/upload routes. |
| 55 | [Immutable shared results, access checks, audit, expiry and update linkage](askthefilesux.md#work-units)<br>`UX10` · M to L<br>**D: changes to existing expiries; retain required 30-day configurable default** | 26A, 27A, 43A | [Multilingual Lens model family](content.md#work-units)<br>`CT1` · M<br>**D: choose first languages and frozen cases** | 11B, 16B | Server immutable sharing and Lens multilingual models. |
| 56 | [Language detection, multilingual answers and vocabularies](content.md#work-units)<br>`CT2` · M<br>**D: supported languages and evaluation coverage** | 8A, 55B | [Munarium Ask, including shared-result review and update chat](askthefilesux.md#work-units)<br>`UX6` · L<br>**D: open app and separate repository** | 29A, 36A, 52A, 53A, 55A | Server language handling and external Ask app; app uses the existing API, then verifies language behavior. |
| 57 | [Document intake review](askthefilesux.md#work-units)<br>`UX4` · M to L | 28A, 36A, 52A | [Embeddable ask, answer and viewer components](askthefilesux.md#work-units)<br>`UX7` · M | 56B | Server intake review and external embeddable components. |
| 58 | [Shape-version changes with shadow rebuild and approved cutover](askthefilesux.md#work-units)<br>`UX5` · M to L | 7A | [Vocabulary learning](learning.md#work-units)<br>`LR3` · M | 36A, 39A | Shape rebuild/cutover and curation vocabulary rules; keep ledger/store helpers owned by A. |
| 59 | [Setup wizard and connector editors](onboarding.md#work-units)<br>`OB5` · M | 34A, 48B, 54B | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 60 | [Tables and forms with cell citations](content.md#work-units)<br>`CT3` · M | 8A | — | — | Single lane: avoid shared edits or wait for prerequisites. |

#### 3b. Additional content and administration

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 61 | [Purview labels mapped to access classes](integrations.md#work-units)<br>`IN7` · M<br>**D: hold back unmapped labels** | 34A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 62 | [Transcript ingestion with speaker/time citations](content.md#work-units)<br>`CT4` · M<br>**D: generated-text marking; opt-in sources** | 33A | — | — | Single lane: extraction and Matrix transcript-source contracts. |
| 63 | [Catalog lineage for Purview, Collibra and Alation](integrations.md#work-units)<br>`IN8` · M | 61A | — | — | Single lane: Matrix/Server lineage and external catalog clients. |
| 64 | [Image descriptions and citations](content.md#work-units)<br>`CT5` · M<br>**D: generated-text marking and configured processing** | 8A | — | — | Server image extraction and benchmark tooling/results; freeze evaluated build, rerun affected cases after A. |
| 65 | [Console accessibility checks/fixes and translation catalogs](lifecycle.md#console-accessibility-and-translation)<br>Unnumbered · M + M<br>**External WCAG review remains separately gated** | 59A | [Event catalog and audited webhook delivery](administration.md#events-and-webhooks)<br>Unnumbered · M | 15A, 27A | Console UI/catalogs and webhook delivery worker; reserve shared routes for A. |

### 4. Measured scale and operational readiness

#### 4a. Measure before scaling

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 66 | [Matrix report intake](usage.md#work-units)<br>`UR2` · S | 50A | — | — | Usage report intake and managed-PostgreSQL conformance runs; use isolated databases and a frozen test build. |
| 67 | [Lens usage figures](usage.md#work-units)<br>`UR3` · S | 15B, 50A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 68 | [Business labels](usage.md#work-units)<br>`UR4` · S | 48B, 50A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 69 | [Capacity measurements, load scenarios and sizing receipts; initial baseline now](scaling.md#work-units)<br>`SC12` · M<br>**D: workloads and objectives; E for any paid baseline** | 3B, 19A, 51A, 67A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 70 | [Replica coordination and shared rate reservations](scaling.md#work-units)<br>`SC1` · M | 7A, 69A | [Matrix bounded workers, admission and source fairness](scaling.md#work-units)<br>`SC6` · M | 10B, 69A | Server replica coordination and Matrix bounded workers. |
| 71 | [Fair background work and quota integration](scaling.md#work-units)<br>`SC5` · M | 29A, 69A | [Lens execution slots and admission alignment (Lens item 4); integrate existing stage limits](scaling.md#work-units)<br>`SC10` · M<br>**Measure defaults; reuse completed limits and logging** | 16B, 69A | Server background scheduling and Lens admission. |
| 72 | [Freshness-checked read routing and connection budgets](scaling.md#work-units)<br>`SC2` · L<br>**D: eligible reads and primary fallback** | 70A | [Matrix connection reuse and bounded connector work](scaling.md#work-units)<br>`SC7` · M | 70B | Server read routing and Matrix connection pooling. |
| 73 | [Approximate semantic index](core.md#work-units)<br>`C14` · L<br>**D: retrieval measurements must justify thresholds** | 18A, 69A | [Resumable Matrix reconciliation](scaling.md#work-units)<br>`SC8` · L | 23A, 72B | Server semantic indexes and Matrix reconciliation. |
| 74 | [Semantic indexes in Datastore mode](core.md#work-units)<br>`C16` · L | 73A | [Qualify the existing ONNX target on cloud and on-premises GPUs](lifecycle.md#lens-on-gpus-in-production)<br>Unnumbered · M<br>**E: GPU environments and paid-resource authority** | 24B, 71B | Server Datastore indexes and Lens target qualification. |
| 75 | [Retrieval tier integration and bounded caches](scaling.md#work-units)<br>`SC4` · L<br>**D: cache scope; reuse completed retrieval work** | 74A | [Qualify larger Lens input limits](core.md#matrix-and-lens)<br>Unnumbered · M<br>**Optional; D: customer workload and frozen quality cases** | 11B, 71B | Server caches/retrieval and Lens larger-input qualification. |
| 76 | [Several Matrix deployments: connection registry and keyed clients](deployment.md#several-matrix-deployments-per-server)<br>Unnumbered · not sized | 23A | [Bounded tensor batching](scaling.md#work-units)<br>`SC11` · M<br>**D/E: measured defaults and GPU qualification; recheck after batching** | 74B | Server connection registry and Lens tensor batching. |
| 77 | [Native cloud/Vault secret references](data-protection.md#external-secret-stores)<br>Unnumbered · M<br>**Optional: CSI plus reload may suffice** | 31A | [Product and cross-product threat models](compliance.md#compliance-mapping-and-security-assurance)<br>Unnumbered · M | 28A, 43A | Secret-provider code and security design documentation; review completed identity/audit controls. |

#### 4b. Protection, upgrades and assurance

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 78 | [Envelope encryption for documents, artifacts and connector credentials](data-protection.md#customer-managed-encryption-keys)<br>Unnumbered · L<br>**D: key ownership and erasure-compatible key scope** | 7B, 31A | [Shared-responsibility control mapping](compliance.md#compliance-mapping-and-security-assurance)<br>Unnumbered · M<br>**Supports customer audits; not a certification** | 13B, 77B | Encryption code and control-mapping documentation; mark unfinished evidence as pending. |
| 79 | [Erasure workflow, ledger tombstones and index rebuilds](data-protection.md#data-residency-legal-hold-and-erasure)<br>Unnumbered · L<br>**D: settle historical reads and backups in a design record before implementation** | 78A | [Security whitepaper from the mapping and assessed evidence](compliance.md#compliance-mapping-and-security-assurance)<br>Unnumbered · S<br>**State any outside assessment as pending until completed** | 78B | Erasure code and assurance writing; describe only assessed capabilities. |
| 80 | [Tenant lifecycle, export, deletion and AdminService parity](administration.md#tenant-lifecycle)<br>Unnumbered · M to L | 29A, 50A, 79A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 81 | [Tenant placement and reviewed migration](scaling.md#work-units)<br>`SC3` · L<br>**D: measured contention or residency need** | 72A, 80A | [Placement across Matrix deployments](scaling.md#work-units)<br>`SC9` · M | 70B, 76A | Server tenant placement and Matrix deployment placement. |
| 82 | [Health scorecard and content/source health](usage.md#work-units)<br>`UR6`, `UR8` · M + S<br>**D: service objectives** | 66A, 67A | [Production chart controls and resource settings](deployment.md#production-settings-in-the-charts)<br>Unnumbered · S to M<br>**Autoscaling implementation is owned by the following step** | 35B, 69A | Usage aggregation/UI and chart resource controls; keep chart changes in B. |
| 83 | [Answer usefulness and gap topics](usage.md#work-units)<br>`UR7` · M<br>**D: audited topic-example access; needs an enrolled embedding endpoint** | 17A, 34B, 50A | [Mixed-version compatibility rule and upgrade CI](operations.md#zero-downtime-upgrades)<br>Unnumbered · M + M<br>**D: compatibility rule; test both rollout overlap and upgrades with real data** | 8A, 13B, 70A | Answer-usefulness analytics and upgrade compatibility/CI; use frozen migration fixtures. |
| 84 | [Content-gap curation tasks](learning.md#work-units)<br>`LR4` · S | 36A, 83A | [Chart signing, provenance and release-scan workflow wiring](compliance.md#supply-chain-assurance)<br>Unnumbered · S; S to M; S<br>**D: response targets. Apply to every selected chart revision; publication needs its own authority** | 13B, 35B | Curation task generation and chart signing workflow wiring. |
| 85 | [Capacity advice and cost/value reporting](usage.md#work-units)<br>`UR9`, `UR10` · M + M<br>**D: business-owned estimates; advice only** | 68A, 69A | [Product preflight commands and ordered chart hooks](operations.md#zero-downtime-upgrades)<br>Unnumbered · M + S<br>**Preflight first, then hooks** | 35B, 83B | Usage advice/reporting and preflight/Helm hooks; keep shared CLI changes in B. |
| 86 | [Bounded autoscaling and drain policies](scaling.md#work-units)<br>`SC13` · M<br>**D: opt-in limits and drain policy** | 70A, 70B, 71A, 71B, 82B | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 87 | [Offline bundles, model delivery and blocked-egress test](deployment.md#installation-without-internet-access)<br>Unnumbered · M | 84B, 85B, 86A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 88 | [Tested VM, on-premises and cloud deployment designs](deployment.md#tested-deployment-designs)<br>Unnumbered · L<br>**E: owners and authorized environments; cloud runs need cost authority** | 82B, 85B | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 89 | [Multi-replica HA/DR qualification and timed restore drills](operations.md#qualified-high-availability-and-disaster-recovery)<br>Unnumbered · L<br>**E: approved environments and paid-run authority** | 17B, 23B, 27B, 70B, 88A | — | — | Single lane: avoid shared edits or wait for prerequisites. |

#### 4c. Recovery and release evidence

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 90 | [Active-passive region design and test](operations.md#multi-region-active-passive-deployment)<br>Unnumbered · L<br>**E: approved regional environments; one writer** | 16A, 89A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 91 | [Regional capacity and recovery qualification](scaling.md#work-units)<br>`SC14` · L<br>**E: approved failover load and resource budget** | 81A, 81B, 90A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 92 | [Suite operator handbook and tested incident procedures](lifecycle.md#operator-handbook)<br>Unnumbered · M | 89A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 93 | [Release benchmark run and publication](quality.md#work-units)<br>`QA4` · S per release<br>**E: selected published release and separate publication authority; freeze the evaluated version, record deferred branches, and rerun affected cases for later releases** | 14B, 49A | — | — | Single lane: benchmark the selected, frozen Core release candidate. |

### 5. Governed reporting and structured business sources

#### 5a. Reports, feeds and business sources

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 94 | [Governed report definitions, versions and runs](reporting.md#work-units)<br>`RP1` · M<br>**D: Server report object** | 8A | [SAP OData read-only extraction](connectors.md#sap-connectors)<br>Unnumbered · not sized<br>**D/E: approved endpoint and connector design; no implied interactive queries** | 23A, 70B | Server report definitions and Matrix SAP extraction. |
| 95 | [Cited narrative with checked numbers](reporting.md#work-units)<br>`RP2` · M | 17A, 44A, 94A | [Dynamics 365 Dataverse connector](connectors.md#microsoft-dynamics-365-connectors)<br>Unnumbered · not sized<br>**E: approved environment** | 23A, 25B, 70B | Server report rendering and Matrix Dataverse connector. |
| 96 | [Questions over governed metrics](reporting.md#work-units)<br>`RP3` · M | 32B, 44A | [Dynamics 365 finance and operations connector](connectors.md#microsoft-dynamics-365-connectors)<br>Unnumbered · not sized<br>**E: approved environment** | 23A, 25B, 70B | Server governed questions and Matrix finance connector. |
| 97 | [Reviewed dataset publication](reporting.md#work-units)<br>`RP5` · S<br>**D: classification and approved audiences** | 28A, 43A | [Dynamics 365 Business Central connector](connectors.md#microsoft-dynamics-365-connectors)<br>Unnumbered · not sized<br>**E: approved environment** | 23A, 25B, 70B | Server dataset publication and Matrix Business Central connector. |
| 98 | [Governed OData feed](reporting.md#work-units)<br>`RP6` · M | 97A | [Tableau and Looker semantic adapters, one at a time](reporting.md#work-units)<br>`RP14` · M each<br>**Optional; D/E: vendor API and environment** | 49B | Server feed and Matrix semantic adapters. |
| 99 | [Approved Parquet snapshots](reporting.md#work-units)<br>`RP7` · M<br>**D: destination policy and two-person approval for compartmented exports** | 97A | [Solution-pack format and installer](solutions.md#work-units)<br>`SP1` · S | 48B | Server report snapshots and authoring pack parser; separate crates, with shared API/store helpers owned by A. |
| 100 | [Explain API](reporting.md#work-units)<br>`RP8` · M | 29A, 95A, 98A | — | — | Single lane: avoid shared edits or wait for prerequisites. |

### 6. Managed agents and feedback loops

#### 6a. Run control and review

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 101 | [Agent definitions, immutable versions and runbook hashes](agentic.md#ag-01-agent-definitions-and-registry)<br>`AG-01` · M<br>**D: record shared semantics under accepted agent decision D9** | 30B | [Power BI connector, visual and Excel add-in](reporting.md#work-units)<br>`RP9` · M<br>**D: BI repository and first stacks; certification separate** | 46A, 100A | Server agent definitions and external Power BI/Excel package. |
| 102 | [Durable run/step records, then autonomy enforcement](agentic.md#ag-02-run-records-and-run-states)<br>`AG-02`, `AG-07` · M + S<br>[Autonomy levels](agentic.md#ag-07-autonomy-levels) | 101A | [Tableau connector and extension](reporting.md#work-units)<br>`RP10` · M<br>**D: first-stack selection** | 100A | Server run records and external Tableau package. |
| 103 | [Agent identity and narrowed credential broker](agentic.md#ag-03-agent-identity-and-credential-broker)<br>`AG-03` · L | 27A, 101A | [Scoped Matrix journal reads for source-steward agents](agentic.md#6-agent-templates)<br>Unnumbered · not sized<br>**Publish/re-vendor any changed contract; reads remain scoped** | 23A, 41A | Server agent credentials and Matrix scoped journal API; keep journal contract changes in B. |
| 104 | [Console Agents page](agentic.md#ag-15-console-agents-page)<br>`AG-15` · M | 101A | [Looker, Looker Studio and Qlik packages](reporting.md#work-units)<br>`RP11` · M<br>**Optional; D: customer demand** | 99A, 100A | Server Agents page and external BI packages. |
| 105 | [Worker queue, claims and recovery](agentic.md#ag-04-run-queue-worker-claims-and-recovery)<br>`AG-04` · L | 102A, 103A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 106 | [Run budget reservations and stop controls](agentic.md#ag-06-budgets-and-cost-accounting)<br>`AG-06`, `AG-10` · M + S<br>[Pause and stop switches](agentic.md#ag-10-pause-and-stop-switches) | 29A, 102A, 103A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 107 | [Optional agent worker](agentic.md#ag-05-agent-worker)<br>`AG-05` · M | 32B, 35A, 105A, 106A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 108 | [Agent durable audit and tracing](agentic.md#ag-11-audit-and-tracing)<br>`AG-11` · S | 21A, 43A, 102A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 109 | [Manual/API triggers, then bounded schedules](agentic.md#ag-12-manual-and-api-runs)<br>`AG-12`, `AG-13` · S + S<br>[Schedules](agentic.md#ag-13-schedules)<br>**Do not enable a template until its evaluation passes** | 106A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 110 | [One-use approval binding and two-person review](agentic.md#ag-08-approval-binding-and-two-person-approval)<br>`AG-08` · L | 28A, 36A, 102A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 111 | [Protected internal outputs and fixed audiences](agentic.md#ag-09-protected-outputs-and-publication)<br>`AG-09` · M | 102A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 112 | [Run views and outcome reporting](agentic.md#ag-17-run-views-and-reporting)<br>`AG-17` · M | 106A | — | — | Single lane: avoid shared edits or wait for prerequisites. |

#### 6b. Evaluation, templates and feedback

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 113 | [Agent dry runs and frozen evaluation](agentic.md#ag-16-dry-runs-and-evaluation-before-enabling)<br>`AG-16` · L<br>**E: separate budgeted authority for live evaluation; passing evidence before enablement** | 104A, 107A, 108A, 110A, 111A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 114 | [Event triggers with bounded causal chains](agentic.md#ag-14-event-triggers)<br>`AG-14` · M | 65B, 109A, 113A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 115 | [Agent definitions as code](agentic.md#ag-18-agent-definitions-as-code)<br>`AG-18` · S | 48B, 101A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 116 | [Agent capacity shares and scheduled-work limits](scaling.md#work-units)<br>`SC15` · M | 71A, 114A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 117 | [Evaluate agent templates: suggest-only first, then approved writes and bounded policies](agentic.md#6-agent-templates)<br>Unnumbered · not separately sized<br>**D/E: enable each template only after its held-out assessment** | 38A, 39A, 40A, 103B, 116A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 118 | [Report renderers, protected outputs and scheduled distribution](reporting.md#work-units)<br>`RP4` · M | 95A, 109A, 111A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 119 | [Console Usage section and monthly report](usage.md#work-units)<br>`UR11` · M | 82A, 83A, 85A, 118A | — | — | Single lane: avoid shared edits or wait for prerequisites. |
| 120 | [Superset scripts and suite analytics templates](reporting.md#work-units)<br>`RP12` · S<br>**Optional Superset packaging follows customer demand** | 22A, 50A, 98A, 99A, 112A | [Curated growing evaluation sets](learning.md#work-units)<br>`LR1` · M | 36A, 49A, 83A | External analytics templates and Server evaluation-set curation. |
| 121 | [Usage datasets and BI templates](usage.md#work-units)<br>`UR12` · S | 120A | [Financial-services compliance and IT-operations packs, one at a time](solutions.md#work-units)<br>`SP2` · M each<br>**D: first packs and open/separate content boundary** | 49A, 99B, 117A, 118A | Server usage datasets and external industry packs; freeze pack input schemas first. |
| 122 | [Reviewed agent-memory consolidation](learning.md#work-units)<br>`LR7` · M | 38A, 113A | — | — | Single lane: avoid shared edits or wait for prerequisites. |

### 7. Conditional runtime and database choices

#### 7a. Independent database and Lens runtime branches

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 123 | [Store guarantee traits and conformance suite](alt-db.md#work-units)<br>`DB2` · M<br>**Optional; D: committed demand for another backend** | 4A | [Freeze Candle comparison inputs, then audit model mapping and licenses](onnx-v-candle.md#work-units)<br>`OC1`, `OC2` · M + S<br>**Optional; D: experiment, thresholds and target platforms** | 69A | Server store guarantees and Lens runtime comparison inputs. |
| 124 | [SQL Server/Azure SQL store](alt-db.md#work-units)<br>`DB3` · L<br>**Optional; D/E: committed customer need and qualification** | 123A | [Explicit runtime catalog, Candle backend and verified weights/loading](onnx-v-candle.md#work-units)<br>`OC3`, `OC4` · M + M<br>**Optional; D: model implementation owner** | 11B, 123B | Server SQL backend and Lens Candle backend/loading. |
| 125 | [Matrix store traits and second backend](alt-db.md#work-units)<br>`DB5` · M to L<br>**Optional; Server backend must be proven first** | 124A | [CUDA package and platform checks](onnx-v-candle.md#work-units)<br>`OC5` · M<br>**Optional; D: platform floor and distribution obligations** | 9B, 124B | Matrix store backend and Lens CUDA packaging. |
| 126 | [Oracle store](alt-db.md#work-units)<br>`DB4` · L<br>**Optional; D/E: customer demand and engine qualification** | 123A | [Candle execution-slot and batching integration](onnx-v-candle.md#work-units)<br>`OC6` · M<br>**Optional** | 76B, 124B | Server Oracle backend and Lens batching integration. |
| 127 | [Distributed PostgreSQL-compatible engine assessment](alt-db.md#work-units)<br>`DB6` · M<br>**Optional; D: measured need and chosen engine** | 123A | [Approved CPU/GPU comparison and runtime decision](onnx-v-candle.md#work-units)<br>`OC7` · L<br>**Optional; E: hardware/cost authority; retaining ONNX is a valid result** | 125B, 126B | Server distributed-store assessment and Lens runtime comparison. |
| 128 | [Budgeted self-tuning retrieval candidates](learning.md#work-units)<br>`LR5` · L<br>**Optional; D: collection-owner opt-in and budget** | 120B | [Distinct model identity, shadow evaluation, re-index and rollback](onnx-v-candle.md#work-units)<br>`OC8` · L<br>**Optional; D: accepted candidate only** | 127B | Server retrieval tuning and Lens model migration; use separate frozen evaluations. |
| 129 | [Inbound and outbound A2A](integrations.md#work-units)<br>`IN6` · M<br>**Optional; D: delegation demand** | 113A | [Candle CPU quantization or Metal investigation](onnx-v-candle.md#work-units)<br>`OC9` · M<br>**Optional; D: separate scope; not required for Candle CUDA** | 127B | Server agent protocol and Lens optional platform investigation. |

### 8. Conditional ecosystem and regulated deployments

#### 8a. Independent ecosystem and deployment branches

| Step | Lane A: feature, units and size | Needs | Lane B: feature, units and size | Needs | Why the pair is safe |
|---|---|---|---|---|---|
| 130 | [External-runtime protocol and conformance](agentic.md#ag-19-external-runtime-protocol)<br>`AG-19` · M<br>**Optional; D: external runtime adopter** | 113A | [Shared Exchange mailbox connector](connectors.md#mail-and-messages)<br>Unnumbered · M<br>**Optional; D/E: named opt-in mailbox and retention scope** | 16A, 33A | Server runtime protocol and Matrix Exchange connector. |
| 131 | [Tenant-local Lens fine-tuning](learning.md#work-units)<br>`LR6` · L<br>**Optional; D/E: customer hardware, data governance and model scope** | 11B, 120B | [Shared Gmail mailbox connector](connectors.md#mail-and-messages)<br>Unnumbered · M<br>**Optional; D/E: named opt-in mailbox** | 16A, 33A | Lens tenant-local training and Matrix Gmail connector. |
| 132 | [Named Teams-channel ingestion](connectors.md#mail-and-messages)<br>Unnumbered · M<br>**Optional; D/E: opt-in channels** | 16A, 33A | — | — | Single lane: Matrix connector registration and contract changes. |
| 133 | [Named Slack-channel ingestion](connectors.md#mail-and-messages)<br>Unnumbered · M<br>**Optional; D/E: opt-in channels** | 16A, 33A | — | — | Single lane: Matrix connector registration and contract changes. |
| 134 | [FIPS build and algorithm/boundary documentation for each product](data-protection.md#fips-140-cryptography)<br>Unnumbered · M<br>**Optional; D/E: required validated boundary and qualified distribution** | 27A, 84B | [Further industry packs, one at a time](solutions.md#work-units)<br>`SP3` · M each<br>**Optional; D: domain demand and licensing** | 121B | Suite cryptography/build policy and external industry packs; freeze pack runtime inputs. |
| 135 | [OpenShift images, charts and qualification](deployment.md#openshift-support)<br>Unnumbered · M<br>**Optional; E: OpenShift test environment** | 87A | — | — | Single lane: avoid shared edits or wait for prerequisites. |

## Critical path and delay points

The sources give relative sizes, not durations, so a time-based critical path
cannot yet be calculated. For the complete selected scope, **221 lane features**
require at least **111 two-lane steps**, even if every pair were compatible.
The longest path in the lane-level dependency graph has **20 feature
completions**; bundles may contain further serial work. This proposed
**135-step** sequence is conservative about code overlap and priority, not a
claim of optimal scheduling or a release commitment.

The longest chain is:

**1A → 2A → 3A → 4A → 5A → 6A → 7A → 8A → 25A → 30B → 101A → 102A → 105A → 107A → 113A → 114A → 116A → 117A → 121B → 134B.**

It runs from Server settings through lifecycle, library/store/feature boundaries,
API tooling and tool sets, then agent definitions, run records, recovery, worker,
evaluation, event triggers and capacity, ending in evaluated templates and packs.
The final pack extension is optional. This path includes conservative ordering
chosen here as well as source prerequisites.

Two other branches deserve attention:

- **Scale and recovery:** usage storage (50A) → timings (51A)
  → capacity baseline (69A) → replica coordination (70A)
  → read routing (72A) → tenant placement (81A)
  → regional qualification (91A). Tenant lifecycle, legal holds/erasure,
  Matrix placement, upgrades and recovery are additional prerequisites.
- **Conditional Lens runtime:** comparison inputs/audit (123B) →
  backend/loading (124B) → packaging (125B) and execution
  integration (126B) → comparison (127B) → migration (128B).
  Integration also needs existing-runtime slots, GPU qualification and batching.
  Retaining ONNX ends the candidate branch without delaying other Lens features.

A busy active lane can delay the next scheduled pair because staffing is capped
at two. That does not create a technical edge between partners. A closed gate
defers only that lane and its graph descendants. For example, unavailable
connector tenants at 34A do not block feedback at 34B,
and an unselected Ask app at 56B does not block the setup wizard,
chat apps or Office add-ins.

| Delay point | What it holds |
|---|---|
| 1A–4A | Most Server feature work; the corresponding Matrix identity/transport/factory lanes hold new connectors. |
| 5A, 7A, 8A | Console authoring, feature services and generated API/SDK changes. |
| 23A, 33A | Matrix contract consumers and permission-safe connector delivery. |
| 27A, 29A | Bounded application access and user integrations. |
| 17A | Supported multi-collection answers, evaluation, usefulness measures and report narrative. |
| 50A, 51A, 69A | Usage views and measured scale choices; do not replace missing evidence with guessed defaults. |
| 113A, 103B, 117A | Evaluated agents, source-steward operation and packs that include those templates. |

## Items deliberately placed late or left out

All 142 numbered work units are assigned in the sequence. None is omitted.
Conditional work remains visible without becoming a prerequisite for the Core
release. Selected buyer requirements can move a branch earlier after its own
prerequisites; they do not require unrelated gates to open.

| Late or conditional work | Reason and trigger |
|---|---|
| Structured ERP connectors (94B–97B) | Unsized, externally gated work follows knowledge connectors and bounded Matrix workers, close to the reports that consume it. |
| Managed agents and packs (milestone 6) | Identity, review, budgets and evaluation precede automation breadth. |
| Candle and alternative stores (milestone 7) | Require measured runtime benefit or a committed backend need. PostgreSQL qualification is already early; Candle is not required for multilingual or ordinary Lens scaling. |
| Self-tuning (128A) and tenant-local training (131A) | Curated evaluations, opt-in budgets and measured benefit first. Certified answers and vocabulary learning are earlier. |
| Mail/channel ingestion, external runtimes and regulated deployments (milestone 8) | Named demand, permission scope, retention and distribution evidence are required. OpenShift and FIPS span the suite. |
| Optional model/provider, GPU qualification and BI breadth within earlier milestones | Foundry provider work can proceed near its tool registration, but neither requires the other. Hardware and BI packages can be deferred independently of their paired Server feature. |
| Envelope encryption, erasure and regional qualification | After identity and explicit designs; a regulated buyer can move the complete dependency chain ahead of optional content. Early holds and live secret reload do not substitute for complete erasure/recovery evidence. |

The following **unnumbered options are outside the default build sequence**.
Their sources do not assign work-unit IDs. They remain decisions or follow-on
projects, not forgotten units.

| Option and source | Source size | Prerequisites and reason for exclusion |
|---|---|---|
| [Cloud marketplace listings](deployment.md#cloud-marketplace-listings) | Not sized here | Suite chart, external database mode, TLS/secrets and cloud qualification; seller onboarding and marketplace acceptance depend on outside parties and maintainer decisions. |
| [Hosted trial/sandbox](lifecycle.md#hosted-trial-and-sandbox), also [onboarding's hosted sandbox](onboarding.md#o5-hosted-sandbox) | M; onboarding calls it a business decision | Trial bundle, isolated tenant lifecycle, quotas and evaluation kit; requires an operator, funding and terms. No customer-data service is implied. |
| [Terraform provider or Kubernetes operator](administration.md#configuration-as-code) | L | The declarative bundle and apply command first. Add a new runtime/controller only for demonstrated deployment demand. |
| [Outside security assessment](compliance.md#compliance-mapping-and-security-assurance) | Not sized | Threat models and a reference deployment first; budget and maintainer selection of an assessor remain open. The whitepaper must state what has actually been assessed. |
| [Commissioned accessibility review](lifecycle.md#console-accessibility-and-translation) | Not sized | Automated checks and fixes first; the independent WCAG review requires a budget. Automated checks alone are not an external conformance assessment. |
| [SAP HANA and legacy ECC RFC/BAPI options](connectors.md#sap-connectors) | Not sized here | Demonstrated customer demand, source authorization and distribution/licensing decisions. SAP OData is the 1.7 connector; do not imply interactive queries or support for every SAP access route. |
| [A separate console process](architecture.md#9-the-console-is-html-strings-inside-the-server-binary) | Not separately sized | Extracted console and admin API first; an extra deployment unit needs a reason. |
| [Additional primary-store engines](alt-db.md#decisions-needed) beyond the table's candidates | L per relational engine in the source summary | Customer need and full conformance first. NoSQL/warehouse primary stores are not proposed; use supported source/export paths instead. |
| [SQL/ODBC/JDBC BI access and marketplace certification](reporting.md#decisions-needed) | Not sized | Customer demand or a later business decision. Keep the first BI surface to governed feeds and snapshots. |
| [Higher-authority or external agent effects](agentic.md#2-decisions) | Not proposed for this scope | Accepted decisions keep operator actions with people and outputs internal. A broader design and authority would be separate work. |
| [Patched RSA dependency](maintenance.md#token-validation-library-update) | Within the maintenance proposal; no separate size | Wait for a suitable stable patched release. The token-verifier update does not depend on inventing one. |

## Decisions that change the order

Resolve implementation choices at their owning pages. The
[thirty accepted enterprise-readiness items](README.md), accepted
[core](core.md#decisions), [telemetry](telemetry.md#decisions) and
[agent](agentic.md#2-decisions) decisions remain constraints.
Shared-result requirements are also retained. Selection does not authorize
publication, a paid run or a hosted service.

| Decision source | What changes in the order or scope |
|---|---|
| [Architecture boundaries](architecture.md#suggested-order) | Older gRPC compatibility affects 8A; contract version/grace rules affect 23A. Non-exhaustive adapter enums wait for a major interface. A separate console process stays deferred. |
| [Core semantics](core.md#work-units) and [agent D9](agentic.md#2-decisions) | Record/export agreed semantics before 25A and 101A consume them. This is contract preparation, not reopening accepted authority decisions. |
| [Support policy](lifecycle.md#support-and-version-policy) and [edition boundary](lifecycle.md#edition-and-licensing-boundary) | Set support, deprecation and open/separate boundaries early at 13B, before compatibility promises, framework packages, packs and backend support claims. |
| [Erasure design](data-protection.md#data-residency-legal-hold-and-erasure) | Key scope, historical reads and backups govern encryption through tenant deletion. A regulated buyer can advance that chain; unresolved erasure keeps deletion deferred. |
| [Deployment targets](deployment.md#tested-deployment-designs), [recovery](operations.md#qualified-high-availability-and-disaster-recovery) and [FIPS](data-protection.md#fips-140-cryptography) | Select required clouds, restricted networks and crypto boundaries. Only their qualification branches move; each still needs environment and cost authority. Recovery documentation does not wait for those runs. |
| [Content](content.md#decisions-needed) | First languages determine 55B and 56A, now adjacent. Frozen cases precede a support claim. Generated-text marking constrains transcripts/images. |
| [Onboarding](onboarding.md#decisions-needed) and [trial boundary](architecture.md#adoption-pages) | Sample licensing and certificate policy gate 19B. Resolve the Try a question page against the published-image/no-trial-only-code boundary; use wrapper-level loopback acknowledgement. A reusable console addition, if needed, follows the console refactor. Template ownership affects 22B and packs. Hosted service decisions remain separate. |
| [Quality](quality.md#decisions-needed) | Repository and baseline choices affect 3B and 14B. Named-product comparisons add evidence work without blocking the customer kit. 93A waits for the selected published release and separate publication authority. |
| [User experience](askthefilesux.md#decisions-needed) | Declining Ask defers its embeddable components. Chat/Office packages remain independent choices over the gateway and source-system evidence links. Existing-share expiry changes affect 55A; retain the required configurable 30-day default. |
| [Integrations](integrations.md#decisions-needed) | Repository choice changes packaging. Live queries and held-back unmapped labels remain requirements. Copying content into another index needs a new governance design. |
| [Usage storage and privacy](usage.md#decisions-needed) | A separate analytics store adds infrastructure before 50A. Set per-user defaults, suppression and topic-example access before exposure, especially 83A. |
| [Usage value and actions](usage.md#decisions-needed) | Business assumptions affect 85A. Automatic advisor actions need a separate authority design; advice remains advisory and chart autoscaling explicitly configured. |
| [Scale workloads and topology](scaling.md#decisions-needed) | Choose workload/objectives at 69A. Measured database contention advances routing/placement; queue contention advances workers. No external broker is assumed. |
| [Read, cache and Lens policy](scaling.md#decisions-needed) | Read eligibility gates 72A; cache scope gates 75A. Conservative Lens defaults remain until slot/GPU/batching measurements. Autoscaling follows coordination and drain checks. |
| [Report ownership and export](reporting.md#decisions-needed) | Moving definitions to Matrix changes 94A and its consumers. Snapshot destinations and two-person approval gate 99A; the live feed can proceed independently. |
| [BI packaging and model cost](reporting.md#decisions-needed) | First stacks choose external packages after 100A. Caller quotas and collection budgets precede explain calls. SQL access and marketplace certification remain separately scoped options. |
| [Packs](solutions.md#decisions-needed) | First industries and open/separate licensing select 121B and 134B. Included agent/report templates must pass evaluation first. |
| [Learning](learning.md#decisions-needed) | Exact/normalized certified-answer matching keeps 37A bounded; semantic matching needs evidence. Owner budgets and customer-local training gate 128A and 131A. |
| [Database choices](alt-db.md#decisions-needed) | Managed PostgreSQL stays the early default at 29B, needing external-database chart mode rather than the entire cloud-design milestone. Committed SQL Server/Oracle demand selects a backend after guarantee traits and full conformance. |
| [Candle](onnx-v-candle.md#decisions-needed) | Set experiment boundary, numeric precision, tolerances, owner and platform floor before comparison. Retaining ONNX ends migration; accepting Candle requires 128B and does not automatically select quantization or Metal. |

## Coverage

The sequence assigns all **142 numbered work units exactly once**, across
**221 lane features in 135 steps**. Its 86 pairs and 49 single-lane steps retain
the two-feature ceiling. Bundled units execute in prerequisite order, especially
usage-store/privacy, agent run/autonomy, manual/scheduled runs, and Candle
comparison/audit and backend/loading. Unnumbered proposals are scheduled or
explicitly excluded above.

The index below repeats names/IDs only to locate their owning cells; it creates
no additional work assignments. Dependency references in the sequence are
lane-specific, with transitive ancestors omitted.

| Source page | Numbered units → step/lane | Unnumbered work → step/lane, or outside scope |
|---|---|---|
| [README](README.md) | — | —Grouping and accepted-item status; no work units. |
| [administration](administration.md) | — | Declarative configuration bundles and reviewed mmctl apply → 48B; Event catalog and audited webhook delivery → 65B; Tenant lifecycle, export, deletion and AdminService parity → 80A Other options/decisions are listed above. |
| [agentic](agentic.md) | AG-01 → 101A; AG-02 → 102A; AG-07 → 102A; AG-03 → 103A; AG-15 → 104A; AG-04 → 105A; AG-06 → 106A; AG-10 → 106A; AG-05 → 107A; AG-11 → 108A; AG-12 → 109A; AG-13 → 109A; AG-08 → 110A; AG-09 → 111A; AG-17 → 112A; AG-16 → 113A; AG-14 → 114A; AG-18 → 115A; AG-19 → 130A | Scoped Matrix journal reads for source-steward agents → 103B; Evaluate agent templates: suggest-only first, then approved writes and bounded policies → 117A Other options/decisions are listed above. |
| [alt-db](alt-db.md) | DB1 → 29B; DB2 → 123A; DB3 → 124A; DB5 → 125A; DB4 → 126A; DB6 → 127A | — Other options/decisions are listed above. |
| [architecture](architecture.md) | — | Typed Server settings and role enum → 1A; Temporarily exclude unregistered Graph/Drive/Box crates from default workspace members (Matrix item 6) → 1B; Server subsystem lifecycle and narrow handles → 2A; Matrix shared identity resolver → 2B; Server library entry point → 3A; SQL ratchet, feature store traits and tenant query helper; assess row-level security → 4A; Matrix shared HTTP transport → 4B; Extract console and adopt templates (Server items 1 and 9) → 5A; Matrix factory registry and typed connections (Matrix items 3–4) → 5B; Extract MCP feature crate (Server item 1) → 6A; Lens/Server golden wire fixtures (Lens item 1) → 6B; Extract inference, evidence, sessions and runbooks (rest of Server item 1) → 7A; Generic Matrix connector state and provenance → 7B; One API regeneration command, typed SDK models, canonical gRPC and CLI client (Server item 4) → 8A; Lens API, pipeline, loading and transport split (Lens item 2) → 8B; Move Server tests by feature and share store fixtures → 9A; Lens image-builder checks and multi-target Dockerfile (Lens item 5) → 9B; Repair crate layering and retrieval abstraction (Server item 6) → 10A; Split Matrix routes by resource → 10B; Matrix pin loading and audited CI baseline structure (Server item 7) → 11A; Lens model catalog and loaders (Lens item 3) → 11B; One version source per repository and suite compatibility checks → 12A; Lens per-stage limits and retained readiness failure categories (Lens item 6) → 16B; Matrix database test groups, emulator tiers and conformance split → 18B; Version Matrix contracts, publish console profile and assess generated clients → 23A Other options/decisions are listed above. |
| [askthefilesux](askthefilesux.md) | UX8 → 51B; UX1 → 52A; UX9 → 52B; UX2 → 53A; UX3 → 54A; UX10 → 55A; UX6 → 56B; UX4 → 57A; UX7 → 57B; UX5 → 58A | — |
| [compliance](compliance.md) | — | Durable audit export to security monitoring → 43A; Product and cross-product threat models → 77B; Shared-responsibility control mapping → 78B; Security whitepaper from the mapping and assessed evidence → 79B; Chart signing, provenance and release-scan workflow wiring → 84B Other options/decisions are listed above. |
| [connectors](connectors.md) | — | Shared source-permission mapping, withdrawal and coverage checks → 33A; Qualify and register Graph, Drive and Box; restore default membership → 34A; ServiceNow knowledge and resolved incidents → 37B; Salesforce knowledge, cases and opportunities → 39B; Jira issues and comments → 40B; Zendesk articles and solved tickets → 41B; SAP OData read-only extraction → 94B; Dynamics 365 Dataverse connector → 95B; Dynamics 365 finance and operations connector → 96B; Dynamics 365 Business Central connector → 97B; Shared Exchange mailbox connector → 130B; Shared Gmail mailbox connector → 131B; Named Teams-channel ingestion → 132A; Named Slack-channel ingestion → 133A Other options/decisions are listed above. |
| [console](console.md) | — | Built-in role-aware console help → 50B |
| [content](content.md) | CT1 → 55B; CT2 → 56A; CT3 → 60A; CT4 → 62A; CT5 → 64A | — |
| [core](core.md) | C11 → 17A; C13 → 18A; C1 → 25A; C1a → 30B; C4 → 32B; C5 → 34B; C2 → 35A; C7 → 36A; C3 → 38A; C6 → 39A; C8 → 40A; C9 → 41A; C15 → 42A; C12 → 44A; C10 → 45A; C14 → 73A; C16 → 74A | Qualify larger Lens input limits → 75B |
| [data-protection](data-protection.md) | — | Residency labels and tenant/collection/source legal holds → 16A; CSI secret mounts and cloud-managed encryption guidance → 30A; Safe live reload of file-based secrets → 31A; Native cloud/Vault secret references → 77A; Envelope encryption for documents, artifacts and connector credentials → 78A; Erasure workflow, ledger tombstones and index rebuilds → 79A; FIPS build and algorithm/boundary documentation for each product → 134A |
| [deployment](deployment.md) | — | Lens CPU/GPU Helm chart → 26B; Server chart external PostgreSQL mode and required settings → 28B; Suite chart wiring → 35B; Several Matrix deployments: connection registry and keyed clients → 76A; Production chart controls and resource settings → 82B; Offline bundles, model delivery and blocked-egress test → 87A; Tested VM, on-premises and cloud deployment designs → 88A; OpenShift images, charts and qualification → 135A Other options/decisions are listed above. |
| [identity](identity.md) | — | Cloud identity for Server database, stores and models → 24A; Per-source Matrix cloud principals: Azure, then AWS and Google Cloud → 25B; Direct OIDC console sign-in; retain the proxy path → 26A; Application credential lifecycle, asymmetric signing and revocation → 27A; Custom roles and two-person approval → 28A; Directory provisioning and group-to-role mapping → 32A |
| [integrations](integrations.md) | IN1 → 43B; IN2 → 44B; IN3 → 46A; IN5 → 47A; IN4 → 48A; IN7 → 61A; IN8 → 63A; IN6 → 129A | — |
| [learning](learning.md) | LR2 → 37A; LR3 → 58B; LR4 → 84A; LR1 → 120B; LR7 → 122A; LR5 → 128A; LR6 → 131A | — |
| [lifecycle](lifecycle.md) | — | Support/version policy and edition boundary records → 13B; CUDA distribution license review → 24B; Console accessibility checks/fixes and translation catalogs → 65A; Qualify the existing ONNX target on cloud and on-premises GPUs → 74B; Suite operator handbook and tested incident procedures → 92A Other options/decisions are listed above. |
| [maintenance](maintenance.md) | — | Token verifier library update and typed time claims → 13A Other options/decisions are listed above. |
| [models](models.md) | — | Optional Microsoft Foundry model provider → 47B |
| [onboarding](onboarding.md) | OB1 → 19B; OB2 → 22B; OB4 → 53B; OB3 → 54B; OB5 → 59A | — Other options/decisions are listed above. |
| [onnx-v-candle](onnx-v-candle.md) | OC1 → 123B; OC2 → 123B; OC3 → 124B; OC4 → 124B; OC5 → 125B; OC6 → 126B; OC7 → 127B; OC8 → 128B; OC9 → 129B | — |
| [operations](operations.md) | — | Matrix backup and restore guide → 17B; Recovery-point and recovery-time targets → 23B; Object-store versioning and replication guidance → 27B; Tenant/application request, ingest and storage quotas → 29A; Mixed-version compatibility rule and upgrade CI → 83B; Product preflight commands and ordered chart hooks → 85B; Multi-replica HA/DR qualification and timed restore drills → 89A; Active-passive region design and test → 90A |
| [quality](quality.md) | QA1 → 3B; QA2 → 14B; QA3 → 49A; QA4 → 93A | — |
| [reporting](reporting.md) | RP13 → 49B; RP1 → 94A; RP2 → 95A; RP3 → 96A; RP5 → 97A; RP6 → 98A; RP14 → 98B; RP7 → 99A; RP8 → 100A; RP9 → 101B; RP10 → 102B; RP11 → 104B; RP4 → 118A; RP12 → 120A | — Other options/decisions are listed above. |
| [scaling](scaling.md) | SC12 → 69A; SC1 → 70A; SC6 → 70B; SC5 → 71A; SC10 → 71B; SC2 → 72A; SC7 → 72B; SC8 → 73B; SC4 → 75A; SC11 → 76B; SC3 → 81A; SC9 → 81B; SC13 → 86A; SC14 → 91A; SC15 → 116A | — |
| [solutions](solutions.md) | SP1 → 99B; SP2 → 121B; SP3 → 134B | — |
| [telemetry](telemetry.md) | T1 → 14A; T3 → 15A; T2 → 15B; T5 → 19A; T4 → 20A; T6 → 21A; T7 → 22A | — |
| [usage](usage.md) | UR1 → 50A; UR13 → 50A; UR5 → 51A; UR2 → 66A; UR3 → 67A; UR4 → 68A; UR6 → 82A; UR8 → 82A; UR7 → 83A; UR9 → 85A; UR10 → 85A; UR11 → 119A; UR12 → 121A | — |

This is a planning artifact. No feature, qualification, benchmark, external
assessment or release is represented as completed by its placement here.
