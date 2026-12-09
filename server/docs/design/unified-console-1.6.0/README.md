<!-- SPDX-License-Identifier: Apache-2.0 -->
# Unified operator console: the 1.6.0 plan

Status: proposed for maintainer review. This is the implementation plan for
Munarium 1.6.0. It is written so that an implementer can pick up any work
unit without other context, and so that a reviewer can check each unit
against stated acceptance criteria. It contains no product code.

## The decision this plan implements

Munarium 1.6.0 ships Server, Matrix and Lens together.

- **The Server console (`/admin`) becomes the single operator UI** for
  Server, Matrix and Lens: options, settings, configuration, monitoring and
  operational actions.
- **Matrix's own `/admin` console is removed in 1.6.0**: code, routes,
  assets, tests, documentation and the `MUNARIUM_MATRIX_ADMIN` setting. The
  Server console reaches parity with every Matrix console capability that is
  still needed, including the contract author loop. `mxctl` is the documented
  fallback when Server is down.
- **Lens gets no UI.** Server shows and monitors it.
- **Sign-in** is proxy single sign-on through an authenticating OIDC proxy,
  per the [console proxy sign-on record](../console-proxy-sign-on.md), plus
  token sign-in improvements.
- **Operator identity reaches Matrix.** Matrix authorizes and audits each
  action per person. Server does not act on Matrix through one shared
  management token for everyone.
