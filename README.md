# Munarium

**Governed memory and traceable evidence for AI applications.** Munarium stores
claims with their history, controls access to source material, and returns evidence
that applications can show alongside an answer.

Two components live in this repository, both under the Apache License 2.0. Munarium
Matrix is developed and released independently from its
[standalone repository](https://github.com/iokaio/munarium-matrix).

| | What it is | Start here |
|---|---|---|
| **[server/](server/)** | The governed-memory service: an append-only fact ledger with governance in the write path, hybrid retrieval carrying a provenance envelope on every answer, declarative runbooks, and bring-your-own-key model providers. REST and gRPC, both speaking the Munarium Memory Protocol. | [server/README.md](server/README.md) |
| **[clients/](clients/)** | The official Server client libraries — Rust, Python, .NET and Java — proven against the Server by the same conformance scenarios. | [clients/README.md](clients/README.md) |

The Server depends on Matrix only through the versioned wire contract and its consumer
pin, never through a crate or path dependency, and builds and tests from a clean clone
of this repository alone. Changes to Matrix are made, reviewed and released in its own
repository; this repository then moves its contract pin.

Use **Server** for document search, grounded chat and a governed fact ledger. Add
**Matrix** when answers also need records from PostgreSQL, MySQL, SQL Server or
immutable file exports. The separate [Munarium Demo](https://github.com/iokaio/munarium-demo)
provides six working applications and bundled datasets for evaluation.

Server **1.5.2** and its client libraries **1.5.2** are published; see the [1.5 release and upgrade guide](server/docs/guides/server-1.5.md).
Inference is opt-in and defaults to disabled; Server works without Lens.
Matrix **1.5.2** is published
separately as `docker.io/iokaio/munarium-matrix:1.5.2`, `:1.5` and `:latest` for
AMD64 and ARM64. The signed image index digest is
`sha256:ca2ef662b4070eb619fe64497c90eda0d90baf23c86339f252eabc071b0cc4b0`.

**Published versions:** Server **1.5.2** and all four Server client libraries
**1.5.2**. Matrix 1.5.2 and its 1.5.2 clients are released from
[iokaio/munarium-matrix](https://github.com/iokaio/munarium-matrix).
Server 1.2 adds configurable collection vocabularies, checked
narrative answers and the [complete API on REST/gRPC](clients/docs/guides/server-1.2.md).
Server 1.3 adds durable command recovery, governance profiles, usage and monetary
accounting, source retention, and provider controls. Read the detailed
[Server 1.3.0 release notes](server/docs/guides/release-notes-1.3.0.md) for all
42 PRs since 1.2.1, compatibility changes and upgrade guidance.
Server **1.5.2** is published on Docker Hub. Client **1.5.2** packages are
published on [NuGet (.NET)](https://www.nuget.org/packages/Ioka.Munarium.Client/1.5.2),
[Maven Central (Java)](https://central.sonatype.com/artifact/io.ioka.munarium/munarium-client/1.5.2),
[PyPI (Python)](https://pypi.org/project/munarium-client/1.5.2/), and
[crates.io (Rust)](https://crates.io/crates/munarium-client/1.5.2). See the
[publication record](server/CONTAINER.md#versions-and-verification) and
[client installation guide](clients/README.md#installation-and-publication).

Server **1.5.0** adds opt-in semantic indexing and reranking through a self-hosted
inference endpoint, an opt-in MCP endpoint, scale-out build jobs, format-specific
citation locators and revocable console sessions. Server **1.4.0** added Haiku 5.5
compatibility and experimental Governance Platform support; see the
[1.4 release and upgrade guide](server/docs/guides/server-1.4.md).

## Semantic search with Lens

For questions that use different words from the source material, add
[Munarium Lens](https://github.com/iokaio/munarium-lens), the recommended
self-hosted embedding and reranking companion. Server combines its semantic matches with
lexical search, then can rerank the candidates so useful evidence is more
likely to reach the top results. The [Lens guide](server/docs/guides/lens.md)
includes [scenarios](server/docs/guides/lens.md#when-it-helps) and a
[deployment decision checklist](server/docs/guides/lens.md#is-lens-right-for-my-deployment);
inference is opt-in and Lens production qualification is pending.

## Documentation

**[docs/README.md](docs/README.md)** is the index of all documentation in this repository:
getting started, guides, concepts, reference, operations, security, release, design and
history, with a reading path for evaluators, operators, developers, security reviewers and
release reviewers. [docs/HISTORY.md](docs/HISTORY.md) records the releases and significant
efforts so far.

**AI agents:** read [docs/ai/README.md](docs/ai/README.md) (also reachable from
[llms.txt](llms.txt)). It describes how Munarium works, why it exists, and how to use the
Docker image and client libraries in code you are asked to build.

## Guides

- **[Getting started](server/docs/guides/getting-started.md)** — deploy the published
  image, write through the API, and build your first searchable corpus with a shape and runbook.
- **[Creating a lab](server/docs/guides/creating-a-lab.md)** — design experiments, build
  answer keys, and improve shapes and runbooks for your corpora and application use cases.
  This tutorial focuses on approach and technique without code examples.
- **[Build your own AI memory governance lab](docs/lab/README.md)** — the runnable companion:
  a disposable Server, a corpus slice, a shape and runbook, a grader script with an answer key,
  and the ledger's handling of a contradiction, in a worked example that runs in fifteen minutes.
- **[Matrix, Server and Lens pilot](docs/lab/integration/README.md)** — materialize fictional
  source records, compare retrieval paths and inspect the pilot's limitations.
- **[Managing keys and secrets](server/docs/guides/managing-key-and-secrets.md)** — configure
  AI providers, Docker secrets and PostgreSQL access; verify, rotate and revoke credentials.
- **[Local Ollama](server/docs/guides/ollama.md)** — run a small local model in Docker
  Desktop and use Server 1.1 chat and embedding APIs without a cloud provider key.
- **[Semantic search with Lens](server/docs/guides/lens.md)** — evaluate, deploy and
  enroll the semantic search and reranking companion.
- **[Datastore](server/docs/guides/datastore.md)** — configure derived search artifacts,
  build and verify indexes, roll out Datastore retrieval, and roll back to PostgreSQL.
- **[Measuring performance](server/docs/guides/measuring-performance.md)** — measure
  ingestion, indexing, retrieval and AI queries; identify bottlenecks and scale from evidence.

## Run with Docker

The examples below use the published **1.5.2** image. For local development,
see the [source build instructions](server/CONTAINER.md#building-from-source).

The public [iokaio/munarium image on Docker Hub](https://hub.docker.com/r/iokaio/munarium)
contains **Munarium Server and the `/mmctl` client**. It supports `linux/amd64` and
`linux/arm64`; Docker selects the platform automatically. On Windows, use Docker Desktop
in Linux container mode. Matrix is deployed separately; see the
[Matrix setup guide](https://github.com/iokaio/munarium-matrix#run-it).

```console
docker pull iokaio/munarium:1.5.2
```

`1.5.2` is immutable; `1.5` and `latest` can advance. Pin the verified digest
for reproducible deployments.

The image includes license notices, SBOM and build provenance attestations.
See the [publication and verification record](server/CONTAINER.md#versions-and-verification)
for image digests and public signing instructions. There is no trial key or time limit.

### Quick evaluation in memory

Run this single-line command in PowerShell or a Unix shell:

```console
docker run --rm --name munarium-evaluation -p 127.0.0.1:8080:8080 -p 127.0.0.1:50051:50051 -e MUNARIUM_STORE=memory -e MUNARIUM_SOURCE_STORE=mem -e MUNARIUM_AUTH_MODE=static -e MUNARIUM_STATIC_TOKENS=evaluation-token:evaluation:rw iokaio/munarium:1.5.2
```

Open `http://localhost:8080/admin` for the dashboard or `http://localhost:8080/docs` for
the API documentation. `/healthz` checks liveness; `/readyz` checks readiness. REST uses
port **8080**, gRPC uses **50051**, and the internal operations/metrics listener uses
**9090**. The examples publish only the first two, on loopback.

Authenticated `/v1` requests require `Authorization: Bearer evaluation-token` and
`X-Munarium-Uid: evaluator`. The example token is for local evaluation only. Stopping
this container loses its in-memory data; persistent storage and the full retrieval/runbook
workflow use PostgreSQL.

### Persistent storage with PostgreSQL

Munarium separates the ledger from raw document storage:

| Setting | What it controls |
|---|---|
| `MUNARIUM_STORE=postgres` | Persists the ledger, configuration and retrieval metadata in PostgreSQL. `memory` is temporary, per-process storage. |
| `MUNARIUM_DATABASE_URL` | Connection URI for an existing PostgreSQL database, such as `postgres://user:password@host:5432/munarium`. Required with `postgres`. |
| `MUNARIUM_SOURCE_STORE=pg` | Stores ingested document bytes in that same database. Set this explicitly for an all-PostgreSQL deployment; the default with the PostgreSQL ledger is Azure Blob (`az`). |
| `MUNARIUM_RETRIEVAL_MODE=postgres` | Uses PostgreSQL retrieval, the default. The optional derived-index datastore has additional configuration described below. |

For a persistent local installation, create an empty directory with these two files.
No source checkout or compilation is required. In `.env`, fill in three different random
values. Use a long alphanumeric database password so it can be embedded in the connection
URI without percent-encoding; the capability signing secret must be at least 32 bytes.
Keep this file private and outside version control.

```dotenv
POSTGRES_PASSWORD=
MUNARIUM_API_TOKEN=
MUNARIUM_TOKEN_SECRET=
```

Save the following as `compose.yaml`. PostgreSQL 16 and pgvector are supplied by the
database image. The database is reachable only on the Compose network, and its data lives
in a named Docker volume.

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
    image: iokaio/munarium:1.5.2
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

Start it from that directory:

```console
docker compose pull
docker compose up -d
docker compose ps
docker compose logs server
```

The Server applies its embedded database migrations at startup, including enabling the
`vector` extension. Wait for `http://localhost:8080/readyz` to return HTTP 200 before
sending requests. Use your `MUNARIUM_API_TOKEN` as the bearer token and provide an
`X-Munarium-Uid` identifying the caller. Static token registrations have the form
`token:tenant:role`; the example grants read/write access to tenant `local`. The signing
secret enables capability tokens; it is separate from the API bearer token.

`docker compose down` removes the containers while retaining `pgdata`; running
`docker compose up -d` again reuses the database. **`docker compose down -v` also deletes
the database volume.** Keep backups independently of that volume; see
[backup and restore](server/docs/ops/backup-restore.md). With these settings, the Server
needs no data volume of its own. Changing `POSTGRES_PASSWORD` in `.env` does not change
the password in an already initialized PostgreSQL volume; update the database role and
connection settings together.

### Connect to an existing PostgreSQL server

Use PostgreSQL 16 with pgvector installed and an existing database. Set
`MUNARIUM_DATABASE_URL` on the Server to its connection URI, keep
`MUNARIUM_STORE=postgres`, and select a document store explicitly. The connecting role
must be able to apply schema migrations; arrange for `CREATE EXTENSION vector` through
the database administrator if the application role cannot enable it.

In the Compose example, remove the `postgres` service, the Server's `depends_on` block,
and the `pgdata` volume declaration when using an external database. Replace the Server's
connection setting with:

```yaml
      MUNARIUM_DATABASE_URL: ${MUNARIUM_DATABASE_URL:?Set MUNARIUM_DATABASE_URL in .env}
```

Add the full URI to `.env`. A PostgreSQL service on the Windows host can be reached from
Docker Desktop using [`host.docker.internal`](https://docs.docker.com/desktop/features/networking/networking-how-tos/#connect-a-container-to-a-service-on-the-host), for example
`postgres://user:password@host.docker.internal:5432/munarium`. `localhost` inside the Server
container refers to that container. The database must accept connections from Docker's
network. Percent-encode reserved characters in URI usernames/passwords. For remote
databases, configure TLS according to the database provider, including certificate
validation (for example, `sslmode=verify-full` with the appropriate trusted CA).

For production, supply credentials through your deployment platform's secret facilities,
pin tested image digests, retain database backups, and terminate TLS at your ingress.
The loopback bindings above are intended for local use.

### Other document stores and derived indexes

Keep `MUNARIUM_STORE=postgres` for the persistent ledger while choosing where document
bytes live with `MUNARIUM_SOURCE_STORE`:

| Value | Storage and required configuration |
|---|---|
| `pg` | The same PostgreSQL database; useful for a self-contained deployment. |
| `file` | A persistent directory specified by `MUNARIUM_FILE_ROOT`, such as `/data/sources`. Mount storage there and grant the container's nonroot UID **65532** write access. Back up this directory as well as PostgreSQL. |
| `az` | Azure Blob Storage; requires `MUNARIUM_AZURE_STORAGE_ACCOUNT` and an identity or configured SAS credential. |
| `s3` | S3 or a compatible service; requires `MUNARIUM_S3_BUCKET`, region/endpoint settings and credentials. |
| `gcs` | Google Cloud Storage; requires `MUNARIUM_GCS_BUCKET` and credentials. |
| `mem` | Temporary document bytes, lost on restart; unsuitable for persistent documents. |

See the [source-store guide](server/docs/guides/source-stores.md) for authentication,
bucket/container settings and local filesystem configuration. Changing the storage
environment variable does not migrate existing documents between backends.

The optional **derived-index datastore** is separate from both the ledger and the document
store. Leave `MUNARIUM_RETRIEVAL_MODE=postgres` for the setup above. Other retrieval modes
require PostgreSQL plus a writable `MUNARIUM_DATASTORE_LOCAL_ROOT`, artifact storage and
index build/rollout configuration. Persist any local artifact storage and make mounted
directories writable by UID 65532. See the
[configuration reference](server/README.md#configuration-env-vars) and
[Server documentation](server/docs/README.md) before enabling those modes.

For more container details, see [server/CONTAINER.md](server/CONTAINER.md). To build from
source instead, run `cd server` followed by `docker compose up --build` using the repository's
development Compose file.

## The invariants

Enforced by the conformance suites, which are the executable specification and the record worth
reading:

- the ledger is **append-only with supersession** — a correction is a new row, never an update;
- governance is a property of the **command path**, so a blocked claim is recorded `disputed`
  rather than dropped;
- one `as_of_seq` pin bounds facts, anchors, promises, counters and entities **together**, and
  digests rebuild deterministically under a pin;
- every retrieval answer carries a **provenance envelope**;
- Matrix **refuses rather than assumes**: an adapter declares what it can do, and a combination it
  cannot serve is a typed refusal, never a best-effort answer.

## About this repository

The first public release was 1.0.0. This repository contains the implementations,
conformance suites, API documentation and deployment assets. The private research
and operational history preceding that release is excluded.

**The 1.x compatibility policy** covers additive-only migrations, a stable wire contract under the N/N−1
policy, and a stable `MUNARIUM_*` configuration contract. Matrix maintains its adapter compatibility
policy in its [standalone repository](https://github.com/iokaio/munarium-matrix). Commercial support is separate; the open-source license
does not provide a support service. Current limitations and release changes are in
[server/CHANGELOG.md](server/CHANGELOG.md), [clients/CHANGELOG.md](clients/CHANGELOG.md), and the
[Matrix changelog](https://github.com/iokaio/munarium-matrix/blob/67074b7692ed0e80553aba2c735a378932966a95/CHANGELOG.md).

## Licensing

Apache-2.0 throughout ([LICENSE](LICENSE), [NOTICE](NOTICE)). The names are not part of that grant:
[TRADEMARK.md](TRADEMARK.md) says what you may do without asking, which is most things.

**Munarium Enterprise** is a separate, proprietary distribution built from this software —
certified builds, supported deployment architectures, upgrade tooling, long-term support, and the
evidence adapters for Databricks, BigQuery, Snowflake, Cube and dbt. It is not open source and
nothing here grants any right to it. See [SUPPORT.md](SUPPORT.md).

## Contributing, support, security

Join the [Ioka Discord server](https://discord.gg/YdDsb8Eeb) to ask questions,
share what you're building with Munarium, and connect with the community.

Signed-off pull requests, no CLA ([CONTRIBUTING.md](CONTRIBUTING.md)). Questions go to Discussions,
defects to Issues, and suspected vulnerabilities to the private channel [SECURITY.md](SECURITY.md)
names — never a public issue. What is and is not supported: [SUPPORT.md](SUPPORT.md). Conduct:
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
