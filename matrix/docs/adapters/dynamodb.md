# Amazon DynamoDB

The DynamoDB adapter supports Mode A and bounded Mode B queries for a single DynamoDB table.
Use `spec.adapter: dynamodb` in a `DataSource`. Matrix opens it directly as a
core adapter.
[Example DataSource](../../fixtures/assets/valid/dynamodb-datasource.yaml).

For DynamoDB Local on the same host as Matrix, set `MUNARIUM_MATRIX_DYNAMODB_LOCAL=1`
in the Matrix process for development or testing, and set `connection.emulatorEndpoint`
to an HTTP origin such as `http://127.0.0.1:8000/`, set
`egress.allowHosts: [127.0.0.1]`, and set `egress.allowPrivateRanges: true`.
Matrix accepts only a literal `127.0.0.1` address with an explicit port.
Source-native reads use fictional emulator credentials; class-bound reads use
the selected class credential, so configure fictional credentials for local
tests. Keep `connection.fips` false. Omit `emulatorEndpoint` for AWS.
The [fictional local fixture](../../fixtures/dynamodb-query-document/README.md)
includes setup commands, a DataSource, and a verified query contract.

## Table and projection

Set `connection.region`, `sync.entity.table`, and `sync.projection`.
Use a table name or table ARN in the configured region and partition.
List each top-level attribute in `connection.attributes` in projection order,
with its DynamoDB `kind` and typed Matrix `column`. Attribute names are case
sensitive. Declare the partition key and any sort key, in that order, as
non-null attributes.
`DescribeTable` verifies the key names and DynamoDB types, and accepts tables
in `ACTIVE` or `UPDATING` status. If DynamoDB reports `ResourceNotFound`
during a scan, Matrix discards the cached description and checks the table
again before the next scan. Matrix refuses projections whose aliased
expression would exceed DynamoDB's 4 KB limit.

| DynamoDB tag | Matrix type |
|---|---|
| `S`, `B`, `BOOL` | `string`, `bytes`, `bool`, respectively |
| `S` containing a UTC timestamp | `timestamp_tz`, with exactly six fractional digits and a `Z` suffix |
| `N` | `int64` or `decimal` at a declared scale |
| `NULL` | Null in a nullable column. A missing nullable attribute also produces null. |
| `M`, `L` | `json`. Nested DynamoDB tags distinguish numbers, strings, bytes, lists, and sets. Nested numbers keep exact decimal text across DynamoDB's full 38-digit range. |
| `SS`, `NS`, `BS` | `array` with elements of type `string`, `int64` or `decimal`, and `bytes`, respectively |

Sets have deterministic ordering in the output. DynamoDB supports up to 38
significant digits. Matrix's `rust_decimal` representation has a 96-bit
coefficient and a maximum scale of 28. A value outside that range, one that
would round at its declared scale, or an unexpected tag causes a typed refusal
that names the attribute. The schema fingerprint includes the declared
projection, column metadata, and key order.

## Scans, checkpoints, and coverage

A snapshot walks the table with paginated `Scan`. Set `connection.consistentRead` for
strongly consistent item reads. DynamoDB provides no point-in-time isolation
across the scan, so Matrix emits no native snapshot marker or source time-travel
claim. Leave `spec.snapshot` unset. Set `connection.segments` to 1 for a sequential scan or 2–16 to
evaluate multiple segments concurrently within the batch limits.

