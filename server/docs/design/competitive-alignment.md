# Competitive alignment for governed memory

**Status: Proposed.** Maintainer evaluation and design plan, 3 December 2026.
Repository evidence was inspected on `feat/clearview` at
`9948345d1d148525f644bc4b8bc5e6da9cf73ca0`, with the clean Matrix
`feat/clearview` checkout at `79aa8c573011e8095c171dc532b01f19a6ecda63`.
Matrix inspection used tracked public files only, without builds or writes.
The evaluation remains Proposed; the repository-linking decision below is accepted.
The remaining proposals add no release commitment or implementation authority.

## Purpose and scope

Prioritize integrations that make governed memory useful inside existing analyst
workflows while preserving Munarium's infrastructure role. The comparable analyst
platform is deliberately unnamed. It serves finance and legal analysts; Munarium
serves applications that need governed memory, retrieval and evidence. Their
overlap is real but partial. An analyst application and its memory infrastructure
need not be substitutes.

All comparator capabilities, availability dates, certifications and prices below
are **unverified third-party estimates or summaries of marketing claims**, supplied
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
| Core model | Analyst SaaS: spreadsheet-style document grid, chat assistant, reusable agents/skills and project workspaces. | Governed-memory service with shapes, runbooks, sessions and an operator console; the [architecture](../architecture.md) separates kernel, orchestration and interfaces. | **Out of scope:** recreating the analyst application. Integration is useful. |
| Retrieval | Iterative, multi-agent decomposition positioned as a replacement for conventional retrieval-augmented generation. | Hybrid retrieval and provenance are explicit in [retrieval types](../../src/munarium-core/src/retrieval.rs); [checked answers](../guides/collection-vocabularies.md) and [ClearView inference](../guides/inference-endpoints.md) add distinct capabilities. Semantic indexing/reranking is opt-in; the existing hash path remains the default. | **Parity:** retrieval purpose; no quality or architectural superiority established by marketing terminology. |
| Citations | Sentence and cell citations, including spreadsheet notes. | [Pinned chunk provenance](../../src/munarium-retrieval-pg/src/provenance.rs) carries exact text offsets when resolvable and page/paragraph locations. Matrix's [evidence manifest](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/contract/evidence-manifest.schema.json) and [result types](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/result.rs) retain typed columns, stable row IDs, hashes and coverage; [Server model evidence](../model-evidence.md) preserves those row references. | **Parity:** checked passages and typed row/cell evidence. **Gap:** answer-span bindings and original-workbook sheet/cell coordinates with Office presentation; a sealed result cell is not a spreadsheet source coordinate. |
| Memory/history | No ledger, correction or point-in-time semantics identified in the supplied analysis. | [Ledger resolution](../../src/munarium-core/src/ledger.rs) and [conformance scenarios](../../conformance/SCENARIOS.md) cover supersession, disputed claims and sequence-pinned views across a lineage. | **Lead:** explicit, testable historical semantics. Comparator support remains unknown. |
| Governance | Roles, audit logs, directory provisioning and information barriers. | [Server security](../security-posture.md) and [write-path policies](../ops/governance-policy-upgrade.md) combine with Matrix's [declared source capabilities](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter/src/capabilities.rs), scoped reads, denied columns, coverage and [promotion-gated reconciliation](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/guides/mode-c-reconcile.md). [Platform records](../platform-stage1.md) remain experimental and decision-only. | **Lead:** explicit governed reads and state transitions; **gap:** no demonstrated packaged directory-provisioning equivalent. Source policy support varies by adapter; do not claim universal enterprise-control superiority. |
| Structured data | Warehouse connectors. | Matrix implements three relational adapters, immutable landing exports, reviewed query contracts and native aggregate views; see its [adapter inventory](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/adapters/build-matrix.md) and [query path](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/query.rs). The [asset grammar](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-types/src/assets.rs) also names proprietary warehouse/semantic adapters, but the open build refuses unavailable adapters rather than supplying them. Server consumes [wire evidence](../../src/munarium-server/src/evidence_providers.rs). | **Parity:** implemented structured-source integration; a distinct governed-query and evidence foundation. Proprietary breadth and comparative performance remain unverified. |
| Licensed content | Roughly seven financial/research feeds. | Matrix's [landing adapter](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter-landing/src/lib.rs) can ingest appropriately typed, customer-entitled exports through a declared manifest. Its [public adapter interface](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter/src/lib.rs) supports source extensions. Neither the inspected adapters nor [support terms](../../../SUPPORT.md) establish licensed research subscriptions or native financial-feed integrations. | **Gap:** feed-specific integration and content rights, not an absent ingestion foundation. Content resale remains **out of scope**. |
| Document stores | Roughly six enterprise sources spanning content management, file sharing, data rooms and relationship systems. | Matrix reads immutable CSV/JSONL exports from local files or a cloud blob container and [materializes records into governed documents](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/sync.rs). Server separately stores raw bytes and extracts documents through [source stores](../guides/source-stores.md). The [Matrix inventory](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/adapters/build-matrix.md) does not establish arbitrary document-library crawling, binary attachment sync or enterprise ACL change feeds. | **Parity:** file/export ingestion and governed record materialization. **Gap:** direct enterprise document-store integration; do not confuse record documents with general document-library support. |
| Outputs | Office documents, spreadsheets and presentations, plus add-ins. | Matrix already produces [canonical CSV with evidence manifests](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/evidence.rs), [Markdown record documents](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/render.rs) and [configuration bundles](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-server/src/admin/configure.rs). Server exposes [answers](../../src/munarium-server/src/answers_api.rs) and [evidence reads](../../src/munarium-server/src/evidence_api.rs). These are different artifacts from Office deliverables; no Office generator was found in either inspected source tree. | **Parity:** structured evidence outputs. **Gap:** safe, analyst-ready Office presentation and export packaging, not first-time CSV generation. |
| Integration surface | An API and MCP server reportedly available from 1 October 2026 for external chat clients. | Server has [REST](../api/rest.md), [gRPC](../api/grpc.md), [four SDKs](../../../clients/README.md) and the default-off ClearView [eleven-tool MCP catalog](../ops/mcp.md#tools). Matrix independently implements [asset-derived MCP tools](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-server/src/mcp.rs), REST and a [streaming query RPC](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/proto/matrix/v1/matrix.proto). Its MCP revision is `2025-03-26`, distinct from Server's two revisions. | **Parity:** existing APIs and MCP surfaces. **Gap:** deferred Server memory capabilities and qualification of specific client/service combinations; do not merge the catalogs or assume protocol equivalence. |
| Models | Multiple frontier-model providers. | [Provider configuration](../../README.md#what-is-built-and-what-is-not) supports customer credentials and a [local generation/embedding endpoint](../guides/ollama.md). [Inference enrollment](../guides/inference-endpoints.md) is separate from completion-provider selection. | **Parity:** provider choice; **lead:** documented local option. No claim of arbitrary-model compatibility. |
| Deployment | SaaS with US/EU regions and dedicated tenancy; no customer-controlled deployment found in the supplied analysis. | [Container setup](../../CONTAINER.md), [deployment runbook](../ops/deployment-runbook.md) and [source stores](../guides/source-stores.md) support self-hosting. The [capability record](../../README.md#what-is-built-and-what-is-not) explicitly limits infrastructure qualification. | **Lead:** customer-operated deployment; absence of comparator self-hosting remains unverified. |
| Security/compliance | Reported SOC 2 Type 2, ISO 27001 and ISO 42001 credentials. | [Security posture](../security-posture.md), [authority audit](../authority-audit.md), [retention inventory](../ops/retention-inventory.md) and [security policy](../../../SECURITY.md) provide engineering evidence. No corresponding certification/attestation was identified in these sources. | **Gap:** independently assessed organizational and operational assurance. Code controls are not certification. |
| Licence/cost | Quote-only subscriptions, annual minimum, custom-scoped API access and a marketplace usage-billing route; estimates below. | [Apache-2.0 licence](../../../LICENSE) and a separate proprietary subscription/support offer in [SUPPORT.md](../../../SUPPORT.md). Hosting, inference, integration and operations still cost money. | **Lead:** open-source licensing and deployment choice; total-cost advantage is unproven. **Gap:** no verified marketplace procurement offer. |
| Services | Forward-deployed engineers. | [Support policy](../../../SUPPORT.md) distinguishes community assistance without response commitments from separately contracted support. It establishes no equivalent embedded delivery service. | **Gap:** demonstrated service offering; staffing commitments are **out of scope** here. |

The supplied price estimates are approximately USD 3,000–3,500 per consumer seat
per year, USD 10,000 per builder seat per year (another estimate is USD 15,000 per
licence), and mid-to-high six figures annually for an enterprise platform. They
are unconfirmed, quote-only estimates with a reported one-year minimum; API
and MCP scope is custom. The reported marketplace usage billing is a separate
procurement description, not evidence that these seat estimates convert to a
usage tariff. None is a Munarium pricing target or a reliable savings baseline.

## Corrections to the supplied analysis

1. **“No MCP endpoint and none planned” is wrong on this branch.** The
   [MCP design](mcp-analysis.md), [ClearView Phase 5](README.md#phase-5-offer-governed-mcp-query-tools),
   [endpoint](../../src/munarium-server/src/mcp.rs),
   [tool dispatcher](../../src/munarium-server/src/mcp_tools.rs) and
   [tests](../../src/munarium-server/src/mcp_tests.rs) establish both the plan and
   implementation. The [implementation ledger](implementation-ledger.md) records
   local qualification and remaining release evidence. This is not a claim that
   every client or the final release candidate has qualified.
2. **The three suggested MCP tools are already accounted for.** Provenance-bearing
   retrieval maps to `search_collection`, `ask_collections` and `ask_session` in
   the existing catalog. Claim proposal maps to deferred `memory_propose_claim`;
   an as-of query maps to deferred `memory_read_facts` with `as_of_seq`. Both are
   in [the existing memory extension](mcp-analysis.md#111-governed-memory-tools).
   The missing work is the lineage-capability contract and its implementation
   and qualification, not another MCP transport or tool design.
3. **Provenance is finer than document-only today.** Exact chunk text locations,
   checked quotes and structured row identities already exist. Uniform
   answer-span bindings and spreadsheet-cell coordinates still need a specified
   contract. [Provenance implementation](../../src/munarium-retrieval-pg/src/provenance.rs)
4. **Sequence history is not a blanket bitemporal guarantee.** `as_of_seq` pins
   recorded ledger state; it does not establish independent valid-time and
   transaction-time querying. Moreover, hierarchy fact layers currently report
   `as_of_seq: null`, as [model-evidence.md](../model-evidence.md) states. Native
   ledger pins must not be attributed to every retrieval or session path.
5. **The initial evaluation undercounted Matrix.** Its open adapters implement
   relational sources and immutable CSV/JSONL landing files, not just an abstract
   Server integration. Mode A renders records as governed documents; Mode B seals
   queried evidence; Mode C compares source observations with ledger claims and
   permits proposals only after promotion. Canonical CSV, typed rows, manifests,
   record Markdown and Matrix's own MCP endpoint already exist. See the
   [Matrix architecture](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/architecture.md). Connector work belongs there,
   not in a second Server-owned adapter framework.
6. **File-source support is not a general document-store connector.** The
   [landing implementation](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-adapter-landing/src/lib.rs)
   handles declared CSV/JSONL records over filesystem/blob transport; it is not
   evidence of arbitrary document crawling or ACL synchronization. It refuses
   query execution and unsupported sync modes. Watermark reads cannot detect
   deletes; the three relational adapters do not all implement change feeds.
   Source markers and sealed-result replay are not universal source time travel.
7. **Edition and platform boundaries still apply.** The proprietary adapter names
   in Matrix's grammar do not prove those implementations were inspected.
   Platform records and authority remain experimental; Stage 1 grants no target
   execution. Matrix's existing reconciliation promotion is not a Stage 1 action
   execution grant. [Matrix support inventory](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/adapters/build-matrix.md)
   · [Platform scope](../platform-stage1.md)
8. **The remaining negatives and leads need qualification.** Object storage is
   not document-source synchronization; DOCX ingestion is not document output;
   absence of certification evidence is not an audit finding; open-source
   licensing does not prove lower total cost. The comparator's unreported
   history semantics and deployment options remain unknown.

## Matrix submodule decision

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
commit through their respective update processes, including regeneration and
verification of the [consumer record](../../contract/matrix-consumer/matrix-consumer.json).
A squash merge creates a different commit; the feature-branch commit is not the
merged `main` revision and must not remain either landing pin. Historical source
citations continue to identify the revision actually inspected.

This decision supersedes the sibling-only guidance proposal. A separate
repository-discovery manifest is unnecessary for this decision; README and
guidance pointers complement the submodule without duplicating its inventory.

## Priorities and shared implementation rules

The following work packages are recommended for maintainer consideration. Their
inclusion accepts them into this proposed plan, not into a release scope or budget.
P0 protects existing delivery and makes the claimed distinction measurable; P1
improves evidence portability; P2 adds workflow reach after the prerequisites pass.

| Priority | Recommendation and rationale | Boundary: what not to do | Main risk |
|---|---|---|---|
| P0 | Finish existing MCP qualification; prepare the already-deferred memory profile so agents can read history and propose governed claims. | No parallel endpoint, unrestricted write tool or expansion of the eleven-tool v1.5 gate. | Lineage authority widening or duplicate writes during recovery. |
| P0 | Extend the existing evaluation harness with Matrix materialization, sealed results and reconciliation as well as Server history. | No untested superiority claim, simulated comparator score or duplicate connector framework. | Fixture leakage or a heuristic score presented as semantic proof. |
| P1 | Standardize span/cell provenance so evidence survives downstream presentation. | Do not invent offsets, turn citations into download grants or alter historical artifacts. | False precision after extraction or source changes. |
| P1 | Assemble compliance-readiness evidence with explicit operating responsibilities. | No certification claim, automatic certification promise or weakening of controls. | Engineering tests mistaken for sustained organizational controls. |
| P1 reuse; P2 additions | Qualify an existing Matrix landing/materialization workflow first; add one direct document-store or licensed-feed integration in Matrix only for an unmet need. | No broad connector catalog, content resale or source ACL bypass. | Stale permissions, incomplete synchronization or exceeded content rights. |
| P1 packaging; P2 Office | Package existing canonical evidence safely before adding an Office renderer in the consumer client layer. | No replacement CSV canonicalizer, analyst grid, chat workspace or add-in program. | Active document content, lost provenance and copies that cannot be revoked. |
| P2, discovery only | Evaluate a marketplace procurement route alongside existing licensing/support. | No price, listing, billing deployment or support commitment. | Unowned support obligations or usage mistaken for billable consumption. |

Every package preserves tenant isolation, capability attenuation, collection
levels and compartments, per-user attribution and declared query scopes under
[AGENTS.md](../../../AGENTS.md). Historical access never overrides current
authorization or source-denial policy. Corrections append; existing claims,
findings, contract versions, golden vectors and pinned indexes remain readable.
HTTP, database, provider, connector and rendering dependencies stay outside
[munarium-core](../../src/munarium-core/Cargo.toml). Matrix remains a wire peer.

Shared semantic changes require a hub decision before consumer implementation,
followed by the owning publisher's versioned export and consumer re-vendoring.
Follow [contract ownership](../../contract/README.md),
[wire compatibility](../wire-compatibility.md) and
[ClearView compatibility](README.md#v14-compatibility). Do not hand-edit vendored
contracts or generated clients. Use optional fields or an explicitly negotiated
profile; an old reader silently ignoring a field is not positive capability
evidence. A new closed enum variant needs particular care with old SDK readers.

All persistence changes are additive. Apply new migrations in
[munarium-store-pg/migrations](../../src/munarium-store-pg/migrations/), never edit
an applied file. Qualify old data and rollout/restore behavior. Pure adapters
should need no Server migration; if durable state becomes necessary, its schema,
owner and retention rules must be designed before implementation.

For implementation, select tests through [the validation guide](../guides/validation.md)
and [actual CI workflow](../../../.github/workflows/server-ci.yml): focused unit
tests plus relevant PostgreSQL, black-box, platform and cluster tiers. Selected
database coverage must actually run, including explicit `--ignored` selection
where required. Wire changes need REST/gRPC and all four SDK conformance checks;
artifact changes need hash/golden-vector and old-index checks. Before pushing
Server changes, run from `server/`:

```console
python tools/gate_catalog.py runner.regression catalog.regression catalog.equivalence format
```

CI orchestration changes also require the coupled workflow/catalog/baseline audit
and negative controls prescribed by AGENTS.md. Documentation checks for these
packages are `docs_coverage`, the root documentation link checker, private-material
scan and `git diff --check`; root licence and client compatibility checks also
apply. Missing prerequisites produce unavailable coverage, not passing evidence.
These are future implementation requirements, not tests claimed to have run here.

## Work packages

Repository ownership below is proposed implementation scope, not permission to
edit Matrix during this review:

| Package | Where changes land |
|---|---|
| 1. MCP | `iokaio/munarium`: Server memory authority and catalog. `iokaio/munarium-matrix`: only separately scoped changes to its own MCP profile or interoperability tests. |
| 2. Evaluation | `iokaio/munarium`: campaign/grading and Server checks. `iokaio/munarium-matrix`: producer fixtures, adapter/reconciliation conformance and live-Server tests. |
| 3. Citations | Matrix: structured-source identity and producer contract. Munarium: extracted-document locations, evidence consumers, public DTOs and SDKs. |
| 4. Compliance | Each repository owns its control evidence; the proposed Munarium readiness page links both without copying operational records. |
| 5. Connectors | Matrix owns source adapters, synchronization, checkpoints and connector documentation. Munarium changes only when a generic receiving API/authorization/retention contract needs extension. |
| 6. Exports | Matrix owns canonical evidence production. Munarium's client/CLI layer owns the proposed combined answer/evidence package and Office renderer. |
| 7. Packaging | Munarium holds the non-binding proposal; each component's packaging remains with its owner. No listing, billing service or release change is included. |

### 1. MCP: qualify the existing surface, then extend memory authority

**Scope and phases.** First close the existing A1–A9 and Phase 5 receipts on the
named v1.5 candidate, preserving its eleven tools, both protocol revisions,
default-off behavior, native-result envelopes, durable audit and spend limits.
Next refine the deferred memory profile in
[mcp-analysis.md](mcp-analysis.md#111-governed-memory-tools), beginning with
`memory_read_facts(as_of_seq)` and bounded context reads. Add
`memory_propose_claim` only after lineage read/write authority, optimistic head
checks and replay behavior are defined. Returned `disputed` status and findings
are a valid governed outcome, not a transport failure to retry until accepted.

**Components and compatibility.** Extend the existing
[dispatcher](../../src/munarium-server/src/mcp_tools.rs),
[admission/recovery store](../../src/munarium-server/src/mcp_store.rs),
[access crate](../../src/munarium-access/src/lib.rs),
[token issuer](../../src/munarium-server/src/tokens_api.rs) and native
[REST handlers](../../src/munarium-server/src/rest.rs). Reuse
[ledger semantics](../../src/munarium-core/src/ledger.rs) and
[claim DTOs](../../src/munarium-api-types/src/lib.rs). The proposed `memory.read`
and `memory.write` scopes and permitted-lineage claim in the existing plan are
working names, not grants already supported. An absent lineage list must grant
none. Native capability admission and any wire fields require the shared decision,
export and SDK work above. Preserve existing static-token behavior; never mint or
substitute a broad static writer for an MCP caller. Require an idempotency key and
an effective `expected_head` for proposal, including a defined empty-lineage case.
Start from the existing MCP tables; add storage only if the decided memory replay
contract cannot use them. No new transport dependency is needed.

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
coexists with `platform-v1`, which currently refuses MCP enablement. This package
does not authorize combining those authority modes.

Matrix's existing [MCP module](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-server/src/mcp.rs) exposes
reviewed query assets and sealed results, not the Server memory proposal tools.
Document which endpoint a client connects to and qualify each protocol/authority
profile separately. Do not copy those query tools into Server or treat Matrix's
older protocol receipt as ClearView qualification. Updating Matrix's profile would
be a separate Matrix-owned task, not a prerequisite invented for this proposal.

### 2. Evaluation: demonstrate the ledger distinction

**Scope and phases.** First extend the existing
[frozen evaluation](../guides/frozen-evaluation.md) with fictional histories:
an accepted value, a conflicting disputed proposal, an authorized correction,
reads before/after correction, and a later access revocation. Exercise native
ledger enforcement independently of generated answers. Then compare retrieval
alone with retrieval plus governed facts over the same frozen inputs and budgets.
Label the former an internal baseline, never an emulation of the comparator.
Add MCP cases when its memory profile exists. Include Matrix Mode A idempotent
materialization, Mode B exact decimal/row identity and truncated-result refusal,
and Mode C shadow findings, promotion and rollback by supersession. This tests the
combined system's existing strengths before funding new connector breadth.

**Components and compatibility.** Reuse
[frozen_eval.py](../../../scripts/frozen_eval.py),
[p13_local.py](../../../scripts/p13_local.py),
[the grader](../../../docs/lab/example/grade.py),
[ledger scenarios](../../conformance/SCENARIOS.md) and
[record schemas](../../conformance/results/records.schema.json).
Extend the corresponding script tests and indexed public result records. Keep
scoring outside Server crates. A changed receipt/manifest format gets a versioned
reader path; do not rewrite old records or relabel pilots as qualification. No
Server wire or database migration is expected. Dependencies are existing Python
tooling and isolated local services; paid models are not prerequisites.

Matrix-owned fixtures and tests extend its
[conformance registry](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/conformance/SCENARIOS.md) through registered scenarios,
not manual edits to that generated table, and its
[live Server tests](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/tests/live_server.rs).
Pin both service artifacts and the consumed contract. Reuse the existing
[ClearView transfer evidence](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/clearview-transfer.md); do not turn a
historical passing run into a claim about the next candidate.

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
Maintainers must settle the existing qualification decision D6 and any future
preregistration/publication authority before a qualifying campaign; this task
authorizes neither commits nor a campaign.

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
[answer validation](../../src/munarium-server/src/answers_api.rs),
[retrieval types](../../src/munarium-core/src/retrieval.rs) and
[API types](../../src/munarium-api-types/src/lib.rs). Preserve metadata through
[chunk export](../../src/munarium-retrieval-pg/src/export.rs) and
[datastore artifacts](../../src/munarium-datastore/). Existing location metadata
can host a versioned optional locator only after its semantics are settled. Any
MMP or artifact identity change uses its owner/export path and keeps old vectors
valid. Old indexes report unavailable granularity; rebuilding creates a new index,
not rewritten history. Reuse metadata storage where possible; persistent new
indexes/columns require an additive migration. Select a bounded, maintained
spreadsheet parser only after licence and static-container compatibility review.

Matrix already owns structured row identity, typed columns and derivations over
sealed cells. Reuse those in the locator profile. Any additional structured-source
locator is produced in Matrix's
[result types](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/result.rs),
[sealer](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/evidence.rs) and versioned
[contract](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/contract/README.md), with proto round-trip checks in
[the drift suite](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-proto/tests/drift.rs).
Server consumes the published change through its existing evidence provider and
DTOs; it does not reconstruct source identity from displayed CSV.

**Verification and acceptance.** Test Unicode byte/scalar offsets, repeated text,
normalization, missing locations, renamed sheets, merged cells, formula/cached
value differences, source replacement, denied originals and truncated tables.
Forged offsets, mismatched hashes and unknown row/column IDs must be rejected;
unresolvable precision must remain unknown. Run extraction/provenance tests,
artifact round trips, answer tests and REST/gRPC/SDK compatibility checks. Update
[file-reference documentation](../guides/collection-vocabularies.md),
[model evidence](../model-evidence.md) and the API references. Acceptance means a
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
| [Security posture](../security-posture.md), [authority audit](../authority-audit.md) | SOC 2 logical access; ISO 27001 access and identity controls | Deployment boundary, identity-provider practices, access reviews and operating samples. |
| [CI](../../../.github/workflows/server-ci.yml), [security policy](../../../SECURITY.md), [validation](../guides/validation.md) | Change control, vulnerability management and secure development | Organizational ownership, incident exercises, remediation records and coverage over time. |
| [Retention](../ops/retention-inventory.md), [backup/restore](../ops/backup-restore.md) | Confidentiality, retention and availability | Approved retention obligations and restore/drill evidence for the actual service boundary. |
| [Model evidence](../model-evidence.md), [frozen evaluation](../guides/frozen-evaluation.md), [accounting](../guides/monetary-accounting.md) | ISO 42001 AI governance, evaluation, oversight and supplier responsibilities | Defined AI-system scope, risk/impact assessment, accountable oversight and operational monitoring. |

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
adapter capability/refusal inventory, execution journal and promotion decisions
from [its architecture](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/architecture.md) and
[reconciliation guide](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/guides/mode-c-reconcile.md). Distinguish Matrix
operator controls from Server control evidence and from proprietary adapters
that were not inspected. A Server-only assessment does not cover the connector
service automatically.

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
where it fits. Provider dependencies need pinned provenance/licence review.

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
[retention](../../src/munarium-server/src/source_retention_api.rs) and
[evidence providers](../../src/munarium-server/src/evidence_providers.rs) remain
the receiving boundary. Server's object stores hold bytes; they do not acquire
source-specific connectors. Add Server code only for a demonstrated generic
API or policy gap. Shared identity, locator or ACL semantics require the hub
decision and Matrix-owned contract export, then Server consumption and native
API/SDK parity where affected. Follow
[Matrix publication](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/contract-publication.md), retaining existing
wire versions and examples. The initial reuse pilot needs no wire change or
Server migration; later persistence changes remain additive in the owning repo.

**Verification and acceptance.** In Matrix, register adapter/worker conformance
for replay, partial upload, checkpoint advancement, renamed sources, manifest
hash/type drift, truncation, declared projection and unavailable capabilities.
For a direct connector, add ACL removal, token rotation, throttling, attachment
replacement and tenant-mix-up fixtures. Watermark-only adapters must continue to
disclose that they cannot detect deletion; do not grant them change-feed semantics
by documentation. Landing class separation must not be described as arbitrary
per-document ACL support. Test any new denial propagation through Server's
retention and retrieval tests: history pins never override current access.

Run Matrix's selected gates from its
[contributor guidance](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/AGENTS.md), including adapter scenarios, boundaries,
contract/proto drift, documentation checks and the relevant live-Server tier;
run Server gates for any receiving change. Those future tests require separately
authorized Matrix work; none ran during this inspection. Update Matrix's adapter
inventory, Mode A guide and operator docs; Server guides link the owner and explain
only receiving configuration. Acceptance starts with a reproducible existing-path
receipt, then an idempotent direct-connector pilot only if required. It must preserve
tenant isolation and disclose coverage and denial lag. Open decisions: unmet source,
document interface, ACL mapping, content-rights owner, lag bound and support owner.

### 6. Exports: carry evidence into existing Office workflows

**Scope and phases.** P1 packages existing Matrix canonical CSV, typed rows and
manifests with authorized Server answers; it does not create a replacement
serializer. P2 adds spreadsheet and document outputs with citation notes/footnotes;
defer presentation generation until a concrete requirement justifies it. A package binds source and
index/artifact identities, relevant ledger sequence, claim status, supported
locators and completeness limits. Historical sequence and extraction time are
different fields. Use the locator profile from package 3 for cells; do not imply
cell precision in older inputs.

**Components and compatibility.** Matrix retains ownership of
[canonical CSV and sealing](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-workers/src/evidence.rs),
[logical identity](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/canon.rs) and
[record-document rendering](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/src/munarium-matrix-core/src/render.rs).
Its configuration-bundle export is not an analyst report. In Munarium, implement
the consumer-side package/renderer over
[answer DTOs](../../src/munarium-server/src/answers_api.rs),
[evidence reads](../../src/munarium-server/src/evidence_api.rs) and
[the CLI](../../src/munarium-cli/src/main.rs), initially reusing native authorized
results. Do not copy Matrix's canonicalizer into this repository or repurpose the
internal chunk exporter as a public dump API. Keep
Office libraries outside the kernel and Server request path; prefer a maintained
library without macros or execution of external document content. The first
versioned export manifest is a new artifact format, not a modification of MMP or
existing datastore artifacts. No Server migration or wire change is expected;
a later hosted export queue needs separate authority, retention, additive storage
and cancellation design.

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
consumer application versions, maximum size, library licence and redistribution
rights for customer-entitled content.

### 7. Packaging: assess marketplace procurement without committing to it

**Scope and phases.** Prepare a non-binding procurement comparison: existing
self-hosted open source, separately supported subscription, and a possible
marketplace transaction. Establish who operates the service, support boundary,
licence, entitlement and billing unit before preparing any listing candidate.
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

**Verification and acceptance.** Check package/licence descriptions against the
actual build and support policy. Use synthetic pricing and entitlement examples,
including duplicate and missing usage, to expose unresolved responsibility; do
not publish a tariff. Documentation/private-material gates apply to a saved
proposal. Acceptance is a maintainer decision with explicit cost ownership,
procurement fit and unresolved liabilities. Open decisions: marketplace category,
seller/operator, billing basis, support obligations, tax/legal review and budget.
Listing, paid sandboxes, release and billing operations require separate authority.

## Sequencing and authorization

The [ClearView plan](README.md) remains the owner of v1.5 scope. Its Phase 5 depends
on admission, recovery and shared authority/accounting contracts; Phase 2 disclosure,
Phase 3 containment and its existing release receipts are not displaced by this
evaluation. Its deferred scope explicitly includes governed-memory MCP tools.
Complete existing MCP qualification first. Prepare the memory decision and benchmark
fixtures alongside current work, but schedule implementation of the deferred profile
after v1.5 unless maintainers explicitly amend that release plan.

Locator design and a compliance evidence inventory can proceed independently as
proposals. First qualify existing Matrix materialization, query and reconciliation
through the [M1 transfer and consumer-pin work](matrix-switch-receipts.md) and
[Matrix's transfer inventory](https://github.com/iokaio/munarium-matrix/blob/79aa8c573011e8095c171dc532b01f19a6ecda63/docs/clearview-transfer.md); do not duplicate
that work or remove legacy entry points before its receipts pass. Package the
existing evidence format at P1. New workbook coordinates and Office rendering wait
for the locator contract; a direct document-store/feed connector is P2 and waits
for an unmet need, agreed ACL/entitlement policy and an authorized source.
The submodule decision is settled. Before this branch merges, update both Matrix
pins to its merged `main` commit and verify Server without an initialized
submodule, as required above. Qualify one additional connector and one Office format before
widening either. Marketplace discovery depends on a
defined support/operator boundary, not on a release deadline. None of these new
packages silently becomes a v1.5 release gate.

[Stage 1 authorization](../../../AGENTS.md#stage-1-development-authorization)
covers its named experimental platform work, shared decisions and candidate
preparation; it is not blanket approval of every integration here. Within that
packet, preserve authenticated service transport, proposed contract status,
inactive candidates and decision-only behavior. Record shared choices in the hub
before consumer work and export/re-vendor candidates without altering existing
versions or vectors. Human contract acceptance remains separate. The local
[platform guide](../platform-stage1.md) supplies the implemented boundary; this
evaluation does not claim to have checked the external authorization source.

This document authorizes no paid resources, releases, publication, deployment,
production credential operations or Azure runs. Before scheduling any later
qualification environment, record its owner, availability, cost authority and
expiry. Existing scoped implementation authority need not be requested again;
work outside it needs its own maintainer scope decision. The present change is
documentation only.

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
7. What is the frozen benchmark's task population and useful effect under D6?
   Who may approve preregistration and any paid or external qualification?
8. Does marketplace procurement solve an observed buying constraint, and who
   would own the commercial, operational and billing obligations?
