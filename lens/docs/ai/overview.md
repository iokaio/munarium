# Overview

## What Lens is and why it exists

Munarium Server retrieves passages with lexical search and a hashed
bag-of-words vector. That finds shared words but not paraphrases. Lens supplies
the two learned-model steps that close the gap, as a separate service the
operator hosts:

- **Embedding**: turn each text into a vector so Server can find passages by meaning.
- **Reranking**: score each candidate passage against the query so Server can reorder the candidates it already selected.

Lens is optional. Server works without it, and each collection is enrolled
separately. Lens runs the models and nothing else: it does not store documents,
build indexes, generate text or decide access. Sources:
[design plan](../design/design-plan.md#responsibilities), root `README.md`.

## Architecture

One Rust process (crate `munarium-lens`, binary `/munarium-lens` in the image)
serves HTTP/1.1 on one port with Axum and Tokio. It has two independent
**stages**, embedding and reranking. Each stage has one backend chosen at
startup:

| Backend | Purpose | Source |
|---|---|---|
| `disabled` | The stage is not served; its route returns 503 `inference_unavailable` | `src/config.rs` |
| `reference` | Deterministic algorithm for tests and protocol checks. Not a retrieval model; reports `"retrieval_model": false` | `src/reference.rs` |
| `gte` | Alibaba-NLP gte ModernBERT models in ONNX format on ONNX Runtime | `src/gte.rs`, `src/manifest.rs` |

The gte stage serves `gte-modernbert-base` (768-dimensional, CLS pooling, L2
normalised) and `gte-reranker-modernbert-base` (raw relevance logit, higher is
more relevant). CPU uses INT8 weights and CUDA uses FP16 weights; the served
model name carries the precision, for example `gte-modernbert-base-int8`.
Source: [model runtime](../design/model-runtime.md).

## Data flow

Startup (`src/lib.rs`, `serve_with` and `AppState::from_config`):

1. Read `LENS_*` variables. An invalid value stops startup with a message naming the variable.
2. Read the service bearer file if configured. Refuse a non-loopback listener that has neither a bearer nor the development override.
3. Resolve the device (`auto`, `cpu` or `cuda`).
4. For each gte stage, check the manifest digest against the digest compiled into the binary, verify every listed file's size and SHA-256, then load the model.
5. Run a fixed synthetic probe through each loaded stage. A stage that fails to load or probe is `failed` and refuses work; the process keeps running.

Request (`src/lib.rs`, `embed` and `rerank`):

1. Check the bearer, if configured, before reading the body.
2. Validate media type, body size and JSON shape.
3. Check the stage is ready and `model` equals its exact served name.
4. Count items, then tokens per input and per request, and refuse a request over any limit. Nothing is truncated.
5. Wait for an execution slot in a bounded queue, or refuse as `overloaded`.
6. Run inference off the async runtime, validate counts, dimensions and finite values, and return the whole result or none of it.

## Invariants

Preserve these when changing Lens or building on it.

- **Server owns governance.** Server authorizes the caller, collection and tenant placement, meters usage, and validates and releases citations. Lens authenticates only the calling service with a shared pool bearer. Source: [design plan](../design/design-plan.md#responsibilities), `src/service_auth.rs`.
- **Exact model identity.** A request must name the stage's exact served model. Any change to weights, tokenizer or precision gets a new name. A new embedding model requires a new index in Server. Source: [artifacts and offline serving](../design/artifacts-and-serving.md).
- **Offline verified artifacts.** Lens makes no network requests when serving. It loads only files that match a manifest whose digest is pinned in the binary (`docs/design/gte-manifests/`). Source: `src/gte.rs`, `src/manifest.rs`.
- **Content-free errors and logs.** A refusal body is `{"code":...,"stage":...}` with no request text. Logs carry stage, device and failure category only. Source: [endpoint profile](../reference/endpoint-profile.md).
- **No instruction prefixes.** Lens embeds and scores each string as sent. Server owns any query or passage instruction. Source: [decision register](../design/decisions.md), "Instruction prefixes".
- **Whole results only.** Rerank returns every input index exactly once. Embedding returns one row per input in input order. A backend fault returns 500 `inference_failed` with no partial result.
- **Loopback by default.** The listener is `127.0.0.1:8787` unless configured otherwise.
- **HTTPS by default.** From 1.6.0 the listener serves TLS with the certificate and key in `LENS_TLS_CERT_FILE` and `LENS_TLS_KEY_FILE`, and does not start without them unless `LENS_TLS=disabled` says so. The TLS port never answers plain HTTP. Source: `src/tls.rs`, `src/config.rs`.

## Limits and known gaps

- Production qualification is pending for CPU and CUDA. CUDA FP16 passed a single-host pilot only. Source: root `README.md`.
- Default request and queue limits are placeholders, not measured capacity. Memory and throughput figures are not published.
- Inputs longer than `LENS_MAX_INPUT_TOKENS` (default 512, model maximum 8,192) are refused, not truncated.
- INT8 embeddings differ from FP32: cosine agreement of 0.95860 to 0.98377 on five synthetic inputs. Source: [local development guide](../guides/local-development.md#gte-models).
- Lens makes no outbound connection and has no CA bundle; it reads its certificate once at startup and has no reload. It reads no caller deadline header, exposes [stage counters](../operations/serving.md#stage-metrics) on the service listener and caches nothing. Queue wait is bounded by `LENS_QUEUE_TIMEOUT_MS`. Source: `src/lib.rs`, [endpoint profile](../reference/endpoint-profile.md).
- The wire profile is marked "proposed" until the platform hub exports it. Source: [endpoint profile](../reference/endpoint-profile.md).
- The 1.6.0 CPU and CUDA images are signed and carry CycloneDX SBOM and release-evidence attestations. See the [release guide](../guides/release.md) for the evidence and the verification commands.
- Windows CUDA binaries are not packaged, and the CUDA image is Linux amd64 only.
- Training-data provenance review of the gte models is pending; the maintainer accepted shipping before it. Both model cards declare Apache-2.0. Source: [model runtime](../design/model-runtime.md).
- `SECURITY.md` and `SUPPORT.md` still describe Lens as a loopback-only scaffold. Rely on the code and the pages above for current behaviour.
