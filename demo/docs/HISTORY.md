# Repository history

This page describes the current repository and summarizes the significant
efforts that produced it.
Dates are commit dates. The linked release pages hold the detailed validation
records.

## Current state

The repository holds one web application and 15 additional demo applications.
It has no published GitHub release and no Git tag. `main` is the only
long-lived branch, with linear history.

| Stack | Service versions |
|---|---|
| Web application (`docker-compose.yml`) | Server 1.5.3, PostgreSQL 16 with pgvector, optional Ollama 0.11.10, .NET 10 and the published Server .NET client 1.5.3 |
| Thirteen original additional demos | Server 1.5.3 and official 1.5.3 client source |
| Inventory replenishment | Server 1.5.3 and Matrix 1.5.3 |
| Lens semantic search | Server 1.5.3 and CPU Lens 1.5.3 |
| Time-slice evidence | Server, Matrix and CPU Lens 1.5.3 |

The [compatibility page](releases/README.md) records image digests and client
sources for each stack.

### Code structure

| Path | Contents |
|---|---|
| `src/Demo.Web/` | ASP.NET Core 10 Razor Pages application: six workspaces, the browser-facing `/api/` endpoints, visitor and operator gates. `Demo.sln` contains this project only. |
| `src/<demo-name>/` | Fifteen self-contained applications in Python, C#, Java and Rust. Each has its own Compose file, fixtures, dependency locks, and `local.ps1` and `local.sh` wrappers. |
| `vendor/` | Six runbooks, six shapes and four provider definitions for the web application, with checksums in `vendor/assets.json` |
| `data/` | Six corpus packs (70,415 documents), their manifest and rights records |
| `tools/` | Setup and loading (`setup.py`, `corpora/`), verification, public-material, license and documentation checks, browser regression suites, capacity preflight and measurement |
| `.github/` | Three workflows (`demo-ci`, `repo hygiene`, `dco`), Dependabot configuration, CODEOWNERS and templates |
| Root | `Dockerfile` and `docker-compose.yml` for the web stack, `run-local.ps1`, `stop-local.ps1`, `deploy.ps1`, `Sync-Assets.ps1`, and the policy, license and contributor files |

### Documentation structure

| Path | Contents |
|---|---|
| `README.md` | Product overview, local start and the demo catalog |
| `docs/README.md` | Complete index of the pages below |
| `docs/architecture.md`, `configuration.md`, `security.md` | Web application reference |
| `docs/guides/` | Quickstart, development, corpora, runbooks and customization |
| `docs/ops/` | Deployment, Azure, corpus loading, local models, access, backup, upgrade and troubleshooting |
| `docs/demos/` | One walkthrough folder for each additional application, plus `plan.md` and `qualification.md` |
| `docs/releases/` | Compatibility page and one dated record for each Server release adopted |
| `docs/ai/` and `llms.txt` | Condensed pages for coding agents |
| `docs/HISTORY.md`, `docs/reorg-map.md` | This page and the record of documentation moves |
| `AGENTS.md`, `CLAUDE.md` | Identical contributor instructions for agents |
| `CONTRIBUTING.md`, `SECURITY.md`, `SUPPORT.md`, `CODE_OF_CONDUCT.md`, `TRADEMARK.md` | Maintainer-controlled policy |
| `data/README.md`, `data/RIGHTS.md`, `tools/corpora/README.md` | Dataset inventory, rights and corpus tools |
| `src/time-slice-evidence/CONTRACT.md` | The shared contract that the three time-slice applications satisfy |

## Significant efforts

### Standalone Apache-2.0 publication (2026-09-09 to 2026-09-10)

Commit `73582fa` created the public repository: the web application, all six
corpus packs, runbooks, provider definitions, portable setup tools,
contribution controls and documentation. Deployment-specific defaults were
replaced and source and data attribution preserved. The earlier repository
history was not published. Validation on Server 1.1.1 is recorded in the
[standalone deployment validation](releases/server-1.1.1-standalone-validation.md).

