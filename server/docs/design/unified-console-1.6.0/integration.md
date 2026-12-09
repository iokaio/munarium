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
- **Nothing between the products is encrypted today.** Every listener is
  plaintext and no caller is told what to trust. The code facts are in
  [transport security](#what-the-code-does-today).

## The Matrix management client

### Shape

A new Server module, `matrix_mgmt.rs`, is the only code that calls Matrix's
management API. It is a typed HTTPS client over `reqwest`, with its own DTOs
written from Matrix's published OpenAPI document. Server keeps no crate or
path dependency on Matrix, and builds and tests from a clean clone without a
Matrix checkout.

- **Transport.** The client is built by Server's outbound client builder
  ([transport security](#transport-security)), as the data-plane calls are
  from 1.6.0. It verifies Matrix's certificate chain and host name. An
  `http://` address is used only when `MUNARIUM_OUTBOUND_TLS=optional`.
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
| unreachable | Connect failure, TLS failure, timeout before a response, 502/503/504 | "Matrix did not answer", or the [TLS reason](#failure-behaviour), the address tried (host only), and the time of the last good answer |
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

A new operation, `op_inference_status`, calls the endpoint over HTTPS with
the configuration's `credentialRef`, resolved at call time as every
inference call does (`openai_compatible.rs:366-396`). It uses the same
outbound client builder as the inference calls, so it trusts what they
trust and reports a certificate failure with the same
[TLS reason](#failure-behaviour):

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

Two changes. `/readyz` 200 responses gain a top-level `version` field with
the crate version (unit L-01). Lens has no other way to report what build is
running. The endpoint profile (`lens:docs/reference/endpoint-profile.md`)
is updated to list it. Lens also serves TLS by default (unit L-02,
[transport security](#transport-security)). No management API and no UI.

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

**Q-01 amendment.** Proxy sign-out and explicit revocation record the latest
end for the tenant, issuer and subject. While that end is pending, a new
session requires a verified ID token that echoes the one-time nonce
sent through **Sign in again**. Server audits refusals and consumes the
nonce and clears the pending end when it creates the replacement session.
When configured,
`MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL` sends the browser to the provider
logout endpoint after clearing the proxy cookie. The provider SSO
session survives console sign-out without this setting. See
[proxy console sign-out](../../guides/console-proxy-sign-on.md#sign-out-and-revocation).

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

## Transport security

The maintainer settled this on 7 December 2026
([decisions](work-breakdown.md#settled-on-7-december-2026)). The rule:

> HTTPS is the default for every listener and every call between the
> products. Plain HTTP is used only where a container's own configuration
> says so explicitly. Nothing falls back from HTTPS to HTTP.

### What the code does today

Transport facts were re-read at Matrix `027d26f` and Lens `bb0a121`. Matrix
source is identical to the `a4ed512` the rest of this plan cites. Lens
differs from `5e30703` in two lines of `Cargo.toml` only.

- **Server's listeners are plaintext** unless the experimental platform
  profile is on. REST binds a plain `TcpListener` (`main.rs:329-355`,
  console paths), and so does direct gRPC (`main.rs:419-446`). Only the
  platform profile wraps them, in mutual TLS, from the certificate, key and
  client CA files named in its own configuration file
  (`platform_tls.rs:22-108`, `platform_api.rs:51-53`). The names
  `MUNARIUM_GRPC_TLS_CERT` and `MUNARIUM_GRPC_TLS_KEY` were once documented
  and never implemented (`server/docs/api/grpc.md:54-57`), so there is no
  listener TLS setting to reuse.
- **Server's TLS stack is rustls with the ring provider.** `tokio-rustls`
  with `ring` and `rustls-pemfile`
  (`server/src/munarium-server/Cargo.toml:77-78`), the provider chosen
  explicitly (`platform_tls.rs:42`), `reqwest` with `rustls-tls`
  (`server/Cargo.toml:81`) and `tonic` with `tls`
  (`server/Cargo.toml:49`). OpenSSL and `native-tls` are banned
  (`server/deny.toml:201-204`).
- **Server's outbound clients trust the compiled-in public roots only.**
  `reqwest` 0.12 with `rustls-tls` resolves to `webpki-roots` in
  `server/Cargo.lock`, not to the operating system's store. No client adds
  a root: the Matrix data-plane client (`evidence_providers.rs:264-272`),
  the verify client (`runbooks_api.rs:301-304`), the inference client
  (`server/src/munarium-providers/src/openai_compatible.rs:343-349`) and
  the provider default (`server/src/munarium-providers/src/lib.rs:601-607`).
  None disables verification either. So a private CA cannot be trusted
  today, and HTTPS to a self-signed Matrix or Lens would fail.
- **Server accepts `http://` targets without comment.** An inference
  endpoint may be `http` or `https` (`openai_compatible.rs:288`), and
  `MUNARIUM_MATRIX_BASE_URL` is not checked for a scheme (`config.rs:349`).
- **The console cookie is `Secure` only on request.**
  `MUNARIUM_CONSOLE_COOKIE_SECURE` defaults to false
  (`console_sessions.rs:161-177`). No console response sends HSTS. Server
  reads no `X-Forwarded-*` header anywhere. It has no setting for the
  console's public address: console redirects are relative paths
  (`dashboard/mod.rs:207,237`), so there is nothing to reuse and
  `MUNARIUM_CONSOLE_PUBLIC_URL` is new.
- **Matrix's listeners are plaintext.** REST (`matrix:src/munarium-matrix-server/src/lib.rs:220,295`),
  gRPC (`matrix:src/munarium-matrix-server/src/grpc.rs:241-262`) and ops
  (`lib.rs:232-236` there). Matrix already links rustls with ring
  (`matrix:Cargo.toml:41`), `reqwest` with `rustls-tls` (`:75`) and `tonic`
  with `tls` (`:78`), and bans OpenSSL (`matrix:deny.toml:82-84`).
- **Matrix calls Server too.** The lockstep check and the Server client use
  `MUNARIUM_MATRIX_SERVER_URL`
  (`matrix:src/munarium-matrix-server/src/lib.rs:150-165`,
  `matrix:src/munarium-matrix-server-client/src/http.rs:32-56`). The
  default client assumes HTTP/2 by prior knowledge (`http.rs:37` there).
- **Matrix's console is the one place that reads `X-Forwarded-Proto`**, to
  decide the cookie's `Secure` flag
  (`matrix:src/munarium-matrix-server/src/admin/mod.rs:423-428`). It goes
  with the console in M-07.
- **Matrix's callers default to plain HTTP.** `mxctl` defaults to
  `http://localhost:8180` (`matrix:src/munarium-matrix-cli/src/main.rs:47,79`).
  The Rust, Python and Java clients build their own HTTP client with no way
  to add a root (`matrix:src/munarium-matrix-client/src/lib.rs:86-90`,
  `matrix:clients/python/src/munarium_matrix/_client.py:331`,
  `matrix:clients/java/src/main/java/io/ioka/munarium/matrix/MatrixClient.java:70`).
  The .NET client accepts a caller's `HttpClient`
  (`matrix:clients/dotnet/src/Ioka.Munarium.Matrix.Client/MatrixClient.cs:84-88`).
- **Lens has no TLS stack and its dependency policy forbids one.** It
  builds axum with `http1` only (`lens:Cargo.toml:12`) and serves a plain
  `TcpListener` (`lens:src/main.rs:23`, `lens:src/lib.rs:671`). Its
  `deny.toml` bans `rustls`, `rustls-webpki`, `webpki-roots` and `ring`,
  under the comment "Serving has no model downloader, HTTP client or TLS
  stack" (`lens:deny.toml:77-83`). Unit L-02 lifts the `rustls`, `rustls-webpki` and `ring` bans and
  keeps every other one (settled as [Q20](work-breakdown.md#open-questions)).

### Listeners

Each container has one setting for its own listeners. Absent, the
listeners serve TLS.

| Product | Setting | Covers | Certificate and key |
|---|---|---|---|
| Server | `MUNARIUM_TLS` (`enabled` default, `disabled`) | The REST listener, which carries `/v1`, `/mcp`, `/docs` and the console, and the direct gRPC listener | `MUNARIUM_TLS_CERT_FILE`, `MUNARIUM_TLS_KEY_FILE` |
| Matrix | `MUNARIUM_MATRIX_TLS` (`enabled` default, `disabled`) | The REST and gRPC listeners | `MUNARIUM_MATRIX_TLS_CERT_FILE`, `MUNARIUM_MATRIX_TLS_KEY_FILE` |
| Lens | `LENS_TLS` (`enabled` default, `disabled`) | Its one listener | `LENS_TLS_CERT_FILE`, `LENS_TLS_KEY_FILE` |

Rules, the same in all three:

- With TLS enabled, both files are required. Each is PEM: the certificate
  file holds the leaf first and then any intermediates, and the key file
  holds one private key. A file that is unset, missing, unreadable or not
  valid PEM, or a key that does not match the certificate, is a startup
  error that names the setting. The process does not bind, and it never
  serves plaintext in its place.
- `disabled` is the only way to get a plaintext listener. Any other value
  is a startup error. Certificate settings given together with `disabled`
  are a startup error too, so a half-finished change cannot pass as an
  encrypted one.
- One port serves one protocol. A TLS listener does not answer plain HTTP
  and does not redirect it; the handshake fails. There is no second
  listener.
- TLS 1.2 and 1.3 with rustls's safe defaults and the ring provider, in all
  three products. Server and Matrix offer `h2` and `http/1.1`, as the
  platform listener does (`platform_tls.rs:55`). Lens offers `http/1.1`
  only, matching its build.
- The certificate authenticates the listener. It does not authenticate the
  caller. Service tokens, operator tokens and management tokens stay the
  authentication, and 1.6.0 adds no mutual TLS.
- The names follow the existing `_FILE` pattern (`MUNARIUM_STATIC_TOKEN_FILE`,
  `LENS_SERVICE_BEARER_FILE`) and the `enabled`/`disabled` values of
  `MUNARIUM_MCP`.

**Server's platform profile is unchanged.** With
`MUNARIUM_AUTHORITY_PROFILE=platform-v1` the listeners stay on the
profile's mutual TLS and its own files. `MUNARIUM_TLS=disabled` together
with that profile is a startup error, and the two certificate settings are
not read.

**The ops listeners are a stated boundary.** Server's port 9090 and
Matrix's 9190 serve `/healthz`, `/readyz` and `/metrics` without
authentication and carry no credential and no tenant data
(`ops.rs:61-63`). They stay plaintext in 1.6.0 so that probes and scrapers
need no trust configuration (settled as [Q19](work-breakdown.md#open-questions)).
Probes aimed at the REST port (`server/deploy/helm/munarium/templates/deployment.yaml:69-71`,
`matrix:deploy/helm/munarium-matrix/templates/deployment.yaml:91-93`) gain
`scheme: HTTPS` when TLS is enabled.

### Outbound calls and trust

A product's outbound rule is separate from its listener, because the two
ends of a connection are configured in different containers. A deployment
may run an HTTPS Server in front of a plaintext Matrix, or the reverse.

| Product | Setting | Default | Meaning |
|---|---|---|---|
| Server | `MUNARIUM_OUTBOUND_TLS` | `required` | `required`: every target below must be `https://`. `optional`: an `http://` target is accepted as written. |
| Server | `MUNARIUM_CA_BUNDLE_FILE` | unset | A PEM file of extra trust anchors |
| Matrix | `MUNARIUM_MATRIX_OUTBOUND_TLS` | `required` | The same, for Matrix's calls to Server and to the operator issuer |
| Matrix | `MUNARIUM_MATRIX_CA_BUNDLE_FILE` | unset | A PEM file of extra trust anchors |

Lens makes no outbound call and has neither setting.

**Server does need its own setting to accept `http://` targets.** The
listener's opt-out is in Matrix's or Lens's configuration, where Server
cannot see it. Without a setting of its own, Server would either refuse a
deliberately plaintext peer or follow whatever scheme a URL happens to
carry, and a mistyped `http://` would then send a service token and an
operator token in the clear without anyone having decided that. Matrix
needs the same setting for the same reason, because it calls Server.

What the outbound rule covers in Server:

- `MUNARIUM_MATRIX_BASE_URL` and `MUNARIUM_MATRIX_CONTROL_URL`: the data
  plane (execute, registry, verify) and the management client;
- every `openai-compatible` endpoint: inference calls, the probe and the
  live check. Server cannot tell Lens from another endpoint of that kind,
  and a credential travels on each call;
- the console's operator issuer: discovery and key fetch.

Other provider kinds, object stores and Document Intelligence are not
changed by 1.6.0 (settled as [Q21](work-breakdown.md#open-questions)).

Rules:

- **Checked when configuration is read, and again when a call is made.**
  With `required`, an `http://` value in an environment setting is a
  startup error (exit status 2) that names the setting and the opt-out. An
  `http://` endpoint in a provider configuration is refused by
  `POST /v1/providers` with an invalid-input problem. A configuration
  stored before the upgrade cannot fail startup, since it is a tenant row,
  so each call to it is refused before any connection is made, and it is a
  "needs attention" item that names the endpoint.
- **`optional` relaxes the scheme and nothing else.** An `https://` target
  is still verified in full. There is no skip-verification mode and no
  loopback exception.
- **No downgrade.** With `required` the client is HTTPS-only, so a redirect
  to `http://` is an error. The clients that carry a credential already
  refuse redirects (`openai_compatible.rs:346-347`).
- **What is verified.** The certificate chain, to a trust anchor, and the
  host name in the URL against the certificate's subject alternative
  names. Both are what rustls does when nothing turns them off, and nothing
  does. A source test in each repository fails if a
  `danger_accept_invalid_*` call appears.
- **Trust anchors.** The built-in public roots plus the bundle. Today the
  built-in roots are the compiled-in set, not the operating system's store
  ([above](#what-the-code-does-today)); 1.6.0 keeps that baseline so that
  public endpoints behave as before (settled as [Q18](work-breakdown.md#open-questions)).
  A bundle that is set but missing, unreadable or empty is a startup error.
- **One bundle per product, not one per peer.** A trust anchor says which
  authorities this deployment accepts; the host name check is what ties a
  connection to its peer. One corporate root or one generated CA usually
  signs Matrix, Lens and Server alike, so a second setting would hold the
  same file. A deployment with two authorities concatenates them.
- **One builder.** Server gains one outbound client builder, in
  `munarium-providers` so that the provider crate and the server crate both
  reach it. It adds the bundle, sets HTTPS-only from the outbound setting,
  and is the only place a Matrix, inference or issuer client is built. The
  four clients listed above move to it.

Matrix's rule covers `MUNARIUM_MATRIX_SERVER_URL` and the operator
issuer's discovery and key URLs. Its connections to data sources and
document sources keep each adapter's own transport settings.

### Certificates: generated by default, replaceable

**Mechanism: a subcommand of the Server binary.**

```console
munarium-server tls-init --out <directory> [--name <service>]... [--san <name>]... [--days <n>]
```

It writes `ca.crt`, and `<service>.crt` and `<service>.key` for each
service. The default services are `server`, `matrix` and `lens`. Each
leaf's subject alternative names are its service name, `localhost`,
`127.0.0.1` and `::1`, plus any `--san` given, so the set covers the
Compose service names and a browser or SDK on the host. Keys are ECDSA
P-256. The CA's private key is generated in memory and never written, so
the set cannot be extended later; a new set is generated instead. The
command refuses to overwrite an existing file, prints each certificate's
expiry date, and runs before the rest of the configuration is read, so it
needs no other setting.

Why a subcommand and not a script or an `openssl` sequence:

- The Server image is the one thing every deployment already has. The
  images are distroless and have no shell (`server/Dockerfile:55`), a
  Windows host has no `openssl`, and a script would add an interpreter and
  a cryptography package as prerequisites.
- One `docker run`, or one Compose service that runs once, works the same
  on Docker Desktop for Windows and macOS and on Linux.
- The cost is one pure-Rust dependency, `rcgen` on the ring backend, used
  by this subcommand and by tests. Its licence and provenance are recorded
  in the notices, and the implementer confirms that its feature set keeps
  `aws-lc-rs` and OpenSSL out of the graph.

Lens cannot host the command: it refuses every argument
(`lens:src/main.rs:6-8`).

In Compose, a one-shot `tls-init` service writes to a volume that the three
services mount read-only. Each service gets its own leaf and key, and
`ca.crt` is the bundle for Server, Matrix, `mxctl`, `mmctl` and the SDKs.
The Server and Lens images run as the same unprivileged user
(`server/Dockerfile:66`, `lens:Dockerfile:69`). S-23 confirms in the
Compose stack that each image can read its files and that no key is
readable by anyone else.

**Replacing the generated set with corporate certificates** changes files,
not code or setting names:

1. Put each service's certificate chain and key where its two settings
   point.
2. Point `MUNARIUM_CA_BUNDLE_FILE` and `MUNARIUM_MATRIX_CA_BUNDLE_FILE` at
   the corporate root, or unset them if that root is already a public one.
3. Restart.

The certificate's names must include the host name each caller uses in its
URL. A certificate for a different name fails the host name check, by
design.

**Never committed.** Certificates and keys are not tracked. Each
repository's `.gitignore` gains the generated directory with a comment that
says why. Every test that needs a certificate generates one for that run,
in a temporary directory.

### Rotation

All three products read their configuration once at startup
([settings](settings.md#the-model)), and that includes these files.
Rotating a certificate, a key or a bundle is replacing the file and
restarting the container. There is no reload signal and no file watch in
1.6.0. To change the authority without an outage, add the new CA to the
bundles and restart the callers first, then replace the leaves and restart
the listeners, then remove the old CA.

Expiry is not monitored by the console in 1.6.0. `tls-init` prints the
dates, the guide tells the deployer to record them, and an expired
certificate shows on the console as the "certificate expired" reason below.

### Failure behaviour

A TLS failure is never retried over plaintext. On a console page it is the
[unreachable](pages.md#states) state with a reason, taken from the rustls
error and not from the peer's text:

| Cause | Reason shown | Example |
|---|---|---|
| No path to a trust anchor | certificate not trusted | "Matrix is unreachable: certificate not trusted. Check `MUNARIUM_CA_BUNDLE_FILE`." |
| Name not in the certificate | certificate name mismatch | The reason, the host name used, and the note that the certificate must list it |
| Outside its validity dates | certificate expired, or not yet valid | The reason and the host |
| Any other handshake failure, including a plaintext peer behind an `https://` URL | TLS handshake failed | The reason and the host |
| An `http://` target while `MUNARIUM_OUTBOUND_TLS=required` | plaintext refused | Names the setting. No connection is attempted. |

The same reasons are used by the management client, the live check, the
probe result and the recorded reason of an inference attempt, and they
feed the "needs attention" items for Matrix and for inference endpoints.
The data plane reports a TLS failure as it reports any transport failure,
and it counts towards the breaker. Logs carry the reason and the host, and
never a certificate's contents or a key.

### The console over HTTPS and over plain HTTP

Server has one REST listener and `MUNARIUM_TLS` decides how the console is
served. What browsers see is stated by configuration, in one new setting:

- `MUNARIUM_CONSOLE_PUBLIC_URL`: the origin at which browsers reach the
  console, for example `https://console.example`. It is a scheme, a host
  and an optional port, with no path, query or credentials. It is optional.

Server decides from these two settings and from nothing else. It reads no
`X-Forwarded-Proto`, `Forwarded`, `X-Forwarded-Ssl` or similar header for
this or any other decision, in keeping with the rule that identity never
comes from a forwarded header. A deployment that terminates TLS at a load
balancer says so in configuration, and a request cannot say it instead.

| | Listener serves TLS | Plaintext listener, public URL `https://` | Plaintext listener, no public URL or `http://` |
|---|---|---|---|
| Meaning | Server terminates TLS | TLS terminated upstream: a load balancer, ingress or proxy serves HTTPS and forwards plain HTTP | No TLS on the browser's path that Server knows of |
| Session cookie | Always `Secure`, with the `__Host-` name (`console_sessions.rs:55,198-199`) | Always `Secure`, with the `__Host-` name | As configured by `MUNARIUM_CONSOLE_COOKIE_SECURE`, default not `Secure`, as in 1.5 |
| HSTS | `Strict-Transport-Security: max-age=31536000` on every console response | The same | Never sent |
| Redirects and sign-in links | Relative, or built from the public URL when it is set | Built from the public URL, so always `https://` | Relative |
| Banner | None | On every page: "TLS terminated upstream. Browsers reach this console over HTTPS at *public URL*; the connection from the load balancer to Server is plain HTTP (`MUNARIUM_TLS=disabled`)." | On every page, sign-in included: "This console is served without TLS (`MUNARIUM_TLS=disabled`). Anything between your browser and Server can read this session." |
| Needs attention | — | An item worded the same way as the banner | An item, linking the settings page |

Details:

- With a TLS listener or an `https://` public URL,
  `MUNARIUM_CONSOLE_COOKIE_SECURE=false` is overridden with a startup
  warning. The setting still decides the third column.
- A TLS listener with an `http://` public URL is a startup error: the two
  settings contradict each other.
- With an `https://` public URL on a plaintext listener, a browser that
  reaches Server directly over plain HTTP gets the pages but cannot keep a
  session, because it will not return a `Secure` cookie. That is the
  intended result. Scripts that send a bearer token are unaffected.
- HSTS is left off when the public URL's host, or without a public URL the
  request's `Host`, is `localhost` or an address literal. A browser
  applies HSTS to a host name on every port, so sending it for `localhost`
  would break an operator's other local services. This can only remove
  the header.
- Moving to the `Secure` cookie changes the cookie's name, so operators
  sign in again after the upgrade. The upgrade guide says so.

### Visibility of a plaintext opt-out

Every opt-out is visible in four places:

1. **A startup warning** in the product that has it, at warn level, naming
   the setting: once for a plaintext listener and once for optional
   outbound TLS.
2. **The settings pages**: the Server rows directly, the Matrix rows
   through `GET /v1/config/effective`, and for each inference endpoint the
   scheme of its address.
3. **"Needs attention"** on the overview: one item each for Server's
   listener, Server's outbound setting together with the `http://` targets
   in use, Matrix's listener, Matrix's outbound setting, and each inference
   endpoint reached over `http://`.
4. **The Matrix pages**, when the Matrix address is `http://` and the
   operator signed in through the proxy: "Your sign-in token is forwarded
   to Matrix without TLS." The notice is beside the shared-token notice,
   and on every action review.

### Proxy and ingress

The sign-on proxy, the load balancer or the ingress is one more caller of
Server's listener. Both paths are supported and the deployment guide
documents both, in this order. Many enterprises forbid plaintext behind
the load balancer, so the guide leads with HTTPS end to end and presents
the second path as the exception a deployment opts into explicitly.

**Path 1: HTTPS end to end. The default and the recommended deployment.**
Every container serves TLS. The load balancer, ingress or proxy
re-encrypts: its upstream is `https://` and it verifies Server's
certificate against the CA, normally the corporate one. Where it also
fronts Matrix or Lens, it does the same for each.

- **oauth2-proxy.** Its documentation (7.15) lists no option that names a
  CA for an upstream. `--provider-ca-file` is for connections to the
  identity provider only. The one upstream TLS option is
  `--ssl-upstream-insecure-skip-verify` (`insecureSkipTLSVerify` in the
  alpha configuration), which this plan does not use and the guide warns
  against. The upstream is therefore verified against the proxy process's
  system trust store, so the CA goes there: mounted into the container's
  certificate directory, or added in a derived image. The documentation
  does not state this route, so [X-01](work-breakdown.md#x-01-identity-chain-prototype)
  proves it against a generated CA, and proves that an untrusted upstream
  is refused, before the guide prescribes it. If it cannot be made to work,
  the guide offers a certificate from an authority the proxy already
  trusts, or path 2. It never offers skipped verification.
- **Kubernetes ingress (ingress-nginx).** The backend protocol annotation
  set to `HTTPS` (and `GRPCS` for the gRPC service), a secret holding
  `ca.crt` named by `nginx.ingress.kubernetes.io/proxy-ssl-secret`,
  `proxy-ssl-verify: "on"` (its default is off, which would encrypt without
  verifying), and `proxy-ssl-name` set to a name in Server's certificate.
  The implementer confirms each annotation against the controller version
  the guide names, including whether the secret also needs a client
  certificate. Other controllers get one sentence each: re-encrypt, and
  verify the backend against the CA.
- The URL the proxy uses must carry a host name that the certificate lists.

**Path 2: HTTPS at a load balancer, plain HTTP behind it. The explicitly
opted-in exception.** It is a supported deployment, confirmed by the
maintainer, and the guide gives it its own section after the end-to-end
one. A load balancer, ingress or sign-on proxy serves HTTPS to browsers
and clients and forwards plain HTTP inside the cluster or host. Nothing
about it is implicit: each plaintext container says so in its own
configuration. The settings, per container:

| Container | Settings |
|---|---|
| Server | `MUNARIUM_TLS=disabled`; `MUNARIUM_CONSOLE_PUBLIC_URL=https://<the console's public host>`; `MUNARIUM_OUTBOUND_TLS=optional` if Matrix or an inference endpoint is plaintext too |
| Matrix | `MUNARIUM_MATRIX_TLS=disabled` if it is plaintext; `MUNARIUM_MATRIX_OUTBOUND_TLS=optional`, because its address for Server is `http://` |
| Lens | `LENS_TLS=disabled` if it is plaintext |
| Load balancer, ingress or proxy | An HTTPS listener with the public certificate; a plain HTTP upstream to Server; HTTP/2 to the gRPC port if gRPC is exposed |

With the public URL set, Server issues `Secure` cookies, sends HSTS, and
builds redirects and sign-in links with `https://`, so the console behaves
for a browser as it does when Server terminates TLS. The banner and the
"needs attention" item read "TLS terminated upstream", and each service's
opt-out still shows on the settings page. The guide says what the pattern
means: the hop from the load balancer to Server carries the session cookie
and, with proxy sign-on, the operator's ID token in the clear, so it
belongs on a network the deployment trusts. Each of Matrix and Lens may
instead keep TLS in this pattern; the settings are independent.

## Security

### Threat model

| Threat | Why it matters here | Control | Test |
|---|---|---|---|
| **Proxy header spoofing.** A caller reaches Server or Matrix without the proxy and sends `X-Forwarded-User` or similar. | The console grants `mgmt` actions. | Neither product reads plain identity headers. Identity comes only from a signed token verified against the issuer's keys with exact issuer and audience. | Negative tests in both products for each common header, alone and with a session-less request. |
| **Stolen ID token replayed to Server directly.** | An ID token passes through the browser. | Short expiry, audience check, and the session is bound to issuer and subject. The proxy-to-Server hop is HTTPS by default. Network policy should admit only the proxy; the guide says so. This is a residual risk and is documented. | Expired, wrong-audience and wrong-issuer tests. |
| **Stolen ID token replayed to Matrix.** | Matrix now accepts operator tokens. | Matrix requires a valid service token as well. | Operator token without a service token is 401. |
| **CSRF.** | More state-changing forms. | Unchanged controls: `SameSite=Strict`, the synchronizer token bound to the session (`dashboard/mod.rs:921-941`), and review plans bound to operator, tenant, action, target and revision (`mod.rs:970-988`). Every new POST uses them. | The harness posts every action without a token, with another session's token, and with a stale plan. |
| **Cross-tenant read through the Matrix pages.** | Server relays another service's data. | The tenant comes from Matrix's own resolution, not from a parameter. Server compares `whoami.tenant` with the session tenant and renders nothing on a mismatch. No tenant data is cached. | Two-tenant fixture: operator A requests B's source, asset and job ids and gets 404. |
| **Cross-tenant read through the inference pages.** | Lens is shared by tenants. | Pages read only the session tenant's configurations, bindings and attempts. `/readyz` and `/v1/models` carry no tenant data. | Two-tenant fixture as above. |
| **Server-side request forgery.** | The live check and the management client make outbound calls. | Targets come only from stored configuration and environment, never from a form field. No redirects. Response caps. | A redirecting stub endpoint is not followed. |
| **Server compromise.** | Server fronts three products. | Server holds no Matrix write credential and no signing key. It can replay tokens only of operators active during the compromise, until expiry, and only with their roles. The service token is `ro` in a proxy-only deployment. Lens credentials are references, resolved at call time. | Reviewed by design; the service-token role is checked by a Matrix test that an `ro` service token alone cannot write. |
| **Injection through relayed content.** | Matrix YAML, refusal messages and source names are rendered by Server. | Everything passes `charts::esc` (`charts.rs:28`), which also makes hidden and bidirectional characters visible. The Content-Security-Policy stays script-free. | The harness feeds markup and bidi characters through each relayed field. |
| **Secrets on pages.** | Settings pages show configuration. | Secrets render as present or absent. The typed `rw` token field is `type=password`, `autocomplete=off`, never echoed, and excluded from logs and action records. | A test asserts no configured secret value appears in any page or action row. |
| **Interception between products.** Someone on the network reads or alters traffic between Server and Matrix, or Server and an inference endpoint. | Service tokens, operator ID tokens, typed `rw` tokens, endpoint credentials, evidence and document text travel on these calls. | HTTPS by default on every listener and every call ([transport security](#transport-security)). No fallback: a TLS failure is an error, and with `required` the client refuses `http://` targets and redirects to them. | In each product: a listener started with TLS answers no plaintext request. Server: an `http://` Matrix URL is a startup error, an `http://` endpoint is refused on apply and on call, and a stub that redirects `https` to `http` is not followed. An integration test fails Matrix's and Lens's certificates in turn and asserts that Server makes no plaintext attempt. |
| **Certificate substitution.** An attacker, or a wrong service, answers with a certificate of its own. | A caller that does not verify sends its credentials to whoever answers. | The chain is verified to the built-in roots plus the configured bundle, and the host name against the certificate. There is no skip-verification setting in any product. | A certificate from an unlisted CA is refused; a certificate for another host name is refused; an expired certificate is refused. Each surfaces its own reason on the page. A source test in each repository fails on any `danger_accept_invalid_*` call. |
| **The deployment opted into plaintext.** | An operator decides to run without TLS inside one cluster or host, or behind a load balancer that terminates it. The risk is that it happens by accident, or is forgotten. | Plaintext needs an explicit setting in each container that uses it: the listener's own, and the caller's own. Each one produces a startup warning, a settings-page row, a "needs attention" item and, on the console itself, a banner on every page. Where TLS is terminated upstream, the configured public URL keeps cookies `Secure` and HSTS on. | No plaintext without the setting: in each product, no certificate and no opt-out is a startup error; an unknown value is a startup error; `disabled` together with certificate settings is a startup error. With the setting and no public URL: the warning is logged, the banner is on every page in the harness, no `Secure` attribute and no HSTS header is sent, and each "needs attention" item appears. With the setting and an `https://` public URL: a plaintext listener issues `Secure` cookies and HSTS, and the banner reads "TLS terminated upstream". |
| **Spoofed `X-Forwarded-Proto`.** A caller, or a misconfigured proxy, claims the request arrived over HTTPS, or over HTTP. | If Server believed it, a plaintext console could lose its banner, or a cookie's `Secure` flag could be chosen by the caller. | Server reads no forwarded header. Cookie attributes, HSTS, redirects and the banner come only from `MUNARIUM_TLS` and `MUNARIUM_CONSOLE_PUBLIC_URL`. Matrix's one reader of the header is deleted with its console. | On a plaintext listener with no public URL, a request with `X-Forwarded-Proto: https`, `Forwarded: proto=https` and `X-Forwarded-Ssl: on` still gets the "served without TLS" banner, no HSTS and the configured cookie. With an `https://` public URL, `X-Forwarded-Proto: http` does not remove `Secure` or HSTS. On a TLS listener it changes nothing. A source test fails if console or session code reads a forwarded-scheme header. |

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
- S-06 records sign-in, sign-out and sign-in refusals under the verified
  tenant, with product `server`. A refusal before tenant verification
  produces a redacted structured log and increments
  `munarium_console_signin_refused_total{reason}`. It creates no tenant
  audit row.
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
- Private keys are files that only their own process reads. A setting that
  holds a file path is shown as the path and whether the file is present,
  never its contents ([settings](settings.md#transport-security)).
- Test issuers, keys, certificates and tokens are generated per test run.
  Live qualification secrets stay in ignored local files.

### Tenant isolation

A console session has exactly one tenant. Every Server read is scoped by
it. Every Matrix call is scoped by Matrix from the credential, and Server
cross-checks. Every inference read is scoped by it. Settings pages show
process configuration, which is not tenant data, and stored records only for
the session's tenant.
