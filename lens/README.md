# Munarium Lens

Munarium Lens is the optional self-hosted embedding and reranking endpoint for
[Munarium Server](https://github.com/iokaio/munarium/blob/main/server/README.md). The default build includes
the gte ModernBERT pair through ONNX Runtime and the
synthetic reference backend. Release artifacts enable both stages from bundled
models. The listener is loopback-only by default and, from 1.6.0, serves HTTPS.
Production qualification is pending.

CPU inference uses INT8; CUDA FP16 has passed a single-host pilot but remains
subject to production qualification. A
verified ONNX Runtime native library must be placed beside the bare executable.
The synthetic reference backend remains available without model assets.

The embedding model returns 768-dimensional normalized CLS vectors. The
reranker returns a raw relevance logit. Both take plain text without Server
instruction prefixes. Changing embedding models requires a new index. See the
[model decision](docs/design/decisions.md), [runtime](docs/design/model-runtime.md)
and [pilot](docs/design/reranker-eval.md).

## Using Lens with Munarium Server

Server can use Lens for semantic retrieval and reranking of authorized
candidates. Lens 1.6.0 serves 768-dimensional embeddings; Server 1.5.1 accepts
only 1,024-dimensional semantic indexes. Server 1.5.2 and later accept 64 to
4,096.

| Lens | Server | Embeddings | Reranking |
|---|---|---|---|
| 1.5.2, 1.5.3 or 1.6.0 | 1.5.1 | Not supported: Server requires 1,024 dimensions | Supported |
| 1.5.2, 1.5.3 or 1.6.0 | 1.5.2 or later | Supported at 768 dimensions | Supported |

The current images are Lens 1.6.0, Server 1.6.0 and Matrix 1.6.0.
Matrix sends structured evidence to Server and has no direct Lens connection.
See the [integration guide](docs/ai/integration.md) for the Server and Matrix
image digests and the [Lens release record](docs/guides/release.md) for the
CPU and CUDA digests.

From Lens 1.6.0, a ready `/readyz` response carries a top-level `version`
field with the running Lens release. Server 1.6.0's live inference check
shows it; an earlier Lens omits the field, and Server reports "version not
reported". The field is additive and changes nothing else in the response.

Lens 1.6.0 serves HTTPS by default and requires a certificate and key in
`LENS_TLS_CERT_FILE` and `LENS_TLS_KEY_FILE`. Server calls
`https://lens:8787/v1` and trusts the CA through `MUNARIUM_CA_BUNDLE_FILE`.
See the [serving guide](docs/operations/serving.md#tls) for the certificate
requirements and the [Docker page](docs/ai/docker.md#https-from-160) for a
Compose example.

For a temporary local evaluation, place both 1.6.0 containers on a private
Docker network. This example uses explicit plain HTTP opt-outs on both
services, a memory store and a public evaluation token. It does not create
a semantic index.

```sh
docker network create lens-evaluation
docker run -d --rm --name lens --network lens-evaluation \
  -e LENS_HOST=0.0.0.0 -e LENS_TLS=disabled -e LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK=1 \
  docker.io/iokaio/munarium-lens:1.6.0
docker run --rm --name munarium-evaluation --network lens-evaluation \
  -p 127.0.0.1:8080:8080 -p 127.0.0.1:50051:50051 \
  -e MUNARIUM_STORE=memory -e MUNARIUM_SOURCE_STORE=mem -e MUNARIUM_AUTH_MODE=static \
  -e MUNARIUM_STATIC_TOKENS=evaluation-token:evaluation:rw \
  -e MUNARIUM_TLS=disabled -e MUNARIUM_OUTBOUND_TLS=optional \
  -e MUNARIUM_INFERENCE=enabled docker.io/iokaio/munarium:1.6.0
```

After stopping Server, stop Lens with `docker stop lens` and remove the network
with `docker network rm lens-evaluation`. For semantic indexing,
use PostgreSQL with pgvector, a builder and management credentials; register and
probe the provider, bind a collection, build its index and enroll it as shown
in the [Server Lens guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/lens.md).
Use a service bearer and TLS outside an isolated evaluation.

For the CPU image, configure this Server `ProviderConfig` and collection binding:

```yaml
apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {name: lens}
spec:
  provider: openai-compatible
  endpoint: http://lens:8787/v1
  models:
    embed: [gte-modernbert-base-int8]
    rerank: [gte-reranker-modernbert-base-int8]
  inference:
    embedDimensions: 768
  budgets:
    dailyTotalTokens: 2000000
```

With Lens 1.6.0 serving TLS, the endpoint is `https://lens:8787/v1`.

```json
{
  "expected_revision": 0,
  "provider_config": "lens",
  "embedding": {"model": "gte-modernbert-base-int8"},
  "rerank": {"model": "gte-reranker-modernbert-base-int8", "max_candidates": 20},
  "timeout_ms": 5000
}
```

For Server 1.5.1, configure reranking alone: omit `models.embed`,
`inference.embedDimensions` and the binding's `embedding` field. The
768-dimensional embedding binding requires Server 1.5.2 or later.

Omit `embedding.query_instruction`, `embedding.passage_instruction` and
`rerank.instruction`: gte takes plain text. For CUDA FP16, use
`gte-modernbert-base-f16` and `gte-reranker-modernbert-base-f16` in both
places. Match the names actually advertised by `/v1/models`: CUDA auto mode
uses INT8 when no usable GPU is present. Changing embedding identity or
precision requires a new semantic index. See the
[Server inference-endpoints guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/inference-endpoints.md)
for provider application, authentication, placement and enrollment.

## Quick start

For a local-only development service, run the CPU image with plain HTTP.

```sh
docker run --rm -p 127.0.0.1:8787:8787 -e LENS_HOST=0.0.0.0 -e LENS_TLS=disabled -e LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK=1 docker.io/iokaio/munarium-lens:1.6.0
```

The Linux amd64 `1.6.0-cuda` variant includes FP16 and INT8 models; add `--gpus all` to
use FP16 on a usable GPU, or omit it for CPU INT8. The unauthenticated override
above is for local development. For service access, use a service bearer and
TLS as described in the [serving guide](docs/operations/serving.md). Containers
need `LENS_HOST=0.0.0.0` to accept forwarded connections; the host port can
remain restricted to loopback.

Lens makes no runtime downloads. Operators may override each stage with a
read-only directory and pinned manifest digest; see the
[local guide](docs/guides/local-development.md). Lens verifies every file
before loading. The [pinned manifests](docs/design/gte-manifests) identify the
model revisions and hashes. The Alibaba-NLP model cards declare Apache-2.0;
training-data provenance review remains pending with the maintainer's acceptance
of shipping before review. Verify image signatures as described in the
[release guide](docs/guides/release.md).

## Documentation

The [documentation index](docs/README.md) lists every document by section, with
reading paths for evaluators, operators, integrators, security reviewers and
release reviewers. AI agents should start at the [AI-readable docs](docs/ai/README.md),
also listed in [llms.txt](llms.txt).

[Documentation index](docs/README.md) · [Design plan](docs/design/design-plan.md) · [Design index](docs/design/README.md) ·
[Operations](docs/operations/README.md) · [Contributing](CONTRIBUTING.md) ·
[Security](SECURITY.md) · [Third-party notices](THIRD_PARTY_NOTICES.md)
