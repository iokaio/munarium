<!-- SPDX-License-Identifier: Apache-2.0 -->
# Unified console 1.6.0: work breakdown, tests and release

Part of the [unified console plan](README.md). Path conventions are in its
[sources](README.md#sources) section. Server paths omit
`server/src/munarium-server/src/` unless they start with `server/`.

## Rules for every unit

- One unit is one pull request by one implementer, a few hundred to about
  2,000 changed lines. A unit that grows past that is split and the split is
  reported.
- Read the repository's `AGENTS.md` first. It is binding. Commit with
  `git commit -s` under the configured contributor identity, with no agent
  signature or co-author trailer.
- A unit edits only the files it lists. If it needs another file, it says so
  in the pull request and checks the wave table for a conflict.
- Every behavioural fix has a regression test that fails without the fix.
- Every new console page is registered in `NAV` with a purpose and at least
  one existing documentation link, and adds its cases to the page-test
  harness.
- Every new Server `/v1` route is added to `server/docs/api/openapi.json`,
  `server/docs/api/rest.md` and the dev guide's route index (enforced by
  `docs_coverage.rs:102-114`), regenerated into the gRPC twin and
  `clients/server-api.json` with `scripts/generate_server_api.py`, and every
  new problem slug is added to `server/docs/api/errors.md`.
- Server units run, from `server/`,
  `python tools/gate_catalog.py runner.regression catalog.regression catalog.equivalence format`
  and the focused build, lint and tests, before pushing. A unit that changes
  Server CI orchestration treats the workflow, gate catalogue, baseline and
  regression controls as one coupled change.
