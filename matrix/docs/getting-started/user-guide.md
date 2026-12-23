# Munarium Matrix — user guide

How to get from an empty registry to a sealed answer: author an asset, apply
it, prove it against the real source, and read what comes back — including a
refusal.

## The assets

Everything Matrix does is declared in advance by an **immutable, versioned
asset**. Runtime input fills declared parameters or chooses from a closed
vocabulary; it never widens the contract.

| Asset | What it declares | Guide |
|---|---|---|
| `DataSource` | Adapter kind, connection metadata, `credentialRef`, egress allowlist, the role posture the source principal must have, limits, sync policy | below |
| `DocumentSource` | Document connector, credential references, egress, verified scope, byte limit and Server ingest targets by class | [document sources](../adapters/document-sources.md), [local folders](../adapters/local-folder.md) |
| `QueryDocument` | Ordered contract sections, bindings, dates, output prefix and authorization class | [query documents](../guides/query-documents.md) |
| `QueryContract` | One reviewed SQL statement per dialect, typed parameters, the tables and columns it may read, the result schema, verified questions | [mode B](../guides/mode-b-query.md) |
| `DataView` / `MetricView` | Closed lists of measures and dimensions over a native aggregate or a provider's semantic layer | [mode B](../guides/mode-b-query.md) |
| `ClaimMapping` | Row identity, properties, aliases, temporal meaning, shadow or authoritative mode, authority scopes | [mode C](../guides/mode-c-reconcile.md) |

The committed examples under [`fixtures/assets/valid/`](../../fixtures/assets/valid/)
are complete and annotated; start from
[`datasource.crm.yaml`](../../fixtures/assets/valid/datasource.crm.yaml) and
[`contract.open-pipeline.yaml`](../../fixtures/assets/valid/contract.open-pipeline.yaml).
Every file under [`fixtures/assets/invalid/`](../../fixtures/assets/invalid/) is
one fail-closed rule, named for the finding it produces.

