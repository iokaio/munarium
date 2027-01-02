# munarium-server

A cloud-native, containerized Rust **governed-memory service**: an append-only fact ledger with
governance in the write path, hybrid retrieval with a provenance envelope on every answer, declarative
runbooks, and bring-your-own-key model providers. It speaks the **Munarium Memory Protocol (MMP)**
over REST and gRPC; the normative protocol lives under [proto/mmp/v1/](proto/mmp/v1/).

Licensed under the **Apache License 2.0** ([LICENSE](LICENSE), [NOTICE](NOTICE), [TRADEMARK.md](../TRADEMARK.md)).
Munarium Enterprise is a separate proprietary distribution of this software with certified builds,
supported deployment architectures and a support term; it is not open source, and nothing here
grants any right to it ([SUPPORT.md](../SUPPORT.md)).

The authoritative design is [docs/architecture.md](docs/concepts/architecture.md).

The experimental [Stage 2 action-record adapter](docs/reference/platform-stage2.md) adds
governed archives, lifecycle events and exact acknowledgements to the existing
platform records API. Its candidate status and remaining component work are
documented separately from released capabilities.

For Docker Hub images, quick starts, configuration, and source builds, see
[the container guide](CONTAINER.md).

Server 1.1 adds local **Ollama** chat and embeddings. Start with the
[Ollama guide](docs/guides/ollama.md) for Docker Desktop, explicit model routing,
credential-free local endpoints and an isolated evaluation environment.

**The core invariants** (enforced by the [conformance suite](conformance/)): the ledger is
append-only with supersession chains (a correction is a new row, never an update); governance is a
property of the command path (blocked claims are recorded `disputed`, never dropped); one
`as_of_seq` pin bounds facts, anchors, promises, counters, and entities together, and digests are
deterministically rebuilt under a pin; every retrieval answer carries a provenance envelope.

## Semantic search with Lens

