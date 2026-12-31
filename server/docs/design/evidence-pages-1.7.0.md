<!-- SPDX-License-Identifier: Apache-2.0 -->
# Evidence row pages in Server 1.7.0

The maintainer approved returning the sealed NULL value on the existing route on
27 December 2026. This is UX11 of the [evidence row read design](../../../docs/roadmap/application-apis.md#u7-evidence-row-reads).

1. **Values.** An unquoted field with zero bytes represents NULL and returns
   JSON `null`. A quoted field with zero bytes between its quotes returns `""`.
   This rule is independent of the quoting of the rest of the file. Every other
   cell is a JSON string in its sealed canon@1 text form, including decimals,
   booleans and quoted line breaks. Every row has every manifest column key.
   [CSV reader](../../src/munarium-server/src/evidence_csv.rs)
2. **Transports.** REST `GET /v1/evidence/{id}/rows` and the
   gRPC bridge `ServerApiService/GetRows` use the same handler and JSON page.
   MCP `get_evidence` projects that page, keeping its cell values and adding
   `next_cursor`. Its serialized reply budget still applies.
   [gRPC dispatch](../../src/munarium-server/src/grpc_api_generated.rs) ·
   [MCP tool](../../src/munarium-server/src/mcp_tools.rs)
3. **Version.** Server 1.7.0 starts returning the corrected values on the same
   route without an opt-out. During a rolling upgrade, the replica serving a
   page determines its behavior. A load balancer may send a separate
   `GET /version` request to another replica. Check the version on the same
   replica or wait until all replicas have upgraded before relying on the new
   behavior. This corrects an existing JSON value field within MMP
   contract major 1. Applications that treated every cell as a string should
   handle `null`. The 1.6 SDK models can decode the values, and their declared
   support range covers Server 1.6 and 1.5.
   [Compatibility policy](../../../clients/compatibility.json) ·
   [Response type](../../src/munarium-api-types/src/lib.rs)
4. **Malformed files.** The entire file is checked, including outside the
   requested window. Invalid UTF-8, malformed CSV or the wrong number of fields
   in the header or any row is refused as `evidence-malformed` (HTTP 422, bridge
   `INVALID_ARGUMENT`). `evidence-hash-mismatch` applies when the stored length
   or hash fails verification. Missing cells cannot turn into `null`.
   [Error registry](../api/errors.md#sealed-evidence-slugs)
5. **Row count.** A blank data record is one NULL row in a one-column table.
   It contributes to `total`, which counts the data records in the sealed file.
   The final record may end with the file. A line break inside quotes is part
   of the field, and a terminator following the last record adds no row.
   [CSV reader](../../src/munarium-server/src/evidence_csv.rs)
6. **Names.** Duplicate manifest names are refused at page read with
   `evidence-malformed`, because a JSON row object needs a distinct key for each
   cell. Seal and commit still accept the same manifests. A well-formed CSV
   header of the right width supplies no keys. If its labels appear in another
   order, each data field still uses the manifest name at that position.
   [Page handler](../../src/munarium-server/src/evidence_api.rs)
7. **Older Servers.** The Python evidence package keeps `_recover_csv` to
   distinguish legacy empty values using the sealed length and digest. On
   Server 1.7.0, a sealed NULL arrives as `None`.
   [Python evidence package](../../../clients/python/src/munarium_client/evidence_package/_reads.py)
8. **Client checks.** The Rust, Python, .NET and Java wire fixtures verify that
   JSON `null` and `""` remain distinct both when read into the SDK models and
   when serialized back. The Rust, .NET and Java page models and the existing
   contract fixtures keep their shapes. In the upcoming Python client 1.7.0,
   the `EvidenceRows` constructor requires all five fields, including a non-null
   integer `total`. See the [Python migration note](../../../clients/docs/concepts/compatibility-and-errors.md#python-client-170-migration).
   [Wire change criteria](airk-analysis.md#7-suggested-order)

Every page resolves current tenant, clearance, compartments and artifact state
and records the access before consulting the replica's cache. On a cache miss
Server verifies the sealed bytes and indexes one offset per 64 data records.
The cache holds up to 16 verified tables and 288 MiB of table and index
buffers. A hit seeks to the preceding offset and decodes only the requested
rows. A local purge evicts the cached table. Storage bytes and hashes are
unchanged.
[Cache and page handler](../../src/munarium-server/src/evidence_api.rs)

REST and MCP both default to 100 rows and allow an explicit page size up to
10,000. The MCP reply default remains 256 KiB. `result-too-large` tells the
caller when to choose a smaller page. The audit listing defaults to 100 and
allows up to 1,000 records.
[REST row reference](../api/rest.md#evidence-row-pages) ·
[MCP tool reference](../ops/mcp.md#tools)
