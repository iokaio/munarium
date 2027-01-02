# Operating the MCP endpoint

**ClearView (Server 1.5).** Server can serve an opt-in
[Model Context Protocol](https://modelcontextprotocol.io/) endpoint, `POST /mcp`,
for agents acting on behalf of one user. Server 1.7 can also serve [named tool sets](#tool-sets). MCP is **off by default**: with
`MUNARIUM_MCP` unset there is no `/mcp` route, no background task, no outbound
call and no read or write of the MCP tables. This guide covers enabling it,
its authority model, the generation policy, interrupted-call recovery, the
console view and rollback. The design and its decisions A1–A9 are in
[MCP analysis](../design/mcp-analysis.md); the shared semantics are in
hub decision records 0025, 0026 and 0027, accepted on 20 November 2026.

## Choose an endpoint

Use the deployment's Server `/mcp` URL for collection search, checked
answers, runbook sessions and reads of already-sealed evidence. Server exposes
six tools. The token scopes determine which tools are listed. Deployment
settings determine which forms of a keyed tool can run. Configure your client
for one of the Server protocol revisions below. Obtain a Server capability token
with `mcp` and the scope for the operation. Use the native Server API for
governed memory and publication authorization.
[Server catalog](#tools) · [Authority and tokens](#authority-and-tokens) ·
[Native ledger API](../api/rest.md) ·
[Governed memory proposal](../design/mcp-analysis.md#111-governed-memory-tools)

Use the deployment's Matrix `/mcp` URL on its query-serving REST listener to
execute reviewed query contracts, metric views or data views and get sealed
results. The Matrix profile at publisher revision `0cc2812c` initializes with
protocol `2025-03-26`, lists tools from the tenant's applied assets and uses
Matrix's ordinary REST bearer and query authorization. Configure each URL with
the credential issued for that service and qualify the client against each
protocol and authority profile it uses. ClearView's A5 gate requires Server's
own exact-candidate receipts.
[Matrix MCP implementation](https://github.com/iokaio/munarium/blob/main/matrix/src/munarium-matrix-server/src/mcp.rs) ·
[Matrix serving roles](https://github.com/iokaio/munarium/blob/main/matrix/docs/concepts/architecture.md#runtime-roles) ·
[A5 release gate](../design/mcp-analysis.md#a5)

## What the endpoint serves

`POST /mcp` on the existing REST listener (no new port), JSON-RPC 2.0 over
Streamable HTTP with unary `application/json` responses only. It speaks two
protocol revisions (A3):

| Revision | How a client uses it |
|---|---|
| `2026-07-28` | Stateless. Every request carries `params._meta` with `io.modelcontextprotocol/protocolVersion` and `io.modelcontextprotocol/clientCapabilities`, and the headers `MCP-Protocol-Version`, `Mcp-Method` and, for `tools/call`, `Mcp-Name` (the `=?base64?…?=` form is decoded before comparison). Methods: `server/discover`, `tools/list`, `tools/call`, `ping`. A client may start with a tool call. |
| `2025-11-25` | Send `initialize` with a string `params.protocolVersion`. Server replies with `2025-11-25`, the `tools` capability and `serverInfo`. No MCP session ID is issued. |

During [legacy negotiation](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle#version-negotiation),
Server offers `2025-11-25` even if the client proposes an older or unknown
revision. This does not enable the proposed revision. A client that accepts
the offer sends `notifications/initialized` and uses
`MCP-Protocol-Version: 2025-11-25` on that notification and subsequent
`ping`, `tools/list` and `tools/call` requests. A missing or non-string
`protocolVersion` in `initialize` returns 400/`-32602`.

Transport rules: one JSON-RPC message per request (batches are refused with
400/`-32600`); notifications get 202 with an empty body; `GET` and `DELETE`
get 405; a request body over `MUNARIUM_MCP_INPUT_MAX_BYTES` gets 413; a body
that is not `application/json` gets 415 and an `Accept` that does not allow
JSON gets 406. A header that disagrees with the body is 400/`-32020`; an
unsupported version outside legacy negotiation is 400/`-32022` with
`data.supported`; an unknown method
is 404/`-32601` (including `subscriptions/listen`, resources, prompts and
tasks, which this profile does not offer); an unknown tool name is `-32602`.
A request with modern metadata is never served by the legacy path. Every MCP
response carries `Cache-Control: private, no-store`, because listings depend
on the caller's scopes. Only the `tools` capability is advertised, without
list-change or subscription support.

The endpoint is not part of the `/v1` OpenAPI contract, like `/admin`.

## Enabling it

1. Run a build with the endpoint on **every** replica that will receive
   `/mcp` traffic, with `MUNARIUM_MCP` unset. Migration `0070_mcp_endpoint`
   applies at startup; it only adds tables.
2. Configure the settings below identically on every replica, then set
   `MUNARIUM_MCP=enabled` and restart the replicas that should serve it.
3. Only then let the deployment's broker issue tokens carrying `mcp`
   ([tokens](#authority-and-tokens)).
4. Publish `/mcp` through the gateway (TLS terminates there). The gateway may
   expose just this path on a separate hostname.

Startup refuses an enabled endpoint without authentication
(`MUNARIUM_AUTH_MODE=disabled`), without a capability verification key, or under the
`platform-v1` authority profile, with an actionable `config error`. On the
memory store the endpoint starts, discovery and listing work, and **every tool
call is refused** with `mcp-audit-unavailable`, because there is no durable
audit store (A6).

| Setting | Default | Meaning |
|---|---|---|
| `MUNARIUM_MCP` | `disabled` | `enabled` registers `POST /mcp`. |
| `MUNARIUM_MCP_TOOL_SETS` | `disabled` | `enabled` activates named routes and tenant set configuration when MCP is enabled. |
| `MUNARIUM_MCP_TOOL_SETS_FILE` | unset | Path to the exclusive tool sets configuration file. |
| `MUNARIUM_MCP_ALLOWED_ORIGINS` | empty | Comma-separated exact origins (`https://agent.example.com`). A request carrying any other `Origin` gets 403. Every `Origin` header is checked, and one whose value is not visible ASCII counts as present and refused, never as absent. Server-side agents send no `Origin` and are unaffected. With the list empty, every request that carries an `Origin` is refused. |
| `MUNARIUM_MCP_MAX_CONCURRENCY` | `0` = half the REST ordinary pool, at least 1 | MCP requests in flight per replica. Each MCP request also takes one ordinary REST slot (R7) before its body is read, so MCP can never exceed the REST ceiling or touch the control reserve. **Provisional**: measure against your workload before relying on it. |
| `MUNARIUM_MCP_PAID_TOOLS` | `disabled` | `enabled` offers new `ask` executions. Generation still needs the policy below (A2). |
| `MUNARIUM_MCP_EXECUTION` | `enabled` | `recovery-only` limits `search`, `ask` and `close_session` to receipt recovery. `list`, `get_session` and `get_evidence` remain callable. Use it to drain. |
| `MUNARIUM_MCP_SET_POLICY` | unset | Trusted [collection and lineage policy](#collection-policy) for MCP tool sets. |
| `MUNARIUM_MCP_GENERATION_POLICY` | unset | Path to the trusted generation policy file (A2/A8/A9). Unset: no collection may generate over MCP. |
| `MUNARIUM_MCP_RESULT_MAX_BYTES` | `262144` | Bound on the whole serialized tool response. |
| `MUNARIUM_MCP_INPUT_MAX_BYTES` | `4194304` | Entire JSON-RPC body in bytes, from 1024 to 4194304. An explicit smaller setting stays in force. See [upgrade order](../api/rest.md#upgrading-request-limits). |
| `MUNARIUM_MCP_AUDIT_DEADLINE_MS` | `2000` | How long a tool call waits for its durable admission commit to be acknowledged before refusing. |
| `MUNARIUM_MCP_CALL_DEADLINE_SECS` | `300` | Bound on one admitted tool's execution. A keyed outcome still missing after it reads `unknown`. |
| `MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS` | `86400` | Longest operation-key lifetime accepted, judged on the database clock. Must exceed the call deadline. |
| `MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS` | `15` | Time limit of the query behind the [exact whole-table totals](#whole-table-evidence-reads) page, 1 to 300. A stricter `statement_timeout` of the database or its role still applies. |
| `MUNARIUM_TOKEN_TTL_SECS` (existing) | `3600` | Default lifetime of newly issued capability tokens (A7). Unchanged. |

Every value is validated at startup whether or not the endpoint is enabled.

## Tool sets

In Server 1.7, `/mcp` serves the built-in `research` set. It starts enabled
and contains the six existing tools. A tenant can disable it when tool sets
are enabled. Its membership and version are compiled into Server.

Set `MUNARIUM_MCP_TOOL_SETS=enabled` to register named routes at
`POST /mcp/{set}` when `MUNARIUM_MCP=enabled`. Use `/mcp` for `research`.
The path `/mcp/research` has no set. With the tool sets switch off, `/mcp`
still checks the token grant, and named paths take the ordinary 404.

A capability token needs the `mcp` scope and a grant for the selected set.
An omitted, `null` or empty `mcp_sets` grants entry to `research`. A nonempty
list is the complete grant. The broker can issue up to 16 distinct names.
Names are 1 to 32 ASCII characters and match
`^[a-z][a-z0-9]*(-[a-z0-9]+)*$`. Server compares decoded path names exactly.
Issuance accepts well-formed names before sets are deployed. Naming a set
alone grants no operation. A listing includes only the set's tools for
which the caller holds every required operation scope. Native permission and
access checks still apply to each call.

Server checks method, load and origin, then verifies the token, user, tenant,
revocation and `mcp` scope. It checks the set grant and set availability before
reading the body. An ungranted set returns 403 `mcp-set-not-granted`. A
granted set that is unavailable returns 404 `mcp-set-unavailable`. If Server
cannot read the configured state, it returns 500 `storage-error`. A call for
a tool outside the set returns the same JSON-RPC `-32602` as an unknown tool.

In default Server 1.7.0 builds, the built-in `evidence` set
starts disabled. It serves `get_evidence` and `compute_evidence` at
`POST /mcp/evidence`. The tenant switch for computation starts off and
applies to every set that contains the tool. See [Operate Code Mode](code-mode.md)
for worker settings, scope grants and rollout.

### Collection policy

Set `MUNARIUM_MCP_SET_POLICY` to the path of a trusted JSON file on every
replica. In Helm, supply the object as `mcp.setPolicy`. The chart mounts it
read-only and rolls both serving and builder pods. The generation budget
and the definitions of the sets remain separate.

```json
{
  "version": 1,
  "collections": [
    {"tenant": "library", "collection": "manuals", "sets": ["research", "desk"]},
    {"tenant": "library", "collection": "tickets", "sets": ["desk"]},
    {"tenant": "library", "collection": "drafts", "sets": []}
  ]
}
```

Without a file, existing collection access stays unchanged. With this file,
`desk` may read `manuals` and `tickets`. Only `research` may read an unlisted
collection, including collections in other tenants. No set may read `drafts`.
Every call still requires the tenant, set grant, tool scope, clearance,
compartments and applicable runbook access. The policy grants no writes.
Native REST and gRPC requests keep their existing rules.

Version 1 requires exactly the members shown. Each tenant and collection
must be nonempty with no surrounding whitespace. Server looks up the
collection ID first, then the name. Use each tenant and collection pair
once. List distinct, valid set names. Server checks the file at startup
even when MCP is disabled. Unknown members stop startup. A set may be
named before it is enabled. Use version 2 to add
[rules for ledger lineages](#rules-for-ledger-lineages).

The credential preview on **Tool sets** shows the active collections allowed
by policy and clearance for collection tools. If the file has lineage rules,
it also shows the named lineages that the set may read. A refused collection looks
absent, including in counts, runbooks and search errors. A mixed runbook
uses only the visible collections. Start a fresh listing after changing
the policy. Server checks receipts and stored session sources against the
current view and withholds a session containing a now-hidden source.

Compare `mcp_set_policy_sha256` for each live replica in the scale report.
The digest covers all file bytes, including whitespace. A missing file
has no digest. **While replicas disagree**, `mcp_set_policy_mismatch`
is true and named sets are unavailable. When membership cannot be read,
named sets return HTTP 500 `storage-error`.

Each replica always applies its own file to `research`, including when
membership cannot be read. A replica without a file applies the usual
access checks alone. During a rollout, two replicas may therefore show
different collection lists. A collection hidden by both the old and new
files stays hidden throughout. A collection hidden only by the new file
is hidden everywhere once every replica has the new digest.

Remove the setting everywhere and restart to restore the prior behavior.

### Rules for ledger lineages

A runbook can read facts from the memory ledger through a
[`facts:` source](../guides/evidence-hierarchy.md). Version 2 of the policy
file decides which sets may read which lineages:

```json
{
  "version": 2,
  "collections": [
    {"tenant": "library", "collection": "manuals", "sets": ["research", "desk"]}
  ],
  "lineages": [
    {"tenant": "library", "lineage": "memv-orders", "sets": ["desk"]}
  ]
}
```

Version 2 requires both lists. Either may be empty. Lineage rules are checked
as strictly as collection rules, and `lineage` is the ID of a memory version.

- A rule covers that version and every version branched from it, because a
  branch repeats the facts of its ancestors.
- If several rules cover a version, each of them must list the set.
- To open a lineage to a set other than `research`, name its first version.
  A rule on a later version can only close a branch. It does not open it.
- Only `research` may read a version that no rule covers.

A hidden lineage looks like one that does not exist. An optional layer is
skipped with the code `source-unavailable`, and a required layer refuses the
question. Server also withholds a stored session or a trace that used facts
from a hidden lineage. Each answer keeps the version that it read, even if
the runbook changes later. An answer with facts from Server 1.6 or earlier
does not name its version. A set can read it only if no lineage rule could
hide it, so only `research` can, and only while every rule of the tenant
lists `research`. Ask again to get an answer that other sets can read.

A version 1 file has no lineage rules, and every set reads facts as before.
When you move to version 2, add a rule for each lineage that a set other
than `research` needs. Replace all replicas with a Server release that reads
version 2 before you change the file. An older release does not start with it.

The policy does not change the totals in reports for operators, which cover
the whole tenant. No MCP tool writes to the ledger.

### Give an auditor access

Only a management credential can issue `audit_read` to a named person.
[Application registration and key exchange](../guides/application-credentials.md)
both reject scopes reserved for named people, including `audit_read`.

Enable MCP and named tool sets as above. Use PostgreSQL and enable
`MUNARIUM_TOKEN_REVOCATION_CHECK=true` on every replica for immediate
revocation. In the management console, open **Tokens**, issue to a named
person, clear **query**, and select **mcp** and **audit_read**. Set the
tool set to **audit**. Choose the shortest lifetime needed and the person's
level, compartments and permitted runbooks. Review and confirm. Equivalently,
send this body to `POST /v1/access-tokens` with a management credential.

```json
{"uid":"alex","access_level":0,"compartments":[],"scopes":["mcp","audit_read"],"mcp_sets":["audit"],"ttl_secs":900}
```

Use the issued credential at `POST /mcp/audit`. This built-in set starts
enabled at version 1. Disable it per tenant on **Tool sets** or with a file
entry containing the tenant, `"name":"audit"` and `"enabled":false`.
The scope alone also opens the [native trace](../api/rest.md#answer-trace).
It grants no other scope. Existing report and token management routes still
require management.

| Tool | Inputs and output |
|---|---|
| `audit_search` | Interaction metadata by optional `uid`, numeric `status`, `from` and `to`. Uses route templates and omits bodies. |
| `usage_report` | Choose `report` of `usage`, `cost` or `budgets`. Usage groups by `group_by` of `uid` (default), `session`, `runbook` or `collection` and covers up to 500 groups. Cost reports token spend per provider and model. Both accept `from` and `to`. Budgets show today's provider limits and balances. Use `group_by` only for usage. For budgets send only `report` and optional `limit` and `cursor`. |
| `mcp_activity` | Admissions, client names when supplied, sets, outcomes and recovery links. Optional `uid`. |
| `list_tokens` | Issuance IDs, subjects, scopes, sets and times. Optional `uid`. No token values or hashes. |
| `trace_answer` | Required `session_id` and positive integer `ordinal`. See [answer trace](../api/rest.md#answer-trace). |
| `get_evidence` | The research reader. Requires the separate `evidence_read` scope and checks the artifact's clearance and retention. |

The first five require `audit_read`. The first four return `items` and
`next_cursor`. Pass a non-null value as `cursor` with the same credential,
tool and filters. Set `limit` from 1 to 100 (default 25). Times are RFC 3339,
from inclusive to exclusive. Reports can change between pages. Each call is
a read with a durable invocation receipt. No operation key is needed.
A memory store cannot confirm admission. Such calls return
`mcp-audit-unavailable`. The usual 256 KiB reply limit applies.

When a collection policy is active, a trace with any disallowed collection
returns the same result as an absent turn. With lineage rules, so does a
trace with facts from a disallowed lineage. The usage report applies the
policy before it limits and pages results grouped by collection.

### Give an operations assistant access

Enable MCP, named tool sets and PostgreSQL. Use a management credential
at **Access and audit → Tokens**. Clear **query**, select **mcp** and
**ops_read**, enter the named holder’s uid and set a short lifetime. Enter
**operator** as the tool set. The equivalent request to
`POST /v1/access-tokens` is

```json
{"uid":"alex","access_level":0,"scopes":["mcp","ops_read"],"mcp_sets":["operator"],"ttl_secs":900}
```

Give the assistant the issued token and the URL `POST /mcp/operator`.
Keep the management credential with the issuer. A token for a different
set cannot use this URL. Other scopes grant no `ops_read` permission.
The same issue, expiry and revocation rules apply through gRPC
`AdminService`. Use the console or a file entry with `"name":"operator"`
and `"enabled":false` to disable the built-in set for a tenant.

| Tool | Inputs and results |
|---|---|
| `status` | No inputs. Server readiness, live and configured replica counts, inference readiness counts and [Matrix readiness](#matrix-readiness-in-status). |
| `attention` | No inputs. Nonzero and unreadable tenant checks from **Needs attention** for run approvals, blocking findings, provider credentials, failed builds, lapsed attempts and unresolved commands. |
| `list_work` | Set `kind` to `runs`, `builds` or `unknown`. Rows group equal times and states. Runs use creation time and builds use update time. The last choice includes unknown MCP outcomes, overdue pending operations and unresolved commands, which may still be running. |
| `report` | Choose `traffic`, `endpoints`, `inference` or `evidence` as `kind`. The optional `window` is `1h`, `24h` (default), `7d` or `30d`. The endpoint report covers the 100 busiest routes. Inference rows group by endpoint and evidence rows by profile and layer. Labels are withheld. |
| `explain_problem` | Supply `slug`, for example `storage-error`. Returns the public [error registry](../api/errors.md) entry. An unrecognized slug returns `unknown`. |

#### Matrix readiness in `status`

Each call asks Matrix for `GET /readyz` and waits at most two seconds. `query`
is the address in `MUNARIUM_MATRIX_BASE_URL`, which answers session questions.
`control` is `MUNARIUM_MATRIX_CONTROL_URL`, or the same address if that is unset.
Each one, and `state` for both together, has one of these values.

| Value | Meaning |
|---|---|
| `ready` | Matrix answered that it is ready. |
| `not_ready` | Matrix answered that it is draining or cannot use its store. |
| `unknown` | No answer in time, or an answer that is not a Matrix readiness reply. |
| `not_configured` | Server has no such address. |

`circuit` is `open` while this replica holds back session reads after repeated
failures, and `consecutive_failures` counts them. Readiness and circuit can
differ: a closed circuit does not prove that Matrix is ready, and after a
recovery the circuit stays open until its waiting time ends.

Operator totals cover the whole tenant, including collections that the
policy file hides from this set, and name no collection.

For `list_work` and `report`, pass `limit` (1 to 100, default 25) and
return `next_cursor` as `cursor` with the same filters and credential.
Report pages reflect the current window. Traffic can change between
pages. Unreadable sources report `unknown`. If Server cannot check the
token, load the set or record admission, the call fails before dispatch.
Each read has an invocation record and a 256 KiB reply limit. No
operation key is needed. No tool can approve, revoke, enroll or roll back.
The assistant sees no questions, answers, passages, user names, endpoint
names, credentials or source error messages.

### Manage sets in the console

Open **Access and audit → Tool sets** to inspect your tenant's sets and
preview a same-tenant token's listing on this replica. With PostgreSQL and
both MCP switches enabled, management operators can review and save changes
with a decision ID. Saved versions and actions are available from the set's
**History** link. Review the [rollout order](#roll-out-and-roll-back-tool-sets)
before enabling named sets or issuing tokens that name them.
[Console Tool sets and capability tokens](../guides/console.md#tool-sets)

### Configure sets from a file

`MUNARIUM_MCP_TOOL_SETS_FILE` names a UTF-8 JSON file. Server reads and
validates it at startup, even when either switch is off. A configured file
is the only source for set configuration and takes effect when both switches
are on. Every replica reports the file's SHA-256 with its heartbeat. Check the
scale report for mismatched files before routing agents to named sets.

```json
{
  "version": 1,
  "sets": [
    {"tenant": "north-library", "name": "research", "enabled": true},
    {"tenant": "north-library", "name": "support-desk", "version": 3,
     "enabled": true, "tools": ["search", "get_evidence"]}
  ]
}
```

Unknown fields and repeated names within a tenant are refused. A built-in
entry carries only `tenant`, `name` and `enabled`. A missing entry for
`research`, `audit` or `operator` keeps that built-in enabled. In default Server 1.7
builds, missing `evidence` and `compute_evidence` entries leave the set and
switch off. The [file switch](code-mode.md#file-managed-tenants) is read
again at each call. Other set configuration and the digest reflect startup.
A custom set carries a positive integer `version` and one
to seven distinct catalog tools. Increase the version whenever you change the
list. Listings use catalog order. The names `research`, `memory`, `analyst`,
`curation`, `audit`, `operator` and `evidence`, and the `munarium-` prefix,
are reserved for built-ins.

On PostgreSQL, Server can resolve saved tenant set versions when no tool sets
file is configured. A saved tool list is immutable. A new list gets the next
version, while enabling, disabling and retiring leave the list version intact.
Retirement permanently closes that name for the tenant. The memory store
resolves compiled and file-based sets. Tool calls still require durable
admission.

Every admitted call records the resolved set's name, version and source,
including a recovery through another set. The operation key still belongs to
the tenant, user and tool, so a retry through another eligible set recovers the
same work. The admission keeps the set version selected at entry throughout the
call.

### Roll out and roll back tool sets

Deploy Server 1.7 or later on every replica that receives MCP traffic before
enabling tool sets or issuing capability tokens with `mcp_sets` or
`evidence_code`. Older replicas ignore the new claim.

Follow this order during rollback to keep callers on compatible replicas.

1. Stop issuing tokens with the new claim or scope. Keep affected callers
   away from older replicas, including on the default `/mcp` route.
2. Revoke the outstanding tokens and verify that every replica that will
   receive those callers checks the revocations, or wait 24 hours and
   30 seconds after the last issuance. If a restore would lose revocations,
   use the waiting period.
3. Unset `MUNARIUM_MCP_TOOL_SETS` and restart the current replicas. Named
   routes now return 404. The default route still checks set grants.
   Remove the named routes from the gateway. Neither action revokes tokens.
4. Before starting an older binary that cannot read the applied migration
   inventory, restore a compatible backup. Account for writes since the
   backup. Confirm the token conditions in step 2 still hold before the
   gateway sends affected callers to older replicas.

[Tool sets decision](../design/mcp-tool-sets-decision.md) ·
[Error registry](../api/errors.md) ·
[Rust source compatibility](../reference/wire-compatibility.md#server-17-mcp-tool-sets)

## Authority and tokens

**A1.** Entry needs a valid, unrevoked, tenant-bound capability JWT carrying
the `mcp` scope. Static role tokens are refused even with full native
authority. A missing, invalid or expired token gets 401 with
`WWW-Authenticate: Bearer`; a token without `mcp` gets 403 `scope-missing`. An
`X-Munarium-Uid` header, when sent, must equal the token subject.

`mcp` admits only discovery and a scope-filtered `tools/list`. Every tool also
needs every required operation scope for both listing and direct calls.
The following grants apply within enabled sets the token may enter.

| Scopes | Listed and callable |
|---|---|
| `mcp` only | nothing (discovery works, the list is empty) |
| `mcp`, `query` | `list`, `search`, `ask`, `get_session`, `close_session` |
| `mcp`, `evidence_read` | `get_evidence` |
| `mcp`, `evidence_read`, `evidence_code` | `compute_evidence` when [Code Mode](code-mode.md) is enabled and the set contains it |
| `query` only | no MCP entry; native routes as before |

The native handler then applies its own tenant, clearance, compartment,
resource and runbook checks with the caller's own bearer. `mcp` grants nothing
on any native route, and enabling the endpoint widens no existing token.

**A4, the read-only evidence capability.** The scope value is
`evidence_read` (a new, distinct value; open choice in hub record 0025,
chosen here). It opens `GET /v1/evidence/{id}` and `GET /v1/evidence/{id}/rows`
natively and both forms of MCP `get_evidence` with `mcp`. The scope grants read
access only. Holders of a v1.4 `evidence` token need the separate `evidence_read`
grant to use `get_evidence`. Issue it through
the existing `POST /v1/access-tokens` (or the typed gRPC issuer) like any other
scope. Every resolution is audited in the evidence access log as before.

**A7, the broker.** The deployment operates the broker: it authenticates the
user, derives tenant, uid, clearance, compartments, scopes and permitted
runbooks from its own policy, and calls `POST /v1/access-tokens` with the
tenant's static management credential. For example:

```json
{
  "uid": "example-reader",
  "access_level": 1,
  "compartments": [],
  "scopes": ["mcp", "query"],
  "runbook_refs": ["handbook"]
}
```

Omit `ttl_secs` to use `MUNARIUM_TOKEN_TTL_SECS`. The client receives the MCP
URL, its own bearer and expiry; the management credential stays with the
broker. On expiry the client renews through the broker and reconnects;
renewal never replays an interrupted tool call.

**Revocation.** Revoke a token in the console (`/admin/tokens` or
`/admin/mcp`, review then typed confirmation) or through
`POST /v1/access-tokens/{jti}/revoke`. Revocation stops the next MCP request
by default. Only HS256 tokens can remain valid until expiry when
`MUNARIUM_TOKEN_REVOCATION_CHECK=false`. Code Mode checks revocation
independently on entry and before release. Use a Server-issued token for
`compute_evidence`. A missing issuance record returns `forbidden` in both
modes.

## Tools

`search` and both forms of `ask` take an optional
[document filter](../api/rest.md#document-filters). For example,
`"filter": {"source_path_prefixes": ["notes/"]}` restricts retrieval
to that directory and `"document_date": {"from": "2026-01-01"}` to documents
with a stated date from that day on. Only collection `ask` accepts `publication_ids`.
Use a new operation key when changing the filter.

| Tool | Scope | Arguments and result |
|---|---|---|
| `list` | `query` | Set `kind` to `collections` or `runbooks`. Collections must be active and visible. Runbooks must be allowed by the token and have a visible collection. Runbook results show the latest available version and only visible collection names. Both kinds filter before ordering, counting and paging. Use `limit` up to 100 and reuse `next_cursor` with the same kind and authority. |
| `search` | `query` | Keyed. Searches one collection through `POST /v1.2/search`. |
| `ask` | `query` | Keyed, generating. Send `operation_key` alone to recover. For a new call include `operation_key` and optionally `filter`. Supply exactly one of `collections` or `runbook`. Collection calls take `question` and optional `effective_on` and `multi_collection`. Runbook calls take `query` and optional `top_k`, `complete` and `research_profile`. Without `session_id`, Server opens a session on the runbook and returns the first turn with its `session_id`. To continue, pass the session ID and its runbook name or pinned reference. Both runbook forms use `collection_availability: "require"`. |
| `get_session` | `query` | Read one turn by `ordinal`, or up to 10 turns after `after_ordinal`, with native field values. |
| `close_session` | `query` | Keyed. Closing a closed session reports its state. |
| `get_evidence` | `evidence_read` | Pass `evidence_id` for the manifest. Include `rows: {}` for the first [CSV row page](../api/rest.md#evidence-row-pages), or set `rows.limit` (1–10,000, default 100). Pass the numeric `next_cursor` as `rows.cursor` for the next page. A null cursor marks the end. |
| `compute_evidence` | `evidence_read`, `evidence_code` | Optional [Code Mode](code-mode.md). In `describe` mode supply `evidence_id` for declarations and a hash. For each later page, send `next_column_offset` as `column_offset` together with the same `evidence_id` and `artifact_hash`. In `run` mode also supply `artifact_hash` and `program`. The result is marked `derived`. |

`ask` accepts up to 32,000 UTF-8 bytes of question text and, for collection
queries, up to 64 collections. The broker still limits the names in each
grant. See [Server limits](../api/rest.md#questions-passages-and-citations).

A completing `ask` with `runbook` can return
[`completion.statement_support`](../guides/statement-support.md). The pinned
version chooses the mode. `get_session` includes the saved receipt. A strict
refusal returns the native problem and withholds the answer. Collection-only
`ask` and operation-key recovery keep their existing formats.

A runbook `ask` with completion can return
[`completion.multi_collection`](../guides/multi-collection.md). Read the
same report by ordinal with `get_session`. Access to every named collection
is checked again before returning the stored report.

An `ask` with `collections` takes an optional boolean `multi_collection` and returns
[the same report](../guides/multi-collection.md#ask-a-single-question) in
`multi_collection`. With `runbook` the argument is refused.

Before an MCP turn, transcript read or close, the endpoint checks that the
session belongs to the caller's uid, that the token's runbook allowlist still
names its runbook, and that the token's clearance and compartments still
cover the clearance the session was opened with. This is stricter than the
native routes, by design: a narrower same-user token cannot reach a session
opened with wider authority.

Nothing else is reachable: index lifecycle, collections, shapes, runbook
authoring and runs, ingestion, providers, budgets, tokens, evidence writes,
governed memory, reports, recovery and platform operations stay native-only
(design §6). The table is compiled; a unit test checks it against a separate
route allowlist.

**Results.** A fresh native result is returned in
`structuredContent`, and the native response body's own bytes are the text
block, so both representations agree exactly. `_meta["io.munarium/result"]`
says `native`, `projection` (bounded reads and rows with a next cursor),
`receipt` or `problem`. A refusal is a tool result with `isError: true` whose
structured content is the
native problem (type URI, status, R11 `retryable`/`retry_action` when present)
and whose `_meta["io.munarium/problem"]` is the slug. A result larger than
`MUNARIUM_MCP_RESULT_MAX_BYTES` becomes a `result-too-large` tool error that
names a smaller limit or cursor for a read, or, for a keyed operation that ran,
the recovery read. If you set it above 2 MiB, every tool call reserves that much
[request memory](admission.md#memory-for-large-requests-and-replies) before the
tool runs, and gets 503 `overloaded` if it does not fit. A value above
`MUNARIUM_REQUEST_MEMORY_BYTES` never fits, so every tool call then gets 413
`result-too-large`.

### Migrate MCP callers to 1.5

Refresh cached tool definitions after rolling all MCP replicas to the new
catalog. Calls to a retired tool name receive JSON-RPC error `-32602`.
Drain interrupted calls on the old catalog before switching. Receipts are
indexed by tool name, so keys issued under a retired name cannot be recovered
under its replacement.

| Previous tool | Server 1.5 call |
|---|---|
| `list_collections` | `list` with `kind: "collections"`. |
| `list_runbooks` | `list` with `kind: "runbooks"`. |
| `search_collection` | `search` with the same arguments. |
| `ask_collections` | `ask` with `collections`, `question` and the operation key. |
| `open_session` | `open_session` ran with paid tools disabled, but opening a session through `ask` requires `MUNARIUM_MCP_PAID_TOOLS=enabled`, even with `complete: false`. Send `runbook`, the first `query` and one operation key for both steps. For session creation alone, use `POST /v1/runbooks/{name}/sessions` on the native API. |
| `ask_session` | Send `ask` with `runbook`, `session_id`, `query` and the operation key. |
| `get_session`, `close_session` | Keep the same calls. |
| `get_evidence` | Keep the manifest call. |
| `read_evidence_rows` | Send `get_evidence` with `evidence_id` and `rows`. Move `limit` into `rows.limit` and `from` into `rows.cursor`. |
| `authorize_publication` | Use native REST `GET /v1.2/collections/{id}/publications/{publication_id}`. |

## Durable admission (A6)

Before any of the six tools runs, a PostgreSQL transaction commits a row in
`mcp_invocations` with a server-assigned
invocation ID, the tool, tenant, uid, token ID, request ID, protocol revision,
form and time. For a
keyed execution the same transaction claims the operation key. The call waits
for the commit acknowledgment for at most `MUNARIUM_MCP_AUDIT_DEADLINE_MS`. If
the store is unavailable, the deadline passes or the acknowledgment is lost,
the call is refused with `mcp-audit-unavailable` (`executed: false` in the
problem) and **nothing runs**: no read, mutation, reservation or provider call.
After a possibly committed but unacknowledged claim, the server marks the key
`withheld` when the store returns, so its receipt says the work never ran.

Discovery, `initialize` and `tools/list` are protocol operations and execute no
tool. If audit admission itself fails, the call stops without an interaction.
Once audit admission succeeds, each tool call writes one content-free
interaction on the `mcp` plane with `method = "tools/call <tool>"` and a bounded action in the
request metadata. If the server refuses the call before admission commits,
the interaction records status 503 and there is no invocation. Admitted
calls also have a durable record in `mcp_invocations`. Native `rest` and
`grpc` capture stays unchanged. The server records the tool call once,
including when it dispatches the work in process.

Migration `0105_evidence_read_measurement.sql` adds two nullable columns for
whole-table evidence read measurement: `evidence_access.mcp_invocation_id`
links each evidence read performed through MCP `get_evidence` to its
`mcp_invocations` row, and `mcp_invocations.evidence_table_rows` records the
verified CSV row count for any kind of evidence when the final row-page reply
fits within `MUNARIUM_MCP_RESULT_MAX_BYTES`. Only artifacts of kind `table`
contribute to whole-table coverage. Both columns are `NULL` on rows written before
migration `0105` or by older replicas, and `mcp_invocation_id` is `NULL` on
direct native REST and gRPC reads.

## Generation: opt-in and allowances (A2, A8, A9)

No MCP tool call reaches a model unless **all** of these hold:

1. `MUNARIUM_MCP_PAID_TOOLS=enabled`;
2. every contributing collection has an entry in the policy file that names a
   `budget_owner` and both `request_tokens` and `daily_tokens`;
3. every contributor names the **same** budget owner (the payer);
4. the reservation for the next physical attempt fits.

This applies to local and remote models alike, with or without price data.
Embedding and reranking on enrolled collections follow the native inference
budgets, not this policy.

The policy file (`MUNARIUM_MCP_GENERATION_POLICY`) is trusted deployment
configuration, read at startup; tool arguments cannot select a policy or payer.
Deploy the same file to every replica. Helm's `mcp.generationPolicy` renders
and mounts one ConfigMap on both serving and builder pods. The policy checksum
rolls both deployments when the policy changes. Each live replica reports the
SHA-256 of the bytes it loaded in `GET /v1/reports/scale`. The report and
console Health page warn when digests differ. All replicas sharing the fleet
must use the same PostgreSQL database and `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID`.
During a mixed policy rollout,
generation waits for agreement across the observed fleet and a current
heartbeat from the answering replica. Allow up to 45 seconds for the heartbeat
of an interrupted replica to expire.

```json
{
  "version": 1,
  "model_bytes_per_token": {"example-completion-model": 3},
  "collections": [
    {"tenant": "acme", "collection": "legal", "budget_owner": "shared-research",
     "request_tokens": 2000, "daily_tokens": 200000,
     "indexes": [{"index_version": "iv-legal-2026", "request_tokens": 3000, "daily_tokens": 50000}]},
    {"tenant": "acme", "collection": "finance", "budget_owner": "shared-research",
     "request_tokens": 8000, "daily_tokens": 400000}
  ]
}
```

`collection` matches a collection id or name. An index override must give both
allowances, or startup fails (the A8 inheritance recommendation, implemented
here). Without an override the pinned index inherits the collection's pair.
Each allowance is a whole number from 0 to 9223372036854775807, the largest that
PostgreSQL can store. Startup fails on any other number, and the error names the
tenant, the collection, the index if it has one, and the setting.

**Contributors.** Server identifies a call's contributors before dispatch (an
open choice in hub record 0026, chosen here). A stateless `ask` uses the
authorized collections named by the call. A runbook `ask` uses the authorized
collections of the pinned runbook at the session's clearance. Each contributor
uses its active index at that moment. A merely available collection never
contributes.

**Accounting.** Every physical submission — expansion, verification, the
answer, a re-ask and each HTTP retry inside a provider adapter — is reserved
before it is sent, in one PostgreSQL transaction, against:

- the call's **request allowance**: the largest effective per-request
  allowance among its contributors (they never add), shared by every stage and
  retry of the call; and
- every applicable **daily allowance**: each contributing collection's, and
  each contributing index's own when it overrides, for the database's UTC day.

The reservation estimates input tokens as serialized request and schema bytes
divided by the resolved model's positive integer `model_bytes_per_token`
setting, rounded up. The default is 3 bytes per token. Server adds 64 tokens
of framing and the permitted output. A refusal
reserves nothing anywhere and is a tool error: `mcp-generation-not-authorized`
(no opt-in, owner, allowance or common payer), `mcp-allowance-exhausted`, or
`mcp-accounting-unavailable`. Each attempt is settled once from the provider's
reported input and output counts against its original day. The accounting guide
defines which replies have
[reliable counts](../guides/monetary-accounting.md#unknown-prices-and-token-budgets).

| Reported usage | MCP settlement | State |
|---|---|---|
| Both counts reported, reliable, `u64` sum fits | Reported sum (stored up to PostgreSQL `BIGINT` max, `i64::MAX`) | `settled` |
| Both counts reported, unreliable, `u64` sum above the reservation | Reported sum (stored up to `i64::MAX`) | `settled` |
| Both counts reported, unreliable, `u64` sum at or below the reservation | Exact reservation | `uncertain` |
| Missing usage, one count missing, or sum above `u64` | Exact reservation | `uncertain` |

An attempt the provider answered with an error, whose transport failed, or that
a retry replaced may still have run: it is settled `uncertain` at its full bound
when the model call ends, so no attempt is left `reserved` and nothing is
charged twice. When a settled charge is above the reservation — including when
the counts are unreliable — the charge is recorded atomically in
`mcp_bound_violations`, and the excess above the reservation increments
`munarium_mcp_generation_excess_tokens_total`. Because an unreliable sum above
the reservation is stored as `settled`, `mcp_token_attempts` and invocation
spend totals do not distinguish it from reliable settled usage. An attempt can
overshoot a request allowance by its own estimate error.

A row in `mcp_bound_violations` does not stop later calls, also while its
`cleared_at` is empty. Later attempts are admitted or refused only against the
reduced request and daily balances. The row stays in the table for you to review,
and no route clears it. The comment in migration `0070_mcp_endpoint` says that
such a row blocks its provider configuration and model until an operator clears it.
That comment is superseded, and applied migrations are not edited.

Spend can add up to more than 9223372036854775807 tokens when a provider reports
very large counts. Such a sum is above every allowance, so the next call is refused
with `mcp-allowance-exhausted`. A request allowance stays exhausted for that call,
and a daily allowance until midnight UTC. `mcp-accounting-unavailable` means that
the spend could not be read or the reservation could not be stored.

The native token budgets (`dailyTokens`, `dailyTotalTokens`) still apply to
the same calls. They [treat large sums the same way](../tokenbudgets.md#large-totals).

## Interrupted calls and operation keys (§5.3)

A runbook `ask` that opens a session claims one key for both steps. Replaying
the request returns the existing receipt. A successful receipt identifies
the session and the first turn's ordinal. If the turn fails after the session
ID was recorded, the receipt identifies the open session so the caller can
inspect it with `get_session`. If the call is interrupted while the session is
being opened, before its ID is known, the receipt has no session ID and reads
`unknown` after the deadline. A session opened in that window is not returned
to the caller; it stays open until it is closed through the native API or
the Server's session expiry ends it.

The three keyed tools (`search`, `ask`, `close_session`) take an
`operation_key`. Choose and keep the key **before** sending the request.

```json
{"operation_key": {"id": "k7Q2v9…", "expires_at": "2026-11-21T09:00:00Z"}}
```

`id` is 16–128 characters of `A-Z a-z 0-9 - _` from a random source;
`expires_at` is an immutable RFC 3339 UTC time ending in `Z`. On the database
clock, at claim time, the expiry must be in the future, within
`MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS`, and at least
`MUNARIUM_MCP_CALL_DEADLINE_SECS` away; otherwise `mcp-operation-key-invalid`
and nothing runs. The key is bound to the tenant, uid and tool, so it survives
token renewal. The expiry is part of the key: presenting a known key id with a
different `expires_at` is `mcp-operation-key-invalid`, never a receipt or a
new claim.

- **Execution**: the key plus the tool's arguments. The first admission claims
  the key and stores a digest of the canonical arguments; only it dispatches.
  A repeat with the same key and arguments gets the receipt, never a second
  execution; different arguments get `mcp-operation-conflict`. Different keys
  are different calls even with identical arguments.
- **Recovery**: the key alone. It reads a bounded receipt and never starts the
  operation, even with new work disabled or a budget exhausted, and makes no
  model call or reservation.

Every duplicate and recovery request is admitted durably on its own (a fresh
invocation id linked to the original) and rechecks the current credential's
authority over the original resources and retention before revealing anything.
An absent key and one the caller may not see return the same
`{"kind": "operation_receipt", …, "status": "not_found"}`.

A receipt holds identifiers, status and spend only: `status` is `pending`,
`completed`, `refused`, `not_executed` or `unknown` (pending past the work
deadline); `outcome` carries the HTTP status, problem type, session id, turn
ordinal and result size, with `content: "not_retained"`. `ask` adds `spend` (`attempts`, `settled_tokens`,
`outstanding_reserved_tokens`). When a total is above 9223372036854775807, its
integer is that number and means "at least", and the exact total is text in
`settled_tokens_exact` or `outstanding_reserved_tokens_exact`.
Read a recovered turn with `get_session` and its ordinal. A client must never
extend a key or mint a new one automatically after an interruption.

Keys are deleted a day after their expiry by a janitor that runs only while
the endpoint is enabled. In the same statement it records each deleted key's
minimal identity (tenant, uid, tool, key id and expiry) in
`mcp_operation_tombstones`, and an execution presenting a tombstoned key id is
`mcp-operation-key-invalid` whatever expiry it now carries, so pruning never
reopens a key. Tombstones have no server deadline: they are kept until an
operator deletes them, and a key id whose tombstone is deleted could be
claimed again, so delete only tombstones whose keys no client can still hold.
Audit rows and reservations are never deleted by the janitor either.

Server records the session or turn link after the native effect commits.
If the process stops between those writes, the receipt reads `unknown` after
the deadline and the key stays claimed. Enrolled search reports embedding and
reranking spend as `enrolled_inference: "not_correlated"`.

## Console

`/admin/mcp` (access and audit group) shows, for the signed-in tenant: whether
this replica serves MCP and with which forms; tool calls by tool over 24 hours
with completed, refused and unknown counts; keyed operations whose outcome is
unknown; the newest invocations with their linkage; a link to the exact
[whole-table evidence reads](#whole-table-evidence-reads); and the unrevoked
tokens carrying `mcp`, each with the standard revocation review. It adds no
action of its own, and every count on it is the tenant's own. This replica's
audit-admission refusals, MCP load shedding and native interaction-record
drops are process counters across every tenant, so they are on the
replica-scoped `/admin/health` page, labelled as such. The traffic and usage
pages accept the `mcp` plane.

### Whole-table evidence reads

The page at `/admin/mcp/whole-table-reads` counts how often one capability
token was sent every row of one sealed table artifact through MCP
`get_evidence`. Open it from the **Whole-table evidence reads** card on
`/admin/mcp`; **Back to MCP** returns there. Each `(token, table)` pair for
the signed-in tenant counts at most once, regardless of how many pages,
overlaps or repeated reads it made.
Pages read with different tokens, from different tables or in different tenants
never combine; pages read by the same token through different MCP tool sets do.
An empty table (`0` rows) counts when `get_evidence` sent a page starting at
row `0`.

Server counts a page as sent when the complete JSON-RPC reply, including
the request ID and protocol metadata, fits within `MUNARIUM_MCP_RESULT_MAX_BYTES`.
This does not confirm client receipt. A page replaced by a size error leaves
`evidence_table_rows` unset and contributes no coverage.
The page breaks the total into seven table-size classes (`0`,
`1-100`, `101-1,000`, `1,001-10,000`, `10,001-100,000`, `100,001-1,000,000`
and `over 1,000,000`) using the verified row count of the sealed CSV file, not
the count declared in the manifest.

**Row accesses with no recorded MCP call** counts `rows` entries in
`evidence_access` with outcome `ok` and no matching `mcp_invocations` row.
Server records access before checking the media type and content. This count
includes all evidence kinds, even requests that later failed to return rows.
It groups native REST and gRPC requests, records from before migration `0105`
or from older replicas, and requests whose MCP call record was deleted.
None contributes to whole-table coverage.

Each visit to the page joins and orders all retained, allowed row accesses
for the signed-in tenant. There is no time window or row limit, so the page
takes longer to load as the tenant's access history grows. `/admin/mcp` does
not run this query: its activity and token tables load without waiting for
it, and its card shows no count because nothing has been read. If the totals
cannot be read, the page gives the reason and shows no count. A `0` on the
page is a measured zero.

The query uses one connection of the pool that all requests of the replica
share (`MUNARIUM_DB_MAX_CONNS`), so Server bounds it:

- Each Server process runs one totals query at a time, for all tenants
  together.
- PostgreSQL stops the query after
  `MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS`, 15 seconds by default. The
  limit applies to that query only.
- Closing or reloading the page stops its query.

When another totals query is running, no shared connection becomes free within
two seconds, or the query reaches its time limit, the page answers with 503
and `Retry-After: 1`. It says that exact totals are unavailable, gives the
reason and a link to try again, and shows no count. On the test workstation
the query took about four seconds for one million row accesses of one tenant.
Raise the limit if a tenant with a longer history repeatedly reaches it.

The totals can undercount. Pages sent before migration `0105` or by an older
replica count only if an upgraded replica sends those rows again.
Recording outcomes on `mcp_invocations` is best effort. Deleting
`mcp_invocations` rows removes those reads from the whole-table total. The
page reports aggregate counts only — never token IDs, `uid`s, evidence IDs or
row content — and the measurement adds no public API field or SDK change. The
totals are not in the Prometheus metrics;
`munarium_mcp_whole_table_totals_total` counts only how requests for them ended.

## Metrics

| Metric | Labels |
|---|---|
| `munarium_mcp_requests_total` | `method` (bounded), `outcome` |
| `munarium_mcp_tool_calls_total` | `tool`, `outcome` |
| `munarium_mcp_set_refusals_total` | `reason` takes `invalid-path`, `invalid-name`, `not-granted`, `research-alias`, `unknown`, `disabled`, `retired`, `empty` or `too-many-tools` |
| `munarium_mcp_admissions_total` | `tool`, `form` |
| `munarium_mcp_audit_refusals_total` | `reason`: `no-durable-store`, `store-error`, `deadline`, `lost-ack` |
| `munarium_mcp_dispatches_total` | `tool` |
| `munarium_mcp_whole_table_totals_total` | `outcome` of a request for the [exact whole-table totals](#whole-table-evidence-reads): `completed`, `busy`, `no-connection`, `timeout`, `abandoned` (the client left) or `failed`. Every outcome except `completed` is also logged as a warning |

MCP requests are also counted in `munarium_admission_total{plane="rest"}` and
shed with 503 `overloaded` like REST.

## Disabling and rollback

1. Set `MUNARIUM_MCP_EXECUTION=recovery-only` to stop new keyed work while
   clients recover outstanding keys.
2. Unset `MUNARIUM_MCP` and restart: `/mcp` answers 404, native routes and
   reports are unchanged. Stop issuing `mcp` tokens; revoke outstanding ones
   if revocation checks are on.
3. Disabling MCP leaves the 0070 tables and the `mcp`-plane interaction rows
   in place. Returning to a v1.4.0 binary is by restoring the pre-upgrade
   backup ([rolling back to 1.4.0](../guides/server-1.5.md#rolling-back-to-140)), because v1.4.0 does
   not start against a database with the 1.5 migrations. That restore discards
   everything written since the upgrade, MCP records included.

## Qualification status

The automated suite covers the default-off upgrade, A1, A3 fixtures, A4,
A5-T1/T4/T5, A6, A2, A8 and A9 against isolated PostgreSQL. The 21 November
local rehearsals exercised both Server protocol revisions with real clients.
The exact release candidate still needs both A3-T2/T3 transcripts, the hub
contract exports and the complete A5 release record.
[Automated suite](../../src/munarium-server/src/mcp_tests.rs) ·
[Local rehearsals](../design/implementation-ledger.md#21-november-local-qualification-rehearsals) ·
[Client qualification procedure](mcp-client-qualification.md) ·
[Release evidence](../design/README.md#release-evidence)
