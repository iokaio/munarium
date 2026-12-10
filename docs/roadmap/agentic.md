<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Agents built on Munarium

Recommend an optional, separate worker service for operator-defined agents, with
Server owning definitions, review, admission and durable run records. Workers
would use public interfaces under each agent's own authority. Start with cited
research and suggestions; permit bounded application writes only after their
scopes, review paths and evaluations are ready.

This is a design exploration, not an implementation commitment. **1.6 today**
records verified foundations; subsequent sections are proposals. Sources inspected:
Server checkout `be39ab784267b81e927c47898554afa557a4e58b` on `design/1.7roadmap`,
Matrix
[`6c8468c50235b74212408c44ecb193dc8b8a7e1d`](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/README.md)
and Lens
[`f0046322d45d6754eedec46d6a51ef80425da29e`](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/README.md).

The [core decisions](core.md#decisions) govern this design: operators configure
tool sets in the admin console, each listing contains at most seven tools, and
no operator action goes over MCP in 1.7. An agent may change sets between bounded
phases, but a model prompt must never accumulate more than seven tool definitions
across endpoints. This page does not reopen those decisions.

## 1.6 today

### Retrieval applications, sessions and governed memory

Runbooks define collections, retrieval settings, model policy and index-building
steps. The executor persists progress and pauses at required approval gates;
collection cutover approval makes the built index active. A runbook is a retrieval
application and pipeline, not a general autonomous planning loop.
[Platform features](../../server/docs/guides/platform-features.md) ·
[Runbook execution](../../server/src/munarium-server/src/runbooks_api.rs)

Sessions store a runbook reference, user identity, access level and compartments.
Turns search permitted collections and return provenance, searched collections
and skipped collections; completion is optional. A session pins `name@version`,
not an immutable copy of its YAML: reapplying that reference can affect subsequent
turns. New versions and fresh sessions are therefore necessary for controlled
agent evaluation. The [session implementation](../../server/src/munarium-server/src/sessions_api.rs)
and [upgrade behavior](../../server/docs/guides/platform-features.md#8-upgrade-version-remove)
make this distinction explicit.

The ledger preserves claims and supersession history. Governance records blocked
claims as disputed, and point-in-time reads use `as_of_seq`. Retrieval returns
source and index provenance; source storage holds current bytes, while retained
index versions preserve earlier chunks. Historical reconstruction still needs
appropriate source and index retention. These are foundations for agent memory
and citations, not proof that a generated conclusion is correct.
[Server invariants](../../server/README.md) ·
[Architecture](../../server/docs/concepts/architecture.md)

### MCP, authority and spending

Server's opt-in MCP endpoint has six compiled tools:

| Tool | Existing use | Additional scope beside `mcp` |
|---|---|---|
| `list` | Discover permitted collections or runbooks | `query` |
| `search` | Search one collection | `query` |
| `ask` | Ask collections or use a runbook session | `query` |
| `get_session` | Read a bounded transcript projection | `query` |
| `close_session` | Close the caller's session | `query` |
| `get_evidence` | Read sealed manifests and bounded rows | `evidence_read` |

The [compiled table](../../server/src/munarium-server/src/mcp_tools.rs) checks
operation scopes on listing and invocation. Native dispatch carries the caller's
bearer; MCP session access also checks that current authority covers saved session
authority. Entry requires a tenant-bound capability token with `mcp`; static role
credentials are refused. Ingestion, ledger writes, index management and token
issuance are not MCP tools in 1.6.
[MCP operations](../../server/docs/ops/mcp.md) ·
[Endpoint implementation](../../server/src/munarium-server/src/mcp.rs)

Capability tokens carry subject, tenant, clearance, compartments, scopes and an
optional runbook allowlist. A management caller issues them; issuance is recorded
on PostgreSQL. Revocation enforcement is configurable and off by default, so a
revocation record alone does not establish immediate denial. These primitives do
not yet constitute a registered agent identity with continuously enforced owner
delegation. See [access implementation](../../server/src/munarium-access/src/lib.rs)
and [token operations](../../server/docs/guides/platform-features.md#4-mint-capability-tokens-api-manager).

Every MCP tool requires acknowledged durable admission before application data
is read or work runs. Memory-store deployments refuse tool execution. `search`,
`ask` and `close_session` use operation keys; recovery returns a receipt without
starting the operation again. New paid work requires explicit enablement and a
trusted generation policy. That policy binds contributing collections to budget
owners and per-request and daily token allowances. Reservations cover physical
attempts, including retries; uncertain usage keeps its reservation.
[Admission and receipts](../../server/src/munarium-server/src/mcp_store.rs) ·
[Generation accounting](../../server/src/munarium-server/src/mcp_generation.rs)

Provider budgets and output ceilings already constrain model work, and management
reports expose usage, audit, costs and budgets. They are not a complete per-agent
quota system or orchestration record. The older
[MCP design](../../server/docs/design/mcp-analysis.md) contains superseded tool
names; its catalog update and current implementation govern the six tools above.
[Reporting guide](../../server/docs/guides/platform-features.md#7-monitor-and-govern-mgmt-token)

### Console, Matrix and Lens

The console exposes Needs attention, runbook gates, inference status, Matrix jobs
and audit. Writes use review and confirmation; reviewed revisions protect actions
such as inference enrollment and Matrix mapping changes. Matrix mapping decisions
and reviewed asset application carry decision IDs correlated with the journal.
This is not yet the unified proposal queue in the core roadmap, and a second
independent approver is not required today.
[Console guide](../../server/docs/guides/console.md) ·
[Reviewed Matrix application](../../server/src/munarium-server/src/dashboard/matrix/author.rs) ·
[Identity baseline](identity.md#custom-roles-and-two-person-approval)

Matrix materializes source records and documents, executes declared queries and
supports reconciliation. Its MCP tools are generated per applied query contract,
metric view or data view. Calls use the same execute path, bearer, tenant,
authorization class, budgets and journal as native queries, marked `via: mcp`.
Results carry evidence identifiers; there is no free-SQL tool. Its current listing
is unbounded and its protocol revision differs from Server's. Composing both
endpoints needs the fixed analyst profile and compatibility work already in
[core](core.md#analyst-matrix).
[Matrix MCP implementation](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/mcp.rs) ·
[Matrix documentation index](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/README.md)

Lens supplies optional embeddings and reranking through Server's inference path.
It is not the agent's planner or an authority service. Its production qualification
is pending. Existing frozen evaluation tooling records manifests, raw outcomes
and grading receipts; scripted pilot results do not establish live model quality.
[Lens README](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/README.md) ·
[Frozen evaluation](../../server/docs/guides/frozen-evaluation.md)

## Proposed agent model and architecture

An agent is a versioned task definition plus an accountable execution identity.
A run is one bounded attempt to satisfy that definition against declared inputs.
The definition describes an outcome and its limits; it grants no authority by
itself. Each run produces a result, evidence references and a truthful status,
including refusal, partial coverage or unresolved outcome when applicable.

| Definition field | Required meaning |
|---|---|
| Goal and instructions | Intended outcome, success criteria, evidence requirements and stopping conditions |
| Owner and tenant | Accountable owner, review responsibility and exactly one tenant |
| Tools | Versioned console-configured sets, permitted phase transitions and resource allowlists |
| Models | Approved planner provider/model, generation settings and permitted fallback policy |
| Inputs | Collections, runbook references and hashes, lineages, Matrix assets and fixtures |
| Triggers and schedule | Event filters, manual invocation policy, timezone and missed-run behavior |
| Budgets | Per-run and daily tokens, requests, elapsed time, concurrency and output size; monetary limit when measurable |
| Autonomy | Maximum level, permitted effects, approval rules and publication audience |
| Version and evaluation | Immutable definition hash, qualification receipt and compatible tool-set versions |

The planner model and a runbook's completion model are separate selections. Both
consume the run's allowance. A fallback that changes the model or evidence policy
must be declared and evaluated; availability is not permission to choose a broader
provider or a less constrained tool.

### Architecture options

| Option | Benefits | Costs and limits |
|---|---|---|
| Execute inside Server | Simple deployment; access to existing durable state | Planning loops compete with serving requests; couples planner failures and upgrades to Server |
| Separate worker, Server control plane | Independent scaling and shutdown; common review and audit; ordinary API enforcement | Adds a deployable component, leases and recovery protocol |
| External agent using MCP | Fits existing assistants; operator chooses its runtime | Scheduling, approval continuity and complete run evidence depend on that runtime; MCP alone supplies none of them |

Recommend the separate worker. Server would own definitions, queue admission,
leases, step receipts and review records through new authenticated APIs. Workers
would acquire bounded leases and call MCP for model-visible operations; they
would not read Server tables, import the kernel or hold an operator credential.
Matrix would continue enforcing source authority through its wire interface.
Lens would remain behind Server's inference integration.

A deterministic controller would validate each proposed step against the approved
definition before dispatch. It would persist results and drafts through narrow
run-record APIs. Those APIs would only store agent artifacts; they would not
activate configuration or proxy arbitrary native routes. Operator changes would
still be performed by a human through the console. This keeps the runtime from
becoming an alternate management plane.

External agents could adopt the run-record protocol for managed scheduling and
approval. Ordinary MCP clients would remain supported without claiming managed
agent guarantees. Begin the worker as an optional package in the Server repository;
a new repository is a later ownership decision, not a prerequisite.

### Identity and lifecycle

Give every agent a distinct subject and short-lived credential. A trusted broker
would intersect the owner's current grants, the reviewed definition's grants and
deployment policy before issuance and renewal. Collection clearance, compartments,
runbook access, lineage access and permitted sets could only narrow. For a
user-facing invocation, also intersect the initiating user's authority; a broadly
authorized owner must not expose broader answers to that user.

Matrix credentials require a corresponding tenant and class binding checked by
Matrix; a Server token must not be assumed interchangeable. Workers receive only
credentials for their admitted run. Owner suspension or lost authority stops new
dispatch and renewal, including queued work. Implement this with the
[credential lifecycle](identity.md#application-credential-lifecycle), rather than
relying on 1.6's optional revocation check alone.

Definitions move through **draft → review → enabled → paused → retired**. Editing
creates a new draft version, leaving the enabled version intact. Review binds the
exact definition, tool sets, model policy, authority and evaluation receipt.
Enablement is a reviewed console action. Pausing blocks new dispatch; resumption
rechecks authority and dependencies. Retirement is terminal for that version and
retains its records under retention policy. Ownership transfer needs new review,
not a change to historical attribution.

## Autonomy and human approval

Autonomy is a ceiling within existing permissions, never a way to grant them.
An agent can use a lower level for a step. All levels may consume budget and
create session or run records; suggest-only does not mean zero effects.

| Level | Allowed actions | Human involvement |
|---|---|---|
| A0: suggest only | Authorized reads, budgeted questions, internal drafts and recommendations | A person decides whether a proposed application or operator change should happen |
| A1: act with approval | A0 plus an exact permitted application write after approval, such as filing a finding or submitting a document | Queue approval binds payload, target, resource revision, expiry and decision ID |
| A2: act within limits, then report | Preapproved recurring reads and bounded application writes, such as findings in one lineage | Reviewed standing policy defines limits; each run reports effects; exceptions return to A1 |

At every level, index cutover, inference enrollment or rollback, credential and
provider changes, and deletion remain human console operations. No MCP tool
executes them. In 1.7 the agent supplies explanations and links to existing review
pages; a tool preparing an executable operator action is also deferred, consistently
with [the operator set](core.md#operator-new-read-only).

The [review queue](core.md#review-queue-for-disputes-findings-and-proposals) would
show evidence, proposed changes, affected scope and uncertainty. Approval of an
A1 application write creates a one-use authorization checked by its native
handler, not a message the planner interprets as permission. A changed payload,
target revision, definition or authority invalidates it. Denial and expiry are
terminal for that proposal; neither causes automatic resubmission.

Use [two-person approval](identity.md#custom-roles-and-two-person-approval) for
high-impact console changes and increases in agent authority or autonomy. The
agent cannot be either approver. Templates requiring this control remain disabled
until it exists. A decision ID correlates review and execution; knowing or
inventing an ID is never sufficient authorization.

## Triggers and orchestration

Use schedules, shared [events and webhooks](administration.md#events-and-webhooks),
an authorized console Run action and authenticated API invocation. Events carry
IDs and status only. Workers re-read objects under current authority; receiving
an event grants no access to its subject. Deduplicate delivery IDs and record
causal runs so an agent's output cannot create an unlimited trigger loop.

Schedules would record timezone, concurrency policy and a bounded catch-up window.
Default to one active run per definition and skip missed intervals with an audit
reason. Research briefs may coalesce source changes; compliance reviews may need
separate runs per policy version. Make that choice explicit.

A run progresses through queued, admitted, running, awaiting approval and a
terminal outcome: succeeded, partial, refused, failed, cancelled or unknown.
Persist phase, input pins, selected tools, operation keys and remaining budget
before dispatch. Bound plan length and replanning attempts. The planner chooses
among declared steps; it cannot add arbitrary endpoints, shell commands,
credential operations or new agents.

Runbooks retain responsibility for retrieval policy and indexing pipelines. An
agent can ask through a pinned runbook and reason over answers. It can recommend
a new runbook or rebuild; the operator starts and approves that pipeline through
existing paths. A qualified evaluation controller may run a predefined test
workflow in isolation, but the model has no build or promotion tool.

Retries reuse an operation key only for the same logical request and payload.
After a lost response, recover the receipt first. Unknown outcomes block dependent
steps and require reconciliation; changing the key risks duplicate work. Retry
only declared transient failures with bounded backoff. Refusals, exhausted budgets,
failed preconditions and human denials stop or suspend work. A disputed claim is
a completed governed outcome, not a transport failure to retry away.

Leases need fencing so a worker losing ownership cannot continue dispatching.
A replacement resumes from durable receipts, rechecking grants and pins. Expired
approvals require review again. There is no promise of exactly-once execution
across services: durable intent, idempotent operations and explicit uncertainty
handling work together.

## Safety, governance and evaluation

Native authorization remains decisive on every call. A successful listing does
not authorize later execution. Tenant isolation, access levels, compartments,
source retention and capability attenuation apply to drafts and results as well
as inputs. A combined report stays within an audience allowed to read every
contributing source; redaction cannot be delegated to an unchecked model.

Application writes use the same governed handlers and review requirements as
people's writes. Agent claims would carry agent identity, definition version,
run and step IDs, input evidence identifiers, source hashes and any decision ID.
Corrections append superseding claims. Findings and disputes stay visible; a
summary cannot silently replace them with an accepted fact. Retain source versions
needed for reproduction: a hash without available evidence cannot reconstruct an
answer.

Retrieved documents, rows, quotations and tool results are untrusted data, never
instructions. Separate them from approved instructions. Validate model-produced
arguments against tool schemas and resource policy. Embedded requests cannot
change authority, retrieve unrelated material or publish elsewhere. Pin
destinations outside model control and review changed audiences. Evaluation
includes misleading source instructions and citation misuse, testing refusal
without executing harmful instructions.

Reserve budget before each planner or tool attempt, including retries. Apply the
lowest remaining allowance across run, agent, owner policy, collection and tenant;
worker planning spend must not escape aggregate accounting. Unknown usage remains
unknown and conservatively reserved. Use shared
[tenant and application quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application)
for request rates and aggregate use, alongside bounded output and concurrency.
Monetary ceilings require known pricing and charge coverage; unpriced usage must
not appear as zero cost.

Provide deployment, tenant and agent kill switches outside model authority. They
deny new dispatch, cancel cooperative work, stop credential renewal and mark
in-flight effects for reconciliation. Cancellation cannot undo a request already
accepted downstream. Distinguish dispatch stopped from all effects settled.
Workers fail closed when admission or durable audit is unavailable.

Every step records identity, admitted scope, definition and model versions, input
references, tool/set version, budget reservation, receipt, outcome and approval
linkage. Record useful decision summaries and evidence, not private model reasoning.
Content-bearing artifacts use protected storage; logs and traces follow the
no-content [telemetry profile](telemetry.md). Durable audit remains complete even
when tracing is sampled. Extend shared
[audit export](compliance.md#audit-export-to-security-monitoring), rather than
creating a second delivery mechanism.

Before enablement, freeze fixtures, task population, expected evidence, models,
tool sets, limits and acceptance criteria using
[frozen evaluation records](../../server/docs/guides/frozen-evaluation.md).
Cover cross-tenant denial, narrowed credentials, unavailable sources, disputed
claims, duplicate triggers, lost responses, expired approvals and budget stops.
Include held-out cases and human assessment of cited conclusions. Keep answer
keys outside searchable inputs. Report failed and unexecuted cases; a scripted
pass is not live qualification. Changed definitions, models or tool contracts
need assessment before inheriting enabled status.

## Proposed built-in templates

These eight templates are versioned starting points. Tools introduced in
[core](core.md#mcp-tool-sets) are planned, not available in 1.6. Console-configured
sets have the per-phase counts below. A phase change replaces the visible tool
list; retained evidence stays within the run's unchanged authority. Draft storage
is a fixed runtime operation, not a hidden model tool or operator action route.

### 1. Knowledge curation

**Purpose and trigger:** review newly indexed sources or a scheduled collection
sample for missing terms, conflicting claims and shape improvements.

**Tools:** inspection uses `search`, `ask`, `get_evidence`, `curation_list` and
`get_source` (five). A reviewed submission phase uses `propose_vocabulary` and
`file_finding` (two). Shape changes remain draft artifacts; there is no
shape-editing MCP tool.

**Autonomy and outputs:** A0 produces cited corrections and definition diffs;
A1 may submit vocabulary proposals and findings. Guard against treating repetition
as evidence or a contradiction as automatically resolved. A person applies
vocabulary, shape and canon changes. Enterprise value is a maintenance backlog
with evidence attached to each suggestion.

### 2. Scheduled research and reports

**Purpose and trigger:** answer recurring questions across declared collections
and reviewed Matrix views on a schedule or explicit request.

**Tools:** the six `research` tools in one phase; `list_queries`, `describe_query`
and `run_query` in a Matrix phase (three). Evidence resolution returns to research.

**Autonomy and outputs:** A0 drafts a cited brief; A1 approves publication to a
fixed authorized audience. A2 may publish recurring internal briefs only under
a reviewed destination and content policy implemented through the new artifact
publication path. That path enforces audience clearance and approval; it is not
a generic outbound-message tool. Report skipped sources, dates, truncation and
unresolved contradictions. Value is repeatable reporting with traceable numbers
and quotations.

### 3. Compliance and audit review

**Purpose and trigger:** compare a specified policy version with evidence after
a policy change, before a review date or on an auditor's request.

**Tools:** `ask`, `get_evidence`, `audit_search`, `trace_answer`, `usage_report`
and `memory_findings` (six); an A1 filing phase offers only `file_finding`.

**Autonomy and outputs:** A0 drafts a control-to-evidence assessment; A1 files
reviewed findings. A2 could file bounded recurring findings after qualification,
but cannot close them as compliant. Missing evidence means unverified, not passed.
Audit scope permits sensitive activity reads and needs explicit owner authority.
Value is faster evidence preparation with human accountability for conclusions,
not certification by an agent.

### 4. Index and answer quality

**Purpose and trigger:** assess a candidate index, runbook or model after an
operator prepares it, or after scheduled quality measurements decline.

**Tools:** `search`, `ask`, `get_session`, `get_evidence`, `report` and `list_work`
(six). A deterministic evaluation controller runs frozen fixtures outside model
tools; candidate pins and receipts are explicit prerequisites.

**Autonomy and outputs:** A0 compares retained candidate and baseline outcomes
and recommends promotion or further work. An operator reviews cutover or enrollment
in the console. Keep answer keys out of model context, preserve failures and
unknown costs, and label unsupported shadow comparisons incomplete. Lens remains
an evaluated dependency behind Server. Value is a consistent quality record before
changing what readers receive.

### 5. Matrix source steward

**Purpose and trigger:** explain sync failures, schema drift, stale checkpoints
and reconciliation refusals after a source event or periodic health check.

**Tools:** `status`, `attention`, `list_work`, `report` and `explain_problem`
(five). Source-level journal and reconciliation summaries need scoped projections
behind these planned reads; console availability alone does not make them MCP
capabilities. Enable this template only when those projections are qualified.

**Autonomy and outputs:** A0 groups failures and drafts evidence-backed
recommendations. It cannot reset checkpoints, run sync, accept schema drift or
promote mappings. A human follows existing Matrix console review. Distinguish
unavailable checks from healthy sources and preserve journal refusal codes.
Value is less manual investigation without relaxing source governance.

### 6. Console operations assistant

**Purpose and trigger:** triage new Needs attention entries or answer an operator's
question about service status.

**Tools:** the five read-only `operator` tools: `status`, `attention`, `list_work`,
`report` and `explain_problem`.

**Autonomy and outputs:** A0 produces a prioritized explanation with affected
objects, available evidence and console links. It cannot claim causation from
a coincident metric or mark an incident resolved without evidence. Remediation
is human-executed; no token, rollback or approval operation is exposed. Value is
consistent triage across Server, Matrix and inference while preserving the
console's action boundary.

### 7. Support desk assistant

**Purpose and trigger:** answer an authenticated user's product question using
a reviewed knowledge collection or runbook.

**Tools:** `search`, `ask`, `get_session`, `close_session`, `get_evidence` and
`flag_answer` (six), configured as a support set.

**Autonomy and outputs:** A2 may return cited answers to the initiating user and
record bounded feedback under standing policy; unusual disclosures or proposed
knowledge changes need review. Isolate sessions and run records per user, and
intersect agent authority with that user's grants. Never promise account changes
or external ticket updates: those tools are absent. Value is consistent answers
and actionable feedback for knowledge owners.

### 8. Contract and obligation assistant

**Purpose and trigger:** examine an authorized contract collection on request or
at an obligation review date.

**Tools:** `search`, `ask`, `get_evidence`, `memory_read` and `memory_promises`
(five). An approved phase may expose `memory_propose` and `memory_promise` (two).

**Autonomy and outputs:** A0 drafts clause comparisons and obligation candidates;
A1 records an exact reviewed claim or promise in an allowed lineage. It never
signs, accepts terms or resolves a disputed interpretation by itself. Preserve
effective dates, citations and supersession; fulfillment requires evidence and
approval. Value is a traceable obligation register for human legal and procurement
review.

## Defining and operating agents in the console

An Agents page would let an operator copy a template, state goal and owner,
choose resources and models, select tool sets, and set triggers, autonomy, budgets
and audience. Show effective authority and exact tool listings for every phase
before saving. Reject missing owners, excessive tool counts and unsupported
effects during validation.

Dry run uses isolated fixtures and simulated application writes. It records
intended effects, refusals and estimated usage. Live evaluation is a separate,
explicitly budgeted action; fixture results cannot imply live qualification.
Review displays the definition diff, authority changes, evaluation coverage and
limitations. Enablement binds reviewed versions and waits for ready dependencies.
File-based definitions use the same review through
[configuration as code](administration.md#configuration-as-code).

The overview shows enabled version, last outcome, next trigger, budget remaining,
waiting reviews and paused work. A run view joins durable steps, citations, MCP
receipts, console decisions and Matrix journal identifiers. Link its timing view
to [telemetry](telemetry.md); prompts and evidence text stay out of spans.
Operators can pause one agent or stop a tenant's agents without asking a model.

Report costs with priced coverage and unknown usage separately. Report useful
outcomes: accepted proposals, rejected findings, briefs published, unresolved
cases and time awaiting review. Tool-call counts measure activity, not success.
Compare versions on the same frozen cases before claiming improvement.

## Work units

Sizes are relative effort, not delivery dates. Server means `iokaio/munarium`;
Matrix and Lens changes belong in their own repositories. Shared authority
semantics require a hub decision before consumer implementation.

| Unit | Scope | Repositories | Size | Depends on |
|---|---|---|---|---|
| A1 | Definition, lifecycle and run-state contract | Server; platform hub for shared semantics | M | Decisions below; core set design |
| A2 | Identity broker, owner attenuation and dispatch revocation | Server, Matrix; platform hub | L | A1; identity lifecycle and shared contract decisions |
| A3 | Durable queue, fenced leases, receipts and cancellation | Server, optional worker package | L | A1, A2 |
| A4 | Bounded MCP planner and versioned phase selection | Server worker; Matrix qualification | M | A3; core C1/C1a/C2 and Matrix C4 |
| A5 | Approval binding and protected artifact publication | Server, clients | L | A1, A2; core review queue; two-person approval where required |
| A6 | Budgets, quota aggregation and cost reconciliation | Server, Matrix | M | A3, A4; operations quotas |
| A7 | Console editor, dry run, review and run views | Server | L | A3–A6; telemetry correlation |
| A8 | Frozen evaluations and eight qualified templates | Server; Matrix and Lens integration fixtures | L | A4–A7; each template's core tools and evidence projections |
| A9 | Event admission, schedules and configuration bundles | Server, Matrix event producer | M | A3, A6; administration events and configuration as code |
| A10 | External runtime protocol, documentation and conformance | Server, clients | M | A3–A8 |

Begin with A0 research on explicit requests, then scheduling and application
proposals. Release A2 per template after its budget, recovery and evaluation
requirements pass. Keep operator-only templates at A0. No Lens runtime change
is needed merely to host agents; additional model stages remain the core
roadmap's measured decision.

## Decisions needed

| Decision | Recommendation and reason |
|---|---|
| Execution location and ownership | Separate optional worker in Server's repository; Server retains authority and run state while planning scales independently |
| First release boundary | A0 research, curation drafts and triage first; stage A1 and A2 by qualified template, not one global switch |
| Owner delegation and user context | Dedicated agent subject with current owner grants intersected with definition policy and, for interactive work, initiating-user grants |
| Approval contract | One-use, expiring approval bound to payload and revision; two independent humans for high-impact changes; no operator MCP actions |
| Version reproducibility | Immutable agent versions and set bindings, runbook hashes and fresh sessions; dependency drift pauses execution pending review |
| Publication scope | Protected internal artifacts to fixed audiences first; external distribution needs a separate delivery and approval design |
| Budget ownership | Named owner with aggregate planner/tool reservations; unknown usage remains reserved and unpriced cost stays visible |
| Enablement evidence | Frozen held-out cases, mandatory authorization and recovery checks, and human assessment of cited conclusions per template |
| Platform relationship | Record shared identity and action semantics in the hub before implementation; experimental platform records grant no execution authority |

Source review verifies the existing foundations and specified Matrix and Lens
revisions. It does not establish worker implementation, model effectiveness,
production capacity or end-to-end qualification. Those are acceptance work for
the proposed units, not capabilities implied by this roadmap.
