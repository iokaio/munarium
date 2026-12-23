# Compact cross-encoder rerankers: evaluation (experimental)

Historical pilot on branch `exp/reranker-eval`; see the [decision](decisions.md) for the accepted model and current support. Every number below is a
**CPU-indicative pilot** on authored, non-held-out queries. None of it is
qualification evidence (LENS-2, LENS-3 and I3 remain the qualification path).

## Backends

At evaluation time, the cargo feature `cross-encoder` was opt-in. Set
`LENS_RERANKING_BACKEND=cross-encoder`. Reranking only; embedding is refused.
Weights load only from an operator directory verified against a SHA-256
manifest (`LENS_RERANKING_MANIFEST_SHA256`). The wire contract is unchanged
(`/v1/rerank`, `/readyz`, `/v1/models`). Dispatch is on `architectures[0]`.
Each pair is scored alone (no padding). The score is the raw single-label
logit: higher is more relevant, scale differs per model, and scores are only
comparable within one response. The Server rerank instruction must be empty.

| Model | Served name | Architecture | Max positions | Score | Pinned revision |
|---|---|---|---|---|---|
| mxbai-rerank-xsmall-v1 | `mxbai-rerank-xsmall-v1-f32` | DebertaV2 | 512 | logit | `b5c6e9da73abc3711f593f705371cdbe9e0fe422` |
| gte-reranker-modernbert-base | `gte-reranker-modernbert-base-f32` | ModernBert | 8192 | logit | `f7481e6055501a30fb19d090657df9ec1f79ab2c` |
| ms-marco-MiniLM-L6-v2 | `ms-marco-minilm-l6-v2-f32` | Bert (pooler + linear head added in Lens) | 512 | logit | `233902d25c440f23af6f7d6e94d2946bac0bee0a` |

Manifest SHA-256 values: mxbai `db8b8975…15dbe`, gte `982524e3…c3072`,
MiniLM `5bcf6b13…67eb`; the historical manifests were retained at the evaluation branch commit.

At evaluation time, pairs were truncated to the model's `max_position_embeddings`
(`LongestFirst`), dropping the tail silently. `LENS_MAX_INPUT_TOKENS`
defaults to 512 and is refused at load if above the model's positions.

**Licence:** MiniLM was trained on MS MARCO, whose terms are non-commercial
research. It is an evaluation baseline only; a licence review is required
before it could ship. The later maintainer decision records the gte licence and pending provenance review.

Candle 0.11.1 gaps worked around: `ModernBertForSequenceClassification`
applies softmax and keeps its head private (Lens builds its own head); Candle's
`Config` drops `classifier_config` (Lens reads `classifier_pooling` from raw
JSON); DeBERTa has `todo!()` for `z_steps > 1`; `prepare_4d_attention_mask`
hard-codes F32. Real-weight Lens logits match the Transformers reference to
about 1e-6 on the model-card examples (ignored tests,
`LENS_CROSS_ENCODER_TEST_DIR`).

## Method

- Fixture: the public I3 pilot fixture at Server commit `903f9932…`, read with
  `git show` (read-only). 70 queries: 36 documentation, 34 source.
- Corpus: fixture globs applied; `i3_*` files excluded; CRLF normalised.
- Candidates: a deterministic BM25 (k1 1.2, b 0.75, lowercase `[a-z0-9]+`
  tokens, underscores split), **not** Server retrieval. Chunks follow a port of
  the Server's `para@1` (800 chars).
- Protocol `chunk`: top 20 chunks per query, all 70 queries. Metrics are
  computed on files (distinct paths in first-occurrence order), graded nDCG@10,
  MRR@10, recall@10.
- Protocol `file8k`: top 20 whole files cut to 8,192 bytes, **one query per
  family** (latency/truncation probe; anecdotal).
- Qwen3 gets `<Instruct>: … <Query>: …` with the instruction "Given a web
  search query, retrieve relevant passages that answer the query"; the
  cross-encoders get the plain query. `LENS_MAX_INPUT_TOKENS`: 4096 (Qwen3,
  gte), 512 (mxbai, MiniLM).
- Harness: `scripts/rerank_eval.py` starts the real binary on loopback and
  posts to `/v1/rerank`. Load time is time to `/readyz`; peak RSS is the
  process peak working set. One warm-up request; per-pair = request / 20.
