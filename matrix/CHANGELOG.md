# Munarium Matrix — release notes

## Unreleased

- **New limit for silent database connections.** PostgreSQL now ends a
  transaction of Matrix after 60 seconds without a statement. A Matrix
  process that vanished behind a proxy could keep its locks, so that every
  budgeted query on the same source waited. A page of a document sync has no
  limit of its own, because it waits for the document source and for Server.
  The upload of a query document may wait 120 seconds. A shorter limit that
  you set yourself stays in force. See
  [Database limits](docs/ops/runbooks.md#4-database-limits).

- A slow log reader no longer holds up requests. The 1 MiB log queue
  discards the oldest waiting lines when full. A line larger than the queue
  is dropped whole. Check `munarium_matrix_log_dropped_lines_total` on the ops
  listener for losses. A warning reports the gap when output resumes.
  Shutdown waits at most 250 ms for outstanding lines.

- Workers report throttled source responses before retries in
  `munarium_matrix_source_throttles_total`, completed pass sizes in
  `munarium_matrix_source_pass_bytes` and the age of the newest document
  modification in `munarium_matrix_source_lag_seconds`. Workers omit unknown
  sizes and ages. Older workers do not expose these three series.

- [Journal export](docs/ops/audit-export.md) sends metadata over HTTPS,
  OTLP or syslog over TLS. It is off by default. Migration 0023 adds capture and delivery
  state, 0024 records management actions and the shared console route,
  and 0025 tracks records rejected by an OTLP collector.

- **Behavior change:** requesting sync of a landing source that names a
  class-specific credential now returns HTTP 403 `policy_delegation_unavailable`
  and queues no job. Such a sync used to be accepted and then failed in
  the worker.

- [Inline seals](docs/guides/mode-b-query.md#raising-the-inline-seal-limit)
  now accept a deployment limit of 1 to 8 MiB of canonical CSV. The
  default stays at 1 MiB. Upgrade Server first. An oversized result
  fails without an automatic retry or partial evidence ID.

- Matrix validates operator ID tokens with `jsonwebtoken` 10.4.0, which
  refuses a wrongly typed `exp` or `nbf`
  ([GHSA-h395-gr6q-cpjc](https://github.com/advisories/GHSA-h395-gr6q-cpjc)).
  It was 9.3.1. Signatures are still verified with `ring`. The accepted
  algorithms, issuer, audience, key selection and clock tolerance are
  unchanged.
- **Behavior change:** an operator token whose `nbf` is not a non-negative
  number, for example `null` or a string, is refused with
  `operator_token_invalid`. Such an `nbf` used to be ignored. `exp` remains
  required. `nbf` remains optional, because several identity providers omit
  it. [Checks in order](docs/security/operator-identity.md#what-matrix-checks-in-order)

## 1.6.0 — 2026-12-09

The Python, .NET and Java clients are published at 1.6.0.
[Client release notes](clients/CHANGELOG.md#160--2026-12-09)

### Breaking deployment change: HTTPS by default

Matrix now serves TLS on its REST and gRPC listeners and calls Munarium
Server and the operator issuer over verified HTTPS only. A 1.5 configuration
(no certificate, an `http://` Server address) stops at startup with exit
status 2, naming the missing setting and the opt-out; nothing is bound and no
job is claimed. Supply a certificate and key, or set the explicit opt-outs
`MUNARIUM_MATRIX_TLS=disabled` and `MUNARIUM_MATRIX_OUTBOUND_TLS=optional`.
See [transport security](docs/security/transport.md) and the
[1.6 upgrade guide](docs/ops/upgrade-1.6.md).

Matrix verifies certificates on HTTPS connections to Server and the operator
issuer without a verification override. Matrix passes certificate settings in
operator-supplied source connection strings, such as SQL Server
`TrustServerCertificate=true` or a warehouse driver's skip-verification
setting, through to the driver unchanged. On 8 December 2026, the maintainer
decided to keep these overrides available in 1.6.0. Use a trusted certificate
or a private CA for the source. Any override is the operator's responsibility.

`mxctl` now defaults to `https://localhost:8180`. Set
`MUNARIUM_MATRIX_URL` explicitly for a plaintext listener.

### Removed

- **Built-in Matrix console.** Matrix returns HTTP 404 for `/admin` on all
  roles. A nonblank `MUNARIUM_MATRIX_ADMIN` setting logs one warning at
  startup. Use Server's console at Server's `/admin` or connect directly
  with `mxctl`. Upgrade Server first. [Upgrade guide](docs/ops/upgrade-1.6.md)
### Changed

- The default Server lockstep target is now 1.6.0. Matrix reports Server 1.5.x
  as one minor behind.

### Fixed

- Reviewed mapping promotions serialize with mapping applies and run completion.
  The promotion and its journal entry commit together.
- A reviewed rollback reserves the promotion before calling Server. Retries
  use the same correction keys and return the saved result after completion.

- **Kind-aware registry drift.** Console applies raise drift for the applied
  kind, name and version. The drift report exposes `kind` and the journal
  exposes `asset_kind` when known. Migration 0020 leaves older journal rows
  unclassified. The report returns `kind: null` for those entries until a
  later successful apply of the same reference clears them.
  See the [REST reference](docs/api/rest.md#management--control-mgmt).

### Added

- Authenticated requests can send `X-Munarium-Expected-Tenant` to require a
  tenant match on the same call. Matrix returns `403 tenant_unverified` if
  authentication is disabled. Management decision responses identify the acting
  principal so consoles can send a typed credential once.
- `GET /version` advertises `conditional-decisions`, `expected-tenant`,
  `decision-id-correlation` and `query-document-runs` on the roles that serve
  each feature.
- Source probes and introspection, contract and view verification, and
  queued sync, mapping and query-document runs return the acting principal.
- Mapping decisions can pin the reviewed promotion or gate run. Document pass
  resets can pin the reviewed enumeration, and asset apply can pin the latest
  reviewed version or require an absent asset. A stale review returns
  `409 stale_review`.
- Management writes can record `X-Munarium-Decision-Id` separately from
  `X-Munarium-Request-Id`. The journal exposes both IDs and records the
  optional reason for mapping decisions and for asset applies sent with
  `X-Munarium-Decision-Reason`.

- **Journal filters and paging.** `GET /v1/journal` accepts `from`, `to`,
  `asset`, `request_id` and `cursor`. Control roles advertise
  `journal-filters` in `/version`. The filters are available in the Rust
  client and in `mxctl journal`. Migration 0019 adds an index for asset
  lookups. See the [REST reference](docs/api/rest.md#audit--mgmt).

- **Direct Matrix operation with `mxctl`.** Probe and introspect sources,
  seed contract drafts, and read jobs, reports, identity and effective
  configuration over HTTPS. Apply accepts `--request-id` for journal
  correlation. See the [console fallback table](docs/ops/runbooks.md#operate-matrix-when-server-is-unavailable).

- **Matrix caller trust.** Set `MUNARIUM_MATRIX_CA_BUNDLE_FILE` for `mxctl`
  or use `MatrixClient::with_ca_bundle_file` in Rust to add private PEM
  trust anchors. HTTPS verifies the certificate chain and host name.
  [Operator runbooks](docs/ops/runbooks.md#connect-to-matrix)

- **Contract authoring API.** Request `?draft=contract` on a data source's
  introspect route to seed a contract from its visible schema. Validation
  points to the statement and result columns the author needs to fill in.
  See [authoring a contract](docs/api/rest.md#authoring-a-contract-from-introspection).

- **Transport security.** Five settings, read at startup:
  `MUNARIUM_MATRIX_TLS` (`enabled` by default, or `disabled`),
  `MUNARIUM_MATRIX_TLS_CERT_FILE`, `MUNARIUM_MATRIX_TLS_KEY_FILE`,
  `MUNARIUM_MATRIX_OUTBOUND_TLS` (`required` by default, or `optional`) and
  `MUNARIUM_MATRIX_CA_BUNDLE_FILE`. REST offers `h2` and `http/1.1` by ALPN,
  gRPC `h2`; plain HTTP to a TLS port is not answered. A missing, unreadable,
  non-PEM or mismatched file, an unknown value, or `disabled` together with a
  certificate setting is a startup error naming the setting. The Server
  client, the startup version check and the issuer key fetch trust the
  built-in public roots plus the bundle, refuse `http://` addresses unless
  `optional`, and never retry in plaintext. Each opt-out logs one startup
  warning. The ops port (9190) stays plain HTTP. The Helm chart gains
  `transport.*` values, mounts the certificate Secret and the bundle, and
  switches its probes to HTTPS.

- **Operator identity.** With `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`, a `/v1`
  request may carry an operator's OIDC ID token in
  `X-Munarium-Operator-Token` beside a service token. Matrix verifies the
  token itself (signature against the issuer's keys, exact issuer and
  audience, expiry and not-before with 60 s skew), maps it through
  `MUNARIUM_MATRIX_OPERATOR_MAP_FILE` to one tenant and a set of Matrix roles,
  requires that tenant to equal the service token's, and runs the request as
  the operator. The service token's role grants nothing in that path, and a
  failed operator token never falls back to it. New refusal codes:
  `operator_token_invalid`, `operator_not_mapped`, `operator_groups_overage`,
  `operator_mapping_ambiguous`, `operator_tenant_mismatch`,
  `operator_auth_not_configured` and `console_session_invalid`. Off by
  default. See [operator identity](docs/security/operator-identity.md).
- `GET /v1/whoami` returns the tenant, roles and operator Matrix resolved for
  the caller.
- `X-Munarium-Console-Session` labels a call from Server's console under
  token sign-in: `via = server-console-shared`,
  `actor = shared:<tenant>:<roles>`. It grants nothing.
- The journal records `actor` on every row written for a caller, and a new
  `actor_display` column (migration 0017) holds an operator's display name.
  The `via` values `server-console` and `server-console-shared` raise the
  "drifted from git" flag as `admin-ui` does.
- **Refusals are journaled.** Every refused write leaves a journal row with
  its class and code, including refusals raised before the operation started
  (an unregistered source or contract, an asset that fails validation, an
  execute refused before the budget step) and a `403` from a role check,
  which is filed under the caller's tenant with the code `forbidden`. This
  covers REST, gRPC (its role checks and a malformed query-document slice)
  and MCP `tools/call` refused before execution, which is journaled as
  `execute` with `via = mcp`. `GET /v1/journal?refusals=true` returns them. A refused probe and a planner
  answer that admitted nothing now carry their code. A `401` is counted in
  `munarium_matrix_auth_refused_total` instead. See
  [refusals in the journal](docs/errors.md#refusals-in-the-journal).
- Every reconcile pass is journaled (`reconcile`), and every refused sync,
  document-sync or query-document job is journaled by the worker.
- Job tables gain `error_code` and `error_message` (migration 0018).
- **Management reads** for Server's unified console and `mxctl`, on the
  `control` role, each needing `mgmt` and answering for the caller's tenant
  only: `GET /v1/reports/queues`, `/activity`, `/refusals`, `/budgets`,
  `/sync-runs`, `/checkpoints`, `/verifications` and `/drift`;
  `GET /v1/jobs` (sync, document, query-document and mapping jobs, with
  `queue`, `kind`, `state` and `source` filters and a keyset cursor) and
  `GET /v1/jobs/{id}`; and `GET /v1/config/effective`, every setting with
  its value, default and source, secrets reported only as present or
  absent. A malformed parameter is the new
  `management_parameter_invalid` refusal, and a `403` is journaled under
  the read's kind (`read_report_queues`, `read_jobs`, ...). A job's
  `error_code` and `error_message` come from migration 0018's columns. The Rust client gains a method
  for each. See [the REST reference](docs/api/rest.md#management--control-mgmt).
- `GET /version` adds `capabilities`, the management features the process
  serves (`operator-identity`, and on `control` and `all` `reports`, `jobs`,
  `config-effective` and `journal-refusals`), and `server_configured`, whether `MUNARIUM_MATRIX_SERVER_URL` is
  set, so `server_compatibility: unknown` can be told apart from "no Server
  configured".

### Changed

- **Behaviour change:** `MUNARIUM_MATRIX_OPERATOR_ISSUER` and
  `MUNARIUM_MATRIX_OPERATOR_JWKS_URL` follow `MUNARIUM_MATRIX_OUTBOUND_TLS`:
  `http://` is refused under `required`, loopback included, and accepted to
  any host under `optional`. The earlier loopback exception is removed.
- Over `https://`, the Server client negotiates HTTP/2 by ALPN instead of
  assuming it by prior knowledge. `HttpServerClient::new` and `new_http1`
  take the outbound rule (`OutboundTls`) as a fourth argument.
- **Security:** the Server client, and so the startup version check and
  every role that seals, no longer follows redirects. Under `optional` a
  same-host redirect from `https://` to `http://` would have resent the
  Server bearer in plaintext; a `3xx` answer is now an error and the token
  goes only to `MUNARIUM_MATRIX_SERVER_URL`.
- A discovered `jwks_uri` that is not a URL, or has a scheme other than
  `https`/`http`, is refused with its own reason instead of "is not https".
- The compose stacks, the fixture scripts, release certification and CI's
  client job set `MUNARIUM_MATRIX_TLS=disabled` (and
  `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` where they call a plain HTTP
  Server) explicitly.
- New dependencies: `tokio-rustls` and `rustls-pki-types` (already in the
  graph through reqwest and tonic) as direct dependencies, and `rcgen` 0.13
  (ring backend) for tests only.
- Update `serde_json` to 1.0.157.
- **Behaviour change:** with `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`,
  `PromoteRequest.actor` is ignored for every caller; the promotion records
  the verified operator or the calling credential. With operator identity
  off, a caller may still set it, as in 1.5.3.
- A journal row written for a static token now names it as
  `<tenant>:<roles>`; before, `actor` was empty on every row except
  promote's.
- New dependencies: `jsonwebtoken` 9.3.1 without default features (ring
  backend), and `hickory-resolver` 0.26.4, plugged into reqwest for the
  issuer key fetch so the static image resolves the issuer's host without the
  C library resolver. reqwest's own `hickory-dns` feature is not used: it
  pins hickory 0.25, which has open advisories.
- `state::Caller` carries a role set, the operator identity and the console
  session; construct a static caller with `Caller::new(tenant, role)`.
- `AGENTS.md` is now the only agent instruction file and points to the AI
  documentation in `docs/ai/`. `CLAUDE.md` is removed.
- `./test.ps1 -Postgres` and Matrix CI run the queue and budget report queries
  against PostgreSQL 16, and the refusal-journal tests (`refusal_journal`).
- `MatrixStore::finish_sync_job` and `finish_mapping_job` take the run id and
  the refusal separately.

### Fixed

- `GET /v1/config/effective` shows a file setting as `present` only if the
  process could open it for reading at startup. Missing files, unreadable
  files, directories and unset paths show as `absent`.
  `FILE_ROOT` and `FOLDER_ROOT` now use class `deploy` and show their directory
  mount paths without a file-readability status.
- The REST OpenAPI document now describes successful readiness, asset,
  verification, promotion, rollback, enqueue, slice status and document
  administration responses, including verbatim YAML on asset detail GETs.

- A refused or failed job no longer stores its refusal message as its
  `run_id`; `run_id` names only the run the job opened. Migration 0018 moves
  messages that 1.5 wrote there into `error_message`.
- Document-source, denial, query-document and MCP journal rows carry the
  caller's `x-munarium-request-id`, as the other routes' rows do. A denial
  acknowledgement records the denial id in `asset_ref` instead of
  `request_id`.
- The operator console's queue report no longer fails once a sync or
  reconcile job exists. PostgreSQL 14 and later return `numeric` for the
  oldest-job age, which the store decoded as a float; the age is now cast to
  `float8`.
- The current hour's budget ledger no longer fails once a reservation exists.
  `SUM` over the `BIGINT` units column returns `numeric`, which the store
  decoded as a 64-bit integer; each total is now cast to `bigint`.

## 1.5.3 — released 2026-12-07

Matrix 1.5.3 is published as `docker.io/iokaio/munarium-matrix:1.5.3` for
`linux/amd64` and `linux/arm64`, built from `main` at `a4ed512` and signed by
this repository's release workflow. [CONTAINER.md](CONTAINER.md#published-image-153)
records the digest and how to verify it. The Python, .NET and Java clients are
published at 1.5.3 (see the [client notes](clients/CHANGELOG.md)).

It changes how an authorization class is chosen and nothing else, which
resolves the class-selection limit recorded for 1.5.2. The asset grammar, the
REST and gRPC shapes and the wire contract (`0.1.0`) are unchanged, and the
default Server target stays 1.5.2.

### Fixed

- Class selection no longer resolves equal access levels by declaration order;
  such requests are refused. When two or more permitted classes share the
  highest access level, interactive Mode B refuses with the new
  `class_selection_ambiguous` code before it connects to the source. Contract,
  MetricView and DataView verification refuse the same way when the source's
  classes tie at the highest level, and record nothing. A single highest class
  is chosen as before, and a tie below the highest level changes nothing. See
  [how a class is chosen](docs/guides/mode-b-query.md#how-a-class-is-chosen).
- The service, image, Helm app version (chart `0.3.3`) and client packages move
  to 1.5.3. The client APIs are unchanged.

### Known limits

- Explicit class selection is not available yet: a caller cannot name the class
  to read under. Avoid the refusal by giving classes distinct access levels or
  by declaring them on separate DataSources.
- Before upgrading, check each `per_class_principals` DataSource for classes
  that share its highest access level. Verification of its contracts and views
  is refused after the upgrade, and so is an interactive query from a session
  that dominates more than one of those classes.

## 1.5.2 — released 2026-12-06

Matrix 1.5.2 is published as `docker.io/iokaio/munarium-matrix:1.5.2` for
`linux/amd64` and `linux/arm64`, built from `main` at `8e6d43d` and signed by
this repository's release workflow. [CONTAINER.md](CONTAINER.md#published-image-152)
records the digest and how to verify it. The Python and .NET clients are
published at 1.5.2; the Java client's Maven Central release was still pending
when this record was written (see the [client notes](clients/CHANGELOG.md)).
1.5.2 supersedes 1.5.1 and 1.5.0.

### Added

- Add the Cosmos SQL contract compiler and a
  [runnable emulator capture fixture](fixtures/cosmos-query/README.md). The
  compiler and adapter check partition predicates; the adapter refuses
  cross-partition aggregation and ordering, and refuses partition-bound
  aggregates that need continuation or distribution. Cosmos Mode B uses class-bound credentials and the shared backfill guard.
- Add DynamoDB PartiQL query contracts with key-bounded reads and explicitly
  declared, budgeted scans. DynamoDB Local covers
  typed paginated reads and verified questions sealed through a mock Server.
  The query-document fixture exercises search with a local Server; live AWS
  qualification remains pending. See
  [DynamoDB Mode B](docs/adapters/dynamodb.md#mode-b-queries).

- Add dated [query documents](docs/guides/query-documents.md) with ordered
  contract sections, sealed evidence, history declarations and immutable
  publication reservations. Add Matrix control APIs and client helpers.
- Add the [folder document source](docs/adapters/local-folder.md) for local and
  mounted documents, with confined reads, content-hash versions, polling,
  skip diagnostics and operator-reviewed deletion denials. A fictional
  [Docker example](fixtures/local-folder/README.md) demonstrates sync and
  Server retrieval. Cloud-synced files must be available offline.
- Add folder asset helpers and document operations to the Matrix clients.
  The service, image and client packages move to 1.5.2. The Server consumer
  contract remains unchanged.

### Fixed

- Query-document backfills require a slice bound for each source table and an allowlisted filter in both the reviewed and compiled statements.
- Past-slice query-document statements refuse comments, and string escapes and quoting forms that engines read differently, in both the reviewed and compiled statements.
- Pending query-document uploads resume their stored capture; active jobs for a slice are deduplicated.
- Query-document rendering escapes Markdown, distinguishes nulls and orders rows deterministically (`query-documents@2`).
- Probe, introspection and reconciliation apply the source's class restrictions.
- Drain queued sync jobs before upgrading; jobs created before class selection was recorded must be submitted again.
- DynamoDB Local requires an explicit development opt-in outside tests.
- Compile MySQL and SQL Server contracts using their declared dialect names.
- Query-document captures check Date bindings and historical effective-time filters.
- Mode B queries, DataView and MetricView reads, sync and reconcile use the authorization class's own credential.
- Mode A sync refuses multiple authorization classes when separate destinations cannot be verified.
- Bind query parameters in the order the statement uses them.

### Known limits

- Interactive Mode B selects the first declared class when permitted classes have the same access level; an explicit tie-break policy is deferred to a later release. Changed in 1.5.3: such a request is refused.

### Documentation added after publication

These pages describe 1.5.2 and were added after the image was built. They
change no version, API or image.

- Add [Getting the most from Munarium Server with Matrix](docs/guides/maximizing-munarium.md):
  why materialized and dated documents, thirteen use cases, a source-to-answer
  how-to, Lens retrieval, choosing what to capture, limitations, and five
  Mermaid diagrams.
- Add "Why Matrix" and "Use cases" to the README and link the guide from the
  documentation index.
- Add [CONTAINER.md](CONTAINER.md), the Docker Hub README for
  `docker.io/iokaio/munarium-matrix`. Publishing it to Docker Hub stays manual.
- Pin Server links in the README, the guide and the document-source page to
  the Server `v1.5.2` tag.
- State the past-slice text rules in the [refusal registry](docs/errors.md).

## 1.5.1 — maintenance release, 2026-12-05 (superseded by 1.5.2)

Matrix 1.5.1 prepares the first image release from this repository’s signed
workflow. The image release process now builds and certifies both architectures
on native runners, publishes the audited index, and verifies its signature and
pulled images. The wire contract remains `0.1.0`; there are no Matrix API
changes since 1.5.0. The default Server lockstep target is 1.5.1, and the
Python, .NET and Java clients share that version.

## 1.5.0 — the standalone repository

Matrix and its Python, .NET and Java clients move to `iokaio/munarium-matrix`.
The service, container build, Helm app version and client packages use 1.5.0
and align with Munarium Server 1.5.0. The 1.5.0 clients support their existing
operations on Matrix 1.0 and 1.5. See [client compatibility](clients/README.md#compatibility).

### New integrations

- Add [Azure Cosmos DB for NoSQL](docs/adapters/cosmos.md) for Mode A
  snapshots and watermarks, typed projections, and container or logical
  partition scopes.
- Add [DynamoDB](docs/adapters/dynamodb.md) for Mode A table scans with typed
  projections, checkpointed segments, optional FIPS endpoints and timestamp
  lookback. Supports the standard, GovCloud (US) and China partitions.
- Add [document sources](docs/adapters/document-sources.md) for version-pinned
  documents, class-specific Server ingest, resumable enumeration and operator
  denials. Register [Dropbox](docs/adapters/dropbox.md), [Confluence Cloud](docs/adapters/confluence.md),
  and [Azure Blob, S3 and Google Cloud Storage](docs/adapters/document-object-stores.md).
  Ship [Box](docs/adapters/box.md), [Google Drive](docs/adapters/gdrive.md),
  and [SharePoint Online and OneDrive](docs/adapters/msgraph.md) as libraries.
- Add filesystem landing qualification for replay, partial upload, manifest
  changes, projection, class separation, and count evidence. Add fictional
  Mode B and C evaluation fixtures and scenarios for truncation, promotion and
  rollback. The recorded Server fixture check used Server 1.4.0.
  See [qualification results](conformance/results/cvu70001.json) and [fixtures](fixtures/clearview/README.md).

### API

- Add eight [REST operations](docs/api/rest.md#document-sources-and-denials--control-matrix-15)
  for document-source list, apply, read, sync, upload status and pass reset,
  plus denial list and acknowledgement. OpenAPI adds `DocumentSourceItemStatus`,
  `PendingDocumentDenial` and `PendingDocumentDenials`.
- Add the `DocumentSource` asset, `cosmos` and `dynamodb` DataSource adapter
  kinds, and their apply-time checks. A typed `DocumentSource` parse error
  returns a redacted diagnostic.
- Add `invalid_asset` and map document connector errors to existing refusal
  codes, including `result_too_large` for cursors over 64 KiB. The
  cross-repository contract version remains `0.1.0`. See the
  [refusal registry](docs/errors.md#document-sync-and-asset-errors).
- Add `mxctl` document-source list and info, sync, pass reset and denial
  commands. The Rust client adds sync, reset and denial list and acknowledgement
  helpers. See the [user guide](docs/getting-started/user-guide.md#document-commands-in-matrix-15).
- Extend the document connector interface with exact-path, descendant and
  active-pass lookups, pass supersession and verified skips that retire prior
  uploads. Persist optional derived provenance, limited to 8 KiB and screened
  for secret-shaped fields. See the [connector interface guide](docs/adapters/document-sources.md).

### Configuration and operations

- Apply additive PostgreSQL migrations 0008–0010 for document state,
  enumeration, provenance and the encrypted Confluence OAuth store.
  Refresh is serialized across replicas. Prerelease developer databases
  with an earlier 0009 have a different migration checksum.
- Require `MUNARIUM_MATRIX_DB_MAX_CONNS` of at least 2 for `sync` or 3 for
  `all`. Default the target Server to `1.5.0` in the runtime, Compose and
  Helm chart 0.3.0. Connector secret references and egress hosts are
  documented by connector. See the [upgrade guide](docs/ops/upgrade-1.5.md).
- Add CI and local PostgreSQL tier coverage for document sync and the
  Confluence OAuth store, with OAuth tests run serially. See the
  [CI workflow](.github/workflows/matrix-ci.yml) and [upgrade notes](docs/ops/upgrade-1.5.md#behaviour-and-validation-changes).

### Behaviour changes

- Complete enumeration passes before inferring omissions. A replacement
  pass can supersede one previously active pass without inferring deletions.
  For ACL-free connectors, a committed `sourceClass` change queues denials
  for earlier uploads to a different class.
- Shared document HTTP transport exposes vendor status and supports
  jittered retries with `Retry-After`, quota-reset headers and connector
  fallback delays. See [document transport behaviour](docs/adapters/document-sources.md#configure-an-asset).
- SQL Server offers TLS 1.2 and 1.3 using rustls with `ring`. Negotiation
  depends on the TDS protocol and server. AWS-LC is removed from both
  musl release dependency graphs. Update the dependency checks and notices,
  and bump `url` to 2.5.9 and `pin-project-lite` to 0.2.19.
- Remove the CI 30 MB image size gate. Build both static binaries with
  Cargo's release profile (`opt-level = 3`, fat LTO and stripping) for
  `linux/amd64` and `linux/arm64`.

### Fixes

- Use verified cumulative Server bulk-session completion totals. Previously,
  the client summed cumulative chunk counts and double-counted files already
  recognized at session open. A non-completed session or a manifest count
  mismatch now fails the upload.
- Bound retries for transient Microsoft Graph VM IMDS failures, including
  404, 410 and attempt timeouts. See [Graph retry behaviour](docs/adapters/msgraph.md#change-content-and-access-coverage).

### Known limitations

- **Live validation — To be validated.** All nine document connectors and
  both NoSQL adapters await vendor-service qualification. Box, Google Drive,
  SharePoint and OneDrive remain unregistered until validated.
  See the [support matrix](docs/adapters/build-matrix.md).
- Filesystem landing concatenates `connection.prefix` with `manifest.json`
  when the manifest is omitted, and does not scope data paths. Use an explicit
  root-relative manifest and root-relative data paths. The recorded fixture
  runs do not establish Server 1.5 or customer coverage.
  See the [landing adapter](docs/adapters/build-matrix.md#landing).
- Document-source denials require operator action in Server. Source changes
  can be detected only within the connector's documented scope and ACL
  visibility. See the [denial workflow](docs/adapters/document-sources.md#sync-and-apply-pending-denials).
- Cosmos DB and DynamoDB provide Mode A only. Neither detects deletions.
  DynamoDB's scheduled worker coverage still needs qualification for empty
  filtered batches with open cursors and watermark exclusions.
- The published contract bundle's README still describes the single-repo
  layout. Its update belongs to the next versioned contract cut.

## 1.0.0

The first public release.

**What 1.0 commits to.** The wire contract, the asset grammar, the refusal
registry and the adapter interface, all under semantic versioning. It does not
claim every planned capability is finished. The list below is that gap, stated
rather than implied.

### Accepted limitations

- **Core ships four adapters**: `postgres`, `mysql`, `sqlserver` and
  `landing`. The analytics-platform adapters — Databricks, Snowflake,
  BigQuery, Cube and dbt — are **Munarium Matrix Enterprise**, a separate
  proprietary distribution, and their crates are not in this repository.
- **The asset grammar does not change between editions.** A core build still
  *accepts* a DataSource naming one of those adapters, and refuses it at
  execution by name with `adapter_not_available`, rather than failing to parse
  it. That is deliberate: the grammar is one contract, and a refusal that says
  which product serves the asset is more useful than a parse error.
- **Out-of-tree adapters register through `adapters::AdapterRegistry`.** The
  `AdapterFactory` trait is the public seam; there is no patch point inside
  `runtime::open_adapter`.
- **The conformance registry describes this repository.** 86 scenarios across
  six tiers — offline, postgres, grpc, http, mysql and sqlserver — every one of
  which this tree can build and run, on compose or on every push. Scenario
  names for adapters that are not here are not listed: a registry that
  advertises coverage the tree cannot execute is the failure mode the suite
  exists to prevent.
- **The Helm chart's image repository is required and empty by default.**
  Rendering fails until you supply an image repository. Build the image from
  this repository and make it available to your cluster.

### Verification

`cargo clippy --workspace --all-features --all-targets -- -D warnings` and
`cargo test --workspace --all-features` are both green, and both run in CI.
`scripts/boundaries.py` enforces the adapter inventory, the no-server-crate
rule, the rustls-only rule and the additive-migration rule.
