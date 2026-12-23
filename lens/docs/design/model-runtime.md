# Model runtime and model pair

**Implementation status:** CPU INT8 runs through `ort` and the pinned native
ONNX Runtime library. CUDA FP16 and its container have passed a single-host
pilot and remain under production qualification.

The 5 December 2026 [decision](decisions.md) selects the Alibaba-NLP gte
ModernBERT embedding and reranking models in INT8 and FP16 ONNX formats. The embedding
output is 768-dimensional, using CLS pooling and L2 normalization. Server
sends plain queries and passages to both stages, with no instruction prefix.
A new embedding identity requires a new index. Lens 1.5.3 embeddings need
Server 1.5.2 or later; its reranker also works with Server 1.5.1. See the
[binding and compatibility table](../../README.md#using-lens-with-munarium-server).

The default `gte` feature uses `ort` 2.0.0-rc.15 with ONNX Runtime 1.31.0;
the native library is installed before startup. Release artifacts include the
verified models and enable both stages; Lens makes no runtime downloads. See the [local guide](../guides/local-development.md) and
[evaluation](reranker-eval.md).

## Model pair candidates

| Stage | Publisher and pinned revision | Served name | Manifest SHA-256 |
|---|---|---|---|
| Embedding | gte-modernbert-base @ e7f32e3 | `gte-modernbert-base-int8` | `b41f0bd7c062df1f090e22bc061c5dbc69b4e456bbcb79e9a2fb4c84e94175bf` |
| Reranking | gte-reranker-modernbert-base @ f7481e6 | `gte-reranker-modernbert-base-int8` | `8665c2bdfcfeb500953dc12592b7edc913b574a891994d14c2d2d0f4cd1c1cde` |
| Embedding | [gte-modernbert-base @ e7f32e3](https://huggingface.co/Alibaba-NLP/gte-modernbert-base/tree/e7f32e3c00f91d699e8c43b53106206bcc72bb22) | `gte-modernbert-base-f16` | `fdb767e69de6b68aa43cc34d130432e7bca0120b19b16bcc64ec16c88470c5c9` |
| Reranking | [gte-reranker-modernbert-base @ f7481e6](https://huggingface.co/Alibaba-NLP/gte-reranker-modernbert-base/tree/f7481e6055501a30fb19d090657df9ec1f79ab2c) | `gte-reranker-modernbert-base-f16` | `b99837360a1857814bb5814983cd1d8e22452707a3be50fad6d8a75d67387229` |

Both model cards declare Apache-2.0; their repositories have no LICENSE file.
The maintainer accepted shipping while training-data provenance review remains
pending. The manifests list exactly the files loaded, including the selected ONNX
weights; the repository and image contain no weights.

## What LENS-2 and LENS-3 measure

For every candidate profile (pair, runtime build, precision, dimension,
instructions, device and limits), record against frozen judgments:

- **Correctness against a reference.** Per-vector cosine to the publisher's
  FP32 reference implementation on fixed inputs, rerank order agreement and
  score drift with a predeclared tolerance; the cold-start probe values.
- **Retrieval quality per family (I3).** recall@k and nDCG@k on held-out
  documentation and source code separately, for hash only, embed only,
  rerank only and both, with two passing family receipts for one profile.
- **Latency and capacity.** Cold load time, warm p50/p95/p99 for embedding
  batches and for 50-candidate reranks within Server's deadline, throughput
  for index builds with interactive queries running, queue age, refusals.
- **Resources.** Peak host and device memory per stage, co-located and
  separate, image size and digest, mounted artifact size and digests.
- **Failure handling.** Missing or corrupt artifacts, overlong input,
  overload, timeout and worker removal, with content-free diagnostics.
- **Instructions (LENS-3).** Query, passage and rerank instructions compared
  with publisher defaults on held-out examples. Server applies each variant,
  so a variant is part of Server's semantic space rather than a new Lens
  served identity.
- **Rights.** License text, attribution and redistribution decision for every
  weight, tokenizer, dataset term and runtime library in the shipped graph.
