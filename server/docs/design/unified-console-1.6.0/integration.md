<!-- SPDX-License-Identifier: Apache-2.0 -->
# Unified console 1.6.0: integration, sign-in and security

Part of the [unified console plan](README.md). Path conventions are in its
[sources](README.md#sources) section: `matrix:` and `lens:` prefixes name the
other repositories, and "console paths" omit
`server/src/munarium-server/src/`.

## What exists today

These facts shape every choice below.

- **Server never asks Matrix about itself.** `/admin/matrix` reads
  `op_matrix_report` (`reports_api.rs:1652-1697`, console paths), which
  returns the data views named by the tenant's active runbooks plus the
  in-process circuit breaker state. No request goes to Matrix. The breaker
  is per process, opens after five consecutive failures and stays open 30 s
  (`evidence_providers.rs:143-207`).
- **Server's calls to Matrix are data-plane calls.** Execute
  (`evidence_providers.rs:358-372`), registry read
  (`evidence_hierarchy.rs:245-258`) and verify (`runbooks_api.rs:309-327`)
  send `Authorization: Bearer $MUNARIUM_MATRIX_TOKEN`, read from the
  environment on each call, and an `X-Munarium-Uid` header.
- **Matrix has no individual identity.** A caller is
  `Caller { tenant, role, disabled_mode }` (`matrix:src/munarium-matrix-server/src/state.rs:11-16`),
  authenticated by a static `token:tenant:role` entry
  (`matrix:src/munarium-matrix-server/src/config.rs:186-225`). The roles are
  `rw` (every command), `mgmt` (journal, document-source administration,
  console sign-in; `require_rw` rejects it,
  `matrix:src/munarium-matrix-server/src/state.rs:19-50`) and `ro`. There is
  no JWT or OIDC code or dependency in the workspace.
- **Matrix's journal has an `actor` column that is almost always empty.**
  Only promote sets it, and the value is caller-supplied or
  `"{tenant}:{role}"` (`matrix:src/munarium-matrix-server/src/rest.rs:1642-1667`).
- **`via` is an audit field the caller cannot set.** It is a parameter with
  the closed vocabulary `api` and `admin-ui`
  (`matrix:src/munarium-matrix-server/src/rest.rs:100-106`). The "drifted
  from git" flag is raised when an asset's latest successful apply has
  `via = 'admin-ui'` (`matrix:src/munarium-matrix-store/src/journal.rs:251-277`).
- **Almost every Matrix console action already has a REST route** that runs
  the same `op_*` function. The exceptions are the author page's seed, diff
  and export (`matrix:src/munarium-matrix-server/src/admin/configure.rs:297-344,396-416,555-584`),
  and the overview's reports (queues, activity, refusals, budgets, runs,
  checkpoints, verifications, drift), which have no REST route
  (`matrix:src/munarium-matrix-server/src/rest.rs:1808-1883`).
- **Matrix reports its version without authentication.** `GET /version`
  returns `version`, `contract_version`, `role`, `target_server_version`,
  optional `server_version`, `server_compatibility` and `uptime_seconds`
  (`matrix:src/munarium-matrix-server/src/rest.rs:143-153`,
  `matrix:src/munarium-matrix-server/src/dto.rs:311-326`). There is no
  capabilities list.
- **Server's console has no individual identity either.** Sign-in is a
  static `mgmt` token (`dashboard/mod.rs:1042`). Console actions write no
  record of their own: token issue stores the literal `"admin-console"` as
  the issuer (`dashboard/inventory.rs:1081`), and `/admin` is outside
  interaction capture (`middleware.rs:144-153`).
- **Server refuses OIDC today.** `config.rs:318` rejects any auth mode other
  than `static` or `disabled`.
- **Lens has five routes and no management surface.** `/healthz` is open.
  `/readyz`, `/v1/models`, `/v1/embeddings` and `/v1/rerank` need the service
  bearer when one is configured (`lens:src/lib.rs:601-619`). There is no
  metrics endpoint and no version endpoint. Settings are environment
  variables read once at startup (`lens:src/config.rs:261-390`).
- **Server calls an inference endpoint's `/v1/models` only inside the
  operator-run probe** (`inference.rs:1267-1436`). Nothing calls `/readyz`.
  Attempts, stage events and fallbacks are stored in tables from migration
  0080; latency is not stored per attempt (`inference.rs:588-669`).

## The Matrix management client

### Shape

A new Server module, `matrix_mgmt.rs`, is the only code that calls Matrix's
management API. It is a typed HTTP client over `reqwest`, with its own DTOs
written from Matrix's published OpenAPI document. Server keeps no crate or
path dependency on Matrix, and builds and tests from a clean clone without a
Matrix checkout.

