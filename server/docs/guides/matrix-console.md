<!-- SPDX-License-Identifier: Apache-2.0 -->
# Inspect Matrix in the Server console

Sign in to Server at `/admin` and select **Matrix**. The journal, verification,
mappings, and registry pages read the Matrix control plane. Set
`MUNARIUM_MATRIX_CONTROL_URL` if Matrix runs separate control and query
processes. The console shows when Matrix last answered and reports refusals,
connection failures, and missing capabilities on the affected panels.
See [Matrix connection settings](evidence-hierarchy.md) and the
[proxy sign-on guide](console-proxy-sign-on.md).

- **Journal.** Filter operations by kind, source, asset reference, refusals,
  start and end times, or request ID. Use RFC 3339 timestamps. **Older journal
  entries** keeps the current filters when requesting the next page. Correlated
  Server console requests link to the corresponding console action.
- **Verification.** Check when Matrix last verified a contract, metric view, or
  data view and how many checks passed or failed. The fingerprint identifies
  the definition associated with that verification.
- **Mappings.** Open a mapping to see the applied YAML, promotion state,
  configured thresholds, gate history, and recent jobs, including refusals.
- **Registry.** Browse every stored version of data sources, document sources,
  contracts, query documents, metric views, data views, and mappings. Open a
  version to read its numbered YAML and compare it with the previous stored
  version. The comparison includes three lines of surrounding context.

When Matrix supplies an asset kind in a drift entry, the registry flag applies
to that kind and version. Older Matrix versions and legacy journal records
can report drift with only a `name@version` reference. Every matching registry
asset then shows “drift reported for name@version; Matrix did not report the
kind.”
