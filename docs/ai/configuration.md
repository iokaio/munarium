# Configuration

Part of the [agent documentation](README.md). Describes published Server 1.6.0.

The Server is configured only through environment variables, all prefixed `MUNARIUM_`. The
names and meanings are a stable contract across 1.x. A variable that is required and unset stops
the Server at startup; it does not fall back silently.

This page lists the variables an integrating project usually sets. It is a subset. The complete
generated reference, with every Server setting, type, runtime default, secret status and restart
requirement, is in [server/docs/reference/settings.md](../../server/docs/reference/settings.md)
(with the summary table in [server/README.md](../../server/README.md#configuration-env-vars) and
the registry in `server/src/munarium-server/src/settings/catalog.rs`). Do not invent a variable
that is not in that reference.

Server 1.6 defaults REST and direct gRPC to TLS. Configure the listener
certificate, key and outbound CA as needed. [Transport settings](../../server/docs/guides/transport-security.md)

## Listeners

| Variable | Default | Purpose |
|---|---|---|
| `MUNARIUM_HTTP_ADDR` | `0.0.0.0:8080` | REST, `/docs`, `/admin`, health |
| `MUNARIUM_GRPC_ADDR` | `0.0.0.0:50051` | gRPC. The literal `disabled` turns it off |
| `MUNARIUM_OPS_ADDR` | `0.0.0.0:9090` | `/healthz`, `/readyz`, `/metrics`. Keep off public ingress |

## Storage

| Variable | Default | Purpose |
|---|---|---|
| `MUNARIUM_STORE` | `memory` | `postgres` or `memory`. The in-memory store is per-process and temporary |
| `MUNARIUM_DATABASE_URL` | none | PostgreSQL connection URI. Required with `postgres` |
| `MUNARIUM_DATABASE_DIRECT_URL` | none | Address of PostgreSQL itself. Needed if the URI above names [PgBouncer in transaction mode](../../server/docs/ops/connection-pooler.md) |
| `MUNARIUM_DB_MAX_CONNS` | `10`; four per processor, within what the database permits, if `MUNARIUM_REPLICA_COUNT` is set | Connection pool size per instance |
| `MUNARIUM_SOURCE_STORE` | `az` with the PostgreSQL store, `mem` with the memory store | Where document bytes live: `az`, `pg`, `mem`, `s3`, `gcs` or `file`. Set `pg` for a self-contained deployment |
| `MUNARIUM_FILE_ROOT` | none | Required with `file`. The directory for document bytes |
| `MUNARIUM_AZURE_STORAGE_ACCOUNT` | none | Required with `az` |
| `MUNARIUM_S3_BUCKET` | none | Required with `s3` |
| `MUNARIUM_GCS_BUCKET` | none | Required with `gcs` |
| `MUNARIUM_RETRIEVAL_MODE` | `postgres` | `postgres`, `mirror`, `shadow` or `datastore`. Leave at `postgres` unless you follow the [Datastore guide](../../server/docs/guides/datastore.md) |

Changing `MUNARIUM_SOURCE_STORE` does not migrate existing documents. Credentials for the cloud
stores are in the [source-store guide](../../server/docs/guides/source-stores.md).

## Authentication

| Variable | Default | Purpose |
|---|---|---|
| `MUNARIUM_AUTH_MODE` | `static` | `static` or `disabled`. Use `disabled` only in development |
| `MUNARIUM_STATIC_TOKENS` | none | Comma-separated `token:tenant:role`; role is `rw`, `ro` or `mgmt`. Or use `MUNARIUM_STATIC_TOKEN_FILE` |
| `MUNARIUM_TOKEN_SECRET` | none | HS256 secret of at least 32 bytes for capability tokens. Or use `MUNARIUM_TOKEN_SECRET_FILE`. Unset means tokens cannot be minted or used |
| `MUNARIUM_TOKEN_TTL_SECS` | `3600` | Default capability token lifetime. The hard cap is 24 hours |
| `MUNARIUM_REQUIRE_UID` | `true` | Require `X-Munarium-Uid` on every `/v1` call. `false` is for development only |
| `MUNARIUM_TOKEN_REVOCATION_CHECK` | `false` | Check the revocation list on every capability token verification |

## Model providers

| Variable | Default | Purpose |
|---|---|---|
| `MUNARIUM_SECRET_ANTHROPIC`, `MUNARIUM_SECRET_OPENAI`, `MUNARIUM_SECRET_OPENROUTER` | unset | Default provider keys. With none set and no provider configuration applied, no model call is made |
| `MUNARIUM_MAX_TOKENS_TURN_COMPLETION` | `2048` | Output ceiling for a turn's answer. There are eight such ceilings; see [token budgets](../../server/docs/tokenbudgets.md) |

Named provider configurations, including a local Ollama endpoint, are applied through the API
(`POST /v1/providers`), not through environment variables. See
[managing keys and secrets](../../server/docs/guides/managing-key-and-secrets.md) and the
[Ollama guide](../../server/docs/guides/ollama.md).

## Optional features, all off by default

| Variable | Default | Purpose |
|---|---|---|
| `MUNARIUM_INFERENCE` | `disabled` | `enabled` lets the Server call an inference endpoint for enrolled collections. See [integrations.md](integrations.md) |
| `MUNARIUM_MCP` | `disabled` | `enabled` registers `POST /mcp`. Requires authentication and `MUNARIUM_TOKEN_SECRET` |
| `MUNARIUM_MCP_TOOL_SETS` | `disabled` | In Server 1.7 source, enable named sets alongside MCP. To use `compute_evidence` on a default build, supply [worker settings](../../server/docs/ops/code-mode.md#worker-settings) and enable the tool for the tenant. |
| `MUNARIUM_MCP_PAID_TOOLS` | `disabled` | `enabled` offers new `ask` executions over MCP |
| `MUNARIUM_MATRIX_BASE_URL` | unset | The service-to-service address of a Matrix deployment. Needed only by runbooks that declare data views |
| `MUNARIUM_MATRIX_ADMIN_URL` | unset | Legacy Matrix console address. Ignored because the former console link has been retired; use the Matrix pages in the Server console |
| `MUNARIUM_DOCINTEL` | `none` | `azure` enables paid OCR escalation for unreadable scans |
| `MUNARIUM_PDF_EXTRACTION` | `inline` | `isolated` extracts PDFs in a resource-limited child process |
| `MUNARIUM_CONSOLE_SESSIONS` | `legacy` | `enabled` allows revocable console sessions |
| `MUNARIUM_DATASTORE_BUILDER` | `disabled` (unset) | `enabled` runs the durable build-job loop on this process |

`MUNARIUM_MATRIX_BASE_URL` sets the Matrix query address, is read in `config.rs`, and is documented
in the [evidence hierarchy guide](../../server/docs/guides/evidence-hierarchy.md). Neither
`MUNARIUM_MATRIX_BASE_URL` nor the retired `MUNARIUM_MATRIX_ADMIN_URL` is in the README table.

## Capacity and behavior

| Variable | Default | Purpose |
|---|---|---|
| `MUNARIUM_MAX_CONCURRENCY` | 128 per processor, at least `512` | In-flight request ceiling per plane per instance. At the limit, requests get 503 `overloaded` with `Retry-After: 1` |
| `MUNARIUM_REPLICA_COUNT` | `1` | Instances sharing the database. Above 1 it enables cluster-mode validation |
| `MUNARIUM_IDEMPOTENCY_TTL_SECS` | `86400` | How long idempotency keys are remembered |
| `MUNARIUM_SESSION_IDLE_TTL_SECS` | `0` (off) | Idle session expiry |
| `MUNARIUM_SHUTDOWN_GRACE_SECS` | `20` | Drain time on shutdown. `/readyz` returns 503 as soon as the signal arrives |
| `MUNARIUM_LOG`, `MUNARIUM_LOG_FORMAT` | `info`, `pretty` | Log filter, and `json` for structured lines |

## Configuration that is not environment variables

Shapes, runbooks and provider configurations are YAML documents applied through the API and
stored in the database, per tenant. Keep them in your application's repository and apply them at
deployment. Examples are in `server/runbooks/` and `docs/lab/example/`. Give a changed document a
new version; do not replace the contents of a published version.
