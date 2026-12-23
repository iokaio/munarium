# Competitive alignment for governed memory

**Status: Proposed.** Maintainer evaluation and design plan, 3 December 2026.
Repository evidence was inspected on `feat/clearview` at
`9948345d1d148525f644bc4b8bc5e6da9cf73ca0`, with the clean Matrix
`feat/clearview` checkout at `79aa8c573011e8095c171dc532b01f19a6ecda63`.
Matrix inspection used tracked public files only, without builds or writes.
The evaluation remains Proposed; the repository-linking decision below is accepted.
The maintainer decided its open questions on 3 December 2026, including v1.5 scope
for MCP consolidation, format-specific locators and Office output, and dropping
WP7. Where this plan and those
[decisions](implementation-ledger.md#maintainer-decisions-3-december-2026)
differ, the decisions win.

## Purpose and scope

Prioritize integrations that make governed memory useful inside existing analyst
workflows while preserving Munarium's infrastructure role. The comparable analyst
platform serves analysts in regulated professional services. Munarium serves
applications that need governed memory, retrieval and evidence. Their overlap is
partial. An analyst application can use governed-memory infrastructure.

All comparator capabilities, availability, certifications and prices below are
**unverified third-party estimates or summaries of marketing claims**, supplied
for this evaluation. No web research was performed. An unmentioned capability
is unknown, not proven absent. Repository links establish documented or implemented
behavior in the two inspected public checkouts; tests and reported qualification
in Matrix were inspected, not rerun. Proprietary implementations and deployment
qualification remain outside this review. Matrix links pin the inspected revision;
public availability of that commit was not checked over the network. The
[Server overview](../../README.md#about-this-repository) identifies 1.5.0 as
unreleased and 1.4.0 as the last published image.

The positioning to test is: citations explain which material supported an answer;
Munarium additionally records accepted and disputed claims, their provenance,
governing authority and subsequent corrections. An accepted claim is the outcome
of a configured governance path, not proof of objective truth or human approval.
The supplied analysis emphasizes citations as the comparator's audit story, but
also reports audit logs and access controls; it does not establish that citations
are its only audit mechanism.

## Evaluation matrix

Assessments are from Munarium's perspective: **lead** means a supported distinction
against the supplied description, **parity** means overlapping capability rather
than measured equivalence, **gap** means an integration or evidence deficit, and
**out of scope** means a product choice this proposal declines. Leads remain
conditional on the incomplete comparator evidence.

| Area | Comparator: unverified description | Munarium: repository evidence | Assessment |
|---|---|---|---|
| Core model | Analyst SaaS with a tabular multi-document analysis view, a chat assistant, reusable agents and skills, and project workspaces. | Governed-memory service with shapes, runbooks, sessions and an operator console; the [architecture](../concepts/architecture.md) separates kernel, orchestration and interfaces. | **Out of scope:** recreating the analyst application. Integration is useful. |
| Retrieval | Multi-step, agent-driven retrieval. | Hybrid retrieval and provenance are explicit in [retrieval types](../../src/munarium-core/src/retrieval.rs); [checked answers](../guides/collection-vocabularies.md) and [ClearView inference](../guides/inference-endpoints.md) add distinct capabilities. Semantic indexing/reranking is opt-in; the existing hash path remains the default. | **Parity:** retrieval purpose; no quality or architectural superiority established by marketing terminology. |
| Citations | Sentence and cell citations, including spreadsheet notes. | [Pinned chunk provenance](../../src/munarium-retrieval-pg/src/provenance.rs) carries exact text offsets when resolvable and page/paragraph locations. Matrix's [evidence manifest](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/contract/evidence-manifest.schema.json) and [result types](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/result.rs) retain typed columns, stable row IDs, hashes and coverage; [Server model evidence](../concepts/model-evidence.md) preserves those row references. | **Parity:** checked passages and typed row/cell evidence. **Gap:** answer-span bindings and original-workbook sheet/cell coordinates with Office presentation; a sealed result cell is not a spreadsheet source coordinate. |
| Memory/history | No ledger, correction or point-in-time semantics identified in the supplied analysis. | [Ledger resolution](../../src/munarium-core/src/ledger.rs) and [conformance scenarios](../../conformance/SCENARIOS.md) cover supersession, disputed claims and sequence-pinned views across a lineage. | **Lead:** explicit, testable historical semantics. Comparator support remains unknown. |
| Governance | Roles, audit logs, directory provisioning and information barriers. | [Server security](../security-posture.md) and [write-path policies](../ops/governance-policy-upgrade.md) combine with Matrix's [declared source capabilities](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter/src/capabilities.rs), scoped reads, denied columns, coverage and [promotion-gated reconciliation](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/guides/mode-c-reconcile.md). Server implements experimental [Stage 1 decision records](../reference/platform-stage1.md) and [Stage 2 action records and an activation participant](../reference/platform-stage2.md) under proposed candidates, with `execution_enabled:false` and no target execution grant. | **Lead:** explicit governed reads and state transitions; **gap:** no demonstrated packaged directory-provisioning equivalent. Source policy support varies by adapter; do not claim universal enterprise-control superiority. |
| Structured data | Warehouse connectors. | Matrix implements three relational adapters, immutable landing exports, reviewed query contracts and native aggregate views; see its [adapter inventory](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/adapters/build-matrix.md) and [query path](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/query.rs). The [asset grammar](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-types/src/assets.rs) also names proprietary warehouse/semantic adapters, but the open build refuses unavailable adapters rather than supplying them. Server consumes [wire evidence](../../src/munarium-server/src/evidence_providers.rs). | **Parity:** implemented structured-source integration; a distinct governed-query and evidence foundation. Proprietary breadth and comparative performance remain unverified. |
| Licensed content | Licensed financial and research data feeds. | Matrix's [landing adapter](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter-landing/src/lib.rs) can ingest appropriately typed, customer-entitled exports through a declared manifest. Its [public adapter interface](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter/src/lib.rs) supports source extensions. Neither the inspected adapters nor [support terms](../../../SUPPORT.md) establish licensed research subscriptions or native financial-feed integrations. | **Gap:** feed-specific integration and content rights, not an absent ingestion foundation. Content resale remains **out of scope**. |
| Document stores | Enterprise sources spanning content management, file sharing, data rooms and relationship systems. | Matrix reads immutable CSV/JSONL exports from local files or an Azure Blob container and [materializes records into governed documents](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/sync.rs). Server separately stores raw bytes and extracts documents through [source stores](../guides/source-stores.md). The [Matrix inventory](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/adapters/build-matrix.md) does not establish arbitrary document-library crawling, binary attachment sync or enterprise ACL change feeds. | **Parity:** file/export ingestion and governed record materialization. **Gap:** direct enterprise document-store integration; do not confuse record documents with general document-library support. |
| Outputs | Office documents, spreadsheets and presentations, plus add-ins. | Matrix already produces [canonical CSV with evidence manifests](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/evidence.rs), [Markdown record documents](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/render.rs) and [configuration bundles](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-server/src/admin/configure.rs). Server exposes [answers](../../src/munarium-server/src/answers_api.rs) and [evidence reads](../../src/munarium-server/src/evidence_api.rs). These are different artifacts from Office deliverables; no Office generator was found in either inspected source tree. | **Parity:** structured evidence outputs. **Gap:** safe, analyst-ready Office presentation and export packaging, not first-time CSV generation. |
| Integration surface | A recently announced API and MCP server for external chat clients. | Server has [REST](../api/rest.md), [gRPC](../api/grpc.md), [four SDKs](../../../clients/README.md) and the default-off ClearView [eleven-tool MCP catalog](../ops/mcp.md#tools). Matrix independently implements [asset-derived MCP tools](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-server/src/mcp.rs), REST and a [streaming query RPC](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/proto/matrix/v1/matrix.proto). Its MCP revision is `2025-03-26`, distinct from Server's two revisions. | **Parity:** existing APIs and MCP surfaces. **Gap:** deferred Server memory capabilities and qualification of specific client/service combinations; do not merge the catalogs or assume protocol equivalence. |
| Models | Choice of model provider. | [Provider configuration](../../README.md#what-is-built-and-what-is-not) supports customer credentials and a [local generation/embedding endpoint](../guides/ollama.md). [Inference enrollment](../guides/inference-endpoints.md) is separate from completion-provider selection. | **Parity:** provider choice; **lead:** documented local option. No claim of arbitrary-model compatibility. |
| Deployment | SaaS with regional deployment options and dedicated tenancy. The supplied analysis leaves customer-controlled deployment unknown. | [Container setup](../../CONTAINER.md), [deployment runbook](../ops/deployment-runbook.md) and [source stores](../guides/source-stores.md) support self-hosting. The [capability record](../../README.md#what-is-built-and-what-is-not) explicitly limits infrastructure qualification. | **Lead:** customer-operated deployment; absence of comparator self-hosting remains unverified. |
| Security/compliance | Reported third-party security and AI-management certifications. | [Security posture](../security-posture.md), [authority audit](../security/authority-audit.md), [retention inventory](../ops/retention-inventory.md) and [security policy](../../../SECURITY.md) provide engineering evidence. No corresponding certification/attestation was identified in these sources. | **Gap:** independently assessed organizational and operational assurance. Code controls are not certification. |
| License/cost | Unconfirmed seat, enterprise and procurement estimates below. | [Apache-2.0 license](../../../LICENSE) and a separate proprietary subscription/support offer in [SUPPORT.md](../../../SUPPORT.md). Hosting, inference, integration and operations still cost money. | **Lead:** open-source licensing and deployment choice; total-cost advantage is unproven. **Gap:** no verified marketplace procurement offer. |
| Services | Embedded implementation engineering services. | [Support policy](../../../SUPPORT.md) distinguishes community assistance without response commitments from separately contracted support. It establishes no equivalent embedded delivery service. | **Gap:** demonstrated service offering; staffing commitments are **out of scope** here. |

Unconfirmed third-party estimates describe tiered annual seat licenses in the
four-to-low-five-figure USD range, six-figure enterprise agreements, quote-only
terms with annual minimums, custom-scoped API/MCP access and a separate marketplace
usage-billing route. None is a Munarium pricing target or a reliable savings
baseline.

## Corrections to the supplied analysis

This section corrects a maintainer-supplied, third-party-sourced comparison
summary that is not archived here.

1. **“No MCP endpoint and none planned” is wrong on this branch.** The
   [MCP design](mcp-analysis.md),
   [ClearView Phase 5](README.md#phase-5-offer-governed-mcp-query-tools),
   [endpoint](../../src/munarium-server/src/mcp.rs),
   [tool dispatcher](../../src/munarium-server/src/mcp_tools.rs) and
   [tests](../../src/munarium-server/src/mcp_tests.rs) establish both the plan and
   implementation. The [implementation ledger](implementation-ledger.md) records
   local qualification and remaining release evidence. This is not a claim that
   every client or the final release candidate has qualified.
2. **The suggested MCP tools are already accounted for.** Provenance-bearing
   retrieval maps to `search_collection`, `ask_collections` and `ask_session` in
   the existing catalog. Claim proposal maps to deferred `memory_propose_claim`;
   an as-of query maps to deferred `memory_read_facts` with `as_of_seq`. Both are
   in [the existing memory extension](mcp-analysis.md#111-governed-memory-tools).
   The missing work is the lineage-capability contract and its implementation
   and qualification, not another MCP transport or tool design.
3. **Provenance is finer than document-only today.** Exact chunk text locations,
   checked quotes and structured row identities already exist. Uniform
   answer-span bindings and spreadsheet-cell coordinates still need a specified
   contract.
   [Provenance implementation](../../src/munarium-retrieval-pg/src/provenance.rs)
4. **Sequence history is not a blanket bitemporal guarantee.** `as_of_seq` pins
   recorded ledger state; it does not establish independent valid-time and
   transaction-time querying. Moreover, hierarchy fact layers currently report
   `as_of_seq: null`, as [model-evidence.md](../concepts/model-evidence.md) states. Native
   ledger pins must not be attributed to every retrieval or session path.
5. **The initial evaluation undercounted Matrix.** Its open adapters implement
   relational sources and immutable CSV/JSONL landing files, not just an abstract
   Server integration. Mode A renders records as governed documents; Mode B seals
   queried evidence; Mode C compares source observations with ledger claims and
   permits proposals only after promotion. Canonical CSV, typed rows, manifests,
   record Markdown and Matrix's own MCP endpoint already exist. Connector work
   belongs in Matrix's existing adapter framework.
   [Matrix architecture](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/architecture.md)
6. **File-source support is not a general document-store connector.** The
   [landing implementation](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter-landing/src/lib.rs)
   handles declared CSV/JSONL records over filesystem/blob transport; it is not
   evidence of arbitrary document crawling or ACL synchronization. It refuses
   query execution and unsupported sync modes. Watermark reads cannot detect
   deletes; the three relational adapters do not all implement change feeds.
   Source markers and sealed-result replay are not universal source time travel.
7. **Edition and platform boundaries still apply.** The proprietary adapter names
   in Matrix's grammar do not prove those implementations were inspected.
   Server implements experimental Stage 1 decision records and Stage 2 action
   records and an activation participant under proposed candidates. The
   participant reports `execution_enabled:false`. Neither stage grants target
   execution. Matrix reconciliation promotion remains a separate authority.
   [Matrix support inventory](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/adapters/build-matrix.md)
   · [Stage 1](../reference/platform-stage1.md) · [Stage 2](../reference/platform-stage2.md)
8. **The remaining negatives and leads need qualification.** Object storage is
   not document-source synchronization; DOCX ingestion is not document output;
   absence of certification evidence is not an audit finding; open-source
   licensing does not prove lower total cost. The comparator's unreported
   history semantics and deployment options remain unknown.

## Matrix submodule decision

**Superseded again, 22 December 2026.** The Matrix source was imported into `matrix/` as ordinary files, not a submodule. Consult it there. See [repository layout and migration status](../../../docs/monorepo.md). The consumer pin described below is unchanged.

**Catalog update, 4 December 2026.** The implemented MCP catalog has six tools; earlier eleven-tool descriptions are superseded by the [operator guide](../ops/mcp.md#tools).

**Superseded, 4 December 2026.** Before this branch merged, the maintainer removed
the submodule. It was used only for reading: no build, test or workflow used it,
and the Server's Matrix tools already resolve Matrix from `MUNARIUM_MATRIX_ROOT` or a
sibling `munarium-matrix` checkout. Its pointer was a further Matrix revision to
maintain, and it had drifted to a Matrix branch commit the release's squash merge
did not keep. Matrix is now consulted in a separate local checkout or at the public
repository. The consumer pin described below is unchanged and remains the Server's
only Matrix revision besides the audited contract extraction. The original decision
follows as recorded.

**Maintainer decision, 3 December 2026.** Matrix is included as a Git submodule
at `matrix/`, using `https://github.com/iokaio/munarium-matrix.git` and tracking
`feat/clearview`. Agents consult Matrix there for connector and structured-evidence
work; when the submodule is not initialized, they use the
[public repository](https://github.com/iokaio/munarium-matrix) when network access
is permitted. Matrix's own `AGENTS.md` governs work inside it. If neither source
is accessible, report the coverage as unverified rather than infer absence.

Server still depends on Matrix only through the versioned wire contract and
consumer pin, never through a crate or filesystem-path dependency. A clean clone
without `--recurse-submodules` must still build and pass Server checks. Checks
requiring a Matrix publisher or test peer must resolve their declared inputs
independently of an initialized submodule; required coverage is not skipped.
Matrix citations in this evaluation remain full, revision-pinned public URLs,
so documentation does not depend on the checkout being present.

The submodule's recorded commit and the publisher revision in
[`matrix_pin.rs`](../../src/munarium-core/src/matrix_pin.rs) are separate pins:
one selects the checkout, the other identifies the exported consumer contract.
Before this Server branch merges, both must move to Matrix's merged `main`
commit through their respective update processes. Regenerate and verify the
[consumer record](../../contract/matrix-consumer/matrix-consumer.json).
Moving the publisher revision also requires changing the pinned checkout ref in
[Server CI](../../../.github/workflows/server-ci.yml) in the same change.
`test_gate_catalog.py` checks that the ref matches the generated pin. Follow the
coupled workflow, gate catalog, baseline and regression-control procedure in
[AGENTS.md](../../../AGENTS.md#server-ci-changes-coupled-files-and-required-preflight).
[Server CI pin check](matrix-switch-receipts.md#server-ci-pin-check)

A squash merge creates a different commit; the feature-branch commit is not the
merged `main` revision and must not remain either landing pin. Historical source
citations continue to identify the revision actually inspected.

This decision supersedes the sibling-only guidance proposal. A separate
repository-discovery manifest is unnecessary for this decision; README and
guidance pointers complement the submodule without duplicating its inventory.

## Work packages

P0 protects existing delivery and makes the claimed distinction measurable; P1
improves evidence portability; P2 adds workflow reach after the prerequisites pass.

| Package | Priority | Recommendation and rationale | Owning repository | Scope boundary | Main risk |
|---|---|---|---|---|---|
| 1. MCP | P0 | Finish existing MCP qualification and prepare the deferred memory profile so agents can read history and propose governed claims. | Munarium owns Server memory authority and catalog. Matrix owns separately scoped changes to its MCP profile or interoperability tests. | Keep the existing endpoint and eleven-tool v1.5 gate. Gate proposed writes on lineage authority. | Lineage authority widening or duplicate writes during recovery. |
| 2. Evaluation | P0 | Extend the live harness to harder Server histories, Matrix materialization, sealed results and reconciliation, and MCP memory cases. | Munarium owns the campaign, grading and Server checks. Matrix owns producer fixtures, adapter/reconciliation conformance and live-Server tests. | Use the frozen internal baseline and existing connectors. Limit claims to observed results. | Fixture leakage or a heuristic score presented as semantic proof. |
| 3. Citations | P1 | Standardize span and cell provenance so evidence survives downstream presentation. | Matrix owns structured-source identity and its producer contract. Munarium owns extracted-document locations, evidence consumers, public DTOs and SDKs. | Report available precision, preserve historical artifacts and authorize downloads independently. | False precision after extraction or source changes. |
| 4. Compliance | P1 | Assemble compliance-readiness evidence with explicit operating responsibilities. | Each repository owns its control evidence. The Munarium readiness page links both and keeps operational records with their owners. | Document readiness with existing controls intact. Certification requires independent assessment. | Engineering tests mistaken for sustained organizational controls. |
| 5. Connectors | P1 reuse, P2 additions | Qualify existing Matrix landing and materialization first. Add one direct document-store or licensed-feed integration for an unmet need. | Matrix owns source adapters, synchronization, checkpoints and connector documentation. Munarium owns generic receiving API, authorization and retention extensions. | Keep the pilot to one needed integration and honor source ACLs and content rights. Exclude content resale. | Stale permissions, incomplete synchronization or exceeded content rights. |
| 6. Exports | P1 packaging, P2 Office | Package canonical evidence safely before adding Office rendering. | Matrix owns canonical evidence production. Munarium owns the consumer package over public REST/gRPC wire shapes and client SDKs. Office rendering stays outside the shipped `/mmctl`. | Reuse canonical CSV. Keep the scope to portable evidence and exclude analyst grids, chat workspaces and add-ins. | Active document content, lost provenance and copies that cannot be revoked. |
| 7. Packaging | P2, discovery only | Evaluate a marketplace procurement route alongside existing licensing and support. | Munarium holds the proposal. Each component's packaging stays with its owner. | Compare procurement options without setting prices or committing to a listing, billing service, release or support terms. | Unowned support obligations or usage mistaken for billable consumption. |

### 1. MCP: qualify the existing surface, then extend memory authority

**Scope and phases.** First close the existing A1–A9 and Phase 5 receipts on the
named v1.5 candidate, preserving its eleven tools, both protocol revisions,
default-off behavior, native-result envelopes, durable audit and spend limits.
The first read slice is `memory_get_head`, `memory_read_facts` (with
`as_of_seq`), `memory_compose_context` (budget-bounded), `memory_get_claim` and
`memory_list_findings`. Add `memory_propose_claim` once lineage read/write
authority, optimistic head checks and replay behavior are defined. A
`disputed` status with findings is a completed governed outcome.
`memory_list_promises`, `memory_open_promise` and `memory_fulfill_promise`
remain deferred. [mcp-analysis.md §11.1](mcp-analysis.md#111-governed-memory-tools)

**Components and compatibility.** Extend the existing
[dispatcher](../../src/munarium-server/src/mcp_tools.rs),
[admission/recovery store](../../src/munarium-server/src/mcp_store.rs),
[access crate](../../src/munarium-access/src/lib.rs),
[REST token issuer](../../src/munarium-server/src/tokens_api.rs),
[REST handlers](../../src/munarium-server/src/rest.rs),
[gRPC token issuer](../../src/munarium-server/src/grpc_platform.rs) and
[`IssueAccessTokenRequest`](../../proto/mmp/v1/admin.proto). Reuse
[ledger semantics](../../src/munarium-core/src/ledger.rs) and
[claim DTOs](../../src/munarium-api-types/src/lib.rs). The proposed `memory.read`
and `memory.write` scopes and permitted-lineage claim in the existing plan are
working names. An absent lineage list must grant no lineage access. Any
permitted-lineage token claim requires REST/gRPC parity. Today's native typed
gRPC handlers refuse capability JWTs, so the contract decision must explicitly
address gRPC admission and parity. Preserve existing static-token behavior and
keep MCP callers on attenuated authority.
[grpc.rs](../../src/munarium-server/src/grpc.rs)
· [Authority audit](../security/authority-audit.md)

The proposal requires an idempotency key and an effective `expected_head`,
including a defined empty-lineage case. A contract decision must specify how the
MCP `operation_key` receipt in `mcp_operations` maps to native
`Idempotency-Key` replay for `POST /v1/versions/{id}/claims`. It must also
define the bounded, content-free receipt shape covering claim ID, status,
`head_seq` and finding references. Reuse the existing MCP tables where the
decided contract permits. The existing transport suffices.
[MCP migration 0070](../../src/munarium-store-pg/migrations/0070_mcp_endpoint.sql)

**Verification and acceptance.** Extend
[mcp_tests.rs](../../src/munarium-server/src/mcp_tests.rs) and
[ledger conformance](../../conformance/SCENARIOS.md) with wrong tenant/lineage,
narrowed or revoked capability, unlisted direct calls, current versus pinned
facts, post-pin corrections, disputed proposals, head conflict, lost response,
cross-replica recovery and duplicate retry. Removing a lineage check or replaying
a write must fail a control. Reads must preserve pins and provenance; writes must
append at most once and retain findings. No new model calls are implicit. Update
the existing MCP design, [operations guide](../ops/mcp.md), native API/error docs
and client qualification record. Accept only after native and MCP meanings agree
and old native callers retain their contract. Open decisions: lineage inheritance,
token representation, scope names, replay retention and how this future profile
coexists with `platform-v1`, which currently refuses MCP enablement.

Matrix's MCP module exposes reviewed query assets and sealed results. Server
owns the proposed memory tools. Document which endpoint a client connects to and
qualify each protocol/authority profile separately. Use Server's own receipts
for ClearView qualification. Any upgrade to Matrix's MCP profile remains
separate Matrix-owned work.
[Matrix MCP module](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-server/src/mcp.rs)

### 2. Evaluation: demonstrate the ledger distinction

**Scope and phases.** The existing live harness covers six families of fictional
histories. Local live qualification 001 rejected the D6 usefulness criterion
after Munarium and conventional retrieval each answered 60 of 60 histories
correctly. Preserve that rejection and keep the conventional baseline at least as
strong.
[Local live qualification 001](../../conformance/results/README.md#local-live-qualification-001)
· [Frozen evaluation](../guides/frozen-evaluation.md)

Use a new D6 decision to preregister a harder held-out task population. Extend
cases involving accepted values, conflicting disputed proposals, authorized
corrections, reads before and after corrections, and later access revocation.
Exercise native ledger enforcement independently of generated answers. Compare
retrieval alone as an internal baseline with retrieval plus governed facts over
the same frozen inputs and budgets. Include Matrix Mode A idempotent
materialization, Mode B exact decimals, row identity and truncated-result refusal,
and Mode C shadow findings, promotion and rollback by supersession. Add MCP memory
cases once the profile exists. Qualify these paths before funding new connector
breadth.

**Components and compatibility.** Reuse
[frozen_eval.py](../../../scripts/frozen_eval.py),
[p13_local.py](../../../scripts/p13_local.py),
[p13_live.py](../../../scripts/p13_live.py),
[p13_cases.py](../../../scripts/p13_cases.py),
[p13_report.py](../../../scripts/p13_report.py),
[the grader](../../../docs/lab/example/grade.py),
[ledger scenarios](../../conformance/SCENARIOS.md) and
[record schemas](../../conformance/results/records.schema.json).
Extend the corresponding script tests and indexed public result records. Keep
scoring outside Server crates. A changed receipt/manifest format gets a versioned
reader path; do not rewrite old records or relabel pilots as qualification. No
Server wire or database migration is expected. Dependencies are existing Python
tooling and isolated local services; paid models are not prerequisites.

Extend Matrix-owned fixtures with registered scenarios that regenerate the
conformance table, and extend the live Server tests. Pin both service artifacts
and the consumed contract. The existing ClearView transfer evidence informs the
cases. Collect fresh receipts on the next candidate.
[Matrix conformance registry](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/conformance/SCENARIOS.md)
· [Live Server tests](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/tests/live_server.rs)
· [ClearView transfer evidence](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/clearview-transfer.md)

**Verification and acceptance.** Require exact assertions on claim status, sequence,
supersession, persisted findings, actor attribution and current authorization.
Negative controls overwrite history, drop disputes, ignore the pin, substitute
current source bytes and leak revoked data; each must fail. Freeze independent
history splits, expected evidence, configurations, thresholds and grader identity;
keep answer keys outside uploads, mounts and searchable prefixes. Report semantic
outcomes separately from citation coverage, transport success, latency and cost;
unknown usage stays unknown. Scripted recording checks do not prove Server or
model quality. Run script unit tests, ledger conformance and the selected live
tiers; document scope in the frozen-evaluation guide and results index. Acceptance
requires repeatable raw records and receipts with failures/unexecuted cases intact.
The new D6 decision must set the population, useful effect and mandatory controls
before preregistration of a qualifying campaign.

### 3. Citations: preserve exact spans and cells

**Scope and phases.** Inventory the existing pinned chunk offsets, checked-answer
references and sealed row identities before defining an optional locator profile.
For text, distinguish an answer span from its supporting source span, including
offset units and extraction identity. For spreadsheets, bind workbook content
hash, sheet identity and cell/range coordinates; for structured evidence, retain
sealed artifact, row key and column identity. Record whether a cited value is
literal, a stored formula or a cached result. Do not silently calculate formulas
or infer coordinates from flattened text. Then qualify extraction, transport and
rendering against the same pinned source bytes.

**Components and compatibility.** Extend
[munarium-extract](../../src/munarium-extract/src/lib.rs),
[provenance.rs](../../src/munarium-retrieval-pg/src/provenance.rs),
[retrieval types](../../src/munarium-core/src/retrieval.rs) and
[API types](../../src/munarium-api-types/src/lib.rs). Preserve provenance
metadata in [Datastore artifacts](../../src/munarium-datastore/) on both build
paths. In direct builds, [direct.rs](../../src/munarium-retrieval/src/direct.rs)
converts build chunks to `PreparedChunk` and passes them to `direct_index`.
In mirror builds, [export.rs](../../src/munarium-retrieval-pg/src/export.rs)
reads `chunk_provenance` into `ExportedChunk`, and
[mirror.rs](../../src/munarium-retrieval/src/mirror.rs) converts those chunks
to `PreparedChunk` for the Datastore writer. Account for the checked answer,
query and session citation producers.
[answers_api.rs](../../src/munarium-server/src/answers_api.rs)
· [query_api.rs](../../src/munarium-server/src/query_api.rs)
· [sessions_api.rs](../../src/munarium-server/src/sessions_api.rs)

Existing location metadata can host a versioned optional locator once its
semantics are settled. Apply the shared contract process to any MMP or artifact
identity change. Old indexes report unavailable granularity, and rebuilding
creates a new index. Reuse metadata storage where possible and update the
[retention inventory](../../retention/inventory.json) for any new persisted
field or metadata key. Preserve the [embedded Datastore](../embedded-support.md)
SemVer and MSRV guarantees, including the frozen `PreparedChunk` fields. Any
spreadsheet parser must respect `munarium-extract`'s no-unsafe and
bounded-inflation rules and pass license and static-container compatibility
review.

Matrix already owns structured row identity, typed columns and derivations over
sealed cells. Reuse those in the locator profile. Add any new structured-source
locator to Matrix's result types, sealer and versioned contract, with proto
round-trip checks in the drift suite. Server consumes the published source
identity through its existing evidence provider and DTOs.
[Matrix result types](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/result.rs)
· [Sealer](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/evidence.rs)
· [Versioned contract](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/contract/README.md)
· [Proto drift suite](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-proto/tests/drift.rs)

**Verification and acceptance.** Test Unicode byte/scalar offsets, repeated text,
normalization, missing locations, renamed sheets, merged cells, formula/cached
value differences, source replacement, denied originals and truncated tables.
Forged offsets, mismatched hashes and unknown row/column IDs must be rejected;
unresolvable precision must remain unknown. Run extraction/provenance tests,
artifact round trips, answer tests and REST/gRPC/SDK compatibility checks. Update
[file-reference documentation](../guides/collection-vocabularies.md),
[model evidence](../concepts/model-evidence.md) and the API references. Acceptance means a
consumer can resolve each supported locator against the pinned authorized bytes,
while old callers and indexes retain their meaning. Open decisions: supported
spreadsheet formats, locator version, coordinate convention, formula semantics,
OCR uncertainty and whether answer-span validation is deterministic or advisory.

### 4. Compliance: turn engineering evidence into a readiness record

**Scope and phases.** First inventory controls and gaps, then assign evidence
owners and operating periods, then consider an independent readiness assessment.
The initial mapping is a proposed worklist, not an authoritative interpretation
of standards or an assertion that any control is satisfied:

| Evidence starting point | Candidate control topics | Evidence still needed |
|---|---|---|
| [Security posture](../security-posture.md), [authority audit](../security/authority-audit.md) | SOC 2 logical access; ISO 27001 access and identity controls | Deployment boundary, identity-provider practices, access reviews and operating samples. |
| [CI](../../../.github/workflows/server-ci.yml), [security policy](../../../SECURITY.md), [validation](../guides/validation.md) | Change control, vulnerability management and secure development | Organizational ownership, incident exercises, remediation records and coverage over time. |
| [Retention](../ops/retention-inventory.md), [backup/restore](../ops/backup-restore.md) | Confidentiality, retention and availability | Approved retention obligations and restore/drill evidence for the actual service boundary. |
| [Model evidence](../concepts/model-evidence.md), [frozen evaluation](../guides/frozen-evaluation.md), [accounting](../guides/monetary-accounting.md) | ISO 42001 AI governance, evaluation, oversight and supplier responsibilities | Defined AI-system scope, risk/impact assessment, accountable oversight and operational monitoring. |

**Components and compatibility.** A future indexed readiness page under
`server/docs/` should reference these maintained sources and sanitized receipts,
with owner, control edition, applicability, design evidence, operating evidence,
gap and review date per row. Keep confidential audit material outside the public
repository. No runtime dependency, wire change or migration is expected. If the
assessment identifies a code defect, scope and validate it as a separate change.
An appropriately scoped human assessor must validate the mapping against the
applicable standards and engagement; that dependency is not met by this document.

**Verification and acceptance.** Run documentation, link and private-material
checks, verify each referenced receipt's identity and distinguish control design
from operation. Account for the documented best-effort native interaction capture
versus durable MCP admission, opt-in revocation and deployment-owned authentication.
A missing receipt or operating period remains a gap. Acceptance is a traceable,
reviewable inventory with explicit shared responsibilities, not a certificate.
Open decisions: assessed entity/service boundary, standard editions, control owners,
evidence retention, assessment period and separately authorized assessor budget.

For a service boundary that includes Matrix, add its source-role checks,
adapter capability/refusal inventory, execution journal and promotion decisions.
Attribute Matrix operator controls to Matrix, keep evidence for Server controls
with Server, and disclose that the proprietary adapters were outside the
inspection. A Server-only assessment covers Server's own controls.
[Matrix architecture](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/architecture.md)
· [Reconciliation guide](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/guides/mode-c-reconcile.md)

### 5. Connectors: reuse Matrix first, extend it for a demonstrated gap

**Scope and phases.** P1 qualifies an existing filesystem landing export through
Matrix materialization and Server retrieval, using fictional records, declared
types/keys and separate exports/principals for authorization classes. This needs
neither a new connector framework nor a cloud run. Exercise a supported relational
source where the use case needs live queries. P2 selects one unmet direct
document-store or licensed-feed need and specifies source identity/version,
ACL/entitlement mapping, denial/deletion events and cursor behavior before adding
an adapter. Customer-entitled CSV/JSONL feeds may already fit landing; access to
those bytes does not itself grant retention or redistribution rights.

**Matrix-owned implementation.** Reuse or extend
[the landing adapter](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter-landing/src/lib.rs),
[SourceAdapter and capability declarations](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter/src/lib.rs),
[asset validation](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-types/src/validate.rs),
[adapter registration](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-server/src/adapters.rs),
[sync workers](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/sync.rs) and
[Server client](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-server-client/src/lib.rs).
Connector-specific networking, secrets resolution, source cursors and recovery
belong in Matrix. Any new persistent state uses additive migrations in its
`src/munarium-matrix-store/migrations/`; reuse existing job/checkpoint handling
where it fits. Review provider dependency pins, provenance and licenses.

The present adapter interface returns typed records. A binary-document source
must not pretend that flattening a file into a row preserves attachment, locator
or ACL semantics. Decide whether a compatible Matrix-owned document-source
interface and worker are needed, then specify them before implementation.
`SourceAdapter` is a public API used by external adapters; breaking it requires
the major-version process. New asset kinds and fields also need compatibility
review. Matrix remains read-only toward customer sources and calls no model
provider. Optional fact promotion uses its existing shadow/reconcile/promote
path, not an automatic side effect of document sync.

**Server-owned integration and wire impact.** Existing
[ingestion](../../src/munarium-server/src/ingest_api.rs),
[source retention](../../src/munarium-server/src/source_retention_api.rs) and
[evidence providers](../../src/munarium-server/src/evidence_providers.rs) remain
the receiving boundary. Server's object stores hold bytes, while Matrix owns
source-specific connectors. Add Server code only for a demonstrated generic API
or policy gap. `POST /v1/source-retention` requires a static tenant `mgmt` token.
Keep that credential with the tenant operator and use a separate identity for
Matrix. Automated deletion or ACL-denial propagation from Matrix needs a new
attenuated, collection-scoped denial capability with a hub decision and contract
export, or an operator-side workflow.
For shared identity, locator or ACL semantics, Matrix owns the contract export
and Server applies the resulting changes to its native APIs and SDKs where
affected. The initial reuse pilot uses existing wire and storage contracts.
[Matrix publication](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/contract-publication.md)

**Verification and acceptance.** In Matrix, register adapter/worker conformance
for replay, partial upload, checkpoint advancement, renamed sources, manifest
hash/type drift, truncation, declared projection and unavailable capabilities.
For a direct connector, add ACL removal, token rotation, throttling, attachment
replacement and tenant-mix-up fixtures. Watermark-only adapters must continue to
disclose that they cannot detect deletion; do not grant them change-feed semantics
by documentation. Landing class separation must not be described as arbitrary
per-document ACL support. For either denial workflow, test retention and
retrieval after a deletion or ACL change, including reads of pinned history.

Run Matrix's selected gates, including adapter scenarios, boundaries,
contract/proto drift, documentation checks and the relevant live-Server tier.
[Matrix contributor guidance](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/AGENTS.md)

Run Server gates for any receiving change. Update Matrix's adapter inventory,
Mode A guide and operator docs. Server guides link the owner and explain receiving
configuration. Acceptance starts with a reproducible existing-path receipt.
An idempotent direct-connector pilot follows only if required and discloses
coverage and denial lag. Open decisions include the unmet source, document
interface, ACL mapping, content-rights owner, lag bound and support owner.

### 6. Exports: carry evidence into existing Office workflows

**Scope and phases.** P1 packages existing Matrix canonical CSV, typed rows and
manifests with authorized Server answers; it does not create a replacement
serializer. P2 adds spreadsheet and document outputs with citation notes and
footnotes. Defer presentation generation until a concrete requirement justifies
it. A package binds source and index/artifact identities, relevant ledger
sequence, claim status, supported locators and completeness limits. Historical
sequence and extraction time are separate fields. Use the locator profile from
package 3 for cells and report unavailable cell precision in older inputs.

**Components and compatibility.** Matrix retains ownership of
[canonical CSV and sealing](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/evidence.rs),
[logical identity](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/canon.rs) and
[record-document rendering](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/render.rs).
Its configuration-bundle export serves administrators. Build Munarium's consumer
package on authorized results from the public REST/gRPC wire shapes and the
[client SDKs](../../../clients/README.md). If Rust code needs shared DTOs, move
them into [munarium-api-types](../../src/munarium-api-types/src/lib.rs). Server's
answer and evidence implementations identify the sources of those results.
[answers_api.rs](../../src/munarium-server/src/answers_api.rs)
· [query_api.rs](../../src/munarium-server/src/query_api.rs)
· [sessions_api.rs](../../src/munarium-server/src/sessions_api.rs)
· [evidence_api.rs](../../src/munarium-server/src/evidence_api.rs)

Reuse canonical Matrix evidence and existing authorized reads. Keep the chunk
exporter internal. Place Office rendering in a separate tool or package, or
behind a non-default feature excluded from the `/mmctl` binary shipped in the
distroless Server image. Keep rendering outside the Server request path and
prefer a maintained library that supports neither macros nor execution of
external document content. The first versioned export manifest defines a new
artifact format alongside MMP and existing datastore artifacts, with no expected
Server migration or wire change. A later hosted export queue needs its own
authority model, retention, storage and cancellation design.
[Dockerfile](../../Dockerfile)

**Verification and acceptance.** Round-trip fictional JSON/CSV and Office fixtures;
check all citation targets, exact decimals, null versus empty values, row IDs,
Unicode, escaping, truncated/refused evidence and mixed access. Neutralize formula
injection, external links and active content in the presentation artifact, not by
rewriting sealed canonical bytes. A transformed artifact gets its own byte hash
and a manifest binding it to the original evidence identity.
Never embed credentials or treat an original-file reference as a download grant.
Recheck permission at export time; document that a downloaded copy cannot be
revoked by Server. Verify deterministic manifest fields and inspect rendered
documents in a qualified reader; round-trip parsing alone does not qualify layout.
Run exporter tests, client compatibility and documentation checks; update the CLI,
SDK and file-reference guides with supported formats and limits. Acceptance is a
bounded export that faithfully preserves status, pins and resolvable evidence,
including explicit absence of unsupported precision. Open decisions: first format,
consumer application versions, maximum size, library license and redistribution
rights for customer-entitled content.

### 7. Packaging: assess marketplace procurement without committing to it

**Scope and phases.** Prepare a non-binding procurement comparison: existing
self-hosted open source, separately supported subscription, and a possible
marketplace transaction. Establish who operates the service, support boundary,
license, entitlement and billing unit before preparing any listing candidate.
The comparator's reported marketplace route motivates discovery, not copying its
commercial terms or assuming a platform listing exists for Munarium.

**Components and compatibility.** Use [SUPPORT.md](../../../SUPPORT.md),
[container packaging](../../CONTAINER.md),
[deployment guidance](../ops/deployment-runbook.md) and
[monetary accounting](../guides/monetary-accounting.md) as evidence. Support policy
and release/signing settings remain maintainer-controlled. Initial work is a
proposal for commercial/legal review, with no source dependency, wire change or
migration. Internal provider-usage accounting is not automatically billable
customer consumption; any future metering adapter needs an independently specified
ledger and reconciliation contract.

**Verification and acceptance.** Check package and license descriptions against
the actual build and support policy. Use synthetic pricing and entitlement examples,
including duplicate and missing usage, to expose unresolved responsibility; do
not publish a tariff. Documentation/private-material gates apply to a saved
proposal. Acceptance is a maintainer decision with explicit cost ownership,
procurement fit and unresolved liabilities. Open decisions: marketplace category,
seller/operator, billing basis, support obligations, tax/legal review and budget.

## Sequencing and authorization

The ClearView plan defines v1.5 scope and its release receipts, including Phase 2
disclosure, Phase 3 containment and Phase 5 MCP qualification. Complete the
existing MCP qualification first, with admission, recovery and shared authority
and accounting contracts in place. Prepare the memory decision and benchmark
fixtures alongside current work. Schedule the deferred governed-memory MCP
profile after v1.5 unless maintainers explicitly amend the release plan.
[ClearView plan](README.md)

Locator design and a compliance evidence inventory can proceed independently as
proposals. Qualify existing Matrix materialization, query and reconciliation
through the M1 transfer and consumer-pin work. Retain legacy entry points until
its receipts pass. Package the existing evidence format at P1. New workbook
coordinates and Office rendering wait for the locator contract. A P2 direct
document-store or feed connector needs an unmet use case, an agreed ACL and
entitlement policy and an authorized source.
[M1 transfer and consumer pin](matrix-switch-receipts.md)
· [Matrix's transfer inventory](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/clearview-transfer.md)

The submodule was removed on 4 December 2026. The consumer pin and CI publisher
checkout now select the merged Matrix 1.5.0 commit; the audited extraction remains
separate. Qualify one additional
connector and one Office format before widening either. Marketplace discovery
depends on a defined support and operator boundary. New v1.5 gates require an
explicit amendment to the release plan.
[Server CI pin check](matrix-switch-receipts.md#server-ci-pin-check)

Every package preserves tenant isolation, capability attenuation, collection
levels and compartments, per-user attribution and declared query scopes.
Current authorization and source-denial policy apply to historical reads.
Corrections append. Existing claims, findings, contract versions, golden vectors
and pinned indexes remain readable. HTTP, database, provider, connector and
rendering dependencies stay outside the kernel. Matrix remains a wire peer.
[AGENTS.md](../../../AGENTS.md) · [munarium-core](../../src/munarium-core/Cargo.toml)

Shared semantic changes require a hub decision before consumer implementation.
The owning publisher then exports a versioned contract, and consumers re-vendor
it. Use the publisher and generator to update vendored contracts and generated
clients. Use optional fields or an explicitly negotiated profile. An old reader
that ignores a field supplies no evidence of support. Check old SDK readers
before adding a closed enum variant. [Contract ownership](../../contract/README.md)
· [Wire compatibility](../reference/wire-compatibility.md)
· [ClearView compatibility](README.md#v14-compatibility)

All persistence changes are additive. Apply new Server migrations in
munarium-store-pg and retain applied files. Qualify old data and rollout and
restore behavior. Pure adapters should need no Server migration. If durable
state becomes necessary, design its schema, ownership and retention rules before
implementation. [Server migrations](../../src/munarium-store-pg/migrations/)

For implementation, run focused unit tests and the relevant PostgreSQL,
black-box, platform and cluster tiers. Include explicit `--ignored` selection
where required to run database coverage. Wire changes need REST/gRPC and all
four SDK conformance checks. Artifact changes need hash, golden-vector and
old-index checks. [Validation guide](../guides/validation.md)
· [Server CI workflow](../../../.github/workflows/server-ci.yml)

Before pushing Server changes, run from `server/`:

```console
python tools/gate_catalog.py runner.regression catalog.regression catalog.equivalence format
```

CI orchestration changes also require the coupled workflow, gate catalog and
baseline audit and the regression controls specified in AGENTS.md. Run
`docs_coverage`, the root documentation link checker, the private-material scan,
the root license and client compatibility checks, and `git diff --check` for
these packages. Report any check with missing prerequisites as unavailable.

Stage 1 authorization covers its named experimental platform work, shared
decisions and candidate preparation. Preserve authenticated service transport,
proposed contract status and inactive candidates within that packet. Server
implements experimental Stage 1 decision records and Stage 2 action records and
an activation participant under proposed candidates. The participant reports
`execution_enabled:false` and neither stage grants target execution. Human
contract acceptance remains separate. This evaluation relies on the local
guides for the implemented boundary.
[Stage 1 authorization](../../../AGENTS.md#stage-1-development-authorization)
· [Stage 1 decision records](../reference/platform-stage1.md)
· [Stage 2 action records and activation](../reference/platform-stage2.md)

The work packages propose scope and ownership. Existing scoped implementation
authority applies. Broader work, including Matrix changes and qualification
campaigns, requires its own maintainer scope decision. Commits, paid resources,
releases, publication, deployment, listings, billing operations, production
credential operations and Azure runs require separate authority. Before
scheduling a qualification environment, record its owner, availability, cost
authority and expiry. This document adds no runtime code, wire contract,
migration or CI change.

## Open questions for maintainers

1. Which first consumer workflow needs history-aware memory, and which measurable
   failure would justify prioritizing it over remaining ClearView evidence?
2. Should the deferred memory profile ship in the next minor release, and what
   lineage attenuation/inheritance and authority-mode boundary should govern it?
3. Which locator semantics and first spreadsheet format are required, and how
   should unsupported precision be displayed by clients?
4. Which need cannot be met by Matrix's existing SQL/landing adapters and Mode A
   materialization? If a document-store connector is needed, which ACL mapping,
   document interface, denial-lag bound and Matrix support owner make it viable?
5. Which consumer needs an Office format beyond existing typed/CSV evidence, and
   which retention/redistribution policy governs the derived file?
6. Which entity and service boundary would an assurance assessment cover, who
   owns operating evidence, and is an assessment budget separately authorized?
7. What harder held-out population, useful effect and mandatory controls should
   a new D6 decision preregister for the expanded live harness, including Matrix
   Modes A/B/C and MCP memory, while preserving the conventional baseline and
   prior rejection? Who approves preregistration and any paid or external
   qualification?
8. Does marketplace procurement solve an observed buying constraint, and who
   would own the commercial, operational and billing obligations?
