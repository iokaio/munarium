# Lens history

This page describes Munarium Lens as of the 1.5.3 release at `5e30703` and then each significant effort in order. It is drawn from the Git history,
tags, merged pull requests, the [changelog](../CHANGELOG.md), the
[decision register](design/decisions.md) and the public Docker Hub tag list.
Pull request numbers refer to
[iokaio/munarium-lens](https://github.com/iokaio/munarium-lens/pulls?q=is%3Apr).
Times are UTC unless a tag's local date is given.

## Current state

### Product

Lens is an HTTP service that computes text embeddings and reranks candidate
passages for [Munarium Server](https://github.com/iokaio/munarium). Server
decides who may search what; Lens only runs the models. Production
qualification is pending, and the [design plan](design/design-plan.md) lists
LENS-2 and LENS-3 as not started.

### Code

One Rust crate, `munarium-lens` 1.5.3 (edition 2024, Rust 1.100.1), which is
not published to crates.io.

| Path | Role |
|---|---|
| `src/main.rs` | Reads the environment, binds the listener and serves until interrupted |
| `src/lib.rs` | Routes, request validation, refusal order, startup probes and readiness |
| `src/config.rs` | `LENS_*` environment variables and their defaults |
| `src/service_auth.rs` | Pool bearer check |
| `src/admission.rs` | Per-stage execution slots and bounded queue |
| `src/backend.rs` | Embedding and reranking backend interfaces |
| `src/reference.rs` | Deterministic reference backend for tests; not a retrieval model |
| `src/gte.rs`, `src/manifest.rs` | gte ModernBERT on ONNX Runtime and manifest verification (feature `gte`, on by default; `cuda` adds the CUDA provider) |
| `tests/` | Offline HTTP tests against the scaffold and the reference backend |
| `scripts/` | Repository check, model preparation, ONNX Runtime packaging, release planning and certification, each with unit tests |
| `Dockerfile`, `Dockerfile.cuda` | CPU and CUDA images with models baked in |
| `.github/workflows/` | `lens-ci`, `repo-hygiene`, `dco`, advisory `supply-chain`, and the manually dispatched `release` |

### Documentation

[docs/README.md](README.md) is the index. `docs/guides/` holds contributor and
release guides, `docs/reference/` the endpoint profile, `docs/operations/` the
runbooks, `docs/design/` the plan, decisions and design pages, and `docs/ai/`
the pages written for AI agents. The [reorganisation map](reorg-map.md) lists
the paths that changed on 6 December 2026.

### Release channel and versions

Lens ships only as container images at `docker.io/iokaio/munarium-lens`.

| Version | Git tag and commit | Docker Hub tags | Signed by |
|---|---|---|---|
| 1.5.3 (current) | `v1.5.3` at `5e30703` | `1.5.3`, `1.5`, `latest`, and `1.5.3-cuda`, `1.5-cuda`, `latest-cuda` | `release.yml` workflow identity |
| 1.5.2 | `v1.5.2` at `6b30360` | `1.5.2`, `1.5.2-cuda` | `release.yml` workflow identity |
| 1.5.1 | `v1.5.1` at `74f73d8` | `1.5.1`, `1.5.1-cuda` | `release-mirror-dockerhub.yml` workflow identity, since removed from the tree |

The CPU image supports Linux amd64 and arm64; the CUDA image supports Linux
amd64. All three versions are signed. Version 1.5.3 is the first with SBOM and
release-evidence attestations; 1.5.1 and 1.5.2 carry none. The
[release guide](guides/release.md) shows how to verify them. The 1.5.3 image
index digests are:

| Tag | Image index digest |
|---|---|
| `1.5.3` | `sha256:b12cdc96cc9b84c29cc1fcf6a4b38b3b12295ad75037023484250e232a2382be` |
| `1.5.3-cuda` | `sha256:bc8a8de808fe0ec2eedff73e7b2619e50d518b95173ca0e55f7232d532a8554f` |

Lens 1.5.2 and 1.5.3 work with these Munarium Server versions. The
[repository README](../README.md#using-lens-with-munarium-server) has the
table, the provider configuration and the collection binding.

| Lens | Server | Embeddings | Reranking |
|---|---|---|---|
| 1.5.2 or 1.5.3 | 1.5.1 | Not supported: Server 1.5.1 requires 1,024 dimensions | Supported |
| 1.5.2 or 1.5.3 | 1.5.2 or later | Supported at 768 dimensions | Supported |

## Chronology

### 19 November 2026: repository bootstrap (LENS-0)

Commits `528dc3e` and `8cf7f04` created the repository with the LENS-0
scaffold: a loopback-only CPU service with liveness, typed "unavailable"
responses and an offline lifecycle test, plus the design documents and
contributor governance. The lightweight tags `models/qwen3-embedding-0.6b-f32-1024d`
and `models/qwen3-reranker-0.6b-f32` point at `8cf7f04`; the changelog records
them as the GitHub release tags of the first model bundles, published on
20 November 2026.

### 20 November to 5 December 2026: LENS-1 serving and the Qwen3 backend (#1)

[Pull request #1](https://github.com/iokaio/munarium-lens/pull/1), merged
5 December as `7fba2e0`, added the service that exists today: readiness with
served identity, model discovery at `GET /v1/models`, `POST /v1/embeddings`,
`POST /v1/rerank`, per-stage limits, bounded admission, service bearer
authentication and the reference backend. The
[endpoint profile](reference/endpoint-profile.md) documents this behaviour.

The same pull request carried the first model backend: Qwen3-Embedding-0.6B
and Qwen3-Reranker-0.6B at 1,024 dimensions on Candle, behind an opt-in
`qwen3` feature, with an opt-in `fetch` feature that downloaded pinned bundles
from Hugging Face or GitHub releases. The maintainer accepted these choices on
20 November 2026. It also added `deny.toml`, the advisory cargo-deny workflow,
and the Rust 1.100.1 pin. All of the Qwen3, Candle and fetch work was later
superseded and no longer exists on `main`; the changelog's "Earlier history"
section and the decision register keep the record.

### 5 December 2026: own release workflow (#2)

[Pull request #2](https://github.com/iokaio/munarium-lens/pull/2), merged as
`8963da7`, gave Lens a protected, manually dispatched release workflow in this
repository. The [release guide](guides/release.md) describes its current form.

### 5 December 2026: gte models on ONNX Runtime, CPU INT8 and CUDA FP16 (#3)

[Pull request #3](https://github.com/iokaio/munarium-lens/pull/3), merged as
`d204afa`, replaced Qwen3 and Candle with the Alibaba-NLP gte ModernBERT
embedding and reranking pair. Embeddings became 768-dimensional, so an index
built with the earlier model cannot be reused. The decision register records
the steps taken that day: a ModernBERT reranker, then the gte pair on
`tract-onnx`, then ONNX Runtime through `ort` for CPU and CUDA, INT8 on CPU and
FP16 on CUDA, and `LENS_DEVICE=auto` as the default. The
[reranker evaluation](design/reranker-eval.md) holds the pilot numbers behind
these choices and states that they are not qualification evidence. The pull
request also prepared version 1.5.1.

### 5 December 2026: release fixes and version 1.5.1 (#4, #5, #6)

[Pull request #4](https://github.com/iokaio/munarium-lens/pull/4) (`0d81d8e`)
fixed the Windows release smoke test, and
[pull request #5](https://github.com/iokaio/munarium-lens/pull/5) (`74f73d8`)
moved the images to snapshot-pinned Debian 12 and CUDA 13.1.1 bases that pass
the HIGH and CRITICAL vulnerability gate. The annotated tag `v1.5.1` was
created at `74f73d8` on 5 December 2026 (tagger's local date).

[Pull request #6](https://github.com/iokaio/munarium-lens/pull/6), merged as
`cf63e0d` at 00:17 on 6 December, added Docker Hub publication and a mirror
workflow. The Docker Hub tags `1.5.1` and `1.5.1-cuda` were pushed at 00:22 and
00:23 the same day. The 1.5.1 image did not contain model weights: the
changelog entry for that period says weights were not shipped in the image and
describes an optional verified fetch.

The release guide says earlier GHCR copies exist and remain private, and that
the GitHub release drafts for 1.5.1 and 1.5.2 were deleted. The repository does
not record when those copies were made.

### 5 to 6 December 2026: baked models and version 1.5.2 (#7)

[Pull request #7](https://github.com/iokaio/munarium-lens/pull/7), merged as
`6b30360` at 01:38 on 6 December, put verified gte weights inside the images
(INT8 in the CPU image; INT8 and FP16 in the CUDA image) and removed the
runtime fetch. Lens has made no serving-time downloads since. The annotated tag
`v1.5.2` points at `6b30360` (tagger's local date 5 December 2026), and the
Docker Hub tags `1.5.2`, `1.5`, `latest` and their `-cuda` equivalents were
pushed between 02:20 and 02:22 on 6 December.

### 6 December 2026: Docker Hub as the only channel (#8)

[Pull request #8](https://github.com/iokaio/munarium-lens/pull/8), merged as
`c16613e`, made signed Docker Hub images the only distribution and added SBOM
and release-evidence attestations to the workflow for future releases. This
superseded the earlier GHCR, binary archive and GitHub release distribution
(see "Distribution" in the decision register). No release has been cut from
this commit.

### 6 December 2026: Server compatibility documentation (#9)

[Pull request #9](https://github.com/iokaio/munarium-lens/pull/9), merged as
`115ef56` at 21:46, added the section
[Using Lens with Munarium Server](../README.md#using-lens-with-munarium-server)
to the repository README: the compatibility table, a two-container Docker Hub
evaluation walkthrough, and the Server `ProviderConfig` and collection binding
for the gte models. It added short cross-references to that section in the
endpoint profile, the serving runbook, the local guide, the model runtime page
and the artifacts page. It changed no code and no release.

The work followed the release of Server 1.5.2 the same day. The Docker Hub tag
`iokaio/munarium:1.5.2` was pushed at 19:14 and the GitHub release
[`v1.5.2`](https://github.com/iokaio/munarium/releases/tag/v1.5.2) was
published at 20:17. Server 1.5.2 accepts the 768-dimensional embeddings that
Lens 1.5.2 serves; Server 1.5.1 accepts only 1,024 dimensions and can use the
Lens reranker alone. Munarium Matrix 1.5.2 followed: its Docker Hub tag
`iokaio/munarium-matrix:1.5.2` was pushed at 01:18 UTC on 7 December, which is
6 December in the maintainer's time zone. Matrix does not call Lens.

### 6 December 2026: documentation reorganisation

This change moved five documents, added this page, a reviewer index and the AI
docs. It was written from `main` at `c16613e` and then merged with `main` at
`115ef56`, so the text from pull request #9 sits in the moved files. The
[reorganisation map](reorg-map.md) has the details.

### 7 December 2026: version 1.5.3 (#10, #11)

[Pull request #10](https://github.com/iokaio/munarium-lens/pull/10), merged as
`b618b4a` at 01:45, carried the documentation reorganisation described above.
[Pull request #11](https://github.com/iokaio/munarium-lens/pull/11), merged as
`5e30703` at 05:00, set the crate version to 1.5.3 and pointed the crate
documentation at `docs/reference/endpoint-profile.md`. It changed no serving,
model or API behaviour. The annotated tag `v1.5.3` points at `5e30703`.

The
[release run](https://github.com/iokaio/munarium-lens/actions/runs/47766586450)
pushed the Docker Hub tags `1.5.3`, `1.5`, `latest`,
`sha-5e307039832d7e8dd0353ef61bd45b938d0f8859` and their `-cuda` equivalents
between 07:04 and 07:05. The CPU image index is
`sha256:b12cdc96cc9b84c29cc1fcf6a4b38b3b12295ad75037023484250e232a2382be`
and the CUDA image index is
`sha256:bc8a8de808fe0ec2eedff73e7b2619e50d518b95173ca0e55f7232d532a8554f`.
Both are signed by the `release.yml` workflow identity. This is the first
release with SBOM and release-evidence attestations, and the first cut from
the Docker Hub only workflow of pull request #8.

Version 1.5.3 aligns Lens with the Server and Matrix releases of the same day:

- Server 1.5.3 was built from
  [iokaio/munarium `3518883`](https://github.com/iokaio/munarium/blob/3518883efcede1edb07bdf4dbf94db9618cfad03/README.md)
  and published as `iokaio/munarium:1.5.3`, image index
  `sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb`.
  A prefix or media-type rebuild now skips denied sources and restores search
  on a new index version, backfill no longer stalls on a denied historical
  version, and semantic indexing skips denied chunks. Its migration 0092 is
  additive.
- Matrix 1.5.3 was built from
  [iokaio/munarium-matrix `a4ed512`](https://github.com/iokaio/munarium-matrix/blob/a4ed51261e9fda6245c63afc926c819c59aefb8f/README.md)
  and published as `iokaio/munarium-matrix:1.5.3`, image index
  `sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a`.
  When permitted authorization classes tie at the highest access level, Matrix
  now refuses with `class_selection_ambiguous` instead of choosing by
  declaration order. Matrix does not call Lens.

Neither change alters the Lens wire profile or the Server versions that Lens
works with. The Server client libraries reached 1.5.3 on PyPI, NuGet,
crates.io and Maven Central the same day.

## In progress and open

- No release is in preparation after 1.5.3.
- The branch `exp/reranker-eval` holds the historical reranker pilot named in
  the evaluation page and is not merged.
- Production qualification, the hub export of the wire profile, serving caps
  and supported hardware, and the quality thresholds remain open in the
  [decision register](design/decisions.md).
