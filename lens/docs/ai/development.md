# Development tasks and source map

Read [AGENTS.md](../../AGENTS.md) and [CONTRIBUTING.md](../../CONTRIBUTING.md)
before changing Lens; they set the rules on sign-off, private
material and protected files. Commands run from `lens/`. The
maintained versions are in the
[local development guide](../guides/local-development.md) and `CONTRIBUTING.md`.

## Common tasks

Build and test without models, GPU, credentials or Server:

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked
```

Check the CUDA feature graph (compiles without a GPU):

```sh
cargo clippy --locked --all-targets --features cuda -- -D warnings
cargo test --locked --features cuda
```

The [Lens CI workflow](https://github.com/iokaio/munarium/blob/main/.github/workflows/lens-ci.yml) runs from the
repository root with `lens/` as its working directory. The workflows under
`lens/.github/` are inactive here. Run these checks from `lens/`.

```sh
python scripts/check_repository.py
python -m unittest discover -s scripts -p "test_*.py"
ruby scripts/test_release_workflow_lint.rb
ruby scripts/release_workflow_lint.rb
gitleaks dir . --redact
gitleaks git . --redact
git diff --check
```

Run the service with the reference backend and probe it:

```sh
python scripts/generate_tls.py --out tls
export LENS_TLS_CERT_FILE=tls/lens.crt LENS_TLS_KEY_FILE=tls/lens.key
LENS_EMBEDDING_BACKEND=reference LENS_RERANKING_BACKEND=reference cargo run --locked --offline
curl -s --cacert tls/ca.crt https://localhost:8787/readyz
curl -s --cacert tls/ca.crt -H "Content-Type: application/json" --data-binary @tests/fixtures/reference-embed.json https://localhost:8787/v1/embeddings
curl -s --cacert tls/ca.crt -H "Content-Type: application/json" --data-binary @tests/fixtures/reference-rerank.json https://localhost:8787/v1/rerank
```

`tls/` is ignored by Git; never commit a certificate or key. `LENS_TLS=disabled`
with no file settings serves plain HTTP instead.

Build a local CPU image. The first two commands download the pinned models and
the ONNX Runtime package and verify them; choose any directories outside the
checkout.

```sh
python scripts/prepare_models.py --output <models-dir> --cache <cache-dir>
python scripts/onnxruntime_package.py --kind cpu --platform linux-x64 --output <ort-dir> --verify-signature --save-package ort-package.nupkg
docker build --build-context lens-models=<models-dir> -t lens:local .
```

Commit with `git commit -s`. Releases, publishing and merging need explicit
maintainer authorization; the process is in the
[release guide](../guides/release.md).

## Rules the repository check enforces

`scripts/check_repository.py` fails when any of these is broken:

- Every `.rs` and `.py` file starts with the Apache-2.0 SPDX header.
- No `CLAUDE.md` is tracked; `AGENTS.md` is the only agent instruction file.
- Every relative Markdown link in the root and `docs/` resolves.
- Every directory under `docs/` that holds Markdown has a `README.md`, and every Markdown file under `docs/` is linked from a `README.md` in an ancestor directory.
- No tracked file sits in `models/`, `model-cache/`, `private-corpus/`, `receipts-local/` or `scratch/`, has a weight or key extension, or contains a local absolute path.

`scripts/test_documented_manifests.py` additionally requires that any 64-digit
hexadecimal value near the word "manifest" in `docs/**/*.md` is the digest of a
file in `docs/design/gte-manifests/`, and it reads
`docs/design/model-runtime.md` and `docs/guides/local-development.md` by path.

## Where the source of truth lives

| Topic | File |
|---|---|
| Process entry, signals, shutdown | `src/main.rs` |
| Routes, validation order, refusal codes, readiness body, startup probes | `src/lib.rs` |
| TLS listener: certificate and key loading, handshakes, ALPN | `src/tls.rs` |
| Environment variables, defaults and ranges | `src/config.rs` |
| Bearer file format and constant-time check | `src/service_auth.rs` |
| Execution slots and queue | `src/admission.rs` |
| Backend traits and served identity | `src/backend.rs` |
| Reference algorithm | `src/reference.rs` |
| gte model loading, device probe, pinned model names and revisions | `src/gte.rs` |
| Manifest schema and file verification | `src/manifest.rs` |
| Pinned manifests, compiled into the binary | `docs/design/gte-manifests/*.json` |
| HTTP behaviour tests | `tests/scaffold.rs`, `tests/reference.rs`, fixtures in `tests/fixtures/` |
| Wire fixtures shared with Server, and how to change them | [`fixtures/wire-v1/`](../../fixtures/wire-v1/README.md), replayed by `src/wire_fixtures.rs` |
| Copying the wire fixtures to Server | `scripts/wire_fixtures.py` |
| TLS tests, with a certificate set generated per run | `tests/tls.rs` |
| Throwaway certificate set for local stacks and release smoke tests | `scripts/generate_tls.py` |
| Crate version, features (`gte` default, `cuda`), dependency pins | `Cargo.toml`, `Cargo.lock` |
| Toolchain pin | `rust-toolchain.toml` |
| Dependency policy | `deny.toml` |
| Image contents | `Dockerfile`, `Dockerfile.cuda` |
| ONNX Runtime package pins | `scripts/onnxruntime_package.py` |
| Release process as code | `.github/workflows/release.yml`, `scripts/release_plan.py`, `scripts/release_oci.py`, `scripts/release_dockerhub.py` |
| CI | `.github/workflows/lens-ci.yml`, `repo-hygiene.yml`, `dco.yml`, `supply-chain.yml` |
| Wire behaviour in prose | [endpoint profile](../reference/endpoint-profile.md) |
| Decisions and their status | [decision register](../design/decisions.md) |

`docs/design/gte-manifests/` must not move: the binary, both Dockerfiles, the
release workflow and two scripts read it by path.
