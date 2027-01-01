# Architecture, data flow and where the truth lives

Part of the [agent documentation](README.md). Describes published Server 1.6.0. The full account
is [server/docs/concepts/architecture.md](../../server/docs/concepts/architecture.md); this page
is the short version with file paths.

## Shape of the system

```text
application or SDK
      |  Authorization: Bearer <token>, X-Munarium-Uid
      v
[your gateway: user authentication, TLS, rate limits]
      |
      v
munarium-server  -- REST :8080 --+
   one process   -- gRPC :50051 -+--> the same handlers
                 -- ops  :9090  (health, metrics)
      |
      +--> PostgreSQL 16 + pgvector   ledger, configuration, indexes, audit
      +--> source store               document bytes: PostgreSQL, file, Azure Blob, S3 or GCS
      +--> model providers            optional: Anthropic, OpenAI, OpenRouter, Ollama
      +--> Matrix                     optional: structured evidence over HTTP
      +--> inference endpoint         optional: embeddings and reranking (Lens or compatible)
```

One process serves every tenant. REST and gRPC are two transports over the same handlers, so
behavior is the same on both.

## Data flow: a ledger write

1. The client sends `POST /v1/versions/{id}/claims` with a bearer token, a uid and an
   `Idempotency-Key`.
2. Middleware resolves the tenant and role from the token and records the interaction.
3. The kernel in `munarium-core` runs the governance gates on the claim.
4. The claim is appended to the ledger with a sequence number. If a gate blocked it, it is
   appended with status `disputed` and the findings are returned. Nothing is updated in place.
5. A later read at `as_of_seq` sees exactly the state at that sequence number.

## Data flow: documents to an answer

1. **Declare.** Apply a shape (`POST /v1/shapes`) and a runbook (`POST /v1/runbooks`). Both are
   versioned YAML.
2. **Ingest.** `POST /v1/ingest` stores document bytes in the source store, keyed by tenant
   and logical path, and binds each document to the collections whose filename rules match.
   Uploading the same path and bytes again reports `existed: true`; changed bytes replace the
   current source.
3. **Build.** `POST /v1/runbooks/{name}/runs` starts a run. Its steps resolve sources, extract
   text, chunk it as the shape says, build an immutable index version and verify it.
4. **Approve.** The run stops at the cutover step when the runbook requires approval.
   `POST /v1/runs/{run_id}/steps/{ordinal}/approve` makes the verified index active.
5. **Ask.** Create a session on a runbook version, then post a turn. The Server filters
   collections by the caller's access, runs hybrid retrieval (full-text and vector search fused
   by reciprocal rank), and returns hits with a provenance envelope for each collection.
6. **Complete, optionally.** With completion enabled and a provider configured, the Server
   builds a prompt from the hits, calls the model within its token budget, validates citations
   and returns the answer with them.

Index versions are immutable. A rebuild makes a new version; sessions that pinned an older one
keep resolving it until it is retired. The source store holds only the current bytes for each
path. History lives in retained index versions, which keep their chunk text and source hashes.
Retirement (`retireOld`) reclaims the chunks of inactive versions beyond the configured count,
and a reclaimed version cannot be rebuilt from sources that have since changed. Plan index
retention and source backups for the historical answers you must be able to verify. Source:
[developer guide](../../server/docs/guides/dev-guide.md),
[retention inventory](../../server/docs/ops/retention-inventory.md).

## Crates