Each adapter batch reports the returned items and the number DynamoDB filtered
out. Together these give the number evaluated. `limits.maxRows` caps that number for the batch. A larger table
continues in subsequent batches, including on the initial sync. A continuation
remains active while any segment has pages left,
including when a page returns zero items. Persist the returned checkpoint after
committing the batch. Resuming uses each segment's `LastEvaluatedKey` as that
segment's `ExclusiveStartKey` without interpreting its key values as Matrix
columns. The checkpoint binds that cursor to the configured table, segment, and
scan settings. If the serialized cursor exceeds 64 KiB, Matrix refuses the
batch with `checkpoint_gap`. An empty or omitted key completes the segment.
When AWS omits `Count`, Matrix counts the returned items. A filtered page needs
`ScannedCount` to substantiate the evaluated-row budget and the exclusion count.
Replaying a batch against a stable table reproduces its row identities.
Concurrent writes can change results from a repeated scan.
A completed checkpoint clears its cursors so the next run can start a new scan.
If a page exceeds the byte budget, Matrix halves its requested `Limit` and
retries from the same cursor. An oversized single-item response is refused
with the table and segment named. If parallel responses together exceed the
budget, later segments keep their cursors for the next batch. AWS may also
stop a page at its own 1 MB data limit before reaching the requested row limit.
Matrix requests `ReturnConsumedCapacity: TOTAL` on Scan and emits the reported
units in debug tracing for decoded pages. The adapter has no RCU budget. Use
the units to tune the segment count and scan cadence to your provisioned
capacity. Sealed coverage evidence carries row counts.

The Matrix scheduler advances one batch per run. It currently reports
`up_to_date` for an empty filtered batch even when a scan cursor remains open.
Later scheduler runs resume the scan. The worker's evidence describes the
run's row count. It labels exclusions as row-limit exclusions, including
items excluded by a DynamoDB watermark filter. Use adapter batch counts for
the filtering breakdown until worker coverage reporting is qualified.

For a timestamp watermark, declare a non-null `S` column of type
`timestamp_tz`. Use `sync.watermark.inclusive: true` and omit `tieBreak`.
Store fixed-width UTC text such as `2026-12-03T12:00:00.000000Z` so DynamoDB's
string order matches time order. Matrix captures the start time of the pass,
subtracts `connection.watermarkLookbackSeconds` (default 300), and persists
that timestamp as the lower bound for the next pass when all segments finish.
Writer clock skew, delayed visibility, and backdated writes must fit inside
that overlap. A row reread in the overlap uploads to the same primary-key
document path, replacing changed content or reusing identical bytes.

To use a non-timestamp monotonic `S` or `N` column, explicitly set
`connection.allowMaxObservedWatermark: true`. These passes promote the
greatest observed watermark and optional tie-break pair. An exclusive boundary
requires a tie-break column. An item written after its key was scanned can be
lost from subsequent passes if its pair sorts below the maximum later observed
in that same pass. With an exclusive boundary, an equal pair is also skipped.
The watermark filter **still scans the whole table**. Read capacity is charged
for evaluated items before the filter, and strongly consistent reads consume
more capacity.

DynamoDB Scan provides no deletion or item ACL events. Omit `sync.deletes` or
set its kind to `unsupported`. Discovering an absent key requires comparing two
full scans. The adapter emits no tombstone and
provides no deletion or ACL lag bound. Coverage freshness depends on scan
cadence and duration. DynamoDB Streams and export to S3 are future design
options.

## Mode B queries

```mermaid
flowchart LR
    A[Reviewed QueryContract] --> B[Allowlist compiler]
    B --> C[Bound PartiQL parameters]
    C --> D[DynamoDB pages]
    D --> E[Typed result and derivations]
    E --> F[Sealed evidence in Server]
```

