# SAP connectors: implementation analysis

**Status: proposal for Matrix 1.7.** Nothing on this page is implemented in
Matrix 1.6.0. It explains how the SAP connectors on the [roadmap](../roadmap.md)
can be built on Matrix's existing adapter interface, and what each would have to
prove before it is listed in the [adapter support matrix](../adapters/build-matrix.md).
Statements about Matrix describe revision `41b9aa9` (1.6.0). Statements about
SAP and OData cite the sources listed at the end; anything not confirmed there
is marked **unverified**.

## Recommendation

Build one connector in 1.7: a read-only **SAP OData** `SourceAdapter`, kind
`sap-odata`, that materializes allowlisted entity sets from one approved
service root through Mode A. It reads `$metadata` to check the schema, pages
with the server's own next links under Matrix's row, byte and time limits,
sends only `GET` requests, and seals each run's count and coverage the way the
landing and Cosmos adapters do today. It declares `query_contracts: false`, so
Mode B contracts against it are refused with `not_covered` until interactive
query support is designed, implemented and tested as a separate unit.

Support OData V2 first, because the ECC follow-on path depends on SAP Gateway
V2 services and V2 is SAP Gateway's longer-established model (a judgement to
confirm with a design partner); add V4 in the same crate behind the same
interface, tested against its own fixtures. Authenticate with OAuth 2.0 client
credentials or Basic over TLS in the proof of concept, and add X.509 client
certificates next. Defer principal propagation: it requires an identity Matrix
does not have today.

Keep SAP HANA and RFC/BAPI as follow-on options. HANA is a separate SQL
adapter with its own licensing question about the client library. RFC/BAPI
depends on SAP's proprietary NetWeaver RFC SDK, which cannot ship in Matrix's
Apache-2.0 image, so it stays gated on a demonstrated requirement.

## Where an OData connector fits in Matrix

