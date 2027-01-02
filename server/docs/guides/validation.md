# Local validation and JSON persistence qualification

Run these PowerShell 7 commands from `server/`:

```powershell
./test.ps1
./test.ps1 -Postgres -BlackBox -Platform -Cluster
./gates.ps1
py -m unittest discover -s tools -p test_validation.py
py -m unittest discover -s tools -p test_gate_catalog.py
py tools/check_gate_equivalence.py
./tools/test-json-features.ps1
./tools/test-json-features.ps1 -Postgres
./tools/test-datastore-permissions.ps1
```

Matrix's [local runner](https://github.com/iokaio/munarium/blob/main/matrix/README.md#testing) also uses this execution
and receipt contract. It defines its own selected requirements and environment
adapters; the receipt profile names Matrix explicitly. A selected environment
that is absent is `not_run` with `missing_environment`, while a configured
service failure remains failed. Optional measurement campaigns stay unselected
until their separate prerequisites and scope are declared.

Each of these entry scripts can be started from an open PowerShell prompt or
with `pwsh -File`. Several steps are closures that need the runner's functions
in the global scope, which only `-File` provides. Started from a prompt, an entry
script therefore reruns itself with `pwsh -NoProfile -File`, forwarding its
parameters, and exits with that run's code. `test_validation.py` runs a closure
step both ways and checks that every entry script performs this check.

`-All` selects every test tier. `-Enterprise` remains accepted as an alias for
`-Platform`; new examples use `-Platform`. The default profile clears the test
database URL for workspace tests and restores the caller's value afterward.
Database integration functions that return early without a URL are not evidence
of PostgreSQL coverage. The `ux13_` tests in `munarium-server` are reported as
ignored when they are built without the URL. The JSON qualification database tests use explicit
`--ignored` selection and require a URL rather than returning early.

The [release checks](../../tools/release_checks/README.md) start several Server processes on a disposable
PostgreSQL. They check updates from 1.6.0, real waiting times and a restore.

## Regenerate the Server API files

After changing a REST endpoint, a proto or a Server setting, run the first
command from `server/`. Use the second to check a checkout without writing
to it. Both work in PowerShell and a Linux shell.

```console
python tools/gate_catalog.py regenerate
python tools/gate_catalog.py regenerate --check
```

Use a Git checkout, Python 3.11 or later with the
[Python client development dependencies](../../../clients/python/pyproject.toml),
and the [Server Rust toolchain](../../rust-toolchain.toml). For the stub
generator alone, `python -m pip install grpcio-tools==1.83.1` supplies the
required Python package. Stage new Server source files so Git can list them.
The command reads working files, including unstaged edits to tracked inputs.
It builds in a temporary copy. An absolute `CARGO_TARGET_DIR` outside the
checkout can cache dependencies between runs.

The [inventory](../../tools/regenerate.py) lists all 51 tracked outputs.
Pass `--only NAME` to either command to run one row using the upstream files
already on disk. For example, `--only api` reads the existing OpenAPI document
and leaves both proto consumers to run. The command labels later steps that
depend on the selection and those that can run independently.

| Name | Input and generator | Files under the repository root |
|---|---|---|
| `openapi` | Server route annotations, schemas and `openapi.rs` via the Server's `openapi` command | `server/docs/api/openapi.json` |
| `api` | OpenAPI operations and version via [generate_server_api.py](../../../scripts/generate_server_api.py) | `server/proto/mmp/v1/server_api.proto`, `server/src/munarium-server/src/grpc_api_generated.rs`, `clients/server-api.json`, the blocking Rust client for `mmctl` and the Python, Rust, .NET and Java Server API methods |
| `models` | OpenAPI schemas via [generate_client_models.py](../../../scripts/generate_client_models.py) | `clients/python/src/munarium_client/models_generated.py`, `clients/rust/munarium-client/src/models_generated.rs`, `clients/dotnet/src/Ioka.Munarium.Client/Models.Generated.cs`, `clients/java/src/main/java/io/ioka/munarium/client/model/OpenApiModels.java` |
| `grpc` | The compiled descriptor and comments from all eleven Server protos via `gen-grpc-docs` | `server/docs/api/grpc-reference.md` |
| `python` | The same eleven protos via [gen_protos.py](../../../clients/python/scripts/gen_protos.py) | Three package markers and eleven sets of `*_pb2.py`, `*_pb2.pyi` and `*_pb2_grpc.py` under `clients/python/src/munarium_client/_proto/` |
| `settings` | The settings registry via the Server's `settings-reference` command | `server/docs/reference/settings.md` |

