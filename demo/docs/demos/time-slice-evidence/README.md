<!-- SPDX-License-Identifier: Apache-2.0 -->
# Time-slice evidence

## Business case

Juniper Workshop needs to explain how many ceramics came through each station
at the end of a month. A supervisor can search the dated figures alongside
current handling and dispatch policies, then follow each section's citation
to the rows that produced it. A later correction cannot silently rewrite a
published month.

## Run locally

Install Python 3.12, the .NET 10 SDK and Docker Compose with a local Linux
container engine. Run from the repository root with a fresh project name.
The test builds and tests the .NET app, starts the stack, runs the business
workflow, and compares stdout to the [shared contract](../../../src/time-slice-evidence/CONTRACT.md).
The [Python and Rust runners](python-rust.md) exercise the same folder sync and
source retirement workflow.

```powershell
./src/time-slice-evidence/local.ps1 -Action test -Project demo-c-workshop -BasePort 18300
./src/time-slice-evidence/local.ps1 -Action clean -Project demo-c-workshop
```

```sh
sh src/time-slice-evidence/local.sh test demo-c-workshop-posix 18300
sh src/time-slice-evidence/local.sh clean demo-c-workshop-posix
```

Use `up` to start only the seven services and `down` to remove the containers
while retaining PostgreSQL state. DynamoDB Local runs in memory. Use `clean`
to remove the project's PostgreSQL volumes too. Choose a fresh project for
another test. Credentials and the mutable folder are retained in the ignored
project directory under `.local/time-slice-evidence/`. The test saves stdout
under `artifacts/time-slice-evidence/<project>/dotnet.txt`.

## What the test establishes

- Matrix sees two original policies, a changed handling policy, a new dispatch
  policy and a deleted file. Apply and acknowledge the deletion explicitly.
- PostgreSQL yields two dated documents. Each contains independently sealed
  station and order sections. An order that predates its station's commissioning
  exercises the station's date bound independently of the order's date.
  DynamoDB Local yields two dated documents from a reviewed PartiQL contract.
- An undeclared history and an unbounded join both return
  `query_document_history_required`. A backdated event changes the proposed
  September result and the rerun returns `query_document_slice_changed`.
- Server retrieves all four slice documents with local hash and Lens CPU
  search. The app checks source paths and hashes, resolves all six sealed
  sections and verifies the effective execution stages for Lens search.

A section is a separate read, even when two sections use the same date. The
date binds the reviewed statement and the evidence identifies the captured
result. There is no shared transaction across the sections or the two sources.
The .NET app uses the published `Ioka.Munarium.Client` and
`Ioka.Munarium.Matrix.Client` packages, both pinned to 1.6.0. It uses Server
REST to check the retirement status and to call evidence and semantic-build
operations outside the Server package's named API.

To inspect Matrix, export and trust the project's CA, then open the **Matrix**
group at <https://localhost:18300/admin>. Use the Server management token from
the project's ignored environment file to sign in. The runners use Matrix's
internal HTTPS endpoint on the Compose network. [Browser CA setup](../../guides/quickstart.md#trust-the-local-ca)

Model weights and inference are local to the CPU Lens container. Cosmos
emulator qualification is optional and has not run for this demo. The workflow
uses the single fictional fixture in the contract.

## Pinned stack

| Component | Version | Image index SHA-256 |
| --- | --- | --- |
| Munarium Server | 1.6.0 | `bf502a33eef289dc4bb8e53ceee0d748f25891d13c868a3afd60ad87f1565e36` |
| Munarium Matrix | 1.6.0 | `6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907` |
| Munarium Lens CPU | 1.6.0 | `05e14e421fd445adda773f3610aad97b27322aa4e2c34d5b49489f90eabd7990` |
| pgvector PostgreSQL | 16 | `ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b` |
| DynamoDB Local | 3.1.0 | `7ef4a2c45b58c2901e70a4f28e0953a422c2c631baaaf5e2c15e0805740c7752` |
| .NET SDK for the app image | 10.0 | `4ea6fe75dd36706bb6d8c3c293d4c4315840f5d76ea28ac97def77e3ec487fa5` |

## Recorded validation

This run used the original work-order fixture.

On 2026-12-06, `local.ps1 -Action test -Project demo-c-final -BasePort 18350`
passed on Windows Docker Desktop with Linux/AMD64 containers, Docker Engine
29.8.0 and .NET SDK 10.0.404. The Release build completed with zero warnings
and errors. Both .NET tests passed. The application matched all ten contract
lines in `artifacts/time-slice-evidence/demo-c-final/dotnet.txt`.

The run used the pinned Server, Matrix, PostgreSQL and DynamoDB Local services
and real Lens CPU inference. Lens enrolled 22 semantic vectors and reported
12 serving operations with no missing usage. All six section citations
resolved to the expected hashes and rows through both retrieval paths.

Earlier attempts exposed a Matrix listener startup race, the Server SDK's
exception for the retired source's HTTP 410, and Lens excerpt coverage and
reranking timeouts. The passing run included the readiness wait, explicit
retirement status check and version-checked Lens citations with a smaller
rerank batch. An earlier .NET restore exhausted host memory and a duplicate
format invocation stalled. The Release build subsequently passed with one
MSBuild node and formatting ran as a separate gate.

Both .NET projects passed `dotnet format --verify-no-changes` and the build
servers shut down. The public, license and documentation checks, preflight
unit tests, CI boundary checks and PSScriptAnalyzer 1.24.0 passed. Shell syntax
checks passed for both PostgreSQL init scripts and the POSIX wrapper. Git
Bash also completed the wrapper's `down` action.

The recorded .NET walkthrough ran the host-built application against the
Compose stack. The final Compose project was cleaned.

The full POSIX test action, Cosmos, CUDA and ARM64 runtime qualification were
outside this run.