Follow-up commits in the same two days made the public-configuration
security test recognize signal-terminated applications on Linux (`93671c7`),
added a test for the
reason weak Production configuration is rejected (`99ffd1a`, #4), and aligned
the documentation with the code and published releases (`5d45501`, #5).

### Thirteen additional demo applications (2026-09-11)

PR #7 (`89a5173`) added thirteen non-web applications across Python, C#, Java
and Rust, each with generated synthetic fixtures, an isolated Docker workflow
and a walkthrough that begins with a business case. It also added the shared
capacity preflight, measurement and image-inventory tools. The applications
pinned Server 1.1.1 and built the official clients from a pinned source
checkout. Real-model tests used OpenAI, Anthropic and OpenRouter; keyless
controlled fixtures covered protocol and recovery behavior.

The [demo plan](demos/plan.md) records the portfolio and its design rules.
The [qualification guide](demos/qualification.md) records fixture profiles,
resource measurements and the platform checks that remain open. PR #8
(`6aec81c`, 2026-09-12) added ignore rules for local agent files.

### Server 1.2.0 and 1.2.1 (2026-09-14)

Four changes moved the web stack through two Server releases in one day.

- PR #9 (`0b32ae1`, `32db5e3`, `e23f1c1`) documented Server 1.2 API
  compatibility and the upgrade procedure, pinned the signed 1.2.0 image and
  recorded the online acceptance and its limits. See the
  [Server 1.2 upgrade](releases/server-1.2.md).
- PR #10 (`e331bdc`) documented the transition while 1.2.1 was an unpublished
  candidate. See the [candidate record](releases/server-1.2.1-candidate.md).
- PR #11 (`4446933`) pinned the web stack to published Server 1.2.1 and
  recorded the online acceptance.
- PR #12 (`99d1b95`) aligned the thirteen additional demos, their clients and
  documentation with Server 1.2.1. See the
  [1.2.1 release and integration page](releases/server-1.2.1.md).

### Web application behavior changes (2026-09-14 to 2026-09-16)

- PR #13 (`8945d27`) added the Fast-only mode (`DEMO_FAST_ONLY`) and clearer
  model budget errors.
- PR #14 (`b15e4da`) made OpenRouter Fast the default chat selection. PR #23
  later changed that default.
- PR #15 (`c434bb6`) added `OperatorConsole__VisitorAccess`, which lets
  admitted visitors read the GET-only Server console passthrough. It is off by
  default.

### CI and contributor guidance (2026-09-18 to 2026-09-28)

PR #16 (`ed56e44`, `585ca14`) made the browser and image checks manual and
published the contributor guidance in `AGENTS.md` and `CLAUDE.md`. PR #17 (`ea11d92`) restored automatic
validation and clarified local testing. PR #18 (`ce3caaa`) added the guidance
on PR freshness and permitted merge methods. PR #19 (`45fb120`) added the
Discord invitation. PR #22 (`a25d89d`) added the provider evidence
regressions to CI.

### Runbook evidence requirements (2026-09-26)

PR #20 (`c71627c`) revised the financial-advisory, history-revolution and
threat-intelligence runbooks to state their evidence requirements plainly. It
raised the affected prompt versions and refreshed the asset and import
checksums. The commit records that live prompt evaluation remained pending.

### Server 1.3.0 (2026-09-26)

PR #21 (`5a82b11`) upgraded the web stack and all thirteen additional demos to
Server 1.3.0. The [1.3.0 page](releases/server-1.3.0.md) holds the upgrade
steps, database restoration guidance and local validation.

### Server 1.4.0 for the web application (2026-10-09)

PR #23 (`c850c64`) pinned the web stack to Server 1.4.0, made Claude Haiku 5.5
the default Fast model and bounded streamed answers with an absolute deadline.
The additional demos stayed on 1.3.0 at that point. See
[web integration with Server 1.4.0](releases/server-1.4.0.md). PR #24
(`112ec74`) added the page footer that shows the connected Server's version.

### Dependency maintenance (2026-09-10 to 2026-11-19)

Dependabot and maintainer changes updated Playwright (1.55.1 to 1.65.1),
Microsoft.Data.Sqlite (9.0.8 to 11.0.0) and the setup-node, setup-python and
setup-dotnet actions. PR #37 (`aa71657`) stopped Dependabot from proposing
major updates of the .NET SDK and ASP.NET container images, because every
project targets .NET 10 and an image with only a newer runtime exits at
startup.

### Server, Matrix and Lens 1.5.2 (2026-12-06)

PR #39 (`bcaa303`) added two demos and refreshed the others.

- [Support search with Munarium Lens](demos/lens-semantic-search/README.md)
  runs the same search workflow from Python, C# and Rust and compares hash,
  semantic and reranked results.
- [Time-slice evidence](demos/time-slice-evidence/README.md) captures dated
  PostgreSQL and DynamoDB evidence through Matrix and finds it through Server
  and Lens, from .NET, Python and Rust against a shared contract.
- The thirteen original demos moved to Server 1.5.2, and inventory
  replenishment to Matrix 1.5.2.

The [1.5.2 compatibility record](releases/server-1.5.2.md) lists image
identities, client sources and local validation. The web stack stayed on
Server 1.4.0.

### Documentation reorganization (2026-12)

The documentation was regrouped for reviewers and coding agents. Three pages
moved, `docs/README.md` became a complete index, and this page, the agent
pages and `llms.txt` were added. The [reorganization map](reorg-map.md) lists
every move.

### Server, Matrix and Lens 1.5.3 (2026-12-07)

The web stack moved to Server 1.5.3 and its published .NET client. The
additional demos moved their service images and client dependencies to the
same release set. Matrix refuses ambiguous authorization-class selection, and
Server continues indexing when a source is denied. See the
[1.5.3 compatibility record](releases/server-1.5.3.md) for exact pins.

## Service versions adopted

| Date | Web stack | Additional demos | Change |
|---|---|---|---|
| 2026-09-09 | Server 1.1.1 | None | Initial publication |
| 2026-09-11 | Server 1.1.1 | Server 1.1.1 | #7 |
| 2026-09-14 | Server 1.2.0, then 1.2.1 | Server 1.2.1 | #9, #11, #12 |
| 2026-09-26 | Server 1.3.0 | Server 1.3.0 | #21 |
| 2026-10-09 | Server 1.4.0 | Server 1.3.0 | #23 |
| 2026-12-06 | Server 1.4.0 | Server, Matrix and Lens 1.5.2 | #39 |
| 2026-12-07 | Server 1.5.3 | Server, Matrix and Lens 1.5.3 | #42 |

## Pull requests closed without merging

Seven Dependabot pull requests were closed unmerged: #1, #28, #30, #32, #33,
#34 and #38. PR #6 replaced #1 with a maintainer change. PR #37 explains why
the .NET 11 image updates in #32 and #33 were declined.
