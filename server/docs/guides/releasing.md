<!-- SPDX-License-Identifier: Apache-2.0 -->
# Releasing a Server image

The maintainer releases from `main` with the **Server release** workflow after
source CI passes on the tagged commit. Client packages continue to use
[iokaio/munarium-clients-publish](https://github.com/iokaio/munarium-clients-publish).
This workflow does not create tags, release notes, or a GitHub release.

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
- Create a Docker Hub organisation access token scoped to **Image Push** for
  `iokaio/munarium`. Store the token as an environment secret in `release`,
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
- Review the previous-release baseline input. For 1.5.2 it is the
  immutable 1.5.1 digest recorded in the workflow; changing it requires code
  review and matching updates to the verifier and its reviewed target version.
  Do not infer a baseline from a mutable registry tag.

## Rehearse and review

Server 1.5.2's image builds from this source tree and does not require publishing
new client packages or wire crates. The published Rust client 1.5.1 permits the
existing crates.io `munarium-proto` and `munarium-api-types` 1.5.1 releases;
the workspace lockfile's 1.5.2 path dependencies do not change that package.
Do not create `server-crates-v1.5.2` or `clients-v1.5.2` unless a separate
package release is required. The separate clients publisher uses those tags
only when its corresponding family is deliberately dispatched.

Dispatch from `main` with the version, candidate number and reviewed baseline.
Leave `publish` false for a rehearsal. The plan checks the baseline and target
tags with anonymous registry reads and rejects versions older than a published
stable version. A rehearsal uses no registry credentials. Review the artifacts
and job logs: the native builds and OCI audit, platform container and pinned
Ollama tests, scans,
source CI, and the amd64 pre-upgrade backup, prior-release restore and activated
policy recovery checks. A missing or failed check is not release evidence.
The upgrade rehearsal prepares synthetic collection and source rows with SQL;
the 1.5.1 Server builds and enrolls the 1,024-dimension index through its
semantic job API. The 768-dimension vector fixture is seeded with SQL. The
candidate Server must return vector hits for both fixtures after upgrade and
compatible restore. These fixtures do not qualify a production recovery.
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
Each architecture then anonymously pulls and tests the signed digest.

Review the pulled-image receipts before approving the promotion job in
`release`. Promotion rechecks source CI, evidence, candidate tags, both pulled receipts and the
signature. It moves `X.Y.Z`, `X.Y` and `latest` to the certified digest and
checks that earlier numeric tags retain their original digests. Inspect the
promotion receipt. To recover an interrupted publish or promotion, re-run the failed jobs in
the original workflow run so they reuse its candidate archive and evidence.
The workflow rechecks evidence and accepts existing candidate, revision and stable tags only
when their digests match the newly certified archive; it then completes the
remaining aliases. Investigate any digest mismatch rather than overwriting a tag.
A fresh dispatch rebuilds the image and may produce different bytes; a digest
mismatch cannot resume the earlier candidate. Keep the original run artifacts
available until promotion completes.

Finally, update the Docker Hub README and immutable-tag policy manually, then
create the GitHub release and attach the human-reviewed release notes and
relevant evidence. Verify the published digest using the identity for that
release in the [container guide](../../CONTAINER.md#versions-and-verification).
These steps and both approvals require the maintainer; a successful workflow
alone does not establish human review.
