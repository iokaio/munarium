# Agent guidance for Munarium Lens

This directory holds the optional Lens inference endpoint, part of the public
Apache-2.0 repository `iokaio/munarium`. It was imported from
`iokaio/munarium-lens` on 22 December 2026; [docs/monorepo.md](https://github.com/iokaio/munarium/blob/main/docs/monorepo.md)
says what has not moved. Commands and paths are relative to `lens/`. The root
[AGENTS.md](https://github.com/iokaio/munarium/blob/main/AGENTS.md) governs branches, commits, PRs, merges and protected
files, and prevails where the two disagree on those. Edit Lens CI in the root
`.github/workflows/`. Run the checks locally and record the results.

Read [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md) and the
[design plan](docs/design/design-plan.md) before editing. There is no
`CLAUDE.md`; Claude Code reads `AGENTS.md` directly.

## AI documentation

[docs/ai/README.md](docs/ai/README.md) is the entry point to short, source-checked
pages that explain Lens to an agent calling it, deploying its image or changing
it here. Read the page for your task before changing code. Where a page and
this file disagree, this file governs; where a page and a source disagree, the
source is right.

- [docs/ai/README.md](docs/ai/README.md): purpose, covered versions, page index and authoritative references.
- [docs/ai/overview.md](docs/ai/overview.md): what Lens is, architecture, data flow, invariants, limits and known gaps.
- [docs/ai/docker.md](docs/ai/docker.md): image names and tags, a minimal Compose file, ports, volumes, health checks and authentication.
- [docs/ai/api.md](docs/ai/api.md): the HTTP routes, request and response shapes, and refusal codes.
- [docs/ai/configuration.md](docs/ai/configuration.md): every `LENS_*` environment variable with its default and range.
- [docs/ai/integration.md](docs/ai/integration.md): how Lens works with Munarium Server and Matrix, and the client libraries.
- [docs/ai/development.md](docs/ai/development.md): build, test and check commands, and a map of the source.

## Rules

- Confirm the repository, branch, remote and working-tree status. Preserve
  unrelated edits. Keep changes focused, run the documented checks and report
  unavailable evidence as such.
- Keep credentials, weights, local mounts, private corpora, request text,
  judgments and restricted receipts out of tracked files, logs and PRs.
  Use synthetic test inputs. Do not force-add an ignored file.
- Preserve approved profile identity, offline artifact verification,
  authenticated service transport and content-free errors. Server owns
  authorization, placement policy, metering, enrollment and citation release.
  Follow the hub decision and export workflow for shared wire changes.
- Preserve protected-file ownership and repository checks. Use PRs against
  `main`. When authorized to commit, use the configured contributor identity
  and `git commit -s`. Keep AI provenance factual in the PR's disclosure
  field. Leave human review and rights attestations to the contributor.
- Publishing, merging, rolling out and paid qualification require explicit
  authorization. Suspected vulnerabilities use the private reporting
  process in [SECURITY.md](SECURITY.md).
