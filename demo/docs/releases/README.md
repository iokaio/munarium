# Release compatibility

The root web stack and additional demos use the
[Munarium 1.6.0 release set](server-1.6.0.md).

| Stack | Default |
|---|---|
| Root web Compose and restore drill | Server 1.6.0. The web app uses the published Server .NET client 1.6.0. |
| Thirteen original additional demos | Server 1.6.0, the Maven Central Server client for Java, and pinned release-source clients for the other languages |
| Inventory replenishment | Server 1.6.0, Matrix 1.6.0 and the pinned Matrix Python client source |
| Lens semantic search | Server and CPU Lens 1.6.0 with published Python, .NET and Rust Server clients |
| Time-slice evidence | Server, Matrix and CPU Lens 1.6.0 with published .NET and Python clients, the published Rust Server client and the pinned Matrix Rust source |
| Web runtime and SDK | .NET 10 |
| PostgreSQL image | pgvector PostgreSQL 16 |
| Optional web Ollama baseline | 0.11.10, qwen3:1.7b and all-minilm:22m |

The root stack's `MUNARIUM_IMAGE` override applies to the web stack. Each
additional demo has its own Compose image and SDK pins.

Earlier release records cover [1.5.3](server-1.5.3.md), [1.5.2](server-1.5.2.md), the
[1.4.0 web integration](server-1.4.0.md), [1.3.0](server-1.3.0.md),
[1.2.1](server-1.2.1.md) and [1.2](server-1.2.md).

## Local 1.2.1 qualification

