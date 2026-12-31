<!-- SPDX-License-Identifier: Apache-2.0 -->
# Unified console 1.6.0: page specifications

Part of the [unified console plan](README.md). Path conventions are in its
[sources](README.md#sources) section. In this page, console paths omit
`server/src/munarium-server/src/`, and `matrix:` routes are Matrix
management routes called through the
[management client](integration.md#the-matrix-management-client).

## Shared rules

These apply to every page. A page specification lists only what is specific
to it.

### Rendering posture

The console stays server-rendered HTML built in Rust with zero JavaScript,
one inline stylesheet (`charts::STYLE`, `charts.rs:69-207`) and inline SVG
charts. No change to that posture is proposed. Each thing that might seem to
need a script has a script-free form, all already proven in one of the two
consoles:

| Need | Script-free form |
|---|---|
| Editing a contract draft | A `<textarea>` posted to the server, as Matrix's author page does. Line numbers are rendered in the read-only validation view beside each finding. |
| Downloading an export | A response with `Content-Disposition: attachment` |
| Watching a job | `<meta http-equiv="refresh">` chosen by a `?refresh=N` link, counted as passive so it does not extend the session (`console_sessions.rs:597`) |
| Confirming an action | A review page and a typed value |
| Collapsing detail | `<details>` |

### Page chrome

Every page has, in order: the two-level navigation, the title, a one-line
purpose, documentation links, and a context line with tenant, operator,
role, instance, store and read time. When Server's listener is plaintext
(`MUNARIUM_TLS=disabled`), every page, the login page included, starts
with the banner specified in
[the console over HTTPS and over plain HTTP](integration.md#the-console-over-https-and-over-plain-http):
"served without TLS", or "TLS terminated upstream" when
`MUNARIUM_CONSOLE_PUBLIC_URL` is an `https://` origin. The banner comes
from Server's own configuration and from no request header. Matrix and inference pages add the
remote service's version and when it last answered. In
[shared-credential mode](integration.md#shared-credential-mode) Matrix
pages add the shared-token notice. When the Matrix address is `http://`
and the operator signed in through the proxy, Matrix pages and action
reviews add "Your sign-in token is forwarded to Matrix without TLS." Every
page links at least one existing
document, which `docs_coverage` enforces
(`docs_coverage.rs:224`).

### States

A panel is in exactly one state. The words and tones are fixed, so that the
same condition reads the same on every page.

| State | Meaning | Rendering |
|---|---|---|
| ok | Data read | The data |
| empty | Read succeeded, nothing to show | Neutral text that says what would appear here and what creates it. Never the bare word "none". |
| not configured | The feature is off or its setting is unset | Grey. Names the setting and links the guide. Not an error. |
| not supported | The remote service lacks the capability | Grey. Names the version. |
| unreachable | No answer in time, or the TLS handshake failed | Amber. Host, time of last good answer, a reload link. A TLS failure adds its [reason](integration.md#failure-behaviour), for example "unreachable: certificate not trusted". |
| refused | The service answered with a refusal | Red outline. The code, the service's message, who it saw, the request id. |
| error | The read failed in Server or the service reported a fault | Red. A short message and the request id. No store or type text. |
| stale sign-in | The operator token expired (proxy mode) | Amber. A link that reloads through the proxy. |

"Drifted" is used for one thing only: an asset applied in place and not
since applied from git. A version difference is "version mismatch". An
unset peer is "not configured".

### Roles

Every page needs a console session with role `mgmt` or `view`. `view` sees
every page and no action form. Each action also needs whatever its
product-side check needs; the [action catalogue](#action-catalogue) lists
them. An operator whose Matrix roles lack `rw` sees Matrix action buttons
replaced by "your Matrix role does not include rw", from `whoami`.

### Action tiers

| Tier | Used for | Flow |
|---|---|---|
| A | Reads that happen to be POSTs, and checks that change nothing durable | One CSRF-protected POST. The result page shows the outcome. |
| B | Starting work that is safe to repeat | GET review page showing exactly what will be sent, then a CSRF-protected confirm POST bound to a review plan (`action_plan`, `dashboard/mod.rs:970`). No typing. |
| C | Changing authority, served state or history | Tier B plus a typed target (`plan_ok`, `mod.rs:988`), the conditional write the existing revocations use, and, where the service requires it, a decision id and a reason. A mismatch is 422; a stale plan is 409. |

Every action, in every tier, writes a
[console action row](integration.md#audit) before and after. In
shared-credential mode, tier B and C Matrix reviews also ask for the Matrix
`rw` token for that one action.

Every action result page ends with the "complete result" panel the console
already uses: the equivalent API request and the CLI command (`mmctl` or
`mxctl`).

### Phone width

At 390 px wide:

- The navigation wraps, as today.
- Tiles reflow to two columns, as today.
- Tables with more than four columns become stacked records: one block per
  row, each cell labelled with its column name. This is CSS only, from a
  `data-label` attribute, under a `max-width: 640px` rule.
- Charts keep axis text at a fixed pixel size and drop intermediate tick
  labels. Each chart keeps its "table view".
- YAML and diff blocks scroll horizontally inside their own box; the page
  does not.
- Forms are one column. Buttons are at least 44 px high.

Each page's specification says only where it differs.

### Timestamps

One format everywhere: `YYYY-MM-DD HH:MM:SS UTC`, with the full stored value
in a `title` attribute.

## Action catalogue

Server role is the console role. "Matrix role" is evaluated by Matrix
against the operator's mapped roles (proxy sign-on) or the typed token
(shared-credential mode).

| Action key | Page | Tier | Server role | Product-side check | Typed value | Product-side record |
|---|---|---|---|---|---|---|
| `token.issue` | Tokens | B (new review) | mgmt | `op_issue_token` | — | `access_tokens.issued_by` = operator |
| `token.revoke` | Tokens | C | mgmt | `op_revoke_token_if_unrevoked` | jti | `access_tokens.revoked_at` |
| `console-session.revoke` | Console sessions | C | mgmt | tenant match | session id | `console_sessions.revoked_at` |
| `run.step.approve` | Run | C | mgmt | `rw` token typed, `op_approve_step` | run id | run step; ledger events |
| `collection.index.activate` | Collection | C | mgmt | the check on `POST /v1/collections/{id}/activate-index` | collection id | index version history |
| `inference.check` | Inference endpoint | A | mgmt | mgmt | — | none (not stored) |
| `inference.probe` | Inference endpoint | B | mgmt | mgmt; spends budget | — | `inference_probes.probed_by` |
| `inference.enroll` | Collection, bindings | C | mgmt | mgmt; `expected_revision` | collection id | binding history `actor` |
| `inference.rollback` | Collection, bindings | C | mgmt | mgmt; `expected_revision` | collection id | binding history `actor` |
| `matrix.source.probe` | Matrix source | A | mgmt | Matrix `rw` | — | journal `probe` |
| `matrix.source.introspect` | Matrix source, author | A | mgmt | Matrix `rw` | — | journal `introspect` |
| `matrix.source.sync` | Matrix source | B | mgmt | Matrix `rw` | — | journal `schedule_sync`; job |
| `matrix.docsource.sync` | Matrix document source | B | mgmt | Matrix `rw` | — | journal; job |
| `matrix.querydoc.run` | Matrix document sources, Query documents | B | mgmt | Matrix `rw` | — | journal; job |
| `matrix.docsource.reset-pass` | Matrix document source | C | mgmt | Matrix `mgmt` | source name | journal |
| `matrix.denial.acknowledge` | Matrix document sources | C | mgmt | Matrix `mgmt` | denial id | journal |
| `matrix.verify` | Matrix verification | B | mgmt | Matrix `rw` | — | journal `verify` |
| `matrix.mapping.run` | Matrix mapping | B | mgmt | Matrix `rw` | — | journal `schedule_reconcile`; job |
| `matrix.mapping.promote` | Matrix mapping | C | mgmt | Matrix `rw`; decision id | mapping name | journal `promote` |
| `matrix.mapping.demote` | Matrix mapping | C | mgmt | Matrix `rw`; decision id | mapping name | journal `demote` |
| `matrix.mapping.rollback` | Matrix mapping | C | mgmt | Matrix `rw`; decision id | mapping name | journal `rollback` |
| `matrix.asset.validate` | Matrix author | A | mgmt | any Matrix role | — | none |
| `matrix.asset.export` | Matrix author | A | mgmt | none (no Matrix call beyond validate) | — | none |
| `matrix.asset.apply` | Matrix author | C | mgmt | Matrix `rw`; decision id | asset `name@version` | journal `apply`, drift flag |

Every row also writes the Server console action record.

## Sign-in pages

### Login

- **Route.** `GET` and `POST /admin/login` (`dashboard/mod.rs:1024,1042`).
- **Purpose.** Sign in, or explain why sign-in did not happen.
- **Token mode.** One field, "management token", and a help panel: what the
  token is, the `token:tenant:mgmt` form, where it is configured, and a link
  to the setup guide. If bootstrap is enabled and unconsumed, a line says a
  first-run token was printed to the startup log.
- **Proxy mode.** No field by default. A request arriving with a valid
  operator token never sees this page. The page appears for: no token
  ("sign in through your organization's sign-in page", with the configured
  link), token invalid or expired, and identity not mapped ("you are signed
  in as *display name*, but this console has no access rule for you"). With
  `?token=1` and break-glass enabled it shows the token field under a
  "break-glass" heading.
- **States.** Wrong token: "invalid token". Non-`mgmt` token: "not a
  management (mgmt) token", the clearer wording from the Matrix console.
  Sessions unavailable or fleet mode unreadable: the existing fail-closed
  message.
- **Audit.** Sign-in and refusals with a verified tenant are console action
  rows. Earlier refusals go to a redacted log and counter. See
  [audit](integration.md#audit).
- **Phone.** One column.

## Overview group

### Review queue

- **Routes** are `GET /admin/reviews` and `GET /admin/reviews/{id}`.
  The list uses the same filters, cursor and current access checks as
  the [review API](../../api/rest.md#review-queue).
- **Actions** use `POST /admin/reviews/{id}` for preview and tier C
  confirmation. The operator types the item ID. A changed plan or head
  requires another preview. View-only sessions have no action form.
- **Audit** uses `review.change` and the validated item ID. The review
  history stores the action and reason. The console audit omits the reason.

### Overview

- **Route.** `GET /admin` (`dashboard/monitoring.rs:252`).
- **Purpose.** Is everything working, across the three products?
- **Data.**
  - Needs attention: the first five items, with a count and a link to the
    full page.
  - Product strip: one tile each for Server (version, store readiness, live
    replicas), Matrix (version, lockstep, queued and failed jobs, refusals
    in 24 h) and inference (endpoints, how many ready, attempts and
    failures in 24 h). Server reads as today. Matrix reads `/version`,
    `matrix:/v1/reports/queues` and `/v1/reports/refusals`. Inference reads
    `op_list_providers`, the cached live check and `inference_attempts`.
  - Control-plane and traffic tiles and the two charts, as in 1.5.3
    (`op_control_plane_counts`, `op_timeseries`, `op_sessions_report`).
- **Actions.** None.
- **States.** Each product tile has its own state and a 2 s budget. Matrix
  not configured is a grey tile that names `MUNARIUM_MATRIX_BASE_URL`.
  Inference with no endpoint is a grey tile. The empty-deployment landing
  (`monitoring.rs:59-77`) stays.
- **Changes from 1.5.3.** Single-point charts draw; the error-rate tile
  links to the audit trail filtered to failing statuses.
- **Phone.** Product strip stacks; charts as in the shared rules.

### Needs attention

- **Route.** `GET /admin/attention` (new).
- **Purpose.** Every condition an operator should act on, across products,
  each with a link to where to act.
- **Data.** The existing checks (`attention_checks`,
  `monitoring.rs:169-241`) plus the new ones:

  | Item | Source |
  |---|---|
  | Runs awaiting approval; blocking findings in 24 h; datastore scopes this replica cannot serve; provider credentials missing; failed build jobs; lapsed build attempts; unresolved command receipts | Existing checks |
  | Token revocation recorded but not enforced | `MUNARIUM_TOKEN_REVOCATION_CHECK` (`config.rs:355`) |
  | Collections with no active index version | `op_collection_ops` |
  | Auth disabled on a non-loopback listener | `config.rs:282,368` |
  | Server's listener serves plain HTTP (`MUNARIUM_TLS=disabled`), worded "TLS terminated upstream" when the public URL is `https://` | Server configuration |
  | Server accepts `http://` targets (`MUNARIUM_OUTBOUND_TLS=optional`), with the targets in use | Server configuration |
  | Matrix's listener serves plain HTTP, or Matrix accepts `http://` targets | the scheme of the Matrix address; `matrix:/v1/config/effective` |
  | An inference endpoint is reached over `http://` | the stored configuration |
  | A stored inference endpoint is refused because it is `http://` | the stored configuration and `MUNARIUM_OUTBOUND_TLS` |
  | Matrix or an inference endpoint fails its TLS handshake (not trusted, name mismatch, expired) | management client; live check |
  | Bootstrap token still in use | bootstrap record |
  | Matrix configured but unreachable, or its breaker open | management client; `matrix_breaker` |
  | Matrix version or contract mismatch | `/version` |
  | Matrix jobs failed or refused in 24 h; oldest queued job older than 15 min | `matrix:/v1/jobs`, `/v1/reports/queues` |
  | Matrix assets drifted from git | `matrix:/v1/reports/drift` |
  | Unacknowledged document denials | `matrix:/v1/document-denials` |
  | Operator mapping differs between Server and Matrix | `whoami` |
  | Inference endpoint not ready, unreachable or refusing the credential | live check |
  | Inference endpoint serving a model or dimension that differs from its configuration | live check |
  | Probe missing or no longer valid for an endpoint with enrolled collections | `inference_probes` |
  | Fallbacks in the last hour | `inference_stage_events` |

- **Actions.** None.
- **States.** A check that cannot be read shows "unavailable" for that
  item and is never counted as clear, as today.
- **Phone.** A list; no table.

## Traffic group

### Traffic, endpoints, usage

- **Routes.** `/admin/traffic`, `/admin/endpoints`, `/admin/usage`
  (`monitoring.rs:424,515,586`).
- **Data.** `op_timeseries`, `op_endpoints`, `op_usage`.
- **Changes.**
  - Traffic: single-point charts draw.
  - Endpoints: rows group by route template, such as
    `POST /v1/sessions/{id}/turns`. Today `interactions.method` holds the
    literal path (`middleware.rs:346,409`) while the template is available
    (`middleware.rs:138`). A new nullable `route_template` column is written
    for new rows, and `op_endpoints` groups by it, falling back to `method`
    for old rows. The stored `method` value does not change, so the audit
    trail keeps its meaning.
  - Usage: the counts are labelled "interactions" and "turns".
- **Actions.** None. **States.** Empty windows say "no requests in this
  window".
- **Phone.** Endpoints becomes stacked records.

## Retrieval group

### Collections

- **Route.** `GET /admin/collections` (`dashboard/inventory.rs:328`).
- **Data.** `op_list_collections`, `op_collection_ops`,
  `op_recent_bulk_uploads`.
- **Changes.** Six columns instead of twelve: collection, status, active
  index, documents, last ingest, inference. The rest move to the detail
  page. Ids do not break mid-token. Recent bulk uploads show files stored
  and files skipped as existing separately; today both are counted as
  "files stored" (`ingest_api.rs:1052-1080`).
- **Actions.** None. **Phone.** Stacked records.

### Collection

- **Route.** `GET /admin/collections/{id}` (`inventory.rs:412`).
- **Data.** `op_get_collection`, `op_collection_indexes`,
  `op_list_runbooks`, `op_collection_ops`, and the inference binding from
  `GET /v1/collections/{id}/inference`'s operation.
- **Actions.**
  - `collection.index.activate` on a built, inactive index version. The
    review shows the current active version, the version to activate, its
    build time and document count.
  - `inference.enroll` and `inference.rollback` when a binding exists. The
    review shows the binding, the last valid probe and the revision.
- **States.** No active index: the existing explanation, now followed by
  the action or, for `view`, the API call and `mmctl` command. No binding:
  "not bound to an inference endpoint", with the bind call shown.
- **Phone.** Index versions become stacked records.

### Tiered storage and build jobs

- **Routes.** `/admin/storage` (`dashboard/storage.rs:36`),
  `/admin/build-jobs` and `/admin/build-jobs/{job_id}`
  (`dashboard/jobs.rs:170,283`).
- **Changes.** Storage: the gaps around emphasised phrases are fixed.
  Build jobs: the empty state explains that a runbook `buildIndex` step
  builds in-process and does not appear here, and links to recent runs.
- **Actions.** None, by design, as today.

### Sessions

- **Routes.** `/admin/sessions`, `/admin/sessions/{id}`
  (`inventory.rs:555,716`).
- **Data.** `op_sessions_report`, `op_sessions_page`, `op_get_session`.
- **Changes.** The session page shows, per turn, the collections searched
  and the collections skipped with the reason. The turn response already
  carries `skipped` (`server/src/munarium-api-types/src/lib.rs:2020-2023`;
  `sessions_api.rs:784`); the page reads it from the recorded turn. The
  activity chart draws a single point.
- **Actions.** None in 1.6.0.

## Runbooks group

### Runbooks

- **Routes.** `/admin/runbooks`, `/admin/runbooks/{name}`,
  `/admin/shapes/{shape_ref}`, `/admin/chronology-rules/{name}`,
  `/admin/runs/{run_id}` and the approval routes
  (`dashboard/runbooks.rs:74-1020`).
- **Changes.** The API line shows `@` unencoded. The approval action is
  unchanged: tier C, `rw` token in the form, typed run id. It now writes a
  console action row.

## Matrix group

All Matrix pages share these rules:

- With `MUNARIUM_MATRIX_BASE_URL` unset, every page renders the not
  configured state and nothing else.
- With Matrix 1.5.x, every page renders the not supported notice
  ([discovery](integration.md#discovery-and-version-compatibility)).
- Identity is per [identity pass-through](integration.md#identity-pass-through).
- No page sends traffic to a source unless an action says so.
- Every call to Matrix is HTTPS unless Server has opted out
  ([transport security](integration.md#transport-security)). A certificate
  failure is the unreachable state with its reason, never a plaintext
  retry.

### Matrix status

- **Route.** `GET /admin/matrix` (replaces `inventory.rs:1668`).
- **Purpose.** Is Matrix healthy, and is it in step with Server?
- **Data.**
  - Version, contract version, role, uptime, lockstep and capabilities:
    `matrix:GET /version`. Readiness: `matrix:GET /readyz`.
  - Who Matrix says you are: `matrix:GET /v1/whoami`.
  - Queues by state with oldest age: `matrix:/v1/reports/queues`.
  - Activity and refusals over 24 h: `/v1/reports/activity`,
    `/v1/reports/refusals`.
  - Budget ledger: `/v1/reports/budgets`.
  - Server's side: data views in active runbooks, the data-plane breaker
    and evidence over 24 h, from `op_matrix_report` and
    `op_evidence_report` as today.
- **Actions.** None.
- **States.** Lockstep `exact` is ok. `minor_drift` and `minor_behind` are
  "version mismatch" in amber with both versions. `major_mismatch` is red.
  `unknown` with `server_configured: false` is "Matrix has no Server
  configured" in grey. Each panel fails on its own.
- **Phone.** Panels stack.

### Matrix sources

- **Routes.** `GET /admin/matrix/sources`,
  `GET /admin/matrix/sources/{name}`, and POSTs for the three actions.
- **Data.** List: `matrix:GET /v1/datasources`, joined in Server with
  `/v1/reports/checkpoints` and `/v1/reports/sync-runs` for last sync,
  checkpoint age and last outcome, and with the journal for the last probe.
  Detail: `GET /v1/datasources/{name}`, checkpoints, recent sync runs,
  recent jobs for the source, drift flag, then the applied YAML inside
  `<details>`.
- **Actions.** `matrix.source.probe` and `matrix.source.introspect` (tier
  A), `matrix.source.sync` (tier B). The three sit in one labelled action
  panel. The introspect result offers "start a contract draft from this",
  which opens the author page seeded.
- **States.** A refused sync is visible here as a refused job with its
  code; in 1.5.3 it was only in the container log.
- **Phone.** List becomes stacked records.

### Matrix document sources

- **Routes.** `GET /admin/matrix/document-sources`,
  `/admin/matrix/document-sources/{name}`, and POSTs.
- **Purpose.** The document connectors 1.5 added, which the Matrix console
  never showed.
- **Data.** `matrix:GET /v1/document-sources`, `/{name}`, `/{name}/status`,
  `/{name}/skips`, and `GET /v1/document-denials`. Query documents are a
  second table: `GET /v1/query-documents`, `/{name}/slices`.
- **Actions.** `matrix.docsource.sync` (B), `matrix.docsource.reset-pass`
  (C), `matrix.denial.acknowledge` (C), and `matrix.querydoc.run` (B).
  The query documents table offers **Review slice run** when Matrix
  advertises query-document runs. The date defaults to today in UTC.
  Confirmation sends `POST /v1/query-documents/{name}/runs` with
  `{"slice":"YYYY-MM-DD"}`. The result links to the job and slice list.
  The page also shows `mxctl query-documents run <name> --slice <YYYY-MM-DD>`.
- **Connector coverage.** The page lists whatever kinds Matrix returns. It
  does not hard-code a connector list, so it makes no claim about which
  connectors are registered.
- **Phone.** Stacked records; skips and denials paginate.

### Matrix jobs

- **Routes.** `GET /admin/matrix/jobs`, `/admin/matrix/jobs/{id}`.
- **Purpose.** What is queued, running, failed or refused, and why.
- **Data.** `matrix:GET /v1/jobs` with queue, state and source filters and
  a keyset cursor; `/v1/jobs/{id}`; `/v1/reports/sync-runs` and
  `/v1/reports/checkpoints` in a second section, which is the 1.5.3 "runs
  and checkpoints" page.
- **Actions.** None in 1.6.0. Matrix has no cancel or retry route.
- **Refresh.** A `refresh every 10 s` link, passive.
- **Phone.** Stacked records.

### Matrix journal

- **Route.** `GET /admin/matrix/journal`.
- **Data.** `matrix:GET /v1/journal` with `kind`, `source`, `asset`,
  `refusals`, `from`, `to`, `request_id` and a cursor.
- **Changes from the Matrix page.** Controls for every filter; paging; the
  shared timestamp format; `actor` shows the operator; `took` shows the
  recorded duration or is omitted when absent. A row's request id links to
  the matching console action.
- **Actions.** None. **Phone.** Stacked records.

### Matrix verification

- **Route.** `GET /admin/matrix/verification`, POST for verify.
- **Data.** `matrix:GET /v1/contracts`, `/v1/metricviews`, `/v1/dataviews`
  and `/v1/reports/verifications` for the last time and outcome of each.
- **Actions.** `matrix.verify` (B) for all three kinds. Verify lives on the
  Matrix `query` role; with split roles Server calls the base URL for it
  and the control URL for the lists.
- **States.** Never verified: "no verification on record".

### Matrix mappings

- **Routes.** `GET /admin/matrix/mappings`, `/admin/matrix/mappings/{name}`,
  POSTs.
- **Data.** `matrix:GET /v1/mappings`, `/{name}`, `/{name}/promotion`,
  `/{name}/gate-history`, and recent jobs for the mapping.
- **Actions.** `matrix.mapping.run` (B); `promote`, `demote` and
  `rollback` (C), each with a labelled decision id and reason. The
  thresholds Matrix applies are shown from its effective configuration.
- **States.** Gates empty: Matrix's own sentence, "no completed run to
  measure — run it in shadow first", and, when a run was refused, the
  refused job.

### Matrix registry

- **Routes.** `GET /admin/matrix/registry`,
  `/admin/matrix/registry/{kind}/{name}`.
- **Data.** `matrix:GET /v1/{kind}?all_versions=true` for all seven kinds
  (data sources, document sources, contracts, query documents, metric
  views, data views, mappings), `/v1/{kind}/{name}`, and
  `/v1/reports/drift`. The asset page shows the YAML with line numbers, the
  version table and a hunked diff against the previous version, computed in
  Server.
- **Actions.** None. An "edit as a draft" link opens the author page with
  the asset loaded.
- **Phone.** Hashes truncate with the full value in `title`.

### Matrix author

- **Routes.** `GET` and `POST /admin/matrix/author`,
  `POST /admin/matrix/author/export`, `GET` and `POST
  /admin/matrix/author/apply`.
- **Purpose.** The contract author loop: seed, validate, diff, then export
  to commit, or apply in place.
- **Flow.** The draft travels in the form. Server stores nothing between
  steps.
  1. **Seed.** Choose a source; Server calls introspect with
     `draft=contract` and fills the textarea. Or load an applied asset. Or
     paste.
  2. **Validate and diff.** Server calls `matrix:POST /v1/assets/validate`,
     fetches the applied version, and renders findings (each with its line)
     and a diff in hunks with three lines of context. Messages appear above
     the draft.
  3. **Export** (the default, first button). A page with the file name, the
     YAML and the `sha256` manifest line, plus a download of each.
  4. **Apply in place** (danger). Tier C: typed `name@version`, a decision
     id and a reason. The review states that this raises the drift flag
     until the asset is applied from git.
- **Kinds.** Any kind the validator accepts can be validated, diffed,
  exported and applied. Seeding produces contracts only, as today.
- **States.** Seed refused (for example the source is unavailable): the
  refused state above the empty draft. Draft larger than 256 KiB: refused
  by Server before any call.
- **Phone.** The textarea and diff scroll inside their boxes. The page says
  that authoring is easier on a wide screen; it does not block.

## Inference group

### Inference endpoints

- **Routes.** `GET /admin/inference`, `GET /admin/inference/{name}`, POSTs
  for check and probe.
- **Purpose.** Are the embedding and reranking endpoints, Lens included,
  ready and behaving?
- **Data and actions.** As specified in
  [Lens and inference integration](integration.md#lens-and-inference-integration).
  The list has one row per `openai-compatible` configuration with credential
  state, last probe, cached readiness, enrolled collections, and attempts
  and failures in 24 h. The detail page runs the live check on load.
- **States.** `MUNARIUM_INFERENCE` disabled: a banner. No endpoints: empty,
  with a link to the inference guide. Endpoint without `/readyz`: stated,
  not an error.
- **Phone.** Stacked records; the model comparison table stays a table (it
  has three columns).

### Bindings

- **Route.** `GET /admin/inference/bindings`.
- **Purpose.** Which collection uses which endpoint, model and dimension,
  and in what state.
- **Data.** `collection_inference_bindings` for the tenant, with the last
  history row.
- **Actions.** Links to the collection page, where enroll and rollback
  live.

### Providers

- **Route.** `GET /admin/providers` (`inventory.rs:67`), now in this group.
- **Data.** `op_list_providers`, `op_cost`.
- **Changes.** The legend is one block. `openai-compatible` rows link to
  the endpoint page.
- **Actions.** None.

## Access and audit group

### Tokens

- **Routes.** As in 1.5.3 (`inventory.rs:871-1290`).
- **Changes.** The issue form offers every scope the API accepts (`query`,
  `ingest`, `mcp`, `evidence`, `findings`, `vocabulary`, `evidence_read`;
  `server/src/munarium-access/src/lib.rs:34-69`) and an optional collection
  or runbook allowlist. Issue gains a review step (tier B) that shows the
  claims before minting. The minted token is still shown once.

### Audit trail and console actions

- **Routes.** `GET /admin/audit` (`inventory.rs:1388`),
  `GET /admin/console-actions` (new).
- **Audit trail.** Unchanged data (`op_audit`). The request id no longer
  overflows. A note says that console actions are on the next tab and
  Matrix operations in the Matrix journal.
- **Console actions.** Rows from `console_actions`: time, operator, sign-in
  kind, product, action, target, outcome, code, request id. Filters:
  operator, product, action, outcome, time window. A Matrix row links to
  the Matrix journal filtered by its request id.
- **Actions.** None.

### Gate findings and MCP

- **Routes.** `/admin/findings`, `/admin/mcp`. Unchanged.

### Console sessions and operators

- **Routes.** `/admin/console-sessions` and its revoke routes
  (`dashboard/console_sessions.rs:88-285`); `GET /admin/operators` (new).
- **Console sessions.** Adds operator, sign-in kind and role columns.
  Break-glass sessions are marked.
- **Operators.** Read-only. Shows the sign-in mode, the issuer and audience
  (not secrets), the mapping rules as loaded with the file's modification
  time, and "you": what Server resolved for the current operator beside
  what Matrix's `whoami` returned. In token mode it explains the mode and
  how to enable proxy sign-on.
- **Actions.** Session revocation, as today. The mapping is a file and is
  not editable here.

## Platform group

### Health

- **Route.** `GET /admin/health` (`monitoring.rs:654`).
- **Changes.** The concurrency tile caption stays inside its card; "none
  pending" renders as text. The effective configuration block moves to
  settings, with a link.

### Settings

- **Route.** `GET /admin/settings`, with `?product=server|matrix|inference`.
- **Purpose.** What is this deployment configured to do? Read-only.
- **Data.** Per [settings](settings.md):
  - Server: effective configuration from `state.config`, grouped, with each
    value's source (environment, default) and a "restart to change" mark;
    then stored records for the tenant, each with its API call.
  - Matrix: `matrix:GET /v1/config/effective`.
  - Inference: per endpoint, the stored configuration, the scheme of its
    address, and what `/readyz` disclosed (backend, limits, manifest
    digest, version).
  - Transport: for Server and for Matrix, whether each listener serves
    TLS, the outbound rule, and each certificate, key and bundle setting
    as its path and present or absent. An opt-out is marked.
  - Versions: Server, Matrix, each endpoint, the pinned Matrix contract
    version, and client compatibility.
- **Actions.** None in 1.6.0.
- **States.** Per product, as for its status page.
- **Phone.** Stacked key and value pairs.
