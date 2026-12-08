<!-- SPDX-License-Identifier: Apache-2.0 -->
# Operator console

## Collections

Open **Retrieval → Collections** and choose a collection. Under **Index versions**,
review a built, inactive version to see the current active version, the selected version,
its build time, and its indexed document count. Type the collection ID and supply a
separate same-tenant `rw` credential to activate the version. Server uses that credential
for this submission only. A change to the active version requires a new review.
[Index activation API](../api/rest.md#route-map)

The **Inference binding** panel shows the bound endpoint, stages, prior index, and
revision. Review enrollment or rollback to see the current conformance probe and type
the collection ID to confirm. Both changes compare the reviewed binding revision before
writing. Rollback works with the endpoint down. Use the API or
`mmctl inference bind <collection> binding.json` to create or change a binding.
[Inference endpoints](inference-endpoints.md)

## Capability tokens

Open **Access and audit → Tokens → Issue a token**. Choose from `query`, `ingest`,
`mcp`, `evidence`, `findings`, `vocabulary`, and `evidence_read`. Set the recipient,
access level, compartments, lifetime, and optional runbook name allowlist. Review the
claims before confirming. Copy the minted token from the result page. The issuance audit
keeps its identifier and claims, and **Console actions** records the operator and outcome.
[Access token API](../api/rest.md#route-map)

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