- **HTTPS is the default between the products and on every listener.**
  Added by the maintainer on 7 December 2026. Server, Matrix and Lens each
  serve TLS from a certificate and key file, and Server and Matrix verify
  the certificate chain and host name of what they call, against the
  built-in roots plus an optional CA bundle. A generated self-signed set
  is the default and corporate certificates replace it by swapping files.
  Plain HTTP remains possible, for a deployment that runs everything on
  one cluster or host, only through an explicit setting in each container
  that uses it, and the console then says so on every page. The guides,
  the test stack and the demo lead with HTTPS end to end, the load
  balancer or ingress re-encrypting to each container. HTTPS at a load
  balancer with plain HTTP behind it is the supported exception: the
  console's configured public URL keeps its cookies `Secure` and HSTS on.
  No forwarded header decides any of this. Nothing falls back from HTTPS
  to HTTP. This is a breaking deployment change within
  1.6.0: an unchanged 1.5 configuration does not start, and the
  [upgrade steps](work-breakdown.md#upgrading-transport) give both ways
  forward.

The 1.5.4 release carries only the `serde_json` 1.0.157 fix. It is outside
this plan, except that 1.6.0 builds on it and uses it as the release
baseline.

## Pages of this plan

The [console screenshot index](../server-ui-1.6/screenshots/README.md) lists
the browser captures.

| Page | Contents |
|---|---|
| This page | Goals, sources, navigation, the page map, the main decisions in brief |
| [Page specifications](pages.md) | Shared page rules, the action catalogue, and one specification per page |
| [Settings and configuration](settings.md) | Every Server, Matrix and Lens setting, and which are viewable, editable or deploy-time |
| [Integration, sign-in and security](integration.md) | The Matrix management client, identity pass-through, Matrix-side changes, Lens integration, sign-in, transport security, threat model and audit |
| [Work breakdown](work-breakdown.md) | Defects, the 39 work units, the seven waves, the test and qualification plan, compatibility and the upgrade steps, the release plan, the settled decisions and the open questions |
| [R-01 release checks](release-checks.md) | Local Docker qualification for the three 1.6.0 candidates |
| [Q-01 runbook](q01-runbook.md) and [receipt](q01-receipt.md) | Live Entra sign-on qualification and the local rehearsal |

## Sources

Every claim about current behaviour cites the code that was read. Three
checkouts were read on 2026-12-07:

| Repository | Revision | How paths are written here |
|---|---|---|
| `iokaio/munarium` (Server, clients) | `198d117` plus the two documentation commits of `docs/ui-plan-1.5.4` | Repository-relative, for example `server/src/munarium-server/src/charts.rs:311`. Where a section says "console paths", the prefix `server/src/munarium-server/src/` is omitted. |
| `iokaio/munarium-matrix` | `a4ed512` (source identical at `b73a408`, which adds documentation only) | Prefixed `matrix:`, for example `matrix:src/munarium-matrix-server/src/rest.rs:105` |
| `iokaio/munarium-lens` | `5e30703` | Prefixed `lens:`, for example `lens:src/lib.rs:601` |

The transport facts were read later the same day at Matrix `027d26f` and
Lens `bb0a121`, each repository's `origin/main`. Matrix's source is
identical at both revisions, and Lens differs in two lines of `Cargo.toml`,
so the line numbers hold.

The inputs are the two 1.5.3 console reviews and the sign-on record:

- [Server 1.5.3 console review](../console-ui-1.5.4/README.md);
- [Matrix 1.5.3 console review](https://github.com/iokaio/munarium-matrix/blob/docs/unified-console-plan-1.6.0/docs/design/console-ui-1.5.4/README.md)
  (on an unmerged branch; the link is pinned to the merge commit once it
  lands);
- [console proxy sign-on](../console-proxy-sign-on.md), updated with this
  plan and now a 1.6.0 record.

Line numbers will drift. An implementer confirms each cited location before
changing it and reports any difference in the pull request.

## Goals

1. One console. An operator signs in once at Server's `/admin` and can
   observe and operate Server, Matrix and the enrolled inference endpoints.
2. Parity. Every Matrix console capability that is still needed has a home in
   the Server console before the Matrix console is deleted. The
   [page map](#page-map) lists each one, and the four that are dropped, with
   reasons.
3. Individual identity. With proxy sign-on, every console action is recorded
   against a person in Server, and every Matrix action is authorized and
   journaled by Matrix against that same person.
4. Defects closed. Every defect in the two 1.5.3 reviews is fixed and named
   in a work unit ([defect register](work-breakdown.md#defect-register)).
5. Honest states. Each page distinguishes not configured, unreachable,
   refused, empty and error, and never shows a failed read as "none".
6. No weakened check. No existing authorization, tenant, capability, CSRF or
   audit rule is relaxed.
7. Encrypted by default. Every connection between the products, and every
   listener, uses TLS unless a container's own configuration explicitly
   says otherwise, and an opt-out is visible in the console.

## Non-goals

- A native OIDC client in any product. The proxy does the browser flow.
- A Lens UI, a Lens management API, or runtime changes to Lens settings.
- Editing restart-bound or security-sensitive settings from the console
  ([settings](settings.md#the-model)).
- New console pages for sealed evidence, budgets and lineage (candidates 9
  and 10 of the Server review). They stay candidates for a later release.
- Creating collections, ingesting documents, or applying runbooks, shapes
  and provider configurations from the console. These stay on the API and
  `mmctl`, as the console already states.
- A change to the Matrix consumer wire contract. If a unit turns out to need
  one, it goes through the documented publisher and pin workflow.
- Cloud or cluster qualification. All tests run on disposable local
  containers.
- Mutual TLS between the products, certificate reload without a restart,
  and expiry monitoring. Tokens stay the authentication.
- Any work in `munarium-platform`.

## Success criteria

The release is ready when all of these hold. Each is checked by a named unit
or by the [release gate](work-breakdown.md#what-makes-the-release-ready).

1. Every row of the [page map](#page-map) is implemented or recorded as
   dropped, and the page-test harness renders every page in every state it
   specifies.
2. With proxy sign-on, an action taken in the console appears in Server's
   console action log and in the Matrix journal with the same request id and
   the same operator subject.
3. A request that carries only `X-Forwarded-User`, `X-Forwarded-Email` or a
   similar plain header is refused by Server and by Matrix.
4. An operator mapped to tenant A cannot read or change tenant B's Matrix or
   inference data through the console. A negative test proves each.
5. Every defect in the register has a regression test that fails without the
   fix.
6. The Matrix image contains no `/admin` route, and its upgrade notes say so.
7. `mxctl` covers every Matrix operation the console performs.
8. Screenshots of every page at 1440×900 and 390×844 are committed and
   reviewed.
9. Live sign-on qualification with oauth2-proxy and a real identity provider
   has passed, with a receipt that names no account or domain.
10. Server, Matrix, Lens and all clients report 1.6.0.
11. The integration stack runs with TLS on every connection and no
    opt-out. In each product an untrusted certificate, a wrong host name
    and a plaintext address are refused, with no fallback, and no listener
    serves plain HTTP without its explicit setting.
12. With every opt-out set, the stack still works, and the console shows
    the banner, the settings marks and the "needs attention" items.

## Navigation

The console keeps its two-level navigation: groups in the top row, pages as
sub-tabs (`NAV` at `dashboard/mod.rs:377-472`, console paths). 1.6.0 has
eight groups. `matrix` and `inference` are new. `overview` becomes
cross-product. `platform` gains settings. The existing lower-case vocabulary
stays.

| Group | Product | Pages (sub-tabs) |
|---|---|---|
| overview | all | overview · needs attention |
| traffic | Server | traffic · endpoints · usage |
| retrieval | Server | collections · tiered storage · build jobs · sessions |
| runbooks | Server | runbooks (with runbook, shape, chronology-rule and run viewers) |
| matrix | Matrix | status · sources · document sources · jobs · journal · verification · mappings · registry · author |
| inference | Lens and other endpoints | endpoints · bindings · providers |
| access and audit | all | tokens · audit trail · console actions · gate findings · MCP · console sessions · operators |
| platform | all | health · settings |

Each page header keeps the 1.5.3 context line (tenant, instance, store, read
time, `page_header` at `dashboard/mod.rs:546`) and adds the signed-in
operator and, on `matrix` and `inference` pages, the remote service's
version and the time it last answered.

## Page map

### Server console pages in 1.5.3

| # | 1.5.3 page | 1.6.0 home | Change |
|---|---|---|---|
| 01 | Login `/admin/login` | [Login](pages.md#login) | Guidance, proxy mode, bootstrap notice |
| 02 | Overview `/admin` | [Overview](pages.md#overview) | Cross-product tiles; chart fix; wider "needs attention" |
| — | (none) | [Needs attention](pages.md#needs-attention) | New: the full list across products |
| 03 | Traffic | [Traffic](pages.md#traffic-endpoints-usage) | Chart fix |
| 04 | Endpoints | [Endpoints](pages.md#traffic-endpoints-usage) | Grouped by route template |
| 05 | Usage | [Usage](pages.md#traffic-endpoints-usage) | Units on counts |
| 06 | Collections | [Collections](pages.md#collections) | Fewer columns, stacked at phone width |
| 07 | A collection | [Collection](pages.md#collection) | Index activation action; inference binding panel |
| 08 | Tiered storage | [Tiered storage](pages.md#tiered-storage-and-build-jobs) | Emphasis spacing fix |
| 09 | Build jobs, job | [Build jobs](pages.md#tiered-storage-and-build-jobs) | Explains in-process builds |
| 10 | Sessions | [Sessions](pages.md#sessions) | Chart fix |
| 11 | A session | [Session](pages.md#sessions) | Shows skipped collections and why |
| 12–15 | Runbooks, runbook, shape, run, approval | [Runbooks](pages.md#runbooks) | Decoded `@` in the API line; otherwise unchanged |
| 16–18 | Tokens, issue, revoke review | [Tokens](pages.md#tokens) | All scopes on the issue form |
| 19 | Audit trail | [Audit trail](pages.md#audit-trail-and-console-actions) | Overflow fix; one timestamp format |
| — | (none) | [Console actions](pages.md#audit-trail-and-console-actions) | New: who did what in the console |
| 20 | Gate findings | [Gate findings](pages.md#gate-findings-and-mcp) | Unchanged |
| 21 | MCP | [MCP](pages.md#gate-findings-and-mcp) | Unchanged |
| 22–23 | Console sessions, revoke review | [Console sessions](pages.md#console-sessions-and-operators) | Shows the operator and sign-in kind |
| — | (none) | [Operators](pages.md#console-sessions-and-operators) | New: the loaded identity mapping, read-only |
| 24 | Providers | [Providers](pages.md#providers), in `inference` | Moved; legend fix; links to endpoints |
| 25 | Health | [Health](pages.md#health) | Tile fix; effective configuration moves to settings |
| — | (none) | [Settings](pages.md#settings) | New: effective configuration of all three products |
| 26 | Matrix `/admin/matrix` | [Matrix status](pages.md#matrix-status) | Replaced by the `matrix` group |

No Server page is dropped.

### Matrix console pages in 1.5.3

| # | 1.5.3 Matrix page or capability | 1.6.0 home in the Server console | Notes |
|---|---|---|---|
| 01–02 | Login, wrong token | Dropped | Server's sign-in replaces it. Matrix keeps no browser session. |
| 03 | Overview | [Matrix status](pages.md#matrix-status) | Queue panel reads the fixed report; "not configured" replaces the misleading "drifted" |
| 04 | Sources | [Matrix sources](pages.md#matrix-sources) | Adds a status column |
| 05 | A source: YAML, checkpoints, recent syncs | [Matrix source](pages.md#matrix-sources) | Operational state above the YAML |
| 05, 15 | Probe, introspect, sync now | Actions on [Matrix source](pages.md#matrix-sources) | See the [action catalogue](pages.md#action-catalogue) |
| 06 | Runs and checkpoints | [Matrix jobs](pages.md#matrix-jobs) | Adds queued, running, failed and refused jobs |
| 07–08 | Journal, refusals filter | [Matrix journal](pages.md#matrix-journal) | Refusals now journaled; filters and paging |
| 09 | Verification, verify now | [Matrix verification](pages.md#matrix-verification) | Adds metric views and data views |
| 10–11 | Mappings, mapping; run, promote, demote | [Matrix mappings](pages.md#matrix-mappings) | Adds rollback and gate history |
| 12–13, 20 | Registry, asset, drift flag | [Matrix registry](pages.md#matrix-registry) | Adds DocumentSource and QueryDocument kinds |
| 14, 16–19 | Author: seed, validate, diff, export, apply in place | [Matrix author](pages.md#matrix-author) | Hunked diff, line numbers, export as a download |
| — | (no Matrix page) | [Matrix document sources](pages.md#matrix-document-sources) | New: status, skips, sync, reset-pass, denials |
| 21 | Phone width | Every page | Stacked tables under 640 px |
| 22 | Dark preference (absent in Matrix) | Every page | Server's dark theme applies |
| — | View-only mode (`x-munarium-admin-view-only`) | Kept | Server's view-only header and the new `view` role |
| — | rw token typed into every action form | Dropped in proxy sign-on; kept in token sign-in | In proxy sign-on the operator's own Matrix grant authorizes the action, and a review and typed confirmation replace the token box. Token sign-in keeps the typed token ([identity](integration.md#identity-pass-through)). |
| — | Raw store error text on pages | Dropped | Pages show a short operator message with the request id; detail stays in logs |
| — | Link from Server to the Matrix console (`MUNARIUM_MATRIX_ADMIN_URL`) | Dropped | There is no Matrix console to link to. The setting is ignored with a startup warning. |

Four capabilities are dropped: the Matrix login, the per-action token box
under proxy sign-on, raw store errors on pages, and the cross-console link.
Nothing an operator needs to observe, operate or configure Matrix is lost.

## The main decisions in brief

Each is specified on the linked page. Decisions the code could not settle
are also [open questions](work-breakdown.md#open-questions) with a
recommended answer.

| # | Decision | Where |
|---|---|---|
| D1 | The console stays server-rendered with zero JavaScript. The author loop, export download and auto-refresh all work without scripts, as they do in Matrix today. | [Shared rules](pages.md#shared-rules) |
| D2 | Server calls Matrix's management REST API over HTTPS. There is no crate or path dependency. | [Matrix client](integration.md#the-matrix-management-client) |
| D3 | **Identity pass-through: option (a).** Server forwards the operator's verified OIDC ID token on each Matrix call, and Matrix verifies it itself and applies its own mapping. Server stores no operator token. | [Identity](integration.md#identity-pass-through) |
| D4 | Token sign-in is the labelled shared-credential mode. Reads use a configured Matrix service token. Every Matrix write needs a Matrix `rw` token typed by the operator for that action. Pages carry a notice that actions are recorded against a credential, not a person. | [Identity](integration.md#shared-credential-mode) |
| D5 | Matrix advertises capabilities on `/version`. Server hides an action Matrix does not advertise and refuses to submit it. | [Discovery](integration.md#discovery-and-version-compatibility) |
| D6 | Settings are read-only effective configuration. 1.6.0 adds no console editing of environment-backed settings, because every one is read once at startup. Stored records keep their existing API. | [Settings](settings.md#the-model) |
| D7 | Server records every console action in a new `console_actions` table, with the operator, target, outcome and request id. The same request id goes to Matrix. | [Audit](integration.md#audit) |
| D8 | Proxy sign-on gains a `view` role. First-run bootstrap is opt-in. Token sign-in can be disabled only in proxy mode and only explicitly. | [Sign-in](integration.md#sign-in) |
| D9 | Lens gets one additive change: its version in `/readyz`. Server adds a free live check (`/readyz` and `/v1/models`) and records attempt latency. | [Lens](integration.md#lens-and-inference-integration) |
| D10 | The Matrix console is deleted in the last wave, after the Server pages pass a parity check against it. | [Unit M-07](work-breakdown.md#m-07-remove-the-matrix-console) |
| D11 | HTTPS by default on every listener and between the products, with certificate verification, a generated or corporate certificate set, and plain HTTP only by an explicit, visible setting per container. Settled by the maintainer. | [Transport security](integration.md#transport-security) |

## Riskiest part

The identity chain: proxy, Server verification, forwarding to Matrix, Matrix
verification, and the two mappings agreeing. It crosses three processes and
depends on how a real identity provider issues and refreshes ID tokens.
[Unit X-01](work-breakdown.md#x-01-identity-chain-prototype) prototypes it
first, before any page work depends on it.

The transport default is the riskiest part for an existing deployment, not
for the build. It is contained by failing at startup with a message that
names the setting, by the two tested upgrade paths, and by five units
(S-22, S-23, M-09, M-10 and L-02) that land before anything depends on
them. The plan has 39 units in seven waves.
