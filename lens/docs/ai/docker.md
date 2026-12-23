# Using the Docker image in another project

Sources: `Dockerfile`, `Dockerfile.cuda`, `src/config.rs`, `src/lib.rs`, `src/tls.rs`,
[DOCKERHUB.md](../../DOCKERHUB.md), the root `README.md`,
[serving guide](../operations/serving.md), and the public Docker Hub tag list
queried on 9 December 2026 UTC.

## Images and tags

Repository: `docker.io/iokaio/munarium-lens`. There is no GHCR or other public
registry copy.

| Tag | Variant | Platforms | Models inside |
|---|---|---|---|
| `1.6.0`, `1.6`, `latest` | CPU | linux/amd64, linux/arm64 | INT8 embedding and reranker |
| `1.6.0-cuda`, `1.6-cuda`, `latest-cuda` | CUDA | linux/amd64 | FP16 and INT8 embedding and reranker |
| `1.5.3`, `1.5` | Earlier CPU release | linux/amd64, linux/arm64 | INT8 embedding and reranker |
| `1.5.3-cuda`, `1.5-cuda` | Earlier CUDA release | linux/amd64 | FP16 and INT8 embedding and reranker |
| `1.5.2` | Earlier CPU release | linux/amd64, linux/arm64 | INT8 embedding and reranker |
| `1.5.2-cuda` | Earlier CUDA release | linux/amd64 | FP16 and INT8 embedding and reranker |
| `1.5.1` | Earlier CPU release | linux/amd64, linux/arm64 | None baked in |
| `1.5.1-cuda` | Earlier CUDA release | linux/amd64 | None baked in |

Pin the 1.6.0 version tag or the published digest for the variant you deploy.

| Tag | Published digest |
|---|---|
| `1.6.0` | `sha256:05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990` |
| `1.6.0-cuda` | `sha256:8776a2b0cc6099ec470937032026ac047864266dfef4e98f182a79987d3f72c5` |

