# Agent guidance for Munarium Lens

This public Apache-2.0 repository owns the optional Lens inference endpoint.
Read [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md) and the
[design plan](docs/design/design-plan.md) before editing. This file is the
only agent instruction file; there is no `CLAUDE.md`, and Claude Code reads this
file directly.

## AI documentation

[docs/ai/README.md](docs/ai/README.md) is the entry point to short, source-checked
pages that explain Lens to an agent calling it, deploying its image or changing
this repository. Read the page for your task before changing code. Where a page and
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