For a DynamoDB query, start with the [PartiQL configuration and local
fixture](../adapters/dynamodb.md#mode-b-queries). The fixture verifies and seals
to a mock Server. The [DynamoDB query-document guide](../guides/dynamodb-query-documents.md)
describes the separate Server search walkthrough and its integration requirement.

A `DataSource` names a **reference** to a credential, never a value:
`credentialRef: matrix-crm` resolves at call time from
`MUNARIUM_MATRIX_SECRET_MATRIX_CRM` (or an `env:NAME` / `file:PATH` form). The
validator refuses a literal secret in an asset.

## Apply it

`mxctl` reads `MUNARIUM_MATRIX_URL` and `MUNARIUM_MATRIX_TOKEN`.
Starting in 1.6.0 it defaults to `https://localhost:8180`. Set
`MUNARIUM_MATRIX_CA_BUNDLE_FILE` to the PEM bundle for a private CA.
Set `MUNARIUM_MATRIX_URL` explicitly for a plaintext listener, including
the development Compose stack. [Operator runbooks](../ops/runbooks.md#connect-to-matrix)

```text
mxctl validate -f datasource.crm.yaml     # local; no service needed
mxctl apply -f datasource.crm.yaml        # rw token; idempotent by name@version
mxctl apply -f contract.open-pipeline.yaml
mxctl list datasources --all
```

An applied version is immutable. A correction is a new version; re-applying
identical bytes answers `unchanged`. Exit code **3** from `validate` means
findings — a broken asset, as distinct from a broken command.

### `mxctl` and `mmctl matrix`

`mmctl matrix` is bundled with Munarium Server and forwards commands to the
Matrix peer. The tools read separate environment variables. Set each peer URL
explicitly when using both tools in the same deployment.

| Setting | `mxctl` | `mmctl matrix` |
|---|---|---|
| Peer URL | `MUNARIUM_MATRIX_URL` | `MUNARIUMCTL_MATRIX_URL` |
| Bearer token | `MUNARIUM_MATRIX_TOKEN` | `MUNARIUMCTL_MATRIX_TOKEN` |
| Caller UID header | No explicit UID header | `MUNARIUMCTL_UID` defaults to `mmctl` |

| `mmctl matrix` command | Matrix entry point and behavior |
|---|---|
| `version` | `mxctl version` reads `GET /version`. |
| `apply -f <file>` | `mxctl apply -f <file>` validates locally and then applies. The bundled command sends YAML directly to `POST /v1/assets`. |
| `validate -f <file>` | `mxctl validate -f <file>` runs locally. The bundled command sends YAML to `POST /v1/assets/validate`. |
| `introspect <source>` | `POST /v1/datasources/{name}/introspect` checks the source role's posture. |
| `probe <source>` | `POST /v1/datasources/{name}/probe` checks reachability. |
| `verify <contract>` | `mxctl verify <contract>` runs the verified questions. The bundled command checks both the reported failure count and individual outcomes. |
| `verify-view <view>` | Both try a metric view first and a data view after a 404. `mxctl` also tries a data view after a 422 with `not_covered`. |
| `sync <source>` | `mxctl sync <source>` queues a sync. |
| `reconcile <mapping>` | `mxctl reconcile <mapping>` queues a reconciliation. |
| `journal [--limit N]` | `mxctl journal` defaults to 20 entries. The bundled command defaults to 50. |

The bundled command prints successful replies as pretty JSON. HTTP and usage
errors exit 1 on stderr, with findings printed before the HTTP error when the
peer supplies them. Failed verified questions exit 3 after printing the reply.
`mxctl` formats replies for human use and exits 2 for usage errors or 3 for
local validation findings and failed verified questions. Use [the exported
profile](../contract-publication.md) when testing existing `mmctl matrix` scripts.

### Document commands in Matrix 1.5

| `mxctl` command | Access and result |
|---|---|
| `list document-sources [--all]` | List current assets or all versions with any authenticated role. |
| `info document-sources <name>` | Read the stored asset YAML. Use `name@version` for a specific version. |
| `sync-documents <name>` | Queue a document sync with `rw` and return its job ID. |
| `reset-document-pass <name>` | Reset a stuck enumeration with `mgmt`. |
| `document-denials list [--after <id>]` | List pending denial events with `mgmt`. |
| `document-denials acknowledge <id>` | Record completion with `mgmt` after confirming the denial in Server. |

Read item upload status and export provenance through the
[document-source REST API](../api/rest.md#document-sources-and-denials--control-matrix-15).

## Prove it against the source

Applying proves syntax and declared invariants. It does not prove the source
is reachable, that the principal has the posture the asset claims, or that a
business question still returns what it did when it was reviewed. Three
operations do that, in order:

```text
POST /v1/datasources/crm/probe          # reachable, right now?
POST /v1/datasources/crm/introspect     # the role posture, read from the catalog
mxctl verify open-pipeline-by-region    # the contract's verified questions; exit 3 on a failure
```

`introspect` refuses a superuser, an owner, or a role holding DML — the
posture is read from the catalog, never taken on trust from the asset. `verify`
answers 200 with per-question outcomes even when a question fails: a failed
question is a result, not a transport error.

## Run it

| Mode | Command | What happens |
|---|---|---|
| A — materialize | `mxctl sync crm` | Enqueues one job per authorization class on the `sync` role; watch jobs in Server or use `mxctl jobs`. |
| B — query | `POST /v1/contracts/{name}/execute` with a `QueryIntent` | Binds, compiles, executes, canonicalizes and seals; returns an `EvidenceBlock` with an `evidence_id`. |
| C — reconcile | `mxctl reconcile captable` | Enqueues a pass; in shadow it files findings and touches canon not at all. |

The full REST surface is in [api/rest.md](../api/rest.md); the same `execute`
is reachable over [gRPC](../api/grpc.md) and as an [MCP tool](../api/mcp.md).

## Read a refusal

A refusal is an answer, not an error:

```json
{ "class": "exhausted", "code": "budget_exceeded", "message": "...", "retry_after_seconds": 1800 }
```

Switch on **`class`** — six closed values that will not grow without a
contract MAJOR. Read **`code`** as an operator; a code you do not know falls
back to its class. The registry is [errors.md](../errors.md), including
[which refusals spend budget](../errors.md#which-refusals-spend-budget).

Two refusals worth knowing before the first apply: `adapter_not_available`
means the asset is valid but this build carries no adapter for the kind it
names — the Databricks, BigQuery, Snowflake, Cube and dbt adapters are
Munarium Matrix Enterprise, and
[adapters/build-matrix.md](../adapters/build-matrix.md) says exactly what each
adapter in this repository can do. `metric_view_changed` means a semantic
definition moved since it was verified: verify it again.

## Operating it

Use the [Server console](../guides/admin-ui.md) for operator actions.
[ops/runbooks.md](../ops/runbooks.md) is what to do — and what not to do — when
a checkpoint gaps, evidence retention comes due, or the circuit breaker opens.
