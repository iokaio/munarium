# APIs, clients and common tasks

Part of the [agent documentation](README.md). Describes the Matrix 1.6.0 checkout.

## Entry points

| Surface | Where | Served by role | Authoritative reference |
|---|---|---|---|
| REST | `https://<host>:8180/v1/...` | by route, see below | [REST reference](../api/rest.md), [openapi.json](../api/openapi.json), live at `GET /openapi.json` and `GET /docs` |
| gRPC | `<host>:50151`, service `matrix.v1.MatrixQuery`: `Execute`, plus `RunQueryDocument` and `ListQueryDocumentSlices` | `Execute`: `query`, `all`. Query-document control: `control`, `all` | [gRPC reference](../api/grpc.md), [`matrix.proto`](../../proto/matrix/v1/matrix.proto) |
| MCP | `POST https://<host>:8180/mcp`, JSON-RPC 2.0 | `query`, `all` | [MCP reference](../api/mcp.md) |
| Ops | `http://<host>:9190/healthz`, `/readyz`, `/metrics` | every role | [REST reference](../api/rest.md) |

All take `authorization: Bearer <token>` except the meta routes. Errors use
`application/problem+json`; a typed refusal travels in the body.

## REST routes

| Group | Routes | Role |
|---|---|---|
| Meta | `GET /healthz`, `GET /readyz`, `GET /version`, `GET /openapi.json`, `GET /docs` | every role |
| Registry | `POST /v1/assets`, `POST /v1/assets/validate`, `GET` and `POST /v1/{datasources,contracts,metricviews,dataviews,mappings,query-documents}`, `GET /v1/{kind}/{name}` | `control` |
| Sources | `POST /v1/datasources/{name}/probe`, `/introspect`, `/sync`, `/planner/ask` | `control` |
| Document sources | `GET` and `POST /v1/document-sources`, `GET /v1/document-sources/{name}`, `POST .../sync`, `GET .../status`, `GET .../skips` (1.5.2), `POST .../reset-pass`, `GET /v1/document-denials`, `POST /v1/document-denials/{id}/acknowledge` | `control` |
| Query documents (1.5.2) | `POST /v1/query-documents/{name}/runs` with `{"slice":"YYYY-MM-DD"}`, `GET /v1/query-documents/{name}/slices` | `control`; the sync worker runs the queued job |
| Execution | `POST /v1/{contracts,metricviews,dataviews}/{name}/execute`, `POST .../verify` | `query` |
| Reconciliation | `POST /v1/mappings/{name}/run`, `GET .../promotion`, `GET .../gate-history`, `POST .../promote`, `/demote`, `/rollback` | `control` |
| Audit | `GET /v1/journal` (`mgmt` token) | see the REST reference |

Role `all` serves every group. Things to know:

- **Apply is idempotent** by `name@version`. Identical bytes answer `unchanged`.
- **Verify answers 200 even when questions fail.** Inspect `failed` in the body.
- **A refusal is an answer.** Switch on `class`; treat an unknown `code` as its
  class. See [errors.md](../errors.md).
- **Execute needs a Server peer** to seal evidence. Without
  `MUNARIUM_MATRIX_SERVER_URL`, an execute is refused.
- **A queued job is not a result.** A query-document run and a document sync
  answer with a job id. Poll the slice status until `published` is true, or the
  item status, and handle a typed refusal.
- **A multi-class mode A sync is refused** with `sync_destination_not_isolated`.
  `POST /v1/datasources/{name}/sync` serves a single-class source.

The execute body is a `QueryIntent`. The schema is
[`contract/query-intent.schema.json`](../../contract/query-intent.schema.json)
and a complete example is
[`contract/examples/query-intent.structured.json`](../../contract/examples/query-intent.structured.json).
The answer is an `EvidenceBlock`
([schema](../../contract/evidence-block.schema.json)) carrying an `evidence_id`.

## MCP

Tools are generated from the tenant's applied assets and are named
`<kind>.<asset name>`, for example `contract.open-pipeline-by-region`. There is
no tool that accepts SQL.

```sh
curl -sS https://localhost:8180/mcp \
  -H 'authorization: Bearer <rw-token>' \
  -H 'content-type: application/json' \
  -d '{"jsonrpc":"2.0","id":1,"method":"tools/list"}'
```

Methods: `initialize`, `ping`, `tools/list`, `tools/call`. A refusal comes back
as a tool error (`isError: true`) naming the class and code. Source:
[MCP reference](../api/mcp.md).

## gRPC

