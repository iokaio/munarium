# Azure Cosmos DB for NoSQL

The Cosmos adapter materializes declared fields from one NoSQL container. Mode A supports a full read or an incremental watermark. Mode B executes reviewed Cosmos SQL contracts under the selected class credential.

The adapter uses Cosmos DB REST with Matrix's existing HTTP stack. This keeps the JSON numeric text available to the decoder and avoids adding the Rust SDK and its native Cosmos driver. [Rust SDK general availability](https://devblogs.microsoft.com/cosmosdb/announcing-the-general-availability-of-the-azure-cosmos-db-sdk-for-rust/)

## Source declaration

The `connection` block names the Azure `account`, `database`, and the `columns` that type the ordered list in `sync.projection`. The `sync.entity.table` field names the container. Each column has a `name`, a `type`, optional `nullable` (default false), and a required `scale` for decimals. The adapter models top-level `bool`, `int64`, `decimal`, `float64` and `string` attributes. Explicit JSON null requires `nullable: true`. Missing attributes and incompatible values refuse the batch by attribute name. The schema fingerprint covers the declared names, types, nullability and decimal scales.

The conventional watermark is `column: _ts` with `tieBreak: id`. Include both in the projection and declare `_ts` as `int64` and `id` as a non-null `string`. Declare the watermark explicitly. Its fields accept non-null strings and integers in the exact binary64 integer range. String positions must be ASCII when Matrix compares them locally. Ordered batches and exclusive watermarks need a pair that is unique across the read scope. Cosmos `_ts` has second-level granularity, so an update behind an already advanced boundary can be missed. Choose a monotonically advancing application watermark when that matters. The `inclusive` flag includes the declared boundary.

Set `connection.partitionKey` to the full JSON array of values for one logical partition, using the order in the container's partition definition. For this path, a two-column watermark uses an ascending composite index in declaration order, such as `/_ts ASC, /id ASC`. The operator creates that index in Cosmos. Omitting `partitionKey` scopes the read to the container. Include `id` and every top-level partition key attribute in `sync.entity.key` and the projection, since Cosmos only guarantees item IDs are unique within a logical partition. Matrix computes the high watermark locally for cross-partition reads and reads without a tie-break. The REST gateway cannot directly serve cross-partition `ORDER BY`, and single-property ordering can omit items whose watermark is missing or non-scalar. Keeping the latter reads unordered lets Matrix refuse invalid values by name and prevents splitting an inclusive tie group.

