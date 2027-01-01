# Run Lens locally

Install [rustup](https://rustup.rs/) and run these commands from the checkout.
Rustup uses the pinned toolchain from `rust-toolchain.toml`. The first build
can fetch compiler components and crates. Once cached, the tests run offline
without model weights, GPU, credentials or Server.

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --offline
cargo build --locked --offline
```

To check the feature graphs as well, repeat the clippy and test commands with
`--features cuda`. With [cargo-deny](https://github.com/EmbarkStudios/cargo-deny)
installed, `cargo deny check` and `cargo deny --all-features check` apply the
license, advisory, ban and source policy in [`deny.toml`](../../deny.toml),
as the advisory supply-chain workflow does.

## A local certificate

Lens serves HTTPS by default and does not start without a certificate and
key. For local work, generate a throwaway set into `tls/`, which Git ignores.
It needs `openssl` on `PATH` (Git for Windows includes one):

```sh
python scripts/generate_tls.py --out tls
export LENS_TLS_CERT_FILE=tls/lens.crt LENS_TLS_KEY_FILE=tls/lens.key
```

In PowerShell, set `$env:LENS_TLS_CERT_FILE = "tls/lens.crt"` and
`$env:LENS_TLS_KEY_FILE = "tls/lens.key"`. Callers trust `tls/ca.crt` and use
`https://localhost:8787`. The Windows `curl.exe` (Schannel) also needs
`--ssl-no-revoke`, because the throwaway CA publishes no revocation list;
it still verifies the chain and the host name. To serve plain HTTP instead,
set `LENS_TLS=disabled` with neither file setting and use `http://`; Lens
logs a warning at startup. The [serving guide](../operations/serving.md#tls)
has the rules.

## Default: both stages disabled

`cargo run --locked --offline` starts on `127.0.0.1:8787` with no backend.
In a second terminal, use the executable `curl` (`curl.exe` on Windows).

```sh
curl -i --cacert tls/ca.crt https://localhost:8787/healthz
curl -i --cacert tls/ca.crt https://localhost:8787/readyz
curl -i --cacert tls/ca.crt https://localhost:8787/v1/models
curl -i --cacert tls/ca.crt -H "Content-Type: application/json" --data-binary @tests/fixtures/embed.json https://localhost:8787/v1/embeddings
```

Liveness returns HTTP 204. Readiness returns HTTP 503 with
`{"code":"backend_not_ready"}` and discovery returns an empty list. Each
inference call returns HTTP 503 with `{"code":"inference_unavailable","stage":"embedding"}`
or the `reranking` equivalent. Stop the process with Ctrl+C.

## Reference backend

The reference backend is deterministic and **not a retrieval model**. Use it
for tests and protocol checks only. Set the variables for the current shell
(PowerShell: `$env:LENS_EMBEDDING_BACKEND = "reference"`), then run Lens:

```sh
LENS_EMBEDDING_BACKEND=reference LENS_RERANKING_BACKEND=reference cargo run --locked --offline
curl -s --cacert tls/ca.crt https://localhost:8787/readyz
curl -s --cacert tls/ca.crt https://localhost:8787/v1/models
curl -s --cacert tls/ca.crt -H "Content-Type: application/json" --data-binary @tests/fixtures/reference-embed.json https://localhost:8787/v1/embeddings
curl -s --cacert tls/ca.crt -H "Content-Type: application/json" --data-binary @tests/fixtures/reference-rerank.json https://localhost:8787/v1/rerank
```

Readiness returns HTTP 200 with each stage's served model, `"backend":"reference"`,
`"retrieval_model":false`, the embedding dimension and the request limits.
The rerank fixture returns `{"model":"lens-reference/rerank-v1","results":[{"index":1,"relevance_score":0.6},{"index":0,"relevance_score":0.0}],"usage":{"prompt_tokens":18,"total_tokens":18}}`.
The [endpoint profile](../reference/endpoint-profile.md#lens-1-implemented-profile-clarifications-proposed)
lists every refusal code and the order of checks.

| Variable | Default | Meaning |
|---|---|---|
| `LENS_HOST`, `LENS_PORT` | `127.0.0.1`, `8787` | Listener address. A non-loopback host needs the service bearer or the development override. |
| `LENS_TLS` | `enabled` | `enabled` or `disabled`. `disabled` is the only way to serve plain HTTP. [TLS](../operations/serving.md#tls) |
| `LENS_TLS_CERT_FILE`, `LENS_TLS_KEY_FILE` | unset | PEM certificate chain, leaf first, and its one private key. Both are required unless `LENS_TLS=disabled`, and neither may be set with it. |
| `LENS_SERVICE_BEARER_FILE` | unset | Path to the pool credential, 64 lowercase hexadecimal characters with an optional final newline. Protects inference, discovery and readiness. [Service authentication](../operations/serving.md#service-authentication) |
| `LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK` | `0` | `1` permits an unauthenticated non-loopback listener for an isolated container network. A configured service bearer still applies. |
| `LENS_DEVICE` | `auto` | `auto`, `cpu`, or `cuda`. Auto selects CUDA only after its provider and startup probe succeed, otherwise CPU. CPU uses INT8; CUDA requires FP16 and never falls back when explicitly requested. CUDA is not yet qualified. |
| `LENS_EMBEDDING_BACKEND`, `LENS_RERANKING_BACKEND` | `disabled` | `disabled`, `reference`, or `gte`. |
| `LENS_EMBEDDING_ARTIFACTS`, `LENS_RERANKING_ARTIFACTS` | unset | Artifact directory of a `gte` stage. |
| `LENS_EMBEDDING_MANIFEST_SHA256`, `LENS_RERANKING_MANIFEST_SHA256` | unset | Expected SHA-256 of that directory's `lens-manifest.json`. |
| `LENS_REFERENCE_DIMENSIONS` | `1024` | Reference embedding dimension, 1–4096. Part of the served name. |
| `LENS_MAX_BODY_BYTES` | `262144` | Largest request body. |
| `LENS_MAX_ITEMS` | `64` | Most embedding inputs or rerank documents per request. |
| `LENS_MAX_INPUT_TOKENS` | `512` | Most tokens per input or per query and document pair. |
| `LENS_MAX_BATCH_TOKENS` | `16384` | Most tokens per request. |
| `LENS_MAX_CALL_TOKENS` | Smaller of the input and request token limits (normally 512) | Most positions including padding per model call. |
| `LENS_MODEL_THREADS` | Available processors divided among configured GTE stages, at least one | ONNX Runtime intra-operation threads per stage. |
| `LENS_MAX_IN_FLIGHT`, `LENS_MAX_QUEUE`, `LENS_QUEUE_TIMEOUT_MS` | `4`, `16`, `1000` | Per-stage slots, places per queue and timeout per wait for preparation and execution. |

The defaults are placeholders for local checks, not measured capacity. An
invalid value stops startup with a message naming the variable.

For a bare CPU binary, run `python scripts/onnxruntime_package.py --kind cpu
--platform win-x64 --output <binary-directory> --verify-signature` on Windows;
use `linux-x64` or `linux-arm64` on Linux. The installer downloads and checks
the pinned Microsoft NuGet package before extracting the library and notices.
The optional signature check requires the .NET SDK. No runtime download occurs.
The Linux x86_64 CUDA build uses the nuget.org GPU package and requires CUDA
13 and cuDNN 9. NVIDIA's CUDA 13.1.1 release notes list Linux driver
590.48.01 or newer for that toolkit; the CUDA 13 family supports the 580
driver branch under minor-version compatibility. Use a Turing (compute 7.5)
or newer GPU. Windows CUDA binaries are not currently packaged. See the
[NVIDIA release notes](https://docs.nvidia.com/cuda/archive/13.1.1/cuda-toolkit-release-notes/index.html).
The pinned CUDA container uses CUDA 13.1.1 and cuDNN 9.17.1.4.
The CUDA provider is required and probed before selection. ONNX Runtime may
assign individual graph nodes to its CPU execution provider; Lens logs this
at startup. An unavailable CUDA provider never silently changes an explicit
`cuda` request into a CPU model.

## gte models

Release artifacts enable both gte stages with bundled verified directories.
Source builds can configure stages and verified directories explicitly. The earlier FP16
[manifests](../design/gte-manifests) name `gte-modernbert-base-f16` and
`gte-reranker-modernbert-base-f16`; their SHA-256 values and full upstream
revisions are in the [runtime page](../design/model-runtime.md#model-pair-candidates).
No instructions are added; Server must send plain query and passage text.
Server 1.5.1 can use the gte reranker; semantic embeddings require Server
1.5.2 or later. See the [Server binding](../../README.md#using-lens-with-munarium-server).
The embedder uses CLS pooling followed by L2 normalization. The reranker
returns its raw logit, with higher scores indicating relevance.

CPU uses INT8 and CUDA uses FP16. With `LENS_*_ARTIFACTS`, mount the precision and manifest digest matching the resolved device: INT8 for CPU or FP16 for CUDA. An auto-selected GPU requires FP16 artifacts; a mismatch leaves the stage unready. These variables accept one directory per stage, not both precisions. The INT8 manifest SHA-256 values are
`b41f0bd7c062df1f090e22bc061c5dbc69b4e456bbcb79e9a2fb4c84e94175bf`
for `gte-modernbert-base-int8` and
`8665c2bdfcfeb500953dc12592b7edc913b574a891994d14c2d2d0f4cd1c1cde`
for `gte-reranker-modernbert-base-int8`.

Known limitation: on five synthetic inputs INT8 embedding cosine agreement
with FP32 ranged from 0.95860 to 0.98377. On the authored dense-retrieval
pilot INT8 nDCG@10 was 0.90465 docs / 0.91796 code, versus FP32 0.90528 /
0.93516. See the [evaluation](../design/reranker-eval.md).

Both configs permit 8,192 positions. `LENS_MAX_INPUT_TOKENS` defaults to 512,
and values below 3 or above the model's limit prevent loading. Embedding inputs
and rerank pairs over the configured limit, including special tokens, are refused
with `input_too_long`; neither is truncated. Batches retain the existing
item, body and total-token limits.

## Offline models and local image builds

Release images include verified models. A source build can use
operator-provided read-only directories via `LENS_EMBEDDING_ARTIFACTS` and
`LENS_RERANKING_ARTIFACTS` and the matching `LENS_*_MANIFEST_SHA256` values.
Each directory must contain the checked-in manifest as `lens-manifest.json` and
all files it lists. Overrides must match the resolved precision: CPU INT8 or
CUDA FP16. A mismatch fails readiness. No runtime downloads occur.

To prepare build inputs outside the checkout, run:

```sh
python scripts/prepare_models.py --output /tmp/lens-models --cache /tmp/lens-model-cache
python scripts/onnxruntime_package.py --kind cpu --platform linux-x64 --output /tmp/lens-ort --verify-signature --save-package ort-package.nupkg
docker build --build-context lens-models=/tmp/lens-models -t lens:local .
```

For CUDA, verify the `cuda` NuGet package instead, then build with
`-f Dockerfile.cuda` and the same named context. Remove the local package after
building. These downloads are build-time only. The ignored real-weight tests
require the pinned model files and native ONNX Runtime library.
