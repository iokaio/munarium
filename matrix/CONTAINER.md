<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- Docker Hub short description (at most 100 characters):
Read-only structured evidence for Munarium Server: governed sources as cited, dated documents.
-->
# Munarium Matrix container

`docker.io/iokaio/munarium-matrix` is the image of **Munarium Matrix**, the
read-only structured-evidence service for
[Munarium Server](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/README.md). The
current release is **1.6.0**, published on 2026-12-09 UTC. See [matrix/](https://github.com/iokaio/munarium/tree/main/matrix) for current source, contract and documentation.
Docker Hub needs absolute links. Matrix and Lens guides below use the consolidated
snapshot. The [publication record](#published-image-160) identifies the exact image source.

- [Changes in 1.6.0](#changes-in-160)
- [What Matrix is](#what-matrix-is)
- [New in 1.5.3](#new-in-153)
- [New in 1.5.2](#new-in-152)
- [How Matrix maximizes Munarium Server](#how-matrix-maximizes-munarium-server)
- [Image tags](#image-tags)
- [Quick start](#quick-start)
- [Required configuration](#required-configuration)
- [Ports, roles and the image](#ports-roles-and-the-image)
- [Verify the signature](#verify-the-signature)
- [Published image: 1.6.0](#published-image-160)
- [Published image: 1.5.3](#published-image-153)
- [Published image: 1.5.2](#published-image-152)
- [Client packages](#client-packages)
- [Pair it with Lens](#pair-it-with-lens)
- [Documentation](#documentation)
- [License](#license)

## Changes in 1.6.0

Matrix 1.6.0 serves HTTPS by default. Provide a certificate and key, or
explicitly opt out for a plaintext development deployment. Matrix 1.6.0
removes its built-in console. Use Server's `/admin` or `mxctl` for direct
Matrix operation. [Server operator guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/console.md#matrix)

## What Matrix is

Matrix connects the systems and files an organization already has to Munarium
Server, which stays the governance authority. It is a separately deployed Rust
service with three modes:

| Mode | What it does |
|---|---|
| **A, materialize** | Uploads rendered record documents and synced files to Server. Record sync seals count and coverage evidence; document sync reports journal counters. |
| **B, query** | Runs a pre-declared, parameter-bound query and seals the exact typed result as evidence that an answer can cite. A query document renders those results as one dated Markdown document per time slice. |
| **C, reconcile** | Compares source values with document-derived claims. It files findings in shadow, and writes claims only after a recorded promotion decision. Rollback is supersession, never deletion. |

Matrix is read-only. It never issues DDL or DML against a source, never talks to
a model provider and never writes a Server table. It refuses what it cannot do
with a typed error, such as `adapter_not_available`, instead of guessing.

Sources in this image:

- **Structured:** landing exports (CSV or JSONL with a manifest), PostgreSQL,
  MySQL, SQL Server, Azure Cosmos DB for NoSQL and DynamoDB. Reviewed queries
  run as SQL, Cosmos SQL or DynamoDB PartiQL.
- **Document connectors registered:** a local or mounted folder, Dropbox,
  Confluence Cloud, Azure Blob Storage, Amazon S3 and Google Cloud Storage.
- **Not available:** Box, Google Drive, SharePoint and OneDrive ship as
  libraries but are not registered, so the service refuses them with
  `adapter_not_available`. Databricks, BigQuery, Snowflake, Cube and dbt belong
  to Munarium Matrix Enterprise, a separate proprietary product, and are refused
  the same way.

Live-vendor validation of the cloud document connectors, and live Cosmos DB and
DynamoDB testing, are still pending. See the
[adapter support matrix](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/adapters/build-matrix.md).

## New in 1.5.3

1.5.3 changes one behavior. When two or more permitted authorization classes
share the highest access level, 1.5.2 read under the first one declared. 1.5.3
refuses the request with `class_selection_ambiguous` before it connects, and
refuses contract and view verification the same way. A single highest class is
chosen as before. See
[how a class is chosen](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/guides/mode-b-query.md#how-a-class-is-chosen).

Explicit class selection is not available yet. Before upgrading, give a
source's classes distinct access levels, or declare them on separate
DataSources. 1.5.3 adds no migration, and the asset grammar, the REST and gRPC
shapes and the wire contract are unchanged.

## New in 1.5.2

- **Local folder source.** The `folder` connector syncs documents from a
  directory mounted read-only under `MUNARIUM_MATRIX_FOLDER_ROOT`. Reads are
  confined to that root, a file's version is the SHA-256 of its bytes, and a
  deletion is inferred only after a complete scan and left for an operator to
  apply. See the [folder source](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/adapters/local-folder.md).
- **Point-in-time query documents.** A `QueryDocument` runs reviewed contracts
  for a declared date and publishes one immutable Markdown document per slice,
  with sealed evidence for each section. Sections can use multi-table SQL,
  DynamoDB PartiQL or Cosmos SQL. See
  [query documents](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/guides/query-documents.md).
- **Per-class source credentials.** An authorization class can name its own
  credential. Matrix selects the class before it connects, and queries, sync and
  reconcile read the source with that class's credential. A class or credential
  that cannot be used is refused.
- **Past-slice statement guard.** A slice for an earlier date runs only when the
  contract declares preserved history and bounds every source table by the
  slice date, in the reviewed and the compiled statement. Such a statement must
  stay inside an allowlisted grammar; comments are refused. See
  [historical slices](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/guides/query-documents.md#historical-slices).

Before upgrading from 1.5.1 or 1.5.0, drain queued sync jobs: jobs queued by
those versions are refused after the upgrade and must be submitted again.
Migrations are additive. The
[release notes](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/CHANGELOG.md)
list the changes in 1.5.2 and 1.5.3.

## How Matrix maximizes Munarium Server

Server answers from governed collections and keeps history. Matrix is how your
sources get there as **materialized, citable, reproducible evidence** instead of
live, ad hoc reads:

- **Reproducible.** Identical input produces identical documents. An unchanged
  source uploads nothing.
- **Citable.** An answer names its source paths, content hashes and index
  version. Matrix evidence is cited by an evidence id with a
  `logical_result_hash` (same answer?) and an `artifact_hash` (same bytes?).
- **Point in time.** A query document captures what reviewed queries returned
  for a date, at a path later slices never change. A capture for the current
  UTC date needs nothing more. A capture for a past date needs a source that
  keeps history and a contract that declares it; Matrix checks the statement's
  shape, not the source's retention. Record documents still update in place,
  and Server's immutable index versions, effective-dated publications
  (`effective_on`), ledger `as_of_seq` reads and sealed evidence keep their
  history.
- **Governed.** Each source declares authorization classes with an access level
  and compartments, and a class can read the source with its own credential. A
  source that cannot be classified is refused. Matrix preserves classification
  and provenance, not each source's per-document ACL.
- **Better retrieval with Lens.** Once Matrix documents are in Server,
  [Munarium Lens](#pair-it-with-lens) embeddings and reranking improve search
  over them.

The guide
[Getting the most from Munarium Server with Matrix](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/guides/maximizing-munarium.md)
has thirteen use cases, a step-by-step how-to, five diagrams, advice on what to
capture and the limitations. The use cases include month-end snapshots from
reviewed SQL over PostgreSQL, dated captures from DynamoDB and Cosmos DB, one
database read under separate class credentials, and a team folder on a mounted
drive. The repository README's
[Why Matrix](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/README.md#why-matrix)
and [Use cases](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/README.md#use-cases)
sections summarize them.

## Image tags

| Tag | Meaning |
|---|---|
| `1.6.0` | The current release. Prefer its digest in production. |
| `1.6` | The newest 1.6.x patch release, now `1.6.0`. |
| `latest` | The newest release, now `1.6.0`. |
| `1.5.3`, `1.5.2` | Earlier releases. |
| `sha-<full-revision>` | The image built from that source revision. |

Each tag is a multi-architecture index for `linux/amd64` and `linux/arm64`. The
image is a static binary on a distroless `nonroot` base. Matrix 1.6.0 targets
Munarium Server 1.6.0 by default and reports `exact` for a Server 1.6.x peer.
The wire contract is version `0.1.0`. Pin by digest when you need an exact image.

## Quick start

Matrix needs a PostgreSQL database of its own. It does not create the database,
the schema or the role. Create a database with schema `matrix`, owned by the
role `matrix_owner`, which cannot create objects in `public`. The repository's
[roles and schema SQL](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/fixtures/t0/sql/01-roles-and-schema.sql)
shows the posture. Matrix applies its own additive migrations at startup.

This loopback development example uses the published 1.6.0 image with
listener TLS explicitly disabled. Replace the host and passwords:

```sh
docker run -d --name munarium-matrix \
  -p 127.0.0.1:8180:8180 -p 127.0.0.1:9190:9190 \
  -e MUNARIUM_MATRIX_TLS=disabled \
  -e MUNARIUM_MATRIX_ROLE=all \
  -e MUNARIUM_MATRIX_DATABASE_URL='postgres://matrix_owner:<password>@<postgres-host>:5432/matrix' \
  -e MUNARIUM_MATRIX_AUTH_MODE=static \
  -e MUNARIUM_MATRIX_STATIC_TOKENS='<rw-token>:tenant-default:rw,<mgmt-token>:tenant-default:mgmt' \
  docker.io/iokaio/munarium-matrix:1.6.0@sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907
```

Check it:

```sh
curl -s http://127.0.0.1:8180/healthz
curl -s http://127.0.0.1:8180/version
```

Both endpoints require no Authorization header. `/version` reports
`server_compatibility`: `unknown` is expected when no Server URL is set. A value
other than `exact` means compatibility is not established and an evidence id
minted by Matrix may not resolve in Server. The REST reference is
served at `/docs` and `/openapi.json`.

The image contains `mxctl` beside the service. Run it through the same image:

```sh
docker run --rm --network host \
  -e MUNARIUM_MATRIX_URL=http://127.0.0.1:8180 \
  -e MUNARIUM_MATRIX_TOKEN='<rw-token>' \
  --entrypoint /mxctl docker.io/iokaio/munarium-matrix:1.6.0@sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907 version
```

(`--network host` works on Linux hosts. Elsewhere, put both containers on one
Docker network and use the service name.) To apply and run a source, follow the
[user guide](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/getting-started/user-guide.md)
and the guide's
[how-to](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/guides/maximizing-munarium.md#how-to-from-source-to-cited-answer).
The Matrix
[Compose file](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docker-compose.yml)
shows a complete local stack, including a profile that starts a real Server.

To sync a folder, mount it read-only and name the mount as the folder root:

```sh
  -e MUNARIUM_MATRIX_FOLDER_ROOT=/folder-root \
  -v /srv/matrix-files:/folder-root:ro \
```

The fictional
[folder example](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/fixtures/local-folder/README.md)
syncs one file and searches for it. Run it from `matrix/`. The example pins
both 1.6.0 images and configures loopback HTTP. To capture a dated document,
apply a `QueryDocument` and run
`mxctl query-documents run <name> --slice <date>`; the
[query-document fixture](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/fixtures/query-documents/README.md)
has a complete PostgreSQL example.

## Required configuration

| Variable | Needed for | Notes |
|---|---|---|
| `MUNARIUM_MATRIX_DATABASE_URL` | Always | Required. Connects as `matrix_owner` to schema `matrix`. Set `MUNARIUM_MATRIX_DB_MAX_CONNS` to at least 2 for `sync` and 3 for `all`. |
| `MUNARIUM_MATRIX_ROLE` | Optional | `control`, `query`, `sync`, `reconcile` or `all` (default). One process runs one role. |
| `MUNARIUM_MATRIX_AUTH_MODE` | Optional | `static` (default) or `disabled`. `static` needs `MUNARIUM_MATRIX_STATIC_TOKENS` or `MUNARIUM_MATRIX_STATIC_TOKEN_FILE`, as `token:tenant:role,...` with roles `rw`, `ro` and `mgmt`. Replace every demo token. |
| `MUNARIUM_MATRIX_SERVER_URL` | Sealing, document sync, query documents and Mode A upload | The Munarium Server base URL. Left unset, an execute refuses `source_unavailable` and names this variable. |
| `MUNARIUM_MATRIX_SERVER_TOKEN_REF` | With the Server URL | A reference to a Server token scoped to Matrix's tenant, for example `env:NAME`. Matrix's Server token needs the `findings` and `evidence` scopes. Document sync and Mode A uploads use each class's own ingest credential. |
| `MUNARIUM_MATRIX_TARGET_SERVER_VERSION` | Compatibility check | Defaults to `1.6.0`. A different major refuses startup. A newer Server minor is `minor_drift` and an older one is `minor_behind`. |
| `MUNARIUM_MATRIX_SECRET_<NAME>` | Source credentials | A source's or a class's `credentialRef: <name>` reads this variable. Prefer your orchestrator's secret mounts. |
| `MUNARIUM_MATRIX_FILE_ROOT` | `landing` exports | The mounted directory holding each export's `manifest.json` and data. |
| `MUNARIUM_MATRIX_FOLDER_ROOT` | `folder` document sources | The absolute path of the read-only mount. Each folder asset names a relative directory inside it. |
| `MUNARIUM_MATRIX_AUDIT_EXPORT_FILE` | Optional on control and all | Path to the operator JSON file for journal metadata export over HTTPS, OTLP or syslog over TLS. Off by default. Mount the file and its referenced credentials read-only. |
| `MUNARIUM_MATRIX_LOG`, `MUNARIUM_MATRIX_LOG_FORMAT` | Optional | Log level and format. |

**HTTPS is the default.** REST and gRPC serve
TLS from `MUNARIUM_MATRIX_TLS_CERT_FILE` and `MUNARIUM_MATRIX_TLS_KEY_FILE`,
and `MUNARIUM_MATRIX_SERVER_URL` must be `https://`, verified against the
built-in public roots plus `MUNARIUM_MATRIX_CA_BUNDLE_FILE`. Without a
certificate, a 1.6.0 container stops at startup and names the setting.
`MUNARIUM_MATRIX_TLS=disabled` and `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` are
the explicit plaintext opt-outs; 1.5.x images ignore all five settings. Port
9190 stays plain HTTP. See
[transport security](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/security/transport.md).

Egress is an allow list declared in each source asset (`egress.allowHosts`).
The compose file's tokens and passwords are development conveniences confined
to loopback and the compose network. Do not carry them to production. Do not
print environment dumps or tokens in logs.

For Kubernetes, the
[Helm chart](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/deploy/helm/munarium-matrix/README.md)
(`0.4.0`, app version `1.6.0`) deploys one Deployment and Service per role and
reads the database URL from an existing Secret.

## Ports, roles and the image

| Port | Purpose |
|---|---|
| `8180` | REST, `/docs` and `/openapi.json` |
| `9190` | Operations and metrics |
| `50151` | gRPC data plane (query role) |

The container runs as the distroless `nonroot` user, and the entrypoint is
`/munarium-matrix`. Licenses and third-party notices are at
`/usr/share/licenses/munarium-matrix/`. Back up the Matrix database and drain
queued sync jobs before an upgrade. See the
[upgrade guide](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/ops/upgrade-1.6.md).

## Verify the signature

Release images are signed with cosign keyless signing from the repository's
protected release workflow. Use cosign v3 or later; cosign v2 cannot read the
signature format. Resolve a tag to its digest, then verify that digest
instead of the tag:

```sh
docker buildx imagetools inspect docker.io/iokaio/munarium-matrix:1.6.0
```

```sh
cosign verify \
  --certificate-identity 'https://github.com/iokaio/munarium-matrix/.github/workflows/matrix-release.yml@refs/heads/main' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  'docker.io/iokaio/munarium-matrix@sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907'
```

The
[image release guide](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/ops/image-release.md#verify-an-image-signature)
describes how images are built, audited, published and verified.

## Published image: 1.6.0

| | |
|---|---|
| Published | 2026-12-09 07:02 UTC |
| Tags | `1.6.0`, `1.6`, `latest`, `sha-6c1a506859f5e3fb2a67d5980fef319e44c227fd` |
| Index digest | `sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907` |
| Platforms | `linux/amd64`, `linux/arm64` |
| Source | `main` at [`6c1a506`](https://github.com/iokaio/munarium-matrix/commit/6c1a506859f5e3fb2a67d5980fef319e44c227fd) |
| Signed by | `.github/workflows/matrix-release.yml` on `refs/heads/main`, [run 48246083128](https://github.com/iokaio/munarium-matrix/actions/runs/48246083128) |
| Wire contract | `0.1.0` |
| Default Server target | `1.6.0` (`docker.io/iokaio/munarium:1.6.0@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36`) |

Pin the digest where you need an immutable reference:

```sh
docker pull docker.io/iokaio/munarium-matrix@sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907
```

## Published image: 1.5.3

| | |
|---|---|
| Published | 2026-12-07 06:47 UTC |
| Tags | `1.5.3`, `1.5`, `latest`, `sha-a4ed51261e9fda6245c63afc926c819c59aefb8f` |
| Index digest | `sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a` |
| Platforms | `linux/amd64`, `linux/arm64` |
| Source | `main` at [`a4ed512`](https://github.com/iokaio/munarium-matrix/commit/a4ed51261e9fda6245c63afc926c819c59aefb8f) |
| Signed by | `.github/workflows/matrix-release.yml` on `refs/heads/main`, [run 47764652156](https://github.com/iokaio/munarium-matrix/actions/runs/47764652156) |
| Wire contract | `0.1.0` |
| Default Server target | `1.5.2` |

Pin the digest where you need an immutable reference:

```sh
docker pull docker.io/iokaio/munarium-matrix@sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a
```

## Published image: 1.5.2

The previous release, kept for reference.

| | |
|---|---|
| Published | 2026-12-07 01:19 UTC |
| Tags | `1.5.2`, `sha-8e6d43dd9e409c3ff4b3762d51c3b94499278fdb` |
| Index digest | `sha256:ca2ef662b4070eb619fe64497c90eda0d90baf23c86339f252eabc071b0cc4b0` |
| Source | `main` at [`8e6d43d`](https://github.com/iokaio/munarium-matrix/commit/8e6d43dd9e409c3ff4b3762d51c3b94499278fdb) |
| Signed by | `.github/workflows/matrix-release.yml` on `refs/heads/main`, [run 47726338458](https://github.com/iokaio/munarium-matrix/actions/runs/47726338458) |

The 1.5.1 and 1.5.0 tags were removed from Docker Hub on 2026-12-07; move to
1.5.3.

## Client packages

The clients share the image's version. The [1.6.0 client release run](https://github.com/iokaio/munarium-clients-publish/actions/runs/48248921986)
used `matrix-clients-v1.6.0` at the published Matrix revision.

| Language | Package | 1.6.0 |
|---|---|---|
| Python | [munarium-matrix on PyPI](https://pypi.org/project/munarium-matrix/1.6.0/) | Published |
| .NET | [Ioka.Munarium.Matrix.Client on NuGet](https://www.nuget.org/packages/Ioka.Munarium.Matrix.Client/1.6.0) | Published |
| Java | [io.ioka.munarium:munarium-matrix-client on Maven Central](https://central.sonatype.com/artifact/io.ioka.munarium/munarium-matrix-client/1.6.0) | Published |

The [clients page](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/clients/README.md) has build and compatibility notes.

## Pair it with Lens

[Munarium Lens](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/lens/README.md)
serves embeddings and reranking that Munarium Server uses to retrieve from the
documents Matrix delivers. Matrix itself never calls a model provider, so Lens
changes retrieval, not the documents or their citations.

Lens publishes CPU and CUDA images on Docker Hub. The 1.6.0 index pins are:

| Variant | Image |
|---|---|
| CPU | `docker.io/iokaio/munarium-lens:1.6.0@sha256:05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990` |
| CUDA | `docker.io/iokaio/munarium-lens:1.6.0-cuda@sha256:8776a2b0cc6099ec470937032026ac047864266dfef4e98f182a79987d3f72c5` |

Use Lens's signing identity to verify the image.
[Lens serving guide](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/lens/docs/operations/serving.md)

| Capability | Munarium Server |
|---|---|
| Reranking | 1.5.1 and later |
| 768-dimension embeddings | 1.5.2 and later |

Server 1.5.2 and later accept embeddings from 64 through 4,096 dimensions. See the
[Server inference guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/inference-endpoints.md).
Lens production qualification is pending.

## Documentation

- [Guide: getting the most from Munarium Server](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/guides/maximizing-munarium.md)
- [README](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/README.md)
  and [documentation index](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/README.md)
- [Query documents](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/guides/query-documents.md)
  and the [folder source](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/adapters/local-folder.md)
- [Refusal registry](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/errors.md)
- [Document sources](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/docs/adapters/document-sources.md)
- [Wire contract](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/contract/README.md)
- [Release notes](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/CHANGELOG.md)
- [Support](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/SUPPORT.md)
  and [security policy](https://github.com/iokaio/munarium/blob/135199593f62f088300d819e358b1b96af0a1a6d/matrix/SECURITY.md)
- [Munarium Server](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/README.md)

## License

Apache-2.0. The image includes the license, `NOTICE` and third-party notices.
The adapters for Databricks, BigQuery, Snowflake, Cube and dbt are Munarium
Matrix Enterprise, a separate proprietary product, and are not in this image.
