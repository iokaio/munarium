# Server 1.5.2 additional-demo compatibility

The thirteen original demos pin the published Server 1.5.2 image. The
inventory replenishment demo also pins the published Matrix 1.5.2 image.
Each demo uses its own Compose file and dependency locks. The root web stack
has its own [Server 1.4.0 compatibility record](server-1.4.0.md).

## Published images

Docker Buildx reported the following OCI index and Linux platform digests for
the 1.5.2 tags on Docker Hub.

| Image | Index | Linux AMD64 | Linux ARM64 |
|---|---|---|---|
| `docker.io/iokaio/munarium:1.5.2` | `sha256:c5317d55023832ef09816f7aa5fd5ed3ddbac007fc3f268be86cf7fbdcb37f89` | `sha256:6d77480d24a003e785398b91c30f48588b3e3089c5614a8b414c65b733809a82` | `sha256:1865847068f6dc1e331e00df77998131656c8190cc786fc70a4d2bfdfef0b3d8` |
| `docker.io/iokaio/munarium-matrix:1.5.2` | `sha256:ca2ef662b4070eb619fe64497c90eda0d90baf23c86339f252eabc071b0cc4b0` | `sha256:1c9ae5cab713df3a9bc848d4a1d061e4bb995f3f4e8c279e87ae8f2d40eb18ce` | `sha256:66580eda7e519de0f6f86a03b6302963bfb1db840fe9e1daaa9db849e5e3dfde` |
| `docker.io/iokaio/munarium-lens:1.5.2` (CPU) | `sha256:976e32d7831070398719bf503df9162db145e490284eea9eac7640ceca3971e3` | `sha256:ecc2a96c4757009152d09cf5d3fa3a37ecf72b50c13e630d0c9969418b181209` | `sha256:084ba3e07080c280ad415295cc5051705410ca69a6594b5721b9cdb74377740b` |

