# Documentation reorganisation map

This map records the documentation reorganisation of 6 December 2026, made from
`main` at `c16613e`. Use it to follow a moved file, to re-apply the moves after
a rebase, and to update links from other branches and repositories. Moved files
changed only in their links. The reader-facing index is [README.md](README.md).

The branch was then merged with `main` at `115ef56` (pull request #9). That
pull request added no documentation file. Its edits to
`docs/design/endpoint-profile.md` and `docs/ops/serving.md` are now in
`docs/reference/endpoint-profile.md` and `docs/operations/serving.md`, with the
decision register link in the endpoint profile written for the new location.
Its new section in the root `README.md` stays there, because the Docker Hub
README and five documentation pages link to it.

## Sections

The section names match the other Munarium repositories where Lens has content
for them. A section without a directory points to the files that fill it.

| Section | Location in Lens |
|---|---|
| Getting started | Root `README.md` quick start and Server compatibility section, and `DOCKERHUB.md` |
| Guides | `docs/guides/` |
| Concepts | `docs/design/` (Lens has no separate concept pages) |
| Reference | `docs/reference/` |
| Operations | `docs/operations/` |
| Security | Root `SECURITY.md`; service authentication in `docs/operations/serving.md` |
| Release | `docs/guides/release.md`, root `CHANGELOG.md` |
| Design and decisions | `docs/design/` |
| History | `docs/HISTORY.md` |
| AI-readable docs | `docs/ai/`, root `llms.txt` |

## Moves

| Old path | New path | Reason |
|---|---|---|
| `docs/design-plan.md` | `docs/design/design-plan.md` | The plan is the entry point of the design section and now sits with the pages it introduces. |
| `docs/design/endpoint-profile.md` | `docs/reference/endpoint-profile.md` | It is the reference for routes, request and response shapes, limits and refusal codes, which integrators consult separately from design rationale. |
| `docs/ops/README.md` | `docs/operations/README.md` | `operations` is the section name shared across the Munarium repositories. |
| `docs/ops/serving.md` | `docs/operations/serving.md` | Same. |
| `docs/ops/scaling.md` | `docs/operations/scaling.md` | Same. |

To re-apply the moves, run these commands from the repository root. Skip a line
whose source no longer exists.

```sh
mkdir -p docs/reference docs/operations
git mv docs/design-plan.md docs/design/design-plan.md
git mv docs/design/endpoint-profile.md docs/reference/endpoint-profile.md
git mv docs/ops/README.md docs/operations/README.md
git mv docs/ops/serving.md docs/operations/serving.md
git mv docs/ops/scaling.md docs/operations/scaling.md
```

## Link rewrites

After the moves, replace link targets as follows. In a relative link, resolve
the old target from the linking file's old location and write the new target
relative to its new location. `python scripts/check_repository.py` reports any
relative link that still fails.

| Old target | New target |
|---|---|
| `docs/design-plan.md` | `docs/design/design-plan.md` |
| `docs/design/endpoint-profile.md` | `docs/reference/endpoint-profile.md` |
| `docs/ops/README.md` | `docs/operations/README.md` |
| `docs/ops/serving.md` | `docs/operations/serving.md` |
| `docs/ops/scaling.md` | `docs/operations/scaling.md` |

The same replacements apply to absolute URLs under
`https://github.com/iokaio/munarium-lens/blob/main/`. Links pinned to a commit
or tag keep working and need no change. Anchors within the moved files are
unchanged.

Links inside the moved design plan changed because it is one directory deeper:
`design/<page>.md` became `<page>.md`, and `ops/scaling.md` became
`../operations/scaling.md`. The other moved files kept their directory depth,
so a link such as `../../README.md` added to them on another branch stays valid.

## Kept in place

| Path | Reason |
|---|---|
| `docs/design/gte-manifests/*.json` | Compiled into the binary by `src/gte.rs` and read by `Dockerfile`, `Dockerfile.cuda`, `.dockerignore`, `.github/workflows/release.yml`, `scripts/prepare_models.py` and `scripts/test_documented_manifests.py`. |
| `docs/design/model-runtime.md` | Read by path in `scripts/test_documented_manifests.py`. |
| `docs/guides/local-development.md` | Read by path in `scripts/test_documented_manifests.py`. |
| `docs/guides/release.md` | Named in `.github/CODEOWNERS`. |
| `docs/design/decisions.md`, `artifacts-and-serving.md`, `qualification.md`, `replication.md`, `reranker-eval.md`, `README.md` | Already in the design section under clear names. |
| `docs/guides/README.md` | Index of a directory that stays. |
| `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, `SUPPORT.md`, `LICENSE`, `NOTICE`, `CHANGELOG.md`, `THIRD_PARTY_NOTICES.md`, `TRADEMARK.md`, `AGENTS.md`, `CLAUDE.md`, `.github/*` | Location is a GitHub or ecosystem convention; `scripts/check_repository.py` requires the governance files at the root. |
| `DOCKERHUB.md` | Source of the Docker Hub repository README. |

Lens publishes no package to a registry other than Docker Hub, so it has no
package READMEs.

## Recommendations left for the maintainers

These need a change outside a documentation-only pull request, or a content
decision, and were not made.

- `src/lib.rs` line 4 names `docs/design/endpoint-profile.md` in a doc comment.
  Update it to `docs/reference/endpoint-profile.md`.
- Moving `docs/guides/release.md` to a `docs/release/` section needs a matching
  `.github/CODEOWNERS` change.
- Moving `docs/guides/local-development.md` or `docs/design/model-runtime.md`
  needs a matching change in `scripts/test_documented_manifests.py`. The
  environment variable table in `local-development.md` would then fit the
  reference section.
- The Docker Hub repository page is maintained from `DOCKERHUB.md`. Its
  published copy links to `docs/ops/serving.md` and `docs/design-plan.md` on
  `main` until the page is updated from the revised file.
- `docs/design/reranker-eval.md` describes itself as a historical pilot. It
  remains the evidence cited by the decision register, so it is not obsolete,
  but `docs/design/README.md` does not list it.
- `SECURITY.md` and `SUPPORT.md` describe Lens as a loopback-only scaffold,
  which predates the 1.5.1 and 1.5.2 images.
