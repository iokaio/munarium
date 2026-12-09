# Running the Docker image in another project

Part of the [agent documentation](README.md). Describes published Server 1.6.0. The authoritative
sources are [server/CONTAINER.md](../../server/CONTAINER.md), the root
[README.md](../../README.md#run-with-docker) and [server/Dockerfile](../../server/Dockerfile).

## The image

| Fact | Value |
|---|---|
| Image | `docker.io/iokaio/munarium` |
| Tags | `1.6.0` is immutable. `1.6` and `latest` can advance to later releases |
| Digest of 1.6.0 | `sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36` (OCI index) |
| Platforms | `linux/amd64`, `linux/arm64`. On Windows use Docker Desktop in Linux container mode |
| Contents | `/munarium-server` (the entrypoint) and the `/mmctl` command-line client |
| Base | Distroless static, user `nonroot`, UID 65532. There is no shell, `curl` or package manager in the image |
| Requires | PostgreSQL 16 with the pgvector extension for persistent use |

Pin `1.6.0` or the digest in anything you generate. Do not write `latest` into a project. Earlier
immutable tags (`1.5.2`, `1.5.1`, `1.5.0`, `1.4.0`, `1.3.0`, `1.2.1`) remain available; their digests are in
[the publication record](../../server/CONTAINER.md#versions-and-verification).

## Ports

| Container port | Interface | Publish it? |
|---|---|---|
| 8080 | REST, `/docs` (API documentation), `/admin` (console), `/healthz`, `/readyz`, `/version`, `/openapi.json` | Yes |
| 50051 | gRPC over TLS by default | If you use gRPC |
| 9090 | Operations: `/healthz`, `/readyz`, `/metrics` (Prometheus text) | Never to the Internet |

## Throwaway instance, no database

For tests and quick trials. All data is lost when the container stops.

Follow the [container quick start](../../server/CONTAINER.md#quick-start)
to generate a local CA and start Server. Authenticate with
`Authorization: Bearer evaluation-token` and `X-Munarium-Uid: <user id>`.
The full retrieval and runbook workflow needs PostgreSQL.

## Minimal persistent Compose file

Use the [persistent Compose example](../../README.md#persistent-storage-with-postgresql)
for PostgreSQL, a project-specific CA and HTTPS on REST and direct gRPC.
Other services on the Compose network use `https://server:8080` (REST) and
`server:50051` (gRPC over TLS). Set `MUNARIUM_SOURCE_STORE=pg` explicitly
to store the document bytes in PostgreSQL.

## Volumes

| Data | Where it lives | What to persist |
|---|---|---|
| Ledger, configuration, retrieval metadata and indexes | PostgreSQL | The database volume (`pgdata` above) |
| Document bytes with `MUNARIUM_SOURCE_STORE=pg` | PostgreSQL | Nothing more. The Server container needs no volume |
| Document bytes with `MUNARIUM_SOURCE_STORE=file` | The directory named by `MUNARIUM_FILE_ROOT`, for example `/data/sources` | Mount a volume there, writable by UID 65532, and back it up with the database |
| Datastore artifacts (only when `MUNARIUM_RETRIEVAL_MODE` is not `postgres`) | `MUNARIUM_DATASTORE_LOCAL_ROOT` | A volume writable by UID 65532. See the [Datastore guide](../../server/docs/guides/datastore.md) |

`docker compose down` keeps `pgdata`. `docker compose down -v` deletes the database.

## Health checks

| Endpoint | Meaning |
|---|---|
| `GET /healthz` | The process is alive |
| `GET /readyz` | The Server can serve. It probes the store and returns 200 when ready, and 503 when not, for example while draining on shutdown |
| `GET /version` | The running version |

All three are on port 8080 and need no token. `/healthz` and `/readyz` are also on port 9090.

The image declares no `HEALTHCHECK`, and because it has no shell or `curl`, a Compose
`healthcheck` that runs a command inside the Server container will fail. Probe from outside
instead:

```console
curl --cacert munarium-tls/ca.crt -fsS https://127.0.0.1:8080/readyz
```

Wait for that to return 200 before sending requests; in an application, retry it with a short
delay at startup. In Kubernetes use HTTPS probes, as the Helm chart does: liveness on `/healthz`
and readiness on `/readyz`, both on port 8080
([deployment template](../../server/deploy/helm/munarium/templates/deployment.yaml)).

## Authentication

Every `/v1` request needs two headers:

```text
Authorization: Bearer <token>
X-Munarium-Uid: <end-user id>
```

- `MUNARIUM_AUTH_MODE=static` (the default) accepts the tokens listed in
  `MUNARIUM_STATIC_TOKENS` as comma-separated `token:tenant:role` entries, or in the file named
  by `MUNARIUM_STATIC_TOKEN_FILE`. Roles are `rw`, `ro` and `mgmt`.
- Authenticate API end users in your application and pass their ID as `X-Munarium-Uid`.
  The operator console also supports [proxy sign-on](../../server/docs/guides/console-proxy-sign-on.md).
- `MUNARIUM_TOKEN_SECRET` (at least 32 bytes) enables short-lived capability tokens, minted with
  `POST /v1/access-tokens` by a `mgmt` token. Without it, token issuance is unavailable.
- Core ledger writes also need an `Idempotency-Key` header. See [api.md](api.md).

Do not expose the Server directly to browsers or the Internet. Terminate TLS at an ingress or
gateway. Source: [server/docs/security-posture.md](../../server/docs/security-posture.md).

## Model providers

The Server makes no model call unless a provider is configured. To enable model-written answers,
supply a default key in `MUNARIUM_SECRET_ANTHROPIC`, `MUNARIUM_SECRET_OPENAI` or
`MUNARIUM_SECRET_OPENROUTER`, or apply a provider configuration that names an environment
variable or a file. For a local model, see
[the Ollama guide](../../server/docs/guides/ollama.md). Retrieval with `"complete": false` needs
no provider. Source:
[managing keys and secrets](../../server/docs/guides/managing-key-and-secrets.md).

## Adding Lens for semantic search

Optional. Lens is a second container that serves embeddings and reranking; the Server calls it
only for collections an operator has enrolled.

| Fact | Value |
|---|---|
| Image | `docker.io/iokaio/munarium-lens` |
| Tags | `1.6.0` (CPU) and `1.6.0-cuda` (Linux amd64 with a GPU; run with `--gpus all`) |
| Port | 8787 |
| Embedding dimensions | 768. Server accepts this from 1.5.2; earlier Servers refuse the binding |

Set `MUNARIUM_INFERENCE=enabled` on the Server, then apply a provider configuration that points
at the Lens service and follow the probe, bind, build and enroll steps in
[integrations.md](integrations.md#lens-an-inference-endpoint-for-embeddings-and-reranking). For
the Lens container's own settings and authentication, read the
[Lens README](https://github.com/iokaio/munarium-lens/blob/1f9e7fc2ba6c85313fc9d8b5930f02717770b468/README.md) and the
[Lens guide](../../server/docs/guides/lens.md); do not guess its environment variables. A
working Compose file with Server, Matrix and Lens is in the
[integration pilot](../lab/integration/README.md).

## Using the bundled CLI

```console
docker exec <container> /mmctl
```

prints the command list (and exits with status 2). For authenticated commands set
`MUNARIUMCTL_URL`, `MUNARIUMCTL_TOKEN` and `MUNARIUMCTL_UID`, then run, for example,
`/mmctl runbook list`. Source: [server/docs/ops/mmctl.md](../../server/docs/ops/mmctl.md).

## Verifying the image

```console
docker pull iokaio/munarium@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36
cosign verify --certificate-identity https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36
```

## Upgrades

Take a database backup before changing the image tag, together with the source and artifact
stores. Migrations 0043 to 0090 mean a database opened by 1.5 cannot be opened by 1.4, and
the additive migrations through 0103 require a pre-upgrade backup to roll back from 1.6.0 to 1.5;
rollback is by restoring the backup. Source:
[the 1.6 guide](../../server/docs/guides/server-1.6.md),
[backup and restore](../../server/docs/ops/backup-restore.md).
