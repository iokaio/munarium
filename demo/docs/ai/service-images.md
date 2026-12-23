# Using the Server, Matrix and Lens images

This page shows a coding agent how the demos run the three Munarium service
images, so that the same patterns can be reused in a new application. Every
setting below is copied from a Compose file in this repository. Those files
and the upstream service documentation are authoritative. This page does not
document settings the demos do not use.

## Pinned images

The 1.6.0 demos pin each image by tag and OCI index digest.

| Service | Image reference |
|---|---|
| Server | `docker.io/iokaio/munarium:1.6.0@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36` |
| Matrix | `docker.io/iokaio/munarium-matrix:1.6.0@sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907` |
| Lens (CPU) | `docker.io/iokaio/munarium-lens:1.6.0@sha256:05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990` |

The root web stack uses the same Server 1.6.0 index. Check the release record
before changing a service or client pin. [1.6.0 release set](../releases/server-1.6.0.md)

The demo Compose files include a `tls-init` job and mount a service-specific
directory from the generated volume. Server and Matrix use their
`*_TLS_CERT_FILE`, `*_TLS_KEY_FILE` and `*_CA_BUNDLE_FILE` settings. Lens uses
`LENS_TLS_CERT_FILE` and `LENS_TLS_KEY_FILE`. Pass the public CA to each SDK
through its CA bundle option. [Local TLS setup](../guides/quickstart.md#trust-the-local-ca)

## Which reference stack to copy

| You need | Copy from | Services |
|---|---|---|
| Retrieval and cited completion | `src/invoice-exception/compose.yaml` | Server, PostgreSQL, controlled provider fixtures |
| Rows from a governed database | `src/inventory-replenishment/compose.yaml` | Server, Matrix, three PostgreSQL instances, controlled provider fixtures |
| Semantic search and reranking | `src/lens-semantic-search/compose.yaml` | Server, Lens, PostgreSQL |
| All three together | `src/time-slice-evidence/compose.yaml` | Server, Matrix, Lens, three PostgreSQL instances, DynamoDB Local |

## Server

Server needs a PostgreSQL database with pgvector. The demos use
`pgvector/pgvector:pg16`, pinned by digest, and wait for it to be healthy
before starting Server.

```yaml
server:
  image: docker.io/iokaio/munarium:1.6.0@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36
  depends_on:
    tls-distribute: {condition: service_completed_successfully}
    server-db: {condition: service_healthy}
  environment:
    MUNARIUM_TLS_CERT_FILE: /tls/server.crt
    MUNARIUM_TLS_KEY_FILE: /tls/server.key
    MUNARIUM_CA_BUNDLE_FILE: /tls/ca.crt
    MUNARIUM_HTTP_ADDR: 0.0.0.0:8080
    MUNARIUM_STORE: postgres
    MUNARIUM_SOURCE_STORE: pg
    MUNARIUM_RETRIEVAL_MODE: postgres
    MUNARIUM_DATABASE_URL: postgres://server:${DEMO_SERVER_DB_PASSWORD}@server-db:5432/server
    MUNARIUM_AUTH_MODE: static
    MUNARIUM_STATIC_TOKENS: ${DEMO_SERVER_RW}:slices:rw,${DEMO_SERVER_MGMT}:slices:mgmt
    MUNARIUM_TOKEN_SECRET: ${DEMO_SERVER_TOKEN_SECRET}
```

| Setting | Use in the demos |
|---|---|
| `MUNARIUM_STATIC_TOKENS` | Comma-separated `token:tenant:role` entries. The demos define one `rw` token and one `mgmt` token per tenant. |
| `MUNARIUM_TOKEN_SECRET` | Signing secret for capabilities. The demos use at least 32 bytes. |
| `MUNARIUM_INFERENCE: enabled` | Set by the stacks that bind Lens or an inference fixture |
| `MUNARIUM_DATASTORE_BUILDER: enabled` | Set by the two Lens stacks, which build semantic indexes |
| `MUNARIUM_REQUIRE_UID: 'true'` | Set by time-slice evidence, whose clients send an application uid |
| `MUNARIUM_GRPC_ADDR: disabled` | Set by time-slice evidence, which uses REST only |
| `MUNARIUM_MATRIX_BASE_URL`, `MUNARIUM_MATRIX_TOKEN` | Set on the inventory replenishment Server. They hold its Matrix service address and Matrix write token. |
| `MUNARIUM_SECRET_ANTHROPIC`, `MUNARIUM_SECRET_OPENAI`, `MUNARIUM_SECRET_OPENROUTER` | Cloud provider keys, set on Server only. Provider YAML refers to them and never contains the value. |

Server listens for REST on port 8080 inside the Compose network. Time-slice
evidence uses this health check:

```yaml
healthcheck:
  test: [CMD, /mmctl, runbook, list]
  interval: 3s
  timeout: 5s
  retries: 40
```

It sets `MUNARIUMCTL_URL`, `MUNARIUMCTL_TOKEN` and `MUNARIUMCTL_UID` in the
Server container for that command.

### Token roles

| Role | The demos use it to |
|---|---|
| `rw` (tenant write) | Apply providers, shapes and runbooks, and upload documents |
| `mgmt` (management) | Mint scoped capabilities, probe and bind inference models, enroll and roll back indexes, and review retention |

A user-facing application keeps both tokens on its backend. It mints a
capability scoped to a runbook, access level, compartments and uid, as the web
application does in `src/Demo.Web/Services/TokenCache.cs`.

### Loading documents

The demos follow one order: apply the provider, apply shapes, apply the
runbook, upload documents, build the index, verify it, then approve the
cutover. Upload
completion does not make a collection searchable. Approve only the pending
cutover of the run you started.

## Matrix

Matrix has its own PostgreSQL database, connects to a source with a read-only
credential, and seals results to Server.
Its operator pages appear in the **Matrix** group of Server's console.

```yaml
matrix:
  image: docker.io/iokaio/munarium-matrix:1.6.0@sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907
  depends_on:
    tls-distribute: {condition: service_completed_successfully}
    matrix-db: {condition: service_healthy}
    source-db: {condition: service_healthy}
    server: {condition: service_healthy}
  environment:
    MUNARIUM_MATRIX_TLS_CERT_FILE: /tls/matrix.crt
    MUNARIUM_MATRIX_TLS_KEY_FILE: /tls/matrix.key
    MUNARIUM_MATRIX_CA_BUNDLE_FILE: /tls/ca.crt
    MUNARIUM_MATRIX_ROLE: all
    MUNARIUM_MATRIX_HTTP_ADDR: 0.0.0.0:8180
    MUNARIUM_MATRIX_DATABASE_URL: postgres://matrix_owner:${DEMO_MATRIX_OWNER_PASSWORD}@matrix-db:5432/matrix
    MUNARIUM_MATRIX_AUTH_MODE: static
    MUNARIUM_MATRIX_STATIC_TOKENS: ${DEMO_MATRIX_RW}:slices:rw,${DEMO_MATRIX_MGMT}:slices:mgmt
    MUNARIUM_MATRIX_TARGET_SERVER_VERSION: '1.6.0'
    MUNARIUM_MATRIX_SERVER_URL: https://server:8080
    MUNARIUM_MATRIX_SERVER_TOKEN_REF: env:DEMO_SERVER_RW
    DEMO_SERVER_RW: ${DEMO_SERVER_RW}
    DEMO_SOURCE_READER: postgres://slice_reader:${DEMO_SOURCE_READER_PASSWORD}@source-db:5432/orders
```

- Matrix serves REST on port 8180. Wait for `GET /healthz` to return
  `{"ok":true}` before applying assets. Compose can report the container as
  running while the listener is still starting.
- `MUNARIUM_MATRIX_SERVER_TOKEN_REF` names the environment variable that holds
  the Server write token Matrix uses to seal results.
- A data source is a YAML asset (`kind: DataSource`) with an adapter, a
  connection, a `credentialRef` such as `env:DEMO_SOURCE_READER`, and an
  egress allowlist. See `src/time-slice-evidence/fixtures/assets/`.
- Give Matrix a database role that can only read the schema it queries.
  Inventory replenishment verifies that role and its reviewed query through
  contract verification.
- Time-slice evidence also sets `MUNARIUM_MATRIX_DYNAMODB_LOCAL: '1'`, shares
  DynamoDB Local's network namespace, and mounts a folder read-only at
  `MUNARIUM_MATRIX_FOLDER_ROOT` for folder sync.

An incomplete or unavailable Matrix result is not an exact count. Check
completeness and freshness before presenting a figure.

## Lens

The CPU Lens image contains its models and needs no provider account or key.

```yaml
lens:
  image: docker.io/iokaio/munarium-lens:1.6.0@sha256:05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990
  depends_on:
    tls-distribute: {condition: service_completed_successfully}
  environment:
    LENS_TLS_CERT_FILE: /tls/lens.crt
    LENS_TLS_KEY_FILE: /tls/lens.key
    LENS_HOST: 0.0.0.0
    LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK: '1'
```

The demos allow unauthenticated access because Lens is reachable only on a
private Compose network or a loopback port. Time-slice evidence reaches Lens
on port 8787. The Lens search demo sets `LENS_PORT: '8081'`.

Server reaches Lens through a provider definition:

```yaml
apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {name: support-lens}
spec:
  provider: openai-compatible
  endpoint: https://lens:8081/v1
  models:
    embed: [gte-modernbert-base-int8]
    rerank: [gte-reranker-modernbert-base-int8]
  inference:
    embedDimensions: 768
```

The complete files, including batch limits and budgets, are
`src/lens-semantic-search/fixtures/provider.yaml` and
`src/time-slice-evidence/fixtures/assets/lens.yaml`.

The Lens search demo then follows this sequence:

1. Build, verify and activate a hash index.
2. Apply the provider with the write token. With the management token, probe
   discovery, embedding and reranking, then bind the models.
3. Build the semantic index and confirm one 768-dimensional vector per passage.
4. Run questions in shadow while the hash index still serves callers.
5. Enroll the semantic index, then add the reranker.
6. Roll back and confirm that the original hash results are served again.

See the [Lens search walkthrough](../demos/lens-semantic-search/README.md) and
[Server's Lens guide](https://github.com/iokaio/munarium/blob/958c8df42f5b599f53d9d729ab720c43bbe0c209/server/docs/guides/lens.md).

## Clients

| Language | Server client | Matrix client |
|---|---|---|
| Python | PyPI `munarium-client==1.6.0` | PyPI `munarium-matrix==1.6.0` |
| C# | NuGet `Ioka.Munarium.Client` 1.6.0 | NuGet `Ioka.Munarium.Matrix.Client` 1.6.0 |
| Rust | crates.io `munarium-client` 1.6.0, `rest` feature | Git dependency on the public Matrix client release commit |
| Java | Maven Central `io.ioka.munarium:munarium-client:1.6.0` | Maven Central `io.ioka.munarium:munarium-matrix-client:1.6.0` (available for other applications) |

The three Java demos and the two newer demos use published Server packages.
The other ten demos build the Server clients from the public release commit
`958c8df42f5b599f53d9d729ab720c43bbe0c209`. Read the demo's lockfile for the
exact pin before adding a dependency.

## Practices to keep

- Bind every published port to `127.0.0.1`. Most demo stacks publish no ports
  and run their application inside the Compose network.
- Generate credentials into an ignored file, as the time-slice wrappers do
  under `.local/`. Never print them or commit them.
- Use a unique Compose project name for each run so that volumes and networks
  do not collide.
- Keep a journal and its service database together. Do not reuse recorded run
  identifiers against a different Server origin.
- Run the capacity preflight in `tools/demo_preflight.ps1` or
  `tools/demo_preflight.sh` before building a stack.
- Report results from a controlled fixture, a real Server and a real model
  separately.