- Host: Windows, CPU, FP32, shared with other activity.

## Results (CPU-indicative pilot)

nDCG@10 / MRR@10 / recall@10, `chunk` protocol:

| Arm | Documentation (n=36) | Source (n=34) |
|---|---|---|
| No rerank (BM25) | 0.873 / 0.854 / 0.963 | 0.951 / 0.956 / 1.000 |
| Qwen3-Reranker-0.6B | 0.930 / 0.944 / 0.972 | 0.976 / 0.985 / 1.000 |
| mxbai-xsmall | 0.914 / 0.935 / 0.972 | 0.970 / 0.985 / 1.000 |
| gte-modernbert | 0.919 / 0.926 / 0.986 | 0.975 / 0.985 / 1.000 |
| MiniLM-L6 | 0.904 / 0.896 / 0.986 | 0.972 / 0.985 / 1.000 |

All rerankers improve on BM25 for documentation; source is near ceiling. With
34–36 queries the differences between rerankers are not significant.

`file8k` (n=1 per family, anecdotal) docs nDCG / recall: BM25 0.596 / 1.0;
Qwen3 0.983 / 1.0; mxbai 0.726 / 0.333; gte 0.830 / 0.667; MiniLM 0.726 /
0.333. All arms 1.0 on source. The 512-token models cut most of an 8 KiB
document, which explains their drop; chunks (about 200 tokens) avoid this.

Latency, `chunk` protocol (request of 20 pairs):

| Arm | Request p50 / p95 | Pair p50 / p95 | Load | Peak RSS |
|---|---|---|---|---|
| Qwen3 | 37.9 / 142.2 s | 1,895 / 7,108 ms | 10.2 s | 3.64 GB |
| mxbai | 6.84 / 10.27 s | 348 / 513 ms | 1.6 s | 537 MB |
| gte | 8.79 / 12.0 s | 441 / 600 ms | 2.9 s | 1.22 GB |
| MiniLM | 1.54 / 8.69 s | 77 / 434 ms | 0.52 s | 198 MB |

Latency, `file8k` (2 requests, so p95 is meaningless):

| Arm | Request p50 | Pair p50 | Load | Peak RSS |
|---|---|---|---|---|
| Qwen3 | 733.7 s | 36.7 s | 12.4 s | 3.64 GB |
| mxbai | 21.7 s | 1,084 ms | 1.3 s | 537 MB |
| gte | 219 s | 10,957 ms | 3.0 s | 2.38 GB |
| MiniLM | 11.6 s | 578 ms | 1.1 s | 198 MB |

Latencies are noisy (shared host, possible thermal slowdown; Qwen3 chunk
requests drifted to 60–95 s late in the run). FP32 CPU Qwen3 is impractical for
long documents. At 20 candidates the cross-encoders are 4 to 25 times faster at
the median and use 3 to 18 times less memory.

## CUDA findings (spike, not shipped)

Environment: GTX 1650 Ti (4 GB, compute 7.5), driver 616.92, Docker
`--gpus all`, image
`nvidia/cuda@sha256:16656a1ef115bca9e1f820c6349876f1486d2b3c9a0e615773799fe402960dc5`
(12.9.2-devel-ubuntu24.04, nvcc 12.9.86). Nothing was installed on the host.
A patched copy of the repo inside the container added
`cuda = ["cross-encoder","candle-core/cuda","candle-nn/cuda","candle-transformers/cuda"]`
with `CUDA_COMPUTE_CAP=75`. The release build took about 4 minutes.

- **FP32 on CUDA works with score parity to CPU FP32 to 5 decimals** on all
  three models. One 20-document request (about 190 tokens each), p50 of 7:
  mxbai 0.64 s, gte 0.98 s, MiniLM 0.18 s, against about 7–9 s, 7–9 s and
  1.5 s on CPU. GPU memory in use 1.7–2.1 GB including context.
- **FP16 failed for all three**: the reranking stage reported `failed` (the
  startup probe or load did not succeed). Errors are content-free by design,
  so the cause was not captured. Inferred causes: F32-hardcoded mask
  (`prepare_4d_attention_mask`) in ModernBERT, F32/U32 relative-position
  tensors in DeBERTa, and dtype mixing in the added BERT head. Needs
  investigation with a debug build.