- Transport follows [transport security](integration.md#transport-security).
  No unit commits a certificate or a key. A test that needs one generates
  it for that run. A test or script that wants a plaintext listener or an
  `http://` target sets the explicit opt-out itself; no unit changes a
  default to make an existing test pass, and no unit adds a way to skip
  certificate verification.
- Migrations are additive and numbered here in advance. If `main` takes a
  number first, shift every later number in this plan by the same amount and
  say so.

Reserved migrations:

| Repository | Number | Unit | Adds |
|---|---|---|---|
| Server | 0093 | S-06 | `console_sessions`: `auth_kind`, `issuer`, `subject`, `display_name`; widens `role` to admit `view` |
| Server | 0094 | S-05 | `console_actions` |
| Server | 0095 | S-03 | `interactions.route_template` (nullable) |
| Server | 0096 | S-13 | `inference_attempts.latency_ms` (nullable) |
| Matrix | 0017 | M-03 | `journal.actor_display` (nullable) |
| Matrix | 0018 | M-02 | `error_code`, `error_message` on the job tables (nullable) |

## Defect register

Every defect from the two 1.5.3 reviews, its cause and its unit.

| # | Product | Defect | Cause | Unit |
|---|---|---|---|---|
| F1 | Server | Line charts blank with one data point, or a point between gaps | `line_chart` emits `M x y` with no segment; the only other mark is a transparent circle (`charts.rs:311-329`) | S-02 |
| F2 | Server | Endpoints rank ids, not routes | `interactions.method` stores the literal path (`middleware.rs:346,409`); `op_endpoints` groups by it (`reports_api.rs:958`) | S-03 |
| F3 | Server | Skipped collections not shown on a session | The page does not render the turn's `skipped` list (`sessions_api.rs:784`; `dashboard/inventory.rs:716`) | S-04 |
| F4 | Server | "Needs attention" misses revocation not enforced, collections with no active index, and Matrix failing | `attention_checks` has seven checks only (`dashboard/monitoring.rs:169-241`) | S-17 |
| F5 | Server | Collections table wraps to three or four lines | Twelve columns in a 1080 px column (`dashboard/inventory.rs:328`) | S-04 |
| F6 | Server | Audit request id overflows the card | No wrap on the id cell (`dashboard/inventory.rs:1388`) | S-04 |
| F7 | Server | Health tile caption overflows; "none pending" at number size | Tile markup (`dashboard/monitoring.rs:654`) | S-03 |
| F8 | Server | Providers legend splits a sentence across two columns | Legend markup (`dashboard/inventory.rs:67`) | S-04 |
| F9 | Server | Gaps around emphasised phrases on storage | Inline emphasis styling (`dashboard/storage.rs`) | S-04 |
| F10 | Server | Chart text unreadable at phone width | SVG scales with the viewport; no width rules (`charts.rs:69-207`) | S-02 |
| F11 | Server | Mixed timestamp formats | No shared formatter | S-01 (helper), each page unit (use) |
| F12 | Server | Build jobs empty after an in-process build, unexplained | Empty state text (`dashboard/jobs.rs:170`) | S-04 |
| F13 | Server | API line shows `%40` | URL-encoded display (`dashboard/runbooks.rs:211`) | S-04 |
| F14 | Server | Token issue form offers two of seven scopes | Form fields (`dashboard/inventory.rs:990-1043`) | S-15 |
| F15 | Server | Bulk upload counts skipped files as stored | `op_recent_bulk_uploads` (`ingest_api.rs:1052-1080`) | S-04 |
| F16 | Server | Console actions leave no per-person record | No write; literal `"admin-console"` issuer (`dashboard/inventory.rs:1081`) | S-05 |
| G1 | Matrix | Queue report fails once a job exists; raw store error shown | `EXTRACT` returns `numeric`, decoded as `f64` (`matrix:src/munarium-matrix-store/src/reports.rs:78-101`) | M-01 |
| G2 | Matrix | Budget ledger decode (found by reading; reproduce first) | `SUM(BIGINT)` returns `numeric`, decoded as `i64` (`reports.rs:209-231` there) | M-01 |
| G3 | Matrix | Refusals not journaled or visible | Early returns before the journal write; refused rows without a code (`matrix:src/munarium-matrix-server/src/rest.rs:974-1047,1003`) | M-02 |
| G4 | Matrix | Refusal message stored as a run id; jobs have no error column | `finish_sync_job` and `finish_mapping_job` arguments (`matrix:src/munarium-matrix-server/src/roles.rs:219,454`) | M-02 |
| G5 | Matrix | Reconcile passes not journaled | No journal write in the reconcile path (`roles.rs:429-688` there) | M-02 |
| G6 | Matrix | Unconfigured Server shown as "drifted" | Any value but `exact` is badged drifted (`matrix:src/munarium-matrix-server/src/admin/observe.rs:88-108`) | M-04 (`server_configured`), S-09 (rendering) |
| G7 | Matrix | Journal `actor` empty; result page claims otherwise | Only promote sets it (`rest.rs:1659-1667` there) | M-03 |
| G8 | Matrix | No job list anywhere | No route | M-04, S-09 |
| G9 | Matrix | Document sources and query documents absent from the console | `KINDS` in `admin/configure.rs` | S-09, S-10 |
| G10 | Matrix | Verify only for contracts; no rollback or gate history; whole-file diff; no download; unlabelled token boxes | Console gaps | S-10, S-11, S-12 |

## Work units

Each unit lists files, dependencies, acceptance criteria a reviewer can
check, tests and documentation.

### Cross-repository units

#### X-01: identity chain prototype

- **Purpose.** Remove the main risk before page work depends on it. This is
  a throwaway spike. Nothing from it merges.
- **Build.** A Compose stack with oauth2-proxy, a local test OIDC issuer, a
  small stand-in for Server that verifies the forwarded token and forwards
  it, and a stand-in for Matrix that verifies it again.
- **Answer these questions, in a short note attached to the S-06 and M-03
  pull requests:**
  1. Which header carries the ID token with the proxy's documented
     pass-through options, and is it the ID token or the access token?
  2. Does the proxy send a refreshed token on every request once the first
     expires, without a visible redirect on a form POST?
  3. How large is the token with a group claim, and does it fit default
     header limits in both products? What happens when the identity
     provider replaces groups with an overage reference?
  4. Is the audience the proxy's client id for both verifiers?
  5. Which JOSE crate builds for Matrix's musl target with rustls, and does
     its licence pass both repositories' checks?
  6. (Added 7 December 2026.) With the stand-in for Server serving TLS from
     a generated CA and the proxy's upstream set to `https://`, by what
     route does oauth2-proxy come to trust that CA: the container's system
     certificate directory, a derived image, or an environment variable of
     its runtime? Its documentation names no upstream CA option
     ([proxy and ingress](integration.md#proxy-and-ingress)). Show that the
     upstream is refused before the CA is added and accepted after, with
     `--ssl-upstream-insecure-skip-verify` never set. Record the exact
     configuration; it becomes the guide's example.
- **Stack transport.** Both stand-ins serve TLS with certificates generated
  for the run, and the stand-in for Server calls the stand-in for Matrix
  over HTTPS. If X-01 has already reported, question 6 is answered as a
  short follow-up on the same stack before S-20 writes the guide.
- **Then** repeat questions 1 to 4 once against the maintainer's identity
  provider, with secrets in ignored local files.
- **Exit.** Either option (a) is confirmed as specified, or the note states
  what must change. If refresh on POST is unreliable, the fallback is that
  Server re-verifies on GET and treats a POST with an expired token as
  "stale sign-in", which the page rules already cover.

#### Q-01: live sign-on qualification

- **Depends on.** All Server and Matrix units through wave 5.
- **Run.** oauth2-proxy and the maintainer's identity provider in front of
  disposable local Server, Matrix and Lens containers. One app
  registration, group-based mapping, one mapped `mgmt` operator, one mapped
  `view` operator, one unmapped person.
- **Transport.** TLS everywhere, with a set generated by `tls-init` for the
  run: the proxy re-encrypts to Server and trusts the CA by the route X-01
  recorded, Server calls Matrix and Lens over HTTPS, and Matrix calls
  Server over HTTPS. No opt-out is set in the main pass. A second, short
  pass runs the load-balancer pattern: `MUNARIUM_TLS=disabled` on Server
  behind the same proxy, which serves HTTPS, with
  `MUNARIUM_CONSOLE_PUBLIC_URL` set to the proxy's `https://` origin.
- **Acceptance.** Sign-in, sign-out and session revocation work. The
  unmapped person is refused by Server. The `view` operator sees no action.
  A Matrix action by the `mgmt` operator appears in the Server console
  actions and the Matrix journal with the same request id and subject. A
  request sent straight to Server and to Matrix with only `X-Forwarded-*`
  headers is refused. Break-glass sign-in works and is labelled. In the
  main pass the console shows no plaintext banner and no transport item
  under "needs attention", the session cookie is `Secure`, and console
  responses carry HSTS. In the second pass sign-in still works, the cookie
  is still `Secure` and HSTS is still sent, every page carries the "TLS
  terminated upstream" banner, and the overview lists the item.
- **Receipt.** A committed page under this folder with the versions,
  image digests, steps and outcomes. It names no account, tenant, domain,
  client id or person. Secrets stay in ignored local files.

### Server units

#### S-01: console foundations

- **Files.** `dashboard/mod.rs` (navigation, chrome, route table, `AdminCtx`);
  new `dashboard/states.rs`, and new stub modules `dashboard/matrix/mod.rs`,
  `dashboard/inference.rs`, `dashboard/settings.rs`,
  `dashboard/attention.rs`, `dashboard/console_actions.rs`,
  `dashboard/operators.rs`.
- **Depends on.** Nothing.
- **Work.** The eight-group `NAV`. Routes for every new page, each served by
  a stub that renders the "not yet available" state, so later units edit
  only their own module. `states.rs` with one renderer per
  [state](pages.md#states), the tier A, B and C form helpers built on
  `action_plan` and `plan_ok`, the "complete result" panel, the shared
  timestamp formatter and the stacked-table `data-label` helper. `AdminCtx`
  gains `operator: Option<Operator>` (issuer, subject, display, role,
  sign-in kind) and `operator_token: Option<Secret>`, both `None` until
  S-06. `/admin/matrix` keeps its 1.5.3 handler until S-09.
- **Acceptance.** Every existing page still renders and every existing
  dashboard test passes. Every nav link is a served route
  (`mod.rs:1475`). No page has a `<script>`. The `Secret` type has no
  `Debug` or `Display` that prints its value.
- **Tests.** Nav and route coverage; each state renderer; the form helpers'
  refusal paths (missing CSRF, wrong plan, wrong typed value).
- **Docs.** None yet.

#### S-02: charts and narrow screens

- **Files.** `charts.rs`.
- **Depends on.** Nothing.
- **Work.** Draw a visible marker for an isolated point in `line_chart`.
  Fixed-pixel axis text and fewer ticks under 640 px. The stacked-record
  CSS for tables carrying `data-label`. Form and button sizing at phone
  width.
- **Acceptance.** A series with one bucket, and one with a point between
  two gaps, each produce a stroked or filled visible mark. Dark mode still
  passes the existing style tests.
- **Tests.** `charts.rs` tests for both series shapes; the class-is-styled
  test (`mod.rs:3516`) covers new classes.
- **Docs.** None.

#### S-03: endpoint grouping, usage units and health tiles

- **Files.** `middleware.rs`, `interactions.rs`, `reports_api.rs`
  (`op_endpoints` only), `dashboard/monitoring.rs` (`endpoints`, `usage`,
  `health` only), migration 0095, the PostgreSQL and memory stores'
  interaction writers.
- **Depends on.** Nothing.
- **Work.** Write the route template to `route_template`. Group endpoints
  by `coalesce(route_template, method)`. Label usage counts. Fix the two
  health tiles.
- **Acceptance.** Two requests to different session ids are one endpoints
  row. Rows written before the migration still appear. `method` in the
  audit trail is unchanged. gRPC rows group by RPC path as before.
- **Tests.** A store test with mixed old and new rows; a page test.
- **Docs.** `server/docs/api/rest.md` if the endpoints report's response
  gains a field; the retention inventory is unaffected.

#### S-04: page defects in the inventory pages

- **Files.** `dashboard/inventory.rs`, `dashboard/storage.rs`,
  `dashboard/jobs.rs`, `dashboard/runbooks.rs`, `ingest_api.rs`
  (`op_recent_bulk_uploads`).
- **Depends on.** Nothing. Uses helpers from S-01 if merged; otherwise
  adopts them in S-15.
- **Work.** Defects F3, F5, F6, F8, F9, F12, F13 and F15.
- **Acceptance.** Each defect's page shows the specified result at 1440 px.
  The session page names a skipped collection and the reason. Skipped and
  stored bulk files are separate counts.
- **Tests.** One page test per defect.
- **Docs.** None.

#### S-05: console action audit

- **Files.** New `console_audit.rs`; migration 0094; store
  implementations; `rest.rs` (one route); `dashboard/console_actions.rs`;
  call sites in `dashboard/inventory.rs` (token issue and revoke),
  `dashboard/runbooks.rs` (approve) and `dashboard/console_sessions.rs`
  (revoke); `server/retention/inventory.json`; OpenAPI and generated files.
- **Depends on.** S-01. Runs after S-04, which owns the same dashboard
  files in wave 1.
- **Work.** The table and writer per [audit](integration.md#audit).
  `begin` writes the row with outcome `unknown`; `finish` sets the outcome.
  `GET /v1/reports/console-actions` (mgmt) with filters and a keyset
  cursor. The console actions page. `access_tokens.issued_by` records the
  operator subject when there is one.
- **Acceptance.** Each of the four existing actions writes one row on
  success and one on each refusal path. No row contains a token, a typed
  confirmation or a CSRF value. Another tenant's rows are not readable. The
  REST and gRPC answers match.
- **Tests.** Store tests on PostgreSQL and memory; handler tests per action
  and refusal; a secret-absence test; wire-compatibility test for the new
  route.
- **Docs.** `rest.md`, `grpc.md`, the route index, `security-posture.md`,
  the retention inventory page.

#### S-06: proxy sign-on

- **Files.** New `console_oidc.rs` (verification, key cache) and
  `console_identity.rs` (mapping file); `console_sessions.rs` (store);
  migration 0093; `dashboard/mod.rs` (`admin_auth_as`, login, logout);
  `config.rs`; `dashboard/operators.rs`; `Cargo.toml` for the JOSE crate.
- **Depends on.** S-01, S-22, X-01.
- **Work.** Per [sign-in](integration.md#sign-in) and the
  [record](../console-proxy-sign-on.md): `MUNARIUM_CONSOLE_AUTH`, issuer,
  audience, key fetch with a bounded cache, the mapping file and reload,
  session creation and per-request re-verification, the `view` role, the
  operators page. `config.rs:318` keeps rejecting OIDC for the `/v1`
  planes. The discovery and key fetch client comes from the outbound
  builder of S-22, so it honours `MUNARIUM_CA_BUNDLE_FILE` and
  `MUNARIUM_OUTBOUND_TLS`.
- **Acceptance.** Every case in the record's verification list passes. A
  request with only `X-Forwarded-User`, `X-Forwarded-Email`,
  `X-Forwarded-Preferred-Username`, `X-Auth-Request-User`, `X-Remote-User`
  or `Remote-User` gets the login page and no session. A `view` session
  gets 403 on every POST. Token mode behaviour is byte-identical to 1.5.3
  for the existing login tests. No token content appears in logs.
- **Tests.** Unit tests with a locally generated issuer and keys; handler
  tests; a log-capture test; PostgreSQL session tests.
- **Docs.** A new proxy sign-on deployment guide with an oauth2-proxy
  example and notes for managed proxies, covering both
  [proxy paths](integration.md#proxy-and-ingress): re-encrypting to an
  HTTPS Server with the upstream CA trusted, and a plaintext Server behind
  a proxy that terminates TLS; `security-posture.md`;
  `console-sessions.md`; the README environment table; the Helm chart
  values and README.

#### S-07: sign-in improvements

- **Files.** `dashboard/mod.rs` (login page, page chrome, the console
  response layer), `dashboard/console_sessions.rs` (list columns), new
  `console_bootstrap.rs`, `config.rs`, `main.rs` (startup warning).
- **Depends on.** S-06 (same files), S-23.
- **Work.** Login guidance; opt-in bootstrap; the loopback warning;
  `MUNARIUM_CONSOLE_TOKEN_SIGN_IN`; break-glass labelling. And the
  console's [transport posture](integration.md#the-console-over-https-and-over-plain-http):
  HSTS on console responses when the listener serves TLS or the public
  URL is `https://`; the banner on every page of a plaintext listener, the
  login page included, in its "served without TLS" or "TLS terminated
  upstream" wording; and redirects and sign-in links built from
  `MUNARIUM_CONSOLE_PUBLIC_URL` when it is set. All read the configuration
  from S-23 and no request header.
- **Acceptance.** Bootstrap prints one token once, stores only a hash,
  expires it after 24 hours and never regenerates it. With bootstrap off,
  startup is unchanged. `CONSOLE_TOKEN_SIGN_IN=disabled` is a startup error
  outside proxy mode. With a TLS listener every console response carries
  HSTS, except to a `localhost` or address-literal host, and no page
  carries the banner. With `MUNARIUM_TLS=disabled` and no public URL every
  page carries the "served without TLS" banner and no response carries
  HSTS. With `MUNARIUM_TLS=disabled` and an `https://` public URL every
  page carries the "TLS terminated upstream" banner, every response
  carries HSTS, and the redirect to the login page and the sign-in links
  start with the public URL.
- **Tests.** Bootstrap lifecycle; startup validation; login page states.
  Negative: `X-Forwarded-Proto: https`, `Forwarded: proto=https` and
  `X-Forwarded-Ssl: on` on a plaintext listener do not remove the banner
  or add HSTS; `X-Forwarded-Proto: http` changes nothing on a TLS
  listener, and removes neither HSTS nor `https://` links on a plaintext
  listener with an `https://` public URL; a source test fails if console or session code reads a
  forwarded-scheme header.
- **Docs.** Getting started; the sign-on guide; `security-posture.md`.

#### S-08: Matrix management client

- **Files.** New `matrix_mgmt.rs` and `matrix_mgmt/dto.rs`; `config.rs`
  (two settings); `state.rs` (construct the client); the `contract.matrix`
  gate's test; recorded fixtures under `server/tests/fixtures/`.
- **Depends on.** S-01, S-22. Develops against the routes specified in
  [integration](integration.md#matrix-m-04-management-reads-discovery-and-effective-configuration);
  final check needs M-03 and M-04 merged.
- **Work.** Per [the client](integration.md#the-matrix-management-client):
  discovery and capability checks, credential selection for proxy and
  shared-credential modes, timeouts, the five outcomes, request ids, the
  `whoami` cross-check, and a stub Matrix server for tests that serves TLS
  from a certificate generated for the run. The client is built only by
  the outbound builder of S-22 and maps its TLS reasons onto the
  unreachable outcome.
- **Acceptance.** No dependency on any Matrix crate. No client is built
  outside the outbound builder. An `http://` control URL is a startup
  error unless `MUNARIUM_OUTBOUND_TLS=optional`. The operator token is
  sent only to the configured Matrix address. A 1.5.x `/version` yields
  "not supported" with no further call. A tenant mismatch yields no data. A
  write is never retried. If gate or CI files change, the coupled-change
  rule in `AGENTS.md` is followed and shown in the pull request.
- **Tests.** Against the stub: each outcome, each timeout, each capability
  rule; the OpenAPI presence test. Negative, each asserting that neither
  the service token nor the operator token left the process: a stub whose
  CA is not in the bundle yields "certificate not trusted"; a stub whose
  certificate names another host yields "certificate name mismatch"; an
  expired certificate yields "certificate expired"; a stub that speaks
  plain HTTP behind an `https://` URL yields "TLS handshake failed" with no
  plaintext retry.
- **Docs.** The evidence hierarchy guide's Matrix settings; the README
  environment table.

#### S-09: Matrix pages, operations side

- **Files.** New `dashboard/matrix/status.rs`, `sources.rs`,
  `document_sources.rs`, `jobs.rs`; `dashboard/mod.rs` (repoint
  `/admin/matrix`); remove `inventory::matrix`.
- **Depends on.** S-08. Runs after S-05, which touches `inventory.rs`.
- **Work.** The read side of [Matrix status](pages.md#matrix-status),
  [sources](pages.md#matrix-sources),
  [document sources](pages.md#matrix-document-sources) and
  [jobs](pages.md#matrix-jobs).
- **Acceptance.** Each page renders every state in the shared table. A
  queued and a refused job are visible. An unconfigured Server on the
  Matrix side reads "not configured", not "drifted". The unreachable state
  shows its TLS reason. With an `http://` Matrix address and a proxy
  sign-in, every Matrix page carries the notice that the sign-in token is
  forwarded without TLS; with an `https://` address none does.
- **Tests.** Harness cases per page and state.
- **Docs.** The console guide's Matrix chapter (started here).

#### S-10: Matrix pages, registry side

- **Files.** New `dashboard/matrix/journal.rs`, `verification.rs`,
  `mappings.rs`, `registry.rs`; new `textdiff.rs`.
- **Depends on.** S-08.
- **Work.** The read side of the four pages, and a line diff with hunks and
  line numbers, written in Server.
- **Acceptance.** All seven asset kinds are listed. A two-line change in a
  seventy-line asset renders as hunks with three lines of context. The
  journal's filters and paging work.
- **Tests.** `textdiff` unit tests including empty, identical and
  no-trailing-newline inputs; harness cases.
- **Docs.** The console guide.

#### S-11: Matrix actions

- **Files.** New `dashboard/matrix/operate.rs`; action panels added to the
  pages from S-09 and S-10.
- **Depends on.** S-05, S-08, S-09, S-10.
- **Work.** Every `matrix.*` action in the
  [catalogue](pages.md#action-catalogue) except the author's, in its tier,
  in both identity modes.
- **Acceptance.** Each action calls the listed Matrix route, writes a
  console action row with the request id sent to Matrix, and renders each
  of the five outcomes. In proxy mode no token box is rendered. In
  shared-credential mode the typed token is sent once and appears in no
  log, row or page. An operator whose Matrix roles lack `rw` is offered no
  write. With an `http://` Matrix address, every action review repeats the
  plaintext notice before the confirm button.
- **Tests.** Per action: success, refusal, unreachable, stale plan, wrong
  typed value, `view` role, missing capability.
- **Docs.** The console guide; the action table mapping to `mxctl`.

#### S-12: Matrix author loop

- **Files.** New `dashboard/matrix/author.rs`.
- **Depends on.** S-08, S-10 (`textdiff`), S-05; final check needs M-05.
- **Work.** [Matrix author](pages.md#matrix-author): seed, validate, diff,
  export with downloads, apply in place.
- **Acceptance.** The loop completes with no JavaScript. Server stores no
  draft. Export's `sha256` equals the hash of the downloaded bytes. Apply
  in place raises the drift flag in the registry, and a later API apply
  clears it. A draft over 256 KiB is refused without a Matrix call.
- **Tests.** Harness cases for each step and refusal; a download header
  test.
- **Docs.** The console guide's author chapter, replacing Matrix's.

#### S-13: inference status, latency and report

- **Files.** `inference.rs`; migration 0096; `rest.rs` (routes); new
  `inference_report.rs`; OpenAPI and generated files.
- **Depends on.** S-22. Shares `rest.rs` and the OpenAPI document with
  S-05; whichever merges second rebases and regenerates.
- **Work.** `op_inference_status` and
  `GET /v1/providers/{name}/inference-status`; latency recorded per
  attempt; `GET /v1/reports/inference` (attempts, outcomes, fallbacks and
  latency percentiles per endpoint and window). The status call uses the
  outbound builder of S-22. A TLS failure is reported with its
  [reason](integration.md#failure-behaviour) by the status call and the
  probe, and is the recorded reason of a failed attempt.
- **Acceptance.** The status call spends no budget and writes no attempt
  row. It reports the scheme of the endpoint address. An untrusted, wrongly
  named or expired endpoint certificate yields its own reason and the
  credential is not sent. A 404 on `/readyz` is reported as not offered. Redirects are not
  followed. Rows without latency are excluded from percentiles, not counted
  as zero.
- **Tests.** Against a stub endpoint that serves TLS from a generated
  certificate, and against Lens's reference backend over HTTPS in the
  black-box tier; the three certificate negatives; store tests for the
  report.
- **Docs.** `inference-endpoints.md`, `lens.md`, `rest.md`, `grpc.md`,
  `errors.md`.

#### S-14: inference pages

- **Files.** `dashboard/inference.rs`; `dashboard/mod.rs` (move providers
  in `NAV` only).
- **Depends on.** S-13, S-05.
- **Work.** [Endpoints](pages.md#inference-endpoints),
  [bindings](pages.md#bindings), the check and probe actions.
- **Acceptance.** Every state renders, including inference disabled and an
  endpoint without `/readyz`. Another tenant's endpoints are not listed. An
  `http://` endpoint is marked as plain HTTP in the list and on its page.
  A certificate failure reads as "unreachable" with its reason.
- **Tests.** Harness cases; a two-tenant test.
- **Docs.** The console guide's inference chapter.

#### S-15: collection actions and token form

- **Files.** `dashboard/inventory.rs`.
- **Depends on.** S-05, S-09 (which removes code from the same file), S-13.
- **Work.** `collection.index.activate`, `inference.enroll`,
  `inference.rollback`, all token scopes, and the token issue review.
- **Acceptance.** Each action runs the same operation as its `/v1` twin
  with the same checks. A token cannot be minted with a scope, access level
  or compartment the API would refuse.
- **Tests.** Per action as in S-11; a scope matrix test.
- **Docs.** The console guide.

#### S-16: settings page

- **Files.** `dashboard/settings.rs`; `dashboard/monitoring.rs` (remove the
  configuration block from health, add a link).
- **Depends on.** S-08, S-13. Runs after S-03 in the same file.
- **Work.** [Settings](pages.md#settings) per the
  [inventory](settings.md).
- **Acceptance.** Every setting in the inventory is displayed or excluded
  with a reason. No secret value, prefix or length appears. Every setting
  that holds a file path shows the path and present or absent. Each
  transport opt-out is marked, in the Server rows, the Matrix rows and the
  endpoint rows.
- **Tests.** The inventory walk; a secret-absence test with every secret
  set to a marker value; a test that points each certificate, key and
  bundle setting at a file holding a marker and asserts that the marker
  appears on no page.
- **Docs.** The README environment table gains the Matrix settings it
  lacks today.

#### S-17: overview and needs attention

- **Files.** `dashboard/monitoring.rs` (`overview`, `attention_checks`),
  `dashboard/attention.rs`.
- **Depends on.** S-08, S-13, S-16.
- **Work.** [Overview](pages.md#overview) and
  [needs attention](pages.md#needs-attention).
- **Acceptance.** Each new item appears when its condition holds and links
  to the page that resolves it. That includes the five transport items
  ([visibility](integration.md#visibility-of-a-plaintext-opt-out)) and the
  item for a stored endpoint that is refused because it is `http://`. None
  of them appears in a deployment with TLS everywhere. A failed check reads "unavailable". A
  Matrix that takes longer than 2 s does not delay the page beyond that.
- **Tests.** One test per item; a slow-stub timing test.
- **Docs.** The console guide's first chapter.

#### S-18: page-test harness

- **Files.** New test-only `dashboard/page_harness.rs` and stub services
  under the crate's test support.
- **Depends on.** Nothing. Starts in wave 1 so that every page unit adds
  cases to it.
- **Work.** A table-driven harness: for each page and each state, start
  the router with a memory store, a stub Matrix and a stub inference
  endpoint in the needed condition, render, and assert. It reuses
  `html_checks.rs`.
- **Assertions on every case.** Status code; no `<script>`; every class
  styled; every form has a CSRF field and labelled inputs; the expected
  state marker is present and no other; no secret marker value; every
  table over four columns has `data-label` cells; every link is a served
  route; `view` renders no form; the plaintext banner is present exactly
  when the case is configured with `MUNARIUM_TLS=disabled`. Each case
  states its transport configuration, and the stubs can fail a handshake
  in each of the ways the [reason table](integration.md#failure-behaviour)
  lists.
- **Acceptance.** A page registered in `NAV` without harness cases fails a
  coverage test.
- **Docs.** `server/docs/guides/validation.md`.

#### S-19: browser tier and screenshots

- **Files.** New `server/ui-smoke/` (Playwright script, Compose file,
  fixture seed); screenshots under
  `server/docs/design/unified-console-1.6.0/screenshots/`.
- **Depends on.** All page units; M-01 to M-06; L-01.
- **Work.** A disposable Compose project (distinct project name, loopback
  ports, test-only credentials, fictional data) with Server, Matrix, Lens
  on its reference backend, PostgreSQL, a local test issuer and
  oauth2-proxy. It runs with TLS everywhere and sets no opt-out: a one-shot
  `tls-init` service generates the set into a volume for that run, every
  service mounts its own leaf and key read-only, the proxy re-encrypts to
  Server, and the test browser trusts the generated CA through its own
  certificate store. The script does not set `ignoreHTTPSErrors`. HTTPS
  end to end is the default and only stack for the page captures. One
  plaintext variant of the same project sets every opt-out, for the few
  captures that show the opt-out. The script signs in through the proxy, visits every page
  and every action review, and captures each at 1440×900 and 390×844, plus
  the overview in the dark scheme.
- **Acceptance.** Every page in the [page map](README.md#page-map) has both
  captures, taken on the TLS stack. The plaintext profile adds captures of
  the overview with its banner and "needs attention" items, the settings
  page and one Matrix page with its notice. No capture shows a credential.
  No generated certificate or key is left in the working tree. The script fails on any browser
  console error or `<script>` tag. The stack is removed afterwards and only
  its own volumes and images are deleted.
- **Docs.** A screenshot index in this folder; `validation.md`.

#### S-20: documentation and upgrade guide

- **Files.** New `server/docs/guides/console.md` and
  `server/docs/guides/server-1.6.md`; `security-posture.md`;
  `server/README.md`; `server/docs/README.md`; `docs/README.md`;
  `server/CONTAINER.md`; the Helm chart README.
- **Depends on.** All Server units.
- **Files (added).** New `server/docs/guides/transport-security.md`;
  `server/docs/api/grpc.md` (the direct listener is no longer plaintext by
  default); `docs/lab/example/README.md`.
- **Work.** The operator console guide for all three products. The upgrade
  guide: the four migrations, the new settings, the removal of the Matrix
  console and of `MUNARIUM_MATRIX_ADMIN_URL`, the upgrade order (Lens,
  then Server, then Matrix), what a Server 1.6 console shows against a
  Matrix 1.5, and rollback. The upgrade guide opens with the transport
  change and gives both paths of
  [upgrading transport](#upgrading-transport) as numbered steps, HTTPS
  end to end first and the plain HTTP opt-out second. The transport guide
  uses the same order: it leads with HTTPS end to end, the load balancer
  or ingress re-encrypting to each container and trusting a corporate CA,
  and presents TLS terminated at the load balancer with plain HTTP behind
  it as the explicitly opted-in exception. The
  transport guide covers: the settings, `tls-init` with a Compose and a
  Docker Desktop example, replacing the generated set with corporate
  certificates, rotation, the failure reasons and what to check for each,
  the proxy and ingress paths, probes, and trusting the CA in `mmctl`,
  `mxctl` and each SDK. The exception (HTTPS at the load balancer, plain
  HTTP behind it) has its own section, after the end-to-end one, with the
  [per-container settings](integration.md#proxy-and-ingress), what the
  console then shows, and what the unencrypted hop carries. It links the Matrix and Lens pages with pinned
  URLs.
- **Acceptance.** `docs_coverage` passes; the link check passes; every new
  setting is in the README table. No example skips certificate
  verification, and no example contains a certificate or a key.

#### S-21: versions and release pins

- **Files.** `server/Cargo.toml`; `server/release-versions.json`;
  `server/deploy/publication/evidence.py`, `upgrade.py` and their tests;
  `.github/workflows/server-release.yml`;
  `scripts/check_release_workflows.py` and its test;
  `server/docs/guides/releasing.md`; `server/CONTAINER.md`;
  `server/src/munarium-core/src/matrix_pin.rs` through
  `server/tools/matrix_pin.py`.
- **Depends on.** Everything else merged.
- **Work.** Follow commit `198d117` (pull request #103), which did this for
  1.5.3 and touched ten files:
  - `FIRST_TARGET = '1.6.0'` in `evidence.py`;
  - `BASELINE` in `evidence.py` set to the immutable digest of the previous
    published Server image. That is 1.5.4 if it has been published when
    this unit runs, otherwise 1.5.3;
  - the same digest at the three sites in `server-release.yml`: the input
    default, the `test "$BASELINE" = …` check and the `test "$digest" = …`
    check;
  - `UPGRADE_CHECKS` gains `migration-0096-applied` (or the highest
    migration actually shipped), with the matching change in `upgrade.py`
    and the four publication tests;
  - the workflow checker and its test;
  - `releasing.md` and the "last published image" section of
    `CONTAINER.md`.
  Move the Matrix pin to the merged Matrix 1.6.0 commit with
  `matrix_pin.py`, together with Server CI's pinned checkout.
  The publication checks start containers, so they change with the
  transport default: `upgrade.py` and `evidence.py` start the 1.6.0 image
  with a set generated for that run, or with the explicit opt-out where
  the check is about something else, and `UPGRADE_CHECKS` gains two
  checks. `tls-default-refuses-plaintext`: the baseline's configuration,
  with no certificate and no opt-out, does not start on 1.6.0 and prints
  the documented message. `tls-opt-out-starts`: the same configuration
  with `MUNARIUM_TLS=disabled` and `MUNARIUM_OUTBOUND_TLS=optional` starts
  and serves.
- **Acceptance.** `scripts/check_release_versions.py` and
  `scripts/check_release_workflows.py` pass. The pin names a commit on
  Matrix `main`. The workflow, catalogue and baseline changes are audited
  as one coupled change.

#### S-22: outbound TLS and trust

- **Files.** New `server/src/munarium-providers/src/outbound.rs`;
  `server/src/munarium-providers/src/lib.rs` (the module line);
  `server/src/munarium-providers/src/openai_compatible.rs` (the client and
  `validate_endpoint`); `evidence_providers.rs` (`MatrixProvider::client`);
  `runbooks_api.rs` (the verify client); `state.rs` (install the policy at
  composition); `config.rs` (two settings and the scheme check, a few
  lines; S-23 adds its own lines to the same file in this wave);
  `server/README.md` (the environment table).
- **Depends on.** Nothing. S-06, S-08 and S-13 depend on it.
- **Work.** Per [outbound calls and trust](integration.md#outbound-calls-and-trust).
  `MUNARIUM_OUTBOUND_TLS` and `MUNARIUM_CA_BUNDLE_FILE`. One builder that
  returns a `reqwest` client builder with the bundle's roots added to the
  built-in ones and HTTPS-only set from the policy. The four existing
  clients listed in [what the code does today](integration.md#what-the-code-does-today)
  move to it. The scheme check on `MUNARIUM_MATRIX_BASE_URL`. The
  endpoint check in `validate_endpoint`, which today accepts `http`
  (`openai_compatible.rs:288`). A function that maps a transport error to
  one of the [TLS reasons](integration.md#failure-behaviour) by walking
  the error's source chain to the rustls error. The startup warning for
  `optional`.
- **Acceptance.** With no new setting, an `https://` peer signed by a
  public root works as in 1.5.3. With the bundle set, a peer signed by
  that CA works. With `required`, an `http://` Matrix URL stops startup
  with exit status 2 and a message naming both the setting and the
  opt-out; an `http://` endpoint is refused by `POST /v1/providers`; a
  stored `http://` endpoint is refused at call time before any connection.
  With `optional`, the same `http://` targets work and a warning is logged
  once. A bundle that is set but missing, unreadable or empty stops
  startup. No client for Matrix or an inference endpoint is built outside
  the builder. The existing stub tests that use `http://127.0.0.1` pass an
  explicit plaintext policy and do not change the default.
- **Tests.** Each against a local stub with certificates generated for the
  run:
  - trusted CA and correct name: the call succeeds;
  - **untrusted certificate refused**: the stub's CA is not in the bundle;
    the call fails with "certificate not trusted" and the stub records no
    request, so no credential was sent;
  - **wrong host name refused**: the certificate lists another name;
  - expired certificate refused;
  - **plaintext URL rejected** at startup for the Matrix URL, on apply for
    an endpoint, and at call time for a stored endpoint;
  - **no fallback**: a stub that speaks plain HTTP behind an `https://`
    URL gets a handshake failure and no plaintext request; a stub that
    redirects `https` to `http` is not followed;
  - `optional` accepts `http://` and still verifies `https://`;
  - a source test that fails on any `danger_accept_invalid_*` call in the
    workspace.
- **Docs.** The README environment table. The guide is S-20's.

#### S-23: listener TLS and certificate generation

- **Files.** New `listener_tls.rs` and `tls_init.rs`; `main.rs` (the REST
  and gRPC listeners at `main.rs:296-303,329-355,419-446`, and the
  subcommand dispatch); `config.rs` (four settings, a few lines);
  `console_sessions.rs` (the cookie's `Secure` attribute);
  `server/src/munarium-server/Cargo.toml` and the notices (`rcgen`);
  `server/src/munarium-cli/src/main.rs` (`mmctl`);
  `server/deploy/helm/munarium/` (values, the certificate secret mount,
  probe scheme); `docs/lab/example/compose.yaml`; `server/test.ps1` and
  the black-box tier's start-up; the root `.gitignore` (the generated
  certificate directory, with a comment); `server/README.md`;
  `server/CONTAINER.md`.
- **Depends on.** Nothing. S-07, S-19, C-01 and Q-01 depend on it.
- **Work.** Per [listeners](integration.md#listeners) and
  [certificates](integration.md#certificates-generated-by-default-replaceable).
  - `MUNARIUM_TLS`, `MUNARIUM_TLS_CERT_FILE` and `MUNARIUM_TLS_KEY_FILE`,
    validated with the rest of the configuration before anything binds.
  - `MUNARIUM_CONSOLE_PUBLIC_URL`: parsed as an origin and validated
    (scheme `https` or `http`, a host, an optional port, nothing else; an
    `http://` value with a TLS listener is a startup error).
  - A server-authenticated TLS listener for REST, built the way
    `MtlsListener` is (`platform_tls.rs:22-91`) without the client
    verifier, with the same handshake timeout and pending-handshake bound.
    The direct gRPC listener gets the same identity through `tonic`'s TLS
    configuration, as `grpc_tls` does without the client root
    (`platform_tls.rs:99-108`). The platform profile's listeners are not
    touched.
  - The session cookie is `Secure` whenever the listener serves TLS or
    the public URL is `https://`.
  - `munarium-server tls-init`, dispatched before `Config::from_env`
    (today the other subcommands run after it, `main.rs:166,212-222`).
  - `mmctl`: the default of `MUNARIUMCTL_URL` becomes
    `https://localhost:8080` (today `http`,
    `server/src/munarium-cli/src/main.rs:44`), and
    `MUNARIUMCTL_CA_BUNDLE_FILE` adds trust anchors. `mmctl matrix`
    forwards to Matrix with the same bundle.
  - The Helm chart mounts a certificate secret, sets the probes'
    `scheme`, and exposes the opt-out as a value that defaults to TLS.
    The corpus example gains the one-shot `tls-init` service.
  - Every script and test tier that starts Server either mounts a set
    generated for the run or sets the opt-out explicitly. If Server CI
    orchestration changes, the coupled-change rule in `AGENTS.md` applies
    and is shown in the pull request.
- **Acceptance.** With TLS enabled and both files valid, REST, the console,
  `/mcp` and direct gRPC answer over TLS and a plain HTTP request to
  either port gets no HTTP response. With no certificate and no opt-out,
  the process exits with status 2, names the missing setting and binds
  nothing. `MUNARIUM_TLS=disabled` serves plain HTTP on both listeners and
  logs one warning. `disabled` with a certificate setting, an unknown
  value, a key that does not match, and `disabled` with the platform
  profile are each a startup error. The ops listener is unchanged.
  `tls-init` writes a set that the three products accept, never writes the
  CA key, refuses to overwrite, and needs no other setting. No certificate
  or key is tracked.
- **Tests.**
  - listener: TLS handshake and a request on REST and on gRPC with a
    generated set; ALPN offers `h2` and `http/1.1`;
  - **no fallback**: a plain HTTP request to the TLS port is not answered;
  - **startup**: missing certificate, missing key, unreadable file, not
    PEM, mismatched pair, unknown value, `disabled` plus a certificate
    setting; each exits with status 2 and binds no port;
  - cookie: `Secure` and the `__Host-` name on a TLS listener even with
    `MUNARIUM_CONSOLE_COOKIE_SECURE=false`; the configured value on a
    plaintext listener with no public URL;
  - **load balancer pattern**: a plaintext listener with
    `MUNARIUM_CONSOLE_PUBLIC_URL=https://…` issues `Secure` cookies with
    the `__Host-` name at sign-in and clears them the same way, with or
    without any forwarded header on the request;
  - public URL validation: a path, a query, credentials, another scheme,
    and `http://` with a TLS listener are each a startup error;
  - `tls-init`: each leaf chains to `ca.crt`, lists its service name,
    `localhost`, `127.0.0.1` and `::1`, and is accepted by the listener
    and by the outbound builder of S-22; a second run into the same
    directory fails and changes nothing;
  - `mmctl`: an untrusted Server certificate is refused, and accepted
    with the bundle.
- **Docs.** The README environment table and `CONTAINER.md`. The guide is
  S-20's.

### Matrix units

Matrix work is committed, reviewed and merged in `iokaio/munarium-matrix`
under its own `AGENTS.md` and CI.

#### M-01: report decode fixes

- **Files.** `src/munarium-matrix-store/src/reports.rs`; store tests.
- **Acceptance.** With one queued sync job and one budget reservation on
  PostgreSQL 16, `queue_depth` and `budget_ledger` return rows.
- **Tests.** Database-gated regression tests for both, written to fail
  first.
- **Docs.** `CHANGELOG.md`.

#### M-02: journal refusals and record job errors

- **Files.** `src/munarium-matrix-server/src/rest.rs` (operation error
  paths), `execute.rs`, `roles.rs`, `document_sources.rs`,
  `query_documents.rs`; `src/munarium-matrix-store/src/queue.rs`,
  `journal.rs`; migration 0018.
- **Depends on.** M-03 (same files).
- **Acceptance.** A refused probe, introspect, sync, verify, apply and
  early execute each produce a journal row with a refusal code. A 403 from
  a role check is journaled. A refused or failed job has an error code and
  message, and `run_id` holds only run ids. A reconcile pass is journaled.
  `GET /v1/journal?refusals=true` returns them.
- **Tests.** One per path; conformance scenarios for refusal visibility.
- **Docs.** `docs/errors.md`, `docs/api/rest.md`, the conformance scenario
  list.

#### M-03: operator identity

- **Files.** New `src/munarium-matrix-server/src/operator.rs`; `state.rs`,
  `config.rs`, `rest.rs` (`auth`, journal call sites, `/v1/whoami`),
  `dto.rs`; `src/munarium-matrix-store/src/journal.rs`; migration 0017;
  `Cargo.toml`; the notices.
- **Depends on.** X-01.
- **Acceptance.** Every case in the record's verification list, on the
  API. An operator token without a valid service token is 401. An invalid
  operator token never falls back to the service token's role. A mapped
  tenant that differs from the service token's is 403. `mgmt` alone cannot
  write. Every journal row written under an operator has the subject in
  `actor`. A caller cannot set another actor on promote. With
  `OPERATOR_AUTH=disabled`, behaviour equals 1.5.3 for every existing test.
  Plain `X-Forwarded-*` headers grant nothing.
- **Tests.** Unit tests with a generated issuer; router tests; conformance
  scenarios.
- **Docs.** A new `docs/security/operator-identity.md`; `docs/api/rest.md`;
  the technical guide's environment table; the Helm chart.

#### M-04: management reads, discovery and effective configuration

- **Files.** New `src/munarium-matrix-server/src/management.rs`; `rest.rs`
  (one merge line and `/version`); `dto.rs`;
  `src/munarium-matrix-store/src/reports.rs` and `queue.rs` (list reads);
  `docs/api/openapi.json`; `src/munarium-matrix-client`.
- **Depends on.** M-01, M-03.
- **Acceptance.** Every route in the
  [table](integration.md#matrix-m-04-management-reads-discovery-and-effective-configuration)
  exists, is tenant-scoped and needs the listed role. `/v1/config/effective`
  contains no secret value. `/version` lists capabilities. The OpenAPI
  document matches the routes.
- **Tests.** Router tests for role and tenant on each route; a
  secret-absence test; database-gated tests for the job list.
- **Docs.** `docs/api/rest.md`, `docs/api/grpc.md`.

#### M-05: author loop over the API

- **Files.** `rest.rs` (`introspect_source`); move `seed_contract` from
  `admin/configure.rs` to a shared module.
- **Depends on.** M-02 (same file).
- **Acceptance.** `?draft=contract` returns a draft that validates.
  Without the parameter the response is unchanged. An apply with a console
  `via` raises the drift flag and a later API apply clears it.
- **Tests.** Router and conformance tests.
- **Docs.** `docs/api/rest.md`.

#### M-06: `mxctl` as the complete fallback

- **Files.** `src/munarium-matrix-cli/src/main.rs`.
- **Depends on.** M-04, M-05, M-10 (same file).
- **Acceptance.** Each console action has an `mxctl` command, shown in a
  table in `docs/ops/runbooks.md`.
- **Tests.** CLI argument tests; black-box runs of the new commands.

#### M-07: remove the Matrix console

- **Depends on.** S-09 to S-12 merged, S-19's captures reviewed, and the
  parity check below passed. It is ordered after the Server replacement
  lands.
- **Parity check first.** Walk the Matrix half of the
  [page map](README.md#page-map) against the running stack from S-19 and
  record, per row, the Server page that covers it. Any gap blocks this
  unit.
- **Remove.**
  - `src/munarium-matrix-server/src/admin/` in full: `mod.rs`, `chrome.rs`,
    `observe.rs`, `operate.rs`, `configure.rs`, `security_tests.rs` (about
    3,200 lines), after M-05 has moved `seed_contract` out;
  - the mount in `rest.rs:1888-1890` and the `VIA_ADMIN_UI` constant's
    call sites. The journal value `admin-ui` stays readable for old rows,
    and `drifted_assets` keeps honouring it;
  - `config.admin_enabled` and the reading of `MUNARIUM_MATRIX_ADMIN`
    (`config.rs:146,263-271`). If the variable is set, startup logs one
    warning that the console was removed in 1.6.0 and continues;
  - the Helm `admin` value (`deploy/helm/munarium-matrix/values.yaml:72`,
    `templates/deployment.yaml:20`);
  - `conformance/src/admin_tier.rs` and its scenarios, replacing the two
    that guard journal `via` and drift with API-level scenarios;
  - `ui-smoke/` and the `-Browser` switch of `test.ps1`;
  - `docs/guides/admin-ui.md`, its images, and `docs/security/admin-ui.md`,
    each replaced by a short page that states the removal and links the
    Server console guide with a pinned URL;
  - every other mention found by searching the tree for `admin`: the
    README, `CONTAINER.md`, `docs/ai/`, the technical guide, the user
    guide, the adapter pages, `docs/ops/runbooks.md`, `docs/reorg-map.md`
    and the docs index.
- **Add.** `docs/ops/upgrade-1.6.md`, stating: the console is removed, not
  disabled; `/admin` returns 404; `MUNARIUM_MATRIX_ADMIN` is ignored; the
  operator UI is the Server console at Server's `/admin`, with a pinned
  link to its guide; `mxctl` is the fallback when Server is down, with the
  command table; operator identity settings; the egress allowance for the
  issuer; and that Server should be upgraded first.
- **Acceptance.** No `/admin` route is mounted on any role, proven by a
  router test. `cargo build` has no dead-code warnings from the removal.
  The doc lint passes. No tracked file describes a Matrix console as
  current.
- **Size.** Mostly deletions. If the diff exceeds the review threshold, the
  pull request explains that it is one coherent removal.

#### M-08: Matrix 1.6.0

- **Files.** `Cargo.toml` (version), `config.rs:157`
  (`TARGET_SERVER_VERSION` default to `1.6.0`), `CHANGELOG.md`,
  `docs/HISTORY.md`, `docs/ops/image-release.md`.
- **Depends on.** M-07.

#### M-09: Matrix TLS listener and outbound trust

- **Files.** New `src/munarium-matrix-server/src/tls.rs`;
  `src/munarium-matrix-server/src/lib.rs` (the REST listener at
  `lib.rs:220,295` and the lockstep client at `:150-165`); `grpc.rs`
  (`serve`, `:241-262`); `config.rs` (five settings);
  `src/munarium-matrix-server-client/src/http.rs` (both constructors,
  `:32-56`); `operator.rs` (the key-fetch client, one call, after M-03);
  `Cargo.toml` and the notices; `deploy/helm/munarium-matrix/` (values,
  the secret mount, probe scheme); `docker-compose.yml` and
  `fixtures/local-folder/compose.yaml`; `test.ps1` and the conformance
  harness's start-up; `.gitignore`; the technical guide's environment
  table; a new `docs/security/transport.md`; `CONTAINER.md`.
- **Depends on.** M-03 (`config.rs`, `operator.rs`). Does not change
  M-03's scope: it replaces how one client is built after M-03 has merged.
- **Work.** Per [transport security](integration.md#transport-security).
  `MUNARIUM_MATRIX_TLS` with its certificate and key files, for the REST
  and gRPC listeners, on rustls with the ring provider the workspace
  already uses (`Cargo.toml:41`). `MUNARIUM_MATRIX_OUTBOUND_TLS` and
  `MUNARIUM_MATRIX_CA_BUNDLE_FILE`, applied to the Server client, the
  lockstep check and the operator issuer's key fetch. The default Server
  client assumes HTTP/2 by prior knowledge (`http.rs:37`); over TLS it
  negotiates by ALPN instead, and the implementer confirms it against a
  Server listener. The ops listener is unchanged. `/v1/config/effective`
  lists the five settings, file settings as path and present or absent;
  whichever of M-04 and M-09 merges second adds the rows. Startup
  warnings for each opt-out.
- **Acceptance.** With TLS enabled and valid files, REST and gRPC answer
  over TLS only. With no certificate and no opt-out, Matrix exits before
  binding and before any worker claims a job, and names the setting.
  `MUNARIUM_MATRIX_TLS=disabled` serves plain HTTP and logs one warning.
  An `http://` `MUNARIUM_MATRIX_SERVER_URL` is a startup error unless the
  outbound setting is `optional`. With every opt-out set, every existing
  test behaves as in 1.5.3.
- **Tests.** With certificates generated per run (`rcgen` as a
  development dependency):
  - handshake and a request on REST and on gRPC;
  - **no fallback**: plain HTTP to the TLS port is not answered;
  - **startup**: missing, unreadable, non-PEM and mismatched files,
    unknown value, `disabled` plus a certificate setting;
  - outbound to a stub Server: **untrusted certificate refused**, **wrong
    host name refused**, expired refused, **plaintext URL rejected at
    startup**, a plain HTTP stub behind `https://` not retried in
    plaintext, and the Server token not sent in any of these;
  - a secret-absence test on `/v1/config/effective` with a marker in each
    file;
  - a source test that fails on any `danger_accept_invalid_*` call.
- **Docs.** As listed, and `CHANGELOG.md`.

#### M-10: Matrix callers trust a custom CA

- **Files.** `src/munarium-matrix-cli/src/main.rs`;
  `src/munarium-matrix-client/src/lib.rs`;
  `clients/python/src/munarium_matrix/_client.py`;
  `clients/dotnet/src/Ioka.Munarium.Matrix.Client/` (options and client);
  `clients/java/src/main/java/io/ioka/munarium/matrix/` (options and
  both clients); each client's README and tests; `clients/CHANGELOG.md`;
  `docs/ops/runbooks.md`.
- **Depends on.** M-09 (a TLS Matrix to test against), M-04 (the client
  crate).
- **Work.** `mxctl`: the default of `MUNARIUM_MATRIX_URL` becomes
  `https://localhost:8180` (today `http`, `main.rs:47,79`), and
  `MUNARIUM_MATRIX_CA_BUNDLE_FILE` adds trust anchors. Each client gains
  one option, a CA bundle file, added to the platform's default trust:
  the Rust client, which today calls `reqwest::Client::new()`
  (`lib.rs:86-90`); Python, which builds its own `httpx.Client`
  (`_client.py:331`); Java, which builds its own `HttpClient`
  (`MatrixClient.java:70`); and .NET, which keeps accepting a caller's
  `HttpClient` (`MatrixClient.cs:84-88`) and gains the option for the
  client it builds itself. No client gains an option that skips
  verification. An `http://` URL keeps working as written, because the
  caller chose it. Automation that calls Matrix is covered by the
  runbook's note and the upgrade notes.
- **Acceptance.** Against a Matrix that serves a certificate from a
  generated CA, `mxctl` and each client fail without the bundle and
  succeed with it. The examples and READMEs use `https://`.
- **Tests.** In each language, against a local TLS stub: trusted with the
  bundle; **untrusted certificate refused** without it; **wrong host name
  refused**. Conformance runs once over TLS.
- **Docs.** As listed.

### Lens units

#### L-01: version in readiness, and Lens 1.6.0

- **Repository.** `iokaio/munarium-lens`.
- **Files.** `src/lib.rs` (the `/readyz` body), `Cargo.toml`,
  `CHANGELOG.md`, `docs/reference/endpoint-profile.md`, the README's
  section on using Lens with Server.
- **Acceptance.** A ready `/readyz` carries `version`. The 503 body is
  unchanged. Existing clients that ignore unknown fields are unaffected,
  shown by the existing Server probe passing against it.
- **Tests.** A route test.

#### L-02: Lens TLS listener

- **Repository.** `iokaio/munarium-lens`.
- **Files.** New `src/tls.rs`; `src/lib.rs` (`serve_with`,
  `lib.rs:633-674`); `src/config.rs`; `Cargo.toml` and `Cargo.lock`;
  `deny.toml`; `THIRD_PARTY_NOTICES.md`; `tests/common/mod.rs` and a new
  `tests/tls.rs`; `.gitignore`; `CHANGELOG.md`, `README.md`,
  `DOCKERHUB.md`, `docs/ai/configuration.md`, `docs/ai/docker.md`,
  `docs/operations/serving.md`, `docs/reference/endpoint-profile.md`; any
  release or smoke script that calls the listener.
- **Depends on.** L-01 (the same files). It does not change L-01's scope.
- **Work.** `LENS_TLS`, `LENS_TLS_CERT_FILE` and `LENS_TLS_KEY_FILE`, read
  with the rest of the configuration (`config.rs:261-390`). A TLS acceptor
  in front of the existing router: rustls with the ring provider through
  `tokio-rustls`, pinned exactly like the crate's other dependencies, and
  ALPN `http/1.1`, since axum is built with `http1` only
  (`Cargo.toml:12`). The dependency policy changes with it: `deny.toml`
  today bans `rustls`, `rustls-webpki` and `ring` (`deny.toml:80-83`).
  This unit removes those three bans and rewrites the comment above them.
  It keeps the bans on OpenSSL, `native-tls`, `aws-lc-rs`, `aws-lc-sys`,
  `reqwest`, `ureq` and `webpki-roots`, so Lens gains a listener and still
  has no HTTP client and no root store
  (settled as [Q20](#open-questions)). The bearer rule for a non-loopback listener
  (`lib.rs:644-650`) is unchanged, and so is the route set. A startup
  warning when `LENS_TLS=disabled`.
- **Acceptance.** With TLS enabled and valid files, all five routes answer
  over TLS and a plain HTTP request is not answered. With no certificate
  and no opt-out, Lens exits with an error that names the setting, before
  it loads a model and before it prints "Lens listening". `LENS_TLS=disabled`
  serves plain HTTP as 1.5.3 does. The static image still builds for both
  architectures and links no OpenSSL. `cargo deny check` passes with the
  three bans removed and every other ban in place.
- **Tests.** With certificates generated per run (`rcgen` as a
  development dependency):
  - handshake, `/healthz` and an authenticated `/readyz` over TLS;
  - **no fallback**: plain HTTP to the TLS port is not answered;
  - **startup**: missing certificate, missing key, unreadable file, not
    PEM, mismatched pair, unknown value, `disabled` plus a certificate
    setting;
  - the existing suites run with the explicit opt-out, unchanged;
  - from Server's side, in S-13 and the integration tier: **untrusted
    certificate refused** and **wrong host name refused** against a real
    Lens.
- **Docs.** As listed.

### Client unit

#### C-01: clients for the new routes, and 1.6.0

- **Files.** `clients/server-api.json` (generated), each SDK's report and
  provider modules, conformance suites, `clients/compatibility.json`, the
  four version declarations and each `TARGET_SERVER_VERSION` constant.
- **Depends on.** S-05, S-13, S-23.
- **Work.** Methods for `console-actions`, `inference-status` and the
  inference report on REST and gRPC in Python, Rust, .NET and Java.
  **Client CA trust:** Server's listener serves TLS by default, so each
  SDK gains one option, a CA bundle file, applied to both planes and added
  to the platform's default trust. Today the REST transports build their
  own client (`clients/python/src/munarium_client/rest.py:223`,
  `clients/rust/munarium-client/src/rest.rs:149`,
  `clients/dotnet/src/Ioka.Munarium.Client/RestTransport.cs:56`,
  `clients/java/src/main/java/io/ioka/munarium/client/rest/RestTransport.java:110`)
  and the gRPC transports use default roots only
  (`clients/python/src/munarium_client/grpc_transport.py:127`,
  `clients/rust/munarium-client/src/grpc.rs:74`,
  `clients/dotnet/src/Ioka.Munarium.Client/GrpcTransport.cs:69`,
  `clients/java/src/main/java/io/ioka/munarium/client/ServerApiTransport.java:74`).
  No SDK gains an option that skips verification. An `http://` endpoint
  keeps working as written.
  `target_server` becomes `1.6.0` and `supported_server` becomes
  `["1.6", "1.5"]`, which `clients/check_compatibility.py` requires.
- **Acceptance.** `py clients/check_compatibility.py` passes. Conformance
  runs the new scenarios on both planes, once against a TLS Server with a
  generated CA and once against a Server with the opt-out. In each
  language, an untrusted Server certificate and a certificate for another
  host name are refused on REST and on gRPC, and accepted with the bundle
  and the right name. The API change is additive; the compatibility note
  says so, and says that the Server default is now HTTPS.

### Demo unit

#### D-01: demo repository

- **Repository.** The demo repository, after the three images are
  published.
- **Work.** Move the Compose files to 1.6.0 images; drop the Matrix console
  port and link; point the walkthrough at Server's console; add the
  optional proxy sign-on profile with a local test issuer. The demos run
  with TLS: a one-shot `tls-init` service writes the set to a volume, each
  service mounts its leaf and key, the service URLs are `https://`, and
  the .NET, Python and Rust demo programs pass `ca.crt` through the new
  client option. The walkthrough shows how to trust `ca.crt` in a browser
  and how to swap in corporate certificates. HTTPS end to end is the
  demo's default and only configuration: no demo sets an opt-out, and no
  certificate or key is committed.

## Waves

Units in one wave do not edit the same files, except where a unit states a
one-line overlap. A wave starts when its dependencies have merged.

| Wave | Server | Matrix | Other |
|---|---|---|---|
| 0 | — | — | X-01 |
| 1 | S-01, S-02, S-03, S-04, S-18, S-22, S-23 | M-01, M-03 | L-01 |
| 2 | S-05, S-06, S-08, S-13 | M-02, M-04, M-09 | L-02 |
| 3 | S-07, S-09, S-10, S-14, S-16 | M-05, M-10 | C-01 |
| 4 | S-11, S-12, S-15, S-17 | M-06 | — |
| 5 | S-19, S-20 | — | Q-01 |
| 6 | S-21 | M-07, M-08 | D-01 after publication |

There are 39 units in seven waves (0 to 6). The five transport units join
existing waves: S-22 and S-23 in wave 1, M-09 and L-02 in wave 2, M-10 in
wave 3. L-01, M-01 and M-03, which are already running, keep their scope.

Each transport unit lands before what depends on it. S-22 is in wave 1
because S-06, S-08 and S-13 build their clients with it in wave 2. S-23 is
in wave 1 because S-07 and C-01 need the listener in wave 3. M-09 and L-02
follow M-03 and L-01, which own the same files, and land before M-10, the
TLS integration stack (S-19) and Q-01. Until M-09 and L-02 merge, a stack
that mixes a 1.6 Server with them sets `MUNARIUM_OUTBOUND_TLS=optional`
explicitly; from wave 3 the integration stack sets no opt-out.

File ownership that decides the order:

- `dashboard/mod.rs`: S-01, then S-06, then S-07. S-09 and S-14 each change
  one route or nav line.
- `config.rs`: S-22 and S-23 each add a few lines in wave 1; the second to
  merge rebases. S-06 and S-08 follow in wave 2.
- `main.rs`: S-23, then S-07.
- `console_sessions.rs`: S-23, then S-06.
- `openai_compatible.rs`, `evidence_providers.rs` and `runbooks_api.rs`:
  S-22 only.
- `dashboard/inventory.rs`: S-04, then S-05, then S-09 (removal only), then
  S-15.
- `dashboard/monitoring.rs`: S-03, then S-16, then S-17.
- `rest.rs` and the OpenAPI document in Server: S-05 and S-13 each add
  routes; the second to merge regenerates.
- Matrix `rest.rs`: M-03, then M-02 and M-04 (M-04 adds one merge line and
  the `/version` fields), then M-05, then M-07.
- Matrix `config.rs` and `operator.rs`: M-03, then M-09. Matrix `lib.rs`
  and `grpc.rs`: M-09 only. `mxctl`'s `main.rs`: M-10, then M-06. The
  Matrix client crate: M-04, then M-10.
- Lens `src/lib.rs`, `Cargo.toml` and `src/config.rs`: L-01, then L-02.

**Riskiest unit: the identity chain, S-06 with M-03.** It spans three
processes, depends on real identity-provider behaviour, and every Matrix
action depends on it. Prototype it first as X-01. The second risk is S-08's
reliance on routes that M-04 has not yet merged; it is contained by
developing against the route table in this plan and the stub, and by the
OpenAPI presence test. The third is the transport default: once S-23,
M-09 and L-02 merge, every stack, script and guide that starts a container
without certificates or an opt-out stops working. Each of those units
therefore owns the stacks and scripts of its own repository, and the
[upgrade paths](#upgrading-transport) are tested, not only written.

## Test and qualification plan

| Layer | What | Where it runs |
|---|---|---|
| Unit | Verification, mapping, diff, charts, state renderers, form helpers, report queries, decode fixes | Each repository's normal test run |
| Store | New tables and columns on PostgreSQL and memory; old rows with new readers | Database-gated tests (explicit `--ignored` selection is preserved) |
| Handler | Every route: role, tenant, CSRF, plan, typed value, `view` | Router tests, as today |
| Page harness | Every page in every state against stubs (S-18) | Server test run |
| Contract | The management client against Matrix's OpenAPI at the pinned revision | The `contract.matrix` gate |
| Transport | Listeners, the outbound builder, startup validation and the certificate negatives, with certificates generated per run (S-22, S-23, M-09, M-10, L-02, C-01) | Each repository's normal test run |
| Integration | Server, Matrix and Lens (reference backend) in one disposable Compose project **with TLS everywhere and no opt-out**: a one-shot `tls-init` service generates the set for the run into a volume, and every URL between the services is `https://`. Each action end to end, both identity modes, request ids joined across products. | Local black-box tier on Docker Desktop; `--rm`, distinct project name, loopback ports; the volume is removed with the project |
| Integration, plaintext | One variant only: the same project with every opt-out set. It proves that the explicit settings work: the actions still work, each startup warning is logged, and the console shows the banner, the settings marks, the "needs attention" items and the Matrix notice. HTTPS end to end stays the default stack for every other run. | Same |
| Upgrade | Both [upgrade paths](#upgrading-transport) walked from a 1.5.3 stack, each step checked | Local, recorded in S-20's pull request |
| Browser | Playwright over the same stack: every page at 1440×900 and 390×844, console errors, no scripts; captures committed (S-19) | Local |
| Parity | The Matrix page map walked against the running stack (M-07) | Local, recorded in the pull request |
| Live sign-on | oauth2-proxy and the maintainer's identity provider (Q-01) | Local containers; secrets in ignored files |

**Negative authorization tests**, each required:

1. Plain `X-Forwarded-User`, `X-Forwarded-Email`, `X-Forwarded-Groups`,
   `X-Auth-Request-*` and `Remote-User` headers, with no token, grant
   nothing in Server and in Matrix.
2. Wrong issuer, wrong audience, expired, not yet valid, bad signature and
   unknown key id are refused in both products.
3. An unmapped identity is refused with a content-free 403.
4. A `view` session cannot POST any action.
5. An `ro` or `rw` static token cannot sign in.
6. Tenant A cannot read tenant B's Matrix sources, assets, jobs or journal,
   or B's inference endpoints, bindings or attempts.
7. An operator token without a service token, and a service token of role
   `ro` without an operator token, cannot write to Matrix.
8. A stale plan, a wrong typed value, a missing CSRF token and another
   session's CSRF token are each refused for every action.
9. A hidden action submitted directly is refused.
10. No secret marker appears in any page, log line or audit row.

**Negative transport tests**, each required. The first six are run in the
integration stack as well as in unit tests.

11. An untrusted certificate is refused: Matrix, then Lens, is restarted
    with a leaf from a second generated CA that is not in Server's
    bundle. The page reads "unreachable: certificate not trusted", the
    data plane fails closed, and the peer logs no authenticated request.
12. A wrong host name is refused: the peer serves a trusted certificate
    that does not list the name in Server's URL.
13. A plaintext URL is rejected: at startup for an environment setting, on
    apply for a provider configuration, at call time for a stored one, in
    Server and in Matrix, unless the outbound opt-out is set.
14. There is no fallback: with a peer's TLS broken in each of the ways
    above, a packet capture or the peer's access log shows no plaintext
    request from Server, and no token on the wire.
15. No listener serves plaintext without its opt-out: in each product, no
    certificate and no opt-out is a startup error, and a TLS port does not
    answer plain HTTP.
16. Forwarded-scheme headers change nothing in the console, on a plaintext
    listener and on a TLS one. A plaintext listener issues `Secure`
    cookies and HSTS exactly when `MUNARIUM_CONSOLE_PUBLIC_URL` is an
    `https://` origin, whatever the request's headers say.
17. Matrix refuses an untrusted Server certificate for the lockstep check
    and for its Server client.
18. `mxctl`, `mmctl` and every SDK refuse an untrusted certificate and a
    wrongly named one, and no client has a skip-verification option.
19. No certificate or key is tracked: the private-material scan and
    `git status --ignored` are clean after each test tier.

**Not run.** No cloud or cluster qualification. The fleet behaviour of
proxy sessions across replicas is covered by the existing two-replica
PostgreSQL session tests, extended to proxy sessions; the cluster run
stays deferred with the existing console-session receipts.

## Compatibility and versions

- **Versions.** Server (`server/Cargo.toml:29-30`), Matrix
  (`matrix:Cargo.toml:31`), Lens (`lens:Cargo.toml:3`) and the four clients
  move to 1.6.0 together. Matrix's lockstep target becomes 1.6.0.
- **A breaking deployment change: HTTPS is the default.** The release is
  still 1.6.0. A 1.5 deployment has no certificate and `http://`
  addresses, and with that configuration unchanged no 1.6.0 container
  starts: Server, Matrix and Lens each stop at startup with a message that
  names the missing certificate setting and the opt-out, and Server and
  Matrix also stop on an `http://` peer address. That is deliberate: the
  failure is at startup, where it is seen, and not a silent change of
  transport. An operator chooses one of the two paths in
  [upgrading transport](#upgrading-transport) before moving any image tag:
  HTTPS end to end, which the notes lead with, or the explicit plain HTTP
  opt-out.
- **Mixed versions during an upgrade.**

  | Server | Matrix | Result |
  |---|---|---|
  | 1.6 | 1.5 | Data plane unchanged. The Matrix group shows "needs 1.6.0". Matrix's own console still works. Matrix 1.5 serves plain HTTP only, so Server needs `MUNARIUM_OUTBOUND_TLS=optional`. |
  | 1.6 | 1.6 | Full console. |
  | 1.5 | 1.6 | Data plane unchanged. No operator UI for Matrix; use `mxctl`. This is why Server is upgraded first. Server 1.5 cannot trust a private CA, so Matrix needs `MUNARIUM_MATRIX_TLS=disabled`, or a certificate from a public authority. |

  Lens can be upgraded at any point. A 1.5 Lens has no `version` field and
  the page shows "version not reported". A 1.5 Lens serves plain HTTP
  only, and a 1.5 Server cannot trust a private CA, so the same two notes
  apply to that pair.
- **Wire contract.** The Matrix consumer contract version is unchanged.
  The management API is additive. `PromoteRequest.actor` being ignored for
  operator callers is a behaviour change, called out in Matrix's notes.
- **Server API.** Three additive routes, each with a generated gRPC twin
  and client methods. No existing route changes shape, except that the
  endpoints report may gain a field. `POST /v1/providers` refuses an
  `http://` `openai-compatible` endpoint unless `MUNARIUM_OUTBOUND_TLS=optional`.
- **Clients and tools.** `mmctl` and `mxctl` default to `https://`. Every
  SDK and Matrix client gains a CA bundle option. Existing code that
  passes an explicit `http://` address keeps working against a listener
  that has opted out.
- **Console cookie.** On a TLS listener the session cookie takes the
  `__Host-` name, so existing console sessions end at the upgrade and
  operators sign in again.
- **Removed.** Matrix `/admin` and `MUNARIUM_MATRIX_ADMIN`; Server's use of
  `MUNARIUM_MATRIX_ADMIN_URL`. Each is in the upgrade notes.
- **Defaults.** `MUNARIUM_CONSOLE_AUTH=token`, bootstrap off, operator auth
  off in Matrix. An upgraded deployment that changes no setting other than
  transport keeps its sign-in and gains the Matrix pages in
  shared-credential mode once the console service token is set. Transport
  is the exception: TLS on and outbound TLS required are the defaults.
- **Migrations.** Four in Server and two in Matrix, all additive with
  nullable columns or new tables. Rolling back the binaries to 1.5 follows
  each product's existing rule for unknown migrations; the upgrade guides
  restate it.

### Upgrading transport

The upgrade guides in the three repositories carry these steps, in this
order: HTTPS end to end first, because many enterprises forbid plaintext
behind the load balancer, and plain HTTP second, as the exception a
deployment opts into explicitly. Both paths are walked in the upgrade test
tier. Settings are added in the same change that moves a container's image
tag, so nothing depends on a 1.5 binary accepting a 1.6 setting.

**Path A: HTTPS end to end. The recommended path.** Every container
serves TLS, every call between them is verified, and the load balancer or
ingress re-encrypts to Server and trusts the same CA. A corporate CA is
the expected choice; the generated set works the same way.

The two ends of a connection are configured in different containers, so a
connection cannot change sides one at a time without a gap. Choose one of
two ways.

*A1. One maintenance window.* The shortest route.

1. **Certificates.** Obtain corporate certificates whose names cover the
   host names in the service URLs, or generate a set with
   `munarium-server tls-init` from the 1.6.0 image. Mount each service's
   certificate and key, and the CA file.
2. **Stop** Server, Matrix and Lens.
3. **Lens.** Set `LENS_TLS_CERT_FILE` and `LENS_TLS_KEY_FILE`, move to
   1.6.0, start.
4. **Matrix.** Set `MUNARIUM_MATRIX_TLS_CERT_FILE`,
   `MUNARIUM_MATRIX_TLS_KEY_FILE` and `MUNARIUM_MATRIX_CA_BUNDLE_FILE`,
   change `MUNARIUM_MATRIX_SERVER_URL` to `https://`, move to 1.6.0,
   start.
5. **Server.** Set `MUNARIUM_TLS_CERT_FILE`, `MUNARIUM_TLS_KEY_FILE` and
   `MUNARIUM_CA_BUNDLE_FILE`, change `MUNARIUM_MATRIX_BASE_URL` (and
   `MUNARIUM_MATRIX_CONTROL_URL`) to `https://`, move to 1.6.0, start.
   Then apply each inference endpoint configuration again with its
   `https://` address; until that is done, Server refuses the stored
   `http://` endpoint and lists it under "needs attention". If an endpoint
   page then says its last probe is no longer valid, run the probe again.
6. **Load balancer, ingress or proxy.** Point its upstream at `https://`
   and make it trust the CA
   ([proxy and ingress](integration.md#proxy-and-ingress)). Set the
   probes' scheme.
7. **Callers.** Change `mmctl`, `mxctl`, the SDK, Matrix-client and gRPC
   callers, and any automation, to `https://` with the CA file.
8. **Check.** No startup warning about transport, no banner, no transport
   item under "needs attention", and each settings page shows TLS enabled
   with every file present. Operators sign in again, because the cookie's
   name changes.

*A2. Staged, without one long window.* The upgrade to 1.6.0 and the change
of transport are separated by temporary opt-outs, which the last step
removes. Each step can be undone by restoring the previous settings.

1. **Upgrade with temporary opt-outs.** Follow path B, steps 1 to 3. The
   console shows the banner and the "needs attention" items until step 7
   here; that is the reminder that the work is not finished.
2. **Certificates and trust.** Mount the certificates, keys and CA file.
   Set `MUNARIUM_CA_BUNDLE_FILE` on Server and
   `MUNARIUM_MATRIX_CA_BUNDLE_FILE` on Matrix, and restart each. This is
   harmless while the peers are still plaintext.
3. **Lens.** Set its certificate and key, remove `LENS_TLS=disabled`,
   restart. Then apply each inference endpoint configuration again with
   its `https://` address. Between the two, inference calls fail and
   bindings follow their fallback policy. To avoid the gap, start a second
   Lens with TLS beside the first, switch the configurations, then retire
   the first.
4. **Matrix.** Set its certificate and key, remove
   `MUNARIUM_MATRIX_TLS=disabled` and restart Matrix. In the same short
   window change Server's `MUNARIUM_MATRIX_BASE_URL` (and
   `MUNARIUM_MATRIX_CONTROL_URL`) to `https://` and restart Server.
   Between the two restarts evidence calls fail closed and the Matrix
   pages read "unreachable". Change `mxctl`, the Matrix clients and any
   automation to `https://` with the CA file.
5. **Server's listener.** Set its certificate and key, remove
   `MUNARIUM_TLS=disabled` and restart Server. In the same short window:
   change Matrix's `MUNARIUM_MATRIX_SERVER_URL` to `https://` and restart
   it; re-point the load balancer, ingress or proxy as in A1 step 6; set
   the probes' scheme; change `mmctl`, the SDK callers and the gRPC
   callers. Replicas behind one address must change together, because a
   load balancer cannot mix the two.
6. **Close the opt-outs.** Remove `MUNARIUM_OUTBOUND_TLS=optional` from
   Server and `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` from Matrix, and
   restart each. If Server does not start, an environment address is
   still `http://` and the message names it. If an inference endpoint is
   now refused, its stored address is still `http://`; "needs attention"
   lists it.
7. **Check**, as in A1 step 8.

**Path B: plain HTTP, by explicit opt-out. The exception.** For a
deployment that has decided to run without TLS between its containers,
whether or not a load balancer terminates TLS in front. Transport does not
change, so the existing upgrade order holds. Every setting below is an
explicit statement of that decision, one per container.

1. Lens: add `LENS_TLS=disabled`, move to 1.6.0.
2. Server: add `MUNARIUM_TLS=disabled` and `MUNARIUM_OUTBOUND_TLS=optional`,
   move to 1.6.0. Without the first, Server does not start. Without the
   second, it does not start while `MUNARIUM_MATRIX_BASE_URL` is `http://`,
   and it refuses each stored `http://` inference endpoint. If a load
   balancer, ingress or proxy serves the console over HTTPS in front, also
   set `MUNARIUM_CONSOLE_PUBLIC_URL` to its `https://` origin: cookies are
   then `Secure`, HSTS is sent, and the banner reads "TLS terminated
   upstream". Operators sign in again once, because the cookie's name
   changes.
3. Matrix: add `MUNARIUM_MATRIX_TLS=disabled`, and
   `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` if `MUNARIUM_MATRIX_SERVER_URL`
   or the operator issuer is `http://`. Move to 1.6.0.
4. Expect, and check: one startup warning per opt-out, the banner on every
   console page, and the transport items under "needs attention". They
   stay for as long as the opt-outs do.

Nothing else changes: addresses stay `http://`, and probes, proxies,
`mmctl`, `mxctl` and SDK callers keep their configuration.

**A new deployment** follows the getting-started guide, which uses HTTPS
end to end: it generates the set with `tls-init` and sets no opt-out.

## Release plan

1. **Merge order.** Lens L-01 and L-02. Matrix M-01 to M-06, M-09 and
   M-10. Server through wave 5. Then Matrix M-07 and M-08. Then Server S-21, whose pin names the merged
   Matrix commit. Clients merge with Server.
2. **Publish order.** Lens 1.6.0, Matrix 1.6.0, Server 1.6.0 through the
   Server release workflow with the previous published image as baseline,
   then the clients through the clients publication repository. Each
   publication needs its own maintainer approval; this plan does not grant
   it.
3. **Docker Hub pages.** Update the three descriptions from each
   repository's tracked source (`server/CONTAINER.md`, Matrix
   `CONTAINER.md`, Lens `DOCKERHUB.md`): one console at Server's `/admin`,
   no Matrix console, the 1.6.0 digests, and, at the top of each, that the
   image serves HTTPS by default and needs a certificate and key or the
   explicit opt-out.
4. **Demo.** D-01, against the published digests.
5. **Announce** in each changelog and history page. Each changelog entry
   for 1.6.0 leads with the transport default and links the upgrade
   steps.

### What makes the release ready

- Every [success criterion](README.md#success-criteria) holds.
- Every unit is merged with its acceptance criteria checked by a reviewer
  who did not write it.
- The defect register has a passing regression test per row.
- The screenshot set and the parity record are reviewed.
- Q-01's receipt is committed, from a run with TLS on every connection.
- The integration stack passes with TLS everywhere and no opt-out, and
  again with every opt-out set.
- Every negative transport test passes in the product it names: untrusted
  certificate, wrong host name, plaintext URL, no fallback, no plaintext
  listener without its opt-out, and forwarded-scheme headers ignored.
- Both upgrade paths have been walked from a 1.5.3 stack and recorded.
- No certificate or key is tracked in any repository, and no product,
  client or example has a way to skip certificate verification on its own
  product connections. Certificate settings inside an operator-supplied
  source connection string are a user-determined override
  ([Q23](#open-questions)), and the ops listeners stay plain HTTP
  ([Q19](#open-questions)).
- Required CI is green on the exact release commits, and the Server pin
  names a merged Matrix commit.
- The upgrade guides are published in all three repositories, and each
  opens with the transport change.
- The open questions below are answered by the maintainer, or the
  recommended answers are accepted.

## Open questions

### Settled on 7 December 2026

The maintainer decided these. They are not open, and units implement them
as written in [transport security](integration.md#transport-security).

| # | Decision |
|---|---|
| T1 | **HTTPS is the default everywhere.** Every listener of Server, Matrix and Lens serves TLS by default, and every call between the products uses HTTPS by default: Server to Matrix on the data plane and the management client, Server to Lens and to any other `openai-compatible` endpoint, and Matrix to Server. |
| T2 | **Plain HTTP only by an explicit setting in the container's own configuration.** One setting per container covers its own listeners: for Server the REST API, direct gRPC and the console; for Matrix and Lens their listeners. With the setting absent, a missing or unreadable certificate is a startup error. Nothing falls back from HTTPS to HTTP. |
| T3 | **Outbound is separate from the listener.** Server has its own explicit setting to accept `http://` Matrix or inference targets, and without it such a target is a configuration error. Matrix has the same for its calls to Server. The settings are named consistently. |
| T4 | **The console follows Server's one listener.** On HTTPS it uses `Secure` cookies and HSTS. On plain HTTP it uses cookies without `Secure`, sends no HSTS, shows a banner on every page, and raises a "needs attention" item. There is no separate console listener. |
| T5 | **No forwarded header decides anything.** `X-Forwarded-Proto` and similar headers are never used for a security decision. |
| T6 | **An opt-out is visible.** A startup warning in each product, the effective-configuration pages, a "needs attention" item, and a note on the Matrix pages when an operator token is forwarded over plain HTTP. |
| T7 | **Self-signed by default, replaceable.** A deployer replaces the generated certificates with corporate ones by swapping files, pointing the trust bundle at the right CA and restarting, with no code change. |
| T8 | **Callers verify.** The certificate chain and the host name are verified against the system roots plus an optional configured CA bundle file. There is no skip-verification mode and no loopback exception. |
| T9 | **One documented way to generate certificates:** a small CA and leaf certificates whose names cover `matrix`, `lens` and `localhost`, for Docker Compose and Docker Desktop. Certificates and keys are never committed, and tests generate their own per run. |
| T10 | **No mutual TLS in 1.6.0.** Service tokens and operator tokens remain the authentication. Rotation is replacing the files and restarting, because all three products read configuration at startup. |
| T11 | **Matrix's other callers use HTTPS and can trust a custom CA:** `mxctl`, the Rust, Python, .NET and Java clients, and automation (unit M-10). The Server SDKs and `mmctl` get the same (C-01, S-23). |
| T14 | **HTTPS at a load balancer with plain HTTP behind it is a supported, documented deployment,** presented as the opted-in exception (T15). The console's public URL setting states an `https://` origin. Server then sets `Secure` cookies and HSTS, builds redirects and sign-in links with `https`, and words the banner "TLS terminated upstream". It is done by configuration; `X-Forwarded-Proto` is still never read. Server had no such setting, so `MUNARIUM_CONSOLE_PUBLIC_URL` is new. |
| T15 | **HTTPS end to end leads.** Many enterprises forbid plaintext behind the load balancer, so the deployment guide and the upgrade notes lead with HTTPS end to end: the load balancer or ingress re-encrypts to each container and trusts a corporate CA. TLS terminated at the load balancer with plain HTTP behind it is presented second, as the explicitly opted-in exception. The Docker Desktop test stack and the demo use HTTPS end to end by default, and a single plaintext variant proves that the explicit settings work. |
| T12 | **Both proxy paths are documented:** re-encrypting to an HTTPS Server with the upstream CA trusted, and a plaintext Server behind a proxy or ingress that terminates TLS, when the deployment opts out. Skipping upstream verification is never recommended. |
| T13 | **The release is still 1.6.0.** The default is a breaking deployment change, and the upgrade notes give both paths in order. |

The maintainer also settled five questions this plan had raised about
transport, each as recommended, and confirmed two test runs. They keep
their question numbers, because the transport text refers to them.

| # | Question | Settled answer |
|---|---|---|
| Q18 | "System roots": the operating system's store, or the compiled-in public roots Server and Matrix use today? `reqwest` with `rustls-tls` resolves to `webpki-roots`, not the OS store. | **The compiled-in public roots, plus the configured bundle.** Public endpoints behave exactly as in 1.5, and a private CA has one documented route, the bundle. 1.6.0 does not read the OS store. |
| Q19 | Do the ops listeners (Server 9090, Matrix 9190: health, readiness, metrics) follow the TLS setting? | **No. They stay plain HTTP, as a documented boundary.** They are unauthenticated by design and carry no credential and no tenant data. The guide and the settings page state the boundary. |
| Q20 | Lens's `deny.toml` bans `rustls`, `rustls-webpki` and `ring`, so a TLS listener needs a change to its dependency policy. | **L-02 lifts exactly those three bans and keeps every other ban,** so Lens gains a listener and still has no HTTP client and no root store. L-02 is not held; it starts in wave 2 after L-01. |
| Q21 | Does the outbound rule reach endpoints beyond Matrix, `openai-compatible` endpoints and the operator issuer: Ollama, S3-compatible object stores, Document Intelligence? | **Not in 1.6.0.** The outbound HTTPS rule does not cover Ollama, object stores or Document Intelligence. The settings page shows the scheme of each such address. |
| Q22 | Should the console warn before a certificate expires? | **Not in 1.6.0.** `tls-init` prints the dates and an expired certificate has its own reason on the page. |
| Q23 | May an operator turn off certificate verification inside a Matrix source connection string, such as SQL Server `TrustServerCertificate=true` or a warehouse driver's skip-verification setting? | **Yes, as a user-determined override.** Settled by the maintainer on 8 December 2026 after release check R-01. Matrix passes the operator's connection string to the driver unchanged and documents the setting as the operator's responsibility. Matrix's own product connections (Server and the operator issuer) still have no way to skip verification. |
| T16 | Which plaintext runs remain besides the single integration variant (T15)? | **Two, both kept:** the Q-01 second pass on the load-balancer pattern, and the C-01 conformance run against a Server with the opt-out. |
Three choices inside those decisions were left to this plan. Each is
justified where it is specified, and the maintainer can change any of them
without reopening a decision above:

- the setting names and values ([listeners](integration.md#listeners),
  [outbound](integration.md#outbound-calls-and-trust));
- one CA bundle setting per product, covering all of that product's peers,
  and not one per peer;
- the generation mechanism: the `munarium-server tls-init` subcommand, and
  not a script or an `openssl` sequence
  ([certificates](integration.md#certificates-generated-by-default-replaceable)).

### Still open

Each has a recommended answer. Work proceeds on the recommendation unless
the maintainer decides otherwise.

| # | Question | Recommendation |
|---|---|---|
| Q1 | Identity pass-through: forward the operator token, or a Server-signed delegation? | Forward the operator token (option a). Keep delegation as a later option for deployments where Matrix cannot reach the issuer. |
| Q2 | Should Matrix require a service token in addition to the operator token? | Yes. An ID token alone should not be a Matrix credential. |
| Q3 | Are Matrix writes allowed under token sign-in? | Yes, with a Matrix `rw` token typed per action and a visible shared-credential notice, as the Matrix console worked in 1.5.3. `MUNARIUM_CONSOLE_MATRIX_SHARED=disabled` turns it off. |
| Q4 | First-run bootstrap: on by default or opt-in? | Opt-in. |
| Q5 | View-only roles in proxy mode? | Yes: `mgmt` and `view`. |
| Q6 | Can token sign-in be disabled in proxy mode? | Yes, explicitly. Break-glass stays the default. |
| Q7 | Should any setting be editable from the console in 1.6.0? | No. Read-only effective configuration, plus actions on stored records that already have an audited operation. |
| Q8 | Should the console offer a form for inference binding? | No in 1.6.0. Show the API call. Revisit with a structured editor. |
| Q9 | Should Server's console mapping also grant `rw` so that gate approval needs no typed token? | No in 1.6.0. It changes the separation between `mgmt` and `rw`; decide it on its own. |
| Q10 | When `MUNARIUM_MATRIX_ADMIN` is still set, warn or fail at startup? | Warn once and continue, so an upgrade does not fail on a leftover variable. |
| Q11 | Add `version` to Lens `/readyz`? | Yes. It is the only Lens change. |
| Q12 | Evidence, budget and lineage pages (review candidates 9 and 10)? | Defer. They are not needed for parity or for the three-product goal. |
| Q13 | Job cancel and retry for Matrix? | Not in 1.6.0. Matrix has no such operation, and adding one is a design of its own. |
| Q14 | Running a query document from the console? | Not in 1.6.0. Show the `mxctl` command. |
| Q15 | Is a matching mapping file in both products acceptable, or should Matrix fetch Server's? | Two files in one format, a shared mount documented, and the operators page showing both resolutions. Fetching would make Matrix trust Server for authorization, which option (a) avoids. |
| Q16 | Should the 1.5.3 Matrix journal value `admin-ui` be migrated? | No. History is not rewritten. Readers accept the old and new values. |
| Q17 | Release baseline if 1.5.4 is not yet published when S-21 runs? | Use the latest published image, 1.5.3, and say so in the release notes. |
