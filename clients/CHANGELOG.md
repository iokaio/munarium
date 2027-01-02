# Munarium clients — release notes

## Unreleased

- The complete Server API has `ListEvaluations` and `GetEvaluation`, which return
  the [evaluations run in the console](../server/docs/guides/console-evaluations.md)
  to the management role.
- The generated answer reference models have `regions`, `region_missing`,
  `page_basis` and `page_missing`. See [citation locators](../server/docs/reference/citation-locators.md#open-a-cited-page).

- The generated models have `multi_collection` in the requests and replies of
  collection queries and composed answers. It returns
  [possible conflicts between collections](README.md#multi-collection-answers)
  for a single question.

- One batch and one chunk of a bulk upload can have 5,000 files instead of 500.
  The clients refuse only larger ones. Server 1.6 accepts at most 500, so
  update every Server before you send more.

- The OpenAPI models contain the new `QuotaChange` for `PUT /v1/quotas`.
  The model `Change`, which the document named for that request, has the
  fields of a review decision and is now called `ReviewChange`. Rename it
  where you use it.

- State a [document date](docs/guides/ingest.md#document-dates) on every typed
  upload: `document_date` on `put_source` and on files and manifest entries in
  Python, `SourceMeta`, files and entries in Rust, `SourceMeta` and
  `DocumentDate` in .NET, `withDocumentDate` in Java. Results carry the stored
  date and say when an upload removed one. The complete Server API accepts the
  `x-document-date` source header. Upgrade loaders before you state dates: an
  upload by an earlier client removes the date of its path without mentioning it.
  Rust struct literals of `SourceMeta`, `IngestFileRequest` and
  `BulkManifestEntry` need the new field or `..Default::default()`. Literals of
  the results `PutSourceResponse` and `IngestResultDto` need both new fields.

- The released Python response models now accept unknown claim types,
  statuses, provenance values and finding severities over REST. Previously
  these raised validation errors. As in gRPC, unknown claim types become
  `fact`, statuses become `disputed`, provenance becomes `emergent` and
  severities become `block`. The new
  [`models_generated` module](python/README.md#openapi-models-in-this-checkout)
  keeps the original strings.
- Rust typed ledger responses use the same fallbacks for unknown REST labels.
  The new OpenAPI models in [Rust](rust/README.md#openapi-models-in-this-checkout),
  [.NET](dotnet/README.md#openapi-models-in-this-checkout) and
  [Java](java/README.md#openapi-models-in-this-checkout) keep the original
  labels alongside the existing client types.

- The .NET, Java and Python clients can now say whether a list of issued tokens
  is complete. `ListResultAsync`, `listResult` and `list_result` return the
  tokens together with `truncated`. The existing list methods are unchanged, and the
  [Rust client](docs/guides/tokens-and-reports.md#the-issuance-audit--revoke)
  already returned it.

- Use [`ServerApiService`](README.md#choosing-a-grpc-service) for new gRPC calls.
  Existing typed calls remain supported.

- The four complete Server API clients support [report paging](docs/guides/tokens-and-reports.md#report-pages)
  over REST and gRPC. A new request can reuse the filters while changing
  the page size and continuation.

- On updated servers, a pending direct build can report `waiting_memory` in
  job progress. A failed build can return the
  [`staging_space` code](../server/docs/api/errors.md#job-failure-staging_space)
  when staging space is insufficient before extraction.

- Python, Rust, Java and .NET expose the quota name and wait separately
  from overload and provider rate limits. Only a minute refusal with a
  valid delay can trigger a quota retry. Existing attempt timeouts and
  send-once rules still apply.

- Rust, Python, .NET and Java support certified answer review operations,
  the first-turn opt-out, the review ID and date, and counts in usage reports.
  See [certified answers](README.md#certified-answers).

- Rust, Python, .NET and Java expose [multi-collection answers](../server/docs/guides/multi-collection.md)
  over REST and gRPC when a runbook version opts in.
- List review items, read history and record review actions through the
  [complete Server API](README.md#review-queue) in Rust, Python, .NET and Java.

- Python and Java now use the same fixed certificate failure messages as
  Rust and .NET on REST and gRPC, including the complete Server API.
  Certificate verification and retry rules are unchanged.

- Stream a retained original with `download_original`, `DownloadOriginalAsync`
  or `downloadOriginal`. The clients verify length and SHA-256 at stream end
  and report a missing operation on older servers.
- On REST and gRPC, all four clients wait at least the Server delay before
  retrying or return the error if the wait exceeds the attempt timeout.
  Rust returns `Overloaded` directly and does not expose the overload delay
  on the error. The complete Server API still sends each call once.

- Rust, Python, .NET and Java can create and list answer feedback and
  vocabulary proposals through `ServerApiClient` over REST and gRPC.
  Older Servers that lack these routes produce a clear server error.

- Rust, Python, .NET and Java read optional statement support receipts on
  completing runbook turns over REST and gRPC. Older Servers omit the field.

- Rust, Python, .NET and Java clients carry optional
  [document filters](../server/docs/api/rest.md#document-filters) on turns
  and expose the applied filter on search and turn results. In Rust use
  `search_disclosed`, `turn_covered` or `turn_stream_covered`. Upgrade Server
  before using this option. Older servers may ignore new turn fields.

- The complete Server API clients for Rust, Python, .NET and Java add
  [read grants](../server/docs/guides/application-credentials.md#read-grants-for-a-user-or-a-scheduled-service)
  on REST and gRPC. Exchange an application key for user or service access.
  Use `ManageApplicationGrants` to list, reconcile and revoke the application's grants.

- The complete Server API clients for Rust, Python, .NET and Java add
  [application administration and key exchange](../server/docs/guides/application-credentials.md)
  on REST and gRPC. Replaying an operation returns a receipt without the key or token.

- Read or count a whole sealed evidence table in one call: Rust
  `all_evidence_rows` / `count_evidence_rows`, Python `all_rows` / `count_rows`
  (sync and async), .NET `AllRowsAsync` / `CountRowsAsync`, Java
  `allEvidenceRows` / `countEvidenceRows` (sync and async). Each call checks the
  whole page sequence and discards partial results on failure. Cancelling a
  Java whole-table future stops subsequent page requests.
  Servers 1.5 and 1.6 can return wrong rows and a wrong count without an
  error. During a rolling upgrade, one read can mix pages from old and new
  replicas. For exact sealed rows and counts, use Server 1.7.0 or later on
  every replica. Older versions can drop blank lines, split quoted line
  breaks, return NULL as empty text and merge columns with duplicate names.
  Their totals can agree with those incorrect pages.
  [Guide](docs/guides/evidence.md#read-or-count-a-whole-table)
- An evidence row page must now carry `evidence_id`, `from`, `rows`, `total` and
  `has_more` with the right types, and every row must be an object. Clients
  used to read some missing fields as zero, empty or false. The read now fails
  with the client's unexpected-response error. Server 1.5 and 1.6 already send
  every field.
- In the [planned Python client 1.7.0](docs/concepts/compatibility-and-errors.md#python-client-170-migration),
  `EvidenceRows` needs all five fields when you construct it, and
  `total` is an `int`. An undecodable reply to `evidence.rows` raises
  `UnexpectedError` instead of pydantic's `ValidationError`. Rust, .NET and Java
  keep their existing types, constructors and plane interfaces.
- Python evidence packages: an incomplete row page is now recorded as
  `inconsistent_row_projection`. A page marked as having more rows used to be
  recorded as `table_exceeds_export_limit` even when its total was within the
  export limit. Both statuses still allow a package without that table’s rows.
  Export now stops with `EvidencePackageError` and writes no package if a page
  lacks `evidence_id`, `from`, `rows`, `total` or `has_more` (`from_` cannot replace
  `from`), supplies a null or negative `total` or one above `2^64 - 1`, or relies
  on type conversion such as a string for a count.
- Python: `munarium-client` now declares `grpcio>=1.83.1` instead of
  `grpcio>=1.83`. With grpcio 1.83.0, `import munarium_client` raises
  `RuntimeError`, even for REST-only use, because it loads a generated gRPC
  stub that requires 1.83.1. If an environment, pin, constraint or lock file
  holds grpcio at 1.83.0, upgrade it to 1.83.1 or later. The `dev` extra's
  `grpcio-tools` pin, used to generate the stubs, is unchanged.

- Rust and .NET: when the client refuses the Server's certificate, the
  transport error now says `server certificate verification failed`. It adds
  `the authority is untrusted` or `the host name does not match` when the TLS
  library reports that cause. This covers REST, gRPC and `ServerApiClient`.
  Before, Rust reported only a failed request and .NET pointed to an inner
  exception that it did not include. Error types and the
  may-have-reached-server flag are unchanged.
  [Causes and fixes](README.md#connect-to-a-server-with-a-private-ca)
- Rust: a reply that ends before its body is complete is now a `Transport`
  error with `may_have_reached_server: true`, over REST and gRPC. It was
  `Unexpected`, so reads did not retry it. Reads now follow `read_retries`, and
  commands and other writes are still sent once. A complete reply with
  undecodable JSON stays `Unexpected`.
- Rust: connection error messages no longer contain the request URL. They name
  the underlying cause instead, for example a refused connection.
- .NET: `ServerApiClient` over REST now raises `MunariumTransportException` for
  a reply that ends early and for a stream that cannot connect. Before, some of
  these failures surfaced as `IOException` or `HttpRequestException`.

## 1.6.0

- The Rust, Python, .NET, and Java clients target Server 1.6.0 and declare
  support for Server 1.6 and 1.5.

- A Server endpoint given as `host:port` now uses TLS in all four SDKs,
  including for gRPC. Change local plaintext targets to `http://host:port`
  and start Server with `MUNARIUM_TLS=disabled`. Scheme matching is
  case-insensitive. SDK-owned REST connections refuse redirects, and a
  configured TLS CA bundle that cannot be read or parsed raises the SDK's
  invalid-input error.
- Pass `--ca-bundle-file` to `munarium-evidence create` for a private CA
  on REST or with `--grpc`.

- Connect over HTTPS to Server's REST and gRPC listeners with a private PEM
  CA bundle in Rust, Python, .NET and Java. The bundle extends default trust
  and the clients verify the certificate chain and host name. Server 1.6
  uses TLS by default. [Client setup](README.md#connect-to-a-server-with-a-private-ca)
- The complete API exposes the console action audit, live inference status,
  and inference reporting as additive management reads over both transports.
  [Operator report methods](docs/guides/tokens-and-reports.md#console-actions-and-inference)

- Read a session turn's skipped collections (Server 1.6.0). Each stored turn
  gains an optional `skipped` list of `{collection, reason}` (Rust
  `SkippedCollectionDto`, Python `SkippedCollection`, .NET `SkippedCollection`,
  Java `SessionsApi.SkippedCollection`). An empty list means none was skipped;
  null means not recorded, for a turn from before Server 1.6.0 or an older
  Server. The typed gRPC transports read the new `SessionTurn.skipped_json`
  field (8) and map it to the same shape; a value that does not parse is null
  rather than failing the session read. Python's committed protobuf stubs are
  regenerated; Java keeps the previous `SessionTurn` constructor.

## 1.5.3 — 2026-12-07, Server 1.5.3 clients

- Align the Rust, Python, .NET and Java package versions and version-handshake
  targets with Server 1.5.3. The declared support range covers Server 1.5 and 1.4.
- See the [registry status](README.md#installation-and-publication) for 1.5.3 availability.

## 1.5.2 — 2026-12-06, Server 1.5.2 clients

- Publish all four clients and the Rust wire crates at 1.5.2 through
  `iokaio/munarium-clients-publish`.
- Exercise 64-, 768- and 4,096-dimension semantic bindings through the complete
  API, and JSON pass-through of index dimensions at those values and 1,024.
  Server 1.5.2 supports 64–4,096 dimensions; earlier Servers refuse bindings
  outside their supported dimension.
- The binding uses the existing JSON API; no client wire schema change is needed.

## 1.5.1 — 2026-12-05, Server 1.5 maintenance clients

This is the source and client-package release date; the Server image was published on 2026-12-06 UTC.

- Publish the four Server client packages and Rust wire crates at 1.5.1 through
  `iokaio/munarium-clients-publish`.
- Server's 1.5.1 image is the first from its own signed workflow,
  with certificate identity
  `https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main`.
- There are no client or Server API changes in this maintenance release.

## 1.5.0 — 2026-12-05, Server 1.5 clients

- Python adds an experimental v0 evidence ZIP API and `munarium-evidence` CLI.
  Exports preserve checked-answer status, cited excerpts, available locators and
  provenance. Sealed Matrix CSV is included when the public row read reproduces
  the sealed digest. The optional `office` extra adds DOCX, XLSX and PPTX output.
- Align source package versions, version-handshake targets and Rust wire crates
  with Server 1.5.0; the declared N/N-1 range is 1.5/1.4, pending qualification.
  Published 1.4.0 packages keep their 1.4/1.3 range.
- Include the client changes made since the 1.4.0 publication for the Server 1.5
  wire fields.
- Publish all four clients and the two Rust wire crates through
  `iokaio/munarium-clients-publish`, using the verified Server 1.5.0 source.
  See the [publication record](README.md#installation-and-publication) for
  tags and registry links. Publication does not establish additional N-1 or
  platform qualification.
- Expose the Server 1.5 wire fields on the typed facades over REST, SSE and
  typed gRPC: the turn option `collection_availability` (`report` | `require`)
  with the response `coverage` and the per-member `outcome`/`reason` progress
  members (C1), and the search option `disclose_execution` with the response
  `execution` (R1). Each option is sent only when set and each response member
  is optional, so requests to and responses from a Server 1.4 are unchanged.
  Rust adds `turn_covered`, `turn_stream_covered` and `search_disclosed`, whose
  default trait implementations keep existing implementers compiling; its
  `turn`, `turn_stream` and `search` refuse the new options client-side rather
  than drop their response members.
- Expose the multi-collection read `execution` (IR-3: `version`, `stages`, one
  receipt per enrolled member and stage) on the typed turn result over REST
  and SSE `done`, and the optional `collection` member on every stage receipt,
  including a single search's `execution.stages`. Both are optional, so a turn
  of unenrolled collections or from a Server 1.4 decodes unchanged. Typed gRPC
  `TurnResponse` carries no such field, so the gRPC result's `execution` is
  always absent. Rust already decodes both through `turn_covered` and
  `turn_stream_covered`. No typed facade wraps `POST /v1.2/query`; its
  `execution` member reaches callers through the generated untyped Server API
  clients as part of the JSON body.
- Python, .NET, Java and Rust errors carry the R11 `retryable` and `retry_action`
  guidance from problem+json or gRPC `ErrorInfo`. It is informational: retry
  behavior is unchanged and turns stay send-once.
- **Rust source break.** `MunariumError` is now `#[non_exhaustive]`, and
  its head-conflict, overload, rate-limit, run-lock and unexpected variants carry
  optional retry fields. Update exhaustive matches and variant constructors
  when Cargo resolves 1.5. See the [migration notes](docs/concepts/compatibility-and-errors.md#rust-client-15-migration).

## 1.4.0 — 2026-10-09, Server 1.4 clients

- Align source package versions, version-handshake targets and Rust wire crates
  with Server 1.4.0; the declared N/N-1 range is 1.4/1.3, pending qualification.
- Include the platform authority, record and activation operations and
  caller-owned authenticated transports added since the 1.3 preparation.
  New platform APIs require a capable Server with explicit enrollment; they
  are not backported by the declared compatibility range.
- Publish all four clients and the two Rust wire crates through
  `iokaio/munarium-clients-publish`, using the verified Server 1.4.0 source.
  See the [publication record](README.md#installation-and-publication) for
  tags, successful workflow runs and registry links. Publication does not
  establish additional N-1 or platform qualification.

## 1.3.0 — unreleased, Server 1.3 alignment

- Align all four version-handshake constants and the source compatibility target
  with Server 1.3.0 and the declared N/N-1 range 1.3/1.2. Qualification remains
  part of the [Server release checklist](../server/docs/guides/server-1.3.md).
- Resolve checkout Rust wire dependencies at 1.3.0 and refresh their notice rows.
  Regenerate the API inventory from Server 1.3.0 OpenAPI.
- Align the four Server client source package versions with Server 1.3.0,
  replacing the unreleased 1.2.0 preparation. Published 1.1.1 packages retain
  their qualified Server 1.2/1.1 range.
  Matrix client packages remain 1.1.1 with Matrix 1.0 compatibility.
  Publish the 1.3.0 Rust wire crates before the Rust client; qualification and
  registry publication are separate from this source preparation.

## 1.1.1 — first registry releases, crate README

- First public releases on 2026-09-15: Server clients 1.1.0 and Matrix clients
  1.0.0 to PyPI, NuGet, Maven Central and crates.io, with the Server wire crates
  `munarium-proto` and `munarium-api-types` 1.2.1 on crates.io.
- Ship the Rust README inside the `munarium-client` crate (1.1.0 on crates.io
  renders none) and make its links absolute so they resolve on crates.io.
- All seven client packages move to 1.1.1 together, the three Matrix clients
  included, so one number names one release across the registries; no API
  change in any of them. Supported Server minors remain 1.2 and 1.1; Matrix
  compatibility remains 1.0.

## 1.1.0 source update — Server 1.2.1 alignment

- Target Server 1.2.1 in all four SDK constants and the compatibility record;
  package versions remain 1.1.0, with supported Server minors 1.2 and 1.1.
- Extend `ServerApiClient` to 121 named REST/gRPC operations, including
  collection queries, governance reads/replacement and publication authorization.
- Derive the generated API inventory version from OpenAPI and check SDK target
  constants against the compatibility record.
- Update Rust dependencies and notices for the patched rustls 0.23.45.

## 1.1.0 — Server 1.2 complete API

- Add `ServerApiClient` in Rust, Python, .NET and Java with a named method for
  every documented Server REST operation over REST and native gRPC, including
  collection vocabulary management, answer composition and streaming turns.
- Generate the method catalog and RPC contract from OpenAPI, with a CI drift
  check. Preserve null/presence, 64-bit integer values, typed errors and send-once
  behavior; route both transports through the same authorized Server handlers.
- Target Server 1.2.0 and retain the existing typed planes' Server 1.1 baseline.
  Matrix clients remain independent and unchanged. Package versions describe
  source; they do not assert registry publication.

See the [Server 1.2 guide](docs/guides/server-1.2.md).

## Unreleased — Server 1.1.1 alignment

- Target Server 1.1.1 in the compatibility record and retain the Server 1.0 minor baseline. Client package versions remain 1.0.0; MMP major remains 1. Matrix client compatibility is unchanged.
- Raise the Rust wire-crate dependency requirements to 1.1.1, matching the source checkout and lockfile.
- Document Ollama configuration, named health checks, optional local credentials, and the Server 1.1.1 rule that session model overrides apply to both query expansion and completion. Preserve the existing transport gaps and send-once behavior for provider calls and session turns.
- Add a disposable Server 1.1.1 qualification stack and an opt-in Python sync/async REST/gRPC regression suite for Ollama health, completion, embeddings, invocation provenance, caching, override routing, and rejection before provider calls. Check actual model and usage fields on streaming progress.
- Validate Server target/minor ranges separately from Matrix compatibility and test that stale or mixed service records fail the check.

See the [alignment guide](docs/guides/server-1.1.1.md) for the compatibility boundary and validation procedure.

## 1.0.0

The first public source release of all seven clients: Rust, Python, .NET and
Java for Munarium Server, and Python, .NET and Java for Munarium Matrix.
This version number does not imply registry publication; see
[installation and publication](README.md#installation-and-publication).

**What 1.0 commits to.** Each Clients minor release supports the current Server
(or Matrix) minor and the one before it. A breaking MMP wire change bumps
`mmp_contract_major`. Clients version independently of Server: a shared version
number on a given release is a coincidence of that release, not a rule. See
[compatibility.json](compatibility.json).

### Accepted limitations

- **Index builds are REST-only.** The gRPC clients return a typed
  `Unsupported` error rather than pretending otherwise.
- **The Matrix clients expose no gRPC transport.** Matrix's gRPC plane serves
  `MatrixQuery/Execute` alone, and that call is service-to-service: the server
  makes it while answering a turn, carrying an authorization snapshot an
  application does not hold. Generating stubs for it would put a large
  transitive dependency on every consumer's classpath to expose a call none of
  them may make.
- **Publishing the Rust client to crates.io has a prerequisite.**
  `munarium-client` path-depends on `munarium-api-types` and `munarium-proto`,
  which are server crates; both must reach crates.io first.
- **No dependency-vulnerability gate yet.** The clients workflow checks
  licenses, notices, formatting, types and tests, and builds and scans each
  artifact. It has no equivalent of `cargo deny` for the Python, .NET and Java
  dependency graphs.
- **The conformance suites need a running server.** They skip cleanly without
  `MUNARIUM_REST_URL` / `MUNARIUM_GRPC_URL` / `MUNARIUM_TOKEN`, and the
  platform smokes additionally need a `mgmt`-role token.
