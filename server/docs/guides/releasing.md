<!-- SPDX-License-Identifier: Apache-2.0 -->
# Releasing a Server image

The maintainer releases from `main` with the **Server release** workflow after
source CI passes on the tagged commit. The Server workflow does not create tags,
release notes, or a GitHub release. The [client publishing tools](../../../clients/release-tools/README.md)
describe the separate workflow that still runs in `iokaio/munarium-clients-publish`.

## Before dispatch

- Merge and review the intended source, including the version updates for the
  release. The tagged release commit must bump `server/Cargo.toml` so the
  path-filtered Server and client CI workflows both run on that exact commit.
  Create the annotated `vX.Y.Z` tag at that commit through the
  maintainer-controlled tag policy. The workflow checks the tag, main ancestry,
  workspace version and the required main CI checks on that exact commit.
- Configure the `release` environment with a maintainer
  reviewer, selected deployment branch `main`, no administrator bypass, and
  self-review allowed while there is one maintainer. Protect `main` and release
  tags with the repository's rulesets, and enforce organization two-factor
  authentication. These settings are external to this repository.
- Create the public Docker Hub repository `iokaio/munarium-compute` for the
  Code Mode worker. The plan reads it without an account and stops if it cannot.
- Create a Docker Hub organisation access token scoped to **Image Push** for
  `iokaio/munarium` and `iokaio/munarium-compute`. Store the token as an environment secret in `release`,
  never as a repository secret. Set the Docker Hub login name as a
  repository variable. These commands prompt for the values without putting the
  token in shell history:

  ```console
  gh secret set DOCKERHUB_TOKEN -R iokaio/munarium --env release
  gh variable set DOCKERHUB_USERNAME -R iokaio/munarium
  ```

  Rotate the token by updating the environment secret, verifying the next
  approved publication, and revoking the old token. When `munarium-int` retires,
  remove its obsolete Docker Hub publishing secrets and revoke any token used
  only by that repository; retain this repository's active token.