The [local fixture](../../fixtures/dynamodb-query-document/README.md) gives
commands for a fresh DynamoDB Local container, seeds fictional rows and
validates the source and contract. Its emulator test runs the verified
question and seals the answer to a Server test double. It does not establish
that a real Server indexed the answer. The fixture also includes a separate
[Server search walkthrough](../../fixtures/dynamodb-query-document/README.md#run-through-server-search),
run with the integrated query-document feature and a local Server.

Declare a reviewed statement under `statementByDialect.dynamodb-partiql`, with
exactly one table in `reads.tables`. The current compiler accepts simple,
case-sensitive ASCII identifiers, an explicit projection, and `=`, `<`, `<=`,
`>` or `>=` comparisons joined by `AND`. Every value in a predicate must be a declared
named parameter. By default the query must constrain the configured partition
key by equality. A reviewed contract can opt into a budgeted full scan by
starting its statement with the exact annotation `/* matrix:allow-scan */ `,
including the space after it. Matrix checks that annotation as part of the
reviewed plan and removes it before sending the statement to DynamoDB.
Wildcards, joins, functions, ordering, aggregates, writes and other PartiQL
constructs are refused. Results must use the source projection's
declared names and types in the contract's column order. Compute totals with
Matrix derivations over the sealed cells.

For example, this statement opts into a scan of the table declared in
`reads.tables` and is still subject to the contract's effective limits:

```yaml
statementByDialect:
  dynamodb-partiql:
    inline: '/* matrix:allow-scan */ SELECT id, version, amount FROM Inventory'
```

The fictional [customer balance contract](../../fixtures/assets/valid/contract.dynamodb-customer-balance.yaml)
shows a date parameter and a `total_balance` derivation. Its verified question
uses the data seeded by the DynamoDB Local adapter test. A date predicate on
current items alone does not reconstruct deleted or overwritten items; use it
for a capture-now slice unless the source and reviewed contract preserve the
history needed for a backfill.

The adapter sends positional parameters separately from the statement. It
requests one evaluated item per page, because `ExecuteStatement` does not
report the number evaluated. The effective row limit therefore bounds page
requests conservatively, and a continuation without a usable token refuses
with `partial_result`. A byte or deadline limit refuses the result instead of
sealing a partial answer. `connection.consistentRead` chooses strong or
eventual item reads; neither gives snapshot isolation across pages. The
manifest records the consistency choice, execution times and no snapshot
marker. DynamoDB offers no query time travel. Historical query-document
backfills require the separately declared and reviewed history capability.
Past-slice PartiQL queries must use one flat table scope, with its declared
effective-time attribute directly bounded by the slice; subqueries and joins
are refused. Comments are refused in past-slice statements; the
`/* matrix:allow-scan */ ` annotation at the start of the statement remains
accepted. Match identifier case exactly. See the
[historical-slice rules](../guides/query-documents.md#historical-slices).

### Query configuration reference

The following fields affect this adapter's query path. The
[Mode B guide](../guides/mode-b-query.md) describes shared contract fields and
the [source example](../../fixtures/dynamodb-query-document/source.yaml)
shows a complete declaration.

| Field | Default | Requirement or limit |
|---|---|---|
| `connection.region` | Required | AWS region containing the table; also required for DynamoDB Local. |
| `connection.attributes` | Required | Typed top-level attributes in exactly the order of `sync.projection`. The partition key and optional sort key must be non-null. |
| `connection.consistentRead` | `false` | `true` requests strongly consistent item reads; it does not isolate a multi-page result. |
| `connection.fips` | `false` | Selects supported AWS FIPS endpoints. Must be `false` with `emulatorEndpoint`. |
| `connection.emulatorEndpoint` | Absent | Optional literal loopback HTTP origin with an explicit port. Requires `MUNARIUM_MATRIX_DYNAMODB_LOCAL=1`; egress must allow `127.0.0.1` and private ranges. |
| `connection.segments` | `1` | Range 1–16; applies to Mode A scans, not PartiQL. |
| `connection.watermarkLookbackSeconds` | `300` | Mode A timestamp watermark overlap, in seconds; does not change query snapshots. |
| `connection.allowMaxObservedWatermark` | `false` | Opts into Mode A non-timestamp watermark behavior; does not change query snapshots. |
| `sync.entity.table`, `sync.entity.key` | Required | One configured table and one partition key, with an optional sort key. |
| `sync.projection` | Required | Must match the ordered attribute declarations. The generated projection expression is limited to 4 KiB. |
| `statementByDialect.dynamodb-partiql` | Required for DynamoDB queries | Use a reviewed inline statement in the supported subset. Prefix `/* matrix:allow-scan */ ` only when a full scan is reviewed. A file-backed declaration also requires a hash and a caller that loads its contents before execution. |
| `parameters` | Empty | Declare every named predicate parameter and its Matrix type; mark mandatory values `required: true`. Values are bound separately. |
| `reads.tables`, `reads.columns` | Empty | Declare one table and every source attribute used in the statement, including filters. |
| `result.columns`, `result.columnOrder` | Columns required; order defaults to sorted column names | Use the projected source names and types in statement order; identify rows with keys or a total order. Declare `columnOrder` when statement order differs from sorted names. |
| `result.derivations` | Empty | Declare calculations such as `sum` over sealed result columns. |
| `policy.deniedColumns` | Empty | Denied attributes cannot appear in any clause, even if listed in `reads.columns`. |
| `limits.maxRows`, `limits.maxBytes`, `limits.timeoutMs` | `500`, `1048576`, `6000` | Effective limits are the smallest of the source, contract and request limits. For PartiQL, each page consumes one row of the conservative page budget. |
| `evidence.retentionDays`, `evidence.replayLevel` | `400`, `sealed_result` | Govern sealed evidence retention and replay; they do not create source time travel. |
| `verifiedQuestions` | Empty | Optional parameter sets and expected invariants. A contract with questions is verified before use and when its declared source fingerprint changes. |

### Troubleshooting query refusals

| Refusal | What to check |
|---|---|
| `not_covered` | Use one declared table, an explicit projection and supported comparisons; include partition-key equality or explicitly declare a reviewed scan, and declare all parameters and attributes. Writes are refused. |
| `policy_denied` | Remove the denied attribute from every clause, or review the policy and source scope before changing it. For an endpoint refusal, check the egress allowlist. |
| `schema_drift` | Compare the table keys and the contract's result names, types and nullability with the source projection. Reverify after correcting the declaration. |
| `partial_result` | The source did not provide a usable continuation. Retry the complete query; do not treat returned pages as a complete result. |
| `budget_exceeded`, `result_too_large`, `result_truncated` | Narrow the reviewed query or adjust authorized limits. A truncated result cannot substantiate a derivation total. |
| `deadline_exceeded` | Retry with an appropriate deadline or reduce the amount read. |
| `credential_unresolved` | Check the configured AWS credential provider and its access to the table. DynamoDB Local uses its own fictional credentials. |

See the [refusal registry](../errors.md) for the complete definitions. A
failed verified question requires correcting its fixture or contract and
running verification again; a passing expectation is not proof of historical
completeness.

## AWS access

Grant the process role `dynamodb:Scan`, `dynamodb:PartiQLSelect` and `dynamodb:DescribeTable` on the
declared table ARN. For tables encrypted with a customer-managed key,
authorize the required KMS use, including `kms:Decrypt` on that key through
DynamoDB, in the IAM and KMS key policies. `DescribeTable` verifies the table
key. The operator controls the IAM grant.
Matrix refuses declarations that require it to prove read-only IAM privileges,
non-ownership, or row-level authorization from DynamoDB. The example explicitly
waives those IAM posture checks and uses a single `source_native` collection.
Mode A uses the ambient IAM grant. Mode B can instead bind a separate credential
to each declared authorization class. The runtime refuses
multiple configured Matrix tenants. Use separate Matrix instances and database
scopes for tenants with distinct AWS permissions. Matrix sends only
`DescribeTable`, `Scan` and read-only `ExecuteStatement` requests to DynamoDB in production.

For Mode B class-specific access, declare `authorization.strategy` as
`per_class_principals` and set each class's `credentialRef` to an `env:` or
`file:` secret reference. Each secret resolves to a JSON object with nonempty
`accessKeyId` and `secretAccessKey` strings and an optional `sessionToken`.
Keep these values in the secret store or local environment, not in the asset.
Matrix opens a separate client for the selected class and refuses an unresolved
or invalid secret rather than using ambient credentials. Replace temporary
credentials before they expire. Mode A does not support per-class credentials.

Matrix selects the first configured provider in this order. This gives
explicitly provisioned workload identity precedence over inherited static
environment credentials and uses EC2 instance metadata as a fallback.
A provider failure produces a refusal. Empty environment settings are ignored.

1. **Web identity (EKS IRSA).** Set `AWS_WEB_IDENTITY_TOKEN_FILE` and
   `AWS_ROLE_ARN`. `AWS_ROLE_SESSION_NAME` is optional. Matrix exchanges the
   token for a session through regional STS in `connection.region`. Set
   `AWS_ROLE_SESSION_NAME` to a valid STS name of 2–64 characters or omit it
   for `munarium-matrix`. Matrix rereads the token file once after STS reports
   an expired or invalid identity token.
2. **Container credentials (ECS task roles and EKS Pod Identity).** Matrix
   resolves `AWS_CONTAINER_CREDENTIALS_RELATIVE_URI` against `169.254.170.2`,
   or uses `AWS_CONTAINER_CREDENTIALS_FULL_URI` if the relative URI is unset.
   It sends the configured value as the HTTP `Authorization` header.
   `AWS_CONTAINER_AUTHORIZATION_TOKEN_FILE` takes precedence over
   `AWS_CONTAINER_AUTHORIZATION_TOKEN`. Matrix fetches fresh credentials on
   the next operation if the endpoint omits `Expiration`.
3. **Static environment.** Set `AWS_ACCESS_KEY_ID`, `AWS_SECRET_ACCESS_KEY`,
   and `AWS_SESSION_TOKEN` when using temporary credentials.
4. **EC2 instance metadata.** When none of the preceding providers is
   configured, Matrix uses IMDSv2 at `169.254.169.254`. Select `[fd00:ec2::254]`
   with `AWS_EC2_METADATA_SERVICE_ENDPOINT_MODE=IPv6` or override the endpoint
   explicitly through `AWS_EC2_METADATA_SERVICE_ENDPOINT`. Containerized IMDSv2
   deployments need `HttpPutResponseHopLimit` of at least 2. Set
   `AWS_EC2_METADATA_DISABLED=true` to disable this fallback.

Allowlist the exact regional DynamoDB hostname and the selected credential
endpoint in `egress.allowHosts`. Link-local and loopback endpoints also require
`egress.allowPrivateRanges: true`, as do the IPv6 metadata addresses. List
`[fd00:ec2::23]` for IPv6 EKS Pod Identity or `[fd00:ec2::254]` for IPv6 IMDSv2,
including the brackets. Matrix uses HTTPS for DynamoDB and STS. Container credential
endpoints use HTTPS, or HTTP on AWS agent addresses and literal loopback
addresses, including `localhost` when its connection resolves to loopback.
Matrix supports the commercial, GovCloud (US), and China partitions. The
commercial and GovCloud domains use `amazonaws.com`. China uses
`amazonaws.com.cn`. Set `connection.fips: true` to use documented FIPS
endpoints in the listed US and Canadian regions and GovCloud. GovCloud STS's
regional endpoint is already the FIPS endpoint. China has no supported FIPS
option. Egress must allow the exact endpoints chosen. The flag selects AWS's
endpoint. Matrix continues using its ring-based TLS configuration.

Matrix disables redirects and proxies and refreshes temporary
credentials before expiry. DynamoDB requests use AWS Signature Version 4. The
adapter retries throttling and transient Scan and DescribeTable failures up to
three times (four attempts total) with jittered exponential backoff. Scan and
DescribeTable share a retry quota that starts at 500 tokens. Matrix charges
14 tokens for a transient retry and 5 for a throttling retry, following the
AWS SDK standard-mode costs documented for the `AWS_NEW_RETRIES_2026=true`
opt-in. Matrix applies these costs automatically.
[AWS retry quota](https://docs.aws.amazon.com/sdkref/latest/guide/feature-retry-behavior.html#retry-quota).

Initial Scan requests are limited by the configured segment count. An expired
or unrecognized AWS session triggers
one refresh within the request attempt limit when using a rotating provider.
Static credentials that AWS rejects produce `credential_unresolved`.
Credential requests have a
separate two-retry limit. Retry delays respect `Retry-After` and AWS's
`x-amz-retry-after` guidance within the operation deadline. A standard
`Retry-After` longer than the adapter's per-retry limit stops the current
operation. Successful JSON responses require no checksum or request-ID header.

Unsupported query and scan configurations return `not_covered`. A key type
that disagrees with the table description returns `schema_drift`.
Expect `policy_delegation_unavailable` for per-class Mode A or multi-tenant use,
`policy_denied` for endpoints blocked by the egress policy and `credential_unresolved` when the
selected credential provider cannot supply a usable identity. An expired
batch deadline returns `deadline_exceeded`. See the [refusal registry](../errors.md).

## Verification

**Live validation. To be validated.** Validation against Amazon DynamoDB
requires a dedicated AWS test account to verify IAM, KMS, throughput and
fleet coverage.

The default crate tests use fictional values and an Axum fake. The official
DynamoDB Local tier is opt-in. It seeds a disposable in-memory database,
binds a dynamically allocated loopback port, and removes its test container.
The test prints a skip reason if Docker is unavailable.

```powershell
$env:CARGO_BUILD_JOBS = '1'
$env:RUST_TEST_THREADS = '2'
cargo test -p munarium-matrix-adapter-dynamodb
cargo test -p munarium-matrix-adapter-dynamodb dynamodb_local -- --ignored --nocapture
```

DynamoDB Local 3.3.2 pins `sha256:bc216b4351fab2299ed73511118405721ecc6e26d9a231344b08dc3e8bdddcaf`
on amd64 and `sha256:446231fef0b932e294c58f308f83ba8a582eb87837c3d4a45b25a7994c623c93`
on arm64. Local qualification covers protocol behavior.

The [conformance registry](../../conformance/SCENARIOS.md) includes DynamoDB's
sealed replay declaration (G2), a verified query sealed through the worker (G3),
and refusals for unverified statements and unsupported Mode A delegation (G7). The
`dynamodb-fake` tier runs in the adapter crate and
exercises stable record identity (G1), paginated row coverage (G4), and exact
typed cells used in Matrix derivations (G5). Run it with
`cargo test -p munarium-matrix-adapter-dynamodb` or `cargo test --workspace`.
The conformance crate verifies the four fake scenario registrations against
the adapter's test functions. The existing renderer and sealing suites cover
the shared parts of those guarantees.

| Guarantee | DynamoDB scope |
|---|---|
| G2 source time travel | Scan and PartiQL have no point-in-time snapshot or source query time travel. Only sealed-result replay applies. |
| G3 native query provenance | Mode B records the reviewed plan and bound parameter hashes. DynamoDB Local tests seal a verified question through a mock Server, and the query-document fixture indexes results in a local Server. Live AWS qualification remains open. |
| G5 native derivations | Scan returns typed cells. Matrix's shared derivation checks apply to sealed cells. |
| G6 native row authorization | Mode A Scan uses one ambient role. Mode B can bind a class-specific credential; live IAM and KMS policy remain open qualification. |

Capacity units are available in adapter telemetry. Adding units to sealed
coverage would require the worker and evidence format to carry those values.

## Documentation basis

Checked on 2026-12-03. Error-type and IMDS mode handling were rechecked on
2026-12-04.

- `Scan` request and response, continuation, read consistency, filters,
  projection aliases, parallel segments, and read-capacity cost.
  [Scan API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_Scan.html),
  [Scanning tables](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Scan.html),
  [DynamoDB service constraints](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Constraints.html),
  [Expressions](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Expressions.OperatorsAndFunctions.html),
  [Expression aliases](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Expressions.ExpressionAttributeNames.html).
- `DescribeTable` request and response and the table-scoped IAM actions.
  [DescribeTable API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_DescribeTable.html),
  [Optional table fields](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_TableDescription.html),
  [DynamoDB IAM actions](https://docs.aws.amazon.com/service-authorization/latest/reference/list_dynamodb.html).
- Customer-managed key permissions.
  [DynamoDB encryption at rest](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/encryption.usagenotes.html).
- Typed values, numeric precision, JSON protocol, and throttling responses.
  [AttributeValue API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_AttributeValue.html),
  [DynamoDB types](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/HowItWorks.NamingRulesDataTypes.html),
  [Low-level API](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Programming.LowLevelAPI.html),
  [AWS JSON 1.0 error responses](https://smithy.io/2.0/aws/protocols/aws-json-1_0-protocol.html),
  [Error handling](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Programming.Errors.html),
  [Matrix's decimal representation](https://docs.rs/rust_decimal/1.42.1/rust_decimal/struct.Decimal.html).
- Transient failures, retry timing, and server-provided delay hints.
  [AWS retry behavior](https://docs.aws.amazon.com/sdkref/latest/guide/feature-retry-behavior.html),
  [HTTP Retry-After](https://www.rfc-editor.org/rfc/rfc9110.html#name-retry-after),
  [EC2 metadata response codes](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instancedata-data-retrieval.html).
- Regional hosts, web identity exchange, and signing.
  [DynamoDB endpoints](https://docs.aws.amazon.com/general/latest/gr/ddb.html),
  [STS endpoints](https://docs.aws.amazon.com/general/latest/gr/sts.html),
  [AWS SDK endpoint variants](https://github.com/boto/botocore/blob/develop/botocore/data/endpoints.json),
  [AssumeRoleWithWebIdentity API](https://docs.aws.amazon.com/STS/latest/APIReference/API_AssumeRoleWithWebIdentity.html),
  [AWS Query protocol](https://docs.aws.amazon.com/IAM/latest/UserGuide/programming.html),
  [AWS web identity environment](https://docs.aws.amazon.com/sdkref/latest/guide/access-assume-role-web.html),
  [AWS static credential environment](https://docs.aws.amazon.com/sdkref/latest/guide/feature-static-credentials.html),
  [SigV4 canonical request](https://docs.aws.amazon.com/IAM/latest/UserGuide/reference_sigv-create-signed-request.html),
  [Standard POST vector](https://raw.githubusercontent.com/awslabs/aws-c-auth/main/tests/aws-signing-test-suite/v4/post-vanilla/header-signature.txt),
  [Header-case POST vector](https://raw.githubusercontent.com/awslabs/aws-c-auth/main/tests/aws-signing-test-suite/v4/post-header-value-case/header-signature.txt).
- ECS and EKS credential GET, its authorization header and temporary
  credential fields, and the IMDSv2 token PUT and role credential GETs.
  [Container credential provider](https://docs.aws.amazon.com/sdkref/latest/guide/feature-container-credentials.html),
  [ECS task credentials](https://docs.aws.amazon.com/AmazonECS/latest/developerguide/security-iam-roles.html),
  [EKS Pod Identity](https://docs.aws.amazon.com/eks/latest/userguide/pod-id-how-it-works.html),
  [EKS agent addresses](https://docs.aws.amazon.com/eks/latest/userguide/pod-id-agent-setup.html),
  [IMDS credential provider](https://docs.aws.amazon.com/sdkref/latest/guide/feature-imds-credentials.html),
  [IMDS endpoint mode parsing in the AWS SDK for Rust](https://github.com/awslabs/aws-sdk-rust/blob/main/sdk/aws-config/src/imds/client.rs),
  [IMDSv2 protocol](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/configuring-instance-metadata-service.html),
  [Instance role credentials](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instance-metadata-security-credentials.html).
- Local tier setup and its test-only write calls.
  [DynamoDB Local setup](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/DynamoDBLocal.DownloadingAndRunning.html),
  [DynamoDB Local behavior](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/DynamoDBLocal.UsageNotes.html),
  [Official image tags](https://hub.docker.com/r/amazon/dynamodb-local/tags),
  [CreateTable API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_CreateTable.html),
  [PutItem API](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_PutItem.html).
- Future design options.
  [DynamoDB Streams](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/Streams.html),
  [Export to S3](https://docs.aws.amazon.com/amazondynamodb/latest/developerguide/S3DataExport.HowItWorks.html),
  [PartiQL ExecuteStatement](https://docs.aws.amazon.com/amazondynamodb/latest/APIReference/API_ExecuteStatement.html).
