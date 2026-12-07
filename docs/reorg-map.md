# Documentation move map (6 December 2026)

This map records the documentation reorganization of 6 December 2026: which files moved, which
stayed and why, and how to re-apply the moves on a branch that predates them. The reader's index
of the result is [README.md](README.md).

The change moved and renamed files and repaired links. It did not reword, merge, split or delete
any document.

## Target structure

The three repositories (this one, `iokaio/munarium-matrix` and `iokaio/munarium-lens`) use the
same section names where they apply: getting-started, guides, concepts, reference, operations,
security, release, design, history and ai.

| Section | Where it lives in this repository |
|---|---|
| Getting started | `server/docs/guides/getting-started.md`, `server/CONTAINER.md` and the root `README.md` (all pinned in place) |
| Guides | `server/docs/guides/`, `clients/docs/guides/`, `docs/lab/` |
| Concepts | `server/docs/concepts/` (new), `clients/docs/concepts/` |
| Reference | `server/docs/api/` (pinned name), `server/docs/reference/` (new) |
| Operations | `server/docs/ops/` (pinned name), `server/deploy/*/README.md` |
| Security | `server/docs/security/` (new), `server/docs/security-posture.md` (pinned), root `SECURITY.md` |
| Release | `server/docs/guides/releasing.md` and `server-*.md` (pinned), the changelogs, `server/CONTAINER.md` |
| Design | `server/docs/design/` |
| History | `docs/HISTORY.md` (new), `server/docs/history/` |
| AI | `docs/ai/` (new), root `llms.txt` (new) |

