# Documentation reorganization map

This page records the December 2026 reorganization of `docs/`. Use it to
translate an old path found in a commit, issue or bookmark.

## Moved pages

Three pages moved. Their text is unchanged apart from relative links.

| Old path | New path | Reason |
|---|---|---|
| `docs/demo-qualification.md` | `docs/demos/qualification.md` | It covers only the additional applications, so it belongs with their walkthroughs. |
| `docs/other-demo-plans.md` | `docs/demos/plan.md` | It is the plan for the additional applications. "Other" described its position relative to the web app, not its content. |
| `docs/releases/open-source-preparation.md` | `docs/releases/server-1.1.1-standalone-validation.md` | Its title is "Standalone deployment validation" and it records a Server 1.1.1 run. The new name matches the other `server-<version>` records. |

Git records each move as a rename, so `git log --follow <new path>` shows the
earlier history.

## New pages

| Path | Purpose |
|---|---|
| `docs/HISTORY.md` | Current structure of the code and documentation, and a summary of each significant effort |
| `docs/reorg-map.md` | This page |
| `docs/ai/README.md` | Index and working rules for coding agents |
| `docs/ai/web-app.md` | How the web application works and why it exists |
| `docs/ai/demos.md` | What each additional demo teaches and where its code is |
| `docs/ai/service-images.md` | How the demos run the Server, Matrix and Lens images |
| `llms.txt` | Root entry point for agents, linking to the pages above |

## Updated pages

`docs/README.md` was rewritten as a complete index that links every page under
`docs/`. The root `README.md` gained links to that index and to the agent
documentation.

Relative links were updated in these files to follow the moves. No other text
in them changed.

- `README.md`, `AGENTS.md` and `CLAUDE.md`
- `docs/demos/README.md`, `docs/demos/plan.md` and `docs/demos/qualification.md`
- `docs/releases/README.md`
- The 13 original walkthroughs under `docs/demos/<demo-name>/README.md`

## Pages left in place

Before each move, the code, workflows, Dockerfiles, Compose files, wrappers and
tools were searched for documentation paths and file names. The search found
two references from outside the documentation:

- `license_inventory.json` lists `docs/images/overview.png` and thirteen
  `docs/demos/<demo-name>/application.png` files by path.
- A comment in `tools/restore_drill.py` names `backup-restore.md`.

These pages and folders therefore keep their paths:

| Path | Why it stays |
|---|---|
| `docs/demos/<demo-name>/` and `docs/images/` | The license inventory records their image files by path. |
| `docs/ops/backup-restore.md` | A tool comment refers to it by name. |
| `docs/security.md` | `SECURITY.md` links to it, and that policy file is maintainer-controlled. |
| `docs/guides/development.md` | `CONTRIBUTING.md` links to it, and that policy file is maintainer-controlled. |
| `docs/architecture.md` and `docs/configuration.md` | They form one set with `security.md`, which stays. |
| `docs/guides/`, `docs/ops/` and `docs/releases/` | The folders already group pages by purpose, and published links to them remain valid. |

Nothing under `src/`, `tools/`, `vendor/`, `data/` or `.github/` moved,
including `src/time-slice-evidence/CONTRACT.md` and `tools/corpora/README.md`.

## Statements that predate later changes

The reorganization did not rewrite existing pages. A reviewer comparing them
with the current code will find these older statements:

- At the time of the move, `docs/guides/quickstart.md` still described Server
  1.3.0. The quickstart now reflects the Server 1.4.0 pin in `docker-compose.yml`.
- `docs/architecture.md` and `docs/demos/plan.md` describe thirteen additional
  applications. There are now fifteen.
- The root `README.md` gives 2026-09-14 as the date on which the repository
  had no published GitHub release. The repository still had no release or tag
  on 2026-12-06.
- `docs/guides/README.md` and `docs/ops/README.md` are short lists whose link
  text follows the file names. `docs/README.md` is the complete index.