Matrix has two connector seams. A **document source**
(`munarium-matrix-docsource`) syncs binary files with version pins and ACL
mapping; the Microsoft Graph connector, which already speaks OData paging, is
one. A **source adapter** (`munarium-matrix-adapter`'s `SourceAdapter` trait)
reads typed rows, states coverage and produces sealed evidence. SAP business
data is typed rows with keys, so the OData connector is a source adapter. The
Microsoft Graph connector is still useful as a reference for paging: it
validates that every `@odata.nextLink` stays on an allowed host, and its test
suite includes a next link pointing at an unapproved host.

The trait methods map onto OData as follows.

| `SourceAdapter` method | OData connector behaviour |
|---|---|
| `kind`, `adapter_version` | `sap-odata` and the crate version. Both ride in the evidence manifest's `source` block. |
| `capabilities` | `sync_modes: [snapshot, watermark]`; `policy_strategies: [per_class_principals]`; `query_contracts: false`, `metric_views: false`, `data_views: false`; `dialect: None`; `snapshot_marker: None`; `replay_level: sealed_result`; `cancellation: false`; `source_side_limits: true` for page size only (see [large results](#large-results-and-limits)). |
| `probe` | `GET` the service document at the service root. Reports reachability and latency only. |
| `introspect` | `GET $metadata`, parse the EDMX, check each allowlisted entity set exists and is read-only by annotation, map its properties to canon@1 types and compute the `SchemaFingerprint`. Returns a `RolePosture` whose checks are what OData can observe (below). |
| `read_batch` | Page through one allowlisted entity set with `$select` limited to the projection, an `$orderby` on the key (snapshot) or on the declared watermark and tie-break (watermark), following server next links until a limit or the end. |
| `execute`, `execute_with_schema` | Refuse with `not_covered` in 1.7. |
| `definition_of`, `semantic_execute`, `planner_ask` | Keep the trait defaults. |

The `RolePosture` deserves care. SQL adapters prove read-only posture from the
catalog: `PostureCheck::new("read_only", true, observed)`. An OData client
cannot read the technical user's PFCG roles through the service it is calling.
The connector can observe three things, and should report them as named checks:

- `entity_sets_read_only`: every allowlisted entity set carries
  `sap:creatable="false"`, `sap:updatable="false"` and `sap:deletable="false"`
  (V2), or the equivalent `Org.OData.Capabilities.V1` `InsertRestrictions`,
  `UpdateRestrictions` and `DeleteRestrictions` (V4). Missing annotations are
  reported as *not observed*, not as passing. Whether this check is required is
  an [open question](#open-questions); the annotations describe the service,
  not the user's authorization.
- `service_document_matches_allowlist`: the service exposes every allowlisted
  set, and the asset names no set the service lacks.
- `business_authorization_attested`: an operator-supplied attestation, carried
  in the asset, that SAP basis restricted the technical user as described in
  [business authorization](#technical-users-and-business-authorization). Matrix
  records it; it cannot verify it.

A DataSource that declares `role.mustBe` checks the connector cannot observe
(for example `subjectToRowSecurity`) is refused at validation, as DynamoDB
already refuses IAM posture checks it cannot prove.

### Declaring a source

The asset grammar gains a `sap-odata` connection shape, validated in
`munarium-matrix-types` with its own finding family (`datasource.sap-odata-*`)
alongside the existing `datasource.cosmos-*` and `datasource.dynamodb-*`
findings. A fictional example:

```yaml
apiVersion: munarium.ioka.io/v1
kind: DataSource
metadata: { name: fict-sales-orders, version: 1 }
spec:
  adapter: sap-odata
  connection:
    serviceRoot: https://gateway.example.test/sap/opu/odata/sap/ZFICT_SALES_SRV/
    odataVersion: "2.0"            # "2.0" or "4.0"; checked against $metadata
    sapClient: "100"               # sent as the sap-client query option
    entitySets: [SalesOrderHeaders]
    pageSize: 500                  # requested page size, not a guarantee
    auth: oauth2_client_credentials
    tokenUrl: https://auth.example.test/oauth/token
    decimalScaleOverrides: {}      # only for Scale="variable" properties
  egress:
    allowHosts: [gateway.example.test, auth.example.test]
  authorization:
    strategy: per_class_principals
    classes:
      - name: finance-emea
        accessLevel: 2
        compartments: [finance, emea]
        credentialRef: sap-fict-sales-reader
  limits:
    maxRows: 50000
    maxBytes: 67108864
    statementTimeoutMs: 30000
    budgetPerHour: 120
  schemaFingerprint:
    onDrift: refuse
  sync:
    mode: watermark
    schedule: "0 * * * *"
    entity: { table: SalesOrderHeaders, key: [SalesOrder] }
    projection: [SalesOrder, CompanyCode, NetAmount, Currency, LastChangedAt]
    watermark: { column: LastChangedAt, tieBreak: SalesOrder, inclusive: true }
    deletes: { kind: unsupported }
```

`entity.table` must name an entry in `connection.entitySets`. Every name in
`projection` must be a structural property of that entity set's type;
navigation properties are refused (see [type mapping](#mapping-edm-types-to-canon1)).
`serviceRoot` must be HTTPS, carry no user information, query or fragment, and
its host must appear in `egress.allowHosts`.

Mode A in 1.6 refuses multi-class sources with `sync_destination_not_isolated`
and uses one class per collection. A SAP source with two classes therefore needs
two DataSources, each with its own technical user, until Matrix can verify
distinct destinations.

## OData protocol design

### V2 and V4 differences that matter

| Concern | OData V2 (SAP Gateway default) | OData V4 |
|---|---|---|
| JSON envelope | Verbose JSON: collection in `d.results` (a bare `d` array in V1-style responses), per-entity `__metadata` with `uri`, `type` and `etag` | `value` array; control information as `@odata.*` annotations |
| Server-driven paging | `__next` URL inside `d` | `@odata.nextLink` |
| Count | `$inlinecount=allpages` returns `__count`; `/$count` returns a plain number | `$count=true` returns `@odata.count`; `/$count` returns a plain number |
| Int64 and Decimal in JSON | Serialized as JSON strings | JSON numbers by default; strings when the request sets `IEEE754Compatible=true` |
| Date and time | `Edm.DateTime` as `"/Date(<ms>)/"`; `Edm.DateTimeOffset` with offset; `Edm.Time` as an ISO 8601 duration | `Edm.Date`, `Edm.DateTimeOffset`, `Edm.TimeOfDay` as ISO 8601 text; no `Edm.DateTime` |
| Metadata | EDMX 1.0 with CSDL 2.0 and SAP `sap:` annotations | EDMX 4.0 with vocabulary annotations (`Capabilities`, `Core`) |
| Change tracking | SAP Gateway delta query, where the service implements it: the service issues a delta token in an ordinary feed | `Prefer: odata.track-changes` on the initial request; `@odata.deltaLink` only on the last page |
| Operations | Service operations (`FunctionImport`) with an `HttpMethod` attribute naming the method to invoke them with | Functions, which the specification says must not have observable side effects, and actions, which may |

The connector parses each version into one internal model (entity sets,
entity types, keys, structural properties with facets, annotations) so that
everything after decoding is shared. Version is declared in the asset and
checked against the `Version`/`DataServiceVersion` in `$metadata`; a mismatch
is `schema_drift`, not a silent switch.

### Requests the connector sends

Every request is a `GET`. A snapshot page for V2 looks like:

```
GET {serviceRoot}SalesOrderHeaders?$select=SalesOrder,CompanyCode,NetAmount,Currency,LastChangedAt
    &$orderby=SalesOrder asc&$top=500&$format=json&sap-client=100
Accept: application/json
MaxDataServiceVersion: 2.0
```

The `MaxDataServiceVersion: 2.0` header matters: a V2 service may otherwise
answer in the V1 shape, with the collection as a bare `d` array instead of
`d.results`. The public V2 Northwind service did exactly that in a check on
8 December 2026. The decoder accepts only the shape the asset's version
implies and refuses `decode_failed` otherwise.

- **`$select`** is always the declared projection plus the key and watermark
  properties. Matrix never requests `*`, so a property added to the service
  cannot reach a rendered record until the asset projects it.
- **`$orderby`** is always set. Without it, OData does not define an order
  across pages, so client-driven paging can skip or repeat entities. Snapshot
  orders by the full key; watermark orders by watermark then tie-break.
- **`$filter`** is used only for the watermark boundary, built by the adapter
  from the checkpoint as typed literals (`LastChangedAt ge datetimeoffset'…'`
  in V2, `LastChangedAt ge 2026-…Z` in V4) with the tie-break written as the
  standard `(w gt x) or (w eq x and k gt y)` form. Values are canon@1 text
  rendered by the adapter's literal encoder, never interpolated from user input;
  in 1.7 there is no user input on this path.
- **`$top`** carries `pageSize`. **`$skip`** is not used for paging: on a
  changing entity set offset paging skips or duplicates rows, and SAP Gateway
  services commonly implement server-driven paging with `$skiptoken` instead.
  The connector follows `__next` or `@odata.nextLink` when the server returns
  one, and otherwise advances by keyset (re-issuing the ordered query with a
  `$filter` past the last key seen).
- **`$skiptoken`** is treated as opaque. The connector never constructs one; it
  only follows the server's next link. OData V4 requires exactly this: clients
  must treat the next link as opaque and must not use `$skiptoken` in requests
  they construct. The OData V2 documentation warns that clients paging a
  changing set should expect missing or repeated entries; keyset ordering
  limits that, but only a declared row identity lets Matrix detect it.
- **`$count`** is requested once per snapshot run, as `/$count` with the same
  `$filter`, to report the entity set's size in coverage. It is informational:
  the count and the pages are separate requests with no snapshot between them,
  so a difference is reported, not reconciled.
- **`$expand`** is never sent in 1.7.

**Next-link validation.** A next link is followed only if it has the same
scheme, host and port as the service root, its path stays under the service
root path, and its entity set is the one being read. Anything else is refused
`egress_denied` (host) or `invalid_config` (path or set) before the request.
The connector re-applies `sap-client` if the server's link omits it, and refuses
a link that changes it. This is the rule the Microsoft Graph connector already
applies to its next links.

### Reading `$metadata`: schema checks and drift

`introspect` fetches `$metadata` and parses it with `quick-xml`, already a
pinned workspace dependency used by the DynamoDB and object-store crates.
For each allowlisted entity set it records a `TableShape` whose columns carry
the EDM type name verbatim as `source_type`, including facets
(`Edm.Decimal(15,2)`), the mapped canon@1 type, and nullability from the
`Nullable` facet (default true). `SchemaFingerprint::compute` hashes that shape,
so the existing drift machinery applies unchanged: with
`schemaFingerprint.onDrift: refuse`, a changed type, facet or nullability on a
projected property refuses the run with `schema_drift` before any row is read.

Two refinements matter for SAP:

- **Fingerprint only what the asset depends on.** A Gateway service often
  carries dozens of entity sets. Fingerprinting the whole document would refuse
  a run because an unrelated set changed. The shape covers the allowlisted sets
  and, within each, all structural properties (projected or not) plus the key,
  so a new nullable property in a read set is drift the operator sees, while a
  change elsewhere in the service is not.
- **Record the raw document hash too.** The SHA-256 of the `$metadata` bytes
  goes into the run's provenance, so an operator can prove which service
  definition a run used even when the fingerprint was unchanged.

`$metadata` can be large. The connector applies `maxBytes` to it as to any
response, and refuses `result_too_large` rather than parsing a truncated
document.

### Mapping EDM types to canon@1

canon@1 models `bool`, `int64`, `decimal`, `float64`, `string`, `bytes`, `date`,
`timestamptz`, `timestampnaive`, `interval`, `uuid`, `json` and `array`. The
connector maps structural properties as follows and refuses anything else by
property name with `unmapped_type`, as every other adapter does.

| EDM type | canon@1 | Notes |
|---|---|---|
| `Edm.Boolean` | `bool` | |
| `Edm.Byte`, `Edm.SByte`, `Edm.Int16`, `Edm.Int32`, `Edm.Int64` | `int64` | V2 and `IEEE754Compatible` V4 send Int64 as a string; decode the text, never through `f64`. |
| `Edm.Decimal` | `decimal` | Scale from the `Scale` facet. Decode from the JSON string (V2) or the raw number text (V4, which the connector requests with `IEEE754Compatible=true` so the value arrives as a string). Refuse a value with more fractional digits than the scale. `Scale="variable"` or a missing `Scale` is refused with `decimal_without_scale` unless the asset declares a scale in `decimalScaleOverrides`. canon@1 decimals are `rust_decimal` values (a 96-bit mantissa, about 28 significant digits), so a value beyond that is refused by property name; SAP `DEC` fields can declare up to 31 digits. |
| `Edm.Double`, `Edm.Single` | `float64` | SAP quantities are usually `Edm.Decimal`; a `Double` amount is reported as such, not upgraded. |
| `Edm.String` | `string` | `MaxLength` is part of the fingerprint. SAP `NUMC` fields arrive as strings with leading zeros and stay strings; stripping zeros would change keys. |
| `Edm.Guid` | `uuid` | |
| `Edm.Binary` | `bytes` | Base64 in JSON. Usually excluded from projection; large values count against `maxBytes`. |
| `Edm.Date` (V4) | `date` | |
| `Edm.DateTimeOffset` | `timestamptz` | |
| `Edm.DateTime` (V2) | `timestampnaive` by default; `date` when annotated `sap:display-format="Date"` (annotation **unverified** in the sources below) | `/Date(ms)/` carries no zone. SAP Gateway commonly uses it for ABAP `DATS` fields at midnight. Mapping to `date` requires the annotation **and** a zero time part, otherwise the row is refused rather than truncated. A `/Date(ms+hhmm)/` offset form is decoded to `timestamptz` only if the property is declared `Edm.DateTimeOffset`. |
| `Edm.Time` (V2), `Edm.TimeOfDay` (V4) | refused | canon@1 has no time-of-day type. V4 `Edm.TimeOfDay` is a string such as `07:59:59.999`. The V2 `Edm.Time` JSON form is **unverified**. Both are refused `unmapped_type` until canon@1 models a time of day. |
| `Edm.Duration` (V4) | `interval` | |
| Complex types | refused | Flattening rules are an [open question](#open-questions). |
| Navigation properties | refused in projection | Following a navigation is a second read with its own authorization; it would need its own allowlist entry. |
| `Edm.Stream`, media entities, geography and geometry types | refused | |

Null handling follows Cosmos: JSON `null` for a property declared
`Nullable="false"` refuses the batch by property name; a property absent from
the payload (which `$select` should prevent) also refuses by name.

### Keys and row identity

The `EntityType`'s `<Key>` is authoritative. Validation requires
`sync.entity.key` to equal the metadata key exactly, in order; `introspect`
refuses a mismatch. `SourceRecord.row_key` is built from the key values as
canon@1 text, so the Mode A record path is
`<source>/<entitySet>/<key>` with composite parts joined by `~`, as for every
other adapter. SAP keys often include the client implicitly (it is part of the
system context, not the OData key) and leading-zero document numbers; both are
preserved as the service returns them. Because two clients of one system can
hold the same document number, a DataSource reads exactly one `sap-client`,
and a source for another client is a separate DataSource with its own name and
therefore its own record namespace.

The V2 `__metadata.uri` (or V4 `@odata.id`) is recorded as provenance but is
not the row key: it is a server-formatted URL that can change with the
host or service path while the business key does not.

### Change detection and deletes

Three mechanisms exist; their limits decide what the proof of concept claims.

- **Timestamp watermark.** Many SAP entities expose a last-changed timestamp
  (`LastChangedAt`, `ChangedOn`, `AEDAT`-derived fields). The connector uses it
  through Matrix's existing `Watermark` mode with a key tie-break. Limits: the
  field's meaning is per service and may only reflect header changes, not item
  changes; date-only fields (`ChangedOn` without time) force an inclusive
  boundary and re-reading the whole last day; and **a watermark cannot see a
  delete**, which Matrix already states for every watermark adapter. The
  asset must declare `deletes: { kind: unsupported }`.
- **SAP Gateway delta query (V2).** SAP documents a pull model in which a
  service that implements delta support issues a delta token in an ordinary
  feed, and a later request with the token returns changes. The link and token
  notation commonly seen (`__delta`, `!deltatoken`), whether deletions arrive
  as tombstones, and token lifetime are **unverified** in the sources below and
  differ by service. SAP's V2 annotation vocabulary also defines
  `sap:change-tracking` for services that support `Prefer: odata.track-changes`.
  Support must be confirmed per service.
- **OData V4 delta links.** `Prefer: odata.track-changes` on the initial
  request asks for a delta link, which the service returns only on the final
  page, in place of a next link. Following it later returns the changes since.
  The link is opaque and support is optional for the service.

Delta links would need a new `SyncMode` variant. `SyncMode` in
`munarium-matrix-core` is a plain enum (not `#[non_exhaustive]`) re-exported
by the public adapter interface, so adding a variant is a breaking change for
third-party adapters that match on it exhaustively. That is a major-version
decision for the adapter interface, which is why the 1.7 proof of concept uses
snapshot and watermark only and records delta as a follow-on.

A periodic full snapshot is the only way, in 1.7, to observe that an entity
disappeared. Snapshot runs do not currently emit tombstones for keys missing
from a completed enumeration; adding that would be a separate change to the
sync worker and is not proposed here.

### Read-only enforcement

Matrix never writes to a source. For OData that is enforced in the connector,
not only by the SAP role:

1. **One HTTP method.** The transport exposes a `get` function and nothing
   else. There is no code path that builds `POST`, `PUT`, `PATCH`, `MERGE` or
   `DELETE`, and a unit test asserts every recorded request is `GET`.
2. **No `$batch`.** `$batch` is a `POST`, and SAP Gateway processes each change
   set in it as one logical unit of work. The connector never sends it, even for
   read-only batching.
3. **Allowlisted service root and entity sets.** Requests are built only from
   `serviceRoot`, `$metadata`, and allowlisted entity-set names; the request
   builder takes an entity-set identifier from the validated allowlist type,
   not a string.
4. **No function imports or actions.** V2 function imports and V4 actions and
   functions are refused in 1.7, even when a V2 import declares
   an `HttpMethod` of `GET` or a V4 function is side-effect free by specification:
   SAP implementations are ABAP code, and "declared as `GET`" is not proof of
   "has no side effects". A later release could allow a named function import
   only with an asset-level allowlist entry and the same operator attestation
   as the technical user's authorization.
5. **No CSRF token handling.** SAP Gateway issues a CSRF token when a
   non-modifying request carries `X-CSRF-Token: Fetch`, and checks it on all
   modifying requests, returning `403` when it fails. A connector that sends
   only `GET` never needs one, and the absence of CSRF code is itself a useful
   review signal: a future change that adds token fetching is a change that
   intends to write.
6. **No redirects, no proxies.** As in the Cosmos and DynamoDB transports, the
   client is built with redirects disabled and proxies disabled, and a custom
   DNS resolver returns only addresses permitted by `allowPrivateRanges`.

### Throttling, retries and timeouts

- Every request runs under the remaining `statementTimeoutMs` for the run and
  a per-request ceiling; a run whose deadline passes refuses
  `deadline_exceeded` without advancing the checkpoint.
- `429` and `503` are retried at most three times with backoff, honouring
  `Retry-After` only when it fits inside the remaining deadline, as the Cosmos
  adapter does. Exhausted retries refuse `rate_limited` (429) or
  `source_unavailable` (503).
- `401` after a token refresh refuses `credential_unresolved` or
  `policy_denied` depending on whether the token was issued; `403` refuses
  `policy_denied`. SAP returns some authorization failures as `403` with an
  OData error body; the body's code is logged after redaction, never the
  request URL's query string.
- `budgetPerHour` already caps how often a source is read; SAP systems are
  shared production systems, so the example asset sets it low.
- SAP Gateway error bodies are parsed only for the error code and message
  class, bounded in size, and never echoed into a refusal message unredacted.

### Large results and limits

`Limits` carries `max_rows`, `max_bytes` and `timeout_ms`, and the trait asks
adapters to enforce them source-side where the engine supports it. OData lets
the client request `$top`, but a server may return fewer and may ignore a
`Prefer: odata.maxpagesize` (V4). The connector therefore:

- requests `$top=min(pageSize, remaining rows + 1)` so one extra row reveals
  that more exist without reading them;
- counts decoded bytes per response and stops reading a body that would exceed
  the remaining byte budget, refusing `result_too_large` without advancing;
- for watermark runs, advances the checkpoint only to the last fully kept
  `(watermark, tie-break)` pair and reports one known exclusion when more rows
  were observed, as the Cosmos adapter does;
- for snapshot runs, requires the whole entity set to fit the row budget, or
  reports `excluded` honestly in coverage.

Declaring `source_side_limits: true` would overstate this. The proposal is
`false`, with the page size documented as a request, not a guarantee.

## Authentication

Each mode resolves secrets through Matrix's existing reference mechanism:
`credentialRef` is `env:NAME`, `file:PATH`, or a bare name looked up as
`MUNARIUM_MATRIX_SECRET_<NAME>`, and resolution never logs or echoes the
reference. Following the DynamoDB precedent, a reference that needs more than
one value resolves to a JSON object. Non-secret settings stay in `connection`.

| Mode | `connection.auth` | `credentialRef` resolves to | Other connection fields | Egress hosts |
|---|---|---|---|---|
| Basic over TLS | `basic` | `{"user": "...", "password": "..."}` | none | service host |
| OAuth 2.0 client credentials (SAP BTP, XSUAA or SAP Identity Authentication) | `oauth2_client_credentials` | `{"clientId": "...", "clientSecret": "..."}` | `tokenUrl`, optional `scope` | service host, token host |
| OAuth 2.0 client credentials with X.509 client authentication | `oauth2_client_credentials_mtls` | `{"clientId": "...", "certificatePem": "...", "privateKeyPem": "..."}` | `tokenUrl` (the certificate endpoint) | service host, token host |
| X.509 client certificate to the service | `client_certificate` | `{"certificatePem": "...", "privateKeyPem": "..."}` | optional `caBundleRef` | service host |
| SAML 2.0 bearer assertion or principal propagation | not in 1.7 | — | — | — |

Notes per mode:

- **Basic.** Valid only over HTTPS, which validation already requires of
  `serviceRoot`. This is the S/4HANA Cloud communication-user and on-premise
  service-user pattern. Rotation is the operator's.
- **Client credentials.** The token is cached per class until shortly before
  its `expires_in`, and never shared across classes. A token response without
  a usable `access_token` refuses `token_malformed`, which already exists.
- **X.509.** Uses rustls client authentication, so it stays inside the
  `rustls only` boundary that `scripts/boundaries.py` enforces. Keys in PEM
  only; no PKCS#12 parsing in 1.7.
- **SAML bearer and principal propagation.** These flows exchange an assertion
  about an *end user* for a token, so that SAP authorizes the request as that
  user. Matrix reads under an authorization class, not as an end user, and has
  no verified end-user identity to assert from. Supporting them would wait for
  the platform's verified identity context, which the
  [platform hub](https://github.com/iokaio/munarium-platform) tracks and which
  AGENTS.md says must not be implemented here without its decision record.
  Principal propagation through SAP Cloud Connector additionally requires the
  BTP Connectivity service, which a container outside BTP does not have.

### Technical users and business authorization

SAP enforces authorization in two layers that a reader must not conflate:

- **Service access.** Whether the user may call the OData service at all. On
  ABAP systems this is granted through a PFCG role: the `S_SERVICE`
  authorization object for OData V2 services, and `S_START` with the service
  group name for OData V4 services in SAP Gateway Foundation. In S/4HANA Cloud
  it is the communication arrangement that exposes the API to a communication
  user.
- **Business authorization.** Which rows and fields the service returns.
  The ABAP implementation checks business authorization objects (for example,
  company code or sales organization objects) inside the service. The
  checks, and whether a given service applies them, are implementation detail
  of that service, not visible in `$metadata`.

Matrix's `per_class_principals` strategy maps cleanly onto this: **one
technical user per authorization class**, each with a PFCG role restricted to
the organizational values that class may see (for example, a `finance-emea`
class backed by a user whose role limits company codes to the EMEA ones).
`source_native` is not appropriate, because the technical user is not the
end user and SAP does not know Matrix's classes.

"Qualify business authorization separately" then means three concrete steps
before a source is relied on:

1. **The basis team documents the role.** For each technical user: the PFCG
   role name, the `S_SERVICE` or `S_START` entry for exactly the allowlisted
   service, the
   business authorization objects and their values, and confirmation that no
   create, change or delete activity on the relevant objects is granted. That record is what the asset's attestation names.
2. **A negative test runs against the real system.** For each class, the
   operator runs a probe read of an allowlisted set and checks that a
   known-out-of-scope record (for example a fictional test company code created
   for the purpose) is absent. The proposal is to record that result as a
   verification run in the journal. It shows
   one restriction works; it does not prove the absence of every other leak.
3. **Coverage says what was qualified.** The sealed coverage records the class,
   the technical user as `effective_principal`, the service root and the
   attestation reference. Row security is reported **not observed by Matrix**,
   per G6, because the restriction is enforced inside SAP code Matrix cannot
   inspect.

## Evidence publication

### Mode A records

Each kept entity becomes one rendered record at
`<source>/<entitySet>/<key>`, carrying only projected properties. The
coverage statement for the run reports `records_read`, `records_rendered`,
`records_excluded`, uploads and skips as for every adapter, and the run's
count is sealed with its manifest. The connector would fill the existing manifest and record fields as
follows; none of these needs a contract change:

| Provenance | Where it goes |
|---|---|
| Adapter and version | manifest `source.adapter`, `source.adapter_version` |
| Engine | manifest `source.engine`, e.g. `SAP Gateway OData 2.0`; `source.driver` is the connector's HTTP stack |
| Principal | manifest `execution.effective_principal`: the technical user or OAuth client id, never a secret |
| Request time | manifest `execution.started_at` / `ended_at`, and `snapshot_vector[].started_at` / `ended_at` |
| Isolation | `snapshot_vector[].marker: null`, an isolation text such as `no snapshot isolation; pages read separately` (the Cosmos and DynamoDB adapters use the same form), `replay_level: sealed_result` |
| Watermark | manifest `freshness.watermark` |
| Row identity | `SourceRecord.row_key` from the OData key |
| ETag | `SourceRecord.event_position`, when the entity has one (V2 `__metadata.etag`, V4 `@odata.etag`) |

Two items are **not** representable today and would need an additive change:
the service root and entity set per run (today implied by the DataSource
version), and the `$metadata` hash. The proposal is to add them as optional
fields of the sync run record in the store (an additive migration), and to
render `serviceRoot`, `entitySet`, the key, the ETag or last-changed value and
the request time as record metadata so a reader of one record can trace it
without the run. Whether the record metadata belongs in the rendered body or
in Server-side document metadata is an [open question](#open-questions), since
the latter would be a contract change.

### Disputes and corrections

Matrix does not edit SAP and does not edit sealed evidence. The existing rules
apply unchanged:

- **The source was wrong and SAP corrects it.** The next run re-reads the
  entity (its last-changed value moves) and updates the record in place at the
  same path. The earlier sealed count stays immutable and citable as what was
  observed then.
- **The record is disputed in Server.** The dispute is a governance action in
  Server. If a Mode C mapping is later built on SAP rows, a correction is a
  `SupersedeClaim` appended to the ledger, never a deletion, and a rollback
  appends corrections that keep history.
- **The run itself was wrong** (wrong class, wrong service, drift that should
  have been refused). The operator removes the collection through Server's
  retention workflow, fixes the asset as a new version, and resnapshots. The
  journal keeps the record of both runs.
- **Legal hold** applies to SAP-derived evidence exactly as to any other.

## SAP HANA follow-on

A HANA connector would be a separate SQL `SourceAdapter`, `sap-hana`, for
customers that permit direct database access to approved reporting views.

**What it reads.** Only views, named in an allowlist. The HANA object model
below is common SAP practice but is **unverified** in the sources this note
could reach; confirm it against SAP's HANA documentation before implementing.

- classic repository calculation views, activated into the `_SYS_BIC` schema;
- HDI container views, exposed to the reader through a container's access role
  or a granted schema, which is the model in SAP HANA Cloud.

Reading base tables is out of scope: they bypass the view's business logic and
its analytic privileges.

**Authorization.** The reader is a dedicated database user with `SELECT` on
the allowlisted views only, no system privileges, and no ownership. `introspect`
proves that from the catalog (`SYS.EFFECTIVE_PRIVILEGES`, `SYS.GRANTED_ROLES`,
**unverified** column names), reporting `read_only` and `not_owner` checks as
the PostgreSQL and SQL Server adapters do. Row restrictions in HANA are
**analytic privileges** attached to the views (also **unverified** here); the adapter can report whether
a view requires them and which are granted to the reader, which is more than
OData can observe, but not that their filters are correct. That is the
"qualify database privileges and business authorization separately" step:
the database grants are checked by Matrix; the analytic privilege filters and
any application-level authorization are attested and negatively tested as for
OData.

**Client library.** Matrix ships a distroless, musl, rustls-only image under
Apache-2.0. The options:

- **`hdbconnect`**, a pure-Rust driver maintained outside SAP. Version 0.33.0
  (1 October 2026) is licensed `MIT OR Apache-2.0`, and its repository was
  active and not archived when checked. Its TLS is built on `rustls` 0.23 with
  default features off, so it fits the rustls-only boundary; its README says
  the crypto-provider choice is not exposed, so Matrix's existing
  `install_crypto_provider` would supply one (an inference to test). Its
  documentation covers the older SAP HANA service on SAP Cloud Platform;
  support for SAP HANA Cloud is **unverified** and must be tested.
- **SAP's own HANA client** (`hdbcli`, ODBC, JDBC). The freely downloadable
  client is licensed under the SAP Developer License Agreement 3.2, which is
  non-transferable and non-sublicensable, forbids making the software available
  to any third party, and forbids applications built with it from permitting
  "mass data extraction from an SAP product to a non-SAP product". Matrix
  cannot bundle it in an Apache-2.0 image, and the extraction clause conflicts
  with what a materializing connector does. The `odbc-api` crate (MIT) would
  still need that driver, supplied by the operator in a derived image that also
  breaks the distroless, musl baseline. The SAP Software Center build of the
  client is licensed under the customer's own SAP agreement, which this note
  cannot assess.

The recommendation is `hdbconnect`, re-checked for licence, maintenance and
HANA Cloud support at implementation time, with a fallback of **not building
the connector** rather than depending on SAP's client.

**TLS to HANA Cloud.** SAP states that connections to a HANA Cloud instance
must use encryption; SAP's tutorials connect on port 443, though no page
reached here states 443 as a requirement. The adapter would require TLS with certificate validation for every HANA
connection, pin no certificate in code, and use the system trust store or a
`caBundleRef`, with the host in `egress.allowHosts`.

**Statements.** Mode B against HANA fits the existing SQL path: a `hana`
dialect in the allowlist compiler, named parameters, and `statement_timeout`
equivalents. That is real work in the compiler's dialect table and is why HANA
is not part of 1.7.

## Legacy SAP ECC follow-on

**Gateway OData first.** ECC systems with SAP Gateway can expose standard or
custom OData V2 services. The 1.7 `sap-odata` connector already reads those;
the ECC follow-on is qualification against an ECC Gateway, not a new adapter.

**RFC/BAPI only on demonstrated need.** An RFC connector would call remote
function modules or BAPIs over SAP's RFC protocol. The barriers:

- **Licence and maintenance.** RFC from a non-SAP process requires the SAP
  NetWeaver RFC SDK (7.50; SAP Note 2573790), a proprietary C library
  downloaded from the SAP Software Download Center with download authorization
  (SAP Note 1037575). SAP's own archived PyRFC project states that its packages
  must not be distributed with embedded SDK binaries; the SDK's licence text
  itself was not readable without an SAP login and is **unverified** here. SAP
  has archived its open-source RFC bindings (PyRFC, node-rfc, gorfc), and no
  Rust binding exists on crates.io. Matrix cannot ship the SDK in its
  Apache-2.0 image, and linking it would add a native, glibc-built dependency
  to a musl, distroless build. A build would have to be a separate,
  customer-assembled image, closer to the Enterprise model than to core, and
  Matrix would own an unmaintained binding.
- **Proving read-only.** RFC has no protocol-level "read" flag. Read-only can
  only be argued per function module: an allowlist of named BAPIs whose
  documentation says they read (`*_GETLIST`, `*_GETDETAIL`), no call to
  `BAPI_TRANSACTION_COMMIT` ever (SAP documents that a BAPI transaction is
  ended by that commit or a rollback, and that BAPIs generally do not commit
  themselves), no update-task function modules, and a
  technical user whose `S_RFC` authorization lists only those function modules
  and who holds only display activities on business objects. Even then a
  custom or misdocumented module can write, so each must be reviewed.
- **Generic table readers.** `RFC_READ_TABLE` reads arbitrary tables and
  bypasses the business authorization a BAPI would apply. It is widely reported
  as not released by SAP for customer use (SAP Note 382318, **unverified**:
  the note needs a login). It would be refused by name.

That combination of licensing, operational and authorization risk is why RFC
stays behind a demonstrated requirement that Gateway OData cannot meet.

## Testing without a customer SAP system

**A local mock OData service.** Like the Cosmos and DynamoDB crates, the
connector's tests run against an axum fake. For SAP that fake serves:

- a `$metadata` document written for the test, describing a fictional
  `ZFICT_SALES_SRV` with SAP annotations, a decimal with scale, a `DATS`-style
  `Edm.DateTime`, a composite key with leading zeros, a nullable property, and
  a navigation property;
- fixture JSON pages in V2 and V4 shapes, with fictional data only;
- server-driven paging with opaque `$skiptoken` next links, a next link to an
  unapproved host, a next link that drops `sap-client`, `429` with
  `Retry-After`, an oversized page, a token endpoint, and a changed `$metadata`.

The fake records every request so tests can assert methods, query options and
headers. Recordings from real systems must not be committed: even sandbox
responses can carry data that is not ours to publish. Fixtures are written by
hand, as `fixtures/t0/` is.

**Public systems for manual qualification.** These are for a maintainer's
manual check of interoperability, not for CI, and each has its own terms:

- the SAP Business Accelerator Hub sandbox at `sandbox.api.sap.com`, which
  takes an API key in an `APIKey` header. Whether it is read-only, its rate
  limits and its terms of use are **unverified**; read them before use;
- the OData reference services at `services.odata.org`, which answered for V2
  Northwind, V4 Northwind and V4 TripPin on 8 December 2026. They are
  Microsoft-hosted samples, not SAP, so they test protocol handling only;
- an SAP BTP trial (90 days, no production use) or free-tier account, for
  qualifying OAuth client credentials against XSUAA, and SAP HANA Cloud for the
  HANA follow-on.

SAP's public demo Gateway system, ES5, is not on this list: its host did not
resolve on 8 December 2026 and SAP's sign-up tutorial returned 404. It appears
to be decommissioned (**unverified**). None of them can test business authorization, because
the tester does not control the roles.

**Conformance scenarios to register.** Following the naming in
`conformance/SCENARIOS.md`, offline tier unless noted:

| Scenario | Guarantee | Proves |
|---|---|---|
| `sap_odata.only_get_requests_are_sent` | G6 | Every request across snapshot, watermark, paging and retries is `GET`; no `$batch`. |
| `sap_odata.next_link_off_host_is_refused` | G7 | A next link to another host refuses `egress_denied` before the request. |
| `sap_odata.metadata_drift_refuses_before_read` | G7 | A changed facet on a projected property refuses `schema_drift`. |
| `sap_odata.decimal_scale_survives_v2_and_v4` | G1 | `Edm.Decimal` values decode exactly from V2 strings and V4 `IEEE754Compatible` strings. |
| `sap_odata.variable_scale_decimal_refuses` | G7 | `Scale="variable"` without an override refuses `decimal_without_scale`. |
| `sap_odata.function_import_is_refused` | G7 | An asset naming a function import or action refuses by name. |
| `sap_odata.row_limit_is_disclosed_in_sealed_coverage` | G4 | A row cap reports exclusions and advances only to the last kept pair. |
| `sap_odata.watermark_resume_creates_no_duplicates` | G4 | Resuming from a checkpoint with ties at the boundary renders no duplicate records. |
| `sap_odata.class_credentials_do_not_cross` | G6 | Two classes use different credentials and tokens; an unresolved class credential refuses before any request. |
| `sap_odata.mode_b_is_not_covered` | G7 | A QueryContract naming a `sap-odata` source refuses `not_covered`. |

## Security and operations

**Egress.** Allowlist exactly the service host and, for OAuth, the token host.
SAP BTP token hosts are per subaccount, so a wildcard is not acceptable; list
the exact host. Private Gateway hosts reached over a VPN or private link need
`allowPrivateRanges: true`, which then admits every private address for that
source, so prefer a dedicated DataSource for them.

**Secrets.** Client secrets, passwords and private keys live behind
`credentialRef`. The connector never logs request headers, never logs the full
request URL (the `$filter` can contain business values), and never puts a
token, secret or service response body into a refusal message. The journal
records the DataSource, class, run outcome and refusal code.

**Logging redaction.** Logged request lines carry the entity set, the page
number and the response status, with query options replaced by their names.
Error bodies are reduced to SAP's error code and message class.

**Rate limits.** `budgetPerHour`, `maxRows` and the page size are the
operator's controls. Basis teams usually prefer scheduled reads outside
business-critical windows; the `sync.schedule` cron expresses that.

**What operators need from the SAP basis team:**

- the service root, OData version and `sap-client` of the approved service, and
  the entity sets approved for reading;
- one technical user (or OAuth client) per authorization class, with the PFCG
  role or communication arrangement documented as in
  [business authorization](#technical-users-and-business-authorization);
- confirmation that the service's entity sets are read-only or that the
  technical user holds no change activity;
- the token endpoint and client registration for OAuth, or the CA chain for
  X.509;
- any Gateway throttling or user-level limits, and the preferred read windows;
- a fictional out-of-scope test record for the negative authorization test.

## Work breakdown for the 1.7 proof of concept

Sizes are rough: S is up to three days, M up to two weeks, L more.

| Unit | Work | Acceptance criteria | Size | Depends on |
|---|---|---|---|---|
| SAP-01 Asset grammar | `sap-odata` connection shape, validation findings, a valid fictional asset and one invalid asset per rule | Validation refuses non-HTTPS roots, hosts outside the allowlist, projections outside `entitySets`, navigation properties, unknown auth modes; `adapter_not_available` on a build without the adapter | S | — |
| SAP-02 Transport | GET-only HTTP client with egress resolver, no redirects or proxies, next-link validation, retries, deadline and byte accounting | Unit tests: only `GET` sent; off-host, off-path and changed-client next links refused; 429 honoured within deadline | M | SAP-01 |
| SAP-03 Metadata and types | EDMX V2 and V4 parser into one model, type mapping, fingerprint, read-only annotation checks | Fixture `$metadata` maps every row of the type table; unmapped types refused by property name; fingerprint stable under reordering and moves on facet change | M | SAP-01 |
| SAP-04 Authentication | Basic, client credentials, client certificate; per-class token cache | Fakes for each mode; secrets never in logs or refusals; class credentials isolated; expired token refreshed once | M | SAP-02 |
| SAP-05 Mode A reads | `read_batch` for snapshot and watermark, coverage, checkpoints, ETag positions | Conformance scenarios above pass offline; resume with boundary ties produces no duplicates | M | SAP-02, SAP-03 |
| SAP-06 Provenance | Additive store fields for service root, entity set and `$metadata` hash; record metadata rendering | Migration is additive and checksummed; a rendered record names its service root, entity set, key, ETag or last-changed value and request time | S | SAP-05 |
| SAP-07 Conformance and docs | Register scenarios; `docs/adapters/sap-odata.md`; build-matrix row; refusal registry entries | `SCENARIOS.md` regenerated; doclint passes; build-matrix row says "axum fake; live SAP not run" | S | SAP-05 |
| SAP-08 Manual interoperability check | Run against a public sandbox or demo Gateway with a maintainer account | A results file under `conformance/results/` records what ran, or the row stays "not run" | S | SAP-07 |

Mode B (interactive query) is explicitly not in this list. If the maintainer
wants it in 1.7, it is a further unit: a structured `odata` contract form
(entity set, `$select`, `$filter` over declared parameters, `$orderby`)
compiled and allowlisted like DynamoDB's PartiQL subset, with its own
conformance scenarios.

## Open questions

1. **Edition.** Should `sap-odata` ship in core (Apache-2.0, this repository)
   or as a Munarium Matrix Enterprise adapter? The protocol is an open OASIS
   standard and the connector needs no proprietary library, which argues for
   core; AGENTS.md lists the current Enterprise adapters and SAP is not among
   them. RFC/BAPI, if ever built, cannot ship in core.
2. **V2 and V4 in 1.7, or V2 only?** V2 covers most Gateway services; V4 adds
   parser and fixture work.
3. **Is the read-only annotation check required or advisory?** Making it
   required refuses services that omit `sap:` annotations even when the user is
   correctly restricted.
4. **Where does per-record provenance live?** In the rendered record body (no
   contract change) or in Server document metadata (contract change, version
   bump).
5. **Complex types.** Refuse them in 1.7, or flatten with declared paths?
6. **Delta.** Accept a major-version change to the adapter interface for a
   delta `SyncMode` in a later release, or model delta inside `Watermark` with
   an opaque position?
7. **Customer validation.** Is there a design partner whose basis team can
   provide a non-production Gateway, technical users and the negative
   authorization test? Without one, the support matrix row stays "live SAP not
   run".
8. **Customer licence terms.** A customer's SAP agreement can set terms for
   access to SAP data by non-SAP software. Whether a deployment needs anything
   under it is a question for the customer, not something this note or Matrix
   can verify. Should the adapter documentation say so explicitly?

## Sources

Checked 8 December 2026. Pages on `help.sap.com` under `/docs/` and SAP Notes
could not be read by automated fetch or without an SAP login; where SAP
publishes the same documentation as Markdown on GitHub, that source was read
instead.

**OData (OASIS and odata.org)**

- [OData 4.01 Part 1: Protocol](https://docs.oasis-open.org/odata/odata/v4.01/odata-v4.01-part1-protocol.html): opaque next links and `$skiptoken` (11.2.6.7), `odata.maxpagesize` (8.2.8.5), `odata.track-changes` and delta links (8.2.8.9, 11.3), `$count=true` semantics (11.2.6.5), functions without side effects (6.3).
- [OData 4.01 Part 2: URL Conventions](https://docs.oasis-open.org/odata/odata/v4.01/odata-v4.01-part2-url-conventions.html): the `/$count` segment (4.8) and system query options (5.1). The bodies of the `$top`, `$skip`, `$select` and `$filter` sections were not re-read.
- [OData JSON Format 4.01](https://docs.oasis-open.org/odata/odata-json-format/v4.01/odata-json-format-v4.01.html): `IEEE754Compatible=true` (3.2), control information (4.5), primitive value formats (7.1).
- [OData CSDL XML 4.01](https://docs.oasis-open.org/odata/odata-csdl-xml/v4.01/odata-csdl-xml-v4.01.html): `Precision` and `Scale` facets including `variable` (7.2.3–7.2.4), actions (12.1) and functions (12.3).
- [OData V2 JSON format](https://www.odata.org/documentation/odata-version-2-0/json-format/): `d` and `results`, `__next`, `__count`, `__metadata`, `/Date(...)/`, Int64 and Decimal as strings.
- [OData V2 URI conventions](https://www.odata.org/documentation/odata-version-2-0/uri-conventions/): `$inlinecount` and `/$count`.
- [OData V2 operations](https://www.odata.org/documentation/odata-version-2-0/operations/): `$skiptoken` next links and missing or repeated entries while paging.
- [OData V2 overview](https://www.odata.org/documentation/odata-version-2-0/overview/): the service operation `HttpMethod` attribute. Its allowed values were not stated on the page (**unverified**).
- [OData reference services](https://services.odata.org/): V2 Northwind, V4 Northwind and V4 TripPin answered when checked.

**SAP Gateway and OData annotations**

- [CSRF protection in SAP Gateway](https://help.sap.com/doc/saphelp_gateway20sp12/2.0/en-US/e6/cae27d5e8d4996add4067280c8714e/content.htm): token fetch on non-modifying requests, checks on modifying requests.
- [Delta query support in SAP Gateway](https://help.sap.com/saphelp_gateway20sp12/helpdata/en/2e/d7d9ee0f0f4c3292a555ec1c2952b1/content.htm): the delta-token pull model. Link and token notation **unverified**.
- [Changesets in `$batch`](https://help.sap.com/saphelp_gateway20sp12/helpdata/en/90/dc8363306c47d3b2fca1398f5de94b/content.htm): one changeset is one logical unit of work.
- [SAP annotations for OData V2](https://sap.github.io/odata-vocabularies/docs/v2-annotations.html): `sap:creatable`, `sap:updatable`, `sap:deletable`, `sap:pageable`, `sap:change-tracking`. The `sap:display-format` value used above was not checked (**unverified**).
- [`sap-client` and `sap-language` URL parameters](https://help.sap.com/saphelp_em900/helpdata/en/4d/2deca5c3ea609ee10000000a15822b/content.htm).
- SAP Gateway server-side paging with `$skiptoken`: SAP's page was not readable (**unverified**); the design relies on the OData specifications above.

**SAP authentication and authorization**

- [SAP BTP Connectivity documentation source](https://github.com/SAP-docs/btp-connectivity): `OAuth2ClientCredentials`, `OAuth2SAMLBearerAssertion`, `PrincipalPropagation` (on-premise proxy type through Cloud Connector only) and `ClientCertificateAuthentication` (HTTPS only), in `docs/1-connectivity-documentation/`.
- [SAP BTP documentation source](https://github.com/SAP-docs/btp-cloud-platform): XSUAA client-credentials token retrieval, including the X.509 certificate endpoint, and [trial and free-tier terms](https://github.com/SAP-docs/btp-cloud-platform/blob/main/docs/10-concepts/trial-accounts-and-free-tier-046f127.md).
- [S/4HANA Cloud communication user and arrangement tutorial](https://developers.sap.com/tutorials/abap-environment-business-partner-basic-auth.html): Basic inbound authentication through a communication arrangement. Certificate-based inbound authentication for communication users is **unverified**.
- [OData V4 authorization with `S_START`](https://help.sap.com/doc/saphelp_nw75/7.5.5/en-US/c6/dd838722ce4b8d9cc4a0741d93d864/content.htm) and [Gateway roles with `S_SERVICE`](https://help.sap.com/saphelp_gateway20sp12/helpdata/en/7d/8f270062454a3392931476957b2d10/content.htm).
- S/4HANA Cloud business roles and catalogs: no official page was reachable (**unverified**).

**SAP HANA**

- [`hdbconnect` repository](https://github.com/emabee/rust-hdbconnect) and [crate](https://crates.io/crates/hdbconnect): version 0.33.0 of 1 October 2026, `MIT OR Apache-2.0`, TLS on `rustls`. HANA Cloud support **unverified**.
- [`odbc-api` repository](https://github.com/pacman82/odbc-api): version 30.1.0, MIT; requires an ODBC driver.
- [SAP Development Tools downloads](https://tools.hana.ondemand.com/#hanatools) and the [SAP Developer License Agreement 3.2](https://tools.hana.ondemand.com/developer-license-3_2.txt): no transfer, sublicensing or availability to third parties; no mass data extraction from an SAP product to a non-SAP product.
- [Install the SAP HANA client](https://developers.sap.com/tutorials/hana-clients-install.html) and [connect with hdbsql](https://developers.sap.com/tutorials/hana-clients-hdbsql.html): HANA Cloud connections must use encryption; the example uses port 443.
- [Deploy SAP HANA Cloud on trial or free tier](https://developers.sap.com/tutorials/hana-cloud-deploying.html).
- `_SYS_BIC`, HDI container access, analytic privileges and the catalog views named above: **unverified**; no official page was reachable.

**SAP RFC**

- [SAP NetWeaver RFC SDK](https://support.sap.com/en/product/connectors/nwrfcsdk.html): version 7.50 and SAP Note 2573790. The licence text is **unverified**.
- [PyRFC (archived)](https://github.com/SAP-archive/PyRFC): no longer maintained; packages must not embed SDK binaries; SDK download authorization through SAP Note 1037575. node-rfc and gorfc are also under [SAP-archive](https://github.com/SAP-archive).
- [BAPI transaction model](https://help.sap.com/doc/saphelp_nw73/7.3.16/en-US/4d/5b102ba1483d8fe10000000a42189e/content.htm): `BAPI_TRANSACTION_COMMIT` and rollback.
- SAP Note 382318 on `RFC_READ_TABLE`: **unverified** (login required).

**Testing**

- [Test SAP Business Accelerator Hub APIs locally](https://developers.sap.com/tutorials/hcp-abh-test-locally.html): sandbox URL and `APIKey` header. Sandbox terms and limits **unverified**.
- ES5 demo Gateway: the host did not resolve and the sign-up tutorial returned 404 when checked; decommissioning **unverified**.

**Crates for OData and XML**

- [`quick-xml`](https://crates.io/crates/quick-xml): MIT, already pinned in the Matrix workspace at 0.41.0.
- No maintained general-purpose OData client crate was found on crates.io: `odata_client` 0.1.0 and `odata-parser-rs` 0.1.2 date from 2021, and `sap-odata-core` was first published on the day of the check. The connector would parse EDMX and JSON itself.