To verify the signature and the SBOM and release-evidence attestations,
follow [Verify an image](../guides/release.md#verify-an-image).

## What the image does by default

- Entrypoint `/munarium-lens`, no arguments. Any argument is an error (`src/main.rs`).
- Runs as user `65532:65532`. Exposes port `8787`.
- Sets `LENS_EMBEDDING_BACKEND=gte` and `LENS_RERANKING_BACKEND=gte`, and loads the models baked in at `/models`.
- Listens on `127.0.0.1:8787` **inside the container** unless `LENS_HOST` is set. A container that must accept traffic from other containers or a published port needs `LENS_HOST=0.0.0.0`.
- With a non-loopback `LENS_HOST`, startup fails unless `LENS_SERVICE_BEARER_FILE` is set or `LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK=1` is set.
- From 1.6.0, serves HTTPS and does not start without `LENS_TLS_CERT_FILE` and `LENS_TLS_KEY_FILE`, unless `LENS_TLS=disabled` is set. The 1.5.3 image serves plain HTTP and ignores these settings. See [HTTPS from 1.6.0](#https-from-160).
- Needs no outbound network access. Mount the certificate and key when TLS is enabled.
- Logs to standard error, without request content.

## HTTPS from 1.6.0

Lens 1.6.0 requires a certificate and key by default. When upgrading from
1.5.3, configure transport in the same change as the image tag. See the
[upgrade guide](../operations/upgrade-1.6.md).

Get a certificate whose names include the host name callers use (`lens` on a
Compose network, `localhost` on the host), with its key and the CA that signed
it. Use the organization's authority, the set from Munarium Server's
`munarium-server tls-init`, or for a local stack a throwaway set from this
repository:

```sh
python scripts/generate_tls.py --out tls
```

User 65532 inside the container must be able to read both files. On a Linux
host, `sudo chown 65532:65532 tls/lens.key` keeps the key private to that user;
Docker Desktop bind mounts are readable as they are. Never commit `tls/`.

Generate a service bearer for the Compose example and make its file readable
by user 65532 in the container.

```sh
openssl rand -hex 32 > lens-bearer.txt
```

```yaml
services:
  lens:
    image: docker.io/iokaio/munarium-lens:1.6.0
    environment:
      LENS_HOST: "0.0.0.0"
      LENS_SERVICE_BEARER_FILE: /run/secrets/lens_bearer
      LENS_TLS_CERT_FILE: /run/secrets/lens_cert
      LENS_TLS_KEY_FILE: /run/secrets/lens_key
    secrets:
      - lens_bearer
      - lens_cert
      - lens_key
    # Omit ports when only services on the Compose network call Lens.
    ports:
      - "127.0.0.1:8787:8787"

secrets:
  lens_bearer:
    file: ./lens-bearer.txt
  lens_cert:
    file: ./tls/lens.crt
  lens_key:
    file: ./tls/lens.key
```

Callers trust `tls/ca.crt` and use `https://lens:8787` on the Compose network,
or `https://localhost:8787` from the host. The port does not answer plain
HTTP. Server takes the CA in `MUNARIUM_CA_BUNDLE_FILE`. Send the bearer in the
`Authorization` header on `/readyz` and the `/v1` routes. `/healthz` is public.

For an isolated local experiment without a bearer, remove the bearer setting
and secret from the example and set
`LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK: "1"`.

To keep plain HTTP on 1.6.0, for example behind a load balancer that
terminates TLS on a trusted network, set `LENS_TLS: "disabled"` and no
certificate setting. Lens logs a warning at startup, and Server then needs
`MUNARIUM_OUTBOUND_TLS=optional` to call its `http://` address. The rules
are in the [serving guide](../operations/serving.md#tls).

## Running Lens beside Munarium Server

Lens 1.6.0 embeddings need Server 1.5.2 or later; the reranker also works with
Server 1.5.1 (see [Integration](integration.md#version-compatibility)). The
root README's section
[Using Lens with Munarium Server](../../README.md#using-lens-with-munarium-server)
has a two-container evaluation: it creates a private Docker network, starts
`docker.io/iokaio/munarium-lens:1.6.0` on it with the name `lens`, and starts
`docker.io/iokaio/munarium:1.6.0` with `MUNARIUM_INFERENCE=enabled`. Copy the commands
from that section. Three facts matter when adapting them:

- The evaluation explicitly uses plain HTTP at `http://lens:8787/v1`. With TLS enabled, use `https://lens:8787/v1`, a certificate that names `lens` and a CA trusted by Server. Lens needs no published port on the shared network.
- The walkthrough runs Lens without a bearer and Server with a memory store and a public evaluation token. It is for an isolated evaluation and does not create a semantic index.
- Semantic indexing needs PostgreSQL with pgvector and the registration, binding and enrollment steps in the [Server Lens guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/lens.md). Outside an isolated evaluation, use a service bearer and private TLS.

## Health and readiness

| Probe | Meaning | Use |
|---|---|---|
| `GET /healthz` | 204, no body: the process is up. Says nothing about models. | Liveness |
| `GET /readyz` | 200 with stage details when every configured stage loaded and passed its probe; otherwise 503 `{"code":"backend_not_ready"}`. Needs the bearer when one is configured. | Readiness, before sending work |

The CPU image is built `FROM scratch` and contains no shell, `curl` or `wget`,
so a compose `healthcheck` that runs a command inside the container cannot
work. Probe from the calling service or the orchestrator's HTTP probe instead,
and have the caller retry until `/readyz` returns 200. Models load before
readiness, so allow for startup time; no figure is published.

Check a running 1.6.0 service over HTTPS (for 1.5.3, use
`http://127.0.0.1:8787` without `--cacert`):

```sh
curl -i --cacert tls/ca.crt https://localhost:8787/healthz
curl -s --cacert tls/ca.crt -H "Authorization: Bearer $(cat lens-bearer.txt)" https://localhost:8787/readyz
curl -s --cacert tls/ca.crt -H "Authorization: Bearer $(cat lens-bearer.txt)" https://localhost:8787/v1/models
```

An orchestrator's HTTPS probe works against the TLS port; a plain HTTP probe
does not.

Read the served model names from `/v1/models` or `/readyz` and use them
verbatim in requests. On the CPU image they are `gte-modernbert-base-int8` and
`gte-reranker-modernbert-base-int8`.

## CUDA image

Use the `1.6.0-cuda` tag and give the container a GPU, for example
`docker run --gpus all` or a compose device reservation. With the default
`LENS_DEVICE=auto`, Lens uses CUDA and the FP16 models when the CUDA provider
and a startup probe succeed, and otherwise CPU and INT8. The served model names
then end in `-f16` instead of `-int8`, so read them from `/v1/models` rather
than hard-coding them. `LENS_DEVICE=cuda` requires CUDA and leaves the stages
unready when it is unavailable. Host requirements (CUDA 13, driver versions)
are in the [local development guide](../guides/local-development.md#reference-backend).

## Optional volumes: overriding the baked models

To serve operator-supplied model directories, mount one read-only directory
per stage and set its manifest digest:

| Variable | Value |
|---|---|
| `LENS_EMBEDDING_ARTIFACTS`, `LENS_RERANKING_ARTIFACTS` | Path of the mounted directory, which contains `lens-manifest.json` and every file it lists |
| `LENS_EMBEDDING_MANIFEST_SHA256`, `LENS_RERANKING_MANIFEST_SHA256` | Lowercase hex SHA-256 of that `lens-manifest.json` |

The manifest must be one of the four pinned in `docs/design/gte-manifests/`
and must match the resolved device: INT8 for CPU, FP16 for CUDA. A mismatch
leaves the stage unready. Arbitrary models cannot be loaded this way.

## Running only the test backend

For tests of calling code that need deterministic output and no model load,
override the backends. The reference backend is not a retrieval model.

```sh
docker run --rm -p 127.0.0.1:8787:8787 \
  -e LENS_HOST=0.0.0.0 -e LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK=1 \
  -e LENS_TLS=disabled \
  -e LENS_EMBEDDING_BACKEND=reference -e LENS_RERANKING_BACKEND=reference \
  docker.io/iokaio/munarium-lens:1.6.0
```

Its served names are `lens-reference/embedding-v1-1024d` (the dimension follows
`LENS_REFERENCE_DIMENSIONS`) and `lens-reference/rerank-v1`.
