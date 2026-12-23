# Documentation reorganization map

This map records the December 2026 reorganization of the Matrix documentation:
what moved, what stayed and why, and how to re-apply the moves on a branch that
predates them. The reader-facing index is [README.md](README.md).

The reorganization changed file locations and links only. No document was
reworded, merged, split or deleted. It was written before Matrix 1.5.2 and
refreshed after it; [What landed with Matrix 1.5.2](#what-landed-with-matrix-152)
records where each 1.5.2 document went.

## Sections

The three Munarium repositories (Server, Matrix and Lens) use the same section
names where they apply. In this repository some sections are directories and
some are groupings in the index, because several paths are fixed by code, CI or
code ownership (see [Kept in place](#kept-in-place)).

| Section | Where it lives | Status |
|---|---|---|
| getting-started | `docs/getting-started/` | New directory |
| guides | `docs/guides/` | Unchanged |
| concepts | `docs/concepts/`, plus the technical guide in `docs/guides/technical/` | New directory |
| reference | `docs/api/`, `docs/adapters/`, `docs/errors.md`, `contract/`, `conformance/SCENARIOS.md` | Index grouping; paths unchanged |
| operations | `docs/ops/`, the Helm chart README | Index grouping; paths unchanged |
| security | `docs/security/`, root `SECURITY.md` | Unchanged |
| release | `docs/ops/image-release.md`, `docs/contract-publication.md`, the changelogs, root `CONTAINER.md` | Index grouping; paths unchanged |
| design | `docs/design/` | New directory |
| history | `docs/HISTORY.md` | New file |
| ai | `docs/ai/`, root `llms.txt` | New directory |

## Moves

| Old path | New path | Reason |
|---|---|---|
| `docs/user-guide.md` | `docs/getting-started/user-guide.md` | It is the first document a new user follows: author an asset, apply it, read the answer. |
| `docs/architecture.md` | `docs/concepts/architecture.md` | It explains the model (modes, guarantees, roles, ground rules) and belongs with concepts, not at the top level beside the index. |
| `docs/clearview-transfer.md` | `docs/design/clearview-transfer.md` | It is a point-in-time transfer inventory, a design record and not a guide or reference. |
| `docs/guides/query-document-design.md` | `docs/design/query-document-design.md` | It records declaration and history names agreed between two efforts, a design record and not a task guide. It arrived with Matrix 1.5.2 and moved when `main` was merged in. |

The exact commands, run from the repository root:

```sh
mkdir -p docs/getting-started docs/concepts docs/design
git mv docs/user-guide.md docs/getting-started/user-guide.md
git mv docs/architecture.md docs/concepts/architecture.md
git mv docs/clearview-transfer.md docs/design/clearview-transfer.md
git mv docs/guides/query-document-design.md docs/design/query-document-design.md
```

### Re-applying the moves after a rebase

The moves and the link edits are separate commits so that each can be replayed.
When a branch that changes documentation lands first:

1. Rebase this work onto the new `main`, or merge `main` into it. Git follows
   the renames, so edits made to the old paths carry over to the new ones.
2. Fix links: every relative link *inside* one of the first three moved files
   gains one `../` (each moved one directory deeper), a link inside the
   query-document design note that named a sibling guide gains `../guides/`,
   and every link *to* a moved file uses its new path.
3. Add any new document to [README.md](README.md) under its section.
4. Run `python scripts/doclint.py`. It fails on any relative link that no longer
   resolves, which is the check that the re-mapping is complete.

Absolute `https://github.com/iokaio/munarium-matrix/blob/main/docs/...` URLs to
the three old paths are not caught by doclint; search for them by hand. None
remained when `main` was merged in: the absolute Matrix links in `CONTAINER.md`
are pinned to commits, where the old paths still resolve.

## Kept in place

A documentation-only change must not alter code, tests or CI. Each file below
stays where it is for the reason given.

| Path | Why it stays |
|---|---|
| `docs/errors.md` | A unit test reads it by path to keep the refusal registry honest (`src/munarium-matrix-core/src/refusal.rs`). |
| `docs/api/openapi.json` | CI and the local validation tiers run `openapi --check docs/api/openapi.json` (`.github/workflows/matrix-ci.yml`, `tools/validation-tiers.ps1`). |
| `docs/api/rest.md`, `grpc.md`, `mcp.md`, `planner.md` | They sit beside `openapi.json`, which cannot move; `rest.md` documents the check command with that path. Code comments name `docs/api/grpc.md` and `docs/api/planner.md`. |
| `docs/guides/technical/images/` | `scripts/diagrams.py` writes the figures to this directory. |
| `docs/guides/technical/matrix-technical-guide.md` | It embeds those figures and stays beside them. |
| `docs/guides/mode-a-materialize.md`, `mode-b-query.md`, `mode-c-reconcile.md` | Already in the right section with clear names. |
| `docs/ops/` (`image-release.md`, `runbooks.md`, `upgrade-1.5.md`) | `.github/CODEOWNERS` protects `/docs/ops/` by path. Moving a file out, or renaming the directory to `operations`, would drop that protection unless CODEOWNERS changed too. |
| `docs/contract-publication.md` | Protected by path in `.github/CODEOWNERS`. |
| `docs/README.md` | Protected by path in `.github/CODEOWNERS`, and the conventional location of the index. |
| `docs/adapters/build-matrix.md` | A conformance message printed at run time and two code comments name this path (`conformance/src/scenarios.rs`), and `AGENTS.md` and `CLAUDE.md` link to it. |
| `docs/adapters/*.md` (the per-source pages) | Already one consistent section, named for the adapter or connector kind an asset declares. |
| `docs/guides/query-documents.md`, `dynamodb-query-documents.md`, `maximizing-munarium.md` | Task guides in the right section. `CONTAINER.md`, the changelog and the root README link to them by path. |
| `CONTAINER.md` | The Docker Hub README. The image release guide names this path as the text to paste into Docker Hub, and its links are absolute because Docker Hub cannot resolve relative ones. |
| `contract/` (including `contract/README.md`) | Normative, versioned and published byte for byte into the Server repository. |
| `conformance/SCENARIOS.md` | Generated; a test fails if it drifts. |
| `README.md`, `CHANGELOG.md`, `CONTRIBUTING.md`, `SECURITY.md`, `SUPPORT.md`, `CODE_OF_CONDUCT.md`, `TRADEMARK.md`, `THIRD_PARTY_NOTICES.md`, `LICENSE`, `NOTICE`, `AGENTS.md`, `CLAUDE.md`, `.github/*` | Location is a GitHub or ecosystem convention, or the licence gate checks the path. |
| `clients/README.md`, `clients/CHANGELOG.md`, `clients/python/README.md`, `clients/dotnet/README.md`, `clients/java/README.md` | Package READMEs that PyPI, NuGet and Maven Central publish, and the clients' own front door. |
| `deploy/helm/munarium-matrix/README.md` | The chart's README, by Helm convention. |
| `fixtures/*/README.md`, `fixtures/local-folder/documents/report.md` | Each README describes the fixture directory it sits in; `report.md` is the sample document the folder example syncs. Tests and scripts name fixture paths. |

## References in code that now point at an old path

These are comments, so nothing breaks, and this change does not edit code. They
are listed for a follow-up.

| Location | Text | New path |
|---|---|---|
| `scripts/boundaries.py`, line 5 (docstring) | `../docs/architecture.md` | `docs/concepts/architecture.md` |

## Recommendations

None of these is done here. Each needs a change outside the documentation, so
each is a maintainer decision.

| Recommendation | What it needs |
|---|---|
| Rename `docs/ops/` to `docs/operations/` to match the other repositories. | A `.github/CODEOWNERS` path change in the same pull request. |
| Move `docs/ops/image-release.md` and `docs/contract-publication.md` into `docs/release/`. | New CODEOWNERS entries; link updates in `AGENTS.md`, `CLAUDE.md` and the root README. |
| Gather `docs/api/`, `docs/adapters/` and `docs/errors.md` under `docs/reference/`. | Path changes in the refusal-registry test, the CI OpenAPI check and `tools/validation-tiers.ps1`. |
| Rename `docs/adapters/build-matrix.md` to `support-matrix.md`; its title is already "Adapter support matrix". | Updates to the conformance message and comments, and to `AGENTS.md` and `CLAUDE.md`. |
| Move the technical guide to `docs/concepts/`. | A change to the output directory in `scripts/diagrams.py`, or an images path that crosses sections. |

No document is recommended for removal. The stale 1.5.1 status statements that
an earlier version of this map listed were corrected on `main` by pull request
#15. Two statements now disagree with the 1.5.2 mode A guide and are left as
written, because this change does not edit prose or code: the user guide's
command table and the `mxctl` usage text both say a sync enqueues one job per
authorization class, while the [mode A guide](guides/mode-a-materialize.md)
says a multi-class source is refused. The Java client pages will need a
one-line update when 1.5.2 reaches Maven Central.

## What landed with Matrix 1.5.2

The reorganization was written before Matrix 1.5.2. Five documentation branches
were unmerged then; all of them reached `main` through pull requests #13, #14
and #15 before this work merged. `main` was merged into the reorganization
branch, and each new or changed document was placed as follows.

| Document from `main` | Placement | Link changes |
|---|---|---|
| `docs/user-guide.md` (edited) | Edits carried into `docs/getting-started/user-guide.md`. | The links it added gained one `../`. |
| `docs/clearview-transfer.md` (edited) | Edits carried into `docs/design/clearview-transfer.md`. | The link it added to the use-case guide gained one `../`. |
| `docs/guides/maximizing-munarium.md` (new) | Stays in `docs/guides/`. | Its links to the architecture and the user guide use the new paths. |
| `docs/guides/query-documents.md`, `docs/guides/dynamodb-query-documents.md` (new) | Stay in `docs/guides/`. | None. |
| `docs/guides/query-document-design.md` (new) | Moved to `docs/design/query-document-design.md`; see [Moves](#moves). | Its one relative link gained `../guides/`. |
| `docs/adapters/local-folder.md` (new); `docs/adapters/dynamodb.md`, `cosmos.md`, `document-sources.md`, `build-matrix.md` (edited) | Stay in `docs/adapters/`. | None. |
| `docs/errors.md`, `docs/api/`, `docs/ops/`, the mode guides, the technical guide (edited) | Unchanged paths. | None. |
| `CONTAINER.md` (new) | Stays at the repository root; see [Kept in place](#kept-in-place). | None. Its links are absolute and pinned to commits, and none names a moved path at `main`. |
| `fixtures/local-folder/`, `fixtures/query-documents/`, `fixtures/dynamodb-query-document/`, `fixtures/cosmos-query/` (new) | Not moved; tests and scripts name their paths. | None. Their READMEs are listed in the index. |

Every new document has an entry in [README.md](README.md). The agent pages
under [ai/](ai/README.md) and [HISTORY.md](HISTORY.md) describe 1.5.2.
