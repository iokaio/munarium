<!-- SPDX-License-Identifier: Apache-2.0 -->
# Operator console

## Matrix

Open **Matrix** in Server’s `/admin` console. The Matrix group reads the
signed-in tenant’s data from the Matrix control process. Set
`MUNARIUM_MATRIX_BASE_URL`, and set `MUNARIUM_MATRIX_CONTROL_URL` if the
control process has a separate address. The console shows which operator
Matrix resolved. In token sign-in mode the configured Matrix service
credential supplies the read authorization. [Matrix management setup](evidence-hierarchy.md#matrix-management-for-the-unified-console)

Remove the retired `MUNARIUM_MATRIX_ADMIN_URL` setting from the Server
deployment. Server logs a startup warning when it finds that setting.

| Page | What to check |
|---|---|
| **Status** | Compare Matrix and Server versions, check readiness, and see queue depth and the oldest job in each state. Review 24-hour activity and refusals, the Matrix budget ledger, and Server’s data-plane breaker and evidence reports. |
| **Sources** | Check the last sync and its outcome, the age of the latest checkpoint, and the last probe. Open a source for its checkpoints, sync history, jobs, registry drift flag, and applied YAML. |
| **Document sources** | Open a source and enter a vendor item ID to see its committed item status. Page through skips and pending denials. Open a query document to see the publication status of its slices. |
| **Jobs** | Filter by queue, state, or source. Open a job for its recorded failure or refusal reason. Choose **Refresh every 10 s** to watch a job or the unfiltered jobs list without extending the console session. |

Matrix 1.5.x shows an upgrade notice. During a Server outage, use `mxctl`.
For example, enqueue a query-document slice with
`mxctl query-documents run <name> --slice <YYYY-MM-DD>`.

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

When Matrix supplies an asset kind in a drift entry, the registry flag applies
to that kind and version. Older Matrix versions and legacy journal records
can report drift with only a `name@version` reference. Every matching registry
asset then shows “drift reported for name@version; Matrix did not report the
kind.”

### Run a Matrix action

Open the source, document source, verification, or mapping page. Probe and
introspect run when you submit their form. Sync, verification, and mapping run
open a review before you confirm. Reset, acknowledge, promote, demote, and
rollback also ask you to type the reviewed target. Enter a decision ID and
optionally a reason for mapping decisions. If Matrix returns **stale review**,
reopen the review and check the current state before confirming again.

Proxy sign-in uses your Matrix role. In shared-credential mode, enter the role’s
Matrix token for each action. Matrix checks the token’s tenant and role on
submission and reports the acting credential. The review shows when the token
will travel to Matrix over plain HTTP.

The request ID on the result joins **Console actions** in Server to **Journal**
in Matrix. Sync and mapping run link directly to the jobs they queue. If a
request times out after sending, check the journal by request ID before trying
again.

| Console action | Matrix role | Direct fallback |
|---|---|---|
| Probe or introspect a source | `rw` | `mxctl probe <source>` or `mxctl introspect <source>` |
| Sync a source | `rw` | `mxctl sync <source>` |
| Sync a document source | `rw` | `mxctl sync-documents <source>` |
| Reset document enumeration | `mgmt` | `mxctl reset-document-pass <source>` |
| Acknowledge a document denial | `mgmt` | `mxctl document-denials acknowledge <id>` |
| Verify a contract | `rw` | `mxctl verify <contract>` |
| Verify a metric view or data view | `rw` | `mxctl verify-view <view> --kind metricviews` or `--kind dataviews` |
| Run a mapping | `rw` | `mxctl reconcile <mapping>` |
| Promote a mapping | `rw` | `mxctl mappings promote <mapping> --decision <id> --reason <text>` |
| Demote or roll back a mapping | `rw` | `mxctl mappings demote <mapping> --decision <id>` or `mxctl mappings rollback <mapping> --decision <id>` |