- Not run: BF16 (no hardware support), `cudnn`, `flash-attn`.
- A shipped `cuda` feature was **not** added. It would need: an FP16 path
  that works, a precision in the manifest and served name (`-f16`), device
  selection and CPU fallback config, a CUDA CI container (compile-only), and
  redistribution review of CUDA runtime libraries.

## WebGPU findings (research only, no spike)

- Candle 0.11.1 has no wgpu/WebGPU backend: `Device` is `Cpu | Cuda | Metal`
  (candle-core 0.11.1 `src/device.rs`). Its features are `accelerate`, `cuda`,
  `cudnn`, `cutile`, `metal`, `mkl`, `nccl`.
- ONNX Runtime's WebGPU provider
  (<https://onnxruntime.ai/docs/execution-providers/WebGPU-ExecutionProvider.html>)
  uses Dawn over D3D12/Vulkan/Metal and ships as a plugin shared library, so it
  adds a runtime binary: against Lens's static, offline, no-binary-download
  design. The `ort` crate (2.0.0-rc.15) exposes `webgpu`, `directml` and
  `cuda` features but defaults to downloading binaries.
- DirectML
  (<https://onnxruntime.ai/docs/execution-providers/DirectML-ExecutionProvider.html>)
  is in sustained engineering, Windows-only.
- `wonnx` 0.5.1 (wgpu) was last updated 2023-09-30: effectively unmaintained.
  `burn-wgpu` is pre-release (0.23.0-pre.3) and needs an ONNX-to-Burn
  conversion step. `tract-onnx` is CPU-only (inferred).
- Op coverage for BERT, DeBERTa and ModernBERT on these runtimes, and ONNX
  export quality for DeBERTa/ModernBERT, is **unverified**.

## Historical recommendation

The following recommendation predates the 5 December ONNX decision.

1. Keep Candle on CPU as the default. The three compact models are viable
   CPU rerankers at 20 candidates; mxbai and gte give the best documentation
   quality among them at 0.5–1.2 GB. Prefer gte if long inputs matter.
2. For GPU, Candle CUDA FP32 is proven here and exact. Qualify FP16 on the
   LENS-2 workstation, after fixing the FP16 load failure, before adding a
   `cuda` feature.
3. Do not pursue WebGPU now: no Candle path, and the alternatives either add a
   binary dependency or are unmaintained or pre-release.
4. Before any shipping: hold-out evaluation, licence review (MiniLM
   especially), Server retrieval candidates rather than BM25, and a decision
   record on adding the backend.

## Not run

Held-out qualification; Server-retrieved candidates; Linux/WSL CI matrix (the
local matrix ran on Windows); BF16 or FP16 CUDA success; cudnn and flash-attn;
any WebGPU spike; paid APIs.

## FP16 ONNX CPU-indicative pilot, 5 December 2026

On a Windows Intel i7-10750H (6 cores, 12 threads), both publisher FP16
exports loaded and ran on CPU with `tract-onnx` 0.23.10 and with Rust `ort`
2.0.0-rc.12 using ONNX Runtime 1.32.0. The runtime comparison used a fixed
15-token input, one warm-up and ten timed inferences per tract graph; p95 is
the nearest-rank maximum. Loads are cold process starts, RSS is peak working
set. These are exploratory measurements, not LENS-2 qualification.

| Stage | Export | Load | p50 / p95 inference | Peak RSS |
|---|---|---:|---:|---:|
| Embedding | FP16 | 1.031 s | 93.0 / 106.8 ms | 608 MB |
| Embedding | FP32 | 1.399 s | 73.8 / 80.8 ms | 1,204 MB |
| Reranking | FP16 | 1.030 s | 101.8 / 115.9 ms | 610 MB |
| Reranking | FP32 | 1.408 s | 70.6 / 94.7 ms | 1,209 MB |

On the published quick-sort pair, tract FP16 returned 2.45508, within the
0.02 absolute test tolerance of ONNX Runtime FP16's 2.46121; ONNX Runtime
FP32 returned 2.46096. For the synthetic embedding, the normalized CLS
components in the test agree with ONNX Runtime within 0.001. The optimized tract graphs exposed 1,432 FP16 and one FP32 output facts for
the embedding model, and 1,450 FP16 and one FP32 for the reranker; kernel
internal precision is implementation-dependent. ONNX Runtime's optimized
reranker graph had 192 casts to FP32 and 49 to FP16, consistent with CPU
upcasting around operations;
its [documentation](https://onnxruntime.ai/docs/performance/model-optimizations/float16.html)
notes the CPU FP16 operator limitation. The two ONNX graphs ran without an
unsupported-operator error in each runtime on this Windows CPU; Linux x86_64
and ARM64 qualification remains separate. A Linux ARM64 musl cross-build of
the `gte,fetch` graph linked and returned a liveness response under emulation.
The experimental Zig cross-link omitted Rust's Cortex-A53 workaround flag and
used Zig's startup object; it is not the native release build and did not run
model inference. The release's native ARM build and runtime remain unverified.

The same 70-query `chunk` fixture and BM25 candidates, scored by the Python
ONNX Runtime FP16 probe using the evaluation harness's candidate and metric
functions, gave nDCG@10 **0.9199 docs / 0.9752 code**. The earlier Candle
FP32 row was 0.919 / 0.975. This is a runtime probe, not held-out quality qualification.

The Lens/tract FP16 `chunk` harness run used the same Server commit and BM25
candidate lists, with four requests in flight. It returned nDCG@10 **0.91945
docs / 0.97521 code**, versus the earlier Candle FP32 0.919 / 0.975. The
corresponding MRR@10 was 0.92593 / 0.98529 and recall@10 was 0.98611 / 1.0.
The 70-request run measured 58.83 / 74.43 s p50 / p95 per request, 2,942 /
3,722 ms per candidate, 3.10 s to readiness and 921 MB peak RSS. These
request timings include four-way concurrency and overlapping builds, and are
not directly comparable to the earlier serial run. Inputs are authored,
non-held-out pilot data; this is not production qualification.

## INT8 ONNX CPU-indicative pilot, 5 December 2026

On the same Windows CPU, the publisher's INT8 exports for both stages ran
with the existing exploratory Python ONNX Runtime 1.32.0 CPU library. This
does not establish operator coverage in the still-unselected release library.
Five fixed synthetic inputs were used, with one warm-up and three timed runs
per input; p95 is the 95th percentile of the 15 timings. Loads are single
session loads and may be affected by OS file caching.

| Stage | Export | Load | p50 / p95 inference |
|---|---|---:|---:|
| Embedding | INT8 | 0.472 s | 11.03 / 13.38 ms |
| Embedding | FP32 | 2.241 s | 19.73 / 23.59 ms |
| Reranking | INT8 | 0.466 s | 14.12 / 15.39 ms |
| Reranking | FP32 | 2.152 s | 24.89 / 29.57 ms |

With padding disabled, the quick-sort reference pair returned an INT8 logit
of 2.20288 in ONNX Runtime 1.32.0 and in the Lens CPU smoke test using the
pinned 1.31.0 native library. The ignored real-weight test uses an absolute
logit tolerance of 0.02 and requires INT8/FP32 embedding cosine above 0.95.
On emulated Linux arm64, Lens and an independent ONNX Runtime 1.31.0 Python
run both returned 2.43968 for that pair; the ARM INT8 embedding's cosine with
the FP32 reference was 0.99639. The quantized score differs across CPU
architectures, so the ignored test records separate x86_64 and ARM references.
Native arm64 inference and retrieval quality remain unqualified.

After CLS pooling and normalization, INT8 versus FP32 cosine agreement on the
five inputs was 0.95949, 0.95860, 0.97024, 0.96721 and 0.98377. The inputs,
in order, were “A synthetic public search query.”, “How do I sort a list of
integers?”, “A short document about scientific measurements.”, “Configure an
offline inference endpoint.” and “A different sentence for similarity
testing.” The minimum
is a loss of 0.04140 from perfect agreement, exceeding the maintainer's 0.01
reporting threshold. These inputs are synthetic and are not a retrieval
quality qualification. The maintainer's decision retains INT8 as the CPU
default. At the time of this pilot, device-specific serving was not yet
implemented; the later CUDA 13 pilot below validates the implemented selection.

The reranker comparison used the same 70-query `chunk` fixture and BM25
candidates as the FP16 pilot, with the two exports run through the exploratory
Python ONNX Runtime CPU library. INT8 achieved nDCG@10 **0.92269 docs /
0.96959 code**, compared with FP32 **0.91945 docs / 0.97521 code**. The
documentation score increased by 0.00324, so the specified 0.02 documentation
drop threshold was not crossed. INT8 MRR@10 was 0.93056 / 0.98529 and
recall@10 was 0.98611 / 1.0. This is an authored, non-held-out CPU pilot, not
production qualification.

Dense retrieval on the same 70-query fixture used all `para@1` chunks of each
family's corpus (1,025 documentation and 867 code chunks), rather than the
BM25 top-20 candidates. Query and chunk vectors used CLS pooling and L2
normalization; cosine-ranked chunks were deduplicated by file before nDCG@10,
as in the reranker protocol. With Python ONNX Runtime 1.32 on CPU, INT8
achieved **0.90465 docs / 0.91796 code**, compared with FP32 **0.90528 docs /
0.93516 code**. The 512-token limit and the same fixed fixture were used for
both exports. These authored inputs are not held out; this is a CPU-indicative
pilot, not production qualification.

## ONNX Runtime 1.31 CPU precision comparison

On the same Windows CPU, separate Python ONNX Runtime 1.31.0 processes ran
one fixed short synthetic input per stage, one warm-up and ten timed runs.
The table reports nearest-rank p95 and the process peak working set; loads
may benefit from the OS file cache. This uses the Python distribution for the
reference measurement, while Lens loads the verified Microsoft NuGet library.

| Stage | Export | Load | p50 / p95 inference | Peak RSS |
|---|---|---:|---:|---:|
| Embedding | INT8 | 0.663 s | 10.28 / 14.04 ms | 262.4 MiB |
| Embedding | FP16 | 1.150 s | 22.40 / 24.36 ms | 799.5 MiB |
| Embedding | FP32 | 0.897 s | 20.26 / 21.97 ms | 795.4 MiB |
| Reranking | INT8 | 0.758 s | 15.56 / 16.24 ms | 262.3 MiB |
| Reranking | FP16 | 1.161 s | 29.47 / 31.38 ms | 803.1 MiB |
| Reranking | FP32 | 1.021 s | 27.41 / 30.06 ms | 797.9 MiB |

## CUDA 13 FP16 indicative pilot, 5 December 2026

On the workstation GTX 1650 Ti (4,096 MiB, Turing compute 7.5, driver
616.92), the CUDA 13.0.2 cuDNN runtime container using ONNX Runtime 1.31.0
selected both FP16 models with `LENS_DEVICE=auto` and `--gpus all`. With the
same image and no GPU access, auto selected both CPU INT8 models; explicit
CUDA without a GPU returned readiness 503. The matching digest-pinned CUDA
13.0.2 devel image reported `nvcc` 13.0.88.

On one synthetic query or query/passage pair, after one warm-up and ten timed
HTTP requests, CUDA embedding p50/p95 was 47.11/69.15 ms and reranking was
47.82/68.36 ms. Both-model startup to readiness was 6.70 s. The GPU reported
2,346 MiB in use while both models were loaded; a separate forced-CPU run
reported 1,226 MiB, so the indicative device-wide difference was 1,120 MiB.
These are not isolated per-model allocations. Explicit CPU with GPU access
also selected both INT8 models. In separate single-stage runs, each stage
reported 1,807 MiB device-wide, versus 1,218 MiB in a nearby no-model
measurement (about 589 MiB additional per stage, subject to other GPU use).
The FP16 embedding cosine against the CPU
FP16 reference was 0.9999989 (maximum component error 0.000616), and the
reranker logit was 2.46094 versus CPU 2.46121. The no-GPU CPU INT8 run had
embedding p50/p95 16.65/44.99 ms and reranking 20.63/35.25 ms, with 3.69 s
startup; timings include HTTP and are not production capacity estimates.

The CUDA provider passed a strict device probe. The models cannot load with
ONNX Runtime's CPU execution provider entirely disabled because some graph
nodes are assigned to CPU. Lens logs this behavior; explicit CUDA still fails
readiness when its provider is unavailable. This is an indicative single-host
pilot, not held-out or production qualification.
