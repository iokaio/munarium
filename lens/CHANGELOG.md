# Changelog

## Unreleased

- GTE embedding stages with multiple execution slots reserve capacity for small
  requests. Lens reuses the token IDs from validation and allows operators
  to set `LENS_MODEL_THREADS` for each model session.

- Lens can group compatible FP16 inputs within a request. Set
  `LENS_MAX_CALL_TOKENS` to bound padded positions per model call. The new
  [stage counters](docs/operations/serving.md#stage-metrics) report model
  calls and padded positions. INT8 continues to run one row at a time.

- Lens writes a request line to standard error with the request ID, trace
  ID, span ID and status. A slow reader can lose lines from the 1 MiB
  queue. The oldest waiting lines go first. The service reports the loss
  on recovery and in `munarium_lens_log_dropped_lines_total` at `GET /metrics`.

- Lens now serves [stage metrics](docs/operations/serving.md#stage-metrics)
  at `GET /metrics`. Scrapers need the service bearer when configured.
  Older Lens versions return 404.

- The candidate wire fixtures now include a plain-text readiness reply
  from a compatible endpoint. The [profile](docs/reference/endpoint-profile.md)
  distinguishes startup and execution failures, specifies the 401 body and
  headers, and documents the optional deadline header. Lens behavior is unchanged.

- Both images take newer security updates. The CPU image uses the Debian
  snapshot `20261209T000000Z`; of its four runtime packages only libc6 changes,
  to 2.36-9+deb12u15, which corrects CVE-2026-136270. The CUDA image uses the
  Ubuntu snapshot `20261217T000000Z`, which corrects CVE-2026-136270 in libc6
  and CVE-2026-150246 in `login` and `passwd`.

- The CPU image has one known vulnerability finding, CVE-2026-146838 in the C
  library (`libc6`). Debian 12 has no corrected package. The defect needs a
  locale with the character set CP1255, and the image contains no locale.
  Vulnerability scanners still report the finding. Releases
  [accept it](docs/guides/release.md#accepted-scan-finding-in-the-cpu-image)
  through 31 March 2027 only. The CUDA image does not have this finding.

## 1.6.0 — 2026-12-08

Upgrade with the [1.6 upgrade guide](docs/operations/upgrade-1.6.md).

- **Breaking deployment change: HTTPS by default.** The listener serves TLS
  1.2 and 1.3 (rustls with the ring provider, ALPN `http/1.1`) from the PEM
  certificate chain and key in the new `LENS_TLS_CERT_FILE` and
  `LENS_TLS_KEY_FILE`. Without them Lens stops at startup, before it binds,
  loads a model or reports a listener, with an error that names the setting
  and the opt-out. A missing, unreadable or non-PEM file and a key that does
  not match the certificate stop startup the same way. `LENS_TLS=disabled` is
  the only way to serve plain HTTP, as 1.5.3 does, and logs a startup
  warning; any other value of `LENS_TLS`, or a certificate setting together
  with `disabled`, stops startup. The TLS port does not answer plain HTTP.
  The routes and the bearer rule are unchanged. Upgrade by adding the
  certificate settings in the same change that moves the image tag; Server
  then calls `https://` and trusts the CA. See the
  [serving guide](docs/operations/serving.md#tls).
- Admit `rustls`, `rustls-webpki` and `ring` in `deny.toml` for the listener
  (maintainer decision Q20). Every other ban stays, including OpenSSL,
  `native-tls`, `aws-lc-rs`, `aws-lc-sys`, `reqwest`, `ureq` and
  `webpki-roots`: Lens still has no HTTP client and no root store. New
  dependency `tokio-rustls` 0.26.6; `rcgen` 0.14.12 for tests only.
- `scripts/generate_tls.py` writes a throwaway CA and Lens certificate with
  `openssl` for local stacks and tests. The release smoke tests,
  `release_model_smoke.py` and `rerank_eval.py` now call Lens over HTTPS.
- Report the running Lens version as a top-level `version` field in a
  ready `/readyz` response, so Munarium Server's console can show which Lens
  build an endpoint runs. The field is additive; the 503 `backend_not_ready`
  body is unchanged.
- Version aligned with Munarium Server and Matrix 1.6.0.
- Update serde_json to 1.0.157.
- `AGENTS.md` is now the only agent instruction file and points to the AI
  documentation in `docs/ai/`. `CLAUDE.md` is removed, and the repository
  check rejects it.

## 1.5.3 — 2026-12-07

- Version aligned with Munarium Server 1.5.3 and Matrix 1.5.3. No serving,
  model or API changes.
- Point the crate documentation at the reorganized endpoint profile,
  `docs/reference/endpoint-profile.md`.
- Reorganize the documentation for reviewers and agents, with a history page
  and AI-readable pages.
- Document Lens 1.5.2 compatibility and gte binding with Munarium
  Server 1.5.1 and 1.5.2.
- Distribute releases only as signed Docker Hub images; SBOM and release evidence attestations start with this release. Versions 1.5.1 and 1.5.2, including CUDA variants, are signed on Docker Hub without attestations. Their GitHub release drafts were deleted; earlier GHCR copies remain private for the maintainer to delete.

## 1.5.2 — 2026-12-05

- Include verified INT8 models in CPU images and archives, and INT8 and FP16
  models in CUDA images. Select precision automatically by device.
- Remove runtime downloads and separate model release assets.

## 1.5.1 — 2026-12-05

- Replace the CPU runtime base with a minimal Debian 12 snapshot-based layer
  from `debian:12-slim@sha256:e67eeead736ff7bbe258ef088bff683635c561b1fcfefad0806c1df4ab49ce0e`.
  Update the CUDA base to `nvidia/cuda:13.1.1-cudnn-runtime-ubuntu24.04@sha256:bcc2ddb358d2a64ee3379b184ea3bc46a0926f1b1ec63df136ba61cd4d85f30d`.
  Both use signed package snapshots at `20261205T000000Z` for security updates.
- Prepare the Lens 1.5.1 release.
- Pin container bases: Rust builder `sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85`, distroless cc `sha256:9dac0a79194e45a7da0158a9c6da57b217585af0786db3845d1f0ec1a0dd182f`, and NVIDIA CUDA runtime `sha256:14d94b039cb94bbd5da559f303b46bc4b0d5d6c24ab1a9d7b186e566ed3400dc`.
- Select INT8 CPU or FP16 CUDA with `LENS_DEVICE=auto|cpu|cuda` (`auto` by
  default). The `cuda` feature and CUDA 13 image passed a single-host pilot;
  production qualification remains pending. ONNX Runtime 1.31.0 native
  libraries are installed from pinned, verified NuGet packages.

- Pin Rust 1.100.1 for local builds and the Docker builder, including the
  builder image digest sha256:18f976945a72e7862f00f6aa3b3c96e4abb0db4316dbb098498b0eb1b936c915.
- Update transitive pin-project-lite from 0.2.17 to 0.2.19 because 0.2.17
  was yanked.

- Select the Alibaba-NLP gte ModernBERT embedding and reranking pair from
  pinned INT8 and FP16 ONNX exports. The default `gte` feature uses `ort`;
  embeddings are 768-dimensional. The optional `fetch` feature
  verifies both pinned upstream bundles, with fixed HTTPS sources and proxy
  support. Models and weights are not shipped in the repository or image.
- Retain the manifest verification, bounded admission, service authentication,
  offline importer and advisory cargo-deny policy. See the [decision register](docs/design/decisions.md)
  for the prior model and runtime decisions and the new superseding decision.
- Update the pinned Tokio release from 1.53.1 to 1.53.3, which resolves
  [RUSTSEC-2026-0386](https://rustsec.org/advisories/RUSTSEC-2026-0386).
  No other locked package changes.
- LENS-1 serving: add readiness with served identity, dimensions and limits,
  OpenAI-style model discovery at `GET /v1/models`, embeddings and full-permutation
  reranking behind per-stage backend interfaces. Add per-stage item, token and
  batch bounds, bounded admission with a typed `overloaded` refusal, output
  validation, and `LENS_*` configuration. Both stages stay disabled and the
  listener stays on loopback by default.
- Add the deterministic reference backend (`LENS_*_BACKEND=reference`) for tests
  and protocol qualification. It is not a retrieval model and reports
  `"retrieval_model": false`. The model runtime is pending a maintainer decision.
- Add a Dockerfile for the reference-only image: a static musl build on
  digest-pinned `rust:1.98.1-alpine` and `distroless/static-debian12:nonroot`
  bases, with no model runtime or weights.
- Document the implemented LENS-1 profile in the endpoint design as proposed
  clarifications for Server IR-0/IR-1: discovery and readiness shapes, accepted
  request fields, usage, refusal codes and their order. Update the walkthrough,
  serving guide, decision register and milestone status (LENS-1: reference
  backend ready; model runtime pending decision).
- Add the LENS-0 loopback CPU scaffold with liveness, typed unavailable responses,
  and an offline HTTP lifecycle test.
- Document the proposed profiles, artifact verification, operations and Server v1.5
  qualification. Add contributor governance and required CI entry points.

## Earlier history (previously Unreleased)

- Publish the first model bundles (20 November 2026):
  `qwen3-embedding-0.6b-f32-1024d` (manifest SHA-256
  `1606785dd4138863591094eeff51e165384c1933981400eebb2085cb58f34b95`) and
  `qwen3-reranker-0.6b-f32` (manifest SHA-256
  `303d88c2d49ad84a11ca392d22163d64aa7890c0ec4289f296bb9fe44a956f36`), both
  at Hugging Face commit `cb8d6d3f4da7b0f5eacdbde4a61b5000f9d57cb1` of
  `iokaio/munarium-lens-models`, with identical `models/<bundle>` releases of
  this repository. The pins are recorded in the model runtime decision.
- Set the fetcher's redirect allowlist to the hosts observed when those
  bundles were downloaded. Hugging Face redirected large files to
  `us.aws.cdn.hf.co`, which the previous list did not contain, so every large
  file fell back to GitHub. Hugging Face now allows `huggingface.co` and any
  subdomain of `cdn.hf.co` (its regional CDN; maintainer-approved), and no
  longer `cas-bridge.xethub.hf.co` or `cdn-lfs*.hf.co`. GitHub allows
  `github.com` and `release-assets.githubusercontent.com`, no longer
  `objects.githubusercontent.com`. Adds `HUGGING_FACE_CDN_DOMAIN` and
  `Source::allows_host`.
- Record maintainer approvals of 20 November 2026: the RUSTSEC-2024-0436
  (`paste`) advisory exception, with where it is used, why it was accepted
  and its re-evaluation conditions in `deny.toml`; the `fetch` dependency
  exceptions (`ureq`, `rustls` and `ring` by parent, and the
  `webpki-roots` CDLA-Permissive-2.0 license exception); restart-only retry
  of a failed startup fetch with a long startup probe; and trimming the
  redirect allowlist after the first bundle is published, now a step of the
  README publishing procedure.
- Drop the `qwen3` image variant without the fetcher (maintainer decision of
  20 November 2026). The Dockerfile now accepts only an empty
  `LENS_FEATURES` (the reference image) or `qwen3,fetch` (the model image,
  which also serves read-only mounted bundles); `qwen3` alone and any other
  value fail the build. The image description label names the two images.
  The `qwen3` cargo feature remains for builds and tests.
- The fetcher honors the standard egress proxy settings (maintainer decision
  of 20 November 2026): `HTTPS_PROXY`/`https_proxy` names an `http://` proxy,
  optionally with credentials, and `NO_PROXY`/`no_proxy` lists hosts to reach
  directly. Requests go through an HTTP `CONNECT` tunnel with TLS end to end
  to the fixed download hosts, so certificate validation and the redirect
  allowlist are unchanged; the base URLs and the order stay fixed. Proxy URLs
  with other schemes (HTTPS-to-proxy, SOCKS) are refused, a non-HTTPS target
  is never proxied, a proxy that refuses the tunnel fails with
  `proxy_failed`, and credentials are never logged. `ALL_PROXY` and
  `HTTP_PROXY` are not read. The variables are read only with a stage bundle
  or by the `fetch` subcommand. `fetch_bundle` and `run_command` take the
  proxy as a new argument.
- Add the optional `fetch` cargo feature, off by default (maintainer decision
  of 20 November 2026). It downloads a model bundle pinned by name, full
  Hugging Face commit and manifest SHA-256, only from the fixed
  `huggingface.co/iokaio/munarium-lens-models` repository and, if that fails,
  the fixed `models/<bundle>` GitHub release of this repository. The base URLs
  and the order are compile-time constants with no setting or option to change
  them; redirects are followed only over HTTPS to each location's documented
  download hosts. The manifest is fetched and
  checked first with the shared manifest code; only listed files follow, each
  streamed to a temporary file capped at its listed size, checked, flushed and
  renamed into place. Verified files are reused, so a complete cache makes no
  connection. Use it through the new `munarium-lens fetch` subcommand, which
  prints the verified manifest digest, or at startup with
  `LENS_*_BUNDLE`, `LENS_*_BUNDLE_REVISION`, `LENS_MODEL_CACHE_DIR` and the
  optional `LENS_MODEL_FETCH_TIMEOUT_SECS`. A stage whose bundle cannot be
  fetched and verified stays `failed`. Without these settings, behavior is
  unchanged and Lens makes no outbound connection. Dependencies: `ureq` 3.5.2
  on `rustls` 0.23.46 with the `ring` 0.17.14 provider and `webpki-roots`
  1.0.12; `deny.toml` admits exactly these through their expected parents and
  adds a scoped CDLA-Permissive-2.0 license exception for `webpki-roots`. The
  Dockerfile accepts `LENS_FEATURES=qwen3,fetch` for the model image, creates
  a non-root-owned `/var/cache/lens` for a cache volume, and the reference
  image still has no HTTP client or TLS stack. The `fetch` subcommand is
  accepted only as the first argument; any build without the feature refuses
  it. Manifest verification now streams files that a stage does not load
  instead of holding them in memory.
- Document model and weight distribution in the README. Bundles are hosted at
  `huggingface.co/iokaio/munarium-lens-models`, with a GitHub Releases backup
  under `models/<served_model>` tags. Each bundle has a fixed layout and a
  permanent served name, and is pinned by Hugging Face commit and manifest
  SHA-256. Both locations go through the same manifest verification. The
  document covers the planned opt-in fetcher (off by default, explicit, atomic
  writes, no credentials, feature-gated so the serving build keeps no HTTP or
  TLS stack), manual fetching until then, and the maintainer publishing
  procedure. The hosting location was decided on 20 November 2026; download
  support followed in the `fetch` entry above.
- Add `deny.toml` and an advisory `supply chain` workflow (maintainer-approved
  on 20 November 2026) that runs a pinned, checksum-verified cargo-deny 0.20.2
  against the default and all-features graphs on pushes to `main`, pull
  requests and weekly. The policy allows the Server's permissive license
  list, denies every RustSec advisory, yanked crates, wildcard requirements,
  TLS stacks, HTTP clients and the C tokenizer backends, and allows only
  crates.io. One exception, RUSTSEC-2024-0436 for the compile-time `paste`
  macro in the `qwen3` graph, is recorded with its reasoning (approved later
  the same day; see above).
- Add the optional `qwen3` cargo feature, off by default: Qwen3-Embedding-0.6B
  and Qwen3-Reranker-0.6B on Candle 0.11.1, CPU, FP32. Embedding uses
  last-token pooling and L2 normalization at 1,024 dimensions; reranking uses
  the model card's chat template and returns `logit(yes) - logit(no)`. Lens
  adds no instruction text. Each stage loads only from an operator-supplied
  directory whose `lens-manifest.json` matches a configured SHA-256 and whose
  listed files match their sizes and digests. Readiness then reports
  `retrieval_model: true` and `manifest_sha256`. New variables:
  `LENS_*_ARTIFACTS` and `LENS_*_MANIFEST_SHA256`; `scripts/lens_manifest.py`
  writes a manifest. Model loading now runs off the async runtime. The
  default build and its dependency graph are unchanged. The Dockerfile accepts
  `--build-arg LENS_FEATURES=qwen3`, and its image labels now name the
  features. Indicative parity and latency from a development laptop are in
  the [historical backend design](https://github.com/iokaio/munarium-lens/blob/8963da7/docs/design/qwen3-backend.md).
- Record the maintainer decisions of 20 November 2026: Qwen3-Embedding-0.6B
  and Qwen3-Reranker-0.6B at 1,024 dimensions are accepted, and Server owns
  instruction prefixes while Lens applies none. The maintainer also confirmed
  Candle as the runtime, which can be altered later if needed. Update the
  model runtime page, decision register, endpoint profile and milestone status
  (LENS-1: reference backend ready; model backend in progress).
