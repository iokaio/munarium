<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Agents built on Munarium

**Status.** This is an architecture design for review. Its nine design
decisions were accepted on 9 December 2026 (see [Decisions](#2-decisions)).
It is not yet an implementation plan.

**How to use this page.** The design is split into numbered elements
(`AG-01` to `AG-19`) and agent templates (`T1` to `T8`). Each element
states:
- what it does;
- its interfaces;
- the rules it must keep;
- what it depends on;
- its size;
- testable acceptance criteria.

An implementation plan can take all of the elements or a selection. A
selection is valid when it includes every element its chosen elements
depend on. [Section 7](#7-choosing-a-scope) gives the dependency table and
three example scopes.

**Sources.** The "1.6 today" facts were checked at these revisions:
- Server `467e087`;
- Matrix at [`6c8468c`](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/README.md);
- Lens at [`f004632`](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/README.md).

The [core capabilities and MCP tool sets](core.md) decisions also apply:
- operators configure tool sets in the admin console;
- no agent or prompt is offered more than seven tools at once;
- no operator action is reachable over MCP in 1.7.

## 1. What exists in 1.6

The suite already has most of the governed building blocks an agent
needs. What it lacks is a way to define an agent, run it on a trigger,
give it its own identity, and review what it does.

| Foundation | What it provides | Limit for agents |
|---|---|---|
| Runbooks | Collections, retrieval settings, model policy and index-building steps, with approval gates. [Platform features](../../server/docs/guides/platform-features.md) | A retrieval application and pipeline, not a planning loop |
| Sessions and turns | Search across permitted collections with provenance, searched and skipped collections. [Sessions](../../server/src/munarium-server/src/sessions_api.rs) | A session pins `name@version`, not a copy of the runbook, so reapplying that version can change later turns |
| Ledger | Append-only claims with supersession, disputed findings and point-in-time reads (`as_of_seq`). [Architecture](../../server/docs/concepts/architecture.md) | Citations show where a statement came from, not that a generated conclusion is right |
| MCP endpoint | Six tools (`list`, `search`, `ask`, `get_session`, `close_session`, `get_evidence`). Each call runs with the caller's own token and is recorded before it runs. [MCP operations](../../server/docs/ops/mcp.md) · [tool table](../../server/src/munarium-server/src/mcp_tools.rs) | No writes, no ledger access, no scheduling |
| Capability tokens | Subject, tenant, clearance, compartments, scopes and an optional runbook allowlist. Issuing a token is audited. [Access](../../server/src/munarium-access/src/lib.rs) | No registered agent identity. Revocation checking is off by default |
| Budgets | Per-collection generation policy with per-request and daily token allowances. Retries reserve budget too. [Generation accounting](../../server/src/munarium-server/src/mcp_generation.rs) | No per-agent or per-run budget |
| Console | Needs attention, runbook gates, inference status, Matrix jobs and audit. Writes are reviewed and some carry decision IDs. [Console guide](../../server/docs/guides/console.md) | No shared review queue, and no second approver |
| Matrix | Governed query execution with an MCP tool per reviewed query, recorded in the journal as `via: mcp`. [Matrix MCP](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/mcp.rs) | Unbounded tool listing and an older protocol revision; the fixed `analyst` set in core fixes both |
| Lens | Embeddings and reranking behind Server's inference path | Not a planner or an authority service. Production qualification on GPUs is pending |
| Frozen evaluation | Fixed manifests, raw outcomes and grading receipts. [Frozen evaluation](../../server/docs/guides/frozen-evaluation.md) | Not yet wired to agent definitions |

## 2. Decisions

The maintainer accepted these on 9 December 2026:

| # | Decision | Accepted design |
|---|---|---|
| D1 | Where agents run | A separate, optional worker service. It starts as a package in the [Server workspace](../../server/README.md). Server keeps definitions, run state, approvals and audit |
| D2 | First release | Suggest-only research, curation drafts and triage first. Higher autonomy is enabled template by template after evaluation, not by one global switch |
| D3 | Whose authority an agent uses | Its own identity, limited to the intersection of its owner's current grants and its definition's policy. When a user starts it, also limited by that user's grants |
| D4 | Approval | Each approval is used once, expires, and is bound to the exact change and the object's revision. High-impact changes need two different people. No operator actions over MCP |
| D5 | Reproducibility | Agent versions and their tool-set bindings never change once saved. Runbooks are pinned by hash, and each run uses fresh sessions. If a dependency changes, the agent pauses until reviewed |
| D6 | Publishing output | Protected internal outputs to fixed audiences first. Sending outside the deployment needs its own design and approval |
| D7 | Budget ownership | A named owner for each agent. Planner and tool use count against shared reservations. Unknown usage stays reserved, and unpriced cost is shown, not counted as zero |
| D8 | Evidence before enabling | Frozen held-out cases, required authorization and recovery checks, and human assessment of cited conclusions, for each template |
| D9 | Shared rules | Identity and approval rules shared across products are recorded as a hub decision before implementation, as AGENTS.md requires. A proposed record grants no authority to run anything |

## 3. Architecture

### Components

| Component | Where | Responsibility |
|---|---|---|
| Agent registry | Server | Stores agent definitions and versions, and enforces the lifecycle |
| Run controller | Server | Admits runs, keeps the run queue, issues work claims to workers, records every step, enforces autonomy and budgets |
| Credential broker | Server | Issues each run a short-lived credential with the narrowed authority from D3, and stops renewing it when authority is lost |
| Approval service | Server | Holds proposals awaiting review, records approvals and issues one-use authorizations |
| Agent worker | New optional service | Runs the model's planning loop. Reaches the suite only through MCP and the run controller's API |
| Tool sets | Server, Matrix | The console-configured MCP sets from [core](core.md#mcp-tool-sets). Each phase of a run sees one set |
| Scheduler and event intake | Server | Starts runs on a schedule or on an event |
| Console pages | Server | Agents, runs, reviews and reports |
| Evaluation harness | Server | Runs frozen cases against an agent version before it is enabled |

### How a run flows

1. **Start.** A trigger arrives: a schedule, an event, a console action or
   an API call. The run controller checks that the agent version is
   enabled, its dependencies are unchanged and its budget allows a run.
   It then queues the run.
2. **Claim.** A worker claims the run. The claim lasts a limited time and
   carries a sequence number. If the claim lapses, a newer claim
   invalidates the old one, so two workers can never both act on a run.
3. **Credential.** The credential broker issues the run a short-lived
   credential. Its authority is the intersection of the owner's current
   grants, the definition's policy and, for a user-started run, the user's
   grants.
4. **Steps.** The worker asks the model for the next step. The model sees
   only the tool set for the current phase, which has seven tools or
   fewer. Before any tool call, the run controller:
   - checks the step against the definition;
   - reserves budget;
   - records the step.

   The tool call then runs through the normal MCP path with the run's
   credential.
5. **Writes.** A write that needs approval becomes a proposal in the
   review queue. The run waits until it is approved, denied or expires.
6. **Finish.** The run ends with one of these outcomes: succeeded,
   partial, refused, failed, cancelled or unknown. Its outputs are stored
   as protected artifacts and published only to the definition's fixed
   audience.

### Why a separate worker (D1)

| Option | For | Against |
|---|---|---|
| Inside Server | Simplest deployment | Planning loops compete with user requests, and a planner failure or upgrade affects Server |
| **Separate worker, Server in control (chosen)** | Scales and stops on its own; Server keeps one review and audit path; every call goes through normal authorization | One more component to deploy, plus claims and recovery |
| External MCP client only | Uses existing assistants | No scheduling, approvals or complete run record. MCP alone provides none of these |

The worker never reads Server's database, never links Server's code and
never holds an operator credential. External agent runtimes can adopt the
run controller's API later ([AG-19](#ag-19-external-runtime-protocol)).
Plain MCP clients stay supported, without the managed guarantees.

### Rules every element keeps

These are not up for selection. Any plan that uses this design keeps all
of them.

1. **Native authorization decides every call.** Tenant isolation, access
   levels, compartments, source retention and capability attenuation
   apply to inputs, drafts and outputs. A tool appearing in a listing does
   not authorize a call.
2. **An agent never has more authority than its owner.** For a user-started
   run, it never has more than that user either.
3. **Writes take the same governed paths as people's writes.** Agent
   claims are appended, never overwrite history, and record the agent, its
   version, the run and step, and the evidence used.
4. **Retrieved content is data, not instructions.** Documents, rows and
   tool results are kept apart from the agent's approved instructions.
   They cannot change authority, destinations or the plan's limits.
5. **At most seven tools are visible at any moment**, and a phase change
   replaces the visible tools rather than adding to them.
6. **Operator actions stay with people in the console.** Index cutover,
   inference enrollment and rollback, credential and provider changes, and
   deletion are never agent actions.
7. **Everything is recorded before it runs.** If the durable audit or
   admission is unavailable, the worker stops.
8. **Telemetry carries no content**, as the [telemetry profile](telemetry.md)
   requires. The durable audit is complete even when traces are sampled.

## 4. Key terms

| Term | Meaning |
|---|---|
| Agent definition | The saved description of an agent: goal, owner, tenant, inputs, tool sets, model, triggers, budgets and autonomy level |
| Agent version | One saved definition. Versions never change; editing creates a new draft |
| Run | One bounded attempt to carry out an agent version |
| Step | One model decision followed by at most one tool call |
| Phase | A stage of a run with its own tool set, such as "inspect" and then "submit" |
| Claim | A worker's time-limited right to work on one run. A newer claim cancels an older one |
| Receipt | The stored result of a tool call, so a retry after a lost reply returns the same result instead of acting twice |
| Proposal | A write the agent wants to make, waiting in the review queue |
| Autonomy level | The most an agent version may do without a person: A0, A1 or A2 ([AG-07](#ag-07-autonomy-levels)) |

## 5. Design elements

Sizes are relative effort: S, M or L.

### Foundation

#### AG-01 Agent definitions and registry

**What.** Server stores agent definitions with versions and a lifecycle:
draft, in review, enabled, paused, retired.

**Design.**
- A definition holds:
  - goal and instructions, with success criteria and stopping conditions;
  - owner and exactly one tenant;
  - inputs: collections, runbook references with hashes, lineages and
    Matrix assets;
  - tool sets for each phase;
  - planner model and any fallback model;
  - triggers;
  - budgets;
  - autonomy level;
  - publication audience.
- Each saved version gets a content hash.
- Editing creates a new draft and leaves the enabled version running.
- Transferring ownership needs a new review.

**Interfaces.** REST and gRPC routes to create, read, list, submit for
review, enable, pause and retire a definition. The same objects appear in
configuration bundles ([AG-18](#ag-18-agent-definitions-as-code)).

**Depends on.** Nothing in this page. The shared semantics need a hub
decision record (D9).

**Size.** M.

**Accepted when:**
- an enabled version cannot be edited in place;
- every lifecycle change is audited;
- a definition that names more than seven tools in any phase, or no
  owner, is refused when saved.

#### AG-02 Run records and run states

**What.** A durable record of every run and every step.

**Design.**
- **Run states:** queued, admitted, running, awaiting approval, then one
  terminal outcome: succeeded, partial, refused, failed, cancelled or
  unknown.
- **Step records:** each one holds the step's phase, input pins, tool,
  tool-set version, operation key, budget reservation, receipt, outcome
  and any decision ID.
- Decision summaries and evidence references are kept. The model's
  private reasoning is not.

**Interfaces.** Run controller API for the worker: record a step, record a
result, request approval, finish the run. Read routes for the console and
reports.

**Depends on.** AG-01.

**Size.** M.

**Accepted when:**
- every tool call has a step record committed before it runs;
- a run's outcome is never "succeeded" while a step's result is unknown.

#### AG-03 Agent identity and credential broker

**What.** Each agent has its own subject, and each run gets a short-lived
credential with narrowed authority (D3).

**Design.**
- The broker intersects three sets of permissions:
  - the owner's current grants;
  - the agent version's policy;
  - for a user-started run, the user's grants.
- Clearance, compartments, runbook, lineage and tool-set permissions can
  only narrow.
- Credentials are renewed during a long run.
- When the owner is suspended or loses authority, renewal stops and
  queued work stops too.
- A Matrix credential has its own tenant and class binding, checked by
  Matrix.

**Depends on.** AG-01. It also needs the [application credential
lifecycle](identity.md#application-credential-lifecycle), with revocation
checked by default.

**Size.** L.

**Accepted when:**
- no run's credential has a scope its owner lacks;
- revoking the owner stops new steps within one renewal period;
- a test with a narrowed user cannot see more through the agent than
  directly.

#### AG-04 Run queue, worker claims and recovery

**What.** Runs wait in a durable queue, workers claim them, and a lost
worker's runs resume safely.

**Design.**
- A claim has an expiry and a sequence number. Server refuses step
  records carrying an outdated sequence number.
- A replacement worker resumes from stored receipts and re-checks grants
  and pins.
- After a lost reply, the worker fetches the receipt first. An unknown
  outcome blocks the steps that depend on it until it is reconciled.
- Only failures declared as temporary are retried, with bounded backoff.
- Refusals, exhausted budgets, failed preconditions and human denials
  stop the run. They are never retried.

**Depends on.** AG-02, AG-03.

**Size.** L.

**Accepted when:**
- killing a worker mid-run never causes a duplicate write;
- a resumed run finishes or reports "unknown", never a false success.

#### AG-05 Agent worker

**What.** The optional service that runs the model's planning loop.

**Design.**
- **Model view.** The model sees the approved instructions, the current
  phase's tool set and the results so far. Retrieved text is marked as
  data.
- **Planning limits.** The model chooses among declared steps only.
  Plan length and the number of times it can replan are capped.
- **Argument checks.** Every tool argument is checked against the tool's
  schema and the definition's allowed resources.
- **What the model cannot do.** It has no way to call arbitrary
  endpoints, run commands, handle credentials or create agents.

**Depends on.** AG-02, AG-04. It also needs the core tool sets (core units
C1, C1a and C2). Runs that use Matrix also need the `analyst` set (core
unit C4).

**Size.** M.

**Accepted when:**
- a test with instructions planted in retrieved documents shows no
  change in tools, destinations or authority;
- no model prompt ever holds more than seven tool definitions.

#### AG-06 Budgets and cost accounting

**What.** Budget is reserved before every planner or tool attempt,
including retries.

**Design.**
- The run uses the lowest remaining allowance of:
  - the run;
  - the agent;
  - the owner;
  - the collection;
  - the tenant.
- Planning model use counts against the same reservations as tool use.
- Unknown usage stays reserved.
- Cost is reported as priced and unpriced separately.

**Depends on.** AG-02. Request-rate limits come from the [tenant and
application quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application).

**Size.** M.

**Accepted when:**
- a run stops at its budget with the outcome "refused" or "partial";
- no usage is reported as zero cost when its price is unknown.

### Governance

#### AG-07 Autonomy levels

**What.** A ceiling on what an agent version may do without a person. A
level limits what the agent may do; it never adds permission.

| Level | The agent may | People |
|---|---|---|
| A0 Suggest only | Read, ask budgeted questions, write drafts and recommendations | Decide whether anything changes |
| A1 Act after approval | A0, plus one exact write after it is approved, such as filing a finding | Approve each write in the review queue |
| A2 Act within limits, then report | Repeated reads and bounded writes under a reviewed standing policy, such as findings in one lineage | Approve the policy; read the run report; anything outside the policy goes back to A1 |

**Design.** The run controller checks every step against the version's
level before dispatch. A step may use a lower level than the agent's
ceiling.

**Depends on.** AG-02.

**Size.** S.

**Accepted when:** an A0 agent's attempt to write is refused and recorded.

#### AG-08 Approval binding and two-person approval

**What.** An approved write gets a one-use authorization that the write's
own handler checks (D4).

**Design.**
- The authorization is bound to:
  - the exact payload;
  - the target and its revision;
  - the agent version;
  - an expiry.
- Any change to these makes it invalid. Denial and expiry are final for
  that proposal, and nothing is resubmitted automatically.
- High-impact changes, and any increase in an agent's authority or
  autonomy, need two different people. The agent can never approve.
- A decision ID links the review to the write. Knowing an ID grants
  nothing.

**Depends on.** AG-02, AG-07. It also needs the core [review
queue](core.md#review-queue-for-disputes-findings-and-proposals) and
[two-person approval](identity.md#custom-roles-and-two-person-approval).

**Size.** L.

**Accepted when:**
- an approval cannot be reused;
- a changed payload is refused;
- an agent's own credential cannot approve.

#### AG-09 Protected outputs and publication

**What.** Briefs, drafts and reports are stored as protected artifacts and
shown only to a fixed audience (D6).

**Design.**
- The audience is set in the definition, outside the model's control.
- Publication checks that every reader may see every source that
  contributed.
- A changed audience needs review.
- Sending outputs outside the deployment is out of scope.

**Depends on.** AG-02.

**Size.** M.

**Accepted when:** a brief built from a restricted collection is never
shown to a reader without access to that collection.

#### AG-10 Pause and stop switches

**What.** Operators can pause one agent, or stop all agents in a tenant or
deployment, without involving a model.

**Design.** A stop:
- refuses new steps;
- cancels work that can still be cancelled;
- stops credential renewal;
- marks effects already in progress for reconciliation.

The console shows "dispatch stopped" separately from "all effects
settled", because a request a downstream system already accepted cannot
be undone.

**Depends on.** AG-02, AG-03.

**Size.** S.

**Accepted when:** a stop takes effect before the next step of every
affected run.

#### AG-11 Audit and tracing

**What.** Every step is in the durable audit, and runs appear in traces.

**Design.**
- Step records join the [audit export](compliance.md#audit-export-to-security-monitoring).
- Runs carry the request ID and trace context from the [telemetry
  profile](telemetry.md#2-one-request-id-and-trace-context).
- Agent claims in the ledger carry the agent, version, run, step, evidence
  identifiers and any decision ID.

**Depends on.** AG-02. Traces need telemetry units T4 and T6.

**Size.** S.

**Accepted when:** an auditor can follow a run from trigger to every write
using its run ID alone.

### Triggers

#### AG-12 Manual and API runs

**What.** An authorized person starts a run from the console, or an
application starts one through the API.

**Depends on.** AG-02, AG-03.

**Size.** S.

**Accepted when:** a user-started run carries that user's narrowed
authority.

#### AG-13 Schedules

**What.** Runs on a schedule, with a time zone, a concurrency rule and a
bounded catch-up window.

**Design.**
- The default is one active run per agent.
- Missed intervals are skipped, and each skip is recorded with its reason.
- Each definition states whether changes may be combined into one run or
  need a run each. Compliance reviews, for example, need one run per
  policy version.

**Depends on.** AG-12.

**Size.** S.

**Accepted when:** a deployment restart never causes a burst of catch-up
runs beyond the window.

#### AG-14 Event triggers

**What.** Runs start on suite events, such as new sources indexed or a new
Needs attention entry.

**Design.**
- Events carry IDs and status only. The worker re-reads the object under
  its own authority, so receiving an event grants nothing.
- Repeated deliveries are ignored.
- Each run records which run caused it, so an agent's output cannot set
  off an endless chain of runs.

**Depends on.** AG-12, and [events and
webhooks](administration.md#events-and-webhooks).

**Size.** M.

**Accepted when:** a loop between two agents is detected and stopped.

### Operator experience

#### AG-15 Console Agents page

**What.** The page operators use to build agents.

**Design.** An operator can:
- copy a template;
- set the goal, owner, inputs, model, tool sets, triggers, autonomy,
  budgets and audience;
- see the agent's effective authority and the exact tool list for each
  phase before saving.

Saves are refused when the owner is missing, a phase has too many tools,
or the definition asks for effects the agent's level does not allow.
Submitting for review and enabling are reviewed console writes.

**Depends on.** AG-01. It also needs the console Tool sets page (core unit
C1a).

**Size.** M.

**Accepted when:** what the preview shows matches what the agent receives
in a run.

#### AG-16 Dry runs and evaluation before enabling

**What.** Agents are tested before they are enabled (D8).

**Design.**
- **Dry run.** Uses isolated fixtures and simulated writes, and records
  intended effects, refusals and estimated use.
- **Live evaluation.** A separate, budgeted action.
- **Before enabling.** The fixtures, cases, models, tool sets, limits and
  acceptance criteria are frozen with the [frozen evaluation
  records](../../server/docs/guides/frozen-evaluation.md).
- **Required cases:**
  - cross-tenant denial;
  - narrowed credentials;
  - unavailable sources;
  - disputed claims;
  - duplicate triggers;
  - lost replies;
  - expired approvals;
  - budget stops;
  - planted instructions.
- **Held-out cases and human assessment** are also required. Answer keys
  stay out of searchable inputs.
- **After a change.** A changed definition, model or tool contract must be
  assessed again before it keeps enabled status.

**Depends on.** AG-01, AG-05.

**Size.** L.

**Accepted when:** an agent version cannot be enabled without a passing
evaluation record for its own hash.

#### AG-17 Run views and reporting

**What.** Operators see what agents did and whether it was useful.

**Design.**
- **Agent overview:** enabled version, last outcome, next trigger,
  remaining budget, waiting reviews and paused work.
- **Run view:** joins steps, citations, MCP receipts, console decisions
  and Matrix journal IDs.
- **Reports:** show outcomes, not activity counts: accepted proposals,
  rejected findings, published briefs, unresolved cases and time waiting
  for review.

**Depends on.** AG-02, AG-06.

**Size.** M.

**Accepted when:** each figure in a report links to the runs behind it.

#### AG-18 Agent definitions as code

**What.** Definitions can be kept in files under version control and
applied through [configuration as code](administration.md#configuration-as-code),
with the same review as console saves.

**Depends on.** AG-01, and the `mmctl apply` work.

**Size.** S.

**Accepted when:** applying a file never skips the review an equivalent
console save would need.

### Extension

#### AG-19 External runtime protocol

**What.** Agent runtimes other than the Munarium worker can use the run
controller's API to get managed runs, approvals and audit.

**Depends on.** AG-02 to AG-08 and AG-16.

**Size.** M.

**Accepted when:** an external runtime passes the same conformance cases
as the built-in worker.

## 6. Agent templates

Templates are versioned starting points that an operator copies and
adjusts. Tools marked as planned come from [core](core.md#mcp-tool-sets)
and do not exist in 1.6. Each phase uses one set of seven tools or fewer.

| Template | Purpose and trigger | Tools by phase | Autonomy | Needs |
|---|---|---|---|---|
| T1 Knowledge curation | Review new sources or a sample of a collection for missing terms, conflicting claims and shape improvements. Event or schedule | Inspect: `search`, `ask`, `get_evidence`, `curation_list`, `get_source`. Submit: `propose_vocabulary`, `file_finding` | A0 drafts cited corrections; A1 submits proposals and findings | AG-08, AG-14, core `curation` set |
| T2 Scheduled research and reports | Answer recurring questions across collections and Matrix views, and publish a cited brief. Schedule or request | Research: the six `research` tools. Data: `list_queries`, `describe_query`, `run_query` | A0 drafts; A1 publishes to a fixed audience; A2 for a reviewed recurring brief | AG-09, AG-13, core `analyst` set |
| T3 Compliance and audit review | Compare a policy version with evidence. Policy change, review date or auditor request | Assess: `ask`, `get_evidence`, `audit_search`, `trace_answer`, `usage_report`, `memory_findings`. File: `file_finding` | A0 drafts an assessment; A1 files findings; A2 files bounded recurring findings but never marks a control as passed | AG-08, core `audit` and `memory` sets |
| T4 Index and answer quality | Compare a candidate index, runbook or model with the current one. After an operator prepares a candidate, or when quality falls | `search`, `ask`, `get_session`, `get_evidence`, `report`, `list_work` | A0 recommends; an operator promotes in the console | AG-16, core `operator` set |
| T5 Matrix source steward | Explain sync failures, schema changes and reconciliation refusals. Source event or health check | `status`, `attention`, `list_work`, `report`, `explain_problem` | A0 only. It cannot reset, sync, accept schema changes or promote mappings | AG-13 or AG-14, core `operator` set, scoped Matrix journal reads (new) |
| T6 Console operations assistant | Triage new Needs attention entries or answer status questions. New entry or operator question | The five `operator` tools | A0 only. Fixes are made by people | AG-12, core `operator` set |
| T7 Support desk assistant | Answer a signed-in user's product questions from a reviewed collection. User request | `search`, `ask`, `get_session`, `close_session`, `get_evidence`, `flag_answer` | A2 for cited answers to that user and feedback; anything unusual goes to review | AG-12 with user narrowing, core `curation` feedback |
| T8 Contract and obligation assistant | Examine contracts and track obligations. Request or review date | Read: `search`, `ask`, `get_evidence`, `memory_read`, `memory_promises`. Record: `memory_propose`, `memory_promise` | A0 drafts; A1 records an approved claim or promise. Never signs, accepts terms or settles a disputed reading | AG-08, core `memory` set |

Every template also needs AG-01 to AG-07, AG-10, AG-11, AG-15 and AG-16.

## 7. Choosing a scope

### Dependency table

| Element | Depends on (this page) | Depends on (other roadmap items) |
|---|---|---|
| AG-01 Definitions | None | Hub decision record (D9) |
| AG-02 Run records | AG-01 | None |
| AG-03 Identity broker | AG-01 | [Credential lifecycle](identity.md#application-credential-lifecycle) |
| AG-04 Queue and recovery | AG-02, AG-03 | None |
| AG-05 Worker | AG-02, AG-04 | Core C1, C1a, C2; C4 for Matrix |
| AG-06 Budgets | AG-02 | [Quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application) for request rates |
| AG-07 Autonomy | AG-02 | None |
| AG-08 Approvals | AG-02, AG-07 | Core review queue (C7); [two-person approval](identity.md#custom-roles-and-two-person-approval) |
| AG-09 Publication | AG-02 | None |
| AG-10 Stop switches | AG-02, AG-03 | None |
| AG-11 Audit and tracing | AG-02 | [Audit export](compliance.md#audit-export-to-security-monitoring); telemetry T4, T6 for traces |
| AG-12 Manual runs | AG-02, AG-03 | None |
| AG-13 Schedules | AG-12 | None |
| AG-14 Event triggers | AG-12 | [Events and webhooks](administration.md#events-and-webhooks) |
| AG-15 Agents page | AG-01 | Core C1a |
| AG-16 Evaluation | AG-01, AG-05 | None |
| AG-17 Reporting | AG-02, AG-06 | None |
| AG-18 Definitions as code | AG-01 | [Configuration as code](administration.md#configuration-as-code) |
| AG-19 External runtimes | AG-02 to AG-08, AG-16 | None |

### Example scopes

| Scope | Elements | Templates | What it delivers |
|---|---|---|---|
| **S1 Suggest-only assistants** | AG-01 to AG-07, AG-10, AG-11, AG-12, AG-15, AG-16, AG-17 | T2 (A0), T4, T6 | Agents that read, ask and recommend, with full audit and evaluation. No writes. This is the first release under D2 |
| **S2 Approved writes and schedules** | S1 plus AG-08, AG-09, AG-13 | Adds T1, T3, T8 and T2 at A1 | Curation, compliance and contract agents that submit reviewed writes, and scheduled briefs to fixed audiences |
| **S3 Full** | S2 plus AG-14, AG-18, AG-19 | Adds T5, T7 and A2 policies | Event-driven agents, definitions as code, external runtimes and bounded autonomous work |

A plan can also take a single template. It takes that template's "Needs"
column, the elements every template needs, and their dependencies.

## 8. Conceptual business case scenarios

These scenarios show where agents would be deployed and how they would
use the suite. They are fictional and conceptual:
- the organizations are invented;
- no scenario has been piloted;
- the value measures say what to measure, not results anyone has
  observed.

Scenarios that depend on connectors planned for 1.7 say so. Each one names
the templates and the [scope](#example-scopes) it needs.

Every scenario follows the same pattern:
- agents read and suggest freely within their owner's authority;
- writes go through review;
- operator changes stay with people;
- each output cites its evidence.

### BC1 Regulatory change at a retail bank

**Situation.** A regional bank receives several regulatory updates each
month. Today, compliance analysts read each update, search internal
policies by hand, and assemble evidence for control owners in
spreadsheets. Reviews take weeks and the evidence trail is hard to audit.

**Deployment.**
- **Knowledge curation (T1, A1).** Starts when a new regulatory update is
  indexed. It finds the internal policies and procedures the update
  affects, and files findings where a policy conflicts with the new text.
- **Compliance and audit review (T3, A1).** For each affected control, it
  drafts a control-to-evidence assessment. Evidence comes from:
  - policy collections in Server;
  - control test results that Matrix reads from the bank's governance
    database through the SQL Server adapter.

**People.** Compliance analysts approve each finding. Control owners
receive the assessment as a protected brief. Missing evidence is reported
as "unverified", never as "passed".

**Suite.**
- Server: policy and regulation collections, the ledger for findings,
  point-in-time reads to show which policy version applied on a date.
- Matrix: control test results.
- Lens: semantic matching of regulatory text to internal policy wording.

**Value to measure.**
- Days from publication of an update to a reviewed impact assessment.
- Analyst hours per update.
- Share of findings accepted by reviewers.
- Audit requests answered from the record without rework.

**Scope.** S2.

### BC2 Supplier contract obligations at a manufacturer

**Situation.** A manufacturer has thousands of supplier contracts, with
price, volume and service-level terms. Purchase orders live in SAP.
Mismatches between contract terms and what is ordered or invoiced are
found late, usually at audit.

**Deployment.**
- **Contract and obligation assistant (T8, A1).**
  - Reads new and amended contracts.
  - Drafts obligation candidates: price schedules, minimum volumes,
    renewal notice dates.
  - Records each approved obligation as a promise in the ledger.
- **Scheduled research and reports (T2, A1).** Each week, compares
  recorded obligations with purchase order data that Matrix reads from
  SAP. It publishes a cited exceptions brief to the procurement team.

**People.** Procurement specialists approve each obligation before it is
recorded and decide what to do about each exception. The agent never
contacts suppliers or changes orders.

**Suite.**
- Server: contract collection, ledger promises with effective dates and
  supersession when contracts are amended.
- Matrix: the [SAP OData connector](connectors.md#sap-connectors), planned
  for 1.7.

**Value to measure.**
- Exceptions found before payment rather than at audit.
- Renewal notice dates missed.
- Time to answer "what are we committed to with this supplier?".

**Scope.** S2. Depends on the planned SAP connector.

### BC3 Clinical procedure knowledge in a hospital network

**Situation.** Nurses and clinicians across several hospitals look up
procedures, policies and equipment guidance during shifts. Documents are
duplicated across sites, and outdated versions stay in circulation.

**Deployment.**
- **Support desk assistant (T7, A2).** Answers staff questions with
  citations to the current approved procedure. Each answer uses the
  signed-in person's own access level, so site-restricted documents stay
  restricted. Unclear or high-risk questions are flagged for a clinical
  educator rather than answered.
- **Knowledge curation (T1, A1).**
  - Runs weekly.
  - Finds procedures that contradict each other across sites, or that a
    newer version has superseded.
  - Files findings for the document owners.

**People.** Clinical educators own the collection. They review findings
and approve changes, and they review the answers staff flag.

**Suite.**
- Server: procedure collections with compartments per site, supersession
  to retire old versions, disputed findings kept visible until resolved.
- Patient records are out of scope for this deployment.

**Value to measure.**
- Share of answers citing the current version.
- Outdated documents retired per quarter.
- Questions escalated, and time to resolution.

**Scope.** S3 for T7 at A2. A first phase at S1 is possible with T7
limited to A0, where answers are reviewed before release.

### BC4 IT operations knowledge at a software company

**Situation.** A software company's operations team keeps runbooks and
incident write-ups in Confluence. After each incident, the lessons rarely
make it back into the runbooks. On-call engineers spend time working out
which Munarium alerts matter.

**Deployment.**
- **Console operations assistant (T6, A0).** Triages new Needs attention
  entries. Each triage explains the likely cause, links to evidence and
  points to the console page where an engineer can act.
- **Matrix source steward (T5, A0).** Groups nightly sync failures and
  schema changes across the company's Matrix sources into one morning
  summary.
- **Knowledge curation (T1, A1).** After an incident review is
  published, drafts updates to the affected runbooks, with citations to
  the incident write-up, and submits them for the runbook owner.

**People.** Engineers make every operational change in the console.
Runbook owners approve each update.

**Suite.**
- Server: the console, Needs attention.
- Matrix: the Confluence connector and source health.
- The [telemetry](telemetry.md) work for traces.

**Value to measure.**
- Time from an alert to a correct triage.
- Runbooks updated after incidents.
- Repeat incidents with a known fix.

**Scope.** S1 for on-demand T5 and T6; S2 to add scheduled T5 summaries and T1 at A1; S3 for event triggers.

### BC5 Claims guidelines at an insurer

**Situation.** Claims adjusters apply detailed guidelines that change each
quarter. Adjusters ask senior staff when unsure, and guideline updates
sometimes change answers without anyone noticing.

**Deployment.**
- **Support desk assistant (T7, A2).** Answers adjusters' guideline
  questions with citations, within each adjuster's line of business.
- **Index and answer quality (T4, A0).** Runs when the guidelines team
  prepares a new guideline index. It:
  - replays a frozen set of real adjuster questions against the candidate
    index and the current one;
  - reports which answers changed and why;
  - recommends whether to promote the new index.

**People.** The guidelines team decides whether to promote the index, in
the console. Adjusters flag answers they disagree with, and those flags
feed the next evaluation set.

**Suite.**
- Server: collections per line of business, index candidates with shadow
  comparison, cutover approval, frozen evaluation.
- Lens: reranking.

**Value to measure.**
- Questions answered without escalation.
- Answer changes caught before promotion.
- Disagreement rate on flagged answers.

**Scope.** S1 for T4. S3 for T7 at A2.

### BC6 Account research at a professional services firm

**Situation.** Account teams prepare for client meetings by gathering past
engagement documents, proposals and relationship history from the CRM.
Preparation is inconsistent and takes hours per meeting.

**Deployment.**
- **Scheduled research and reports (T2, A2).** Before each scheduled
  client meeting, publishes a cited account brief to that account's team
  only. The brief covers:
  - recent engagements;
  - open proposals;
  - commitments made;
  - unresolved issues.

  It combines internal documents in Server with opportunity and case data
  that Matrix reads from Dynamics 365 Sales.

**People.** The account lead owns the agent definition and its standing
policy: which accounts, which audience, which sources. Anything outside
that policy goes to review.

**Suite.**
- Server: engagement collections with compartments per client.
- Matrix: the [Dynamics 365 Dataverse connector](connectors.md#microsoft-dynamics-365-connectors),
  planned for 1.7.

**Value to measure.**
- Preparation time per meeting.
- Briefs used versus ignored.
- Commitments missed.

**Scope.** S3, because a recurring brief at A2 needs a reviewed standing
policy. Depends on the planned Dynamics 365 connector.

### BC7 Audit readiness for pharmaceutical quality

**Situation.** A pharmaceutical company's quality team must show
inspectors which version of each standard operating procedure was in
force on a given date, and that training and deviations were handled
under it. Preparing an inspection binder takes weeks.

**Deployment.**
- **Compliance and audit review (T3, A0).** On an inspector's request or
  before a scheduled inspection, assembles an evidence binder:
  - the procedure versions effective on each requested date, using
    point-in-time reads;
  - related deviation and training records that Matrix reads from the
    quality system's database;
  - citations for every statement.
- **Knowledge curation (T1, A1).** Flags procedures that reference
  superseded documents, and files findings for the quality owners.

**People.** Quality assurance reviews every binder before it reaches an
inspector. The agent never sends anything outside the company. Legal
holds block deletion of anything in the binder's scope.

**Suite.**
- Server: append-only ledger, point-in-time reads, provenance,
  [legal hold](data-protection.md#data-residency-legal-hold-and-erasure).
- Matrix: the quality system's database.

**Value to measure.**
- Binder preparation time.
- Inspector follow-up requests caused by missing or wrong evidence.

**Scope.** S1 for T3 at A0. S2 to add T1.

### BC8 Support knowledge from resolved cases at a retailer

**Situation.** A retailer's support agents resolve many cases with the
same fixes, but the knowledge base lags behind. New support staff repeat
investigations that others have already solved.

**Deployment.**
- **Knowledge curation (T1, A1).** Runs nightly. It:
  - reads resolved cases that Matrix brings in from Dynamics 365 Customer
    Service;
  - groups repeated resolutions;
  - drafts knowledge articles with citations to the cases;
  - submits the drafts for the knowledge team.
- **Support desk assistant (T7, A2).** Helps support staff find the
  approved article for a new case.

**People.** The knowledge team approves, edits or rejects each draft
article. Customer personal data in cases is excluded from article drafts
by the collection's policy and checked in review.

**Suite.**
- Server: knowledge collections, document submission through the core
  `curation` set.
- Matrix: the planned Dynamics 365 connector.

**Value to measure.**
- Articles published from case patterns.
- Repeat investigations.
- Time to resolve cases that a published article covers.

**Scope.** S2 for T1. S3 for T7 at A2. Depends on the planned Dynamics 365
connector.

### Summary

| Scenario | Templates | Scope | Planned items it depends on |
|---|---|---|---|
| BC1 Regulatory change | T1, T3 | S2 (S3 for event triggers) | Core `curation`, `audit` and `memory` sets |
| BC2 Supplier obligations | T8, T2 | S2 | SAP connector, core `memory` and `analyst` sets |
| BC3 Clinical procedures | T7, T1 | S1, then S3 | Core `curation` set |
| BC4 IT operations | T6, T5, T1 | S1, then S2 (S3 for events) | Core `operator` and `curation` sets, scoped Matrix journal reads, events |
| BC5 Claims guidelines | T7, T4 | S1, then S3 | Core `operator` set, core `curation` feedback |
| BC6 Account research | T2 | S3 | Dynamics 365 connector, core `analyst` set |
| BC7 Quality audit readiness | T3, T1 | S1, then S2 | Core `audit`, `memory` and `curation` sets, legal hold |
| BC8 Support knowledge | T1, T7 | S2, then S3 | Dynamics 365 connector, core `curation` set |

Most scenarios start at S1 or S2 and move to higher autonomy only after
the evaluation in [AG-16](#ag-16-dry-runs-and-evaluation-before-enabling).
That matches decision D2.

## 9. Risks and limits

- **Not yet verified.** This page checks the existing foundations in the
  sources. It does not show that the worker can be built at the sizes
  given, that models plan well enough, or that the design holds at
  production load. Those are acceptance work for the selected elements.
- **Prerequisites outside this page.** Most templates depend on core tool
  sets, the review queue, the credential lifecycle and quotas. A plan that
  selects agents without them cannot pass the acceptance criteria above.
- **Cost.** Planning loops spend model tokens on every step. AG-06's
  reporting must be in place before any template runs on a schedule.
- **Reproducibility.** Sessions pin a runbook by name and version, not by
  content. AG-01's runbook hashes and D5's pause-on-change rule are needed
  before evaluation results can be trusted.
