# Munarium Server container

`docker.io/iokaio/munarium` packages the Apache-2.0 Munarium Server and its
`/mmctl` command-line client. Source: [iokaio/munarium](https://github.com/iokaio/munarium/blob/v1.6.0/README.md).
The image runs as a nonroot user. Server platforms are `linux/amd64` and
`linux/arm64`; Windows hosts use Docker Desktop in Linux container mode.

## Quick start

These examples use the published **1.6.0** image. See the
[1.6 upgrade guide](docs/guides/server-1.6.md) before changing an existing deployment.

For an isolated evaluation, generate a local certificate set and copy out its
public CA. Use a new Docker volume and a new local certificate directory.

```console
docker volume create munarium-evaluation-tls
docker create --name munarium-evaluation-tls -v munarium-evaluation-tls:/home/nonroot iokaio/munarium:1.6.0 tls-init --out /home/nonroot/set --name server
docker start -a munarium-evaluation-tls
mkdir munarium-tls
docker cp munarium-evaluation-tls:/home/nonroot/set/ca.crt munarium-tls/ca.crt
docker rm munarium-evaluation-tls
docker run --rm --name munarium-evaluation -v munarium-evaluation-tls:/tls:ro -p 127.0.0.1:8080:8080 -p 127.0.0.1:50051:50051 -e MUNARIUM_TLS_CERT_FILE=/tls/set/server.crt -e MUNARIUM_TLS_KEY_FILE=/tls/set/server.key -e MUNARIUM_STORE=memory -e MUNARIUM_SOURCE_STORE=mem -e MUNARIUM_AUTH_MODE=static -e MUNARIUM_STATIC_TOKENS=evaluation-token:evaluation:rw iokaio/munarium:1.6.0
```

From another shell, run
`curl --cacert munarium-tls/ca.crt https://localhost:8080/readyz`
and check `/version`. Trust the same CA in your browser before opening
`https://localhost:8080/admin` or `/docs`. Authenticated `/v1` requests use
`Authorization: Bearer evaluation-token` and `X-Munarium-Uid: evaluator`.
This public credential is for loopback evaluation. Memory storage disappears
when the container stops. Remove the evaluation volume with
`docker volume rm munarium-evaluation-tls` and delete the copied CA after use.

## Semantic search with Munarium Lens

Lens 768-dimensional embeddings require Server 1.5.2 or later; earlier Servers refuse that binding, while Lens reranking works from Server 1.5.1.

Lens finds passages by meaning when questions use different words. Server fuses
those matches with lexical search and can rerank the candidates. Inference is
opt-in; Server works without Lens using hash-based retrieval.
See the [Lens guide](https://github.com/iokaio/munarium/blob/v1.6.0/server/docs/guides/lens.md)
for examples, security, sizing, enrollment and rollback. Lens is distributed
as Docker Hub images; production qualification remains pending.

The [integration pilot](../docs/lab/integration/README.md) runs pinned Server,
Matrix and Lens images with a generated CA on a disposable local stack.
For service deployments, provision a Lens bearer and a trusted TLS certificate.
[Lens serving guide](https://github.com/iokaio/munarium-lens/blob/1f9e7fc2ba6c85313fc9d8b5930f02717770b468/docs/operations/serving.md)

## Persistent deployment

Use PostgreSQL 16 with the pgvector extension. Configure secrets through your
deployment platform, and retain database storage independently of the Server:

| Setting | Purpose |
|---|---|
| `MUNARIUM_STORE=postgres` | Persistent ledger and configuration |
| `MUNARIUM_DATABASE_URL` | PostgreSQL connection URI, with TLS where appropriate |
| `MUNARIUM_SOURCE_STORE=pg` | Store source document bytes in PostgreSQL |
| `MUNARIUM_AUTH_MODE=static` | Require explicitly configured bearer credentials |
| `MUNARIUM_STATIC_TOKENS` | Comma-separated `token:tenant:role` registrations |
| `MUNARIUM_TOKEN_SECRET` | Private signing secret for capability tokens |

An example production container configuration is:

```yaml
services:
  server:
    image: docker.io/iokaio/munarium@sha256:<verified-release-digest>
    restart: unless-stopped
    volumes:
      - ./server-tls:/tls:ro
    ports:
      - "127.0.0.1:8080:8080"
      - "127.0.0.1:50051:50051"
    environment:
      MUNARIUM_TLS_CERT_FILE: /tls/server.crt
      MUNARIUM_TLS_KEY_FILE: /tls/server.key
      MUNARIUM_STORE: postgres
      MUNARIUM_SOURCE_STORE: pg
      MUNARIUM_DATABASE_URL: ${MUNARIUM_DATABASE_URL:?Set a database connection URI}
      MUNARIUM_AUTH_MODE: static
      MUNARIUM_STATIC_TOKENS: ${MUNARIUM_STATIC_TOKENS:?Set private credentials}
      MUNARIUM_TOKEN_SECRET: ${MUNARIUM_TOKEN_SECRET:?Set a private signing secret}
```

Provision the listener certificate and key in `server-tls/` with the required permissions.
Provide a reachable PostgreSQL service, backups, and trusted TLS for remote clients. Do not publish the operations listener to the Internet. With the `pg`
source store, persistence lives in PostgreSQL; the Server requires no data volume.
Other source stores and datastore modes have their own storage requirements.
See [Server configuration](https://github.com/iokaio/munarium/blob/v1.6.0/server/docs/README.md).

| Container port | Interface |
|---|---|
| 8080 | REST, documentation, administration |
| 50051 | gRPC, requiring HTTP/2 through proxies |
| 9090 | Operations and metrics |

The bundled client lists its commands with `docker exec <container> /mmctl`
(usage exits with status 2). For an authenticated request, set `MUNARIUMCTL_URL`,
`MUNARIUMCTL_TOKEN`, and `MUNARIUMCTL_UID`, then run `/mmctl runbook list`.

## HTTPS by default from 1.6.0

Server 1.6.0 serves HTTPS on ports 8080 and 50051 by default. A 1.5
configuration with no certificate exits with status 2 and a message naming
`MUNARIUM_TLS_CERT_FILE`. Port 9090 stays plain HTTP.
For a coordinated Server, Matrix, and Lens upgrade, see
[Upgrade Munarium from 1.5 to 1.6](docs/guides/server-1.6.md) and
[Transport security](docs/guides/transport-security.md).

Generate a set with the image itself. It needs no other setting, writes
`ca.crt` and a certificate and key per service, never writes the CA's key,
refuses to overwrite a file, and prints the expiry date:

```powershell
docker volume create munarium-tls
docker run --rm -v munarium-tls:/home/nonroot iokaio/munarium:1.6.0 `
  tls-init --out /home/nonroot/set --name server --san munarium.example
```

The volume is mounted on the image user's home so that the new volume belongs
to that user (65532); each key is written readable by that user only
(`0600`). Each file is written to a temporary name and then linked into place,
so a failed run leaves no partial set. Server refuses a key that other users
can read: on Unix a key owned by any user but root must be `0600` or
stricter, and a root-owned key may also be group-readable (`0640`), as a
Kubernetes Secret volume with `fsGroup` mounts it. Then mount it read-only and
point Server at its files:

```yaml
    volumes:
      - munarium-tls:/tls:ro
    environment:
      MUNARIUM_TLS_CERT_FILE: /tls/set/server.crt
      MUNARIUM_TLS_KEY_FILE: /tls/set/server.key
```

To give another container part of the set, mount single files with a volume
`subpath` (Compose `volume: { subpath: set/ca.crt }`) rather than the whole
volume, so that a proxy which only verifies Server never holds Server's key;
the repository's dev `docker-compose.yml` does this for Envoy. A one-shot
`tls-init ... --keep-existing` service can run on every `up`: it writes
nothing when the set is complete, matches, chains to `ca.crt` and is within
its validity period, and refuses any other existing set.

Clients trust `ca.crt` (`curl --cacert`, `MUNARIUMCTL_CA_BUNDLE_FILE` for the
bundled `/mmctl`, whose default URL is now `https://localhost:8080`). A
corporate certificate replaces the generated set by replacing the two files;
its names must include the host name callers use. Rotation is replacing the
files and restarting.

`MUNARIUM_TLS=disabled` is the explicit plaintext opt-out, logged as a warning
at startup. Behind a load balancer that terminates TLS, also set
`MUNARIUM_CONSOLE_PUBLIC_URL` to its `https://` origin so the console keeps
`Secure` cookies. The [README configuration table](README.md#configuration-env-vars)
lists every setting.

## Versions and verification

Use the certificate identity for the release being verified and the issuer
`https://token.actions.githubusercontent.com`. Existing signatures do not
change when a later release uses a different workflow.

| Release | Certificate identity |
|---|---|
| 1.1–1.2.0 | Previous `iokaio/munarium-int` release workflow; consult the release's certificate for its exact ref |
| 1.2.1 | `https://github.com/iokaio/munarium-int/.github/workflows/server-release.yml@refs/heads/main` |
| 1.3.0 | `https://github.com/iokaio/munarium-int/.github/workflows/server-release.yml@refs/heads/release/server-1.3.0` |
| 1.4.0 | `https://github.com/iokaio/munarium-int/.github/workflows/server-release.yml@refs/heads/release/server-1.4.0` |
| 1.5.0 | `https://github.com/iokaio/munarium-int/.github/workflows/server-release.yml@refs/heads/main` |
| 1.5.1–1.5.3 | `https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main` |
| 1.6.0 | `https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main` |

The [release guide](https://github.com/iokaio/munarium/blob/v1.6.0/server/docs/guides/releasing.md) describes the maintainer process.

### Last published image: 1.6.0

Published and verified on **2026-12-09 UTC**. `1.6.0` is immutable. The `1.6`,
`latest` and `sha-1a367596977d1bc71dabbc4a9f5d716da84479d7` tags named the same index at publication.
Pin the verified digest for deployment.

| Artifact | Identity |
|---|---|
| Server | `1.6.0`, `1.6`, `latest` on [Docker Hub](https://hub.docker.com/r/iokaio/munarium/tags) |
| OCI index | `sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36` |
| AMD64 manifest | `sha256:4ca76f80b67fd2a3a816a531d7cc4bbe78deff42ec80120394e66ff2a358d5dd` |
| ARM64 manifest | `sha256:172abf55f96dc0995c8f0f5e62f6072b64a005291b5091594cfaa09d39d67125` |
| Image and acceptance-suite source | [`1a367596977d1bc71dabbc4a9f5d716da84479d7`](https://github.com/iokaio/munarium/commit/1a367596977d1bc71dabbc4a9f5d716da84479d7), tag `v1.6.0` |
| Release workflow source | [`958c8df42f5b599f53d9d729ab720c43bbe0c209`](https://github.com/iokaio/munarium/commit/958c8df42f5b599f53d9d729ab720c43bbe0c209) |
| Upgrade baseline | `1.5.3`, OCI index `sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb` |

The [release run](https://github.com/iokaio/munarium/actions/runs/48247908252)
certified both architectures natively, verified the signed image pulled from
Docker Hub and promoted the certified index. The AMD64 rehearsal exercised the
upgrade from 1.5.3, migrations 0100 through 0103, missing-certificate startup
refusal, the explicit plaintext opt-out and compatible backup restores on
synthetic data.

Server 1.6.0 requires TLS on application listeners by default. Back up the
database and matching source and artifact stores before upgrading. To return
to 1.5, restore a compatible pre-upgrade backup and its matching transport
configuration. [1.6 upgrade and rollback guide](docs/guides/server-1.6.md)

```console
docker pull docker.io/iokaio/munarium@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36
cosign verify --certificate-identity https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36
```

The [wire crates run](https://github.com/iokaio/munarium-clients-publish/actions/runs/48252686857)
and [client packages run](https://github.com/iokaio/munarium-clients-publish/actions/runs/48253105238)
used `server-crates-v1.6.0` and `clients-v1.6.0` on `958c8df42f5b599f53d9d729ab720c43bbe0c209`.
See the [client registry status](../clients/README.md#installation-and-publication)
for the published 1.6.0 packages on crates.io, PyPI, NuGet and Maven Central.

## Historical release records

<a id="last-published-image-153"></a>

### Previous image: 1.5.3

Published and verified on **2026-12-07 UTC**. `1.5.3` is immutable. The `1.5`,
`latest` and `sha-3518883efcede1edb07bdf4dbf94db9618cfad03` tags named
the same index at publication. Pin the verified digest for deployment.

| Artifact | Identity |
|---|---|
| Server | `1.5.3`, `1.5`, `latest` on [Docker Hub](https://hub.docker.com/r/iokaio/munarium/tags) |
| OCI index | `sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb` |
| AMD64 manifest | `sha256:ec32cbccc30b9b6b022d0f2c61d3f405d1d7977b9636d702da57abd7b22784df` |
| ARM64 manifest | `sha256:c645b0c04631a8bad443782c175a2f1bfb65a0c669f9ab214e88b94316f29fdb` |
| Image and acceptance-suite source | [`3518883efcede1edb07bdf4dbf94db9618cfad03`](https://github.com/iokaio/munarium/commit/3518883efcede1edb07bdf4dbf94db9618cfad03), tag `v1.5.3` |
| Release tooling | [`198d11790944122620c3ced9b07a84f5c27f044c`](https://github.com/iokaio/munarium/commit/198d11790944122620c3ced9b07a84f5c27f044c) ([#103](https://github.com/iokaio/munarium/pull/103)) |

The [release run](https://github.com/iokaio/munarium/actions/runs/47833631582) certified both architectures natively, verified the
signed image pulled from Docker Hub and promoted the certified index. The
AMD64 rehearsal exercised the upgrade from 1.5.2 and compatible backup
restores on synthetic data.

The prepared 1.6.0 release uses the published 1.5.3 OCI index above as its
upgrade baseline. Its rehearsal checks migrations 0100 through 0103, startup refusal when
TLS files are missing, and successful startup with the explicit plaintext
opt-out.

Migration 0092 is additive. Back up the database and matching source and
artifact stores before upgrading. To roll back to 1.5.2, restore a compatible
pre-upgrade backup. See the
[1.5 upgrade and rollback guide](https://github.com/iokaio/munarium/blob/v1.5.3/server/docs/guides/server-1.5.md#server-153).

```console
docker pull iokaio/munarium@sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb
cosign verify --certificate-identity https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb
```

The Server client and wire tags are `clients-v1.5.3` and
`server-crates-v1.5.3`. Version 1.5.3 is verified on
[PyPI (`munarium-client`)](https://pypi.org/project/munarium-client/1.5.3/)
and crates.io
([`munarium-client`](https://crates.io/crates/munarium-client/1.5.3),
[`munarium-proto`](https://crates.io/crates/munarium-proto/1.5.3),
[`munarium-api-types`](https://crates.io/crates/munarium-api-types/1.5.3)).
The .NET client is verified on
[NuGet (`Ioka.Munarium.Client`)](https://www.nuget.org/packages/Ioka.Munarium.Client/1.5.3).
The Java client is published to
[Maven Central (`io.ioka.munarium:munarium-client`)](https://central.sonatype.com/artifact/io.ioka.munarium/munarium-client/1.5.3).
The separate client publisher ran the
[wire crates](https://github.com/iokaio/munarium-clients-publish/actions/runs/47839427850),
[client packages](https://github.com/iokaio/munarium-clients-publish/actions/runs/47840948499) and
[Rust client](https://github.com/iokaio/munarium-clients-publish/actions/runs/47841541192) jobs.

<a id="last-published-image-152"></a>

### Previous image: 1.5.2

Published and verified on **2026-12-06 UTC**. `1.5.2` is immutable; `1.5`
and `latest` may advance. Candidate `1.5.2-rc.1` and source tag
`sha-1d21c9a9f8583de82ada355447960363a393ae53` name the same index. The
signed candidate was promoted without rebuilding. Pin a verified digest for deployment.

| Artifact | Identity |
|---|---|
| Server | `1.5.2`, `1.5`, `latest` on [Docker Hub](https://hub.docker.com/r/iokaio/munarium/tags) |
| OCI index | `sha256:c5317d55023832ef09816f7aa5fd5ed3ddbac007fc3f268be86cf7fbdcb37f89` |
| AMD64 manifest | `sha256:6d77480d24a003e785398b91c30f48588b3e3089c5614a8b414c65b733809a82` |
| ARM64 manifest | `sha256:1865847068f6dc1e331e00df77998131656c8190cc786fc70a4d2bfdfef0b3d8` |
| Image and acceptance-suite source | [`1d21c9a9f8583de82ada355447960363a393ae53`](https://github.com/iokaio/munarium/commit/1d21c9a9f8583de82ada355447960363a393ae53), tag `v1.5.2` |

The [release run](https://github.com/iokaio/munarium/actions/runs/47684304246)
certified both architectures natively and verified the signed index and exact
manifests pulled from Docker Hub. Its AMD64 upgrade rehearsal used the previous
release and a compatible restore. These synthetic checks do not certify a
production restore. Certification covers the default configuration; opt-in
inference, MCP and scale-out require separate qualification. Cluster and Azure
qualification is deferred.

Migration 0091 prevents an image-only rollback to 1.5.1. Back up before upgrading
and restore a compatible pre-upgrade backup when rolling back; see the
[1.5 upgrade and rollback guide](https://github.com/iokaio/munarium/blob/v1.5.2/server/docs/guides/server-1.5.md).

```console
docker pull iokaio/munarium@sha256:c5317d55023832ef09816f7aa5fd5ed3ddbac007fc3f268be86cf7fbdcb37f89
cosign verify --certificate-identity https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:c5317d55023832ef09816f7aa5fd5ed3ddbac007fc3f268be86cf7fbdcb37f89
```

Client packages 1.5.2 are published separately.

<a id="last-published-image-151"></a>

### Previous image: 1.5.1

Published and verified on **2026-12-06 UTC**. `1.5.1` is immutable; `1.5`
and `latest` now identify 1.5.2. Candidate `1.5.1-rc.1` and source tag
`sha-e53516572f098a64534c41715f9215c040a300cc` name the same index. The
candidate was promoted without rebuilding; earlier numeric tags retained their
previous digests. Pin a verified digest for deployment.

| Artifact | Identity |
|---|---|
| Server | `1.5.1` on [Docker Hub](https://hub.docker.com/r/iokaio/munarium/tags) |
| OCI index | `sha256:e020a0927f19833af235ecc897583cb23637a8c48fddbbc47cf8b730fdd245dc` |
| AMD64 manifest | `sha256:f3b6d9b086dea508e73175cef7ffa2affde3064a426a0e0bcda6dd7ad69f5ab5` |
| ARM64 manifest | `sha256:7d6657a64a8c107e70a31b30cfbe9dd2231a10efe8ab58c9979c24e2e6145e42` |
| Image and acceptance-suite source | [`e53516572f098a64534c41715f9215c040a300cc`](https://github.com/iokaio/munarium/commit/e53516572f098a64534c41715f9215c040a300cc), tag `v1.5.1` |

The [release run](https://github.com/iokaio/munarium/actions/runs/47591083605)
records all 12 required main-branch checks on the exact source. Native AMD64
and ARM64 certification passed OCI audits, readiness, version, REST and gRPC
authentication, CLI, Trivy vulnerability and secret scans, and the pinned
Ollama and persistence checks. Both exact manifests passed the same checks
after being pulled from Docker Hub. The Ollama suite covered completion,
embeddings, retrieval, errors, budgets and persistence after recreation.

The AMD64 upgrade rehearsal used the immutable 1.5.0 image, preserved fixture
data through 1.5.1, and restored a pre-upgrade backup into 1.5.0. Governance
receipts, completed replay, unresolved handler failure, source hold and denial,
process reopen and a compatible database restore passed. These are synthetic
recovery checks, not certification of a production restore.

Certification covers the default configuration only. Opt-in inference, MCP and
scale-out are covered by source tests, not image qualification. Cluster and
Azure qualification is deferred. Migrations 0043–0090 prevent an image-only
downgrade; take a backup before upgrading and follow the
[1.5 upgrade and rollback guide](https://github.com/iokaio/munarium/blob/v1.5.2/server/docs/guides/server-1.5.md).

```console
docker pull iokaio/munarium@sha256:e020a0927f19833af235ecc897583cb23637a8c48fddbbc47cf8b730fdd245dc
cosign verify --certificate-identity https://github.com/iokaio/munarium/.github/workflows/server-release.yml@refs/heads/main --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:e020a0927f19833af235ecc897583cb23637a8c48fddbbc47cf8b730fdd245dc
```

Client packages 1.5.1 are published separately.

### Previous image: 1.5.0

Published and verified on **2026-12-05**. `1.5.0` is immutable; `1.5` and `latest`
now identify 1.5.2. Candidate `1.5.0-rc.1` was promoted without rebuilding. Earlier
numeric tags, including `1.4.0` and `1.4`, retain their previous digests. Pin a
verified digest for deployment.

| Artifact | Identity |
|---|---|
| Server | `1.5.0` on [Docker Hub](https://hub.docker.com/r/iokaio/munarium/tags) |
| OCI index | `sha256:2444c8454898705bb11fed085157896c988d8debfc0e5adf0f5a06319a16d8c2` |
| AMD64 manifest | `sha256:0bd934e16b22e95082d94a7745bb808baedc6718c148ac19e720c65412e02dd0` |
| ARM64 manifest | `sha256:663fda1ea1f78a24335be0e10add08bf0072b3d08814bca4972925f3cd577a04` |
| Image and acceptance-suite source | [`d4e07ecbdcf2cfa5e8d98fbbc00cef86e1d5898a`](https://github.com/iokaio/munarium/commit/d4e07ecbdcf2cfa5e8d98fbbc00cef86e1d5898a), tagged [`v1.5.0`](https://github.com/iokaio/munarium/releases/tag/v1.5.0) |

All 12 required main-branch checks passed on this exact source. Both
architectures passed OCI audits, six container checks each, and Trivy
vulnerability and secret scans at the release thresholds. Pinned local Ollama
tests covered REST/gRPC completion, embeddings, retrieval, error and budget
handling, and persistence after recreation; they passed on local artifacts and
again on both exact manifests pulled from Docker Hub. AMD64 ran natively; ARM64
ran under emulation, not on physical ARM64 hardware.

The synthetic upgrade rehearsal preserved 1.4.0 data through 1.5.0 and restored
a pre-upgrade backup into 1.4.0. Activated governance and retention records
survived process reopen and a compatible restore into 1.5.0. This does not
certify production recovery. Certification exercised the image's default
configuration; the opt-in inference, MCP and scale-out features are covered by
source tests, not by this image qualification. Cluster and Azure qualification
is deferred. Migrations 0043–0090 prevent an image-only downgrade; take a backup
before upgrading and follow the [1.5 upgrade and rollback guide](https://github.com/iokaio/munarium/blob/v1.5.2/server/docs/guides/server-1.5.md).

```console
docker pull iokaio/munarium@sha256:2444c8454898705bb11fed085157896c988d8debfc0e5adf0f5a06319a16d8c2
cosign verify --certificate-identity https://github.com/iokaio/munarium-int/.github/workflows/server-release.yml@refs/heads/main --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:2444c8454898705bb11fed085157896c988d8debfc0e5adf0f5a06319a16d8c2
```

The certificate identity is public; verification does not require access to
the signing repository. Client packages 1.5.0 are published separately.

### Previous image: 1.4.0

The following is the historical 1.4.0 record, published and verified on
**2026-10-09**. `1.4.0` is immutable; `1.4` retains this release. `latest` now
identifies 1.5.2. Candidate `1.4.0-rc.1` was promoted without rebuilding. Earlier
numeric tags retain their previous digests. Pin a verified digest for deployment.

| Artifact | Identity |
|---|---|
| Server | `1.4.0`, `1.4` on [Docker Hub](https://hub.docker.com/r/iokaio/munarium/tags) |
| OCI index | `sha256:800a7b19cd3e2b82a3fb8f0b33e86e3f21fc3ea71ac12a81d6a9a18a816f556a` |
| AMD64 manifest | `sha256:80891867b353c83025669d131b2ef7bce208a7e8f1d677f1ecb091b6e690b7c6` |
| ARM64 manifest | `sha256:778981d8f0894f0b7d522c65f902fa93c36dfc87f4994333305b27fd22bc6897` |
| Image and acceptance-suite source | [`25012c22087fbaa8ce29ddd68d2880d6e9499b1c`](https://github.com/iokaio/munarium/commit/25012c22087fbaa8ce29ddd68d2880d6e9499b1c), tagged [`v1.4.0`](https://github.com/iokaio/munarium/releases/tag/v1.4.0) |

All 12 required main-branch checks passed on this exact source. Both platforms
passed image audits, six container checks per architecture, and vulnerability
and secret scans with no HIGH/CRITICAL vulnerability or secret findings. Real
Ollama REST/gRPC completion, embeddings, retrieval, error/budget handling and
restart persistence passed on local artifacts and exact registry-pulled manifests.
AMD64 ran natively; ARM64 ran under emulation, not on physical ARM64 hardware.
Cargo-inclusive SBOM and build provenance attestations accompany the index.

A synthetic legacy-profile rehearsal preserved 1.3.0 data through upgrade to
1.4.0 and restored the pre-upgrade backup into 1.3.0 before policy activation.
Activated governance receipts, replay protection and source restrictions survived
reopen and an actual database restore into compatible 1.4.0. This does not certify
production recovery, independent platform checkpoints or participant reconciliation.
Migrations 0041–0042 prevent an image-only downgrade; follow the
[1.4 upgrade guide](https://github.com/iokaio/munarium/blob/v1.5.2/server/docs/guides/server-1.4.md) and preserve independent authority.
Governance Platform support remains experimental and does not grant execution.

```console
docker pull iokaio/munarium@sha256:800a7b19cd3e2b82a3fb8f0b33e86e3f21fc3ea71ac12a81d6a9a18a816f556a
cosign verify --certificate-identity https://github.com/iokaio/munarium-int/.github/workflows/server-release.yml@refs/heads/release/server-1.4.0 --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:800a7b19cd3e2b82a3fb8f0b33e86e3f21fc3ea71ac12a81d6a9a18a816f556a
```

Signature, certificate identity and transparency-log claims were independently
verified. Anonymous registry retrieval matched the index bytes and both platform
digests. The certificate identity is public; verification does not require access
to the signing repository. SDK packages are published separately.

### Previous image: 1.3.0

The following is the historical 1.3.0 record, published and verified on
**2026-09-26**. `1.3.0` is immutable; `1.3` retains this release. `latest` now
identifies 1.5.2. Pin a verified digest for reproducible deployments. The candidate
`1.3.0-rc.1` was promoted without rebuilding. Earlier numeric tags, including
the `1.2` alias, retain their previous digests.

| Artifact | Identity |
|---|---|
| Server | `1.3.0`, `1.3` on [Docker Hub](https://hub.docker.com/r/iokaio/munarium/tags) |
| OCI index | `sha256:55078aa474c214dd68d84bfe92d7c6ce2d696fad0f36cc5dd270b160d8c1ec4f` |
| AMD64 manifest | `sha256:b88fe105781bb1ac477f91b7767b9c38d7ae1bca29c1150e6cc9590addca573e` |
| ARM64 manifest | `sha256:540da00b6f87a27dea2c88e9ef231e59e494fc29e63fbff74f933798b29724db` |
| Image and acceptance-suite source | [`eaa04ac6da25cb332b674c6535013a19b87fa0e7`](https://github.com/iokaio/munarium/commit/eaa04ac6da25cb332b674c6535013a19b87fa0e7), tagged [`v1.3.0`](https://github.com/iokaio/munarium/releases/tag/v1.3.0) |

All 12 required main-branch checks passed on this exact source. Both architectures
passed OCI audits, HIGH/CRITICAL vulnerability and secret scans, readiness/version,
REST/gRPC authentication, PostgreSQL governance and persistence, and CLI checks.
Real Ollama completion, embeddings, retrieval and restart persistence passed on
both local artifacts and both exact platform manifests pulled from Docker Hub.
AMD64 ran natively; ARM64 ran under emulation, not on physical ARM64 hardware.
Cargo-inclusive SBOM and build provenance attestations accompany the index.

The synthetic rehearsal preserved 1.2.1 data through upgrade to 1.3.0, then
restored its pre-upgrade backup into 1.2.1 **before policy activation**. A second
upgrade activated governance profiles and guarded commands and applied source
holds/denials. Profile receipts, completed replay, unresolved-command protection
and denied source reads survived process reopen and an actual database restore
into 1.3.0, checked against the retained authority records. This does not qualify
production backup restoration, database crashes, stale backups missing newer
authority, or exactly-once remote effects.

Migrations 0035–0040 require upgrading every relevant reader and writer before
new policies are activated. An older image cannot open the migrated database;
a pre-upgrade backup alone is insufficient after activation or external effects.
Keep restored systems isolated until authoritative recovery and retention records
are reconciled, and prefer a compatible roll-forward fix. Follow the
[1.3 upgrade guide](https://github.com/iokaio/munarium/blob/v1.5.2/server/docs/guides/server-1.3.md) before upgrading an installation.

```console
docker pull iokaio/munarium@sha256:55078aa474c214dd68d84bfe92d7c6ce2d696fad0f36cc5dd270b160d8c1ec4f
cosign verify --certificate-identity https://github.com/iokaio/munarium-int/.github/workflows/server-release.yml@refs/heads/release/server-1.3.0 --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:55078aa474c214dd68d84bfe92d7c6ce2d696fad0f36cc5dd270b160d8c1ec4f
```

The signature, certificate and transparency-log claim were independently verified.
Anonymous registry retrieval matched the exact certified index bytes and both
platform digests. The signing identity is public and does not require access to
the signing repository. Client packages are released separately; this image
publication does not publish the 1.2.0 SDK source packages.

### Previous image: 1.2.1

The following is the historical 1.2.1 qualification record. `1.2.1` remains
immutable, and `1.2` still identifies this release. `latest` now identifies 1.5.2.

Published and verified on **2026-09-14**:

| Artifact | Identity |
|---|---|
| Server | `1.2.1`, `1.2` on [Docker Hub](https://hub.docker.com/r/iokaio/munarium/tags) |
| OCI index | `sha256:8c937f91b5ab952fa080bdfbc748e041fffd5b69270f5ea4052b96afdebb2df7` |
| AMD64 manifest | `sha256:2515c419524974ca02db10a79631ac75bc451e3253047620b9cacbff69a51141` |
| ARM64 manifest | `sha256:b5f53e3d0f55598d7a99cbeaa0ce0e068bc40863bd2e50a0cd49ab641b71c760` |
| Image and acceptance-suite source | [`c638a8e56fff45cef358ff2f4a5b5ba57957ba59`](https://github.com/iokaio/munarium/commit/c638a8e56fff45cef358ff2f4a5b5ba57957ba59) |

Both architectures passed runtime, authentication, PostgreSQL write/read,
CLI and restart checks, plus real Ollama REST/gRPC completion, embeddings,
retrieval and persistence tests. These tests passed again on exact manifests
pulled from the public registry. AMD64 ran natively; ARM64 ran under emulation,
not on physical ARM64 hardware. Image audits, both-platform security scans and
all 11 main-branch source CI checks passed. The separate Matrix CI and client
checks also passed on this source. These are repeatable synthetic container
checks, not certification of every hosted model or customer installation.

A synthetic database rehearsal passed 1.2.0 → 1.2.1, then restored its pre-upgrade
backup and successfully restarted 1.2.0 with the original data/configuration.
**Rollback requires that database restore**; an older binary cannot open the
new migration 0034. See [upgrade and vocabulary controls](https://github.com/iokaio/munarium/blob/v1.5.2/server/docs/guides/collection-vocabularies.md).
Automatic vocabulary generation is enabled by default and may use configured
paid providers for existing eligible collections after upgrade. Review generated
vocabularies for semantic accuracy and retain administrator editing controls.

Pin and verify the published image:

```console
docker pull iokaio/munarium@sha256:8c937f91b5ab952fa080bdfbc748e041fffd5b69270f5ea4052b96afdebb2df7
cosign verify --certificate-identity https://github.com/iokaio/munarium-int/.github/workflows/server-release.yml@refs/heads/main --certificate-oidc-issuer https://token.actions.githubusercontent.com docker.io/iokaio/munarium@sha256:8c937f91b5ab952fa080bdfbc748e041fffd5b69270f5ea4052b96afdebb2df7
```

The signature was independently verified, including its transparency-log claim,
and anonymous registry retrieval matched the exact certified index bytes.
The signing identity above is the identity in the public certificate; it does
not require access to the operator repository. SBOM and build provenance
attestations accompany the OCI index. Client libraries are published separately
on NuGet, Maven Central, PyPI and crates.io; see the
[client package links and installation guide](https://github.com/iokaio/munarium/blob/v1.5.2/clients/README.md#installation-and-publication).

The previous [1.2.0 release](https://github.com/iokaio/munarium/releases/tag/v1.2.0)
remains at index `sha256:b1ef684bdb4d432dcb3cf750d5cd51938821232f2850496557f3fa95bc213d51`.
Its historical qualification remains separate from this release.

The image includes `LICENSE`, `NOTICE`, and dependency notices under
`/usr/share/licenses/munarium/`. Third-party components retain their own
licenses. [License](https://github.com/iokaio/munarium/blob/v1.5.2/LICENSE) and
[support policy](https://github.com/iokaio/munarium/blob/v1.5.2/SUPPORT.md).

## Building from source

To reproduce a local build, use a
clean, recorded source commit whose Server workspace version is 1.6.0. The OCI
export below builds an OCI archive and does not push it. Use the
[release guide](docs/guides/releasing.md) before
any future publication. Never overwrite immutable published tags, including
`1.6.0`. For database changes and rollback, see the [1.6 upgrade guide](docs/guides/server-1.6.md).
The pinned compiler cross-compiles
both binaries and verifies their architecture and static linkage. A Buildx
builder using the `docker-container` driver supports the OCI export and attestations:

```powershell
docker buildx create --name munarium-builder --driver docker-container
$revision = git rev-parse HEAD
docker buildx build --builder munarium-builder --platform linux/amd64,linux/arm64 `
  --build-arg SOURCE_REVISION=$revision --build-arg BUILD_VERSION=1.6.0 `
  --sbom=SELECT_CATALOGERS=+rust-cargo-lock-cataloger --provenance=mode=max `
  --tag iokaio/munarium:local-1.6.0 `
  --output type=oci,dest=munarium-1.6.0.oci.tar ./server
```

Building ARM64 does not prove it runs: execute and test each platform before
publishing a multi-platform image.

The SBOM includes operating-system packages and the public source's locked Rust
dependencies. The source inventory includes build and development dependencies;
it is broader than the set linked into either executable.