All under `server/src/`. Source: [server/README.md](../../server/README.md#workspace-layout).

| Crate | Responsibility |
|---|---|
| `munarium-core` | The kernel: ledger, gates, composer. No HTTP, database or provider dependency |
| `munarium-store-pg`, `munarium-store-mem` | Storage backends. Migrations are in `munarium-store-pg/migrations/` |
| `munarium-store-objects` | Document byte storage on S3, Azure Blob, GCS and local files |
| `munarium-retrieval`, `munarium-retrieval-pg` | The retrieval coordinator and its PostgreSQL engine |
| `munarium-datastore` | Immutable, content-verified search artifacts. The one crate supported as a library |
| `munarium-shapes`, `munarium-runbooks`, `munarium-authoring` | Shapes, the runbook executor, guided authoring |
| `munarium-extract`, `munarium-docintel-az` | Text extraction from documents; optional paid OCR |
| `munarium-providers` | The model provider gateway |
| `munarium-access` | Capability tokens and the level and compartment check |
| `munarium-api-types`, `munarium-proto`, `munarium-api-conv` | REST types, generated gRPC types, and conversions. The first two are published on crates.io |
| `munarium-server` | The binary dispatches isolated PDF work and calls the internal library for startup, routes, configuration, console and MCP |
| `munarium-cli` | `mmctl` |

Boundary rules that CI checks: `munarium-core` never depends on `sqlx`, `axum`, `tonic` or
`reqwest`; `munarium-providers` never depends on storage crates; every crate matches its row in the
[crate table](../../server/docs/concepts/architecture.md#3-rust-workspace).

## Where the source of truth lives

| For | Read |
|---|---|
| Every environment variable and its default | `server/src/munarium-server/src/config.rs`; the table in [server/README.md](../../server/README.md#configuration-env-vars) |
| REST routes | `server/src/munarium-server/src/rest.rs`; the generated [openapi.json](../../server/docs/api/openapi.json) |
| REST request and response types | `server/src/munarium-api-types/src/lib.rs` |
| gRPC services and messages | `server/proto/mmp/v1/*.proto` (normative) |
| Error slugs, HTTP statuses and gRPC codes | `server/src/munarium-server/src/error.rs`, `server/src/munarium-core/src/error.rs`; [errors.md](../../server/docs/api/errors.md) |
| Ledger and governance rules | `server/src/munarium-core/src/ledger.rs`, `gates.rs`, `governance.rs` |
| Sessions and turns | `server/src/munarium-server/src/sessions_api.rs` |
| Ingestion | `server/src/munarium-server/src/ingest_api.rs` |
| Runbooks and runs | `server/src/munarium-runbooks/src/`, `server/src/munarium-server/src/runbooks_api.rs` |
| Capability tokens | `server/src/munarium-access/src/lib.rs`, `server/src/munarium-server/src/tokens_api.rs` |
| Provider calls | `server/src/munarium-providers/src/` |
| Inference endpoint client | `server/src/munarium-providers/src/openai_compatible.rs`, `server/src/munarium-server/src/inference.rs` |
| Semantic vector storage | `server/src/munarium-retrieval-pg/src/semantic.rs`; migrations `0080_inference_stages.sql` and `0091_semantic_dimensions.sql` |
| MCP endpoint | `server/src/munarium-server/src/mcp.rs`, `mcp_tools.rs` |
| Matrix integration | `server/src/munarium-server/src/evidence_providers.rs`, `server/src/munarium-core/src/matrix_pin.rs`, `server/contract/matrix/` |
| Database schema | `server/src/munarium-store-pg/migrations/` (0001 to 0103 in 1.6.0; additive only) |
| The container | `server/Dockerfile` |
| Expected behavior, executable | `server/conformance/`, [SCENARIOS.md](../../server/conformance/SCENARIOS.md) |
| Example shapes and runbooks | `server/runbooks/`, `docs/lab/example/` |
| Client and Server version compatibility | `clients/compatibility.json` |

The files `server/docs/api/openapi.json` and `server/docs/api/grpc-reference.md` are generated
and checked for drift in CI. Do not edit them by hand. The directories under `server/contract/`
are published or vendored contracts and are also not edited by hand.

## Deployment shapes

- **Local or single host:** Docker Compose with PostgreSQL. See [docker.md](docker.md).
- **Kubernetes:** the Helm chart in `server/deploy/helm/munarium/`.
- **Several replicas:** any number of Server processes on one PostgreSQL, with
  `MUNARIUM_REPLICA_COUNT` set. See [clustering](../../server/docs/ops/clustering.md).