This section records the historical September 14 baseline. See
[1.3.0 validation](server-1.3.0.md#local-validation) for the September 26 baseline.
The results below use the routing fixture for that release.

Qualification uses isolated `*-sdk121-review` Compose projects, the default
synthetic profile, real Server 1.2.1 and controlled keyless provider fixtures on
Windows Docker Desktop with Linux/AMD64 containers. Each application runs its
supported `local.ps1 -Action test` wrapper, including application checks,
capability boundaries, recovery checks and official SDK conformance.

All thirteen wrappers passed on **2026-09-14**, including the inventory
source-outage and Server/Matrix restart checks. Retained reports are under
`artifacts/<demo>/test/<run-id>/`; orchestration logs are under the ignored
`artifacts/server-121-upgrade/` directory. These are local working-tree runs.

| Demo | Passing run ID |
|---|---|
| employee-policy-assistant | `51dcb33c26f64a10aa93246527c3eb48` |
| engineering-change-review | `edfd5f69b7dd41e4bd5fb0895ac480ce` |
| inventory-replenishment | `3c968a566051437dbb93f75c56be65d5` |
| invoice-exception | `6edfdbbc66b74b6fa696fd36b3c04847` |
| maintenance-terminal | `29cd61386ed2432f8fecee9d7023047c` |
| master-data-reconciliation | `8e3df84061a4410eafac7cdc717f2099` |
| meeting-commitments | `5b11bbf086004a3c99abac6b78ad50aa` |
| order-exception-triage | `14158bc1af924f51b14d239f3c3f14a3` |
| policy-change-digest | `bbf9acf92e724cb89dace9d181ed6a27` |
| quality-investigation | `76018c42d30e4d3082fc1e6ee64e2e75` |
| records-intake | `57ecb9404f684f82b5b9c2094cd8c559` |
| retrieval-evaluation | `558c1be54c3349fe95431dcb37a81138` |
| shift-handover | `698b8808985a4dd59e4010d0417c6f3a` |

Inventory also passed all **20 Matrix Python SDK checks**, including its live
service test. The .NET suites passed 84 SDK tests with two documented chronology
skips per app; Java passed 65 with one documented chronology skip per app.
Rust wrappers passed their complete pinned SDK suites with no skips; the
historical kernel-chronology coverage gap remains.

The Python harness runs the current SDK unit/conformance suites plus all nine
controlled routing checks from its historical `test_server_111.py`. The shared
[release routing fixture](../../tools/test_server_routing.py) verifies Server
1.2.1 and reuses the pinned SDK's transport fixture and test functions unchanged.
Only that historical module is replaced in collection; the upstream checkout
remains unchanged, and the newer complete-API tests remain enabled. The expected
Python result is **188 passed and four documented kernel-chronology skips**.
Unexpected skips, missing tests and failures reject qualification.
The first invoice SDK run reported nine fixture errors because the historical
suite asserted exactly Server 1.1.1. Its logs are retained; the corrected routing
harness passed all nine checks in the successful run above.

The web app passed locked restore, Release build with warnings as errors,
format verification, and all five controlled regression suites: readiness,
chat context, Ollama routing, workspace/browser behavior and public configuration.
The browser checks used the repository-pinned Chromium 153.0.8010.12 (revision
1243). These web suites use controlled backends; they do not constitute a new
hosted Server 1.2.1 deployment acceptance.

These controlled runs do not establish fresh cloud-model quality, held-out/stress
capacity, native desktop behavior, native Linux/macOS or ARM64 qualification.
Dated walkthrough results and screenshots retain their original versions.
These local runs made no hosted deployment or paid-provider calls. The separate
[recorded online acceptance](#recorded-121-online-acceptance) remains below.

## Reproduce the current web default

The [local quickstart](../guides/quickstart.md) starts the published Server digest and provisions TLS.

## Recorded 1.2.1 online acceptance

The online demo was upgraded on 2026-09-14 after a coordinated Azure database
backup and file-share snapshot. Exact REST/gRPC image checks, backend/web health
and thirteen free browser checks passed on 1.2.1, covering visitor/operator
admission, corpus pages, persona controls and responsive layouts. The web runtime
was built from merged demo source `e331bdc7fed129583d599f5d3b9db6e730873a2d`.
The existing paid-test stop remains in effect, so no fresh hosted-provider
streaming turn is claimed. The real-model container tests above are separate
from that remaining online check.

## Historical 1.2.0 web acceptance

The previous web default was `iokaio/munarium:1.2.0`, source
`d9face75f0766d93ce195f230f77d41f2ef7eec4`, index
`sha256:b1ef684bdb4d432dcb3cf750d5cd51938821232f2850496557f3fa95bc213d51`.

Server 1.2.0 was published on **2026-09-14**. The exact signed AMD64 and ARM64
manifests passed public-pull, real Ollama REST/gRPC, retrieval and restart
persistence checks. AMD64 ran natively; ARM64 ran under emulation. The
version-aware test harness is `2aee87b1c643063513c98a25c4e95476ffa8a152`.
Image audits, security scans and main-branch source CI passed. See the
[public release](https://github.com/iokaio/munarium/releases/tag/v1.2.0) for
child digests, signature verification and the exact scope of qualification.

The online web demo was upgraded to this backend on 2026-09-14. Deployment
checks confirmed the exact image on both REST and gRPC services and passed
web health checks. Thirteen browser checks passed for visitor/operator gates,
persona controls and responsive layouts. These were free UI checks; a fresh
hosted-provider streaming answer was not completed in this acceptance run.
The isolated real-model container tests above are separate from that remaining
online check. The later 1.2.1 deployment is recorded separately above.

The synthetic upgrade rehearsal preserved data/configuration from 1.1.1 to
1.2.0, then restored the pre-upgrade backup and successfully started 1.1.1.
An image-only rollback cannot open the new 0032/0033 migrations. This does
not certify recovery of an arbitrary operator's database.


The previous additional-demo baseline was Server 1.1.1, index
`sha256:e19bbe4c8cb0851771d04b509be64769bb07b46c8b490b80dceabb72faa4c64f`,
and SDK checkout `bb6e92a72a3944cff4d4bf0c1b470afcf3f4dfb3` (client packages 1.0.0).
Its [standalone deployment validation](server-1.1.1-standalone-validation.md), September 11
profile measurements and cloud results remain historical evidence.
