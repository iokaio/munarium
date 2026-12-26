<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Product lifecycle

## Support and version policy

Enterprises plan around how long a version is supported and how much
notice a change gets.

**1.6 today.** [SUPPORT.md](../../SUPPORT.md) states that the Apache-2.0
open edition includes no support commitment, no supported-version window and
no long-term support branch, reserving production support for a separate
Munarium Enterprise subscription. Compatibility between Server, Matrix, Lens
and the clients is stated in several places across the component directories.

**Proposal (S; needs a maintainer and business decision).**
- Publish a release cadence and a supported-version window, for example
  the current and previous minor versions.
- Publish a deprecation policy: at least one minor release of notice, with
  warnings in logs and the console.
- Decide whether there will be a long-term support line.
- Keep one compatibility matrix for the suite, which the [shared version
  source](architecture.md#problems-shared-by-all-three) checks.

## Edition and licensing boundary

**1.6 today.** Everything in the public repositories is Apache-2.0, while
[SUPPORT.md](../../SUPPORT.md) names a separate proprietary Munarium
Enterprise subscription. The [marketplace analysis](../marketplaces.md)
recommends a free open edition for the 1.7 listings. Matrix has an adapter
registry intended for adapters outside its repository, but in-tree adapters
bypass it (see [Matrix item
3](architecture.md#3-adapter-kinds-are-a-closed-list-hard-coded-in-the-server)).

**Boundary.** The services, operator tools, contracts and SDKs in this
repository remain available under Apache-2.0. Applications consume
published interfaces. Keep service authorization, audit and evidence
checks independent of any application license. Document how separately
distributed adapters use the public SPI without a service fork.

## Console accessibility and translation

Public-sector and many enterprise buyers require accessibility
conformance, and international teams need the console in their own
language.

**1.6 today.** The console is server-rendered HTML built in Rust strings.
The repository checks alt text on documentation images. No automated
accessibility check of the console pages was found, and all console text
is English, written in the code.

**Proposal.**
1. Add automated accessibility checks to the existing browser test tier
   (`server/ui-smoke`), and fix what they find (M).
2. Commission a Web Content Accessibility Guidelines (WCAG) 2.2 level AA
   review (needs a budget).
3. Move console text into message catalogs so it can be translated (M,
   easier after [Server item
   9](architecture.md#9-the-console-is-html-strings-inside-the-server-binary)
   adds templates).

## Lens on GPUs in production

**1.6 today.** Lens publishes a CUDA image, built on NVIDIA's base image.
The [marketplace analysis](../marketplaces.md) notes that the base image's
redistribution terms were not verified, and that no production
qualification on GPUs exists. Each Lens stage runs one model session at a
time (see [Lens item
4](architecture.md#4-concurrency-limits-overstate-real-parallelism)).

**Proposal.**
1. License review of the CUDA base image (S; maintainer decision).
2. A session pool and batching so a GPU is used fully (M).
3. Qualification on one cloud GPU node type and one on-premises GPU, with
   published throughput (M; needs approval of paid resources).

## Operator handbook

**1.6 today.** Operations guidance exists but is spread out:
- Server's [deployment runbook](../../server/docs/ops/deployment-runbook.md),
  [clustering](../../server/docs/ops/clustering.md),
  [backup and restore](../../server/docs/ops/backup-restore.md) and
  [troubleshooting](../../server/docs/ops/troubleshooting.md) guides;
- a separate upgrade guide for each version in Server and Matrix;
- Lens's own README.

**Proposal (M).** One handbook for the suite:
- an installation guide for each [tested deployment
  design](deployment.md#tested-deployment-designs);
- day-to-day operations;
- an index of upgrade guides;
- incident runbooks for the common failures, each with commands tested in
  CI or a recorded run:
  - database unavailable;
  - Matrix unreachable;
  - Lens not ready;
  - certificate expiry;
  - storage full;
  - a failed index build.
