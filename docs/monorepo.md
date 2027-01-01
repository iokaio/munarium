# Repository layout and migration status

Munarium's components now share one repository. Matrix, Lens, the Demo and the client publishing
tools were separate repositories until their sources were imported here on 22 December 2026. This
page says where each one came from, what works from this repository and what still runs from the
original ones.

## Where each component lives

| Directory | Component | Imported from | Source revision |
|---|---|---|---|
| [server/](../server/README.md) | Munarium Server | Developed here | |
| [clients/](../clients/README.md) | Server client libraries | Developed here | |
| [matrix/](../matrix/README.md) | Munarium Matrix and its clients | [iokaio/munarium-matrix](https://github.com/iokaio/munarium-matrix) | `5265445c0b2dba1c383aa66a37e493a38460119b` |
| [lens/](../lens/README.md) | Munarium Lens | [iokaio/munarium-lens](https://github.com/iokaio/munarium-lens) | `f0046322d45d6754eedec46d6a51ef80425da29e` |
| [demo/](../demo/README.md) | Example applications and datasets | [iokaio/munarium-demo](https://github.com/iokaio/munarium-demo) | `155660790f4449f3236152b9509d1647db1ae55b` |
| [clients/release-tools/](../clients/release-tools/README.md) | Client package publishing workflow and planner | [iokaio/munarium-clients-publish](https://github.com/iokaio/munarium-clients-publish) | `478805c77b0d5618bd7e8b137c1bd704edad262f` |

Each directory was imported unchanged from the `main` branch of its source repository.

## What stays separate

Sharing a repository does not merge the products:

- Server, Matrix and Lens keep their own images, processes and Cargo workspaces.
- Server and Matrix share no crate or path dependency. They meet only at the versioned
  [wire contract](../server/contract/README.md).
- Each imported directory keeps its own `AGENTS.md`, `CONTRIBUTING.md`, checks and changelog. Run
  its commands from that directory.

## Build and test CI

Builds and tests are manual. Pull requests still run the required DCO and repository hygiene
checks. Hygiene also runs on pushes to `main` and weekly. Merging several pull requests does
not queue component builds.

After the workflows land on the default branch, use **Actions > Full CI rehearsal (no publishing) >
Run workflow**. Choose a branch or tag and a stage, or run:

```console
gh workflow run ci-rehearsal.yml --repo iokaio/munarium --ref main -f stage=all
gh run list --repo iokaio/munarium --workflow ci-rehearsal.yml
gh run watch RUN_ID --repo iokaio/munarium --exit-status
```

The run tests the selected remote revision, not local changes or later merges. Check the run's
commit before relying on the results. `all` runs all seven workflows below and rehearses package
and image builds. Select `packages` for SDK builds and offline release plans, or `images` for
Server, Matrix, Lens and Demo images. `native`, `assemble` and `certify` stop after the named
Server and Matrix image stage, including its prerequisites. `lens-images` builds and smoke-tests
Lens CPU and CUDA images. Each component workflow can also be dispatched separately.

The rehearsal uses local Maven staging, Python and NuGet distributions, and Cargo package file
lists. It assembles and tests native Server and Matrix images on amd64 and arm64, including a
Server upgrade check on amd64. Intermediate OCI archives are GitHub Actions artifacts retained
for one day. It never pushes to a registry, signs, deploys or creates release tags. It does not
replace release approval or tagged-source verification. For a Server release, dispatch Server
and SDK CI directly on the exact `main` revision so the release verifier sees their original
check names rather than the caller-prefixed names.

| Workflow | Coverage |
|---|---|
| [Server](../.github/workflows/server-ci.yml) | Server gates, platform authority, embedded storage, Code Mode worker and its image, dependency policy and Terraform |
| [SDKs](../.github/workflows/clients-ci.yml) | Server wire crates, SDK packaging and live conformance |
| [Matrix](../.github/workflows/matrix-ci.yml) | Rust, database and client tests, image build and comparison with the Server's vendored contract |
| [Matrix and Server](../.github/workflows/matrix-server-contract.yml) | Integration tests against Server from the same revision and a pinned release |
| [Lens](../.github/workflows/lens-ci.yml) | Repository checks, CPU and CUDA-feature builds and tests; not GPU qualification |
| [Demo](../.github/workflows/demo-ci.yml) | Build, browser tests, corpus integrity, image build and deployment boundary |
| [Client publishing tools](../.github/workflows/client-planner-ci.yml) | Offline planner tests, documentation links and source configuration parsing |

The root licence check runs the publishing tools' own gate separately from the SDK gate.
The planner has its own notice; it is not a copy packaged with an SDK.

## What has not moved yet

| Area | Current state |
|---|---|
| Repository settings | Nested `.github/` directories are inactive. Edit the root workflows for CI in this repository. The root documentation check does not read component pages |
| Matrix contract pin | Server CI still checks out pinned `iokaio/munarium-matrix` revisions. The Server's Matrix tools do not look in `matrix/` by default. See the [contract guide](../server/contract/README.md#the-rule) |
| Matrix and Lens images | Published 1.6.0 images were built and signed by the workflows in the original repositories, and those are the identities to verify. No release workflow for them runs from here |
| Client packages | Every client family, including the Server's, is published by the workflow in `iokaio/munarium-clients-publish`. Its registry registrations and secrets are there. The copy in `clients/release-tools/` cannot publish |
| Release tags | Tags were not imported. In this repository `v1.5.1`, `v1.5.2`, `v1.5.3` and `v1.6.0` are Server releases. Lens uses the same names in its own repository |

## Public material in the imports

The Demo ships dataset identifiers, fictional names, runbook design notes, evaluation results
and costs, and an overview image. These are public product examples. The Matrix and client
publishing scanners also contain the terms they check for in their rule definitions.

The [root scan allowlist](../scripts/private_material_scan.allow) records the reason for each
approved file and rule. Each exception covers that rule throughout the named file, including
future edits. Other rules still apply, and no component directory is excluded.

## Working during the migration

- Change component source here. Do not make the same change separately in an original repository:
  the two copies would diverge.
- A Matrix, Lens or client package release still needs its original repository. Agree with the
  maintainer how a change made here reaches it before planning a release.
- Links to the original repositories remain in release records, digests and dated documents. They
  identify the exact source of a published artifact, so do not rewrite them to local paths.

The [Matrix packaging analysis](../server/docs/design/matrix-packaging-analysis.md) records the
arguments against merging the repositories, including the work the merge requires.