`MatrixQuery.Execute(ExecuteRequest)` returns a stream of progress events and
then exactly one terminal `EvidenceBlock` or `Refusal`. A refusal ends the call
with status OK. It is a service-to-service call that Munarium Server makes; the
published clients do not expose it.

1.5.2 adds two control operations to the same service. `RunQueryDocument` takes
a `name` and a `slice` (`YYYY-MM-DD`) and returns a queued `job_id` or a typed
refusal; it needs a write token. `ListQueryDocumentSlices` takes a `name` and
returns each declared slice's latest job state, refusal, path and publication
flag. Both call the same control operations as REST. Their messages are Matrix
API types and do not change the wire contract shared with the Server.
Source: [gRPC reference](../api/grpc.md).

## `mxctl`

The CLI is in the image at `/mxctl` and is built from
`src/munarium-matrix-cli`. It reads `MUNARIUM_MATRIX_URL` and
`MUNARIUM_MATRIX_TOKEN`. Starting in 1.6.0, the CLI defaults to
`https://localhost:8180` and reads additional PEM trust anchors from
`MUNARIUM_MATRIX_CA_BUNDLE_FILE`. Set an explicit HTTP URL for a plaintext
listener. See the [operator runbooks](../ops/runbooks.md#connect-to-matrix).

| Command | Does |
|---|---|
| `mxctl version` | Reads `GET /version`. |
| `mxctl validate -f <file>` | Validates an asset locally; no service needed. Exit 3 on findings. |
| `mxctl apply -f <file> [--request-id <id>]` | Validates, then applies through the API. Needs an `rw` token. |
| `mxctl validate -f <file> --remote` | Runs the same validators on Matrix. |
| `mxctl export -f <file>` | Prints a SHA-256 manifest entry for the local YAML. |
| `mxctl probe <source>` | Checks source reachability. Exit 1 if unreachable. |
| `mxctl introspect <source> [--draft]` | Prints visible schema as JSON or the seeded contract as YAML. |
| `mxctl ready`, `mxctl whoami` | Read readiness and the caller's identity. |
| `mxctl queues`, `mxctl jobs`, `mxctl config`, `mxctl reports` | Read management data as JSON. |
| `mxctl list <kind> [--all]` | Lists `datasources`, `contracts`, `metricviews`, `dataviews`, `mappings`, `document-sources` or `query-documents`. |
| `mxctl info <kind> <name>` | Prints the stored asset YAML. |
| `mxctl verify <contract>` | Runs the contract's verified questions. Exit 3 if any fail. |
| `mxctl verify-view <view> [--kind <metricviews\|dataviews>]` | Verifies a view. Supply its kind to select it explicitly. |
| `mxctl sync <source>` | Queues a mode A sync. |
| `mxctl reconcile <mapping>` | Queues a mode C pass. |
| `mxctl sync-documents <name>` | Queues a document sync. |
| `mxctl query-documents run <name> --slice <YYYY-MM-DD>` | Queues one query-document slice (1.5.2). |
| `mxctl query-documents slices <name>` | Lists each slice's status and whether it is published (1.5.2). |
| `mxctl reset-document-pass <source>` | Restarts a stuck document enumeration (`mgmt`). |
| `mxctl document-denials list` and `acknowledge <id>` | Manages pending denials (`mgmt`). |
| `mxctl journal` | Reads the journal (`mgmt`). |

Exit codes: 2 for usage errors, 3 for validation findings or failed verified
questions. Source: [user guide](../getting-started/user-guide.md#apply-it),
`src/munarium-matrix-cli/src/main.rs`.

## Client libraries

The checkout builds **1.6.0** REST clients for Matrix 1.6 and 1.5. The install
examples use the published Python, .NET and Java 1.6.0 packages.
See the [compatibility record](../../clients/compatibility.json).

| Language | Package | Install |
|---|---|---|
| Python 3.10+ | [`munarium-matrix`](https://pypi.org/project/munarium-matrix/) (import `munarium_matrix`) | `python -m pip install munarium-matrix==1.6.0` |
| .NET 10 | [`Ioka.Munarium.Matrix.Client`](https://www.nuget.org/packages/Ioka.Munarium.Matrix.Client) | `dotnet add package Ioka.Munarium.Matrix.Client --version 1.6.0` |
| Java 21+ | [`io.ioka.munarium:munarium-matrix-client`](https://central.sonatype.com/artifact/io.ioka.munarium/munarium-matrix-client/1.6.0) | Gradle: `implementation("io.ioka.munarium:munarium-matrix-client:1.6.0")` |

Python with a private CA on 1.6.0, from [`clients/python/README.md`](../../clients/python/README.md):

```python
from munarium_matrix import MatrixClient, MatrixError

with MatrixClient(
    "https://matrix.example", token="<rw-token>", ca_bundle_file="ca.pem"
) as mx:
    print(mx.version().lockstep_ok)
    mx.apply(open("datasource.crm.yaml").read())
    try:
        outcome = mx.verify("open-pipeline-by-region")
    except MatrixError as e:
        print(e.code, e.retryable)
```

From 1.5.2 the Python, .NET and Java clients add:

- **folder helpers** that build a `folder` `DocumentSource` asset and derive its
  scope id;
- **document operations**: sync, item status, skips, denials, acknowledgement
  and pass reset;
- **query-document helpers**: declare, run a slice and read slice status. In
  Python these are `apply_query_document`, `run_query_document` and
  `query_document_slices`, on the synchronous and asynchronous clients.

Runnable query-document examples:
[Python](../../clients/python/examples/query_document.py),
[.NET](../../clients/dotnet/examples/QueryDocumentExample.cs),
[Java](../../clients/java/examples/QueryDocumentExample.java) and
[Rust](../../src/munarium-matrix-client/examples/query_document.rs).
Usage for each language:
[Python](../../clients/python/README.md), [.NET](../../clients/dotnet/README.md),
[Java](../../clients/java/README.md), and the
[clients overview](../../clients/README.md). The Rust client is the workspace
crate `src/munarium-matrix-client`.

## Common tasks

The source commands below use the repository’s explicitly plaintext loopback
Compose stack. Use HTTPS for the default 1.6 deployment.

Run from a checkout of this repository unless noted. `py` may be `python` or
`python3` on your system.

| Task | Command |
|---|---|
| Start the development stack (builds the image, adds fixture databases) | `docker compose up -d --build` |
| Use the CLI from source against it | Set `$env:MUNARIUM_MATRIX_URL = 'http://localhost:8180'` and `$env:MUNARIUM_MATRIX_TOKEN = 'mxdev'`, then run `cargo run -p munarium-matrix-cli -- version` |
| Validate an asset | `cargo run -p munarium-matrix-cli -- validate -f fixtures/assets/valid/datasource.crm.yaml` |
| Apply an asset | `cargo run -p munarium-matrix-cli -- apply -f fixtures/assets/valid/datasource.crm.yaml` |
| List data sources | `cargo run -p munarium-matrix-cli -- list datasources` |
| Check a source is reachable | `curl -X POST -H 'authorization: Bearer mxdev' http://localhost:8180/v1/datasources/crm/probe` |
| Check a source role's posture | `curl -X POST -H 'authorization: Bearer mxdev' http://localhost:8180/v1/datasources/crm/introspect` |
| Run a query-document slice | `cargo run -p munarium-matrix-cli -- query-documents run <name> --slice 2026-09-30`, then `... query-documents slices <name>` until it reports `published: true` |
| Run the local folder example | The commands in [`fixtures/local-folder/README.md`](../../fixtures/local-folder/README.md); it pulls the published Matrix and Server 1.6.0 images |
| Run the query-document example | The script described in [`fixtures/query-documents/README.md`](../../fixtures/query-documents/README.md) |
| Add a real Server to the stack | Set `MUNARIUM_SERVER_IMAGE` and `MUNARIUM_MATRIX_COMPOSE_SERVER_URL=http://munarium-server:8080`, then `docker compose --profile server up -d --build` |
| Offline tests | `./test.ps1` (PowerShell 7) |
| Formatter and lints | `./test.ps1 -Gates` |
| Tests against a disposable PostgreSQL | `./test.ps1 -Postgres` |
| Regenerate the OpenAPI document | `cargo run -q -p munarium-matrix-server --bin munarium-matrix -- openapi > docs/api/openapi.json` |
| Check documentation links | `py scripts/doclint.py` |
| Licence headers and repository hygiene | `py check_license.py` and `py scripts/private_material_scan.py` |
| Boundary rules | `py scripts/boundaries.py` |
| Client manifests agree on one version | `py clients/check_compatibility.py` |

Sources: [README.md](../../README.md#quickstart),
[CONTRIBUTING.md](../../CONTRIBUTING.md#gates), [user guide](../getting-started/user-guide.md).

To add an adapter, implement the `SourceAdapter` trait
(`src/munarium-matrix-adapter`) and register it through
`adapters::AdapterRegistry` (`src/munarium-matrix-server/src/adapters.rs`). The
adapter interface is public API; a breaking change to it is a major version.
