# Running the Docker image in another project

Part of the [agent documentation](README.md). Describes published Server 1.5.3. The authoritative
sources are [server/CONTAINER.md](../../server/CONTAINER.md), the root
[README.md](../../README.md#run-with-docker) and [server/Dockerfile](../../server/Dockerfile).

## The image

| Fact | Value |
|---|---|
| Image | `docker.io/iokaio/munarium` |
| Tags | `1.5.3` is immutable. `1.5` and `latest` can advance to later releases |
| Digest of 1.5.3 | `sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb` (OCI index) |
| Platforms | `linux/amd64`, `linux/arm64`. On Windows use Docker Desktop in Linux container mode |
| Contents | `/munarium-server` (the entrypoint) and the `/mmctl` command-line client |
| Base | Distroless static, user `nonroot`, UID 65532. There is no shell, `curl` or package manager in the image |
| Requires | PostgreSQL 16 with the pgvector extension for persistent use |

Pin `1.5.3` or the digest in anything you generate. Do not write `latest` into a project. Earlier
immutable tags (`1.5.2`, `1.5.1`, `1.5.0`, `1.4.0`, `1.3.0`, `1.2.1`) remain available; their digests are in
[the publication record](../../server/CONTAINER.md#versions-and-verification).

## Ports

| Container port | Interface | Publish it? |
|---|---|---|
| 8080 | REST, `/docs` (API documentation), `/admin` (console), `/healthz`, `/readyz`, `/version`, `/openapi.json` | Yes |
| 50051 | gRPC, plaintext in the default profile | If you use gRPC. Put a TLS proxy in front for remote clients |
| 9090 | Operations: `/healthz`, `/readyz`, `/metrics` (Prometheus text) | Never to the Internet |

## Throwaway instance, no database

For tests and quick trials. All data is lost when the container stops.

```console
docker run --rm --name munarium-evaluation -p 127.0.0.1:8080:8080 -p 127.0.0.1:50051:50051 -e MUNARIUM_STORE=memory -e MUNARIUM_SOURCE_STORE=mem -e MUNARIUM_AUTH_MODE=static -e MUNARIUM_STATIC_TOKENS=evaluation-token:evaluation:rw iokaio/munarium:1.5.3
```

Requests then use `Authorization: Bearer evaluation-token` and `X-Munarium-Uid: <any user id>`.
The in-memory store does not support the full retrieval and runbook workflow; use PostgreSQL for
that.

## Minimal persistent Compose file

Put these two files in the project. This is the Compose file from the root README, unchanged in
substance.

`.env` (keep it out of version control; use three different random values, a long alphanumeric
database password, and a signing secret of at least 32 bytes):

```dotenv
POSTGRES_PASSWORD=
MUNARIUM_API_TOKEN=
MUNARIUM_TOKEN_SECRET=
```

`compose.yaml`:

```yaml
services:
  postgres:
    image: pgvector/pgvector:pg16
    restart: unless-stopped
    environment:
      POSTGRES_USER: munarium
      POSTGRES_PASSWORD: ${POSTGRES_PASSWORD:?Set POSTGRES_PASSWORD in .env}
      POSTGRES_DB: munarium
    volumes:
      - pgdata:/var/lib/postgresql/data
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U munarium -d munarium"]
      interval: 3s
      timeout: 3s
      retries: 20

  server:
    image: iokaio/munarium:1.5.3
    restart: unless-stopped
    depends_on:
      postgres:
        condition: service_healthy
    environment:
      MUNARIUM_STORE: postgres
      MUNARIUM_DATABASE_URL: "postgres://munarium:${POSTGRES_PASSWORD:?Set POSTGRES_PASSWORD in .env}@postgres:5432/munarium"
      MUNARIUM_SOURCE_STORE: pg
      MUNARIUM_RETRIEVAL_MODE: postgres
      MUNARIUM_AUTH_MODE: static
      MUNARIUM_STATIC_TOKENS: "${MUNARIUM_API_TOKEN:?Set MUNARIUM_API_TOKEN in .env}:local:rw"
      MUNARIUM_TOKEN_SECRET: ${MUNARIUM_TOKEN_SECRET:?Set MUNARIUM_TOKEN_SECRET in .env}
    ports:
      - "127.0.0.1:8080:8080"
      - "127.0.0.1:50051:50051"

volumes:
  pgdata:
```

```console
docker compose pull
docker compose up -d
docker compose logs server
```

What this gives you:

- The Server applies its database migrations at startup and enables the `vector` extension.
- The static token registration has the form `token:tenant:role`. Here the API token grants
  read and write access to the tenant `local`.
- Other services on the same Compose network reach the Server at `http://server:8080` (REST) and
  `server:50051` (gRPC).
- Set `MUNARIUM_SOURCE_STORE: pg` explicitly. With the PostgreSQL store the default document
  store is Azure Blob (`az`), which fails at startup without an Azure storage account.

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
curl -fsS http://127.0.0.1:8080/readyz
```

Wait for that to return 200 before sending requests; in an application, retry it with a short
delay at startup. In Kubernetes use HTTP probes, as the Helm chart does: liveness on `/healthz`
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
- The Server does not authenticate end users and does not implement OIDC. Put your own
  authentication in front of it and pass the authenticated user's id as `X-Munarium-Uid`.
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
| Tags | `1.5.3` (CPU) and `1.5.3-cuda` (Linux amd64 with a GPU; run with `--gpus all`) |
| Port | 8787 |
| Embedding dimensions | 768. Server accepts this from 1.5.2; earlier Servers refuse the binding |

Set `MUNARIUM_INFERENCE=enabled` on the Server, then apply a provider configuration that points
at the Lens service and follow the probe, bind, build and enroll steps in
[integrations.md](integrations.md#lens-an-inference-endpoint-for-embeddings-and-reranking). For
the Lens container's own settings and authentication, read the
[Lens README](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/README.md) and the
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
docker pull iokaio/munarium@sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb
cosign verify --certificate-identity https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb
```

## Upgrades

Take a database backup before changing the image tag, together with the source and artifact
stores. Migrations 0043 to 0090 mean a database opened by 1.5 cannot be opened by 1.4, and
migration 0092 means one opened by 1.5.3 cannot be rolled back to 1.5.2 by changing the tag;
rollback is by restoring the backup. Source:
[the 1.5 guide](../../server/docs/guides/server-1.5.md),
[backup and restore](../../server/docs/ops/backup-restore.md).
