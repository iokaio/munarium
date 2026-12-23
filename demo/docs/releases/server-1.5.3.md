# Server, Matrix and Lens 1.5.3

The 7 December 2026 (UTC) release set is the local default for the web app and
additional demos. The root Compose stack uses Server. Inventory and
time-slice evidence also use Matrix. Semantic search and time-slice evidence
use CPU Lens.

| Image | OCI index digest | Release source |
|---|---|---|
| `docker.io/iokaio/munarium:1.5.3` | `sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb` | [Server source](https://github.com/iokaio/munarium/blob/3518883efcede1edb07bdf4dbf94db9618cfad03/server/Cargo.toml) |
| `docker.io/iokaio/munarium-matrix:1.5.3` | `sha256:87f90cd6e427bc3fa136209ec796925295df48925a57d2cae09c27d7bdb93c2a` | [Matrix source](https://github.com/iokaio/munarium-matrix/blob/a4ed51261e9fda6245c63afc926c819c59aefb8f/Cargo.toml) |
| `docker.io/iokaio/munarium-lens:1.5.3` | `sha256:b12cdc96cc9b84c29cc1fcf6a4b38b3b12295ad75037023484250e232a2382be` | [Lens source](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/Cargo.toml) |
| `docker.io/iokaio/munarium-lens:1.5.3-cuda` | `sha256:bc8a8de808fe0ec2eedff73e7b2619e50d518b95173ca0e55f7232d532a8554f` | [Lens source](https://github.com/iokaio/munarium-lens/blob/5e307039832d7e8dd0353ef61bd45b938d0f8859/Cargo.toml) |

Server rebuilds by prefix or media type skip denied sources and restore search
on a new index version. Backfill proceeds past denied historical versions, and
semantic indexing skips denied chunks. Migration 0092 is additive.

Matrix now refuses with `class_selection_ambiguous` if permitted authorization
classes tie at the highest access level. This resolves the class-selection
limit recorded for 1.5.2. Lens 1.5.3 synchronizes the version and corrects a
doc comment.

## Clients

| Registry | Server 1.5.3 | Matrix 1.5.3 |
|---|---|---|
| PyPI | [munarium-client](https://pypi.org/project/munarium-client/1.5.3/) | [munarium-matrix](https://pypi.org/project/munarium-matrix/1.5.3/) |
| NuGet | [Ioka.Munarium.Client](https://www.nuget.org/packages/Ioka.Munarium.Client/1.5.3) | [Ioka.Munarium.Matrix.Client](https://www.nuget.org/packages/Ioka.Munarium.Matrix.Client/1.5.3) |
| crates.io | [munarium-client](https://crates.io/crates/munarium-client/1.5.3), [munarium-proto](https://crates.io/crates/munarium-proto/1.5.3), [munarium-api-types](https://crates.io/crates/munarium-api-types/1.5.3) | The time-slice runner pins the [Matrix Rust source](https://github.com/iokaio/munarium-matrix/blob/a4ed51261e9fda6245c63afc926c819c59aefb8f/Cargo.toml). |
| Maven Central | [io.ioka.munarium:munarium-client:1.5.3](https://repo.maven.apache.org/maven2/io/ioka/munarium/munarium-client/1.5.3/munarium-client-1.5.3.pom) | [io.ioka.munarium:munarium-matrix-client:1.5.3](https://repo.maven.apache.org/maven2/io/ioka/munarium/munarium-matrix-client/1.5.3/munarium-matrix-client-1.5.3.pom) |

The web app uses the published .NET client for readiness, reachability and
version probes. The web adapter handles scoped runbook sessions and forwards
stream progress and heartbeats. The thirteen original demos build their
client dependencies from the pinned upstream checkouts, including Java.

## Reproduce the current web default

The root Compose fallback selects the published index. For an explicit pin,
set `MUNARIUM_IMAGE` in the root `.env`.

```dotenv
MUNARIUM_IMAGE=iokaio/munarium@sha256:35a04f7f35f78ff7748fa13a04b6fe1821d56911f7fef92d307b15f592f97beb
```

To build Server from the same source revision, use the `server` directory as
the Docker build context. [Pinned Server Dockerfile](https://github.com/iokaio/munarium/blob/3518883efcede1edb07bdf4dbf94db9618cfad03/server/Dockerfile)

```console
docker build --build-arg SOURCE_REVISION=3518883efcede1edb07bdf4dbf94db9618cfad03 --build-arg BUILD_VERSION=1.5.3 -t munarium-server:1.5.3-source https://github.com/iokaio/munarium.git#3518883efcede1edb07bdf4dbf94db9618cfad03:server
```

Set `MUNARIUM_IMAGE=munarium-server:1.5.3-source` in the root `.env` to use
your local build. Docker assigns the local build its own image digest.

## Upgrade an existing web deployment

Follow [backup and rollback](../ops/upgrade-rollback.md) before changing the
image for an existing database. Update any explicit `MUNARIUM_IMAGE` override
using the recipe above.
After starting, verify `/readyz` and the Server
version in the page footer. Check retrieval and citations against an active
corpus and verify its persona boundaries. The [1.4.0 web guide](server-1.4.0.md)
records the Haiku 5.5 provider settings.

## Local validation

The demo wrappers built and tested on Windows Docker Desktop with Linux
amd64 containers. The original demos used keyless provider fixtures against
the published Server image. Inventory also used the published Matrix image.
Lens semantic search and time-slice evidence ran real CPU inference.
All five Rust workflows were rebuilt and rerun with `serde_json` 1.0.157.

| Application | Language and result |
|---|---|
| Web | .NET pass for the image build, controlled regressions, and an isolated Server 1.5.3 readiness and version-footer smoke test |
| Employee policy assistant | .NET pass for the headless test workflow |
| Meeting commitments | .NET pass |
| Records intake | .NET pass |
| Invoice exception | Python pass |
| Policy change digest | Python pass |
| Inventory replenishment | Python pass |
| Retrieval evaluation | Python pass |
| Engineering change review | Rust pass |
| Maintenance terminal | Rust pass |
| Shift handover | Rust pass |
| Master-data reconciliation | Java pass |
| Order-exception triage | Java pass |
| Quality investigation | Java pass |
| Lens semantic search | .NET, Python and Rust pass, with matching rank tables |
| Time-slice evidence | .NET, Python and Rust pass, with output matching the shared contract. The .NET app also passed in a disposable runner container. |
