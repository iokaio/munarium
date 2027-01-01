# Run the Docker image

Part of the [agent documentation](README.md). Describes the Matrix 1.6.0 checkout.

## Image

| Fact | Value | Source |
|---|---|---|
| Repository | `docker.io/iokaio/munarium-matrix` | [image release guide](../ops/image-release.md) |
| Latest published tag | `1.6.0`, published 2026-12-09 | [CONTAINER.md](../../CONTAINER.md#published-image-160) |
| Index digest | `sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907` | [CONTAINER.md](../../CONTAINER.md#published-image-160) |
| Other tags | `1.6` and `latest` (both 1.6.0), plus `sha-<full commit>` per release | [CONTAINER.md](../../CONTAINER.md#image-tags) |
| Platforms | `linux/amd64`, `linux/arm64` | `Dockerfile` |
| Base | Distroless static, user `nonroot`. No shell, no `curl`. | `Dockerfile` |
| Binaries | `/munarium-matrix` (entrypoint) and `/mxctl` | `Dockerfile` |
| Exposed ports | 8180, 9190, 50151 | `Dockerfile` |
| Licences | `/usr/share/licenses/munarium-matrix/` | `Dockerfile` |

Pin `1.6.0` or the digest in anything you build; `latest` moves. To verify the
signature, follow [Verify an image signature](../ops/image-release.md#verify-an-image-signature);
it needs cosign v3 or later. [CONTAINER.md](../../CONTAINER.md) is the page
published on Docker Hub.

## What it needs

1. **PostgreSQL**, with a login role that owns a schema named `matrix`. Matrix
   applies its own migrations into that schema at startup. The role is designed
   to have no write access to `public`. Nothing else is created for you.
2. **`MUNARIUM_MATRIX_DATABASE_URL`**. Startup fails without it.
3. **Tokens**: `MUNARIUM_MATRIX_STATIC_TOKENS`, unless authentication is
   disabled for development.
4. **Optional: a Munarium Server** to seal evidence into. Without one Matrix
   starts, manages assets and validates; an execute that must seal is refused.

## Published 1.6.0 Compose example

This standalone development example binds the ports to loopback and sets
`MUNARIUM_MATRIX_TLS=disabled` for HTTP and h2c. Replace every `change-me`
value. If host port 50151 is unavailable, set `MATRIX_GRPC_HOST_PORT` to an
unused port before starting Compose. For a TLS deployment, mount a listener
certificate and key as described in [transport security](../security/transport.md).

`compose.yaml`:

```yaml
services:
  matrix-db:
    image: postgres:16
    environment:
      POSTGRES_USER: postgres
      POSTGRES_PASSWORD: change-me-admin
      POSTGRES_DB: matrix
    volumes:
      - matrix-db:/var/lib/postgresql/data
      - ./matrix-init.sql:/docker-entrypoint-initdb.d/01-matrix.sql:ro
    healthcheck:
      test: ["CMD-SHELL", "pg_isready -U postgres -d matrix"]
      interval: 3s
      timeout: 3s
      retries: 20

  munarium-matrix:
    image: docker.io/iokaio/munarium-matrix:1.6.0@sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907
    depends_on:
      matrix-db:
        condition: service_healthy
    environment:
      MUNARIUM_MATRIX_TLS: disabled
      MUNARIUM_MATRIX_ROLE: all
      MUNARIUM_MATRIX_DATABASE_URL: postgres://matrix_owner:change-me-owner@matrix-db:5432/matrix
      MUNARIUM_MATRIX_AUTH_MODE: static
      MUNARIUM_MATRIX_STATIC_TOKENS: "change-me-rw:tenant-default:rw,change-me-mgmt:tenant-default:mgmt"
    ports:
      - "127.0.0.1:8180:8180"   # REST and /mcp
      - "127.0.0.1:${MATRIX_GRPC_HOST_PORT:-50151}:50151" # gRPC (h2c)
      - "127.0.0.1:9190:9190"   # ops: /healthz, /readyz, /metrics

volumes:
  matrix-db:
```

`matrix-init.sql`, beside it. PostgreSQL runs it only when the data volume is
empty:

```sql
-- Matrix runs as matrix_owner, which owns schema matrix and cannot write to public.
CREATE ROLE matrix_owner LOGIN PASSWORD 'change-me-owner';
CREATE SCHEMA IF NOT EXISTS matrix AUTHORIZATION matrix_owner;
REVOKE ALL ON SCHEMA public FROM PUBLIC;
REVOKE ALL ON SCHEMA public FROM matrix_owner;
GRANT USAGE ON SCHEMA public TO matrix_owner;
```

The same role and schema statements open `fixtures/t0/sql/01-roles-and-schema.sql`,
which [matrix/docker-compose.yml](../../docker-compose.yml) mounts.

Start it and check it:

```sh
docker compose up -d
curl -fsS http://127.0.0.1:8180/healthz     # {"ok":true}
curl -fsS http://127.0.0.1:8180/version     # version, role, contract_version, server_compatibility
export MUNARIUM_MATRIX_TOKEN=change-me-rw   # the rw token from MUNARIUM_MATRIX_STATIC_TOKENS
curl -fsS -H "authorization: Bearer $MUNARIUM_MATRIX_TOKEN" http://127.0.0.1:8180/v1/datasources
docker compose exec -e MUNARIUM_MATRIX_URL=http://127.0.0.1:8180 \
  -e MUNARIUM_MATRIX_TOKEN="$MUNARIUM_MATRIX_TOKEN" munarium-matrix /mxctl version
```

With no Server configured, `/version` reports `"version":"1.6.0"`,
`"contract_version":"0.1.0"` and `"server_compatibility":"unknown"`.

The previous example ran against `iokaio/munarium-matrix:1.5.3` on 2026-12-07.
The service started, migrated, and answered `/healthz`, `/readyz`, `/version`,
authenticated `GET /v1/datasources` and `GET /v1/query-documents`, MCP
`tools/list`, and `/mxctl version` inside the container. It used different host
ports with the same container ports.

## Ports

| Port | Plane | Notes |
|---|---|---|
| 8180 | REST, `/mcp`, `/openapi.json`, `/docs` | `MUNARIUM_MATRIX_HTTP_ADDR` |
| 50151 | gRPC `matrix.v1.MatrixQuery`, health and reflection | Plain h2c up to 1.5.3; terminate TLS at an ingress. From 1.6.0 TLS by default (`MUNARIUM_MATRIX_TLS`). `MUNARIUM_MATRIX_GRPC_ADDR`. |
| 9190 | Ops: `/healthz`, `/readyz`, `/metrics` (Prometheus text) | `MUNARIUM_MATRIX_OPS_ADDR` |

The ports differ from Munarium Server's 8080, 50051 and 9090 so both run on one
host. Source: [README.md](../../README.md#ports).

## Health checks

- `GET /healthz`: liveness, unauthenticated, on 8180 and 9190.
- `GET /readyz`: readiness; 503 while draining.
- The image has no shell or HTTP client, so a Compose `healthcheck` using
  `CMD-SHELL`, `curl` or `wget` inside the container cannot work. Probe from
  outside: an orchestrator HTTP probe, or the host.
- gRPC health is `grpc.health.v1.Health` on 50151.

Source: [REST reference](../api/rest.md#meta--every-role), `src/munarium-matrix-server/src/ops.rs`.

## Volumes

The container keeps no state on disk; all state is in PostgreSQL. Mount a volume
only for:

- a read-only export directory for filesystem `landing` sources, named by
  `MUNARIUM_MATRIX_FILE_ROOT` ([mode A guide](../guides/mode-a-materialize.md#materializing-a-filesystem-export));
- a read-only directory for `folder` document sources, named by
  `MUNARIUM_MATRIX_FOLDER_ROOT` (see [Mounting a local folder](#mounting-a-local-folder));
- files that `file:` secret references or `MUNARIUM_MATRIX_STATIC_TOKEN_FILE` read.

## Authentication

- Every route except the meta routes takes `authorization: Bearer <token>`.
- `MUNARIUM_MATRIX_STATIC_TOKENS` is a comma-separated list of
  `token:tenant:role`. Roles: `ro` reads, `rw` applies assets and executes,
  `mgmt` reads the journal and manages document denials.
- `MUNARIUM_MATRIX_AUTH_MODE=disabled` makes every caller `rw` and `mgmt` on
  `tenant-default`. Development only.
- The tokens `mxdev` and `mxmgmt` in [matrix/docker-compose.yml](../../docker-compose.yml) are
  development values. Do not reuse them.

Source: `src/munarium-matrix-server/src/config.rs`, [REST reference](../api/rest.md#shape).

## Environment variables

All configuration is environment variables prefixed `MUNARIUM_MATRIX_`. A blank
value counts as unset. A bad value stops startup with exit code 2 before any
port is bound. Defaults are from `src/munarium-matrix-server/src/config.rs`.

| Variable | Default | Meaning |
|---|---|---|
| `MUNARIUM_MATRIX_ROLE` | `all` | `control`, `query`, `sync`, `reconcile` or `all`. |
| `MUNARIUM_MATRIX_DATABASE_URL` | none; required | PostgreSQL URL for the role that owns schema `matrix`. |
| `MUNARIUM_MATRIX_DB_MAX_CONNS` | `10` | Pool size per process. Minimum 2 for `sync`, 3 for `all`. |
| `MUNARIUM_MATRIX_HTTP_ADDR` | `0.0.0.0:8180` | REST listener. |
| `MUNARIUM_MATRIX_OPS_ADDR` | `0.0.0.0:9190` | Ops listener. |
| `MUNARIUM_MATRIX_GRPC_ADDR` | `0.0.0.0:50151` | gRPC listener; `disabled` turns it off. |
| `MUNARIUM_MATRIX_TLS` | `enabled` (from 1.6.0) | REST and gRPC serve TLS. `disabled` is the explicit plaintext opt-out. 1.5.x images ignore it and serve plain HTTP. See [transport security](../security/transport.md). |
| `MUNARIUM_MATRIX_TLS_CERT_FILE`, `MUNARIUM_MATRIX_TLS_KEY_FILE` | none | PEM certificate chain and key; required from 1.6.0 while TLS is enabled. |
| `MUNARIUM_MATRIX_OUTBOUND_TLS` | `required` (from 1.6.0) | `MUNARIUM_MATRIX_SERVER_URL` and the issuer must be `https://`; `optional` accepts `http://`. |
| `MUNARIUM_MATRIX_CA_BUNDLE_FILE` | none | Extra PEM trust anchors for those calls. |
| `MUNARIUM_MATRIX_AUTH_MODE` | `static` | `static` or `disabled`. |
| `MUNARIUM_MATRIX_STATIC_TOKENS` | none; required for `static` | `token:tenant:role,...` with role `rw`, `ro` or `mgmt`. |
| `MUNARIUM_MATRIX_STATIC_TOKEN_FILE` | none | A file holding the same list; read when `STATIC_TOKENS` is unset. |
| `MUNARIUM_MATRIX_SERVER_URL` | none | Munarium Server base URL. Unset: the version check is skipped and sealing is unavailable. |
| `MUNARIUM_MATRIX_SERVER_TOKEN_REF` | none | A reference to the Server token, resolved at call time. |
| `MUNARIUM_MATRIX_TARGET_SERVER_VERSION` | `1.6.0` | The Server version this build targets. A different major stops startup. |
| `MUNARIUM_MATRIX_SECRET_<NAME>` | none | The value a bare credential reference resolves to: `credentialRef: matrix-crm` reads `MUNARIUM_MATRIX_SECRET_MATRIX_CRM`. |
| `MUNARIUM_MATRIX_FILE_ROOT` | none | Root mount for filesystem `landing` manifests and export files. |
| `MUNARIUM_MATRIX_FOLDER_ROOT` | none | Absolute path of the allowlisted base directory for `folder` document sources. Each source names a directory relative to it. Added in 1.5.2. |
| `MUNARIUM_MATRIX_DYNAMODB_LOCAL` | none | Set to `1` to allow a DataSource to use DynamoDB Local through `connection.emulatorEndpoint`. Development only. Added in 1.5.2. |
| `MUNARIUM_MATRIX_MAX_CONCURRENCY` | `64` | Per-role concurrency ceiling. |
| `MUNARIUM_MATRIX_EGRESS_DEFAULT_DENY` | `true` | DataSource egress is denied unless allowed; only the literal `false` turns it off. |
| `MUNARIUM_MATRIX_PROMOTION_MIN_IDENTITY_PRECISION` | `0.95` | Mode C promotion gate. |
| `MUNARIUM_MATRIX_PROMOTION_MIN_VALUE_CONFORMANCE` | `0.99` | Mode C promotion gate. |
| `MUNARIUM_MATRIX_LOG` | `info` | Log filter. Read in `src/munarium-matrix-server/src/lib.rs`. |
| `MUNARIUM_MATRIX_LOG_FORMAT` | `json` in images | Alias for `MUNARIUM_LOG_FORMAT`. Use `text`, `plain` or `json`. |
| `MUNARIUM_MATRIX_INSTANCE_ID` | random `matrix-<uuid>` | Instance name in logs. |

Secret references take three forms: `env:NAME` reads an environment variable,
`file:PATH` reads a file, and a bare name reads `MUNARIUM_MATRIX_SECRET_<NAME>`
with the name upper-cased and hyphens turned into underscores. Connector-specific
variables and required egress hosts are in each
[adapter page](../adapters/build-matrix.md).

## Adding a Munarium Server

To seal evidence, point Matrix at a Server and give it a Server token scoped to
the same tenant Matrix's callers use:

```yaml
    environment:
      MUNARIUM_MATRIX_SERVER_URL: https://munarium-server:8080
      MUNARIUM_MATRIX_SERVER_TOKEN_REF: env:MATRIX_SEAL_TOKEN
      MATRIX_SEAL_TOKEN: change-me-server-rw-token
```

Matrix 1.6.0 targets Server 1.6.0 by default and reports `exact` for a
Server 1.6.x peer.
[matrix/docker-compose.yml](../../docker-compose.yml) shows a complete pairing under its
`server` and `server-source` profiles. See [integration](integration.md).

## Mounting a local folder

Added in 1.5.2. To sync documents from a directory, mount it read-only and name
the mount as the folder root:

```yaml
    environment:
      MUNARIUM_MATRIX_FOLDER_ROOT: /folder-root
    volumes:
      - /srv/matrix-files:/folder-root:ro
```

Then apply a `DocumentSource` with `spec.connector: folder` whose
`spec.connection.settings.path` is a directory relative to that root. Things to
get right in code you build:

- The image's `nonroot` user must be able to read the directory and its files.
- Mount only material the source is authorized to read. The connector does not
  read file ACLs; one Server class applies to every eligible file.
- A folder sync uploads into a Munarium Server, so it needs the Server pairing
  below and a Server ingest target in the asset.
- A deleted file becomes a pending denial that an operator applies in the
  Server. Matrix does not delete the Server copy.
- Keep cloud-synced files available offline.

A complete runnable example, with Matrix, a Server, a Compose file and a script
that syncs and retrieves one fictional report, is in
[`fixtures/local-folder/`](../../fixtures/local-folder/README.md). It was not
re-run for this page. Every asset field and limit is in
[Local folder document source](../adapters/local-folder.md).

## Other ways to run it

- **Split roles**: one container per role with the same image and database; see
  the `roles` profile in `docker-compose.yml`.
- **Kubernetes**: the [Helm chart](../../deploy/helm/munarium-matrix/README.md).
  It does not create the database, role or schema.
- **From source**: `docker compose up -d --build` in `matrix/` builds the image
  and adds fixture databases ([README.md](../../README.md#quickstart)).