- **Base URL.** `MUNARIUM_MATRIX_BASE_URL`, the setting the data-plane calls
  already use (`config.rs:349`). The management routes exist only on a
  Matrix process whose role is `control` or `all`
  (`matrix:src/munarium-matrix-server/src/rest.rs:1808`), and execute and
  verify only on `query` or `all` (`rest.rs:1897-1910` there). A deployment
  that splits roles sets the new optional `MUNARIUM_MATRIX_CONTROL_URL` for
  the management client; it defaults to the base URL.
- **Client.** A dedicated `reqwest` client: no redirects, a response cap of
  4 MiB, connect timeout 2 s. Page reads have a 5 s total timeout. Actions
  have 30 s, except introspect and probe at 60 s. The client does not share
  the data-plane circuit breaker, so an operator can always retry by
  reloading.
- **Request id.** Every call sends `x-munarium-request-id`
  (`matrix:src/munarium-matrix-server/src/rest.rs:108-113` already reads
  it). The value is the console action id, so the Server console action row
  and the Matrix journal row can be joined.
- **Contract check.** Server CI already checks out Matrix at the pinned
  revision for the `contract.matrix` gate. A test in that gate reads
  `docs/api/openapi.json` from that checkout and asserts that every path,
  method and response field the client uses is present. Without the
  checkout, the test reports itself as unavailable rather than passing.
  Unit tests elsewhere run against recorded response fixtures and a stub
  HTTP server.

### Discovery and version compatibility

The client calls `GET /version` before the first management call of a page
and caches the answer per process for 30 seconds.

Matrix 1.6.0 adds two fields to that response:

