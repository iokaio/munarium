<!-- SPDX-License-Identifier: Apache-2.0
Self-hosted semantic retrieval and reranking for Munarium Server.
-->
# Munarium Lens

Munarium Lens is an optional self-hosted inference endpoint for Munarium Server. It provides embeddings for semantic retrieval and reranking for results already selected by Server. Server controls enrollment, authorization, placement and citation release. Production qualification is pending.

The CPU image supports Linux amd64 and arm64 and includes verified INT8 weights. The `-cuda` image supports Linux amd64 and includes FP16 and INT8 weights. Lens verifies model files at startup and makes no serving-time downloads.

## Current tags

| Variant | Tags |
|---|---|
| CPU | `1.6.0`, `1.6`, `latest` |
| CUDA | `1.6.0-cuda`, `1.6-cuda`, `latest-cuda` |

## Quick start

The local CPU example explicitly uses plain HTTP and allows unauthenticated requests. Keep it on loopback for isolated development.

```sh
docker run --rm -p 127.0.0.1:8787:8787 -e LENS_HOST=0.0.0.0 -e LENS_TLS=disabled -e LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK=1 docker.io/iokaio/munarium-lens:1.6.0
```

For the CUDA image use the `1.6.0-cuda` tag and add `--gpus all`. `LENS_DEVICE=auto` selects CUDA after its provider and startup probe succeed, otherwise CPU. Set `LENS_DEVICE=cpu` to force INT8 CPU or `LENS_DEVICE=cuda` to require FP16 CUDA without fallback. CUDA production qualification remains pending.

## Service configuration

Lens listens on `127.0.0.1:8787` by default. A container accepting forwarded traffic needs `LENS_HOST=0.0.0.0`. For service use, mount a pool credential read-only and set `LENS_SERVICE_BEARER_FILE` to its path. The file contains 32 random bytes encoded as 64 lowercase hexadecimal characters. Configure Server with the same credential. See the [serving guide](https://github.com/iokaio/munarium/blob/main/lens/docs/operations/serving.md).

## HTTPS from 1.6.0

From 1.6.0 the image serves HTTPS by default. Mount a PEM certificate chain (leaf first) and its private key, readable by user 65532, and set `LENS_TLS_CERT_FILE` and `LENS_TLS_KEY_FILE` to their paths. Without them Lens stops at startup with an error that names the setting. The certificate must list the host name callers use, such as `lens` on a Compose network; callers trust its CA (Server through `MUNARIUM_CA_BUNDLE_FILE`). The TLS port does not answer plain HTTP. `LENS_TLS=disabled`, with no certificate setting, serves plain HTTP explicitly and logs a warning. Up to 1.5.3 the image serves plain HTTP only; use a private network and terminate TLS before traffic crosses that boundary. See the [TLS section of the serving guide](https://github.com/iokaio/munarium/blob/main/lens/docs/operations/serving.md#tls).

To override baked models, mount a read-only directory for each stage and set `LENS_EMBEDDING_ARTIFACTS` and `LENS_RERANKING_ARTIFACTS` along with their respective `LENS_EMBEDDING_MANIFEST_SHA256` and `LENS_RERANKING_MANIFEST_SHA256` values. The selected directories and pinned manifests must match the resolved device: INT8 for CPU, FP16 for CUDA. See the [model and configuration guide](https://github.com/iokaio/munarium/blob/main/lens/docs/guides/local-development.md).

## Verify images and evidence

The 1.6.0 CPU and CUDA images are signed and carry CycloneDX SBOM and release-evidence attestations. Use cosign to verify both published digests against the release workflow identity.

```sh
IDENTITY=https://github.com/iokaio/munarium-lens/.github/workflows/release.yml@refs/heads/main
ISSUER=https://token.actions.githubusercontent.com
CPU_IMAGE=docker.io/iokaio/munarium-lens@sha256:05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990
CUDA_IMAGE=docker.io/iokaio/munarium-lens@sha256:8776a2b0cc6099ec470937032026ac047864266dfef4e98f182a79987d3f72c5

for IMAGE in "$CPU_IMAGE" "$CUDA_IMAGE"; do
  cosign verify --certificate-identity "$IDENTITY" --certificate-oidc-issuer "$ISSUER" "$IMAGE" &&
    cosign verify-attestation --type cyclonedx --certificate-identity "$IDENTITY" --certificate-oidc-issuer "$ISSUER" "$IMAGE" &&
    cosign verify-attestation --type https://ioka.io/munarium-lens/release-evidence/v1 --certificate-identity "$IDENTITY" --certificate-oidc-issuer "$ISSUER" "$IMAGE" &&
    cosign download attestation "$IMAGE" || exit 1
done
```

For `1.5.1` and `1.5.1-cuda`, use the earlier mirror workflow identity instead:

```sh
MIRROR_IDENTITY=https://github.com/iokaio/munarium-lens/.github/workflows/release-mirror-dockerhub.yml@refs/heads/main
cosign verify --certificate-identity "$MIRROR_IDENTITY" --certificate-oidc-issuer "$ISSUER" docker.io/iokaio/munarium-lens:1.5.1
```

The `release.yml` identity applies from 1.5.2 onward. Versions 1.5.1 and 1.5.2, including their CUDA variants, are signed but do not have SBOM or release-evidence attestations. Attestations start with 1.5.3. See the [release guide](https://github.com/iokaio/munarium/blob/main/lens/docs/guides/release.md) for the evidence predicate and release process.

## Server compatibility

Embedding support requires Munarium Server 1.5.2 or later; reranking requires Server 1.5.1 or later. See [Lens README](https://github.com/iokaio/munarium/blob/main/lens/README.md) and configure and enroll Lens using the [Server Lens guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/lens.md). See the [Lens source](https://github.com/iokaio/munarium/tree/main/lens), [design](https://github.com/iokaio/munarium/blob/main/lens/docs/design/design-plan.md), and [security policy](https://github.com/iokaio/munarium/blob/main/lens/SECURITY.md).