[Munarium Lens](docs/guides/lens.md) is the recommended companion when search
must bridge different wording and vocabulary. Server combines learned semantic
matches with lexical search and can rerank the candidates to bring useful
evidence closer to the top. See the [scenarios](docs/guides/lens.md#when-it-helps)
and enrollment guide; inference is opt-in and Lens production qualification is pending.

## About this repository

Server **1.6.0** is published for Linux AMD64 and ARM64. Before upgrading
from 1.6, see the [1.7 upgrade guide](docs/guides/server-1.7.md) for
database locks and rollback requirements, and
[update the data, by level](docs/guides/update-1.6-to-1.7.md) for the order of the steps
and their times. The
[1.6 upgrade guide](docs/guides/server-1.6.md) covers HTTPS defaults, the
unified operator console, migrations and rollback. The
[1.5 release and upgrade guide](docs/guides/server-1.5.md) covers opt-in
inference, the MCP endpoint, scale-out build jobs and rollback by backup
restore. The [1.4 release and upgrade guide](docs/guides/server-1.4.md) covers
Haiku 5.5 compatibility and the experimental Governance Platform additions. The detailed
[1.3.0 release notes](docs/guides/release-notes-1.3.0.md) review all 42 PRs since
1.2.1, the new APIs, compatibility and qualification limits.
Server 1.3 adds durable command recovery,
governance profiles, token reconciliation and per-attempt caps, monetary
accounting, source retention, and configurable Claude reasoning. Follow the
[1.3 release and upgrade guide](docs/guides/server-1.3.md) for migrations
0035–0040, opt-in policies and rollback constraints. It retains configurable
[collection vocabularies and checked narrative answers](docs/guides/collection-vocabularies.md),
pinned file locations, and a [complete REST/gRPC API and four SDKs](../clients/docs/guides/server-1.2.md).
For 1.3, follow the [governance-policy upgrade steps](docs/ops/governance-policy-upgrade.md), including collection rebuilds.

See [release changes](CHANGELOG.md) and [published artifacts](CONTAINER.md#versions-and-verification).
Version 1.2.1 adds Server-owned collection queries, publication governance and
original-reference authorization. The application displays the model's explanation
and returned references; Server selects authorized governing files and passages.
The first public release was 1.0.0; the private research and operational history
that preceded it is excluded from this repository.

## What is built, and what is not

The capability record, kept honest rather than aspirational. A "Complete" row is backed by the
conformance suite or a named test; a "Partial" row states what remains. **Version 1.0 commits to the
wire contract, the `MUNARIUM_*` configuration contract and additive-only migrations under semantic
versioning — it does not claim every row below is finished**, and the partial rows are this
release's published limitations.

| Capability | Scope | Status |
|---|---|---|
| **Memory kernel** | workspace, MMP protos, `munarium-core` kernel (all six gates incl. chronology), in-memory backend, conformance harness | Complete |
| **PostgreSQL cell** | `munarium-store-pg`, partitioned ledger, `lineage_heads` FOR UPDATE seq allocation, additive migrations, pg conformance + concurrency tests | Built; slice-resolution hardening remains. SQL queries are runtime-checked; compilation needs no database or sqlx offline cache |
| **Server + container** | REST :8080 + direct gRPC :50051 planes, auth (static tokens, rw/ro), idempotency, problem+json, distroless image (~29 MB) | Complete — black-box conformance passes on both planes, against memory and postgres backends |
| **Shapes + retrieval** | shape registry (schema violations -> disputed claims), content-addressed ingest, in-Postgres hybrid (tsvector + pgvector HNSW, RRF), provenance envelope, versioned immutable indexes | Complete — end-to-end incl. re-index and old-version resolvability |
| **Providers** | Anthropic, OpenAI, OpenRouter and Ollama; environment/file credential references, rate and token budgets, embedding cache, invocation provenance; `GET /v1/providers` model disclosure without provider calls | Cloud providers use your credentials; local Ollama can omit them. Index construction uses the local embedder, independently of provider embedding APIs |
| **Runbooks + mmctl** | checkpointed executor (transitions = ledger events), side-by-side build -> verify -> approval-gated cutover -> retireOld, `mmctl apply/run/approve` | Complete — full lifecycle covered |
| **Deploy** | Helm chart, Envoy gateway plane (compose --profile gateway), an illustrative Terraform module for AKS + CNPG ([deploy/terraform/example-aks](deploy/terraform/example-aks/)), distroless image | Partial — the chart installs and probes on kind; the Terraform module validates but has never been applied end to end, and backup drills remain |
| **Identity, interactions and capability tokens** | uid contract on /v1 calls except application key exchange (`X-Munarium-Uid` / `munarium-uid`), per-uid interaction capture, `mgmt`-role static tokens, `POST /v1/access-tokens` minting short-lived HS256 or Ed25519 capability JWTs (level + compartments + query/ingest scopes), `munarium-access` crate — see [docs/security-posture.md](docs/security-posture.md) | Complete |
| **Compartmentalized collections** | first-class `collections` (access_level + compartments), `collection_chunks` LIST-partitioned per collection (own HNSW/GIN per partition, pruned queries), advisory-locked runtime partition DDL, multi-collection RRF search, `/v1/collections` (no delete API — [docs/ops/index-deletion-runbook.md](docs/ops/index-deletion-runbook.md)) | Complete — pg integration tests cover isolation, DDL race and one-active-index |
| **Runbook v2: retrieval applications** | `spec.collections` (per-collection access levels + declarative source bindings), `retrieval:` knobs, `models:` per-task defaults + `allowOverrides` policy, optional `completion:`, per-collection executor steps with per-collection approval gates, `GET /v1/runbooks(+/{name})`, `POST /v1/runbooks/validate` (deterministic findings + AI suggestions via BYOK), v1 pipelines untouched | Complete — end-to-end on postgres |
| **Sessions + turns** | multiturn data plane: session pins name@version + snapshots token level/compartments; turns = access-filtered multi-collection retrieval (per-collection ProvenanceEnvelopes) + optional RAG completion through the shared model resolver (`model_override` policy-gated); JWT `query` scope + uid; `POST /v1/sessions/{id}/turns/stream` for the same turn as SSE phase-progress events | Complete |
| **Ingestion + lifecycle** | `POST /v1/ingest(+/batch)` (`ingest` scope; explicit or matcher auto-bind; clearance-checked writes), double-pass soft removal (`remove-request` → `remove-confirm`, 15-min TTL, 410 afterwards, data retained), DBA-only physical deletion runbook | Complete |
| **Reporting + hardening** | `GET /v1/reports/usage\|audit\|cost` (mgmt), token issuance audit + revoke (enforced by default in PostgreSQL, with an HS256 opt-out), idempotency table-backed in pg mode (restart/replica-safe) | Complete on REST and the native `ServerApiService` gRPC surface |
| **Storage + extraction** | multi-cloud source stores: `SourceStore` seam + `munarium-store-objects` over `object_store` 0.14 (Azure Blob / S3(-compatible) / GCS / local file), local DOCX/PDF text extraction (`munarium-extract`), Azure Document Intelligence escalation (`munarium-docintel-az`, off by default), SeaweedFS `--profile s3` smoke target | Complete |
| **Embedded datastore library** | `munarium-datastore` as a supported Rust library: a declared public surface under semantic versioning, four qualified feature sets, minimum Rust 1.92, checked from an isolated consumer outside the workspace ([docs/embedded-support.md](docs/embedded-support.md)). Every other crate is internal: no Rust API promise | Supported as pinned source; not published to a registry |

## Quickstart (dev profile)

Prerequisites: Docker with Compose for the container stack. Native Server builds
use **Rust 1.100.1**, pinned in [rust-toolchain.toml](rust-toolchain.toml). The pin
is the tested toolchain, not a minimum; only `munarium-datastore` declares one.
YAML configuration uses pinned `serde-saphyr` 2.0.0; `serde_yaml` and its
unmaintained `unsafe-libyaml` backend are removed. Historical single-key runbook
steps and ordinary `<<` mapping keys retain their interpretation. Filesystem
includes are disabled and parse errors use plain diagnostics without source
excerpts. Authoring preserves native scalar types under either JSON feature profile.
Run the following from the repository root:

```powershell
cd server
docker compose up --build          # postgres+pgvector, a generated TLS set, munarium-server
# optional profiles:
docker compose --profile gateway up      # + Envoy gateway plane on :8443
docker compose --profile s3 up -d --wait s3  # + SeaweedFS, the s3 source-store smoke target
# + the compute worker for Code Mode; docker-compose.code-mode.yml names the setting it needs
docker compose -f docker-compose.yml -f docker-compose.code-mode.yml up --build

# Server serves HTTPS by default (1.6.0). Trust the generated CA from the host:
docker compose cp tls-init:/home/nonroot/set/ca.crt munarium-tls/ca.crt

# first requests (the full /v1 surface is live — see docs/api/)
curl --cacert munarium-tls/ca.crt https://localhost:8080/healthz
curl --cacert munarium-tls/ca.crt https://localhost:8080/version
```

> Port clash note: if another local service owns `127.0.0.1:8080`, run the server on an
> alternate port with `MUNARIUM_HTTP_ADDR=127.0.0.1:18080` (or remap the compose port).

From source on Windows (native — never link musl locally; the Linux binary is built in Docker/CI):

```powershell
cd server
cargo test --workspace                       # kernel + conformance, all offline
cargo run -p mmp-conformance -- --in-process # the fixture report
$env:MUNARIUM_STORE = 'memory'
$env:MUNARIUM_SOURCE_STORE = 'mem'
$env:MUNARIUM_AUTH_MODE = 'static'
$env:MUNARIUM_STATIC_TOKENS = 'devtoken:demo:rw'
# HTTPS by default: generate a set once (munarium-tls/ is git-ignored)
cargo run -p munarium-server -- tls-init --out munarium-tls --name server
$env:MUNARIUM_TLS_CERT_FILE = 'munarium-tls/server.crt'
$env:MUNARIUM_TLS_KEY_FILE = 'munarium-tls/server.key'
cargo run -p munarium-server                 # temporary ledger API on https://localhost:8080
```

`curl --cacert munarium-tls/ca.crt https://localhost:8080/healthz` checks it.
On Windows, `curl.exe` uses Schannel, which also asks for revocation status that
a generated CA cannot provide; add `--ssl-no-revoke` to skip only that lookup.
The chain and the host name are still verified against `ca.crt`.
For a throwaway loopback run without certificates, set the explicit opt-out
`MUNARIUM_TLS=disabled` instead of the two file settings; the server then logs
a warning and serves plain HTTP. The one-shot subcommands (`migrate`,
`console-fleet`, `artifact-damage`, `platform-enroll`) bind no listener, so they need neither
a certificate nor the opt-out. On Windows, `tls-init` cannot restrict a key
file's permissions (it has no mode bits); keep `munarium-tls/` in a folder
only you can read.

The native example loses data on exit. PostgreSQL is required for persistent
storage and the full retrieval/runbook workflow. Compilation and offline tests
do not require a running database; PostgreSQL integration tests do.

## API planes

Three planes, one service — each built and documented:

| Plane | Port | Transport | Docs |
|---|---|---|---|
| **HTTP REST** | 8080 (443 via gateway) | JSON, problem+json errors, OpenAPI | [docs/api/rest.md](docs/api/rest.md) |
| **gRPC via gateway** | 443 | HTTP/2, content-type routed by Envoy to the gRPC upstream | [docs/api/grpc.md](docs/api/grpc.md) |
| **gRPC direct TCP** | 50051 | TLS by default in 1.6. The platform profile uses mutual TLS | [docs/api/grpc.md](docs/api/grpc.md) |

The proto files under [proto/mmp/v1/](proto/mmp/v1/) are normative. Errors:
[docs/api/errors.md](docs/api/errors.md).

**Using the platform features** (uid contract, capability tokens,
compartmentalized collections, runbook applications, sessions, ingestion,
reports): the worked walkthrough is
[docs/guides/platform-features.md](docs/guides/platform-features.md);
loading real corpora into blob storage is
[docs/guides/loading-corpora.md](docs/guides/loading-corpora.md);
the optional OCR escalation is
[docs/guides/document-intelligence.md](docs/guides/document-intelligence.md);
the security rationale is [docs/security-posture.md](docs/security-posture.md).

**Client libraries:** official Rust / Python / .NET / Java clients (both transports,
conformance-proven against this server) are published on
[crates.io](https://crates.io/crates/munarium-client),
[PyPI](https://pypi.org/project/munarium-client/),
[NuGet](https://www.nuget.org/packages/Ioka.Munarium.Client), and
[Maven Central](https://central.sonatype.com/artifact/io.ioka.munarium/munarium-client).
See [clients/](../clients/README.md#installation-and-publication) for installation
instructions and available versions.

## Configuration (env vars)

The [generated settings reference](docs/reference/settings.md) lists the standard Server settings and runtime defaults.
The default Server 1.7 build includes `compute_evidence` and its connection to the worker.
The worker, the `evidence` set and the tenant switch require explicit setup.
See the
[worker settings reference](docs/ops/code-mode.md#worker-settings) for the
four connection settings and minimum MCP reply size.

See [transport security](docs/guides/transport-security.md) for
TLS deployment and [the 1.6 upgrade guide](docs/guides/server-1.6.md)
for settings changes and migration order.

Open **Platform → Settings** in the operator console to check the running
Server configuration, Matrix management configuration, and the tenant's
inference endpoints. Environment-backed rows show their source and require a
restart to change. File rows show the path and startup readability. Secret
rows show presence only. Use the existing APIs listed next to stored records
to change them. See [operator troubleshooting](docs/ops/troubleshooting.md#check-effective-configuration).

All `MUNARIUM_`-prefixed. The contract is stable; unset-but-required vars fail closed at startup:

| Var | Default | Purpose |
|---|---|---|
| `MUNARIUM_HTTP_ADDR` | `0.0.0.0:8080` | REST + `/mcp` + /docs + the console + health; HTTPS unless `MUNARIUM_TLS=disabled` |
| `MUNARIUM_GRPC_ADDR` | `0.0.0.0:50051` | direct gRPC listener, TLS like REST; literal `disabled` turns it off (ACA fallback) |
| `MUNARIUM_OPS_ADDR` | `0.0.0.0:9090` | ops plane: `/healthz`, `/readyz` (real store probe), `/metrics` (Prometheus text). Always plain HTTP: it carries no credential and no tenant data, so probes and scrapers need no trust configuration. Never exposed via ingress |
| `MUNARIUM_TLS` | `enabled` | 1.6.0: TLS on the REST and direct gRPC listeners, TLS 1.2 and 1.3 (rustls, ring), ALPN `h2` and `http/1.1`. `disabled` is the explicit plaintext opt-out and logs a warning at startup; any other value stops startup. A TLS port never answers plain HTTP and never redirects it. With `MUNARIUM_AUTHORITY_PROFILE=platform-v1` the profile's own mutual TLS applies and `disabled` is a startup error |
| `MUNARIUM_TLS_CERT_FILE` | — | **required** while TLS is enabled (outside the platform profile): PEM, the leaf certificate first and then any intermediates. Its names must include the host name each caller uses. Unset, missing, unreadable or not PEM stops startup (exit 2) before anything binds; so does setting it with `MUNARIUM_TLS=disabled`. Read once at startup: rotate by replacing the file and restarting |
| `MUNARIUM_TLS_KEY_FILE` | — | **required** with the certificate file: PEM, one private key that matches the certificate (a mismatch stops startup). On Unix it must not be readable by other users: a key owned by any user but root allows its owner only (`0600` or stricter), and a root-owned key may also be group-readable (`0640`, as a Kubernetes Secret volume with `fsGroup` mounts it); anything wider stops startup. Windows has no mode bits to check, so protect the key with the folder's access control list. Its contents are never logged or displayed |
| `MUNARIUM_CONSOLE_PUBLIC_URL` | unset | the origin browsers use for the console, such as `https://console.example`: a scheme, a host and an optional port, nothing else. Set it when a load balancer, ingress or proxy terminates TLS in front of a plaintext Server (`MUNARIUM_TLS=disabled`): an `https://` origin keeps the session cookie `Secure`. An `http://` origin with a TLS listener stops startup. Server reads no `X-Forwarded-Proto` or similar header for this |
| `MUNARIUM_MATRIX_BASE_URL` | unset | Query-plane address of the single Matrix deployment used by Server and the console. Required to enable Matrix management. Use HTTPS unless `MUNARIUM_OUTBOUND_TLS=optional` |
| `MUNARIUM_MATRIX_TOKEN` | unset | bearer used by the Matrix evidence provider for runbook data views. Supply the console's separate credential through `MUNARIUM_MATRIX_CONSOLE_TOKEN_REF` |
| `MUNARIUM_MATRIX_CONTROL_URL` | unset, uses `MUNARIUM_MATRIX_BASE_URL` | Control-plane address of the same Matrix deployment when its roles are split. Verification actions use the base URL. Both addresses must use HTTPS unless `MUNARIUM_OUTBOUND_TLS=optional` |
| `MUNARIUM_MATRIX_ADMIN_URL` | removed | Remove this old console link setting. Server warns at startup if it is set. |
| `MUNARIUM_MATRIX_CONSOLE_TOKEN_REF` | unset | environment variable name or `file:<path>` for the Matrix console service bearer. Proxy sign-on also forwards the current verified ID token. Shared-credential reads need a Matrix `mgmt` bearer. Shared writes take a separate Matrix token with the role shown on the action |
| `MUNARIUM_CONSOLE_MATRIX_SHARED` | `enabled` | set to `disabled` to make Matrix read-only under token sign-in |
| `MUNARIUM_OUTBOUND_TLS` | `required` | outbound rule for Server's calls to Matrix (`MUNARIUM_MATRIX_BASE_URL`) and to `openai-compatible` inference endpoints: `required` refuses every `http://` target (a Matrix URL stops startup with exit status 2; an endpoint is refused by `POST /v1/providers`, and a stored one at call time before any connection) and follows no redirect (under either setting). `optional` is the explicit plaintext opt-out: `http://` targets are accepted and a warning is logged at startup; `https://` targets are still verified in full. There is no setting that skips certificate verification |
| `MUNARIUM_CA_BUNDLE_FILE` | unset | PEM file of extra trust anchors (a generated or corporate CA), added to the compiled-in public roots for the clients above. Set but missing, unreadable or empty stops startup. Read once at startup; to rotate, replace the file and restart |
| `MUNARIUMCTL_CA_BUNDLE_FILE` | unset | PEM file of extra trust anchors for `mmctl` when Server uses a private CA. |
| `MUNARIUM_STORE` | `postgres` | `postgres` \| `memory` |
| `MUNARIUM_DATABASE_URL` | — | Postgres connection string |
| `MUNARIUM_DATABASE_DIRECT_URL` | — | Address of Postgres itself if the line above names [PgBouncer](docs/ops/connection-pooler.md) |
| `MUNARIUM_DB_MAX_CONNS` | `10`, or from the processors and the database if `MUNARIUM_REPLICA_COUNT` is set ([pool math](docs/ops/clustering.md#pool-math)) | Primary pool budget per Server (minimum 2, or 4 with a Code Mode worker). Seals use part of this budget. Add one each for the heartbeat and runbook leases, one for queue claims and two for worker reservations when enabled, and audit export clients |
| `MUNARIUM_GATE_READS` | `full` | how the checks of an append read the lineage: `full`, `compare` or `keyed`. See [append checks on large versions](docs/api/rest.md#append-checks-on-large-versions) |
| `MUNARIUM_AUTH_MODE` | `static` | `static` \| `disabled` for the API planes. Browser proxy sign-on is configured separately. See the [security posture](docs/security-posture.md). |
| `MUNARIUM_STATIC_TOKENS` | — | `token:tenant:role,...` (or `MUNARIUM_STATIC_TOKEN_FILE`); role ∈ `rw` \| `ro` \| `mgmt` |
| `MUNARIUM_TOKEN_SECRET` | — | HS256 secret (≥ 32 bytes) for capability JWTs (or `MUNARIUM_TOKEN_SECRET_FILE`); retain for legacy tokens |
| `MUNARIUM_TOKEN_TTL_SECS` | `3600` | default capability-token TTL (hard cap 24 h) |
| `MUNARIUM_REQUIRE_UID` | `true` | require `X-Munarium-Uid` / `munarium-uid` on every /v1 call (`false` substitutes `anonymous` — dev only) |
| `MUNARIUM_INTERACTION_BODY_MAX` | `32768` | interaction-capture body cap; larger bodies stored as sha256+length |
| `MUNARIUM_TOKEN_ED25519` | — | JSON signing and verification keys, or `MUNARIUM_TOKEN_ED25519_FILE` for a mounted bundle. See [application credentials](docs/guides/application-credentials.md). |
| `MUNARIUM_TOKEN_REVOCATION_CHECK` | `true` | Read the PostgreSQL revocation record at use. Only HS256 permits opting out. |
| `MUNARIUM_SOURCE_STORE` | `az` (pg store) / `mem` | where raw document bytes live: `az` \| `pg` \| `mem` \| `s3` \| `gcs` \| `file`. `pg` is the offline fallback the dev profile uses; the cloud + `file` backends ride the `object_store` adapter (munarium-store-objects) |
| `MUNARIUM_AZURE_STORAGE_ACCOUNT` | — | **required** when `MUNARIUM_SOURCE_STORE=az` (fails closed, like `MUNARIUM_DATABASE_URL` under `MUNARIUM_STORE=postgres`) |
| `MUNARIUM_AZURE_BLOB_CONTAINER` | `sources` | blob container holding source documents |
| `MUNARIUM_BLOB_AUTH` | `managed_identity` | `managed_identity` (no secret exists) \| `sas` (off-Azure tooling) |
| `MUNARIUM_AZURE_CLIENT_ID` | unset | user-assigned identity client id; unset = system-assigned |
| `MUNARIUM_BLOB_SAS_REF` | — | required under `MUNARIUM_BLOB_AUTH=sas`: an env-var name, or `file:/path` for a CSI mount |
| `MUNARIUM_AZURE_BLOB_ENDPOINT` | unset | endpoint override (Azurite, sovereign clouds) |
| `MUNARIUM_S3_BUCKET` | — | **required** when `MUNARIUM_SOURCE_STORE=s3` (fails closed) |
| `MUNARIUM_S3_REGION` | `AWS_REGION` / `AWS_DEFAULT_REGION` | SigV4 region; defaults to `us-east-1` only when `MUNARIUM_S3_ENDPOINT` is set (S3-compatibles ignore it) |
| `MUNARIUM_S3_ENDPOINT` | unset | S3-compatible endpoint (MinIO, Cloudflare R2); `http://` additionally allows plaintext for loopback tooling |
| `MUNARIUM_S3_FORCE_PATH_STYLE` | `true` iff endpoint set | bucket-in-path addressing (MinIO needs it; AWS prefers virtual-hosted) |
| `MUNARIUM_S3_ACCESS_KEY_ID` | unset | static-credential mode for off-cloud tooling; unset = the ambient AWS chain (env vars, web identity/IRSA, instance profile) |
| `MUNARIUM_S3_SECRET_KEY_REF` | — | required iff the key id is set: an env-var name, or `file:/path` — never the secret inline |
| `MUNARIUM_GCS_BUCKET` | — | **required** when `MUNARIUM_SOURCE_STORE=gcs` (fails closed) |
| `MUNARIUM_GCS_CREDENTIALS_REF` | unset | env-var name or `file:/path` yielding service-account key JSON; unset = `GOOGLE_APPLICATION_CREDENTIALS` / metadata server |
| `MUNARIUM_FILE_ROOT` | — | **required** when `MUNARIUM_SOURCE_STORE=file` (no silent temp-dir default); directory is created if absent |
| `MUNARIUM_DOCINTEL` | `none` | document-intelligence escalation for unreadable scans: `none` \| `azure`. **Off by default — it is paid and egresses**; see [docs/guides/document-intelligence.md](docs/guides/document-intelligence.md) |
| `MUNARIUM_DOCINTEL_ENDPOINT` | — | **required** when a provider is selected (fails closed) |
| `MUNARIUM_DOCINTEL_AUTH` | `managed_identity` | `managed_identity` (no secret exists) \| `key` |
| `MUNARIUM_DOCINTEL_KEY_REF` | — | required under `key`: env-var name, or `file:/path` |
| `MUNARIUM_DOCINTEL_MODEL` / `_MAX_BYTES` / `_TIMEOUT_SECS` | `prebuilt-read` / 100 MiB / 180 | model and per-document bounds |
| `MUNARIUM_PDF_EXTRACTION` | `inline` | PDF extraction uses `inline` (in process, identity `pdf-text@1`) or `isolated` (a resource-limited child, identity `pdf-text-isolated@1{...}`). On 64-bit Linux, `isolated` also enables `exact@1` workbook extraction. Switching changes the extractor identity. Existing indexes keep serving until a rebuild is verified and activated. [Worker settings](docs/guides/document-intelligence.md#isolated-pdf-extraction) · [Exact-span extraction](docs/guides/document-intelligence.md#exact-span-extraction) |
| `MUNARIUM_PDF_EXTRACTION_MEMORY_MIB` / `_CPU_SECS` / `_TIMEOUT_SECS` / `_MAX_OUTPUT_MIB` | 2048 / 300 / 600 / 256 | `isolated` only. Child address space (MiB) and CPU time (s), enforced by the OS on 64-bit Linux, plus the wall-clock deadline (s) and output cap (MiB). The workbook cap includes text, coordinates and framing. All four settings join the extractor identity. [Previous defaults and upgrade steps](docs/guides/document-intelligence.md#isolated-pdf-extraction) |
| `MUNARIUM_PDF_EXTRACTION_CONCURRENCY` / `_QUEUE_SECS` | up to 16 / 120 | `isolated` only. Children per process, bounded by available CPUs and process memory, and seconds a document can wait for a slot before it is deferred. [Isolated PDF configuration](docs/guides/document-intelligence.md#isolated-pdf-extraction) |
| `MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET` | `false` | `isolated` only: `true` lets an over-budget document escalate to document intelligence. By default it does not, and the refusal is logged |
| `MUNARIUM_PDF_EXTRACTION_DEFERRED` | `skip` | `isolated` only. `skip` builds without deferred documents and logs the count. `fail` stops the build with the `extraction-deferred` problem. A queued build records the C2 code `extraction_deferred`. [Error registry](docs/api/errors.md#problem-extraction-deferred) |
| `MUNARIUM_CONSOLE_SESSIONS` | `legacy` | console login: `legacy` (v1.4: the `/admin` cookie holds the mgmt token) \| `enabled` (allows revocable sessions: the cookie holds an opaque handle; sign-out and revocation apply on every replica sharing the database). `enabled` takes effect only while the console fleet mode, switched once with `munarium-server console-fleet enable`, is `enabled`; until then the replica serves the v1.4 login. See [console sessions](docs/design/console-sessions.md#cutover) for the cutover and rollback |
| `MUNARIUM_CONSOLE_AUTH` | `token` | Choose [proxy sign-on](docs/guides/console-proxy-sign-on.md) with `proxy` or [direct sign-in](docs/guides/console-oidc.md) with `oidc`. Both require revocable sessions and an enabled fleet. Direct sign-in also requires PostgreSQL and a public console origin. |
| `MUNARIUM_CONSOLE_OIDC_ISSUER` / `MUNARIUM_CONSOLE_OIDC_AUDIENCE` | — | Exact ID-token issuer and registered client ID for proxy or direct sign-in. |
| `MUNARIUM_CONSOLE_OIDC_CLIENT_SECRET_REF` | unset | For direct sign-in with a confidential client, name an environment variable or use `file:<path>`. Leave unset for a public client. |
| `MUNARIUM_CONSOLE_OIDC_JWKS_URL` | discovery | Optional override for the issuer's key endpoint. Uses the outbound TLS policy and CA bundle. |
| `MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER` | `Authorization` | Header that carries the signed ID token. `Authorization` uses `Bearer`; a dedicated header carries the raw ID token. |
| `MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL` | unset | HTTPS identity-provider logout URL. Set it to end provider SSO after the proxy clears its cookie. The provider session survives console sign-out when this is unset. |
| `MUNARIUM_CONSOLE_IDENTITY_MAP_FILE` | — | Path to the YAML operator mapping. Required for proxy and direct sign-in. |
| `MUNARIUM_CONSOLE_BOOTSTRAP` | `disabled` | Opt in to a one-time, 24-hour token for console management of the default tenant. Requires PostgreSQL and static authentication. See [first-run token sign-in](docs/guides/console-proxy-sign-on.md#first-run-token-sign-in). |
| `MUNARIUM_CONSOLE_TOKEN_SIGN_IN` | `enabled` in proxy mode, `disabled` in oidc mode | Enables emergency token sign-in and static management bearer access. |
| `MUNARIUM_CONSOLE_SESSION_IDLE_SECS` / `_MAX_SECS` | `1800` / `28800` | `enabled` only: idle expiry (60–86400) and absolute expiry from sign-in (300–604800, at least the idle value). Use the same values on every replica |
| `MUNARIUM_CONSOLE_COOKIE_SECURE` | `false` | `true` sets `Secure`, `Path=/` and the `__Host-` cookie name (`__Host-munarium_console`, or `__Host-munarium_admin` for the default v1.4 login). Since 1.6.0 it applies to every console login, the default included, and decides only on a plaintext listener with no `https://` `MUNARIUM_CONSOLE_PUBLIC_URL`: with a TLS listener or an `https://` public URL every console cookie is always `Secure` with the `__Host-` name, and `false` is overridden with a startup warning. Operators sign in again after the upgrade, because the cookie's name changes |
| `MUNARIUM_MCP` | `disabled` | the opt-in MCP endpoint (ClearView): `enabled` registers `POST /mcp` on the REST listener for agents holding a capability token with the `mcp` scope. Unset, there is no route, task or MCP table access. Requires authentication and a capability verification key, and is refused under `platform-v1`. See [operating the MCP endpoint](docs/ops/mcp.md) |
| `MUNARIUM_MCP_TOOL_SETS` | `disabled` | enables named MCP tool sets and tenant set configuration when MCP is enabled. See [MCP tool sets](docs/ops/mcp.md#tool-sets) |
| `MUNARIUM_MCP_TOOL_SETS_FILE` | unset | path to the exclusive JSON configuration for tool sets. Server validates it at startup |
| `MUNARIUM_MCP_ALLOWED_ORIGINS` | empty | exact origins accepted on MCP requests that carry an `Origin` header (others get 403); requests without one are unaffected |
| `MUNARIUM_MCP_MAX_CONCURRENCY` | `0` (= half the REST ordinary pool) | MCP requests in flight per replica, inside the REST ceiling (each also takes one ordinary R7 slot). **Provisional** |
| `MUNARIUM_MCP_PAID_TOOLS` | `disabled` | `enabled` offers new `ask` executions. Generation still needs the policy file (A2) |
| `MUNARIUM_MCP_SET_POLICY` | unset | path to the trusted [MCP collection and lineage policy](docs/ops/mcp.md#collection-policy) restricting reads by tenant and tool set |
| `MUNARIUM_MCP_GENERATION_POLICY` | unset | path to the trusted per-collection/index generation policy (budget owner, request and UTC-day token allowances); unset means no MCP generation |
| `MUNARIUM_MCP_EXECUTION` | `enabled` | `recovery-only` limits `search`, `ask` and `close_session` to receipt recovery (drain before disabling) |
| `MUNARIUM_MCP_RESULT_MAX_BYTES` / `_INPUT_MAX_BYTES` | `262144` / `4194304` | bounds on a whole MCP response and request body |
| `MUNARIUM_MCP_AUDIT_DEADLINE_MS` / `_CALL_DEADLINE_SECS` / `_KEY_MAX_VALIDITY_SECS` | `2000` / `300` / `86400` | durable-admission acknowledgment deadline, admitted tool deadline, and the longest operation-key lifetime |
| `MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS` | `15` | time limit of the exact totals query on the console page `/admin/mcp/whole-table-reads` (1–300) |
| `MUNARIUM_LOG` / `MUNARIUM_LOG_FORMAT` | `info` / `text` (`json` in images) | tracing filter and `json` or `text` (`pretty` also selects text) |
| `MUNARIUM_LOG_REDACT_TENANT` | `false` | `true` hashes tenant IDs per process in [logs and spans](../docs/reference/telemetry-profile.md#reading-server-and-matrix-logs) |
| `MUNARIUM_MAX_CONCURRENCY` | 128 for each processor, at least `512` | in-flight request ceiling per plane per instance; at the limit new /v1 and /mmp.v1 requests get 503 `overloaded` + `Retry-After: 1` (health routes never shed) |
| `MUNARIUM_QUOTA_OPERATORS` | unset | SHA-256 fingerprints of the static management credentials permitted to set [tenant quotas](docs/ops/quotas.md) on PostgreSQL |
| `MUNARIUM_CONTROL_RESERVE` | `0` (off) | slots per plane carved out of `MUNARIUM_MAX_CONCURRENCY`, never added to it, for allowlisted control operations (rollout, job cancel, artifact promote, token revoke and their status reads). A control request uses the reserve only when no ordinary slot is free and only after the route's own authentication and role check pass. Must leave at least one ordinary slot, or startup fails with a config error ([admission classes](docs/ops/admission.md)) |
| `MUNARIUM_HEAVY_CONCURRENCY` | three quarters of the ceiling if no setting for slots is set, otherwise `0` (off) | heavy requests (synchronous builds, runs, turns, answers, provider calls, large uploads) in flight per plane, inside the ordinary slots; heavy work never uses the reserve. At most `MUNARIUM_MAX_CONCURRENCY - MUNARIUM_CONTROL_RESERVE` ([admission classes](docs/ops/admission.md)) |
| `MUNARIUM_INFERENCE` | `disabled` | `enabled` lets this process call an `openai-compatible` inference endpoint for enrolled collections (probe, semantic builds, serving and shadow stages). `disabled` sends nothing; any other value stops startup. Installation alone never enables calls: a collection must also be bound and enrolled ([inference endpoints](docs/guides/inference-endpoints.md)) |
| `MUNARIUM_INFERENCE_CONCURRENCY` | `8` | outbound inference calls in flight per process (1–1024); a call waits no longer than its request deadline |
| `MUNARIUM_VOCABULARY_CHANGE_PERCENT` | `1` | share of the documents of a collection that has to change before its vocabulary is [generated again](docs/guides/collection-vocabularies.md#when-a-changed-collection-gets-new-terms); `0` for every change |
| `MUNARIUM_CURATION_MAX_RECORDS` | `1000` | [Feedback and vocabulary proposals](docs/api/rest.md#answer-feedback-and-vocabulary-proposals) retained per tenant and uid, combined |
| `MUNARIUM_CURATION_MAX_TEXT_BYTES` | `2048` | UTF-8 bytes per feedback note or proposal reason |
| `MUNARIUM_CURATION_MAX_RECORD_BYTES` | `32768` | Bytes per encoded submission and stored record. All three settings must be positive, with text ≤ record ≤ 2 MiB |
| `MUNARIUM_IDEMPOTENCY_TTL_SECS` | `86400` | idempotency-key retention, pruned by the per-instance janitor; `0` keeps records forever |
| `MUNARIUM_REPLICA_COUNT` | `1` | instances sharing this database. `>1` arms cluster-mode validation (refuses per-process stores) ([docs/ops/clustering.md](docs/ops/clustering.md)) |
| `MUNARIUM_REGISTRY_TTL_SECS` | `15` | shape/provider registry staleness bound across instances; `0` = load-once (single-instance only) — also bounds how fast a `POST /v1/max-tokens` replacement reaches the other replicas |
| `MUNARIUM_MAX_TOKENS_TURN_COMPLETION` | `2048` | per-call output ceiling for a session turn's answer (the truncation retry pays one 4x re-ask); a runbook's `completion.maxTokens` overrides it, a tenant's `POST /v1/max-tokens` replaces it — see [docs/tokenbudgets.md](docs/tokenbudgets.md) |
| `MUNARIUM_MAX_TOKENS_QUERY_EXPANSION` | `256` | the `modelQueryExpansion` call (runbook `modelQueryExpansion.maxTokens` overrides) |
| `MUNARIUM_MAX_TOKENS_COMPLETE_DEFAULT` | `1024` | `POST /v1/providers/{name}/complete` when the request omits `max_tokens` |
| `MUNARIUM_MAX_TOKENS_HEALTHAI_PROBE` | `512` | each `/healthai` probe completion |
| `MUNARIUM_MANAGED_PROVIDER_DIAGNOSTICS` | `false` | `true` makes paid `/healthai` and named provider health management-only. Paid probes use applied tenant configs with `budgets.dailyTotalTokens`; no env-default fallback. Free credential aliases have their own management endpoint. See [token budgets](docs/tokenbudgets.md#operator-diagnostics) |
| `MUNARIUM_MAX_TOKENS_HIERARCHY_CLASSIFIER` | `32` | the evidence hierarchy's question classifier |
| `MUNARIUM_MAX_TOKENS_HIERARCHY_INTENT` | `480` | the evidence hierarchy's semantic-intent task |
| `MUNARIUM_MAX_TOKENS_RUNBOOK_ADVISORY` | `2048` | the runbook validation AI advisory pass |
| `MUNARIUM_MAX_TOKENS_AUTHORING_ASSIST` | `8192` | the guided-authoring assist draft. All eight: unset = built-in; set = must parse and sit in range or the server refuses to start |
| `MUNARIUM_RETRIEVAL_MODE` | `postgres` | which engine serves retrieval: `postgres` \| `mirror` \| `shadow` \| `datastore` ([Datastore guide](docs/guides/datastore.md)). Anything but `postgres` needs the Postgres store and `MUNARIUM_DATASTORE_LOCAL_ROOT`; in `datastore` mode each scope's engine is the rollout selector's (`PUT /v1/retrieval-rollout`). An unknown value logs and falls back to `postgres` |
| `MUNARIUM_DATASTORE_LOCAL_ROOT` | unset | local-disk root for hydrated artifacts (the L1 tier) — required for every mode but `postgres`; `<root>/l2` and `<root>/staging` are the defaults of the two roots below |
| `MUNARIUM_DATASTORE_ARTIFACT_STORE` | unset (= unavailable to capability detection) | set explicitly: `file` \| `az` \| `s3` \| `gcs`; the artifact factory does not implement `pg`. Its own fallback is `file`, but omitting the setting does not enable the artifact-store capability. Cloud clients reuse the cloud source-store configuration with a separate artifact container/bucket |
| `MUNARIUM_DATASTORE_ARTIFACT_CONTAINER` | `indexes` | container / bucket for artifacts on `az` / `s3` / `gcs` |
| `MUNARIUM_DATASTORE_ARTIFACT_PREFIX` | `v1` | key prefix under that container |
| `MUNARIUM_DATASTORE_ARTIFACT_ROOT` | `<LOCAL_ROOT>/l2` | artifact root for the `file` store |
| `MUNARIUM_DATASTORE_STAGING_ROOT` | `<LOCAL_ROOT>/staging` | where a build assembles an artifact before sealing it (a failed build cleans its own directory) |
| `MUNARIUM_DATASTORE_L1_HIGH_WATERMARK` / `_LOW_WATERMARK` | 8 GiB / 6 GiB (bytes) | L1 eviction thresholds; a freshly hydrated artifact is never evicted by its own hydration |
| `MUNARIUM_DATASTORE_L0_OPEN_SHARDS` | `1000` | how many indexes may be open at once; the memory below usually closes one before |
| `MUNARIUM_DATASTORE_L0_BYTES` | one quarter of `MUNARIUM_REQUEST_MEMORY_BYTES`, at least 256 MiB | memory for open indexes; the one used longest ago is closed first, see [memory of open indexes](docs/guides/datastore.md#memory-of-open-indexes) |
| `MUNARIUM_DATASTORE_PIN_HORIZON` | derived | seconds a retired index version stays serving-required so a live session's pin still resolves; unset DERIVES it from the session/runbook TTLs plus the recovery margin. With `MUNARIUM_SESSION_IDLE_TTL_SECS=0` (immortal sessions) nothing derivable covers a pin, and the server says so at boot |
| `MUNARIUM_DATASTORE_ALLOW_SHORT_PIN_HORIZON` | `false` | `true` accepts a horizon below the TTLs in force; otherwise that configuration is refused |
| `MUNARIUM_DATASTORE_RETIRED_RETENTION` | 2× the derived pin horizon (seconds) | retention policy validated against the configured pin horizon; a lower value is refused. An explicit longer pin horizon does not increase this default, so set retention explicitly as needed |
| `MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS` | `15000` (min 1000) | the readiness warmer's re-read interval for the rollout selector |
| `MUNARIUM_ARTIFACT_DAMAGE_MODE` | `off` | durable artifact damage handling on Datastore replicas: `off` (v1.4), `observe` (record findings, honor blocks) or `enforce` (also commit fleet blocks and verified clearances). An unknown value keeps the Datastore unarmed. See `docs/ops/artifact-damage.md` |
| `MUNARIUM_ARTIFACT_VERIFIER_KEY_FILE` | unset | this replica's Ed25519 artifact damage verifier key file (from `munarium-server artifact-damage generate-verifier-key`). Its public key must be enrolled with `artifact-damage enroll-verifier`. Unset: observations are recorded but never count toward a fleet block or clearance. An unreadable or malformed file keeps the Datastore unarmed |
| `MUNARIUM_ARTIFACT_DAMAGE_REPLICAS` | `multi` | the artifact damage independence rule: `multi` (two verifier identities) or `single` (one declared replica's two runs and fetches spaced by the interval below, recorded as `single_replica` assurance). `single` is refused when `MUNARIUM_REPLICA_COUNT` is above 1 |
| `MUNARIUM_ARTIFACT_DAMAGE_SINGLE_INTERVAL_SECS` | `300` | with `MUNARIUM_ARTIFACT_DAMAGE_REPLICAS=single`, the minimum spacing between the two runs, 60 to 3600 |
| `MUNARIUM_DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS` | `120000` | how long startup hydration may take before `/readyz` reports the unmet scope |
| `MUNARIUM_DATASTORE_RECONCILE_INTERVAL_SECS` | `60` (min 30) | interval for reconciling interrupted sealed-build attempts/publication; also runs at startup |
| `MUNARIUM_DATASTORE_BUILDER` | unset (off) | `enabled` runs the durable build-job loop on this process (`POST /v1/index-build-jobs`); any Postgres-connected process with the staging configuration can be a builder |
| `MUNARIUM_DATASTORE_BUILDER_POLL_MS` | `5000` (min 250) | the builder's queue poll interval |
| `MUNARIUM_DATASTORE_JOB_LEASE_SECS` | `600` (min 30) | a claimed job's lease; a lapsed lease is re-offered until the attempt ceiling |
| `MUNARIUM_DATASTORE_SHADOW_SAMPLE_RATE` | `0` (off) | in `shadow` mode, run one turn in N through the datastore candidate path for comparison |
| `MUNARIUM_DATASTORE_SHADOW_MAX_CONCURRENT` | `2` | shadow comparisons in flight |
| `MUNARIUM_DATASTORE_QUERY_TIMEOUT_MS` | `5000` (min 1) | the shadow query deadline; not a timeout for all serving requests |
| `MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD` | `4096` | DIRECT builds with vectors choose DiskANN at or above this chunk-count threshold when `vector-diskann` is compiled in. `off` forces exact; numeric values clamp to at least 1; invalid values warn and select exact. Existing artifacts and mirror plans are unchanged |
| `MUNARIUM_INDEX_CHANGED_ROWS_FROM` | `500000` | passages of an index from which a new version stores only its changed documents in PostgreSQL and reads the others from an older version, see [changed passages](docs/guides/datastore.md#changed-passages-in-postgresql). `off` stores every version completely |
| `MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM` | `off` | passages of an index from which a queued build keeps them only in the parts of the index and not in PostgreSQL, see [passages only in parts](docs/guides/datastore.md#passages-only-in-the-parts-of-an-index). Needs `MUNARIUM_RECOVERY_WINDOW_DAYS` |
| `MUNARIUM_DATASTORE_PART_PASSAGES` | `500000` | largest number of passages in one part of an index; a new version keeps the parts whose documents did not change, see [indexes in parts](docs/guides/datastore.md#indexes-in-parts). `off` gives every version one complete artifact |
| `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID` | `local` | the environment scope of node snapshots, plane expectations, replica heartbeats and the console fleet mode (a process serves every tenant, so these are per environment, not per tenant) |
| `MUNARIUM_DEPLOYMENT_PLANE` | `rest` | plane label in serving-node snapshots and replica heartbeats, matched by fleet promotion expectations |
| `MUNARIUM_DEPLOYMENT_REVISION` | `local` | deployment revision label in serving-node snapshots, matched by fleet promotion expectations |
| `MUNARIUM_SESSION_IDLE_TTL_SECS` | `0` (off) | idle-session expiry: open sessions idle longer than this are stamped `expired` by the janitor; further turns answer 409 `session-not-open` |
| `MUNARIUM_INSTANCE_ID` | `HOSTNAME`→`COMPUTERNAME`→random | this instance's identity in logs and interaction rows |
| `MUNARIUM_SHUTDOWN_DELAY_SECS` | `0` | time after SIGTERM/SIGINT during which /readyz reports 503 and requests are still accepted; for load balancers |
| `MUNARIUM_SHUTDOWN_GRACE_SECS` | `20` | drain window on SIGTERM/SIGINT (/readyz flips to 503 "draining" the moment the signal fires) |
| `MUNARIUM_SECRET_ANTHROPIC` / `MUNARIUM_SECRET_OPENAI` / `MUNARIUM_SECRET_OPENROUTER` | unset | default BYOK provider keys (inject them from your secret store in a deployed environment) — power the default-provider rule (config name `default`: anthropic → openai → openrouter) and `GET /healthai` (live probe of the nine built-in tier models: haiku/sonnet/fable-5-1, gpt-5.4-mini/gpt-5.4/gpt-5.6-sol, deepseek-v4-flash/glm-5.2/glm-5.3) |

### Matrix deployment limits

Server 1.6 and its console manage one Matrix deployment. Set
`MUNARIUM_MATRIX_BASE_URL` to its query address and, if that deployment
splits roles, `MUNARIUM_MATRIX_CONTROL_URL` to its control address.
The same Matrix can hold both database data sources and document sources
such as Confluence. Support for separate Matrix deployments, such as
one for databases and another for Confluence, is planned for 1.7.
[1.7 roadmap](../docs/roadmap/deployment.md#several-matrix-deployments-per-server)

## Workspace layout

Crates live in [src/](src/): `munarium-proto` (generated MMP), `munarium-api-types` (REST DTOs — no server dependency, they ship in the public contract bundle), `munarium-api-conv` (the core↔DTO `Convert` conversions),
`munarium-access` (HS256 and Ed25519 capability JWTs + the level/compartment permit check — pure logic),
`munarium-core` (the pure kernel — ledger, gates, composer; storage and providers behind
traits), `munarium-store-mem` / `munarium-store-pg`, `munarium-azure-auth` (managed-identity token
acquisition with expiry-skew caching), `munarium-store-objects` (S3 / Azure Blob / GCS /
local-file `SourceStore` over the Apache Arrow `object_store` crate — one adapter, four
backends, ambient credentials), `munarium-extract` (local DOCX/PDF text extraction, optional image OCR
for library callers only), `munarium-docintel-az` (Azure Document Intelligence behind the
`DocumentIntelligence` trait — the paid OCR escalation), `munarium-retrieval-pg`,
`munarium-retrieval` (the retrieval coordinator Server talks to),
`munarium-datastore` (immutable, content-verified search artifacts — the one supported
embedded library, see [docs/embedded-support.md](docs/embedded-support.md)),
`munarium-shapes`, `munarium-runbooks`, `munarium-authoring` (guided runbook-set authoring),
`munarium-providers`, `munarium-server`, `munarium-cli` (`mmctl`). Plus [proto/](proto/), [conformance/](conformance/), [deploy/](deploy/)
(helm, envoy, an example terraform module), [runbooks/](runbooks/).

Boundary rules (CI-checked): `munarium-core` never depends on sqlx/axum/tonic/reqwest;
`munarium-providers` never on storage crates; `munarium-datastore` never on `munarium-core`,
a transport or a database crate, in the workspace and from its isolated consumer. The
[crate table](docs/concepts/architecture.md#3-rust-workspace) has one row for each crate, and
CI compares it with the resolved dependency graph. rustls everywhere, openssl banned by
`deny.toml`.

## Demo vs production posture

The deployment architecture includes targets beyond the current runtime.
The table distinguishes the shipped defaults from operator configuration or
future architecture; it is not a list of environment switches that enable every target.

| Concern | This demo | Production (architecture.md) |
|---|---|---|
| Tenancy | single DB, `tenant_id` column, `TenantScopedStore` handle | database-per-tenant per CNPG cell |
| Pooling | direct sqlx pool | pgcat transaction pooling, watermark-routed replicas |
| Secrets | env/file in compose; your secret store (Key Vault, CSI) when deployed | Secrets Store CSI + customer vault |
| Cells | one | share-nothing fleet, tenant placement |
| gRPC transport security | TLS by default in 1.6 | Verify upstream TLS when proxying gRPC. The experimental platform profile uses mutual TLS ([platform Stage 1](docs/reference/platform-stage1.md)) |

## Conformance

The PowerShell 7 [validation runners](docs/guides/validation.md) record selected
checks and source hashes in a JSON receipt. Use `./test.ps1` for offline checks,
then add `-Postgres`, `-BlackBox`, `-Platform`, or `-Cluster` as needed (`-All`
selects every tier). `-Enterprise` is a compatibility alias for `-Platform`.
Exit codes are **0** for the selected profile passing, **1** for failure, and
**3** for unavailable or incomplete required coverage. An offline pass does
not establish PostgreSQL coverage.

```powershell
cargo run -p mmp-conformance -- --in-process   # in-memory backend
docker compose up -d postgres
cargo run -p mmp-conformance -- --postgres postgres://munarium:munarium-dev@localhost:5433/munarium
# pg integration tests run when MUNARIUM_TEST_DATABASE_URL is set (same URL);
# --http/--grpc run the black-box mode against a live server — the same
# scenarios drive both planes, so the run IS the cross-plane parity check
```

## Deploy

Everything needed to run the server beyond a laptop is under [deploy/](deploy/): the Helm
chart ([deploy/helm/munarium/](deploy/helm/munarium/README.md)) and an illustrative Terraform
module that stands up AKS, CloudNativePG and Envoy Gateway and installs the chart
([deploy/terraform/example-aks/](deploy/terraform/example-aks/README.md)). The operator's
procedure — build, roll, verify, roll back — is
[docs/ops/deployment-runbook.md](docs/ops/deployment-runbook.md). `.\gates.ps1` runs the
local gate profile against a disposable PostgreSQL container. Missing local
`cargo-deny` is incomplete coverage; the receipt names what ran. CI retains its
independent build, feature, dependency and infrastructure checks in `.github/workflows/server-ci.yml`
(path-scoped to `server/**`).

---

© 2026 Ioka LLC.