- `capabilities`: an array of strings. Each names one management feature
  ([list](#matrix-m-04-management-reads-discovery-and-effective-configuration)).
- `server_configured`: whether `MUNARIUM_MATRIX_SERVER_URL` is set. Server
  renders `server_compatibility: unknown` as "not configured" when this is
  false, and as "unknown" (amber) when it is true.

Rules:

| Matrix answers | Console behaviour |
|---|---|
| `/version` with no `capabilities` field (1.5.x) | The `matrix` group shows only the status page: version, contract version, lockstep, and "This Matrix is 1.5.x. The unified console needs Matrix 1.6.0. Use `mxctl`, or upgrade Matrix." Every other Matrix page renders the same notice. No management call is made. |
| A capability a page needs is missing | The page renders what it can and marks the missing panel "not supported by this Matrix (version)". Its action buttons are not rendered. |
| An action is submitted whose capability is missing (stale form) | Server refuses it before calling Matrix, records the refusal as a console action, and shows the refused state. |
| `contract_version` major differs from the pinned `CONTRACT_VERSION` (`server/src/munarium-core/src/matrix_pin.rs`) | A "needs attention" item. Management pages still work; the item explains that evidence from this Matrix will be refused. |
| Matrix major or minor version newer than Server | Pages work from advertised capabilities. The status page notes the difference. |

Hidden is not the control: the refusal on submit is. Matrix also enforces
its own checks on every call.

### Timeouts, partial failure and caching

- **One page, several reads.** A page issues its Matrix reads concurrently,
  each with its own timeout. Each panel renders from its own result. One
  failed read produces one failed panel, never a blank page and never
  "none".
- **Overview.** The cross-product overview gives Matrix and each inference
  endpoint a 2 s budget. A late answer renders as "no answer within 2 s"
  with a link to the product's status page, so a slow Matrix cannot slow
  the Server overview.
- **Caching.** Only `/version` (30 s) and `GET /v1/whoami` (per operator,
  30 s, keyed by session id) are cached. Tenant data is never cached: each
  page view reads Matrix again. This keeps a revoked grant from lingering
  and avoids a cross-tenant cache key mistake.
- **Writes are never retried.** A timeout on an action shows "outcome
  unknown" with the request id and a link to the Matrix journal filtered by
  that id, because the write may have landed.
- **Enqueue actions return at once.** Sync, document sync and mapping run
  only enqueue. The result page links to the job on the jobs page, which
  can refresh itself.

### How Matrix refusals surface

Matrix answers a refusal with a problem document that carries a class and a
code from its refusal registry. The client maps the response to one of five
outcomes, and every action result page and failed panel shows exactly one:

| Outcome | When | What the page shows |
|---|---|---|
| ok | 2xx | The result, the request id, and the Matrix journal link |
| refused | 4xx with a refusal code, or 401/403 | "Matrix refused this: `code`", Matrix's own message, the operator and role Matrix saw, the request id, and the registry link for the code |
| not supported | Capability missing | See the table above |
| unreachable | Connect failure, timeout before a response, 502/503/504 | "Matrix did not answer", the address tried (host only), and the time of the last good answer |
| failed | Any other 5xx or an unparseable body | "Matrix reported an error", the request id. No stack or store text. |

Matrix's refusal message is shown to the operator. This differs from the
data plane, which never forwards it (`evidence_providers.rs:480-498`),
because the console reader is the operator of both systems and has `mgmt`
authority. The message is HTML-escaped with `charts::esc` like every other
value.

A refusal is also recorded twice: as a Server console action with outcome
`refused` and the code, and in the Matrix journal, which journals refusals
from 1.6.0 ([M-02](#matrix-m-02-journal-refusals-and-record-job-errors)).

## Identity pass-through

### The three options

| | (a) Forward the operator's OIDC token | (b) Server-signed delegation | (c) Shared service token |
|---|---|---|---|
| What Matrix receives | The ID token the proxy gave Server, on each call | A short-lived token Server signs, naming the operator | One static token for all operators |
| Who vouches for the person | The identity provider. Matrix verifies signature, issuer, audience and expiry itself. | Server. Matrix trusts Server's key. | Nobody. Matrix sees a role. |
| Authorization in Matrix | Matrix's own mapping from issuer and subject or group to tenant and roles | Whatever roles Server writes into the token, or a second mapping in Matrix | The token's role |
| Per-person audit in Matrix | Yes, from a verified claim | Yes, as asserted by Server | No |
| A compromised Server can | Replay the tokens of operators who use the console during the compromise, until each expires. It cannot act as an operator who is not signed in, and it cannot raise anyone's role. | Act as any operator with any role at any time, until the key is rotated | Do everything the token allows |
| Works with token sign-in | No. There is no operator token. | Yes, but the "operator" is then a shared credential anyway | Yes |
| New key material | None. Matrix fetches the issuer's public keys. | A Server signing key, its distribution to Matrix and its rotation | None |
| Matrix needs egress to | The issuer's discovery and key endpoints | Nothing new | Nothing new |
| Token storage in Server | None. The proxy sends a current token on every request. | None | The service token, as today |
| Operational cost | A mapping file in each product, kept consistent | Key management in two products | None |

### Recommendation: option (a)

Forward the operator's verified ID token. Reasons:

1. It is the only option in which Matrix "still authorizes and audits each
   action per person" without taking Server's word for who the person is.
2. It gives the smallest blast radius for a Server compromise, which matters
   because the console now concentrates control of three products.
3. It adds no signing key to create, distribute and rotate.
4. Matrix's verification is the same code and the same contract that the
   sign-on record already specified for a console; only the entry point
   moves from a cookie sign-in to the API.

Its costs are accepted and handled:

- **Two mappings.** Server and Matrix each load an identity mapping in the
  same file format. The [operators page](pages.md#console-sessions-and-operators)
  shows what each product resolved for the signed-in operator, side by side,
  so a mismatch is visible at once. A shared file mounted into both is the
  documented deployment.
- **Token lifetime.** ID tokens are short-lived. The proxy refreshes them
  and sends the current one on every request. Server forwards the token of
  the request in hand and never an older one. If the token has expired, the
  Matrix call is not made and the page says "your sign-in needs refreshing"
  with a link that reloads through the proxy.
- **Matrix egress.** Matrix must reach the issuer's key endpoint. Its egress
  default-deny posture (`MUNARIUM_MATRIX_EGRESS_DEFAULT_DENY`) needs an
  allowance for that host. The upgrade notes say so.

Option (b) remains the fallback if a deployment cannot give Matrix egress to
the issuer. It is not built in 1.6.0.

### The wire contract for option (a)

A Server-to-Matrix management call in proxy sign-on carries two credentials:

```text
Authorization: Bearer <Matrix service token>
X-Munarium-Operator-Token: <the operator's OIDC ID token>
x-munarium-request-id: <console action id>
```

- The **service token** is a Matrix static token that identifies the calling
  Server and its tenant. Server reads it through the new
  `MUNARIUM_MATRIX_CONSOLE_TOKEN_REF`, a credential reference resolved at
  call time with the existing `resolve_secret` (`config.rs:796-809`). Role
  `ro` is enough in a proxy-only deployment.
- The **operator token** is the token Server verified on this request.

Matrix, when `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`:

1. Authenticates the service token as today. Failure is 401.
2. Verifies the operator token: signature against the configured issuer's
   keys (bounded cache, refetched on an unknown key id at most once a
   minute), exact issuer, exact audience, expiry and not-before with 60 s
   skew. Failure is 401 `operator_token_invalid`. **It never falls back to
   the service token's role.**
3. Resolves the mapping to a tenant and a set of roles. No match is 403
   `operator_not_mapped`.
4. Requires the mapped tenant to equal the service token's tenant. A
   difference is 403 `operator_tenant_mismatch`.
5. Runs the request as `Caller { tenant, roles, subject }`. The service
   token's own role grants nothing in this path.
6. Journals with `actor` = issuer and subject, `actor_display` = the display
   claim, and `via = server-console`.

When the header is present but operator auth is not configured, Matrix
answers 400 `operator_auth_not_configured`. When the header is absent,
Matrix behaves exactly as in 1.5: the static token's role applies and `via`
is `api`. `mxctl` and existing automation are unchanged.

Both credentials are required so that an ID token on its own, which passes
through browsers and proxies, is not a Matrix credential.

### Matrix roles for operators

The mapping grants a set of Matrix roles. An operator who only observes gets
`[mgmt]`. An operator who also runs actions gets `[mgmt, rw]`. `require_rw`
and `require_mgmt` keep their meaning and are evaluated against the set, so
no existing check is weakened: `mgmt` alone still cannot write
(`matrix:src/munarium-matrix-server/src/state.rs:19-34`).

`GET /v1/whoami` (new, any authenticated caller) returns the tenant, roles,
subject, display name and whether the identity came from an operator token.
Server uses it to decide which action buttons to render and to show the
operator what Matrix thinks of them.

### Shared-credential mode

Token sign-in has no operator token. It is the default sign-in mode and the
only mode on an existing deployment until proxy sign-on is configured, and
the Matrix console no longer exists, so the Matrix pages must work in it. It
is option (c), bounded and labelled:

- **Reads** use the service token alone. It needs Matrix role `mgmt` for the
  journal and document-source reads. Without the setting, Matrix pages say
  "not configured for token sign-in" and name the setting.
- **Writes** need a Matrix `rw` token that the operator types into the
  review form for that one action. Server forwards it as the bearer for that
  one call, never stores it, never logs it and excludes the field from the
  console action record. This is the posture of the 1.5.3 Matrix console
  (`matrix:src/munarium-matrix-server/src/admin/mod.rs:143-153`), so nothing
  regresses, and Server never holds a Matrix write credential.
- **Label.** Every Matrix page in this mode carries a notice: "Signed in
  with a shared token. Matrix records these actions against a credential,
  not a person. Configure proxy sign-on for per-person audit."
- **Journal.** Server sends `X-Munarium-Console-Session: <console session id
  or "legacy">`. Matrix records `via = server-console-shared` and `actor =
  shared:<tenant>:<role>`, with the session id in the payload. The label is
  honest about being unverified. It lets an in-place apply raise the drift
  flag as `admin-ui` did.
- **Off switch.** `MUNARIUM_CONSOLE_MATRIX_SHARED=disabled` makes the Matrix
  pages read-only in token sign-in. Disabling token sign-in altogether
  ([sign-in](#sign-in)) removes the mode.

In proxy sign-on this mode is never used. A proxy-signed operator is never
offered the token box, and Server never substitutes the service token's
authority for theirs.

## Matrix-side changes

Each heading is a Matrix work unit in the
[work breakdown](work-breakdown.md#matrix-units). All migrations are
additive, in `src/munarium-matrix-store/migrations/` from 0017.

### Matrix M-01: report decode fixes

`MatrixStore::queue_depth` decodes `EXTRACT(EPOCH FROM …)` as `Option<f64>`,
but PostgreSQL 14 and later return `numeric`
(`matrix:src/munarium-matrix-store/src/reports.rs:78-101`). The query fails
whenever a job row exists. Cast with `::float8`. `budget_ledger` has the
same class of fault: `SUM(units)` over a `BIGINT` column returns `numeric`
and is decoded as `i64` (`reports.rs:209-231` there). Cast with `::bigint`.
The second was found by reading and must be reproduced by a test first.

### Matrix M-02: journal refusals and record job errors

The paths that refuse without a journal row are listed in the survey of
`rest.rs`, `execute.rs` and `roles.rs`: role refusals from `require_*`,
apply validation failures, probe, introspect, sync and verify refusals
raised before the journal call, execute refusals before the budget step, and
scheduled sync failures before the run starts. Reconcile jobs write no
journal row at all. Changes:

- One helper journals a refused operation with `outcome = refused` and the
  refusal class and code, and every `op_*` uses it on its error path. Probe
  and planner-ask rows, which today record `outcome = refused` without a
  code (`rest.rs:1003,1304-1310` there), carry the code.
- A 403 from a role check is journaled with the caller's tenant. A 401 is
  not, because there is no tenant to file it under; it is counted in a
  metric.
- Job tables gain `error_code` and `error_message` columns. The worker
  stores the refusal there instead of passing the message as the `run_id`
  argument (`matrix:src/munarium-matrix-server/src/roles.rs:219,454`).
- Reconcile passes journal their outcome.

### Matrix M-03: operator identity

- OIDC verification of the operator token as specified
  [above](#the-wire-contract-for-option-a), using a maintained JOSE crate
  that builds for the musl target with rustls. Its licence and provenance
  are recorded in the notices.
- Settings: `MUNARIUM_MATRIX_OPERATOR_AUTH` (`disabled` default, or `oidc`),
  `MUNARIUM_MATRIX_OPERATOR_ISSUER`, `MUNARIUM_MATRIX_OPERATOR_AUDIENCE`,
  `MUNARIUM_MATRIX_OPERATOR_MAP_FILE`, and optional
  `MUNARIUM_MATRIX_OPERATOR_JWKS_URL` for an issuer without discovery.
  Startup fails if `oidc` is set and any required value is missing or the
  map cannot be parsed.
- `Caller` gains `roles` (a set), `subject` and `display`. Static-token
  callers have a one-element set and no subject.
- The journal gains an `actor_display` column. Every journal write sets
  `actor` from the caller. `PromoteRequest.actor` is ignored when the caller
  has a subject, so an operator cannot name someone else.
- `via` gains the values `server-console` and `server-console-shared`.
  `drifted_assets` treats both like `admin-ui`.
- `GET /v1/whoami`.

### Matrix M-04: management reads, discovery and effective configuration

New routes, all tenant-scoped, on the `control` role. They live in a new
module so that the router gains one merge line.

| Route | Role | Backs | Capability |
|---|---|---|---|
| `GET /v1/reports/queues` | mgmt | queue depth by queue and state, oldest age | `reports` |
| `GET /v1/reports/activity?hours=` | mgmt | journal counts by kind and outcome | `reports` |
| `GET /v1/reports/refusals?hours=` | mgmt | refusal counts by code | `reports` |
| `GET /v1/reports/budgets` | mgmt | budget ledger | `reports` |
| `GET /v1/reports/sync-runs`, `/checkpoints` | mgmt | runs and checkpoints, filter by source | `reports` |
| `GET /v1/reports/verifications` | mgmt | latest verification per contract, metric view and data view | `reports` |
| `GET /v1/reports/drift` | mgmt | assets applied in place and not since re-applied from git | `reports` |
| `GET /v1/jobs?queue=&state=&source=&cursor=` and `GET /v1/jobs/{id}` | mgmt | sync, document, query-document and mapping jobs with state, age, attempts, error code | `jobs` |
| `GET /v1/config/effective` | mgmt | every setting with its value, default and source; secrets as `present` or `absent` only | `config-effective` |
| `GET /v1/whoami` | any | see M-03 | `operator-identity` |
| `GET /version` (changed) | none | `capabilities`, `server_configured` | — |

Other capabilities: `journal-refusals` (M-02), `author-seed` (M-05),
`journal-filters` for the journal's new `from`, `to`, `asset`, `request_id`
and cursor parameters.

Every new route is added to `docs/api/openapi.json`, `docs/api/rest.md`, the
gRPC surface where that document lists a twin for its neighbours, the
`munarium-matrix-client` crate and `mxctl`.

### Matrix M-05: author loop over the API

- `POST /v1/datasources/{name}/introspect?draft=contract` returns the seeded
  draft in `draft_contract_yaml`. Today the field is deliberately `None`
  because seeding was the console's job
  (`matrix:src/munarium-matrix-server/src/rest.rs:1100-1108`); that reason
  ends with the console. `seed_contract` moves out of `admin/configure.rs`
  into the shared operation.
- Validate needs no change: `POST /v1/assets/validate`.
- Diff and export need no Matrix route. Server fetches the applied YAML with
  `GET /v1/{kind}/{name}`, diffs it in Server, and computes the export
  manifest hash in Server.
- Apply in place is `POST /v1/assets` with the decision id as the request
  id. It raises the drift flag because `via` is one of the console values.

### Matrix M-06: `mxctl` as the complete fallback

`mxctl` gains `probe`, `introspect` (with `--draft`), `queues`, `jobs`,
`config`, `whoami` and `reports`. The client library already has probe and
introspect (`matrix:src/munarium-matrix-client/src/lib.rs:433-481`). After
this unit, every operation the Server console performs has an `mxctl`
command, and a table in the Matrix runbook maps one to the other.

### Matrix M-07: remove the console

Specified in the [work breakdown](work-breakdown.md#m-07-remove-the-matrix-console).

## Lens and inference integration

An "inference endpoint" in Server is an `openai-compatible` provider
configuration (`server/src/munarium-providers/src/openai_compatible.rs:45`)
stored per tenant in `provider_configs`. Lens is the endpoint Munarium
ships, but the pages work for any endpoint that speaks the same protocol.
Everything on these pages is tenant-scoped, because the configurations,
bindings, probes and attempts are.

### What the pages show and where it comes from

| Fact | Source |
|---|---|
| Endpoint name, base URL host, fingerprint, models, declared dimension, limits, placement, budgets | The stored configuration, via `op_list_providers` and `/v1/providers/{name}/diagnostics` (`providers_api.rs:966-1000`) |
| Credential state | `credential_source` and `credential_ok` from diagnostics. Never the value. |
| Last probe: time, by whom, pass or fail, whether still valid for the current configuration | `inference_probes`; validity per `inference.rs:264-290` |
| Readiness and served models, live | The new live check, below |
| Collections bound or enrolled on the endpoint, with model, dimension, state and revision | `collection_inference_bindings` and its history (`inference.rs:810-947`) |
| Attempts, errors and reasons over a window | `inference_attempts` (`inference.rs:588-669`) |
| Fallbacks and stage failures | `inference_stage_events` (`inference.rs:1193-1215`) |
| Latency p50 and p95 | `inference_attempts.latency_ms`, a new nullable column. Rows written before 1.6.0 have none, and the page says "recorded from 1.6.0". |
| Shadow comparison summary | `inference_shadow_comparisons` |
| Whether inference is on for this replica | `MUNARIUM_INFERENCE` (`inference.rs:114`) |

### The live check

A new operation, `op_inference_status`, calls the endpoint with the
configuration's `credentialRef`, resolved at call time as every inference
call does (`openai_compatible.rs:366-396`):

1. `GET {base}/readyz`. A 200 gives per-stage model, backend, retrieval
   model, dimensions, manifest digest and limits
   (`lens:src/lib.rs:283-339`). A 503 `backend_not_ready` is "not ready". A
   404 is "this endpoint does not offer `/readyz`", which is normal for a
   non-Lens endpoint and is not an error.
2. `GET {base}/v1/models`. The served ids, stages and dimensions
   (`lens:src/lib.rs:341-378`), compared with the configuration. A mismatch
   is shown per model.

Properties:

- It spends no tokens and no budget, unlike the probe, which sends embed and
  rerank calls. It needs `mgmt`.
- It has a REST twin, `GET /v1/providers/{name}/inference-status`, with a
  generated gRPC twin and client methods, so the console page is not the
  only way to run it.
- Timeouts: 2 s connect, 3 s total per call. No redirects. A 401 is shown as
  "the endpoint refused Server's credential (`service_auth_required`)".
- The result is not stored. The overview caches it per endpoint for 30 s per
  process to bound outbound calls; the endpoint page always runs it fresh.
- When `MUNARIUM_INFERENCE` is disabled on the replica, the check still runs
  and the page states that this replica will not use the endpoint.
- Lens fixes readiness at startup (`lens:src/lib.rs:192-265`), so a "ready"
  answer describes that worker until it restarts. With several workers
  behind one address the answer describes whichever worker replied, and the
  page says so.

### Lens changes

One additive change: `/readyz` 200 responses gain a top-level `version`
field with the crate version. Lens has no other way to report what build is
running. The endpoint profile (`lens:docs/reference/endpoint-profile.md`)
is updated to list it. No management API, no settings change, no UI.

### Enrollment management

The API supports the whole lifecycle with `mgmt` authority
(`inference.rs:2040-2127`, `rest.rs:1577,1793`), so the console offers it:

| Operation | API | Console in 1.6.0 |
|---|---|---|
| Probe an endpoint | `POST /v1/providers/{name}/inference-probe` | Action, review page (it spends budget) |
| Describe a binding | `GET /v1/collections/{id}/inference` | Read panel |
| Enroll | `POST /v1/collections/{id}/inference/enroll` | Action, review and typed collection id, compare-and-set on the revision |
| Roll back | `POST /v1/collections/{id}/inference/rollback` | Action, review and typed collection id |
| Bind or change a binding | `PUT /v1/collections/{id}/inference` | Not a form. The page shows the API call and `mmctl` command. |
| Apply or change the endpoint configuration | `POST /v1/providers` (rw) | Not in the console, as for every provider configuration |

**Gaps that remain.** Binding is a nested document (models, instructions,
policies, shadow, placement) that a flat form would misrepresent, so it
stays on the API in 1.6.0. Removing an endpoint configuration, rotating its
credential and changing Lens's own limits are deploy-time. There is no
per-worker view of a Lens pool, because Lens exposes no worker identity
beyond the manifest digest.

## Sign-in

The full contract is the updated
[console proxy sign-on record](../console-proxy-sign-on.md). This section
states what the unified console adds to it.

### Modes

| `MUNARIUM_CONSOLE_AUTH` | Sign-in | Matrix identity |
|---|---|---|
| `token` (default) | Pasted `mgmt` token, as in 1.5 | [Shared-credential mode](#shared-credential-mode) |
| `proxy` | Verified OIDC ID token from the proxy; token sign-in also available unless disabled | Operator token forwarded |

Proxy mode requires revocable console sessions
(`MUNARIUM_CONSOLE_SESSIONS=enabled` and the console fleet mode `enabled`,
[console sessions](../console-sessions.md)). Server refuses to start in
proxy mode with `MUNARIUM_CONSOLE_SESSIONS=legacy`, because a proxy sign-in
has no static credential to put in the legacy cookie.

### Proxy sign-in in Server

- On a request without a live session, Server looks for the forwarded ID
  token in `Authorization: Bearer` or the header named by
  `MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER`. It verifies signature, issuer,
  audience, expiry and not-before, resolves the mapping, and creates a
  console session.
- The session row gains `auth_kind` (`token` or `proxy`), `issuer`,
  `subject`, `display_name` and `role` (`mgmt` or `view`), in an additive
  migration. Today a session is re-validated against the static token it
  was created from (`console_sessions.rs:575-606`, console paths). A proxy
  session is instead re-validated on every request against the token the
  request carries: it must verify, and its issuer and subject must equal the
  session's. A request without a valid token ends at the login page.
- A session never outlives the mapping: the mapping is re-resolved when the
  file changes, and a session whose identity no longer maps is refused.
- CSRF, review plans and typed confirmations are unchanged. They already
  bind to the session's `binding_secret`.
- A bearer request to `/admin` with a static `mgmt` token still works for
  scripts, as today (`dashboard/mod.rs:180-209`). In proxy mode Server tells
  the two apart by shape: a JWT is verified as an operator token, anything
  else is looked up as a static token.

### Roles

| Role | Pages | Actions |
|---|---|---|
| `mgmt` | All | All that the page offers, subject to each product's own checks |
| `view` | All | None. Every action form renders as a note, using the existing view-only path (`dashboard/mod.rs:112`). POSTs are refused. |

The `view` role exists only for proxy sign-in. A static `ro` token still
cannot sign in. The `X-Munarium-Admin-View-Only` header keeps working and
can only remove buttons.

### Break-glass

Token sign-in stays available in proxy mode so that a failed identity
provider cannot lock operators out. It is reached at `/admin/login?token=1`,
which the proxy must be configured to let through unauthenticated, or by
calling Server directly from inside the network. A token session is marked
"break-glass" on the console sessions page and in every console action
record, and puts the Matrix pages in shared-credential mode.

`MUNARIUM_CONSOLE_TOKEN_SIGN_IN=disabled` removes it. The setting is
accepted only in proxy mode. Recovery from a broken identity provider is
then a configuration change and a restart, which the deployment guide
states plainly.

### First run, login help and evaluation

- **Login help.** The login page explains what a management token is, shows
  the `token:tenant:mgmt` form, names `MUNARIUM_STATIC_TOKENS`, and links to
  the setup guide. In proxy mode it explains that sign-in happens at the
  identity provider and what "not mapped" means.
- **First-run bootstrap.** Opt-in with
  `MUNARIUM_CONSOLE_BOOTSTRAP=enabled`. When no `mgmt` credential is
  configured and the store has no bootstrap record, Server generates a
  token, prints it once to the startup log, stores only its hash, and
  accepts it for 24 hours. The console shows a "needs attention" item until
  a configured credential or proxy sign-on replaces it. It is off by default
  because it changes the posture of an existing deployment and writes a
  credential to a log.
- **Evaluation mode.** `MUNARIUM_AUTH_MODE=disabled` already admits every
  caller to the console (`dashboard/mod.rs:198`). The guide documents it
  for loopback only. Server adds a startup warning and a "needs attention"
  item when auth is disabled and `MUNARIUM_HTTP_ADDR` is not a loopback
  address. It is not a startup failure, to keep existing local stacks
  working.

### Recommended defaults for the record's open questions

| Question | Recommendation |
|---|---|
| Is first-run bootstrap on by default? | Opt-in |
| View-only roles in proxy mode? | Yes: `mgmt` and `view` |
| Can token sign-in be disabled in proxy mode? | Yes, explicitly, and only in proxy mode. Break-glass stays the default. |

## Security

### Threat model

| Threat | Why it matters here | Control | Test |
|---|---|---|---|
| **Proxy header spoofing.** A caller reaches Server or Matrix without the proxy and sends `X-Forwarded-User` or similar. | The console grants `mgmt` actions. | Neither product reads plain identity headers. Identity comes only from a signed token verified against the issuer's keys with exact issuer and audience. | Negative tests in both products for each common header, alone and with a session-less request. |
| **Stolen ID token replayed to Server directly.** | An ID token passes through the browser. | Short expiry, audience check, and the session is bound to issuer and subject. Network policy should admit only the proxy; the guide says so. This is a residual risk and is documented. | Expired, wrong-audience and wrong-issuer tests. |
| **Stolen ID token replayed to Matrix.** | Matrix now accepts operator tokens. | Matrix requires a valid service token as well. | Operator token without a service token is 401. |
| **CSRF.** | More state-changing forms. | Unchanged controls: `SameSite=Strict`, the synchronizer token bound to the session (`dashboard/mod.rs:921-941`), and review plans bound to operator, tenant, action, target and revision (`mod.rs:970-988`). Every new POST uses them. | The harness posts every action without a token, with another session's token, and with a stale plan. |
| **Cross-tenant read through the Matrix pages.** | Server relays another service's data. | The tenant comes from Matrix's own resolution, not from a parameter. Server compares `whoami.tenant` with the session tenant and renders nothing on a mismatch. No tenant data is cached. | Two-tenant fixture: operator A requests B's source, asset and job ids and gets 404. |
| **Cross-tenant read through the inference pages.** | Lens is shared by tenants. | Pages read only the session tenant's configurations, bindings and attempts. `/readyz` and `/v1/models` carry no tenant data. | Two-tenant fixture as above. |
| **Server-side request forgery.** | The live check and the management client make outbound calls. | Targets come only from stored configuration and environment, never from a form field. No redirects. Response caps. | A redirecting stub endpoint is not followed. |
| **Server compromise.** | Server fronts three products. | Server holds no Matrix write credential and no signing key. It can replay tokens only of operators active during the compromise, until expiry, and only with their roles. The service token is `ro` in a proxy-only deployment. Lens credentials are references, resolved at call time. | Reviewed by design; the service-token role is checked by a Matrix test that an `ro` service token alone cannot write. |
| **Injection through relayed content.** | Matrix YAML, refusal messages and source names are rendered by Server. | Everything passes `charts::esc` (`charts.rs:28`), which also makes hidden and bidirectional characters visible. The Content-Security-Policy stays script-free. | The harness feeds markup and bidi characters through each relayed field. |
| **Secrets on pages.** | Settings pages show configuration. | Secrets render as present or absent. The typed `rw` token field is `type=password`, `autocomplete=off`, never echoed, and excluded from logs and action records. | A test asserts no configured secret value appears in any page or action row. |

### Authorization

Nothing is weakened:

- Every console handler still starts with `admin_auth`
  (`dashboard/mod.rs:138`). New pages are covered by the existing test that
  every page refuses roles other than `mgmt` (`mod.rs:3177`), extended to
  admit `view` for GET only.
- Server-side actions call the same `op_*` functions as their `/v1` twins,
  with the same role checks.
- Matrix authorizes every call itself. Server's hiding of buttons is a
  convenience, not a control.
- Capability attenuation is untouched. Capability tokens are still refused
  at the console (`state.rs:1443`). The token issue form can only mint
  scopes the API already allows a `mgmt` caller to mint, and the access
  level and compartments it offers are bounded by the same `op_issue_token`
  checks.
- Approving a runbook gate still needs an `rw` token typed into the form.

### Audit

**Server.** A new table, `console_actions` (additive migration), holds one
row per attempted console action:

`tenant_id`, `id` (also the request id), `at`, `instance_id`, `session_id`,
`auth_kind`, `issuer`, `subject`, `display_name`, `product` (`server`,
`matrix`, `inference`), `action` (the action key), `target`, `outcome`
(`ok`, `refused`, `unreachable`, `failed`, `unknown`), `refusal_code`,
`detail` (bounded, no secrets), `duration_ms`.

- The row is written before the remote call with outcome `unknown` and
  updated after, so a crash leaves evidence.
- The four existing actions write rows too. Token issue records the
  operator's subject in `access_tokens.issued_by` in place of the literal
  `"admin-console"`.
- Sign-in, sign-out and refused sign-ins are rows with product `server`.
- Console reads are still not recorded, as today.
- `GET /v1/reports/console-actions` (mgmt) serves the same rows, with a gRPC
  twin, so the audit is not console-only.
- The table is declared in the retention inventory.

**Matrix.** The journal row for each console action carries the operator in
`actor` and `actor_display`, `via = server-console`, and the same request
id. The console's Matrix journal page can filter by request id, and each
console action row links to it.

**Lens.** Lens keeps no audit. Server's `inference_attempts.caller` and the
binding history's `actor` already record who caused a call or a change
(`inference.rs:931-945`); console actions set them to the operator's
subject.

### Secrets

- No secret value is ever rendered. Effective configuration marks secrets
  `present` or `absent`, as `/admin/health` does today
  (`dashboard/monitoring.rs:673-775`).
- The operator token is held only for the duration of the request. It is
  not written to the session row, the action log, traces or error text.
- New credentials are references (`MUNARIUM_MATRIX_CONSOLE_TOKEN_REF`),
  resolved at call time.
- Test issuers, keys and tokens are generated per test run. Live
  qualification secrets stay in ignored local files.

### Tenant isolation

A console session has exactly one tenant. Every Server read is scoped by
it. Every Matrix call is scoped by Matrix from the credential, and Server
cross-checks. Every inference read is scoped by it. Settings pages show
process configuration, which is not tenant data, and stored records only for
the session's tenant.
