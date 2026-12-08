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

### Author assets

Open **Matrix → Author**. Choose a data source to seed a query contract,
load a stored asset version, or paste asset YAML. **Validate and diff**
shows Matrix findings and compares the draft with the latest applied
version. The editor accepts up to 256 KiB. Drafts travel with the form
between steps, so save a local copy before leaving the page.

1. Select **Export for git** to download the YAML and its SHA-256 manifest.
   Save both files together if you want to verify the YAML with
   `sha256sum -c <file.yaml.sha256>`. Commit the YAML and apply it through
   the normal Git-managed workflow.
2. To apply immediately, expand **Review apply in place**, type the
   displayed `name@version`, and enter a decision ID and reason. A proxy
   sign-in needs a Matrix `rw` grant. With token sign-in, provide a Matrix
   `rw` token for the operation. If the latest version has changed since
   review, validate again and review the new diff.
3. Use the result page's request ID to find the operation in the Matrix
   journal. The result also shows the decision ID. A console apply flags
   drift on the registry version. Applying that version from git clears it.

| Author operation | CLI equivalent |
|---|---|
| Seed from a source | `mxctl introspect <source> --draft` |
| Validate YAML | `mxctl validate -f <file.yaml> --remote` |
| Apply a version through the API | `mxctl apply -f <file.yaml>` |