Most of `server/docs` cannot move in a documentation-only change, because code, tests, CI, a
retrieval-evaluation fixture and the published console link to those paths. The reorganization
therefore moved the loose files at the top of `server/docs` that nothing reads by path, and left
the rest where it is. [Files kept in place](#files-kept-in-place) names each pin, and
[Recommendations](#recommendations) lists the moves that a later change touching code could make.

## Moves

Twelve files moved, all from the top level of `server/docs`.

| Old path | New path |
|---|---|
| `server/docs/architecture.md` | `server/docs/concepts/architecture.md` |
| `server/docs/model-evidence.md` | `server/docs/concepts/model-evidence.md` |
| `server/docs/citation-locators.md` | `server/docs/reference/citation-locators.md` |
| `server/docs/wire-compatibility.md` | `server/docs/reference/wire-compatibility.md` |
| `server/docs/platform-stage1.md` | `server/docs/reference/platform-stage1.md` |
| `server/docs/platform-stage2.md` | `server/docs/reference/platform-stage2.md` |
| `server/docs/authority-audit.md` | `server/docs/security/authority-audit.md` |
| `server/docs/compliance-readiness.md` | `server/docs/security/compliance-readiness.md` |
| `server/docs/lessons-from-vcp.md` | `server/docs/design/lessons-from-vcp.md` |
| `server/docs/lessons-from-vcp-impl.md` | `server/docs/design/lessons-from-vcp-impl.md` |
| `server/docs/governance-baseline.md` | `server/docs/design/governance-baseline.md` |
| `server/docs/governance-baseline.json` | `server/docs/design/governance-baseline.json` |

Reasons, by group:

- **Concepts.** The architecture and the model-evidence envelope explain how Server works. They
  are what a new reader needs before the guides.
- **Reference.** Citation locators, the wire-compatibility policy and the two experimental
  platform profiles are looked up, not read through. They sit beside `api/`.
- **Security.** The authority audit and the compliance worklist are a security reviewer's
  material.
- **Design.** The VCP lessons, their implementation plan and the governance baseline (with its
  JSON data file) are dated design records, like the rest of `design/`.

No file was renamed. Every name already used lowercase letters and hyphens, and the names are
cited by basename in code comments (`architecture.md §7`, for example), which stay correct.

## New files

| Path | Purpose |
|---|---|
| `docs/README.md` (rewritten) | Reviewer's index of all documentation, with reading paths by role |
| `docs/HISTORY.md` | Current state and a dated history of releases and significant efforts |
| `docs/reorg-map.md` | This map |
| `docs/ai/README.md` and seven pages beside it | Documentation written for AI agents |
| `llms.txt` | Root pointer to `docs/ai/README.md` for agents that look for that file |
| `server/docs/concepts/README.md`, `server/docs/reference/README.md`, `server/docs/security/README.md` | Indexes for the three new directories, as [CONTRIBUTING.md](../CONTRIBUTING.md) requires |

## Documents added on `main` after the map was written

Server 1.5.2 ([#95](https://github.com/iokaio/munarium/pull/95),
[#96](https://github.com/iokaio/munarium/pull/96)) landed on `main` before this change, and the
branch was merged with it.

| Path | Placement |
|---|---|
| `server/docs/guides/lens.md` (new) | Stays in `guides/`. It is a task guide, and the directory is pinned as described under [`server/docs/guides/` and `server/docs/ops/`](#serverdocsguides-and-serverdocsops) |
| `server/docs/architecture.md` (changed) | The changes were carried into `server/docs/concepts/architecture.md`, with its links written for the new location |
| Other changed documents | Already at their final paths; no link in them pointed at a moved file |

The integration pilot ([#97](https://github.com/iokaio/munarium/pull/97)) landed next.

| Path | Placement |
|---|---|
| `docs/lab/integration/**` (new) | Stays in `docs/lab/`, beside `docs/lab/example/`. Its README runs commands from `docs/lab/integration`, its Compose files and scripts use paths relative to that directory, it calls `../example/lab.py`, and the root `.gitignore` protects its `.env`, results and exports by this exact path. Moving it would break the commands and leave those local files unprotected |

## Re-applying the moves

Run these from the repository root on a branch that still has the old layout.

```console
mkdir -p server/docs/concepts server/docs/reference server/docs/security
git mv server/docs/architecture.md server/docs/concepts/architecture.md
git mv server/docs/model-evidence.md server/docs/concepts/model-evidence.md
git mv server/docs/citation-locators.md server/docs/reference/citation-locators.md
git mv server/docs/wire-compatibility.md server/docs/reference/wire-compatibility.md
git mv server/docs/platform-stage1.md server/docs/reference/platform-stage1.md
git mv server/docs/platform-stage2.md server/docs/reference/platform-stage2.md
git mv server/docs/authority-audit.md server/docs/security/authority-audit.md
git mv server/docs/compliance-readiness.md server/docs/security/compliance-readiness.md
git mv server/docs/lessons-from-vcp.md server/docs/design/lessons-from-vcp.md
git mv server/docs/lessons-from-vcp-impl.md server/docs/design/lessons-from-vcp-impl.md
git mv server/docs/governance-baseline.md server/docs/design/governance-baseline.md
git mv server/docs/governance-baseline.json server/docs/design/governance-baseline.json
```

Then repair the links with the script below. Save it outside the tracked tree (the ignored
`server/scratch/` directory is suitable) and run `python <path>/relink.py` from the repository
root. For every tracked Markdown file it resolves each relative link against the file's location
before the moves, maps the target through the move list, and rewrites it relative to the file's
location now. It changes link targets only, skips fenced code, and leaves a link alone when its
target does not exist.

Run it once, straight after the `git mv` commands and before any other edit. It is not
idempotent: a second run reads the corrected links in a moved file as if they were still written
for the old location. Run on the moves-only commit of this change, it reproduces the link commit
exactly.

```python
import os, posixpath, re, subprocess

D = "server/docs/"
MOVES = {D + old: D + new for old, new in {
    "architecture.md": "concepts/architecture.md",
    "model-evidence.md": "concepts/model-evidence.md",
    "citation-locators.md": "reference/citation-locators.md",
    "wire-compatibility.md": "reference/wire-compatibility.md",
    "platform-stage1.md": "reference/platform-stage1.md",
    "platform-stage2.md": "reference/platform-stage2.md",
    "authority-audit.md": "security/authority-audit.md",
    "compliance-readiness.md": "security/compliance-readiness.md",
    "lessons-from-vcp.md": "design/lessons-from-vcp.md",
    "lessons-from-vcp-impl.md": "design/lessons-from-vcp-impl.md",
    "governance-baseline.md": "design/governance-baseline.md",
    "governance-baseline.json": "design/governance-baseline.json",
}.items()}
BACK = {new: old for old, new in MOVES.items()}
LINK = re.compile(r'(\]\(\s*<?)([^)\s>]+)|(^\s*\[[^\]]+\]:\s*<?)([^\s>]+)|((?:src|href)=")([^"]+)')

def rewrite(path, text):
    old_dir = posixpath.dirname(BACK.get(path, path))
    new_dir = posixpath.dirname(path)
    def fix(m):
        prefix = m.group(1) or m.group(3) or m.group(5)
        target = m.group(2) or m.group(4) or m.group(6)
        if re.match(r"[a-zA-Z][a-zA-Z0-9+.-]*:|#|/", target):
            return m.group(0)
        rel, sep, frag = target.partition("#")
        if not rel:
            return m.group(0)
        resolved = posixpath.normpath(posixpath.join(old_dir, rel.replace("%20", " ")))
        dest = MOVES.get(resolved, resolved)
        if resolved.startswith("..") or (dest == resolved and old_dir == new_dir):
            return m.group(0)
        if not os.path.exists(dest):
            return m.group(0)
        out = posixpath.relpath(dest, new_dir).replace(" ", "%20")
        if rel.endswith("/") and not out.endswith("/"):
            out += "/"
        return prefix + out + sep + frag
    lines, fence = [], False
    for line in text.split("\n"):
        if line.lstrip().startswith("`" * 3):
            fence = not fence
        lines.append(line if fence else LINK.sub(fix, line))
    return "\n".join(lines)

for path in subprocess.check_output(["git", "ls-files", "*.md"], text=True).split():
    with open(path, encoding="utf-8", newline="") as f:
        text = f.read()
    new = rewrite(path, text)
    if new != text:
        with open(path, "w", encoding="utf-8", newline="") as f:
            f.write(new)
        print("relinked", path)
```

When a branch written against the old layout lands first and this change is rebased onto it,
there are two ways to bring its links up to date:

- **Start again from the new base.** Drop the two mechanical commits, run the `git mv` commands
  and the script once on the new base, and commit the moves and the link edits separately.
- **Repair by hand.** Keep the commits, run `py scripts/docs_linkcheck.py` and the Server
  `docs_coverage` test, and correct each link they report. This suits a handful of new links.

Either way, a link that the other branch added inside a moved file is written relative to the
old location, and a link it added elsewhere may point at an old path.

## Files kept in place

A documentation-only change must not alter the behavior of code, tests or CI, and must not break
links that published software already carries. Each file below stays where it is for the reason
given.

### Repository and ecosystem conventions

| Files | Reason |
|---|---|
| `README.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md`, `SUPPORT.md`, `TRADEMARK.md`, `LICENSE`, `NOTICE` | GitHub and licensing conventions; `check_license.py` reads four of them by name |
| `AGENTS.md`, `CLAUDE.md` | Agent-instruction convention; the hygiene workflow requires them to be identical |
| `.github/ISSUE_TEMPLATE/*.md`, `.github/pull_request_template.md` | GitHub reads these paths |
| `server/CHANGELOG.md`, `clients/CHANGELOG.md` | Changelog convention |
| `server/CONTAINER.md` | Source of the Docker Hub description; owned through `.github/CODEOWNERS` |
| `server/README.md`, `clients/README.md`, `clients/rust/README.md`, `clients/python/README.md`, `clients/dotnet/README.md`, `clients/java/README.md`, `server/src/munarium-api-types/README.md`, `server/src/munarium-proto/README.md` | Component front pages and the READMEs that crates.io, PyPI, NuGet and Maven Central publish |
| `server/THIRD_PARTY_NOTICES.md`, `clients/THIRD_PARTY_NOTICES.md`, `clients/python/THIRD_PARTY_NOTICES.md` | Generated notices, checked for drift in CI |

### Contracts, fixtures and documentation that lives with its code

| Files | Reason |
|---|---|
| `server/contract/**/README.md` | Published, vendor-controlled contract directories |
| `server/conformance/SCENARIOS.md`, `server/conformance/results/README.md` | The conformance specification and its results, beside the harness that implements them |
| `server/deploy/helm/munarium/README.md`, `server/deploy/ollama/README.md`, `server/deploy/terraform/example-aks/README.md`, `server/runbooks/README.md`, `server/src/munarium-platform-identity/README.md` | Each documents the directory it is in |
| `server/src/munarium-datastore/tests/fixtures/lexical-compat/README.md`, `server/src/munarium-retrieval/tests/fixtures/legacy-golden.README.md`, `server/tests/fixtures/clearview-phase1/README.md` | Test fixture notes |
| `docs/lab/**` | `scripts/frozen_eval.py`, `scripts/test_lab_example.py` and the example's own scripts read `docs/lab/example/` by path. The governance lab pages stay with their example. The corpus files under `docs/lab/example/corpus/` are data, not documentation |

### `server/docs/api/`

| File | Reason |
|---|---|
| `api/rest.md`, `api/errors.md` | Read by the `docs_coverage` tests in `server/src/munarium-server/src/docs_coverage.rs`; linked from the console; `errors.md` anchors are cited in OpenAPI text and client error types |
| `api/openapi.json` | Generated; drift-checked in `.github/workflows/server-ci.yml` and `server/gates.ps1`; read by `scripts/check_release_versions.py`, `scripts/generate_server_api.py` and `server/contract/mmp/publish.py` |
| `api/grpc-reference.md` | Generated by `gen-grpc-docs`; drift-checked in CI at this path |
| `api/grpc.md` | Cited by Server and client source comments; kept with the rest of `api/` |
| `route-index.py` | A generator named in `.gitignore` and run from this path |

The directory keeps the name `api` and not `reference` for the same reasons.

### `server/docs/guides/` and `server/docs/ops/`

Every Markdown file directly under these two directories is part of the I3 pilot corpus:
`scripts/i3_pilot_fixture.json` selects `server/docs/guides/*.md` and `server/docs/ops/*.md` and
grades queries against named files in them. Moving a file out, moving one in, or renaming either
directory changes what `scripts/i3_eval.py` measures. Both directories therefore keep their names
and their exact contents, and `ops` is not renamed `operations`.

Additional pins on individual files:

| File | Additional pin |
|---|---|
| `guides/getting-started.md` | `scripts/check_release_versions.py`; console links, two with anchors |
| `guides/dev-guide.md` | `docs_coverage` reads its Appendix F; `route-index.py` generates that appendix |
| `guides/frozen-evaluation.md` | `scripts/i3_eval.py`, `scripts/lens_workspace.py` |
| `guides/validation.md` | `server/tools/validation.ps1` |
| `guides/releasing.md`, `guides/server-1.3.md`, `guides/server-1.4.md`, `guides/server-1.5.md` | Ownership rules in `.github/CODEOWNERS` match these paths; moving them would drop the rule |
| `guides/datastore.md`, `guides/evidence-hierarchy.md`, `guides/loading-corpora.md`, `guides/managing-key-and-secrets.md`, `guides/ollama.md` | Console links |
| `guides/document-intelligence.md` | Helm `values.yaml` and Server configuration comments |
| `guides/retrieval-sizing.md` | Comments in the shipped runbooks under `server/runbooks/applications/` and in `docs/lab/example/shape.yaml` |
| `guides/inference-endpoints.md` | Provider source comment |
| `guides/images/*.svg` | Output directory of `scripts/diagrams.py` |
| `ops/mcp.md`, `ops/mmctl.md`, `ops/troubleshooting.md`, `ops/command-recovery.md` | Console links; `ops/mcp.md` is also named in migration `0070_mcp_endpoint.sql` |
| `ops/index-deletion-runbook.md` | Named in OpenAPI and proto descriptions, in `server/retention/*.json` and in migration `0011_collections.sql` |
| `ops/admission.md` | Named in OpenAPI text |
| `ops/backup-restore.md` | `server/retention/artifacts.json`, `server/retention/inventory.json` |
| `ops/clustering.md`, `ops/artifact-damage.md` | Source comments, including `server/docker-compose.yml` |

The console links matter beyond the tests. Published images build links from
`https://github.com/iokaio/munarium/blob/main/server/docs/` and a relative path
(`DOCS_BASE` in `server/src/munarium-server/src/dashboard/mod.rs`), so moving a linked page breaks
links in consoles that are already deployed. Applied migrations cannot be edited at all, so a
path named in one stays stale forever if the file moves.

### `server/docs/design/` and `server/docs/history/`

| Files | Reason |
|---|---|
| `design/console-sessions.md` | Console link; `server/retention/inventory.json`; migrations `0050` and `0087` |
| `design/artifact-damage.md` | Migrations `0060`, `0082` and `0083`; store source comments |
| `design/mcp-analysis.md`, `design/pdf-isolation-measurements.md`, `design/scale-out.md` | Source and Helm comments; Lens cites `mcp-analysis.md` and `scale-out.md` at pinned commits |
| `design/README.md`, `design/airk-analysis.md`, `design/implementation-ledger.md`, `design/repository-handoffs.md` | The ClearView plan and its records. Lens and Matrix cite them at pinned commits, and a reader who follows a citation forward to `main` expects the same path |
| The other ten files already in `design/` | Kept with the plan they belong to, so that `design/README.md` and its ledger keep their relative links |
| `history/README.md`, `history/outline.md`, `history/images/*` | Already the history section; each PNG is paired with its SVG source |

### Loose files that stay at the top of `server/docs`

| File | Reason |
|---|---|
| `README.md` | The component's documentation index |
| `security-posture.md` | Console links; named in OpenAPI text; linked from the root `SECURITY.md` |
| `observability.md` | Console links |
| `embedded-support.md` | Named in `.github/workflows/server-ci.yml`, `server/src/munarium-datastore/Cargo.toml`, `server/tools/embedded-datastore.ps1` and `server/tools/third_party_notices.py` |
| `panic-boundaries.md` | Named by the lint-policy comments in 24 Server source files, including every crate root and `panic_policy.rs` |
| `tokenbudgets.md` | `route-index.py` writes its path into the generated Appendix F of the developer guide |

### `clients/docs/`

`clients/docs/concepts/` and `clients/docs/guides/` already follow the target structure, so
nothing moved. The two version guides, `guides/server-1.1.1.md` and `guides/server-1.2.md`, stay
beside the other guides to match the Server release guides, which are pinned in `guides/`.

## Stale path mentions outside Markdown

These non-Markdown files name an old path in a comment. A documentation-only change does not
edit them. Nothing reads these comments, so no behavior changes.

| File | Mentions | Now at |
|---|---|---|
| `server/deploy/terraform/example-aks/main.tf` line 7 | `docs/architecture.md` | `docs/concepts/architecture.md` |

One Markdown file names an old path in prose: `server/docs/history/outline.md` lists
`server/docs/architecture.md` among the files a past pull request changed. It is a dated record
and was left as written.

## Recommendations

None of these is part of this change.

- **A release section.** `guides/releasing.md`, the `guides/server-*.md` release guides and
  `guides/release-notes-1.3.0.md` would read better under `server/docs/release/`. That needs
  matching edits to `.github/CODEOWNERS`, `scripts/i3_pilot_fixture.json`,
  `scripts/check_release_versions.py` and the root README.
- **`ops` to `operations` and `api` into `reference`.** Both renames need the console's document
  list, the `docs_coverage` tests, the fixture and CI updated together, and they break links in
  deployed consoles unless the old paths keep stub pages.
- **The five pinned loose files.** `security-posture.md`, `observability.md`,
  `embedded-support.md`, `panic-boundaries.md` and `tokenbudgets.md` belong in `security/`,
  `ops/`, `reference/`, `security/` and `reference/` respectively, once the code that names them
  changes with them.
- **Possibly obsolete.** `server/docs/design/handoff-128.md`, `design/phase3-inventory.md` and
  `design/v14-baseline.md` are working records of the 1.5 delivery. A maintainer may want to
  archive them under a dated subdirectory once 1.5.x work closes. `clients/docs/guides/server-1.1.1.md`
  describes a Server version older than the clients' supported range (1.5 and 1.4).
