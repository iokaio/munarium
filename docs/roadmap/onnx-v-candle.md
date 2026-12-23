<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: ONNX Runtime or Candle in Lens

Nothing on this page is decided.

**Recommendation (judgment):** evaluate Candle for CUDA behind Lens's
existing backend interfaces, while retaining ONNX Runtime for CPU INT8.
Keep ONNX CUDA available for comparison and rollback until the candidate
passes quality and operational qualification. FP16 weights converted once
to FP32 are a useful comparison target, not yet a recommended GPU default.

This page examines the runtime choice. It builds on [architecture Lens
items 1–6](architecture.md#lens), [GPU production
qualification](lifecycle.md#lens-on-gpus-in-production), and [SC10/SC11
execution slots and batching](scaling.md#proposed-scaling-work). Model
coverage must also serve [CT1 multilingual retrieval](content.md#c1-multilingual-retrieval-and-answers)
and [L6 domain-tuned models](learning.md#l6-domain-tuned-lens-models).
[Model access](models.md) concerns Server's remote providers; replacing
Lens's runtime does not replace that proposal.

## Sources and revisions

Read on 10 December 2026:

- Munarium Server and these roadmap pages at
  `5584c225bb15542d3983c1dd720d2d67d6fb54c6`.
- The read-only Lens checkout, whose HEAD and `origin/main` both name
  `f0046322d45d6754eedec46d6a51ef80425da29e`. All Lens links below pin that
  revision. It describes 1.6.0, but is not itself asserted to be the release
  image's source commit.
- Candle source at
  `27c71477232e245c413d7f8d8ce8d466d97fe5a5`, whose
  [workspace manifest](https://github.com/huggingface/candle/blob/27c71477232e245c413d7f8d8ce8d466d97fe5a5/Cargo.toml)
  declares version 0.11.1. This is a source snapshot, not a selected Lens
  dependency or a claim about the latest released crate.
- The two upstream model configurations at the revisions in Lens's
  manifests, plus the public registry and NVIDIA documentation linked below.
- FlashAttention requirements at
  `c3d14b2d2a112236824c13106848dbfb73d10087`.

No build, model execution, GPU qualification or performance benchmark was
run for this page. Proposed performance and compatibility remain unmeasured.

## 1.6 today

Lens's [Cargo manifest](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/Cargo.toml)
pins `ort = 2.0.0-rc.15`, with `load-dynamic` and `api-31`. The default
`gte` feature enables it; `cuda` adds `ort/cuda`. The separately verified
[native package](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/scripts/onnxruntime_package.py)
is Microsoft ONNX Runtime 1.31.0. Rust's wrapper version and the native
runtime version are different pins.

The [gte implementation](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/gte.rs)
selects INT8 ONNX artifacts for CPU and FP16 artifacts for CUDA. INT8 stores
quantized values in eight bits; FP16 and FP32 are 16-bit and 32-bit floating
point. CUDA registers the CUDA execution provider with registration errors
treated as failures. Its preliminary CUDA probe disables CPU fallback;
the real model session does not make that same explicit call. Qualification
must inspect actual operator placement rather than infer all-GPU execution
from the probe alone.

| Stage | Served names (CPU / CUDA) | Upstream revision and behavior |
|---|---|---|
| Embedding | `gte-modernbert-base-int8` / `gte-modernbert-base-f16` | `Alibaba-NLP/gte-modernbert-base` at `e7f32e3c00f91d699e8c43b53106206bcc72bb22`; 768 components from the first token (CLS), normalized to unit length |
| Reranking | `gte-reranker-modernbert-base-int8` / `gte-reranker-modernbert-base-f16` | `Alibaba-NLP/gte-reranker-modernbert-base` at `f7481e6055501a30fb19d090657df9ec1f79ab2c`; one raw relevance logit per query/document pair, without a sigmoid |

The four [pinned manifests](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/docs/design/gte-manifests)
bind the served name, backend, stage, precision, upstream revision and
each file's byte size and SHA-256. Embeddings also bind the dimension and
pooling files. Loading checks the compiled manifest digest and verifies
the files before creating a session. Identity exposed by the backend
includes the served model and manifest digest.

The `tokenizers` crate is pinned to 0.23.2. Lens loads the verified
`tokenizer.json`, disables its padding and truncation, and applies its
special-token framing to a single text or query/document pair. It refuses
overlong inputs rather than silently shortening them. Each stage owns one
`Mutex<Session>`. Embedding inputs and rerank pairs execute individually
with batch dimension one, even when the HTTP request contains several
items. Four admitted requests per stage therefore do not mean four model
executions at once; see [Lens item 4](architecture.md#4-concurrency-limits-overstate-real-parallelism).

### CUDA image and its size

[Dockerfile.cuda](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/Dockerfile.cuda)
builds a Linux amd64 Rust binary and uses a digest-pinned
`nvidia/cuda:13.1.1-cudnn-runtime-ubuntu24.04` runtime base. It copies
`libonnxruntime.so`, `libonnxruntime_providers_shared.so` and
`libonnxruntime_providers_cuda.so`, their notices, and **both** INT8 and
FP16 model pairs. The CUDA/cuDNN base is a substantial dependency even
before ONNX Runtime and weights are added.

The [Docker Hub tag metadata](https://hub.docker.com/v2/repositories/iokaio/munarium-lens/tags/1.6.0-cuda)
reported 2,992,647,371 bytes (about 2.99 GB decimal, 2.79 GiB) for the
Linux amd64 `1.6.0-cuda` image at digest
`sha256:8776a2b0cc6099ec470937032026ac047864266dfef4e98f182a79987d3f72c5`.
This is registry-reported image size, not measured unpacked disk usage,
RAM or GPU memory. The four manifests list 899,046,001 bytes of ONNX
model files alone, excluding tokenizers and configuration. No Candle
image size has been measured. Removing ONNX libraries or omitting an
unused CPU model pair could reduce size; retaining the current CUDA base
would retain much of its footprint.

## What Candle would run

Candle supplies tensors and model implementations rather than making an
arbitrary ONNX graph interchangeable with Rust code. The relevant starting
point is its [ModernBERT implementation](https://github.com/huggingface/candle/blob/27c71477232e245c413d7f8d8ce8d466d97fe5a5/candle-transformers/src/models/modernbert.rs),
including `ModernBert` and `ModernBertForSequenceClassification`. Generic
`bert.rs` is not a drop-in implementation: these models use rotary position
encoding and alternating local/global attention.

The pinned [embedding configuration](https://huggingface.co/Alibaba-NLP/gte-modernbert-base/blob/e7f32e3c00f91d699e8c43b53106206bcc72bb22/config.json)
and [reranker configuration](https://huggingface.co/Alibaba-NLP/gte-reranker-modernbert-base/blob/f7481e6055501a30fb19d090657df9ec1f79ab2c/config.json)
declare 22 layers, 768 hidden dimensions and 8,192 maximum positions.
The reranker specifies mean pooling and a classification head. The embedding
path must still follow Lens's verified CLS pooling files, not infer its
pooling from the generic classifier fields in `config.json`.

**Proposed implementation:** load the embedding backbone, take CLS, then
normalize in FP32. Load the rerank backbone and its exact pooling and
classification head, and return the raw logit. Retain the pinned tokenizer,
pair framing, token counts, input limits, output validation and result
ordering. Verify parameter names, tensor shapes, masks, activation functions
and normalization constants against the upstream weights and current ONNX
outputs. Source-level architectural similarity does not prove that either
checkpoint loads unchanged. A small Lens-owned implementation is a fallback
if the Candle module cannot express the required behavior; its maintenance
cost belongs in the decision.

### FP16 storage with a one-time FP32 cast

[Candle's safetensors loader](https://github.com/huggingface/candle/blob/27c71477232e245c413d7f8d8ce8d466d97fe5a5/candle-nn/src/var_builder.rs)
can load a tensor onto a selected device and call `to_dtype` for the
requested type. Safetensors is a tensor storage format, not an execution
graph. Constructing a model with FP32 variables can therefore load FP16
weights and retain their FP32 conversions for subsequent requests. The
loader does not by itself promise caching across repeated loads: the
constructed model must retain the tensors. Avoid recasting on each request.

For N weights, FP16 uses 2N bytes and FP32 uses 4N bytes, before metadata.
The cast doubles resident weight memory relative to FP16. Loading can
temporarily hold source and destination tensors plus file buffers and
device copies; peak memory exceeds final weight memory. Activations,
attention matrices, workspaces and execution slots add further memory.
Converting to FP32 cannot recover precision already lost when a weight was
rounded to FP16.

| Compute choice | When it makes sense | What must be measured |
|---|---|---|
| CPU FP32 from FP16 storage | Smaller distributed weights with a straightforward floating-point CPU path | Cast/startup cost, RAM, and latency against existing ONNX INT8; it is not an INT8 replacement by equivalence alone |
| CUDA FP32 from FP16 storage | A numerical reference and a candidate when reduced-precision operations fail quality checks and memory permits | Throughput, activation memory and actual matrix-multiply math mode; FP32 tensors alone do not establish identical accumulation behavior |
| CUDA FP16 | A candidate close to the current CUDA artifact precision, with smaller resident weights | Underflow/overflow, pooling and normalization stability, kernel coverage and batch capacity |
| CUDA BF16 | A candidate on supported hardware when a wider exponent range helps | BF16 has fewer fraction bits than FP16; casting FP16 weights to BF16 can introduce further rounding and does not recover an original BF16 checkpoint |

Keep a pinned full-precision upstream reference for evaluation where
available. The embedding configuration declares FP16 and the reranker
FP32; neither declaration substitutes for inspecting the actual tensor
headers. Any generated FP16 safetensors need a reproducible conversion,
source revision, hashes and notices. Do not rename an ONNX file or reuse
its manifest hash for a new weight artifact.

### Pipeline and catalog changes

Use the existing [embedding and reranking traits](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/src/backend.rs)
for the comparison backend. In the [Lens pipeline and catalog
refactor](architecture.md#2-librs-does-everything), separate model family,
artifact format, runtime, storage dtype, compute dtype and device. A single
`f16` label cannot describe FP16 storage followed by FP32 computation.
Record the implementation revision and relevant kernel/math settings in
the reproducibility record, and keep the verified manifest authoritative.

Resolve CPU or CUDA at startup and fail readiness on an unsupported target.
Metal, Candle's Apple GPU backend, is a separate optional target requiring
its own qualification. Do not silently switch runtime or precision under
an enrolled model name. Maintain admission, deadlines, cancellation,
service authentication and startup probes in the shared stage pipeline.

SC10's execution slots need not become one weight copy per slot. Evaluate
sharing immutable Candle weights with bounded per-call state, then measure
actual memory and concurrency safety. SC11 should begin with padded,
masked batches within one request. Bound both tokens and padded tensor
size; restore original item order and test padding invariance. Combining
requests must retain the existing isolation and placement boundaries.
Changing runtime does not itself deliver batching or parallel execution.

## How the GPU works without ONNX Runtime

Candle's CUDA backend sends tensor work to NVIDIA through `cudarc`,
cuBLAS/cuBLASLt matrix operations and Candle kernels. The inspected
[feature manifest](https://github.com/huggingface/candle/blob/27c71477232e245c413d7f8d8ce8d466d97fe5a5/candle-core/Cargo.toml)
makes CUDA, cuDNN, Metal and MKL separate selections. CUDA alone does not
require enabling Candle's cuDNN feature.

The inspected [kernel build](https://github.com/huggingface/candle/blob/27c71477232e245c413d7f8d8ce8d466d97fe5a5/candle-kernels/build.rs)
uses `cudaforge`, compiles CUDA C++17 sources into PTX and a static kernel
library, and links `cudart` and, outside MSVC, `stdc++`. Thus removing ONNX
does **not** remove native code or the CUDA compiler toolchain. A builder
needs the compatible CUDA toolkit, compiler, headers and host C++ toolchain.
The final image can omit compilers, but must retain the libraries selected
by the actual build. The inspected `cudarc` features include dynamic
linking, cuBLAS, cuBLASLt, cuRAND and NVRTC. Audit their runtime closure
before trimming the image; NVRTC is NVIDIA's runtime compilation library.
The host still supplies a compatible NVIDIA driver and container GPU access.

**Proposed packaging:** a CUDA development builder and a smaller runtime
stage, without ONNX libraries and without cuDNN if no selected operation
needs it. Confirm this with dependency inspection and real-model execution;
do not promise a fully static or C++-free binary.

Compute capability describes a GPU's instruction capabilities, separately
from the toolkit version. [NVIDIA's CUDA 13 guidance](https://developer.nvidia.com/blog/whats-new-and-important-in-cuda-toolkit-13-0/)
removes offline compilation for targets below 7.5. That is a toolkit floor,
not proof every Candle kernel supports every newer GPU. Candle's build
explicitly disables its BF16 WMMA kernels below capability 8.0. Set and
record the intended architecture targets; confirm the exact runtime,
driver and kernel combination on each qualification device.

Flash attention reduces attention memory traffic with specialized kernels.
It is an optional, separate [Candle component](https://github.com/huggingface/candle/blob/27c71477232e245c413d7f8d8ce8d466d97fe5a5/candle-flash-attn/Cargo.toml),
not an automatic consequence of enabling CUDA. The inspected ModernBERT
path does not call that component. Using it requires a compatible model
implementation and validation of local attention, masks and dtype support.
The [upstream FlashAttention requirements](https://github.com/Dao-AILab/flash-attention/blob/c3d14b2d2a112236824c13106848dbfb73d10087/README.md)
distinguish hardware generations and FP16/BF16 support; they do not qualify
Candle's exact integration. Start without it, particularly for the older
7.5 pilot GPU. Evaluate it separately on Ampere-or-newer hardware.

## Benefits and costs

| Area | Potential benefit | Cost or unresolved evidence |
|---|---|---|
| Build and image | Remove the separate ONNX native-package download, verification and provider libraries | Add CUDA kernel compilation and architecture targeting; image savings remain unmeasured |
| Native/C++ surface | More model logic is inspectable in Rust | CUDA libraries, C++ kernels and host runtime remain; optional accelerators add dependencies |
| Startup and memory | FP16 safetensors reduce weight storage versus FP32 tensors | Casting costs startup time and doubles final weight bytes; peak loading and attention memory need measurement |
| CPU latency/throughput | A common Rust implementation could simplify debugging | No evidence it beats current ONNX INT8; CPU FP32 may cost substantially more memory and work |
| GPU latency/throughput | Direct control of dtype, kernels and batching | No measured advantage; graph optimizations and optimized kernels in ONNX may win on some shapes |
| Numerical behavior | Explicit pooling, casts and normalization | Different operation order, math modes or padding can change vectors and rankings; requalification is mandatory |
| Model coverage | Existing ModernBERT code is a useful starting point | Every future catalog family needs compatible model code; loading a safetensors file is not general model support |
| Maintenance | Rust model code sits close to Lens's implementation | Lens takes more responsibility for checkpoint mapping, kernel changes and model correctness |
| Portability | CPU and optional Metal paths exist alongside CUDA | musl, Windows CUDA and exact device combinations are not established by this analysis |

### CPU quantization and maintenance

Candle has [GGUF readers, quantized tensors and `QMatMul`](https://github.com/huggingface/candle/blob/27c71477232e245c413d7f8d8ce8d466d97fe5a5/candle-core/src/quantized/mod.rs),
including Q8 types. GGUF is a model/tensor container often used with block
quantization. These facilities do not import the current ONNX INT8 graph
or establish a ready quantized ModernBERT path. A conversion and model
implementation would need their own accuracy and performance evidence.
**Judgment:** keep ONNX CPU INT8 until Candle CPU earns replacement on the
same workloads, including machines without strong reduced-precision support.

Candle has model implementations, tests and CUDA build tooling, but the
inspected 0.11.1 source is not a production support commitment. Its
[CPU CI](https://github.com/huggingface/candle/blob/27c71477232e245c413d7f8d8ce8d466d97fe5a5/.github/workflows/rust-ci.yml)
includes Windows; the CUDA build has MSVC branches. Neither demonstrates
that the proposed Lens Windows CUDA package works. Preserve Lens's Windows
CPU coverage and separately test native Windows CUDA if it becomes a
shipping target. WSL/Linux container success is not that test.

A CPU build without ONNX removes one obstacle to musl packaging, but all
remaining dependencies still need a target-specific build and runtime
check. CUDA's proprietary runtime makes a wholly static musl GPU package
an unsuitable assumption. Replacing an inference runtime also does not
establish FIPS compliance: the cryptographic provider and validated
deployment boundary remain separate work under [FIPS 140](data-protection.md).

### Supply chain and licences

Candle's workspace declares `MIT OR Apache-2.0`. Checked dependency
metadata for the versions requested by that snapshot includes
[cudarc 0.19.10](https://crates.io/crates/cudarc/0.19.10) and
[cudaforge 0.1.2](https://crates.io/crates/cudaforge/0.1.2)
(`MIT OR Apache-2.0`), [safetensors 0.8.0](https://crates.io/crates/safetensors/0.8.0)
and [tokenizers 0.23.1](https://crates.io/crates/tokenizers/0.23.1)
(`Apache-2.0`), and [gemm 0.19.0](https://crates.io/crates/gemm/0.19.0)
(`MIT`). Lens currently pins a different tokenizer patch version; retain
its behavior and verify the final resolution rather than silently changing it.

This is a check of key declared dependencies, not an audit of a proposed
locked distribution. Review the complete selected feature graph, embedded
kernel notices, optional flash-attention code, CUDA redistributables and
base-image packages; generate a software bill of materials and retain
notices. An Apache-compatible Rust dependency does not relicense NVIDIA
components. The [Lens notices](https://github.com/iokaio/munarium-lens/blob/f0046322d45d6754eedec46d6a51ef80425da29e/THIRD_PARTY_NOTICES.md)
attribute both models to Alibaba-NLP and report Apache-2.0 model-card
declarations, no upstream LICENSE files and pending training-data provenance
review. A safetensors conversion does not resolve those recorded limitations.
The existing GPU licence review remains part of qualification.

## Model identity and semantic indexes

Server's [semantic-space implementation](../../server/src/munarium-retrieval-pg/src/semantic.rs)
derives identity from a canonical descriptor. The descriptor covers the
provider configuration, endpoint fingerprint, model, dimension,
instructions, normalization and truncation. The [retrieval
coordinator](../../server/src/munarium-retrieval/src/inference.rs) only uses
vectors in a matching space. A matching dimension is not sufficient.

Do not assume Server detects a runtime substitution hidden behind an
unchanged model name. Lens's artifact digest is not a substitute for
Server-visible model identity. **Recommendation:** give the initial Candle
candidate a distinct served name and manifest, even before equivalence
has been established. Never mix CPU INT8, ONNX CUDA and Candle outputs
behind one logical identity without an explicit compatibility decision.

Compare against the frozen evaluation set in shadow before promotion.
Set tolerances before observing candidate results. Check vector error,
cosine similarity, retrieval recall, top-k overlap, rerank scores and
ordering, and supported answer quality. Small numerical error can change
a close ranking; average similarity alone is inadequate. A two-passage
conformance probe is not this quality evaluation.

If embeddings differ beyond the agreed tolerance, assign a new model
identity and rebuild every affected semantic index. Do not overwrite or
cast existing vectors. Follow the [existing enrollment
procedure](../../server/docs/guides/inference-endpoints.md): configure and
probe, bind, build a new complete index, compare in shadow, then explicitly
enroll with the required authority. Preserve the prior approved index and
rollback path. Rebinding an enrolled embedding space follows the documented
rollback procedure first. A rerank-only change still requires identity,
probe and quality review, but does not itself require rebuilding unchanged
embedding vectors. Tolerance selection cannot waive enrollment or disguise
a changed embedding space.

## Options and evaluation

| Option | Scope | Assessment (judgment) |
|---|---|---|
| A | Keep ONNX everywhere | Lowest migration cost; remains the default until a candidate demonstrates value |
| B | Candle CUDA, ONNX CPU INT8 | Best first deployment candidate: targets CUDA packaging while preserving CPU behavior |
| C | Candle everywhere | Simpler runtime choice eventually, but CPU quantization and broader qualification make it premature |
| D | Both implementations behind explicit build features and existing backend traits | Best evaluation mechanism for B; costs duplicate tests and must not allow silent fallback |

**Recommended sequence (judgment):** D for a bounded comparison, then B
only if measured quality, operational behavior and maintenance costs
justify it. Retain A if the benefit is small. Do not make implementing C
a condition of trying Candle on CUDA.

The evaluation plan is future work, not authorization for paid runs:

1. Freeze inputs, expected results and acceptance thresholds. Include short,
   typical, near-limit and mixed-length inputs, empty/overlong refusals,
   padded batches, Unicode, rerank ties and the existing frozen retrieval
   cases. Use identical tokenization and model revisions across comparisons.
2. Compare ONNX CPU INT8 against Candle CPU FP32 loaded from FP16 on a
   representative x86-64 server and Windows development machine. Include
   Linux arm64 if preserving the current CPU image platform coverage.
   Compare ONNX CUDA FP16 with Candle FP32 and FP16 on the existing
   GTX 1650 Ti class (capability 7.5), then FP32/FP16/BF16 on an approved
   Ampere-or-newer server GPU. Use one on-premises device and one cloud node
   type for the linked production qualification, after resource approval.
   Metal is a separate optional Apple Silicon experiment.
3. Hold hardware, power settings, CPU threads, input shapes and admission
   limits fixed. Measure stages separately and together, batch size one
   first, then bounded batches and concurrency. Report completed texts or
   pairs per second and p50/p95/p99 end-to-end latency, including queueing,
   tokenization and transfers. Record failures and quality alongside speed.
4. Measure cold/warm load-to-ready time, cast time, host RAM and GPU memory
   peaks, steady-state memory, allocation failures and recovery. Record
   whether weights are shared or duplicated. Compare compressed registry
   size, unpacked image size, model bytes and native-library bytes separately.
5. Record exact runtime, tokenizer, weights, compiler, toolkit, driver,
   GPU capability, math modes and optional kernel features. Exercise startup
   failure, cancellation, drain, rollback and Server enrollment. Publish a
   reproducible receipt with limitations before changing defaults.

## Work units

S is a bounded investigation, M a feature spanning modules, and L a
cross-product qualification or migration. Sizes exclude acquiring hardware.
Lens work belongs in [lens/](../../lens/README.md) and Server work in
[server/](../../server/README.md).

| Unit | What | Components | Size | Depends on |
|---|---|---|---|---|
| OC1 | Freeze reference outputs, workloads, tolerances and target hardware; record current image composition | Lens, Server | M | Existing frozen evaluations; SC12 measurement method |
| OC2 | Audit pinned Candle ModernBERT, weight mapping, licences and exact CPU/CUDA feature graph | Lens | S | OC1 |
| OC3 | Add explicit runtime/storage/compute catalog fields and a Candle backend using existing traits; retain ONNX | Lens | M | OC2; architecture Lens 1–3 |
| OC4 | Implement verified safetensors loading, retained load-time casts, embedding pooling and rerank head; compare numerical behavior | Lens | M | OC3 |
| OC5 | Prepare CUDA builder/runtime packaging and platform checks, with SBOM and notices | Lens | M | OC2–OC4; architecture Lens 5 |
| OC6 | Integrate bounded execution slots and tensor batches without changing identity or admission guarantees | Lens | M | OC4; SC10/SC11 and architecture Lens 4/6 |
| OC7 | Run approved CPU/GPU comparisons and production qualification; decide A or B from evidence | Lens; proposed `munarium-bench` | L | OC1, OC5, OC6; lifecycle GPU qualification and resource authority |
| OC8 | Exercise distinct candidate identity, shadow comparison, complete re-index, enrollment and rollback; document migration | Lens, Server | L | OC7 accepted candidate; existing enrollment and architecture Lens 1 fixtures |
| OC9 | Optional Candle CPU quantization or Metal investigation | Lens | M | OC7; separate scope decision; no dependency for B |

## Decisions needed

1. **Migration boundary.** Recommend D as the experiment and B as the first
   possible shipping choice. Keep a deadline for deciding whether maintaining
   two implementations earns its cost.
2. **GPU compute dtype.** Recommend measuring FP32-from-FP16 as a reference,
   FP16 as the initial production candidate, and BF16 only on qualified
   hardware. Choose from quality and capacity results, not storage format.
3. **Compatibility policy.** Recommend a distinct candidate identity and
   predeclared numerical and retrieval tolerances. A failed tolerance means
   a new embedding space and re-index; no silent replacement.
4. **Model ownership.** Prefer Candle's existing ModernBERT module if it
   passes exact checkpoint tests. Accept a Lens-owned implementation only
   with an explicit maintenance owner and regression coverage.
5. **Platform floor and packaging.** Recommend retaining CPU platforms,
   qualifying Linux CUDA first and treating Windows CUDA and Metal as
   separate decisions. Confirm kernel capability requirements and native
   library closure before promising support or size savings.
6. **Acceptance evidence.** Agree quality, latency, throughput, memory,
   startup and image-size thresholds before OC7. Remaining facts to confirm
   are exact checkpoint compatibility, dtype/kernel coverage, measured
   benefits, full distribution licence obligations and target-platform
   qualification. No benchmark or deployment claim is established here.