The `models` step runs offline with the standard library. It generates typed
views for object schemas, flattens `allOf` and exposes fields shared by every
`oneOf` variant as required only when all variants require them. Other variant
fields are optional. Enum labels stay open to new strings. These views do not
enforce variant exclusivity or supply request defaults. The client facades
keep their released types and request validation. The
[client guides](../../../clients/README.md#development) explain how each
client decodes new response labels.

The Server needs its generated Rust bridge and proto to compile. The temporary
build starts with those two files from `HEAD`, so a broken local output can
still be checked. The full chain replaces both before generating the reference
and Python stubs. Rust builds use `--locked`, including the vendored protoc.
The command verifies Cargo, rustc, the Python stub compiler and the Python
generator scripts before generation. Review the output inventory and update
the script's LF SHA-256 pin when changing a generator.

A version mismatch stops the run. A missing generator marks affected steps
`not checked` and returns a failure. Check mode still runs independent steps.
It lists each stale or missing path and exits nonzero for any difference
except CRLF versus LF. Write mode waits for all selected generators to succeed
before replacing changed files. Review the diff and run the existing drift
checks and `cargo test --locked -p munarium-server docs_coverage`.

Keep the REST route map, errors, gRPC parity notes and the developer guide's
Appendix F in sync by hand. The route index script suggests rows but does
not preserve the guide's curated chapter links. Rust, Java and .NET compile
their protobuf bindings at build time. Contract publication is separate.

Run `python tools/gate_catalog.py regenerate.regression` for the fast tests.
Both `gates.ps1` and the Server CI formatting step run the full
`tools.test_regenerate` module. The gate checks the generation command
without rewriting tracked outputs. After a clean comparison, `python -B tools/check_regeneration.py`
exercises real builds in disposable copies. It changes one byte in each
output, then checks the exact files affected by an endpoint, a proto field
and a setting in separate copies.

## Shared gates and CI inventory

[gate-catalog.json](../../tools/gate-catalog.json) defines stable portable step
IDs, argument arrays, working directories, prerequisites, features, dependencies,
required status and executor adapters. Local receipts register its commands
through [gate-catalog.ps1](../../tools/gate-catalog.ps1); independent CI steps
invoke [gate_catalog.py](../../tools/gate_catalog.py). Python uses its running
interpreter; PowerShell uses `py`. Neither constructs shell command strings.
The local gate profile now includes the Matrix publisher self-test, DiskANN
clippy/tests and all-features cargo-deny coverage that CI already required.

The local validation and compatibility runners and both Server CI PostgreSQL
services check readiness over TCP at `127.0.0.1` inside the container. The
temporary server used during initialization accepts socket connections
before the database is ready for TCP clients.

Database provisioning, database-scoped test environments, server ownership,
document comparisons, notices snapshots, and the embedded consumer remain explicit
platform adapters. Linux keeps its CI service and shell process orchestration;
local validation keeps disposable owned resources and receipts. The independent
embedded, cargo-deny action and Terraform jobs remain automatic and unchanged.
This is shared portable coverage, not a claim that local gates run Terraform or
that a Windows result qualifies the hosted Linux environment.

[gate-ci-baseline.json](../../tools/gate-ci-baseline.json) records the reviewed
pre-P16 revision, original migrated CI blocks and expected catalog semantics.
[check_gate_equivalence.py](../../tools/check_gate_equivalence.py) checks exact
catalog identities, feature arguments, dependency closure, required status and
boundary rules. It substitutes the reviewed catalog calls and hashes the rest
of the workflow, preserving triggers, paths, permissions, runner assignments,
services, independent jobs and their commands. New runner/checker self-tests are
explicit additions. It also requires byte-identical root agent guidance.

`boundaries.crates` also reads the crate table in
[architecture.md](../concepts/architecture.md#3-rust-workspace) and compares every
row with `cargo metadata --locked --all-features`, which covers every feature and
target. A crate without a row, a stale name, an unlisted workspace dependency and a
forbidden direct or indirect dependency each fail. To add a workspace dependency,
change the table in the same commit. The catalog tests check the committed table
against dependency graphs with one forbidden edge added.

The monorepo baseline replaces push and pull-request path filters (including the
Python platform paths) with manual dispatch and a call from the
[full rehearsal](../../../docs/monorepo.md#build-and-test-ci). The caller can
forward the two existing optional Docker Hub pull credentials. All five jobs,
their permissions, services, prerequisites, commands and catalog entries are unchanged.

The Stage 1 baseline update included the separate `platform-authority` job and
the Python live-test/dependency path triggers. The job provisions an isolated
PostgreSQL service, runs memory and PostgreSQL authority tests (explicitly selecting
the ignored database tests), exercises Server authority handlers, and runs real
mTLS REST/gRPC tests against the built binary. Existing catalog commands and
other jobs are unchanged. Negative controls reject removing the new triggers,
disabling the job, or skipping its authority and live-transport tests.

The November 2026 additions (maintainer decision 13, 20 November 2026) add two
catalog requirements. `compat.regression` runs the local compatibility harness's
stdlib unit tests (`tools/compat/test_compat.py`) as its own `lint-test` step and in
`gates.ps1`; the Docker-based replay stays local. `contract.matrix` gains
`tools/matrix_pin.py --check` after `tools/check_matrix_contract.py`. CI keeps the
audited Matrix checkout for the first command and adds a second checkout at the
publisher revision named in `munarium-core/src/matrix_pin.rs`, selected through
`MUNARIUM_MATRIX_PIN_ROOT`. The historical source record is unchanged and every
existing command remains; the baseline adds the new catalog entries, a step record
with no pre-P16 block for the compat step and the audited orchestration hash.
Regression controls require the pinned ref to equal the tracked pin. They reject
removing, reordering or weakening either Matrix command, removing or retargeting the
compat tests, disabling or moving the pinned checkout, and advancing the audited
ref. A fixture shows that `--check` refuses a clean checkout at another revision.

S-08 advances only the consumer publisher checkout and adds
`tools/check_matrix_management.py` to `contract.matrix` after both
existing publisher checks. The new check reads the pinned Matrix OpenAPI
and checks the management client’s methods, journal filter parameters,
response content, DTO fields, JSON types and nullability. A schema can
advertise a non-null value for an optional DTO field. Explicit null fails
for a non-optional field. The catalog tests reject removing the check and
reject missing operations or fields, type mismatches and unexpected nulls.
The OpenAPI check establishes the published shape. TLS stubs and live tests
supply transport, authorization and behavior evidence. The final S-08 pin
uses Matrix's merged journals and response schemas from #32 and #33.
The pinned checkout ref is the only additional change to workflow orchestration.

The S-10 integration pin advances to [Matrix M-04e](https://github.com/iokaio/munarium-matrix/commit/853b11af93e75d3a6a718ac35e8acaa82e17327e) for the nullable `kind` field in `GET /v1/reports/drift`.
The audited extraction checkout and all gate commands retain their existing
coverage. The catalog regression accepts a nullable string for drift asset
kind and rejects a missing field or an incompatible type.

The integration pin then advances to [Matrix M-04d](https://github.com/iokaio/munarium-matrix/commit/8034d4d8882e298d723802c6f30237a3aa35b0e6),
which includes M-04e. The effective configuration response reports file
readability at startup using the existing presence values. The pinned
checkout revision is the only workflow change.

The [M-04f integration candidate](https://github.com/iokaio/munarium-matrix/commit/07b91ec104bb41898b67e504b332142452c57bf1)
provides conditional management writes for S-11 and S-12, including
management responses with the acting principal and the query-document job
response schema. The CI checkout uses the same candidate revision as the
generated pin. Move both to the merged Matrix commit before merging the
Server integration PR into main.

The [Matrix 1.6 review fixes](https://github.com/iokaio/munarium-matrix/commit/f85457dc4a6513e83fb767a5603f666ad32e7dd3)
publish the asset-apply decision-reason header. The CI checkout advances to
the same revision as the generated pin, with the existing contract checks
intact. Q-01 reads the generated pin from the Server commit it builds.

S-21 moves the publisher pin and CI checkout to the [Matrix 1.6.0 squash merge](https://github.com/iokaio/munarium-matrix/commit/41b9aa9359cb270cfdfd8e86dd29ff7cb3b963ba).
Its Git tree is identical to the reviewed Matrix integration publisher.

The [merged Matrix Q-01 DNS follow-up](https://github.com/iokaio/munarium-matrix/commit/3cd27aee64954b9b799a0664513cde3c0f0ff1ef)
tests verified-TLS issuer discovery and keys with both address families.
The generated Server pin and CI checkout select the merged revision.

The default Server build includes `code-mode`. In `lint-test`, the workspace
tests exercise that build. The next step runs three required commands.
`inventory.code-mode` compares the library test lists for the default build
and explicit `--features code-mode`. It also checks that both the enabled and
disabled builds have tests unique to them, that none of those tests is
ignored and that `MUNARIUM_TEST_DATABASE_URL` is set.
`tests.code-mode` runs the explicit library suite. `tests.without-code-mode`
runs `cargo test --locked -p munarium-server --no-default-features`, including
the binary and integration tests. `clippy.without-code-mode` checks all Server
targets both without defaults and with only `vector-diskann`. The local
`gates.ps1` uses the same commands and its own PostgreSQL instance.

The new job `compute` covers the worker workspace `server/compute`: format,
Clippy, and the tests with the embedded engine and with the stand-in for process
failures. It also runs the private protocol tests, which need the feature
`test-worker`, and checks the worker's third-party notices. It builds the AMD64
image and runs `compute/worker/tests/image.sh` on it under the limits of the
Helm chart, with two tables of the largest size at once. It has read access to
the contents, no secret and no service. Its image pulls are anonymous: the Rust
image and the Dockerfile syntax come from `mirror.gcr.io`, and the base image
comes from `gcr.io`. Cargo succeeds even when it runs no tests. The stand-in
log must show all eleven named tests in `worker/tests/queue.rs` and
`thousand_runs` passing. The embedded run must show `two_full_tables` passing.
The protocol run must show `service::cancel_releases_slot` passing.
`cargo-deny` checks the worker's own lock file with
the rules of `server/deny.toml`. Negative controls reject removing or weakening
each part. ARM64 coverage needs a separate runner.

For the two worker suites, Cargo uses `sudo -n systemd-run` to start each
test program as the runner user in its own cgroup with 4 GiB and two CPUs.
This keeps the compiler and CI runner out of the worker's capacity reading.
Tests run one at a time within a program. Each test still runs its concurrent
clients and workers together. In `full_large_table` the client builds its
256 MiB upload buffer after admission and releases it after sending. This
keeps the worker's 1,600 MiB budget and the full table size.

For [large tables](../ops/code-mode.md#large-tables) the job `compute` also runs
30 of the 31 large engine cases, one table of the largest size through the worker
and through its image, and `docker compose config` with
`docker-compose.code-mode-large.yml`. The cases run one at a time, each in a child
of at most 1 GiB. On 1 January 2027 they took 108 seconds in a container with four
processors of a Threadripper PRO 5975WX. Together with the other engine and worker
tests they stayed below 2.5 GiB. A hosted runner for a public repository has four
processors and 16 GB, and the job may take 60 minutes. The job had not yet run on
a hosted runner at that time.

Known gap: the large case `full reads` is not in CI. It must reach the work limit
before the time limit of 30 seconds, and it took 21.8 seconds on the processor
named above. A hosted runner may be slower, so the case could fail there without a
fault in the engine. Run all 31 cases by hand on Linux with at least one free
processor when the engine, its limits or Wasmtime change:

```sh
cd server/compute
cargo test --locked --release -p engine --test trial -- large
```

On Linux, run the parts of the `compute` job with the commands in the
[workflow](../../../.github/workflows/server-ci.yml). The image check needs Docker.

The October 2026 registry audit adds authenticated Docker Hub pulls with a public
mirror fallback for the two Server CI services, client conformance and the
independent `cargo-deny` action. To opt in, set repository Actions secrets
`DOCKERHUB_USERNAME` and `DOCKERHUB_TOKEN` (a token with public-repository read
permission), then set the Actions variable `DOCKERHUB_AUTHENTICATED_PULLS=true`.
Service credentials are supplied before the PostgreSQL pull. The scanner logs
in using password stdin before its local action build, then logs out in an
always-running cleanup step. No credential is embedded in a command argument.
Missing/invalid credentials on an opted-in trusted run fail rather than silently
hiding a broken configuration.

Fork PRs, Dependabot and repositories without the opt-in variable use
`mirror.gcr.io` with an empty credentials mapping. These paths do not require
repository secrets. The same trust condition selects both registry and
credentials, so Docker Hub secrets are never sent to the mirror.
The entire mapping is conditional: GitHub rejects empty username/password
values before starting a job. Authenticated values are JSON-escaped before
constructing the mapping; the public branch supplies `{}` with neither key.
The registry regression controls reject the former empty-value shape in all
three services. Hosted runs are still required to validate runner evaluation.
The pgvector PostgreSQL 16 index remains pinned to the same digest
`sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b`;
its manifest identity and a local pull/start were verified. The independent
`cargo-deny` job checks out its original action commit, asserts the original
Dockerfile base, and changes only that base's registry prefix when using the
mirror. The Rust base digest, action entrypoint, scanner version and all-features
arguments remain unchanged. The local-action build occurs after this check,
avoiding the remote Docker action's pre-step anonymous Docker Hub pull.
All triggers, path filters, permissions, service health checks, test commands,
feature flags and independent jobs are retained. The catalog and baseline's
historical source record are unchanged; only the audited orchestration hash
changes. Regression controls reject removing the mirror or digest pin and
require all three services to retain the reviewed image. They also reject
weakening the action pin, base assertion, mirror, trust conditions, credential
handling, logout or actual scanner invocation. Hosted trusted runs verify real
authentication; the no-secret/fork conditions have static regression coverage.

The [Google cache](https://docs.cloud.google.com/artifact-registry/docs/pull-cached-dockerhub-images)
can evict an image. A missing pinned image must fail CI and requires an audited
source update; do not substitute a floating tag or skip database coverage.
Local runners continue to accept the existing Docker Hub image at that digest.

The baseline is review evidence, never a second execution source. Intentional
future coverage changes must update it after reviewing old/new commands and
prerequisites; do not regenerate it merely to clear a failure. Its exact text
comparison deliberately requires review even for an unrelated workflow comment.
It cannot prove semantic equivalence of arbitrary programs. The original blocks,
boundary controls and actual command runs supply that evidence. Original Matrix
paths ran from root; their catalog paths run from `server/` and resolve to the
same publisher and vendored directory. The publisher's `--check` rejects a
missing directory, retaining the original prerequisite check.

Boundary commands reject nonzero `cargo tree`, empty/malformed output and missing
requested roots. Retrieval and migration checks recurse over their source trees
and reject missing trees. Fixtures cover every crate rule, nested retrieval
imports, destructive DDL, resolution failure and valid controls. The migration
check rejects `DROP TABLE`, `DROP COLUMN` and any other `ALTER TABLE ... DROP`.
The one exception is `DROP CONSTRAINT` in a migration that also adds a constraint
to the same table, because PostgreSQL widens a CHECK constraint only by dropping
and re-adding it. A dropped constraint without a replacement on that table is
still rejected. The check remains a lexical rule, not a SQL parser or proof of
additive schema semantics; it does not verify that the replacement constraint is
wider. A dependency scan checks the selected normal graph, not every possible
feature/platform combination. Semantic answer verification and human review
remain separate obligations.

## Outcomes and receipts

Each selected required step has a stable ID, prerequisite resolution, timestamps,
commands and one outcome: `passed`, `failed`, or `not_run`, with a reason code.
Unselected tiers appear in `not_requested`. Failures take precedence:

| Exit | Meaning |
|---|---|
| 0 | Every selected requirement passed and source identity stayed unchanged |
| 1 | A check, configured prerequisite, runner or cleanup failed |
| 3 | No failure, but required coverage was unavailable/incomplete or source changed |

For example, a missing executable or preloaded PostgreSQL image produces
`not_run`; an available Docker command that cannot reach its configured daemon
fails. A native nonzero exit is retained in its command record (including native
interruption codes). Missing `cargo-deny` makes the `gates` profile incomplete.
Later successful parsing cannot erase a preceding command failure. Independent
checks continue; dependent checks record `dependency_not_passed`.

Receipts default to a unique `scratch/validation/<run-id>/receipt.json`.
`-ReceiptPath` chooses another new path; an existing receipt is never overwritten
by a different run. Schema version 1 records the run/profile, required steps,
tool executable hashes, PowerShell version, source commit and pre/post SHA-256
input manifests, duration, resource ownership, outcome and completion marker.
The input manifest includes tracked repository files and explicitly named new
runner/test inputs. It does not discover arbitrary untracked files or read ignored
secrets. Receipts and build outputs are excluded. These hashes identify the
checkout inputs, not a hermetic build: downloaded dependencies, toolchain state
and external execution environments need separate qualification.
The notices checker runs against a temporary copy of these declared Server
inputs, then deletes that copy. Its recursive workspace discovery cannot include
unrelated ignored scratch checkouts.

An initial incomplete receipt is atomically replaced after step updates. The
terminal marker follows execution, cleanup and the final source hash. Forced
termination may leave only the incomplete receipt. A completed receipt may still
record failed or unavailable requirements; completion is not success.

Consumers must supply expected identity, not trust the newest file in a folder:

```powershell
py tools/check_validation_receipt.py <receipt-path> --run-id <expected-run-id> `
  --profile <expected-profile> --source-sha256 <expected-input-manifest-sha256> `
  --required-step <first-expected-step> --required-step <next-expected-step>
```

The checker rejects incomplete/stale identities, changed source, duplicate or
missing steps, inconsistent passes and exit summaries. Waiver references are
separate metadata and cannot change actual outcomes. Command arguments redact
database credentials and tokens. Raw command output remains in ignored local
logs; those logs are not sanitized publication evidence. Review/redact an export
separately before sharing it. Invalid command-line binding or initialization
fails with exit 1 and may have no usable receipt.

## Resource ownership

The database tiers create a uniquely named container from the pinned pgvector
image used by CI, with an ephemeral loopback port and disposable anonymous
storage. Preload that image before selecting database coverage:

```powershell
docker pull pgvector/pgvector:pg16@sha256:ccc6e83d6e35e931dc7c5def2022729d5a6c370318d099181995567ff1fb4d6b
```

The runner never recreates a developer database or uses the developer Compose
project. Live servers bind fresh loopback ports and use test-only configuration.
Cleanup stops recorded child handles and removes only the created container ID
and its anonymous storage. There is no executable-name/port reaping. A forced
kill can bypass cleanup: the incomplete receipt retains acquired resource IDs
for inspection, not permission to stop matching unrelated resources. Caller
environment values and working directory are restored during normal unwinding.

## Console browser tier

Run the [console browser tier](../../ui-smoke/README.md) on Docker Desktop to
exercise proxy sign-in and capture the rendered pages at desktop and phone
widths. The tier uses Server, Matrix and the Lens reference backend with a
generated CA. See the [screenshot index](../design/server-ui-1.6/screenshots/README.md)
for the pages, action reviews and transport notices covered by the full run.

## Console page harness

The console page harness renders every console page in each state it can
be in and applies one set of rules to every rendering. It is a unit test
of the Server library, so `./test.ps1` and the default Cargo test run
include it, and it needs no database, network or Docker. Run it alone
from `server/`:

```powershell
cargo test -p munarium-server --lib page_harness
cargo test -p munarium-server --lib test_support
```

Each case in the table in
[`page_harness.rs`](../../src/munarium-server/src/dashboard/page_harness.rs)
names a console path, the role it is viewed with (`mgmt`, `view` or
signed out), Server's listener transport, and the Matrix and inference
stubs it runs against, each with a transport and a condition. The harness
starts the router on the memory store, starts the stubs on loopback, and
checks every rendering for:

- the case's status code;
- the structural checks the console already applies: no `<script>`, no
  inline handler, labelled inputs, a CSRF token in every POST form, one
  `h1`, and keyboard order;
- a stylesheet rule for every class;
- exactly the expected `data-state` markers, each one of `ok`, `empty`,
  `not-configured`, `not-supported`, `unreachable`, `refused`, `error`,
  `stale-sign-in` or `not-yet-available`;
- no secret marker: every token and secret the harness configures
  contains `s18secretmarker`;
- a `data-label` on every cell of a table with more than four columns;
- a served route behind every same-origin link;
- no action form on a `view` rendering;
- the plaintext banner, marked `data-banner="plaintext"`, exactly when
  the listener is plaintext.

A page in the console navigation without a case fails the coverage test.
A page unit adds one case per state its page can show and a `view` case.

The stubs live in
[`server/src/munarium-server/src/test_support/`](../../src/munarium-server/src/test_support/). Their certificates are generated
for each run: a trusted CA, a second CA the client does not trust, and
leaves that are valid, wrongly named, expired or not yet valid. A stub can
also speak plain HTTP behind an `https://` URL, or plain HTTP at an
`http://` URL. Each stub records the connections it accepted and the
requests that reached it, so a test can show that a refused handshake
delivered no request and no token. The stubs' own tests prove that each
transport fails with the reason the console must show for it.

Some rules depend on other 1.6.0 work and are held by explicit, temporary
entries in the table:

- A page not yet built on the shared state renderers expects no state
  marker. Its unit changes the case when it adopts them.
- A page whose wide tables predate the `data-label` helper carries a
  waiver naming the unit that removes it. A waiver that is no longer
  needed is itself a failure, so it cannot outlive its reason.
- Server's listener transport cannot yet be configured in the harness. A
  case with a plaintext listener fails rather than run as TLS, until the
  listener setting reaches the application state.

The harness reads rendered HTML. Layout, contrast and real browser
behaviour are checked by the browser tier, not here.

## Linux filesystem qualification

The separate `datastore-linux-permissions` profile exercises the
[restricted filesystem fixture](datastore.md#linux-artifact-and-scratch-permissions)
using Docker, with no database or provider. Its receipt records build and each
serving case separately. Windows AppContainer is not requested by this profile.

## JSON feature matrix

`test-json-features.ps1` resolves default and `json-arbitrary-precision` graphs
separately, records `cargo tree -e features -i serde_json`, and checks that only
the second enables `serde_json/arbitrary_precision`. It runs DTO/native gRPC byte
envelopes, evidence discriminators, real datastore build/seal/reopen tests and
both directions of artifact exchange in separate Cargo test processes. With
`-Postgres`, it also runs validated ledger writes, version/evidence JSONB reads,
runbook result writers/readers, and session turns read through a new state/pool.
The same switch adds a separate `json.arbitrary.compute` step to the receipt.
It runs the Server library tests matching `compute` with `code-mode` and
`json-arbitrary-precision`. The step fails if no tests pass, any are ignored,
or the test of quoted replies and literal keys on both MCP revisions does
not report success.
The authoring suite also runs in each configuration: JSON numeric values must
become YAML numbers when generating shapes and runbooks.
No paid model or remote service is needed.

The fixtures use independent expected values, including literal
`$serde_json::private::Number` keys alone, nested and with ordinary keys, plus
literal `$serde_json::private::RawValue` keys; signed
and unsigned integer limits; arrays, null, Unicode, a 16 KiB string and 24 levels
of nesting. Null in an `Option<Value>` request field retains the existing absence
semantics. JSONB comparisons are semantic, not object-key-order comparisons.
Decimals in arbitrary JSON follow the existing default binary64 precision;
the fixtures use exactly representable fractions. Exact high-precision decimals
are strings. Datastore parameters accept only the existing typed scalars, and
canonicalization rejects fractions and integers outside signed 64-bit range.
String chunk metadata, citation identity and canonical parameter bytes must
survive across configurations; arbitrary JSON is not a manifest requirement.

**Qualification resolution (2026-09-23):** the initial tests reproduced two
failures with locked `serde_json` 1.0.151 and `arbitrary_precision`: a literal
`{"$serde_json::private::Number":"123"}` became the number `123`, and runbook
JSONB containing a nonnumeric value under that key failed to decode.

The shared `LiteralValue` adapter now decodes JSON
containers from raw tokens before constructing `Value`. Object keys stay keys,
including nested marker-like keys. It applies to DTO `Value` fields and the
ledger metadata/evidence, runbook result, and session JSONB readers. The adapter
retains scalar decoding for each serde_json configuration, bounds nesting at
128 levels, and rejects malformed input. It is for JSON boundaries, not a
general YAML or binary-format deserializer. Scalar precision beyond the declared
default policy is not an additional API guarantee. The adapter exists twice:
`munarium_api_types::json` for the wire types and `munarium_core::json` for the
stores, because the published wire crate and the kernel may not depend on each
other. A `munarium-api-conv` test requires the same source text in both.

Both feature configurations pass the qualification, including literal pre-fix
JSONB fixtures inserted independently of the adapter, read after reopening, and
decoded through response DTOs. Artifact exchange passes in both directions.
No stored values, migrations or artifact hashes change; writes remain ordinary
JSON. The wire DTO crate explicitly enables `raw_value` for this decoder; the
production default still does not enable `arbitrary_precision`.

The all-features workspace run also exposed JSON numbers leaking as marker
objects into generated YAML. Authoring now translates JSON text into YAML's
own value tree before emission. Existing materialization assertions and an
independent scalar/literal-key control cover this boundary in both graphs.

The `json-arbitrary-precision` features remain qualification-only. These checks
qualify the named paths, not every use of `serde_json::Value` in dependencies or
provider integrations. Direct `Value` decoding outside the adapter still has
the upstream marker ambiguity; a successful compile alone is insufficient.

The session fixture exercises the no-completion writer/read path. Typed evidence
blocks have discriminator and precision controls; that does not qualify every
provider-generated answer or hierarchy workflow. The native gRPC fixture checks
the actual protobuf byte envelope and DTO decode, not a network listener. The
broader conformance tiers remain separate requirements. The shared catalog
preserves the CI inventory; local receipts still establish only their selected
profile and environment, not hosted CI or infrastructure qualification.
