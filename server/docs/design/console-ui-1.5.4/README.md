<!-- SPDX-License-Identifier: Apache-2.0 -->
# Operator console: 1.5.3 review and 1.5.4 UI plan

This document records what Munarium Server's web UI, the `/admin` operator
console, looks like and does in the published 1.5.3 image. It is the input to
a maintainer decision on whether to improve the console in 1.5.4. The
"Candidate improvements" section lists proposals only. None is accepted or
scheduled.

A companion review of Matrix's own `/admin` console is being prepared in
`iokaio/munarium-matrix` as `docs/design/console-ui-1.5.4/README.md`, on the
unmerged branch `docs/ui-plan-1.5.4` based on `a4ed512`. A pinned link will
be added once it merges.

## Scope

- **In scope:** every page under `/admin` that the 1.5.3 image serves,
  captured from a real browser after sign-in; the console's stack and
  source; operator tasks that have no console page.
- **Out of scope:** the REST, gRPC and MCP planes themselves; the Matrix
  console; any change to code. The console's behaviour is described in the
  [REST route map](../../api/rest.md#route-map) ("Operator console" row), the
  [console sessions design](../console-sessions.md) and the
  [security posture](../../security-posture.md). This page does not repeat
  them.

## Capture method

| Fact | Value |
|---|---|
| Image | `docker.io/iokaio/munarium@sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb` (`/version` reported `1.5.3`) |
| Source read | `main` at `198d117` |
| Date | 2026-12-07 |
| Topology | One disposable Compose project: one Server replica on the PostgreSQL store (`pgvector/pgvector:pg16`), loopback port only. `MUNARIUM_CONSOLE_SESSIONS=enabled`, and the console fleet mode was switched to `enabled` with `munarium-server console-fleet enable --expected-replicas 1`, so sign-in issued a revocable session. No model provider credentials, no Matrix, and MCP not enabled. |
| Credentials | Freshly generated, test-only static tokens (`mgmt` and `rw`) and token secret, discarded with the stack. None appears in any screenshot. |
| Data | Fictional only. A shape `handbook-para@1`, a collection `staff-handbook` holding one invented "Northwind staff handbook" text file, a runbook `handbook-qa@1` with one `buildIndex` step and one completed run, a capability token for the uid `analyst-ben`, a session with two retrieval-only turns, and a lineage with an accepted claim plus a conflicting claim that was recorded as disputed with a blocking `gate.ledger-conflict` finding. |
| Browser | Playwright with Chromium, light colour scheme. Desktop shots at 1440×900, full page. The overview was also taken at 390×844 (phone) and with `prefers-color-scheme: dark`. |
| Console checks | Every page was checked for `<script>` tags and browser console errors. None were found on any page. |

No form was submitted except the login and the GET review pages, so nothing
was issued or revoked through the console.

## Does a UI exist?

Yes, and it is broad. `/admin` is served by the Server binary on the REST
plane. It is mgmt-only, rendered on the server with zero JavaScript, and
grouped into six task groups with sub-tabs:

| Group | Pages |
|---|---|
| overview | Overview: needs-attention list, control-plane tiles, traffic tiles, request and latency charts |
| traffic | Traffic, endpoints, usage |
| retrieval | Collections (with a detail page), tiered storage, build jobs (with a detail page), sessions (with a detail page) |
| runbooks | Runbooks, shapes and chronology rules, with runbook, shape, chronology-rule and run viewers |
| access and audit | Tokens (issue, revoke), audit trail, gate findings, MCP, console sessions (revoke) |
| platform | Providers, health, Matrix |

The console has four actions. Each one is the same operation as its `/v1`
twin:

- issue a capability token (mgmt);
- revoke a capability token (mgmt; a review page, then a typed jti);
- approve a runbook gate (rw token typed into the form; a review page, then
  a typed run id);
- revoke a console session (a review page, then a typed session id).

Every other page is read-only.

## Page inventory

| # | Page | URL path | Screenshot |
|---|---|---|---|
| 01 | Login | `/admin/login` (anonymous `/admin` redirects here) | [01-login.png](screenshots/01-login.png) |
| 02 | Overview | `/admin` | [02-overview.png](screenshots/02-overview.png) |
| 03 | Traffic | `/admin/traffic` | [03-traffic.png](screenshots/03-traffic.png) |
| 04 | Endpoints | `/admin/endpoints` | [04-endpoints.png](screenshots/04-endpoints.png) |
| 05 | Usage | `/admin/usage` | [05-usage.png](screenshots/05-usage.png) |
| 06 | Collections | `/admin/collections` | [06-collections.png](screenshots/06-collections.png) |
| 07 | A collection | `/admin/collections/{id}` | [07-collection.png](screenshots/07-collection.png) |
| 08 | Tiered storage | `/admin/storage` | [08-storage.png](screenshots/08-storage.png) |
| 09 | Build jobs | `/admin/build-jobs` | [09-build-jobs.png](screenshots/09-build-jobs.png) |
| 10 | Sessions | `/admin/sessions` | [10-sessions.png](screenshots/10-sessions.png) |
| 11 | A session | `/admin/sessions/{id}` | [11-session.png](screenshots/11-session.png) |
| 12 | Runbooks | `/admin/runbooks` | [12-runbooks.png](screenshots/12-runbooks.png) |
| 13 | A runbook | `/admin/runbooks/handbook-qa` | [13-runbook.png](screenshots/13-runbook.png) |
| 14 | A shape | `/admin/shapes/handbook-para@1` | [14-shape.png](screenshots/14-shape.png) |
| 15 | A run | `/admin/runs/{run_id}` | [15-run.png](screenshots/15-run.png) |
| 16 | Tokens | `/admin/tokens` | [16-tokens.png](screenshots/16-tokens.png) |
| 17 | Issue a token | `/admin/tokens/issue` | [17-token-issue.png](screenshots/17-token-issue.png) |
| 18 | Token revoke review | `/admin/tokens/{jti}/revoke` | [18-token-revoke-review.png](screenshots/18-token-revoke-review.png) |
| 19 | Audit trail | `/admin/audit` | [19-audit.png](screenshots/19-audit.png) |
| 20 | Gate findings | `/admin/findings` | [20-findings.png](screenshots/20-findings.png) |
| 21 | MCP | `/admin/mcp` | [21-mcp.png](screenshots/21-mcp.png) |
| 22 | Console sessions | `/admin/console-sessions` | [22-console-sessions.png](screenshots/22-console-sessions.png) |
| 23 | Console session revoke review | `/admin/console-sessions/{session_id}/revoke` | [23-console-session-revoke-review.png](screenshots/23-console-session-revoke-review.png) |
| 24 | Providers | `/admin/providers` | [24-providers.png](screenshots/24-providers.png) |
| 25 | Health | `/admin/health` | [25-health.png](screenshots/25-health.png) |
| 26 | Matrix | `/admin/matrix` | [26-matrix.png](screenshots/26-matrix.png) |
| 27 | Overview, 390×844 | `/admin` | [27-overview-mobile.png](screenshots/27-overview-mobile.png) |
| 28 | Overview, dark preference | `/admin` | [28-overview-dark.png](screenshots/28-overview-dark.png) |

The following routes were not captured. `/admin/chronology-rules/{name}` and
`/admin/build-jobs/{job_id}` were skipped because no chronology rule or
build job existed. The approve review and the action result pages were
skipped because no gate was pending and no form was submitted.

## Per-page observations

### 01 Login

- The form has one field ("management token"). With sessions enabled, a
  successful sign-in issues an opaque `mcs1_` handle, and the nav then shows
  a **sign out** button. Under the default `legacy` mode the cookie holds the
  static mgmt token, as the security posture documents.

### 02 Overview

![Overview](screenshots/02-overview.png)

- The **needs attention** box correctly surfaced the one blocking gate
  finding and linked to it. Each page carries the same header: purpose,
  documentation links, tenant, instance, store and read time.
- **Defect: line charts draw nothing when the data falls in a single
  bucket.** "Requests (24h)" and "latency (24h)" had 14 requests and real
  p50 and p95 values, but showed empty axes. `charts::line_chart` emits an
  SVG path of `M x y` with no `L` segment when a series has one point, or
  when a point sits between two gaps, so nothing is stroked. The hover
  targets are transparent circles. The same happens on traffic (03) and
  sessions (10). Bar charts, such as errors on 03, render correctly. A
  freshly started or lightly used deployment, which is exactly when an
  operator checks that things work, therefore shows blank charts.
- **Not flagged:** all three providers report `credential: missing` (24),
  but the overview only shows "providers: 3, applied + defaults", and
  "needs attention" does not mention that no model can be called.
- The "error rate 14.29%" tile is correct (2 of 14 requests were 4xx in
  seeding), but nothing links from the tile to the failing requests.

### 03–05 Traffic, endpoints, usage

- Window pickers (1h, 24h, 7d, 30d) and "table view" disclosures make each
  chart readable as data.
- **Endpoints groups by concrete path, not route template.**
  `POST /v1/sessions/ses-…/turns` and `POST /v1/versions/memv-…/claims` each
  appear as their own row, with the id embedded and the label truncated. On a
  real deployment, every session and lineage would become its own row, and
  the "top endpoints" list would rank ids rather than routes.
- Usage shows "9 · 0 turns" and "5 · 2 turns" against each uid, with no unit
  on the first number (interactions).

### 06–07 Collections

![Collection](screenshots/07-collection.png)

- The list packs twelve columns into a 1080 px main column, so most headers
  and cells wrap to three or four lines, and the collection id breaks
  mid-token.
- The detail page explains the state well: "active index version: **none** —
  searches find nothing until a cutover", with the built index version
  `idx-…` listed and not active. That is exactly why the seeded session
  turns returned no hits.
- **There is no action to activate the built index.** Activation is
  `POST /v1/collections/{id}/activate-index` only. The page reports the
  problem but gives the operator no next step, not even the API call or the
  `mmctl` command, although other pages show both in their "complete result"
  panel.

### 08 Tiered storage

- This is a thorough read-only view of strategy, datastore settings, tiers,
  deployment expectations, nodes and rollout selector. Each panel carries a
  plain-language explanation.
- **Rendering glitch:** in-line emphasised phrases ("as of last
  verification", "unknown", "empty") are rendered with large gaps around
  them, which reads as missing words.
- The page states "There are no actions here by design".

### 09 Build jobs

- Shows "none", although the runbook run (15) built an index for
  `staff-handbook`. The run's `buildIndex` step builds in-process and does
  not use the durable job queue, so this is consistent with the code. An
  operator who just ran a build and opens "build jobs", however, sees
  nothing and no explanation of why.

### 10–11 Sessions

![Session](screenshots/11-session.png)

- The list and detail pages show uid, pinned runbook, state, access
  snapshot and turns.
- **A skipped collection is not shown.** For both turns the API response
  said `"skipped": ["staff-handbook"]` (no active index). The session page
  shows only "collections searched: —" and "0 hits", and does not say that a
  collection was skipped or why. That is the one fact that explains the
  empty result.
- The session activity chart has the same single-bucket blank-chart defect
  as the overview.

### 12–15 Runbooks, shape, run

![Runbook](screenshots/13-runbook.png)

- These are the most complete viewers: plan, collections, source bindings,
  retrieval settings as JSON, models, completion, recent runs and the
  applied YAML. They also show the "complete result" panel with the
  equivalent API call and `mmctl` command.
- **Cosmetic:** the API line on the runbook page reads
  `GET /v1/runbooks/handbook-qa%401`, which shows the URL-encoded `@`.
- The run page (15) explains clearly that approving a gate is an rw
  operation and that the confirmation asks for the rw token.

### 16–18 Tokens

![Tokens](screenshots/16-tokens.png)

- The list has a uid filter, an "include expired and revoked" toggle, a
  bounded keyset page and a "showing 1 of 1" count.
- **Prominent and correct warning:** "Revocation is recorded but NOT
  enforced at verify time (`MUNARIUM_TOKEN_REVOCATION_CHECK` is off)". It
  appears on tokens, the revoke review and MCP. It is a configuration
  warning repeated on three pages, but it is absent from the overview's
  "needs attention".
- **The issue form (17) offers only the `query` and `ingest` scopes.** The
  other capability scopes in the API (`mcp`, `evidence`, `findings`,
  `vocabulary`) must be minted through `/v1/access-tokens`. The MCP page
  (21) lists "tokens that can enter MCP", but such a token cannot be issued
  here.
- The revoke review (18) shows every claim of the token and requires the jti
  to be typed. The confirmation pattern is clear.

### 19 Audit trail

![Audit](screenshots/19-audit.png)

- Every `/v1` request is listed with plane, method, status, ms, uid, session,
  runbook and request id, and can be filtered by uid, session and runbook.
- **Horizontal overflow:** the request id column runs past the card's right
  edge and is clipped at 1440 px.
- Timestamps carry microseconds and `+00`, as do several other pages. The
  console-sessions pages use `… UTC` without fractions. The two styles are
  mixed across pages.

### 20 Gate findings

- Shows the blocking `gate.ledger-conflict` with a readable message, and
  filters by severity and rule family. The version id links nowhere: there
  is no lineage or claim viewer in the console.

### 21 MCP

- This page renders usefully even when MCP is disabled on the replica. It
  says so and explains that the rows come from replicas that had MCP
  enabled.

### 22–23 Console sessions

![Console sessions](screenshots/22-console-sessions.png)

- The current session is marked "this session". Revocation goes through a
  review page and a typed session id, and the review warns that revoking the
  current session signs you out. This is the clearest action flow in the
  console.

### 24 Providers

- Shows each provider configuration with family, source, credential state
  and the model each tier resolves to.
- **Layout glitch:** the legend under the table splits one sentence across
  two columns. "The reserved config name" ends the left column and
  "`default` resolves anthropic → …" starts the right one.
- Missing credentials are shown with a red marker, but nowhere else (see 02).

### 25 Health

- This is a dense, useful page: version, store, pools, replicas and
  heartbeats, admission pools, MCP counters, and effective non-secret
  configuration. It confirms that console sessions are enabled at fleet
  epoch 0.
- **Tile overflow:** the "concurrency ceiling" tile's caption
  (`MUNARIUM_MAX_CONCURRENCY / plane`) runs outside its card. The "oldest
  pending" tile renders "none pending" at the size of a number.

### 26 Matrix

- With no Matrix configured, the page says "not configured —
  `MUNARIUM_MATRIX_BASE_URL` is unset" in neutral grey. That is the right
  tone. Matrix's own console marks the equivalent state as red "drifted".

### 27 Phone width (390×844)

![Overview at 390 px](screenshots/27-overview-mobile.png)

- The nav wraps onto two lines and the tiles reflow to two columns, which
  works. **The charts shrink proportionally**, so their axis labels become
  unreadable at this width.

### 28 Dark preference

- A dark theme exists (`prefers-color-scheme` in `charts.rs`) and renders
  cleanly. The charts are blank here too, because of the single-bucket
  defect.

### Across all pages

- No page carries a `<script>`, and the browser logged no console errors.
- Many pages end with a "complete result" panel that shows the equivalent
  `/v1` request and `mmctl` command. That is a good bridge to automation.
  Pages that report a problem without an action (collections, build jobs)
  do not have one.
- Top-level nav links are blue, while the sub-tabs use underline only. Both
  levels are usable.

## Tech stack and source locations

- **Rendering:** server-rendered HTML strings built in Rust, served by axum
  handlers in the Server binary. There is no template engine, no
  JavaScript, no external CSS and no CDN. Charts (line, bar and horizontal
  bar) are inline SVG generated by `charts.rs`. The stylesheet in
  `charts.rs` is shared, uses CSS variables, supports dark mode and caps
  `main` at 1080 px.
- **Auth:** mgmt bearer or browser cookie. The cookie holds the legacy static
  token, or with `MUNARIUM_CONSOLE_SESSIONS=enabled` and the fleet mode
  `enabled`, a revocable session handle stored in `console_sessions`.
  `/admin` sits outside `/v1`, so console reads are not written to the audit
  trail.
- **Write safety:** CSRF synchronizer tokens (per boot, or per session), a
  review-then-typed-confirmation pattern for revocation and approval, rw
  token in the form for approval, and a view-only mode
  (`X-Munarium-Admin-View-Only`).
- **Self-refresh:** only the build-job detail page refreshes itself, with
  `<meta http-equiv="refresh">`.

| File | Lines | What it holds |
|---|---|---|
| [`src/munarium-server/src/dashboard/mod.rs`](../../../src/munarium-server/src/dashboard/mod.rs) | 4983 | Router, nav groups, page chrome, auth, login and logout, CSRF; most of the router-level tests |
| [`src/munarium-server/src/dashboard/monitoring.rs`](../../../src/munarium-server/src/dashboard/monitoring.rs) | 933 | Overview, traffic, endpoints, usage, health |
| [`src/munarium-server/src/dashboard/inventory.rs`](../../../src/munarium-server/src/dashboard/inventory.rs) | 1939 | Providers, collections, sessions, tokens (issue and revoke), audit, findings, Matrix |
| [`src/munarium-server/src/dashboard/runbooks.rs`](../../../src/munarium-server/src/dashboard/runbooks.rs) | 1116 | Runbooks hub, runbook, shape, chronology rule, run, gate approval |
| [`src/munarium-server/src/dashboard/storage.rs`](../../../src/munarium-server/src/dashboard/storage.rs) | 738 | Tiered storage |
| [`src/munarium-server/src/dashboard/jobs.rs`](../../../src/munarium-server/src/dashboard/jobs.rs) | 815 | Build jobs list and detail |
| [`src/munarium-server/src/dashboard/mcp.rs`](../../../src/munarium-server/src/dashboard/mcp.rs) | 215 | MCP activity |
| [`src/munarium-server/src/dashboard/console_sessions.rs`](../../../src/munarium-server/src/dashboard/console_sessions.rs) | 356 | Console sessions list and revocation |
| [`src/munarium-server/src/dashboard/html_checks.rs`](../../../src/munarium-server/src/dashboard/html_checks.rs) | 391 | Test-only HTML operability and styling checks |
| [`src/munarium-server/src/charts.rs`](../../../src/munarium-server/src/charts.rs) | 610 | Stylesheet and SVG charts (source of the single-bucket defect) |
| [`src/munarium-server/src/console_sessions.rs`](../../../src/munarium-server/src/console_sessions.rs) | 1041 | Session store, fleet mode and handle checks |

## Operator tasks with no UI

These tasks can be done only through `/v1`, gRPC or `mmctl`. In several
cases this is by design, and the console says so.

- **Activate an index version or roll it back**
  (`POST /v1/collections/{id}/activate-index`). The console shows that no
  index is active but cannot fix it.
- **Create a collection, and ingest or bulk-upload documents**
  (`/v1/collections`, `/v1/ingest`, `/v1/ingest/bulk`). Recent bulk uploads
  are listed, but nothing can be started from the console.
- **Apply or remove shapes, runbooks, chronology rules and provider
  configurations** (`/v1/shapes`, `/v1/runbooks`, `remove-request` and
  `remove-confirm`, `/v1/providers`). The runbooks page says "Publishing
  stays on the API/CLI by design".
- **Datastore operations:** verify, rebuild, backfill, bind, promote,
  rollout, and cancelling or enqueuing build jobs (`/v1/index-artifacts/...`,
  `/v1/index-build-jobs`). The storage page says "There are no actions here
  by design".
- **Sealed evidence administration:** manifest, rows, accesses, legal hold
  and purge (`/v1/evidence/...`). The console has no evidence page.
- **Spending caps and token budgets:** `/v1/reports/budgets`, `/v1/reports/cost`
  and `/v1/max-tokens`. Providers shows token spend, but not the daily-cap
  ledger or the configured ceilings.
- **Inference endpoint binding and enrolment**
  (`/v1/collections/{id}/inference...`, `/v1/providers/{name}/inference-probe`).
- **Vocabulary settings and refresh** (`/v1.2/...vocabulary...`).
- **Lineage, claim and fact browsing** (`/v1/versions/...`). Findings name a
  version, but the console has no page for one.
- **Issuing tokens with scopes other than `query` and `ingest`.**
- **Closing a conversation session** (`POST /v1/sessions/{id}/close`).
- **Switching the console fleet mode** (`munarium-server console-fleet`).
  This is deliberately not a console action, because the mode applies to
  every tenant.

## Sign-in and identity (1.5.4)

The console signs operators in with a pasted static management token that the
deployment author chose (`MUNARIUM_STATIC_TOKENS`, `token:tenant:mgmt`). The
Server never generates or reveals one, the login page does not explain where it
comes from, and every operator who shares the token is audited as one principal.

1.5.4 adds sign-on through an authenticating proxy, following the hub's proposed
[ADR 0031: console proxy sign-on](https://github.com/iokaio/munarium-platform/blob/docs/adr-console-proxy-sso/docs/decisions/0031-console-proxy-sign-on.md).
In summary:

- `MUNARIUM_CONSOLE_AUTH=proxy` lets an OIDC proxy such as oauth2-proxy sign the
  operator in with the organization's identity provider. The console verifies
  the forwarded ID token itself (signature, issuer, audience, expiry) and never
  trusts plain `X-Forwarded-*` identity headers.
- An explicit mapping file grants console access by issuer and subject or by
  group, with a tenant and role. Unmapped identities are refused.
- A verified sign-in creates the existing revocable console session, and audit
  records name the individual operator.
- Token sign-in stays available as break-glass. The default mode stays `token`.
- For token deployments: guidance on the login page, an optional first-run
  bootstrap token printed once, and a documented loopback-only evaluation mode.
- Live qualification uses the maintainer's Entra ID tenant with oauth2-proxy in
  front of disposable local containers. Secrets stay in ignored local files.

The same contract applies to the Matrix console, so one proxy can front both.


## Candidate improvements

*Proposals for the maintainer. None is accepted.* They are roughly ordered
by value to an operator against cost.

1. **Fix the single-point line chart.** Draw a visible marker for an
   isolated point, or fall back to bars when a series has fewer than two
   adjacent points. Add a `charts.rs` test with one bucket. This is a
   correctness defect: today the overview's charts are blank on a fresh
   deployment.
2. **Expand "needs attention".** Include missing provider credentials,
   revocation not enforced, collections with no active index version, and
   a Matrix plane that is configured but failing.
3. **Group endpoints by route template**, such as
   `POST /v1/sessions/{id}/turns`, so ids do not fragment the ranking.
4. **Show skipped collections and the reason** on session turns, the way the
   API returns them.
5. **Offer the index activation step.** Add a reviewed, typed-confirmation
   "activate this index version" action on the collection page, following
   the U4 pattern. At minimum, show the `/v1` call and `mmctl` command in a
   "next step" panel.
6. **Fix the layout defects:** the collections table (fewer columns, or a
   stacked layout), audit overflow, health tile overflow, the providers
   legend split, and the gaps around emphasis on storage.
7. **Make chart text legible on narrow screens**, by keeping axis labels at
   a fixed pixel size or switching to the table view below a width.
8. **Complete the token issue form**, with the remaining scopes (`mcp`,
   `evidence`, `findings`, `vocabulary`) and a collection or runbook
   allowlist.
9. **Add read-only evidence and budget pages:** sealed evidence with holds
   and expiry, and the daily-cap ledger next to the configured ceilings.
10. **Add a lineage viewer** (head, facts, disputed claims and findings for
    one version), and link the version ids on findings to it.
11. **Use one timestamp format** across pages (for example `YYYY-MM-DD
    HH:MM:SS UTC`, with the full value in a `title`).
12. **Explain empty build jobs** after an in-process `buildIndex` run, or
    record those builds in the same view.
13. **Use the same "not configured" and "drifted" vocabulary** as the Matrix
    console, so the two consoles read alike side by side. Today Matrix shows
    an unconfigured Server as red "drifted" while Server shows an
    unconfigured Matrix as grey "not configured".
14. **Proxy sign-on** per ADR 0031 (see "Sign-in and identity").
15. **Login guidance and first-run bootstrap** for token deployments, and a
    documented loopback-only evaluation mode.
16. **Show Lens status on the Providers page:** for an enrolled Lens endpoint,
    its loaded models, readiness and recent latency and errors. Lens has no
    web UI of its own, and this keeps it that way.
