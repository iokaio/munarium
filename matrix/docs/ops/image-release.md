<!-- SPDX-License-Identifier: Apache-2.0 -->
# Matrix image release

The Matrix image is released from the original `iokaio/munarium-matrix` repository by the manual
[`matrix-release` workflow](../../.github/workflows/matrix-release.yml). The copy of
that workflow in this directory does not run, and the workflow has
[not moved to `iokaio/munarium`](../../../docs/monorepo.md#what-has-not-moved-yet).
The settings below belong to the original repository. Matrix
client packages continue to publish through `iokaio/munarium-clients-publish`.
The maintainer chooses the next version; this workflow does not change versions,
create tags, or write release notes.

## Before the first release

1. Protect `main`. The migration assessment found no branch protection on
   Matrix `main`; establish protection equivalent to `iokaio/munarium`, with
   required CI checks, `signed-off`, pull requests, linear history, and no force
   push or deletion. Apply the rules to administrators without bypass. Require
   code-owner review for the protected release files when another eligible
   reviewer is available; an author cannot approve their own pull request.
2. Configure tag rulesets to restrict creation, update and deletion of release
   tags to the maintainer and to prevent bypass. Require full SHA pins for
   Actions and enforce two-factor authentication for organization members.
3. Configure the `release` environment with `@tylerje` as required reviewer,
   self-review allowed, a 10-minute wait timer, no administrator bypass and
   deployments restricted to `main`. Review the rules before enabling the first publish.
4. Create a Docker Hub organization access token limited to Image Push on
   `iokaio/munarium-matrix`. Store it only as the `release` environment secret,
   never as a repository secret. The first command prompts for the token;
   the second prompts for the Docker Hub login name:

   ```sh
   gh secret set DOCKERHUB_TOKEN -R iokaio/munarium-matrix --env release
   gh variable set DOCKERHUB_USERNAME -R iokaio/munarium-matrix
   ```

   Rotate the token by creating a replacement with the same scope, updating the
   environment secret with the first command, and revoking the old token. When
   `munarium-int` retires, remove its obsolete Docker Hub credentials and revoke
   any token used only there; retain the Matrix environment token while needed.
5. Check the Docker Hub immutable-tag policy and README manually. Review the
   workflow and the evidence produced by a rehearsal before the first publish.

## Published 1.6.0

Matrix 1.6.0 was published on 2026-12-09 from [`main` at `6c1a506`](https://github.com/iokaio/munarium-matrix/commit/6c1a506859f5e3fb2a67d5980fef319e44c227fd).
The [release run](https://github.com/iokaio/munarium-matrix/actions/runs/48246083128) published
`1.6.0`, `1.6` and `latest` at index digest
`sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907`. The
[container record](../../CONTAINER.md#published-image-160) lists the source
tag and signing identity. Pair Matrix with Server 1.6.0 using the
[upgrade guide](upgrade-1.6.md).

The Python, .NET and Java 1.6.0 packages are available from PyPI, NuGet and
Maven Central, respectively. [Client release run](https://github.com/iokaio/munarium-clients-publish/actions/runs/48248921986)

## Rehearse and publish

Dispatch from `main` with `version` equal to the checked-in Cargo workspace
version. `publish` and `move_latest` default to false. A rehearsal checks the
source and CI, builds each architecture on its native runner, assembles and
audits the index, tests both platforms against isolated PostgreSQL, scans the
images, and cuts the contract bundle. Review the uploaded source CI, contract,
certification and release evidence, including each build's elapsed time, CLI peak
memory and disk-use snapshots. A rehearsal queries the public registry
anonymously and fails if the version tag already exists; it does not enter the
`release` environment or log in to Docker Hub. The first approved publish
exercises that login.

After the maintainer reviews that evidence, dispatch with `publish` enabled.
The protected `release` job rechecks the archive and evidence, logs into Docker
Hub with the environment token, and pushes the audited index as
`sha-<full-revision>`. It signs and verifies the digest before creating
`X.Y.Z` and moving `X.Y`. Select
`move_latest` only when `latest` should also move. A retry can resume when an
existing version or source tag already points to the audited digest; it refuses
either tag if it points elsewhere. Native runners then verify the signature and
exercise each pulled platform. Review the publication and pulled-image evidence.
A failure can leave the source tag or some release tags published; inspect the
registry before retrying. Release notes, Docker Hub README and immutable-tag
updates remain manual. [CONTAINER.md](../../CONTAINER.md) holds the README text
to paste and, in a comment at its top, the short description. Docker Hub limits
the README to 25,000 characters and the short description to 100. The page has
no relative links; repoint its commit-pinned Matrix links for each release, and
record the published tags, digest and release run in its "Published image"
section.

## Verify an image signature

Resolve the release tag to a digest and verify that digest with cosign. Matrix
1.5.0 was signed by the legacy `iokaio/munarium-int` workflow at
`https://github.com/iokaio/munarium-int/.github/workflows/matrix-release.yml@refs/heads/main`.
Later images released by this workflow use:

```text
https://github.com/iokaio/munarium-matrix/.github/workflows/matrix-release.yml@refs/heads/main
```

Use cosign v3 or later; cosign v2 cannot read the signature format. Resolve
`docker.io/iokaio/munarium-matrix:1.6.0` and replace `<digest>` with the resolved
digest. Compare it with the [published digest](../../CONTAINER.md#published-image-160):

```sh
cosign verify --certificate-identity 'https://github.com/iokaio/munarium-matrix/.github/workflows/matrix-release.yml@refs/heads/main' \
  --certificate-oidc-issuer https://token.actions.githubusercontent.com \
  'docker.io/iokaio/munarium-matrix@<digest>'
```

Matrix 1.5.3 was published on 2026-12-07 from `main` at `a4ed512` with index digest
`sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a`.
Matrix 1.5.1 and 1.5.0 are superseded. The legacy identity applies only to
1.5.0; keep the legacy workflow history available for verification of existing
signatures.
