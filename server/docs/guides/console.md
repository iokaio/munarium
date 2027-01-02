<!-- SPDX-License-Identifier: Apache-2.0 -->
# Operator console

Open Server's `/admin` to operate Server, Matrix, and enrolled inference
endpoints from one console. The page header identifies the tenant, instance,
store, and read time. It also shows the operator, role, and sign-in kind
when the sign-in names them. Check the tenant before reviewing or submitting an
action. When a read fails, use the reason shown on the affected panel.
An empty result means the read succeeded and returned no rows.
Console help links open GitHub documentation in a new tab. Released
builds use the running Server's release tag.

## Sign in

In token mode, enter your Server management token at `/admin/login`.
For example, in a deployment entry of the form `token:tenant:mgmt`,
enter only the token. On a new PostgreSQL deployment with bootstrap
enabled, use the first-run token from the Server startup log within 24
hours. [First-run token sign-in](console-proxy-sign-on.md#first-run-token-sign-in)

In [direct OIDC mode](console-oidc.md), open the console, sign in at your
identity provider and select **Continue to the console**. Give the request ID
to the operator if sign-in fails.

In proxy mode, enter through your organization's sign-in page. The
operator map assigns your tenant and grants either `view` for reads or
`mgmt` for management. Each operation still checks its own authority.
If the console shows **stale sign-in**, use **Sign in again** and review
the action before submitting it again. Break-glass access uses
`/admin/login?token=1` on the protected route set up by your deployment
operator. After sign-out or revocation, choose **Sign in again** to
start a new authorization and restore access immediately. Reloading an
ended session keeps it refused even if the proxy refreshes its ID token.
[Proxy sign-on and recovery](console-proxy-sign-on.md#sign-out-and-revocation)

![Console signed-out page with a Sign in again link](../design/server-ui-1.6/screenshots/signed-out-1440x900.png)

*Choose **Sign in again** to start a new authorization after signing out.*

## Overview and needs attention

Open **Overview** to see Server store readiness and live replicas, Matrix
version compatibility and job counts, and inference readiness and attempts.
The Matrix and inference tiles each have a two-second read budget.

![Overview with Server, Matrix and inference status tiles](../design/server-ui-1.6/screenshots/overview-1440x900.png)

*The harbour tenant has one run awaiting approval and two collections without an active index.*

Choose **All attention items** to see the full list. A check marked
**unavailable** could not finish or return usable data.

![Needs attention page listing each check with its count](../design/server-ui-1.6/screenshots/needs-attention-1440x900.png)

*The red count marks recently failed Matrix jobs in the fixture.*

Each alert links to the relevant page. **Settings** identifies plaintext
listeners and optional outbound TLS. Check the affected Matrix or inference
page for a TLS failure reason. When Server's
public URL uses HTTPS and its own listener serves HTTP, the alert says
**TLS terminated upstream**. A stored HTTP inference endpoint under required
outbound TLS has its own alert linking to the endpoint.
**Certified answers withdrawn because their evidence changed** links to the
open review items. It appears only for an operator who may
[change review items](certified-answers.md#when-the-evidence-changes).

![Overview banner reporting that TLS terminates upstream](../design/server-ui-1.6/screenshots/plaintext-overview-1440x900.png)

*The banner flags the plain HTTP hop from the HTTPS proxy to Server.*

Use **Matrix jobs** for recent failures, refusals, and long queues.
Open a drifted asset's registry entry to compare versions. If Matrix omits
the asset kind, the alert links to the registry. **Operators** shows
the Matrix identity and mapping context for the current sign-in.
On **Inference endpoints**, check endpoint readiness and configured
models and dimensions. An enrollment with an invalid probe links to
the endpoint so you can run a current conformance probe.

Choose the overview's **Error rate** tile to open the audit trail filtered
to requests with status 400 or higher.

## Traffic

Use **Traffic** for request activity, **Endpoints** to find busy or failing
routes, and **Usage** for consumption. Endpoint totals group new REST
requests by route template, so individual collection or session IDs do
not each get their own row. Older records, gRPC, and MCP keep their
original grouping.

## Retrieval and runbooks

Open **Collections** to inspect indexes and their active versions. **Tiered
storage** describes storage use, and **Build jobs** shows queued builds.
Select a job to see how many [deferred documents](document-intelligence.md#isolated-pdf-extraction)
each listed index version omitted. If the version is unavailable, so is
the count. A successful job can still need a rebuild.
An in-process build does not create a build-job row. Use **Sessions** to
inspect a turn and its skipped collections. A turn written before 1.6
may have no recorded skip list.

Open **Runbooks** to inspect applied versions and their runs, shapes, and
chronology rules. To approve a waiting gate, review the step, type the run
ID, and enter a same-tenant Server `rw` credential for that submission.
Use the API or `mmctl` to create collections, ingest
documents, or apply Server definitions. [REST API](../api/rest.md)

### Plan a frozen evaluation

With `runbooks.read`, open a version in **Runbooks** and find **Plan a frozen
evaluation**. Enter the number of questions, the externally enforced extra
calls per turn and the maximum calls for the whole set. **Calculate** shows
the bound and the commands for that version. The three numbers appear in
the page address. Keep the question file and results on your computer.

Run [mmctl eval](evaluation-cli.md) locally with your own API credential
for this tenant. Follow progress in the terminal and open the offline HTML
report locally. The console does not read that report.
Closing the page or signing out leaves the local process running.

### Run an evaluation

Open **Evaluations** to upload a question file, start the run on this Server and
read its result. Server then stores the expected answers in PostgreSQL. Starting
needs `evaluation.start` and `token.issue`. [Evaluations in the
console](console-evaluations.md) explains the steps, the stored keys and the limits.

### Collections

Open **Retrieval → Collections** and choose a collection. Under **Index versions**,
review a built, inactive version to see the current active version, the selected version,
its build time, and its indexed document count. Type the collection ID and supply a
separate same-tenant Server `rw` credential to activate the version. The console
uses it for that submission in either sign-in mode. A change to the active
version requires a new review.
[Index activation API](../api/rest.md#route-map)

The **Inference binding** panel shows the bound endpoint, stages, prior index, and
revision. Review enrollment or rollback and type the collection ID to confirm.
Enrollment requires a current passing conformance probe. Both changes compare
the reviewed binding revision before writing. Rollback works with the endpoint down.
Use the API or
`mmctl inference bind <collection> binding.json` to create or change a binding.
[Inference endpoints](inference-endpoints.md)

## Matrix

Open **Matrix** in Server’s `/admin` console. The Matrix group reads the
signed-in tenant’s data from Matrix. The console shows which operator
Matrix resolved. In token sign-in mode the configured Matrix service
credential supplies the read authorization. [Matrix management setup](evidence-hierarchy.md#matrix-management-for-the-unified-console)

Remove the retired `MUNARIUM_MATRIX_ADMIN_URL` setting from the Server
deployment. Server logs a startup warning when it finds that setting.

| Page | What to check |
|---|---|
| **Status** | Compare Matrix and Server versions, check readiness, and see queue depth and the oldest job in each state. Review 24-hour activity and refusals, the Matrix budget ledger, and Server’s data-plane breaker and evidence reports. |
| **Sources** | Check the last sync and its outcome, the age of the latest checkpoint, and the last probe. Open a source for its checkpoints, sync history, jobs, registry drift flag, and applied YAML. |
| **Document sources** | Open a source and enter a vendor item ID to see its committed item status. Page through skips and pending denials. Open a query document to see the publication status of its slices. You can also run query documents from the console. |
| **Jobs** | Filter by queue, state, or source. Open a job for its recorded failure or refusal reason. Choose **Refresh every 10 s** on a job or the unfiltered list. From a filtered list, **Refresh all jobs every 10 s** returns to the unfiltered list. Refreshing leaves the console session expiry in place. |

![Matrix Sources list with the harbour fixture source](../design/server-ui-1.6/screenshots/matrix-sources-1440x900.png)

*The harbour register shows a refused sync and no checkpoint yet.*

Matrix 1.5.x shows an upgrade notice. A Matrix 1.6 operator uses Server's
console or `mxctl`. During a Server outage, for example, enqueue a
query-document slice with
`mxctl query-documents run <name> --slice <YYYY-MM-DD>`.
Use the appropriate tenant's Matrix token and choose the control or
query listener for the command. Operations that seal evidence or
update canon still need a reachable Server.
[Matrix operator runbooks](https://github.com/iokaio/munarium/blob/main/matrix/docs/ops/runbooks.md#operate-matrix-when-server-is-unavailable)

When a panel reports **unreachable**, check the host, the last successful
answer, and any displayed certificate reason. When Server forwards a proxy
sign-in token to a Matrix control address configured for plain HTTP, the
page shows a transport notice. [Proxy sign-on and trust](console-proxy-sign-on.md)

### Journal, verification, mappings, and registry

- **Journal.** Filter operations by kind, source, asset reference, refusals,
  start and end times, or request ID. Use RFC 3339 timestamps. **Older journal
  entries** keeps the current filters when requesting the next page. Correlated
  Server console requests link to the corresponding console action.
- **Verification.** Check when Matrix last verified a contract, metric view, or
  data view and how many checks passed or failed. The fingerprint identifies
  the definition associated with that verification.
- **Mappings.** Open a mapping to see the applied YAML, promotion state,
  configured thresholds, gate history, and recent jobs, including refusals.
  The panel shows up to 20 jobs for the mapping. It checks up to three pages
  of 50 reconcile jobs across the tenant and says when the scan limit leaves
  older jobs unchecked.
- **Registry.** Browse every stored version of data sources, document sources,
  contracts, query documents, metric views, data views, and mappings. Open a
  version to read its numbered YAML and compare it with the previous stored
  version. The comparison includes three lines of surrounding context.

![Matrix registry with stored asset versions](../design/server-ui-1.6/screenshots/matrix-registry-1440x900.png)

*The registry groups asset versions by kind and records when each version was applied.*

When Matrix supplies an asset kind in a drift entry, the registry flag applies
to that kind and version. Older Matrix versions and legacy journal records
can report drift with only a `name@version` reference. Every matching registry
asset then shows “drift reported for name@version; Matrix did not report the
kind.”

### Run a Matrix action

![Matrix Jobs page with queue and state filters](../design/server-ui-1.6/screenshots/matrix-jobs-1440x900.png)

*The job list shows the reason for each failure, such as a missing PostgreSQL publication.*

Open the source, document source, verification, or mapping page. Probe and
introspect run when you submit their form. Sync, verification, mapping runs,
and query-document slices open a review before you confirm. On **Matrix →
Document sources**, find the document under **Query documents**, choose a
`YYYY-MM-DD` date, and select **Review slice run**. The date defaults to
today in UTC. Confirm with **Run slice** after checking the reviewed
document version and date. The submission queues the slice and records
`matrix.querydoc.run` in **Console actions**.
Follow **Query document slices** on the result to inspect publication.

![Matrix source sync review with the target and confirmation control](../design/server-ui-1.6/screenshots/source-sync-review-1440x900.png)

*Check the source named in the review before confirming a sync.*

Reset, acknowledge, promote, demote, and rollback also ask you to type
the reviewed target. Enter a decision ID and optionally a reason for mapping
decisions. Promotion reviews the latest reconcile run. Demotion and
rollback review the active promotion. Reset reviews the current enumeration
pass. If the reviewed state changes, the console refuses the write. A
Matrix `stale_review` returns HTTP 409. Reopen the review and check the
current state before confirming again.

With proxy sign-on, Matrix verifies your ID token and applies its own tenant
and role mapping. Compare the two identities in **Operators**. In
shared-credential mode, enter a Matrix token with the role shown for each
action. Matrix checks the expected tenant and role on the request carrying
that token. HTTP 403 with `tenant_mismatch` means the credential resolved
to a different tenant. `tenant_unverified` means Matrix authentication is
disabled and the request requires a verified tenant. In proxy mode,
`operator_tenant_mismatch` means the operator grant and service bearer
resolve to different tenants. Check the tenant and credential on a refusal.
The result can show the acting Matrix principal. The review identifies
credentials sent over plain HTTP.

Controls depend on the capabilities advertised by the Matrix listener
that serves the action. Shared submissions require `expected-tenant`.
Running a query document requires `query-document-runs`. Reviewed mapping
decisions and Author apply require `conditional-decisions` and
`decision-id-correlation`. A `matrix_capability_missing` refusal means
Matrix does not advertise a required capability.
[Matrix API capabilities and tenant check](https://github.com/iokaio/munarium/blob/main/matrix/docs/api/rest.md)

The request ID on the result joins **Console actions** in Server to **Journal**
in Matrix. Sync and mapping run link directly to the jobs they queue.
If Server cannot reach Matrix before sending the write, the console returns
HTTP 502 and records the outcome as unreachable. If the write may have
reached Matrix and Server has no definitive result, the outcome is unknown.
Check the journal by request ID before trying again.
Server records the decision ID and any reason for mapping promote, demote,
and rollback. Matrix records the decision ID separately from the request ID
in its journal. To read both fields, run
`mxctl journal --request-id <request-id> --json`.

| Console action | Matrix role | Direct fallback |
|---|---|---|
| Probe or introspect a source | `rw` | `mxctl probe <source>` or `mxctl introspect <source>` |
| Sync a source | `rw` | `mxctl sync <source>` |
| Sync a document source | `rw` | `mxctl sync-documents <source>` |
| Run a query-document slice | `rw` | `mxctl query-documents run <name> --slice <YYYY-MM-DD>` |
| Reset document enumeration | `mgmt` | `mxctl reset-document-pass <source>` |
| Acknowledge a document denial | `mgmt` | `mxctl document-denials acknowledge <id>` |
| Verify a contract | `rw` | `mxctl verify <contract>` |
| Verify a metric view or data view | `rw` | `mxctl verify-view <view> --kind metricviews` or `--kind dataviews` |
| Run a mapping | `rw` | `mxctl reconcile <mapping>` |
| Promote a mapping | `rw` | `mxctl mappings promote <mapping> --decision <id> [--reason <text>]` |
| Demote or roll back a mapping | `rw` | `mxctl mappings demote <mapping> --decision <id>` or `mxctl mappings rollback <mapping> --decision <id>` |

#### Author assets

Open **Matrix → Author**. Choose a data source to seed a query contract,
load a stored asset version, or paste asset YAML. **Validate and diff**
shows Matrix findings and compares the draft with the latest applied
version. The editor accepts up to 256 KiB. Drafts travel with the form
between steps, so save a local copy before leaving the page.

![Matrix Author validation result and draft comparison](../design/server-ui-1.6/screenshots/matrix-author-validation-1440x900.png)

*Validate the draft and check the diff against the applied version before exporting or applying it.*

Seeding requires Matrix to have its Server URL configured. For the
connection and trust settings, see [Transport security](transport-security.md).

1. Select **Export for git** to download the YAML and its SHA-256 manifest.
   Save both files together if you want to verify the YAML with
   `sha256sum -c <file.yaml.sha256>`. Commit the YAML and apply it through
   the normal Git-managed workflow.
2. When Matrix advertises the capabilities for reviewed apply, expand
   **Review apply in place**, type the displayed `name@version`, and enter
   a decision ID and reason. A proxy
   sign-in needs a Matrix `rw` grant. With token sign-in, provide a Matrix
   `rw` token for the operation. If the latest version has changed since
   review, validate again and review the new diff.
3. Use the result page's request ID to find the operation in the Matrix
   journal. The Server console actions report records the decision ID and
   reason alongside the request ID. Server sends the reason in
   `X-Munarium-Decision-Reason` so Matrix builds that support the header
   can journal it. If the outcome is unknown, check the journal before retrying.
   A console apply flags drift on the registry version. Applying that
   version from git clears it.

[Console actions report](../api/rest.md#console-actions-report)

| Author operation | CLI equivalent |
|---|---|
| Seed from a source | `mxctl introspect <source> --draft` |
| Validate YAML | `mxctl validate -f <file.yaml> --remote` |
| Apply a version through the API | `mxctl apply -f <file.yaml>` |

### Limits

In 1.6, Server and its console manage one Matrix deployment through
`MUNARIUM_MATRIX_BASE_URL`. When that deployment splits query and control
roles, set `MUNARIUM_MATRIX_CONTROL_URL` to its control address. One Matrix
deployment can hold database data sources and document sources such as
Confluence together.

Support for managing several separate Matrix deployments, such as one
for databases and another for Confluence, is planned for 1.7.
[1.7 roadmap](../../../docs/roadmap/deployment.md#several-matrix-deployments-per-server)

## Inference

Open **Inference → Endpoints** to see configured OpenAI-compatible
endpoints, including Lens. Check credential presence, recent attempts
and failures, the last probe, and enrolled collections. Open an endpoint
to see live readiness and served models. Use **Check now** to refresh the
status or review and confirm a conformance probe. The readiness
check reports stage details when the endpoint exposes them. Lens 1.5
appears as **version not reported**.

Use **Bindings** to find the endpoint, model, and dimension assigned to
each collection and open its collection page. **Providers** lists provider
configurations and their costs. Lens configuration changes are made in
its deployment. [Inference setup](inference-endpoints.md)

## Access and audit

- **Tokens** lists issued access tokens and provides management-token
  operators with issue and revoke controls.
- **Audit trail** records API interactions. **Console actions** records
  console operations and sign-in activity with the outcome and request
  ID. Use the request ID to find a corresponding Matrix journal entry
  when Matrix provides one.
- **[Review queue](review-queue.md)** lists disputes, findings, flagged
  answers, proposals and invalidated answers. Review an original answer
  under **[Certified answers](certified-answers.md)** to approve or withdraw
  it. Open a queue item for its history and a preview of
  the next action. View-only sessions can read the same pages.
- **Gate findings** shows recorded gate findings. **MCP** shows recorded
  MCP activity and active MCP tokens. It links to a separate page,
  `/admin/mcp/whole-table-reads`, with the tenant's exact
  [whole-table evidence reads](../ops/mcp.md#whole-table-evidence-reads).
  That page can take longer to load. Its query uses one of the database
  connections that all requests of the Server process share, so each process
  runs one such query at a time and stops it after 15 seconds by default.
  When that prevents the totals, the page says that exact totals are
  unavailable and how to try again. It never shows an estimate or a partial
  count.
- **Console sessions** shows revocable sessions when the fleet uses
  them. **Operators** compares the Server and Matrix identity and
  tenant resolution. [Console actions report](../api/rest.md#console-actions-report)

### Tool sets

Open **Access and audit → Tool sets** to see the compiled catalog and the
sets for your tenant. The catalog shows each tool's description, whether it
reads or writes, and the scopes it requires. Each set shows its URL, source,
version, status, and tools. **History** on a stored set shows its latest
versions and recorded decisions.

On PostgreSQL, with MCP and named tool sets enabled, management operators
can create, copy, or edit a set and change its enabled state. Review the
proposed change, enter its decision ID, and type the set name to confirm.
Review again if the current state changes before you confirm. A changed
tool list gets a new version. Enabling, disabling, and retiring keep the
current version. Retirement closes the set name permanently for that tenant.
Copy the built-in `research` set to customize it, or change its enabled state.
Find saved decision IDs in the set's **History**. Find action outcomes in
**Console actions**.

In default Server 1.7 builds, the [Code Mode](../ops/code-mode.md) panel
shows the MCP and named route settings, the worker version and reachability,
the tenant switch, who changed it and the built-in `evidence` set state.
Review a switch change and confirm it with the displayed name and a decision
ID. The switch covers every set for this tenant. Use **Switch history** to
review changes in PostgreSQL. File mode shows the current file decision.
The panel shows no programs, rows or results.

Use **Credential preview** with a capability token issued for your tenant
and select the MCP protocol version (`2026-07-28` default, or `2025-11-25`).
The preview shows the complete `tools/list` JSON-RPC response (request
`id: 1`) at each set's URL on this replica, including tool schemas, the
replica's `MUNARIUM_MCP_RESULT_MAX_BYTES` size-limit error when exceeded,
and the refusal a client receives for an unavailable or ungranted set. If
the tenant set inventory cannot be read, a separate notice appears while
`/mcp` and the token's named URLs are still evaluated.

A configured tool sets file makes the page read-only and shows the file's
SHA-256. Update the file's version for the set when changing its tools.
Upgrade every replica that handles MCP traffic before enabling named tool
sets or issuing tokens with named grants.
[Tool sets configuration and rollout](../ops/mcp.md#tool-sets)

### Capability tokens

Open **Access and audit → Tokens → Issue a token**. Choose from `query`, `ingest`,
`mcp`, `evidence`, `findings`, `vocabulary`, `review`, `evidence_read` and `evidence_code`. Set the recipient,
access level, compartments, lifetime, and optional runbook name allowlist.
The optional **MCP tool sets** field accepts up to 16 distinct names separated
by commas. Leave it blank for `research` only. A filled list is the complete
set grant. The token also needs the `mcp` scope and each tool's operation
scopes. Upgrade all MCP replicas before issuing tokens with named grants.
Review the claims before confirming. Copy the minted token from the result
page. The issuance audit keeps its identifier and claims, and **Console
actions** records the operator and outcome.
To revoke a token or console session, open its review and type its ID to
confirm. Capability-token enforcement depends on
`MUNARIUM_TOKEN_REVOCATION_CHECK`. **Needs attention** reports when it is off.
[Access token API](../api/rest.md#route-map)

## Platform

Use **Health** to inspect Server dependencies and readiness. Open
**Settings** and select Server, Limits, Matrix, or inference. The read-only
**Limits** tab shows the [current values](../api/rest.md#server-limits)
for this tenant and the refusal counts for all traffic on this replica
since startup. Server shows
effective configuration and its source alongside tenant records. Matrix
settings depend on the configured Matrix control endpoint and its
management capabilities. Inference shows Server's stored configuration
and the information the endpoint reports during readiness checks.

![Server Settings with effective values and configuration sources](../design/server-ui-1.6/screenshots/settings-server-1440x900.png)

*Use the configuration source to locate the setting in your deployment.*

Change environment-backed settings in the deployment and restart the
service. Settings shows credential presence and file paths without
displaying secret values or certificate and key contents. For a
transport warning, check the listener, outbound policy, and endpoint
scheme. [Transport security](transport-security.md)