The [Lens semantic search demo](../demos/lens-semantic-search/README.md) and
[time-slice evidence demo](../demos/time-slice-evidence/README.md) run the CPU
Lens image. Their walkthroughs record their image pins, client versions and
live-stack validation. The [Server Lens guide](https://github.com/iokaio/munarium/blob/v1.5.2/server/docs/guides/lens.md)
describes the collection enrollment workflow.

## Official client sources

The existing demos build official Server clients 1.5.2 and Rust wire crates
1.5.2 from the public [Server v1.5.2 release](https://github.com/iokaio/munarium/releases/tag/v1.5.2)
commit `1d21c9a9f8583de82ada355447960363a393ae53`. Inventory builds its Matrix
Python client 1.5.2 from the public [Matrix client release](https://github.com/iokaio/munarium-matrix/releases/tag/matrix-clients-v1.5.2)
commit `8e6d43dd9e409c3ff4b3762d51c3b94499278fdb`.

The pinned checkouts provide the SDK conformance suites, controlled provider
fixtures, and shared wire definitions used by the existing wrappers. The builds
fetch those exact sources. Inventory calls Matrix through its Python SDK.
The two newer demos use published Server clients. Time-slice evidence also
uses published .NET and Python Matrix clients and the Rust Matrix client
from the same public Matrix release commit.

The Python conformance workflow uses the Server release's deterministic
embedding endpoint to probe and bind 64-, 768-, and 4,096-dimensional models
over REST and gRPC. These cases exercise the binding protocol with synthetic
vectors. The wrapper requires 316 passing cases. It recognizes four kernel-only
chronology skips, three optional Office export skips, and eight platform skips
that require a locally built Server binary and isolated deployment resources.

Inventory uses contract verification to check the read-only PostgreSQL role
and the reviewed query under Matrix's class credential selection. Matrix 1.5.2
refuses standalone source introspection for class-specific credentials.

## Local validation

The PowerShell `local.ps1 -Action test` runs use the default synthetic profile
on Windows Docker Desktop with Linux AMD64 containers. These working-tree runs
use fresh project volumes, the published service images, and controlled provider
fixtures. Wrapper output is retained under `artifacts/demo-a-refresh/` and
per-run reports under `artifacts/<demo>/test/<run-id>/`.

| Demo | Passing run ID | Results |
|---|---|---|
| Employee Policy Assistant | `0254155d1af54d808a754f0a19631db6` | 27 application checks and 134 SDK checks passed. Two SDK chronology cases were skipped. Three Release builds passed with zero warnings. |
| Engineering Change Review | `9325c36516e944db82e9633e453c7569` | 26 application checks and 103 SDK checks passed, including crash recovery and REST and gRPC conformance. Cargo format and Clippy passed. |
| Inventory Replenishment | `ba479b3bca2d4ef5b5f28886c1b017a1` | 30 application checks passed, including source-outage and restart checks. Server SDK reported 316 passes and 15 expected skips. All 38 Matrix SDK checks passed. Matrix reported exact compatibility with Server 1.5.2. |
| Invoice Exception | `fa1c70d290c3498b87383203a6bfa441` | 25 unit checks, 32 combined unit and integration checks, and 316 SDK checks passed. The SDK reported 15 expected skips. All 20 invoice packets passed the quality check. |
| Maintenance Terminal | `0ed160261ed5415ca26fdd4761ebde34` | 25 application checks and 103 SDK checks passed, including REST and gRPC conformance. Cargo format and Clippy passed. |
| Master Data Reconciliation | `56c667db593f4354840671cdeae408e0` | 27 application checks and 126 SDK checks passed. One SDK chronology case was skipped. |
| Meeting Commitments | `25182552a2e9498d8bcd75b379524f1d` | 26 application checks and 134 SDK checks passed. Two SDK chronology cases were skipped. Three Release builds passed with zero warnings. |
| Order Exception Triage | `34f0ed719a094606b628521143dca42c` | 31 application checks and 126 SDK checks passed. One SDK chronology case was skipped. |
| Policy Change Digest | `f756ebe91bd14f92884cc7b619957712` | 25 application checks and 316 SDK checks passed. The SDK reported 15 expected skips. |
| Quality Investigation | `289d55ff3c904050b035d34b468c6cd8` | 24 application checks and 126 SDK checks passed. One SDK chronology case was skipped. |
| Records Intake | `67818c4b8e634743885f8bdea44d4296` | 21 application checks and 134 SDK checks passed. Two SDK chronology cases were skipped. Three Release builds passed with zero warnings. |
| Retrieval Evaluation | `bf4d6b1697b247b2b505e98df05580d3` | 25 application checks and 316 SDK checks passed. The SDK reported 15 expected skips. Scoring and plot rendering completed. |
| Shift Handover | `3fa0382177e449899e75cb41203882a8` | 21 application checks and 103 SDK checks passed, including the competing-worker test and REST and gRPC conformance. Cargo format and Clippy passed. |

All thirteen Compose configurations passed validation. PSScriptAnalyzer 1.24.0
reported zero findings in the thirteen changed PowerShell wrappers, and sixteen
changed shell scripts passed syntax checks. The public material, license,
documentation, asset, corpus, capacity preflight, and CI boundary checks passed.
Ruff lint and mypy passed for all four Python demos. Mypy followed the Matrix
SDK's source for the inventory check because the SDK lacks a `py.typed` marker.
An additional Ruff format check reported the same two invoice files on the
starting revision and the refreshed branch.

Earlier attempts recorded Docker CLI resource errors, package download failures,
an SDK skip-count mismatch, refusal of standalone Matrix introspection on the
inventory source, and a policy generator timeout under concurrent load. The
wrapper logs retain those failures and the subsequent runs. Supplemental
Windows-host unit probes also hit Linux-specific dependencies or container paths.
The Linux-container reports in the table are the qualification results.

The [1.3.0 upgrade record](server-1.3.0.md#local-validation) contains the
September 26 qualification. Dated walkthrough screenshots, cloud results and
stress measurements describe the versions recorded in those runs.
The table covers the original demos' PowerShell wrappers and headless
default workloads. Separate cloud-provider, full held-out and stress, POSIX
wrapper, native platform and ARM64 qualification remain outside those runs.
The newer demos record live CPU Lens qualification in their walkthroughs.
Time-slice evidence also records its
[Python and Rust validation](../demos/time-slice-evidence/python-rust.md#recorded-validation).