If Cosmos reports that a composite index is missing, Matrix returns `not_covered` with the required paths and sort directions. The pinned Linux vNext emulator returned items missing either property of a composite ordering. Matrix refused each missing attribute by name on both initial and resumed reads. Cosmos documents that missing composite paths have undefined index entries. [Composite indexing policies](https://learn.microsoft.com/en-us/cosmos-db/indexing-policies#composite-indexes)

Matrix decodes exact decimals from JSON text and refuses numbers outside the declared scale or decimal range. Cosmos documents binary64 precision for numeric properties. Matrix preserves the digits it receives. Use a declared string when the source stores exact digits as text.

The [monthly orders contract](../../fixtures/assets/valid/contract.cosmos-monthly-orders.yaml) illustrates a grouped query whose `tenant` equality pins the container's full `/tenant` partition key. The [order cells contract](../../fixtures/assets/valid/contract.cosmos-order-cells.yaml) illustrates a cross-partition projection and a Matrix derivation over its sealed cells. Both are reviewed contract examples.

Asset validation and apply are offline: they cannot inspect the container partition key or prove a contract is runnable. Before executing, the class-bound adapter reads the actual container metadata and refuses a grouped or aggregate statement unless the full partition key is pinned.

The class-bound query path permits grouping and aggregates only when a conjunctive equality to a parameter or literal pins every partition-key component. It sends the reviewed statement once using the direct-execution protocol used by the Cosmos SDK, and returns `result_truncated` if the response requires continuation or distribution. It never merges partial aggregates. This path has emulator and protocol-fake coverage but has not been validated against Azure. Cross-partition grouping and aggregates are refused with `not_covered` and the message `cross-partition aggregation is not supported`. Revisit that limit only when Matrix can qualify a complete cross-partition execution method that preserves reviewed statements, limits and exact results. The REST gateway directly serves cross-partition projections and filters, but not cross-partition `ORDER BY`; it cannot provide a global ordering for that path. [REST gateway queries](https://learn.microsoft.com/en-us/rest/api/cosmos-db/querying-cosmosdb-resources-using-the-rest-api), [Cosmos SDK direct execution](https://learn.microsoft.com/en-us/azure/cosmos-db/nosql/performance-tips-query-sdk#optimize-single-partition-queries-with-optimistic-direct-execution)

Both examples bind an inclusive `month_start` and an exclusive `as_of`. A query-document backfill requires items that preserve the needed history and a contract with `history.preservesHistory: true`. Its `history.effectiveTimeFields` maps the container to a field declared in `reads.columns` and directly bounded at or before a slice-bound Date parameter. Past-slice queries are limited to one flat container scope; joins and subqueries are refused. Match identifier case exactly. The reviewed query must use that history correctly; declaring a field or filtering current items by date does not recreate a past database state. See the [historical-slice rules](../guides/query-documents.md#historical-slices) for the supported comparison form.

The [runnable capture fixture](../../fixtures/cosmos-query/README.md) uses the pinned Linux emulator, the production adapter and a mock Server to check sealed captures and verified questions.

### Class credential isolation

The query path constructs a fresh Cosmos client for the authorization class chosen by the worker. Its `credentialRef` resolves to a Cosmos-scoped Entra access token; for the local emulator it resolves to an account key. The class client uses that credential for container metadata and query pages. A missing, unresolved or mismatched class credential is refused before a source request, with no source-wide fallback. Resolve a fresh access token before it expires; an expired or rejected token cannot fall back to the deployment identity. Tests cover two classes with different credentials and an unresolved class. The existing source identity continues to govern Mode A reads.

This source configuration reads one logical partition with the system watermark.

```yaml
adapter: cosmos
connection:
  account: contoso
  database: commerce
  columns:
    - { name: id, type: string }
    - { name: _ts, type: int64 }
    - { name: amount, type: decimal, scale: 4 }
  partitionKey: [west]
egress:
  allowHosts: [contoso.documents.azure.com, 169.254.169.254]
sync:
  mode: watermark
  entity: { table: orders, key: [id] }
  projection: [id, _ts, amount]
  watermark: { column: _ts, tieBreak: id, inclusive: true }
  deletes: { kind: unsupported }
```

## Identity and egress

For Azure, use `connection.auth: managed_identity` (the default) with Azure Container Apps, App Service, or Azure VM Instance Metadata Service. Container Apps and App Service provide `IDENTITY_ENDPOINT` and `IDENTITY_HEADER`. Matrix uses that endpoint when both variables are present, refuses a partial configuration, and uses VM IMDS when both are unset. Matrix sends `IDENTITY_HEADER` only to an HTTPS or loopback HTTP endpoint. Container Apps requires its platform endpoint, as with [Azure Blob landing](build-matrix.md#landing). Set `AZURE_CLIENT_ID` for a user-assigned managed identity. Both managed identity paths request resource `https://cosmos.azure.com`.

Use `connection.auth: workload_identity` for a federated deployment. It uses `AZURE_CLIENT_ID`, `AZURE_TENANT_ID` and `AZURE_FEDERATED_TOKEN_FILE` and requests the Entra scope `https://cosmos.azure.com/.default`.

Assign **Cosmos DB Built-in Data Reader** at the container's data-plane scope. Matrix reads container metadata and queries items. The identity may also need `readMetadata` at database or account scope where Cosmos requires metadata at those levels. Keep item and query access scoped to the container. Mode A uses a single deployment identity and refuses row-security or per-class principal requirements. One source-native class without a class credential may label all Mode A results from that identity. The probe verifies metadata access. Role assignment and item-level ACLs need operator verification. Restrict retrieval of the materialized collection separately.

In `egress.allowHosts` list the account host, such as `contoso.documents.azure.com`, and the applicable identity host. Use the host from `IDENTITY_ENDPOINT` on Container Apps and App Service, `169.254.169.254` for VM metadata, or `login.microsoftonline.com` for workload identity. Enable `allowPrivateRanges` for private DNS endpoints. Matrix disables proxies and redirects.

For the Linux vNext emulator, replace `account` with `emulatorEndpoint`, set `auth: emulator_key`, and supply the account key through `credentialRef`. This mode requires a loopback HTTP origin with private ranges enabled and the loopback host allowlisted.

## Coverage and freshness

A successful batch reports the rows covered within its declared container or partition and watermark window. A composite-ordered single-partition read returns up to `maxRows` and advances to the last kept pair. When a further row is observed, Matrix reports one known exclusion without estimating how many more remain. Size the row budget to include a reread of the boundary and a new position for inclusive ordered reads. Full snapshots and unordered windows must fit the row budget in full, including any inclusive ties. A read that exceeds the byte or time budget refuses without advancing. Cosmos queries have no snapshot isolation across pages, snapshot marker, or source time travel. A 429 is retried at most three times. Matrix honors the service delay when it is at most five seconds and within the read deadline.

The adapter cannot detect deletions. Declare `sync.deletes: { kind: unsupported }`. Deleted, expired or access-revoked items can remain in a materialized collection until the operator's retention or access-revocation process removes them. The latest-version change feed also omits deletes. The all-versions-and-deletes feed could be evaluated later for accounts with continuous backup.

Matrix 1.5 opens `cosmos` directly as a core adapter. It returns
`policy_delegation_unavailable` for per-class Mode A reads or a mismatched query class, `egress_denied`
for a blocked endpoint, `credential_unresolved` for invalid identity
configuration and `policy_denied` for rejected data grants. Unsupported query
contracts, read modes and missing composite indexes return `not_covered`.
Read limits can return `result_too_large` or `deadline_exceeded`. See the
[refusal registry](../errors.md) for the shared codes.

## Query consistency and replay

Set `connection.queryConsistency` to `session` (the default) or `strong`.
Session queries carry the service session token across pages and refuse a page
that does not return one. Each query starts without a token from a prior request;
Matrix does not claim cross-request read-your-writes. Strong queries request
strong consistency, which the response does not independently confirm. The
sealed manifest records the request, execution times and **no snapshot
isolation**; it does not claim a snapshot marker. Neither setting makes a
multi-page query a point-in-time snapshot.

| Guarantee | Cosmos query behavior |
|---|---|
| G2 source time travel | Query pages have no point-in-time isolation or historical query time travel. Replay uses the sealed result; a backfill requires a contract that declares preserved history. |

## Verification

**Live validation. To be validated.** Local tests cover protocol behavior.
Validation against Azure Cosmos DB for NoSQL requires a dedicated Azure test
account to verify data-plane authentication, RBAC, paging and throttling.

The crate tests use axum fakes for exact response numbers, parameter binding, continuation, throttling, managed identity requests, delegation and partition-scope refusals, and batch coverage. The official Linux vNext emulator tier checks REST interoperability and does not enforce authentication. For that tier, set `CARGO_BUILD_JOBS=1` and `RUST_TEST_THREADS=2`, then run `cargo test -p munarium-matrix-adapter-cosmos --test emulator -- --ignored --nocapture`. It prints a skip reason if Docker is unavailable.

The test uses the existing AMD64 pin `sha256:56ceb8385f33c873fddecb36a2ed6a9b13b44b083c68f2cc5629c96934035cd6`. The ARM64 pin `sha256:33e45798d0e7a6cfbeeb9585e63f91245f227f800b4edf725f811ff4ffa2d2ab` comes from the `vnext-preview` manifest in Microsoft Artifact Registry. The ARM64 emulator test remains to be run.

## Documentation basis

Checked 3 December 2026.

- Container metadata and partition paths. [Get a Collection](https://learn.microsoft.com/en-us/rest/api/cosmos-db/get-a-collection), [Cosmos partitioning](https://learn.microsoft.com/en-us/azure/cosmos-db/partitioning), [Hierarchical partition keys](https://learn.microsoft.com/en-us/azure/cosmos-db/hierarchical-partition-keys)
- Query requests, routing, continuation and gateway limits. [Query Documents](https://learn.microsoft.com/en-us/rest/api/cosmos-db/query-documents), [REST gateway queries](https://learn.microsoft.com/en-us/rest/api/cosmos-db/querying-cosmosdb-resources-using-the-rest-api), [Partition-key header example](https://learn.microsoft.com/en-us/rest/api/cosmos-db/create-a-document), [Pagination](https://learn.microsoft.com/en-us/cosmos-db/query/pagination)
- Parameter binding, type guards and composite indexes. [Parameterized queries](https://learn.microsoft.com/en-us/cosmos-db/query/parameterized-queries), [IS_NUMBER](https://learn.microsoft.com/en-us/cosmos-db/query/is-number), [IS_STRING](https://learn.microsoft.com/en-us/cosmos-db/query/is-string), [Indexing policies](https://learn.microsoft.com/en-us/azure/cosmos-db/nosql/how-to-manage-indexing-policy), [Missing composite index error](https://microsoftlearning.github.io/dp-420-cosmos-db-dev/instructions/24-query-optimization.html)
- Version and date headers, authorization, continuation, session tokens and 429 delays. [REST API versions](https://learn.microsoft.com/en-us/rest/api/documentdb/), [Common request headers](https://learn.microsoft.com/en-us/rest/api/cosmos-db/common-cosmosdb-rest-request-headers), [Access control](https://learn.microsoft.com/en-us/rest/api/cosmos-db/access-control-on-cosmosdb-resources), [Common response headers](https://learn.microsoft.com/en-us/rest/api/cosmos-db/common-cosmosdb-rest-response-headers)
- Managed and workload identity, Cosmos scope and least-privilege role. [Azure VM identity token](https://learn.microsoft.com/en-us/entra/identity/managed-identities-azure-resources/how-to-use-vm-token), [Federated client credentials](https://learn.microsoft.com/en-us/entra/identity-platform/v2-oauth2-client-creds-grant-flow), [Cosmos Rust SDK scope](https://github.com/Azure/azure-sdk-for-rust/issues/4998), [Data-plane security](https://learn.microsoft.com/en-us/azure/cosmos-db/reference-data-plane-security)
- Hosted managed identity endpoint, request headers, and parameters. [Azure Container Apps](https://learn.microsoft.com/en-us/azure/container-apps/managed-identity), [Azure App Service](https://learn.microsoft.com/en-us/azure/app-service/overview-managed-identity)
- Numeric precision and deletion behavior. [Service limits](https://learn.microsoft.com/en-us/azure/cosmos-db/concepts-limits), [Change feed modes](https://learn.microsoft.com/en-us/azure/cosmos-db/nosql/change-feed-modes)
- Emulator startup and fixture setup. [Linux vNext emulator](https://learn.microsoft.com/en-us/azure/cosmos-db/emulator-linux), [Create Database](https://learn.microsoft.com/en-us/rest/api/cosmos-db/create-a-database), [Create Collection](https://learn.microsoft.com/en-us/rest/api/cosmos-db/create-a-collection), [Create Document](https://learn.microsoft.com/en-us/rest/api/cosmos-db/create-a-document)
