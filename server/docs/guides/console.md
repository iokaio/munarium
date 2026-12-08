<!-- SPDX-License-Identifier: Apache-2.0 -->
# Operator console

## Matrix

Open **Matrix** in Server’s `/admin` console. The journal, verification,
mappings, and registry pages read the signed-in tenant’s data from the
Matrix control process. [Matrix connection settings](evidence-hierarchy.md)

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
