<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Core capabilities and MCP tool sets

This page is a proposal. Its open questions were decided on 9 December
2026 (see [Decisions](#decisions)). It reviews what Server,
Matrix and Lens do for an end user and for an agent in 1.6, lists the
enterprise use cases the suite could serve, and proposes the features that
close the gaps. Most of the weight is on MCP, because that is how agents
reach the suite.

Revisions read: Server at `467e087`, Matrix at
`6c8468c50235b74212408c44ecb193dc8b8a7e1d` and Lens at
`f0046322d45d6754eedec46d6a51ef80425da29e`. Statements under "1.6 today"
were checked against the linked files. Everything under "Proposal" is new.

## Summary

- **Server has separate research, audit and operator sets.** The default
  endpoint keeps its six tools. Named auditors can inspect activity and
  answer traces. Operations assistants can read status and tenant counts.
  Governed memory, curation and operator actions remain native API or
  console tasks.
- **Matrix has its own MCP endpoint** with one tool per reviewed query. It
  uses an older protocol revision than Server and its listing has no size
  bound.
- **Proposal: configurable tool sets.** The tool catalog may hold any
  number of tools, but an agent is never offered more than seven at once.
  Operators group tools into sets in the admin console, starting from six
  built-in sets: research, agent memory, structured-data analysis,
  curation, audit and operations. A set may have fewer than seven tools,
  and operators may group tools differently for their own use cases. A
  credential names the sets it may use, and each MCP URL lists one set.
- **Every set keeps the 1.5 rules:** the caller's own authority on every
  call, a closed compiled tool table, a durable audit record before
  anything runs, and operator opt-in.
- **Beyond MCP:** statement-level answer checks, turn-time parameters for
  structured evidence, a review queue for disputes and findings, answer
  feedback, retrieval filters and an approximate semantic index.

Related roadmap items are linked, not repeated: [identity](identity.md),
[quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application),
[audit export](compliance.md#audit-export-to-security-monitoring),
[events and webhooks](administration.md#events-and-webhooks),
[telemetry](telemetry.md), [connectors](connectors.md) and
[model access](models.md).

## 1.6 today

### Capabilities

| Capability | What it does | Source |
|---|---|---|
| Fact ledger | Append-only claims with supersession. A blocked claim is recorded `disputed` with gate findings, never dropped. One `as_of_seq` pin bounds facts, anchors, promises and counters. | [Server README](../../server/README.md), [REST reference](../../server/docs/api/rest.md) |
| Governed retrieval | Lexical plus vector search with a provenance envelope (document IDs, content hashes, index version). Indexes are immutable versions, and cutover needs approval. | [Architecture](../../server/docs/concepts/architecture.md) |
| Collections and access | Each collection has an access level and compartments. Capability tokens carry level, compartments, scopes and a runbook allowlist. | [Platform features](../../server/docs/guides/platform-features.md) |
| Vocabularies and checked answers | Per-collection vocabularies expand queries. Answers carry exact quotations that Server checks against the pinned index. Publications are selected by `effective_on`. | [Collection guide](../../server/docs/guides/collection-vocabularies.md) |
| Runbooks and sessions | A runbook is a versioned retrieval application over several collections. A session pins the runbook version and the clearance at open. | [Platform features](../../server/docs/guides/platform-features.md) |
| Evidence hierarchy | A research profile layers documents, Matrix data views and ledger facts. A truncated block cannot support a completeness claim, and a refusal is disclosed in the answer context. | [Evidence hierarchy](../../server/docs/guides/evidence-hierarchy.md) |
| Sealed evidence and packages | Sealed manifests and canonical CSV rows, read with an audited scope. The Python client exports a verifiable evidence package with optional Office renderings. | [REST reference](../../server/docs/api/rest.md), [Python client](../../clients/python/README.md#evidence-packages) |
| Reports and console | Usage, audit, cost, budget, inference and evidence reports. One operator console covers Server, Matrix and inference, and every console write is reviewed and audited. | [Console guide](../../server/docs/guides/console.md) |
| Matrix | Read-only source adapters for PostgreSQL, MySQL, SQL Server, Cosmos DB, DynamoDB and landing files. Document sync from object stores, Confluence, Dropbox and folders. Reviewed query contracts whose results are sealed as evidence. Shadow-first reconciliation against the ledger. | [Matrix README](../../matrix/README.md), [adapter matrix](../../matrix/docs/adapters/build-matrix.md), [reconcile guide](../../matrix/docs/guides/mode-c-reconcile.md) |
| Lens | Self-hosted embedding (768 dimensions) and reranking on ONNX Runtime behind an OpenAI-style profile. Server enrolls it per collection. Production qualification is pending. | [Lens README](../../lens/README.md), [Lens guide](../../server/docs/guides/lens.md) |

### Server MCP tools

`POST /mcp` is off by default. The catalog is a compiled table of six tools
in [`mcp_tools.rs`](../../server/src/munarium-server/src/mcp_tools.rs),
documented in the [MCP operator guide](../../server/docs/ops/mcp.md#tools).

| Tool | Scope beside `mcp` | Kind | Native operation | Limits |
|---|---|---|---|---|
| `list` | `query` | Read | Dedicated filtered read of collections or runbooks | 100 per page. Filters before counting and paging. Cursors are bound to the caller's authority. |
| `search` | `query` | Read, keyed | `POST /v1.2/search` | One collection, `top_k` up to 50. |
| `ask` | `query` | Generating, keyed | `POST /v1.2/query`, or open a session and `POST /v1/sessions/{id}/turns` | Up to 64 collections or one runbook. Needs `MUNARIUM_MCP_PAID_TOOLS=enabled` and a generation policy. |
| `get_session` | `query` | Read | Bounded projection of `GET /v1/sessions/{id}` | One turn, or up to 10 turns per call. |
| `close_session` | `query` | Write, keyed | `POST /v1/sessions/{id}/close` | The caller's own session only. |
| `get_evidence` | `evidence_read` | Read | `GET /v1/evidence/{id}` and `/rows` | Up to 10,000 rows per page. Every read is audited. |

How the endpoint is authorized and governed, from the
[operator guide](../../server/docs/ops/mcp.md) and the
[design](../../server/docs/design/mcp-analysis.md):

- **Entry.** A tenant-bound capability token with the `mcp` scope. Static
  role tokens are refused, even with full native authority.
- **Two scopes per tool.** `mcp` only admits discovery. Each tool also
  needs its operation scope, on the listing and on a direct call. The
  scope constants are in
  [`munarium-access`](../../server/src/munarium-access/src/lib.rs).
- **Native checks still apply.** Each tool dispatches to the native handler
  with the caller's own bearer, so tenant, clearance, compartment and
  runbook checks run as they do on REST. Session tools add a stricter
  check: a narrower token cannot reach a session opened with wider
  authority.
- **Durable admission.** A PostgreSQL row in `mcp_invocations` is committed
  before any tool runs. If the commit is not acknowledged in time, nothing
  runs. On the memory store every tool call is refused.
- **Generation budgets.** No model call happens unless the operator enables
  paid tools and a trusted policy file names a budget owner and both a
  per-request and a daily token allowance for every contributing
  collection.
- **Recovery.** The three keyed tools take a client-chosen operation key. A
  repeat returns a receipt and never runs the work twice.
- **Bounds.** 1 MiB input, 256 KiB result, a call deadline and a
  concurrency limit inside the REST admission pool.
- **Protocol.** Revisions `2026-07-28` and `2025-11-25`, unary JSON
  responses, tools only. Prompts, resources, tasks and subscriptions
  answer "unknown method".

Everything else is native-only by design: the ledger, ingestion,
vocabularies, index lifecycle, providers, tokens, evidence writes and
reports
([dispatch boundaries](../../server/docs/design/mcp-analysis.md#6-dispatch-boundaries)).

**The tool-count decision.** On 3 December 2026 the maintainer decided that
the Server MCP catalog is "at most seven tools in total", replacing the
earlier eleven. The 1.5 catalog shipped with six
([implementation ledger](../../server/docs/design/implementation-ledger.md#maintainer-decisions-3-december-2026)).
The same decision said governed-memory reads would be folded in. They were
not: the six-tool catalog has none, and the design still lists them as
[deferred](../../server/docs/design/mcp-analysis.md#111-governed-memory-tools).
On 9 December 2026 the maintainer refined the ceiling for this roadmap: it applies
to what one agent is offered at any time, not to the catalog (see
[decision 1](#decisions)).

### Matrix MCP tools

Matrix serves `POST /mcp` on its query role
([Matrix MCP guide](../../matrix/docs/api/mcp.md),
[`mcp.rs`](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src/mcp.rs)).

- **Tools.** One per applied `QueryContract`, `MetricView` or `DataView`,
  named `<kind>.<asset>`. The input schema is the asset's declared
  parameters, measures and dimensions. There is no free-SQL tool.
- **Authority.** The same bearer, tenant, authorization class, budget and
  journal row as a REST execute, marked `via: "mcp"`. A refusal is a tool
  error with a typed code.
- **Results.** Rows plus an `evidence_id` that resolves through Server.
- **Limits.** Protocol `2025-03-26` only, which Server does not speak. The
  listing loads every applied asset for the tenant. It is not paged, and
  it is not filtered by the caller's authorization class; the class is
  checked when the tool is called.

Lens has no MCP endpoint and needs none. Only Server calls it.

## Use cases

| Use case | Users | What they need | Today | Gaps |
|---|---|---|---|---|
| Policy and compliance questions | Employees, compliance staff | Answers with exact citations, the version in force on a date, and no access beyond clearance. | `ask` with checked quotations, `effective_on` and governed publication IDs. Access levels and compartments. | Stateless collection questions lack sentence checks and answer feedback. No document date filter. |
| Customer support knowledge | Support agents, assistants | Fast answers across products, current content, a way to report a wrong answer. | Runbook sessions over several collections. Document sync through Matrix. Agents can flag answers and propose vocabulary for review. | An agent cannot propose a document. |
| Engineering and IT operations knowledge | Engineers, coding agents | Search from the editor, runbook answers, shared facts about systems. | The six MCP tools work from coding agents. Line-range locators for code. Search and ask accept path prefixes and media types. | No governed memory over MCP or document date filter. |
| Contract and procurement review | Legal, procurement | Clause citations, obligations as tracked facts, a statement of what was not searched. | Evidence hierarchy, promises in the ledger, paragraph and page locators. | Ledger reads and writes need static native credentials. Capability tokens cannot review disputed claims. |
| Regulated research and audit evidence | Researchers, auditors | Reproducible answers, sealed evidence, and proof of who asked what. | Point-in-time reads, sealed evidence, the audit report, evidence packages. | The audit set and answer trace require a named grant. Client qualification remains in C15. |
| Analysis over governed structured data | Analysts, analyst agents | Numbers from reviewed queries, cited to sealed rows, joined with document context. | Matrix per-query tools. Data views inside research profiles. | Two endpoints with different protocol revisions. Unbounded Matrix listing. Data view parameters are fixed when the runbook is written. |
| Knowledge curation and governance | Knowledge owners, stewards | Find stale or disputed content, approve changes, and keep vocabulary current. | Review queue, vocabulary proposals, source denial, cutover approval. | Review events and automatic assignment remain open. |
| Agent memory for multi-agent systems | Agent platforms | Shared, attributable memory with conflict handling and time travel. | The ledger does this natively. | No MCP access. No capability token scoped to a set of lineages. |

## MCP tool sets

### Design

The design separates three things:

- **The tool catalog.** Every tool is compiled into Server or Matrix, with
  a fixed name, description, schema and dispatch route. The catalog may
  hold more than seven tools in total.
- **Tool sets.** A tool set is a named group of at most seven tools from
  the catalog, for one kind of use or one kind of solution. Operators
  define and edit sets in the admin console. A set may hold fewer than
  seven tools, and different deployments may group the same tools
  differently.
- **Listings.** When an agent calls `tools/list`, Server computes the
  listing at that moment from one set, filtered by the caller's scopes and
  the collection policy. A listing therefore never exceeds seven tools, and
  is often smaller.

**The seven-tool ceiling.** No agent or prompt is ever offered more than
seven tools to choose from. Server enforces this in two places:
- the console refuses to save a set with more than seven tools;
- the listing code refuses to return more than seven, as a second check.

Each set is listed at its own URL, so a client that connects to two sets
gets two separate listings, never one merged list of more than seven.

**Built-in sets.** Server ships six sets as starting templates. Operators
can use them as they are, copy and change them, or create sets of their
own.

| Set | For | Tools | Writes | Host |
|---|---|---|---|---|
| `research` | Search and cited answers | 6 | Session state only | Server |
| `memory` | Governed agent memory | 6 | Claims and promises, gated | Server |
| `analyst` | Reviewed queries over structured sources | 3 | None | Matrix |
| `curation` | Proposals and feedback from knowledge workers | 6 | Proposals only | Server |
| `audit` | Read-only governance and audit | 6 | None | Server |
| `operator` | Read-only operational status | 5 | None | Server |

The default Server 1.7.0 build includes the [Code Mode](codemode.md#who-controls-it)
tool and the `evidence` set. The set and the tenant switch start off.
The tool runs agent-written code on a separately configured worker.
The tool needs a written exception to the rule, at the end of this section, that a tool never
takes a free-form query language.

Examples of operator-defined sets: a `support-desk` set with `search`,
`ask`, `get_evidence` and `flag_answer`; or a `contract-review` set that
combines `research` reads with the `curation` proposal tool.

**Configuring sets in the admin console.** A new Tool sets page in the
console:
- lists the catalog, showing each tool's description, whether it reads or
  writes, and the scope it requires;
- lets an operator create, copy, edit, enable, disable and retire a set;
- shows a preview of exactly what a given credential would see on each
  set's URL;
- records the version of each set.

Saving a set is a reviewed console write, bound to a decision ID and
audited, like other console writes. Changes take effect at the next
listing with no restart, and each `mcp_invocations` row records the set
name and version that the call used.

**Why sets add enterprise value.** An agent that sees many tools chooses
worse and can do more than it should. A set gives each agent the least
authority for its job, and gives a reviewer a short list to approve.
Because sets are configured rather than compiled, each organization can
fit them to its own use cases without a release.

**Routes.**
- `POST /mcp` serves the set named `research`, exactly as today.
- `POST /mcp/{set}` serves any other enabled set.
- A token carries a new claim that lists the sets it may enter. A token
  without the claim may enter `research` only.

**Fewer tools, not more arguments.** Sets follow the 1.5 pattern of a
`kind` argument for closely related reads, as `list` does today. A tool
never takes a route, a method or a free-form query language.

### Rules every set keeps

These are the 1.5 rules
([design rules](../../server/docs/design/mcp-analysis.md#3-design-rules)),
applied without change:

1. **Caller's authority only.** Every tool dispatches with the caller's
   bearer. Tenant comes from the token. Access level, compartments,
   runbook allowlist and source retention are checked by the native
   handler. No set has a privileged path.
2. **Three checks.** The `mcp` scope, the set claim and the operation scope
   are each required on the listing and on a direct call.
3. **Closed catalog.** Every tool is compiled. A set can only select tools
   from the catalog. It cannot define a tool, change a tool's description
   or schema, or widen a tool's dispatch. A unit test checks every tool
   form against a separately maintained route allowlist.
4. **Durable admission first.** One `mcp_invocations` row, now carrying the
   set name, is committed before any tool reads or writes.
5. **Writes are keyed.** Every write takes an operation key and returns a
   receipt on repeat.
6. **Budgets.** Generation keeps the per-collection policy. Other calls
   fall under the
   [per-credential quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application)
   once they exist.
7. **Fixed metadata.** Tool names, descriptions and schemas do not depend
   on tenant data. Returned text is untrusted data.
8. **No authority tools.** No set can issue or revoke tokens, approve a
   cutover, change a provider or budget, or delete anything.

### Enabling a set

| Level | Control | Default |
|---|---|---|
| Deployment | The console's Tool sets page enables or disables each set. A disabled set has no route. A deployment setting can lock the page and load sets from a file instead, for configuration as code. | `research` only, when MCP is enabled |
| Credential | The broker requests sets when it calls `POST /v1/access-tokens`. The console token form and `/admin/mcp` show them. | No claim, so `research` only |
| Collection | The [trusted policy](../../server/docs/ops/mcp.md#collection-policy) lists the sets that may read each tenant collection. | Existing access without a file. With a file, only `research` can read unlisted collections. |
| Lineage | [Version 2 of the same policy](../../server/docs/ops/mcp.md#rules-for-ledger-lineages) lists the sets that may read each ledger lineage through a runbook. Write limits arrive with `memory`. | Existing access without lineage rules. With them, only `research` can read unlisted lineages. |

The set claim and the new scopes are shared wire semantics. They need a
shared decision record and a contract export before implementation, as
`mcp` and `evidence_read` did. The proposed record for 1.7.0 is
[MCP tool sets: the shared semantics](../../server/docs/design/mcp-tool-sets-decision.md).

### `research` (existing)

**Purpose.** Search and cited answers for a user's assistant.

**Tools.** The six in the table above keep their names and receipts.
`search` and `ask` accept optional source path prefixes and media types.
Governed collection questions also accept publication IDs. One slot stays free.

**Proposal (S).** Keep the catalog and add statement support results in
`ask` responses.

### `memory` (new)

**Purpose.** Let agents read and write the governed ledger: shared facts,
commitments and conflicts, with history.

**Today.** The ledger API exists on REST and gRPC but takes static `rw` or
`ro` tokens. A static `rw` token can write to any lineage in its tenant.
The design names nine memory tools and defers them.

| Tool | Contract | Kind | Scope | Native operation |
|---|---|---|---|---|
| `memory_read` | Read `head`, `facts` (with `scope_prefix`, `statuses`, `as_of_seq`), one `claim` or `lineage`. | Read | `memory_read` | `GET /v1/versions/{id}/head`, `/facts`, `/lineage`, `GET /v1/claims/{id}` |
| `memory_context` | Compose a token-bounded context for a scope, optionally pinned. | Read | `memory_read` | `GET /v1/versions/{id}/context` |
| `memory_findings` | List gate findings by severity or rule. | Read | `memory_read` | `GET /v1/versions/{id}/findings` |
| `memory_promises` | List open or fulfilled promises, optionally pinned. | Read | `memory_read` | `GET /v1/versions/{id}/promises` |
| `memory_propose` | Propose a claim with `expected_head`. A `disputed` result with findings is a completed outcome, not an error. | Write, keyed | `memory_write` | `POST /v1/versions/{id}/claims` |
| `memory_promise` | Open or fulfill a promise. | Write, keyed | `memory_write` | `POST /v1/versions/{id}/promises`, `/fulfill` |

**Governance.**

- A token lists the lineage IDs it may reach. An absent list grants none.
- The native ledger handlers must accept these capability tokens. That is
  the main cost, and it needs a shared decision and client conformance
  review.
- The MCP operation key maps to the native `Idempotency-Key`. A head
  mismatch is a normal, retryable conflict.
- Nothing here edits history. A correction is a new claim that supersedes.
- Version creation, raw event append, anchors, counters and digests stay
  with the application that owns the lineage.
- In a multi-agent system each agent has its own token and uid, so every
  claim is attributable. Give many agents `memory_read` and few
  `memory_write`.

**Size.** L. Priority 1.

### `analyst` (Matrix)

**Purpose.** Numbers from reviewed queries, each cited to sealed rows.

**Today.** One tool per applied asset, as described above. A tenant with
60 contracts shows 60 tools.

| Tool | Contract | Kind | Authority | Maps to |
|---|---|---|---|---|
| `list_queries` | Page the contracts, metric views and data views the caller's class may run, with descriptions. | Read | Matrix bearer | Asset registry, filtered by class |
| `describe_query` | Return one asset's parameter schema, allowed values, measures and dimensions. | Read | Matrix bearer | The schema Matrix already generates per tool |
| `run_query` | Run one asset by name with arguments. Returns rows and an `evidence_id`. | Read, sealed | Matrix bearer and class | The same `execute_intent` path as REST |

**Governance.**

- There is still no SQL argument. `run_query` validates arguments with the
  validator every plane already uses, and an undeclared measure or
  parameter is refused.
- One thing is lost: today the bound is also in each tool's schema.
  `describe_query` returns the same schema so a client can still validate
  before it calls.
- Matrix stays the authority for its sources. Server and Matrix still meet
  only at the wire contract. No tool crosses that boundary.
- Evidence rows are read through Server's `get_evidence`.

**Proposal (M).**

- Add the fixed set as a second Matrix profile. Keep per-asset tools as
  the default for one release, with paging and class filtering added to
  that listing.
- Serve the two revisions Server serves, and keep `2025-03-26` for
  existing clients.
- With
  [several Matrix deployments](deployment.md#several-matrix-deployments-per-server),
  each deployment serves its own URL.

Priority 2.

### `curation` (new)

**Purpose.** Let knowledge workers and their agents improve a corpus
without giving them control of it.

**Today.** Capability scopes `ingest`, `vocabulary` and `findings` already
exist on native routes. None is reachable over MCP. There is no feedback
record and no proposal record.

| Tool | Contract | Kind | Scope | Maps to |
|---|---|---|---|---|
| `curation_list` | List `sources`, `vocabulary`, `findings` or `proposals` for a collection the caller can read. | Read | `query` | Existing reads, plus the new proposal store |
| `get_source` | Read one source's metadata and extraction status. Never the bytes. | Read | `query` | `GET /v1/sources/{source_id}` |
| `submit_document` | Upload one bounded document to a collection the caller is cleared for. | Write, keyed | `ingest` | `POST /v1/ingest` |
| `propose_vocabulary` | Record a proposed term change with a reason. | Write, keyed | `vocabulary` | New proposal record. A person applies it through the existing revision-checked `PUT`. |
| `file_finding` | File a finding against a lineage. | Write, keyed | `findings` | `POST /v1/versions/{id}/findings` |
| `flag_answer` | Mark a turn in the caller's own session as wrong, outdated or unsupported, with a note. | Write, keyed | `query` | New feedback record |

**Governance.**

- No tool changes what readers are served. A submitted document becomes
  searchable only after the next index build and an approved cutover,
  which is the existing rule. A vocabulary proposal changes nothing until
  a person applies it.
- Clearance applies to writes: a caller cannot submit into a collection it
  could not read.
- The collection policy must name `curation` before any write is accepted.
- Proposals and flags feed the
  [review queue](#review-queue-for-disputes-findings-and-proposals) and
  can raise an [event](administration.md#events-and-webhooks).

**Size.** M. Priority 2.

### `audit`

**Purpose.** Let an auditor or a compliance agent answer "who asked what,
what was it shown, and what did it cost" without the management credential.

Use the [audit set](../../server/docs/ops/mcp.md#give-an-auditor-access)
with a named, expiring credential. Management report routes remain separate.

| Tool | Contract | Kind | Scope | Maps to |
|---|---|---|---|---|
| `audit_search` | Page the interaction audit by user, time and status. | Read | `audit_read` | `GET /v1/reports/audit` |
| `usage_report` | Usage, cost or budget report by user, session, runbook or collection. | Read | `audit_read` | `GET /v1/reports/usage`, `/cost`, `/budgets` |
| `mcp_activity` | List MCP invocations with tool, set, outcome and linkage. | Read | `audit_read` | The data behind `/admin/mcp` |
| `list_tokens` | List issued tokens with scopes, sets and expiry. No token values. | Read | `audit_read` | `GET /v1/access-tokens` |
| `trace_answer` | For one turn: citations, index versions, evidence IDs, model, tokens and the admitting invocation. | Read | `audit_read` | [Stored answer trace](../../server/docs/api/rest.md#answer-trace) |
| `get_evidence` | As in `research`. | Read | `evidence_read` | `GET /v1/evidence/{id}` |

**Governance.**

- `audit_read` is a read-only capability scope. It is tenant-bound and
  shows other users' activity within that tenant, so it is issued to named
  auditors only.
- Each audit read is itself admitted and recorded.
- There are no writes. Streaming to a monitoring system is the separate
  [audit export](compliance.md#audit-export-to-security-monitoring) item.

**Size.** M. Priority 2.

### `operator` (read-only)

**Purpose.** Let an operations assistant report status and explain
failures.

Use the [operator set](../../server/docs/ops/mcp.md#give-an-operations-assistant-access)
at `POST /mcp/operator`. Issue a short-lived credential to a named holder
with `mcp`, `ops_read` and an explicit `operator` set grant. Only a management
credential can issue it. The tools return operational states, counts, times
and public problem descriptions. They omit user and source text. An
unreadable source reports `unknown`.

| Tool | Contract | Kind | Scope | Maps to |
|---|---|---|---|---|
| `status` | Readiness of Server, replicas, inference endpoints and Matrix. | Read | `ops_read` | `/readyz`, `GET /v1/reports/scale`, provider inference status |
| `attention` | The "Needs attention" items for the tenant. | Read | `ops_read` | The checks behind `/admin/attention` |
| `list_work` | Runbook runs, build jobs or unknown-outcome operations. | Read | `ops_read` | `GET /v1/runs/{id}`, the build-job and recovery reads |
| `report` | Traffic, endpoint, inference or evidence-layer report for a window. | Read | `ops_read` | `GET /v1/reports/timeseries`, `/endpoints`, `/inference`, `/evidence` |
| `explain_problem` | Look up a problem slug in the error registry. | Read | `ops_read` | [Error registry](../../server/docs/api/errors.md) |

**Governance.** There are no writes in this roadmap. Approvals, revocation,
enrollment and rollback stay in the console, with review and typed
confirmation. A later release could let an agent prepare an action for a
person to confirm, once
[two-person approval](identity.md#custom-roles-and-two-person-approval)
exists.

**Size.** S to M. Priority 3.

### Prompts and resources

**Today.** Only the `tools` capability is advertised.

**Proposal (S, priority 3).**

- **Prompts:** a few fixed, compiled prompts per set, such as "answer with
  citations and say what was not searched" for `research` and "cite every
  number to its evidence row" for `analyst`. They contain no tenant data.
- **Resources:** fixed reference pages only, such as the citation format
  and the problem registry. Tenant data stays behind tools, because
  resource reads would need the same admission, authority and audit as a
  tool call.
- Both are optional capabilities. A client that ignores them loses
  nothing.

### Compatibility

- A 1.6 token with `mcp` and no set claim sees the same six tools at the
  same URL. A call that was valid in 1.6 stays valid. Three schemas accept
  more than in 1.6, and the other three are unchanged:
  - `search` and `ask` take an optional document `filter`, and 32,000
    instead of 8,000 bytes of question text.
  - `ask` takes up to 64 instead of 16 collections.
  - `ask` uses a plain object so clients can forward it to providers that reject top-level alternatives. Server checks which fields go together.
  - `get_evidence` takes up to 10,000 instead of 200 as `rows.limit`. The
    default stays 100.
- Receipts are indexed by tool name, and no existing name changes.
- Both Server protocol revisions stay. New sets are qualified on both.
- With the new setting unset, no new route exists.
- Matrix per-asset tool names keep working for one release.
- Clients that only do OAuth still need a gateway in front of Server. See
  [decision 6](#decisions).

## Other core features

### Statement-level answer support

A runbook version can now [check each statement](../../server/docs/guides/statement-support.md)
against its cited document passages with the enrolled reranker. Checking is
off by default. A runbook can return the results or refuse the answer if any
statement is `weak`, `unsupported` or `not_checked`. A `supported` result means
a relevance match. The local reranker missed the
[frozen criteria](../benchmark/README.md#statement-support): it called 9 of 20
unsupported statements supported. Release 1.7 therefore carries a warning and
no separate Lens stage. A stage with a model trained for support and
contradiction is planned for a later release.

**Value.** Compliance and legal users need to know which sentences rest on
evidence.

### Turn-time parameters for structured evidence

**Today.** A runbook data view binds its Matrix contract parameters when
it is written.

**Proposal (M, priority 2).** Let a turn supply values for parameters the
contract declares, within its `allowedValues`, so one runbook can answer
"revenue by region as of any quarter end". Also check numbers in an answer
against the sealed rows they cite, as quotations are checked today.

**Value.** Joint document and data answers without one runbook per date.

### Review queue for disputes, findings and proposals

**Today.** The [review queue](../../server/docs/guides/review-queue.md)
covers disputed claims, individual gate findings, vocabulary proposals and
flagged answers. Reviewers can take, release, decide and reopen items in
the console and through REST, gRPC and the four clients. History records
the actor and reason. A decision may link to an existing change. It does
not apply one. Capability reviewers can work on flags and proposals only.

**Remaining.** Lineage access for capability tokens, two-person approval,
[events and webhooks](administration.md#events-and-webhooks), automatic
assignment, due dates and MCP review tools remain separate work.

### Answer feedback and quality tracking

**Today.** Evaluation is a scripted, offline process
([frozen evaluation](../../server/docs/guides/frozen-evaluation.md)).
The [feedback API](../../server/docs/api/rest.md#answer-feedback-and-vocabulary-proposals)
records flags on a turn and the review queue tracks their disposition.

**Remaining.** Expose per-collection flagged rates, unsupported-sentence
rates and refusals by evidence layer under the caller's scope.

### Retrieval filters and scale

**Today.** [Document filters](../../server/docs/api/rest.md#document-filters)
restrict search and ask by source path prefix, media type and a range of
document dates stated at upload. Governed questions can select publication IDs.
The semantic leg is an exact scan, and
semantic indexes are not served in datastore mode
([limitations](../../server/docs/guides/inference-endpoints.md#limitations)).

**Proposal.**

- An approximate semantic index once the pending measurements allow it
  (L, priority 2).
- Semantic indexes in datastore mode (L, priority 3).

### Matrix and Lens

- **Matrix document sources.** Registering the three built connectors is
  already [planned](architecture.md#6-three-connectors-are-built-and-tested-but-not-shipped).
  It matters most for the support and policy use cases.
- **Lens long inputs and models.** The default input limit is 512 tokens
  and one model family is built in
  ([Lens overview](../../lens/docs/ai/overview.md)).
  Qualify a larger limit and add a multilingual pair
  ([content CT1](content.md#work-units)) once the
  [model family is configurable](architecture.md#3-the-model-family-is-wired-in)
  (M, priority 2).
- **Lens support-check stage.** A third stage for the statement check
  above. The reranker alone is not accurate enough. Not built in 1.7; a later
  release plans it with new measuring pairs (M, priority 3).

## Work units

| Unit | What | Components | Size | Depends on |
|---|---|---|---|---|
| C1 | Tool catalog and configurable sets: set store with versions, routes, set claim, seven-tool checks at save and listing, allowlist test, set name and version in audit rows | Server, clients | M | [Shared decision record](../../server/docs/design/mcp-tool-sets-decision.md) |
| C1a | Console Tool sets page: catalog view, set editor, preview per credential, reviewed and audited saves, file-based mode | Server | M | C1 |
| C2 | Collection read policy for tool sets | Server | S | C1 |
| C3 | `memory` set, lineage limits and capability tokens on ledger handlers | Server, clients | L | C1, C2 |
| C4 | `analyst` set, class-filtered paged listing, protocol revisions | Matrix | M | None |
| C5 | Feedback and proposal records, REST routes | Server, clients | S | None |
| C6 | `curation` set | Server | M | C1, C2, C5 |
| C7 | Review history, decisions and operator queue available. See [remaining work](#review-queue-for-disputes-findings-and-proposals). | Server, clients | M | C5 |
| C8 | `audit_read` scope and `audit` set, answer trace | Server | M | C1 |
| C9 | `ops_read` scope and `operator` set | Server | S | C1 |
| C10 | Fixed prompts and resources | Server, Matrix | S | C1 |
| C11 | Statement-level support check | Server, Lens | M | None |
| C12 | Turn-time data view parameters and number checks | Server | M | None |
| C13 | Metadata filters | Server, clients | M | None |
| C14 | Approximate semantic index | Server | L | Pending retrieval measurements |
| C15 | Client qualification for each new set on both revisions | Server, Matrix | M | C3, C4, C6, C8, C9 |
| C16 | Semantic indexes in datastore mode | Server | L | C14 |

Suggested order: C1, C1a, C2 and C5 first; then C3 and C4 in parallel; then C6,
C7 and C8; then the rest.

## Decisions

The maintainer decided these on 9 December 2026.

1. **The seven-tool ceiling applies to each listing, not to the catalog.**
   The catalog may define more tools, but no agent or prompt is offered
   more than seven at any time. Sets are dynamic, may have fewer tools and
   may group tools differently for different use cases. They are designed
   up front and configured in the admin console.
2. **Set selection.** A URL path per set, plus the set claim in the token.
3. **Memory authority.** The native ledger routes accept capability tokens
   with a lineage list, so there is one authority check.
4. **Matrix tool model.** Add the fixed `analyst` set. Keep one tool per
   asset as the default for one release, with paging and class filtering,
   then make the fixed set the default.
5. **Prompts and resources.** Fixed prompts and fixed reference resources
   only, after the sets ship.
6. **Clients that only do OAuth.** Server does not add an OAuth issuer.
   Publish a tested gateway and broker example, and revisit after the
   [credential lifecycle](identity.md#application-credential-lifecycle)
   work adds asymmetric signing.
7. **Curation writes.** `submit_document` is in the first release of the
   `curation` set.
8. **Operator writes.** No operator action is reachable over MCP in this roadmap.
9. **Statement support check.** Measure the enrolled reranker first on a
   frozen evaluation set. Measured, and it fell short. The Lens stage is not
   built in 1.7.
