<!-- SPDX-License-Identifier: Apache-2.0 -->
# Releasing Lens

Lens releases are Docker Hub images for Linux amd64 and arm64 (CPU), and Linux amd64 (`-cuda`). The CPU image includes verified INT8 models; the CUDA image includes INT8 and FP16. Lens makes no serving-time downloads. Production qualification remains a separate maintainer decision. The crate is not published.

The release workflow runs from the original `iokaio/munarium-lens` repository. The copy under `lens/.github/` does not run, and releases have [not moved to `iokaio/munarium`](https://github.com/iokaio/munarium/blob/main/docs/monorepo.md#what-has-not-moved-yet).

Version 1.6.0 is the current release. The [v1.6.0 tag](https://github.com/iokaio/munarium-lens/tree/v1.6.0)
points to `1f9e7fc2ba6c85313fc9d8b5930f02717770b468`. The [release run](https://github.com/iokaio/munarium-lens/actions/runs/48241278838/attempts/4)
published these Docker Hub images on 9 December 2026 UTC.

| Variant | Tags | Published digest |
|---|---|---|
| CPU | `1.6.0`, `1.6`, `latest` | `sha256:05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990` |
| CUDA | `1.6.0-cuda`, `1.6-cuda`, `latest-cuda` | `sha256:8776a2b0cc6099ec470937032026ac047864266dfef4e98f182a79987d3f72c5` |

The [publish job](https://github.com/iokaio/munarium-lens/actions/runs/48241278838/job/148133139074)
signed both images and attached CycloneDX SBOM and release-evidence
attestations. The pulled-image jobs verified the signature and both
attestations, then smoke-tested [CPU amd64](https://github.com/iokaio/munarium-lens/actions/runs/48241278838/job/148135506539),
[CPU arm64](https://github.com/iokaio/munarium-lens/actions/runs/48241278838/job/148135506593)
and [CUDA amd64 without a GPU](https://github.com/iokaio/munarium-lens/actions/runs/48241278838/job/148135506604).

Version 1.5.3 also carries both attestations. Versions 1.5.1 and 1.5.2, including their CUDA variants, are on Docker Hub with signatures but without those attestations. Their GitHub release drafts were deleted and their Git tags remain. Earlier GHCR copies remain private; the maintainer will delete them.

The Docker Hub short description is: **Self-hosted semantic retrieval and reranking for Munarium Server.** The full repository README is [DOCKERHUB.md](../../DOCKERHUB.md).

## Prepare a release

Merge the release workflow and intended version into protected `main`. Wait for `signed-off`, `lens-cpu`, and `private material, licences and notices` on the exact commit. The release plan checks these names in `scripts/release_plan.py`; update that list when required checks change. The version must match `Cargo.toml`. A rehearsal may use version `0.0.0`, but it cannot be published. For a publish run, create an annotated `vX.Y.Z` tag pointing to the dispatch commit under the tag ruleset.

Configure the `release` environment to permit only `main`, require a reviewer, and disallow administrator bypass. The Docker Hub repository must be public. Store an organization token scoped to Image Push on the repository interactively:

```sh
gh secret set DOCKERHUB_TOKEN -R iokaio/munarium-lens --env release
gh variable set DOCKERHUB_USERNAME -R iokaio/munarium-lens --body 'DOCKER_HUB_LOGIN_NAME'
```

Replace the placeholder with the Docker Hub login name. Do not put the token on the command line. Rehearsals require no registry credentials. Publication requires explicit authorization.

Dispatch `release.yml` from `main` with the checked-in version and `publish=false` for rehearsal. For an authorized release, use `publish=true`. The workflow builds the images, verifies the baked models, runs real-weight smoke tests and the HIGH/CRITICAL vulnerability gate, and retains the release evidence and CycloneDX SBOM as workflow artifacts. The CUDA hosted test runs without a GPU; GPU qualification remains separate.

The plan reads Docker Hub tags anonymously. Before promotion the workflow compares existing immutable version and revision tags with the certified digest and refuses a mismatch. It stages both certified images by digest, signs each with the release workflow identity, attaches and verifies the SBOM and release-evidence attestations, then promotes `X.Y.Z`, `X.Y`, `latest` and `sha-REV` and their `-cuda` equivalents. The pulled-image checks verify signatures and attestations and exercise the images on their supported architectures.

## Accepted scan finding in the CPU image

The vulnerability gate stops the release at every secret and every HIGH or CRITICAL finding. The maintainer accepted one finding for the CPU image on 1 January 2027: CVE-2026-146838 in `libc6` 2.36-9+deb12u15. Debian 12 has no corrected package. The defect needs a locale with the character set CP1255, and the image contains no locale. Scanners that you run on the image report the finding too.

The exception applies through 31 March 2027 (UTC). After that day the release stops again. It also stops when Debian offers a corrected package, or when the finding appears in another package, version or image. The workflow artifacts `scan-amd64` and `scan-arm64` keep the finding, and the line `exceptions=` of the release evidence names the exception. The publish job checks the date again. The exception is in `EXCEPTIONS` of `scripts/check_trivy_report.py`. Only the maintainer may add one or extend it. The CUDA image has no exception.

## Verify an image

Resolve the chosen tag to a digest and verify it with cosign. The `release.yml` identity applies from version 1.5.2 onward:

```sh
IMAGE=docker.io/iokaio/munarium-lens@sha256:REPLACE_WITH_DIGEST
IDENTITY=https://github.com/iokaio/munarium-lens/.github/workflows/release.yml@refs/heads/main
ISSUER=https://token.actions.githubusercontent.com
cosign verify --certificate-identity "$IDENTITY" --certificate-oidc-issuer "$ISSUER" "$IMAGE"
```

For 1.5.1 and 1.5.1-cuda, use the mirror workflow identity instead:

```sh
MIRROR_IDENTITY=https://github.com/iokaio/munarium-lens/.github/workflows/release-mirror-dockerhub.yml@refs/heads/main
cosign verify --certificate-identity "$MIRROR_IDENTITY" --certificate-oidc-issuer "$ISSUER" "$IMAGE"
```

For 1.5.3 and later, verify and retrieve the attestations:

```sh
cosign verify-attestation --type cyclonedx --certificate-identity "$IDENTITY" --certificate-oidc-issuer "$ISSUER" "$IMAGE"
cosign verify-attestation --type https://ioka.io/munarium-lens/release-evidence/v1 --certificate-identity "$IDENTITY" --certificate-oidc-issuer "$ISSUER" "$IMAGE"
cosign download attestation "$IMAGE"
```

For 1.5.3 and later, use `verify-attestation` to authenticate a predicate before relying on it; `download attestation` retrieves the attached envelopes. Configure authenticated transport and model overrides as described in the [serving guide](../operations/serving.md) and [local guide](local-development.md).