- Review the previous-release baseline input. For 1.6.0 it is the
  immutable [published 1.5.3 image digest](../../CONTAINER.md#last-published-image-153)
  recorded in the workflow. Changing the baseline requires code review and
  matching updates to the verifier and its reviewed target version.
  Do not infer a baseline from a mutable registry tag.

## The Code Mode worker

The same run releases the compute worker as `docker.io/iokaio/munarium-compute`,
for AMD64 only. It uses `server/compute/Dockerfile` and follows the steps of the
Server image: archive with SBOM and provenance, audit, scans, approval, import
of the unchanged archive, keyless signature, anonymous pull and promotion of
`X.Y.Z`, `X.Y` and `latest`. The native check is the worker's own
`server/compute/worker/tests/image.sh`. A failure of the worker stops the
release of Server.

The plan requires the release version in `server/compute/Cargo.toml` and as the
chart's `appVersion`. An empty `compute.image.tag` in the chart then names the
worker of the same release. The worker is refused when the Server image of the
same run was built without the feature `code-mode`. The record
`worker-evidence.json` names both image digests.

Publishing the worker does not turn Code Mode on. Server uses a worker only
when it is configured, and each tenant starts with Code Mode off.

### Accepted scan finding

The scan stops the release at every secret and every HIGH or CRITICAL finding.
The maintainer accepted one finding for the worker image on 1 January 2027:
CVE-2026-146838 in `libc6` 2.36-9+deb12u15. Debian 12 has no corrected package.
The defect needs a locale with the character set CP1255. The image has the file
of this character set, but no locale. Scanners that you run on the image report
the finding too.

The exception applies through 31 March 2027 (UTC). After that day the release
stops again. It also stops when Debian offers a corrected package, or when the
finding appears in another package, version or image. The scan report in
`worker-receipts/` keeps the finding, and `worker-evidence.json` lists the
exception under `exceptions`. Each publishing step checks the date again. The
exception is in `EXCEPTIONS` of `server/deploy/publication/worker.py`. Only the
maintainer may add one or extend it. The Server image has no exception.

## Rehearse and review

The Server 1.6.0 image builds from the annotated `v1.6.0` source tag.
The workflow reads the reviewed release tooling from `main` and checks CI on
the tagged source commit. The separate clients publisher uses
`server-crates-v1.6.0` first and then `clients-v1.6.0` on the same commit.

Dispatch from `main` with the version, candidate number and reviewed baseline.
Leave `publish` false for a rehearsal. The plan checks the baseline and target
tags with anonymous registry reads and rejects versions older than a published
stable version. A rehearsal uses no registry credentials. Review the artifacts
and job logs: the native builds and OCI audit, platform container and pinned
Ollama tests, scans,
source CI, and the amd64 pre-upgrade backup, prior-release restore and activated
policy recovery checks. A missing or failed check is not release evidence.
The upgrade rehearsal prepares synthetic collection and source rows with SQL.
The 1.5.3 Server builds and enrolls both the 1,024- and 768-dimension indexes
through its semantic job API. The rehearsal checks migration 0092 on the
baseline and migrations 0100 through 0103 on the candidate. It checks both indexes after the upgrade,
the 1.5.3 backup restore, and the candidate backup restore. Use the separate
production recovery procedures for a production database.

The rehearsal starts the 1.6.0 candidate with the baseline configuration and
requires a failed exit with the documented missing TLS certificate message.
It then starts the candidate with `MUNARIUM_TLS=disabled` and
`MUNARIUM_OUTBOUND_TLS=optional` and verifies its version over loopback HTTP.
The remaining upgrade and native certification probes use these explicit
settings for loopback probes and disposable HTTP providers.
The runners measure the actual hosted resource limits; repeat a failed rehearsal
after correcting the cause. A rehearsal does not create a candidate tag.

## Publish and promote

For the approved release, dispatch the same version with `publish` true and
review the evidence before approving the candidate job in `release`. GitHub
requests approval for each job targeting the protected environment, so the
maintainer approves twice using the same environment and secret. The candidate
job checks the archive and source again, imports the certified index as
`X.Y.Z-rc.N`, signs the digest with keyless cosign, verifies the signature, and
only then adds `sha-<revision>`. If signing
fails, the candidate tag can remain visible without a signature; do not use it
until a retry has signed and verified its digest.
The worker goes through the same steps first in the same job.
Each architecture then anonymously pulls and tests the signed digest, and one
AMD64 runner does this for the worker.

Review the pulled-image receipts before approving the promotion job in
`release`. Promotion rechecks source CI, evidence, candidate tags, all pulled receipts and the
signatures. For the worker and then for Server it moves `X.Y.Z`, `X.Y` and `latest` to the certified digest and
checks that earlier numeric tags retain their original digests. Inspect the
promotion receipt. To recover an interrupted publish or promotion, re-run the failed jobs in
the original workflow run so they reuse its candidate archive and evidence.
The workflow rechecks evidence and accepts existing candidate, revision and stable tags only
when their digests match the newly certified archive; it then completes the
remaining aliases. Investigate any digest mismatch rather than overwriting a tag.
A fresh dispatch rebuilds the image and may produce different bytes; a digest
mismatch cannot resume the earlier candidate. Keep the original run artifacts
available until promotion completes.

For the Docker Hub overview, copy [`server/CONTAINER.md`](../../CONTAINER.md)
from its title through the end of the current `Last published image` section,
stopping before `Historical release records`. Keep that excerpt at or below
25,000 characters. Update the overview and immutable-tag policy manually, then
create the GitHub release and attach the human-reviewed release notes and
relevant evidence. Verify the published digest using the identity for that
release in the [container guide](../../CONTAINER.md#versions-and-verification).
These steps and both approvals require the maintainer; a successful workflow
alone does not establish human review.
