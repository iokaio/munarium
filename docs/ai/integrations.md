# Integrations: Matrix, Lens, MCP and the client SDKs

Part of the [agent documentation](README.md). Describes published Server 1.6.0.

## Client SDKs

Four official libraries, each with REST and gRPC transports. Version 1.6.0 supports Server 1.6
and 1.5. Source: [clients/README.md](../../clients/README.md),
[clients/compatibility.json](../../clients/compatibility.json).

| Language | Package | Install | Requires |
|---|---|---|---|
| Python | `munarium-client` on PyPI (import `munarium_client`) | `python -m pip install munarium-client==1.6.0` | Python 3.11 or later |
| Rust | `munarium-client` on crates.io | `munarium-client = "1.6.0"` under `[dependencies]` | Async, with tokio. Features `rest` and `grpc`, both on by default |
| .NET | `Ioka.Munarium.Client` on NuGet | `dotnet add package Ioka.Munarium.Client --version 1.6.0` | .NET 10 |
| Java | `io.ioka.munarium:munarium-client` on Maven Central | `implementation("io.ioka.munarium:munarium-client:1.6.0")` | Java 21 or later |

Python, from [clients/python/README.md](../../clients/python/README.md):

```python
from munarium_client import ClientOptions, MunariumClient

client = MunariumClient.rest(ClientOptions("https://127.0.0.1:8080", token="devtoken", uid="user-1", ca_bundle_file="munarium-tls/ca.crt"))
# or: MunariumClient.grpc(ClientOptions("https://127.0.0.1:50051", token="devtoken", uid="user-1", ca_bundle_file="munarium-tls/ca.crt"))

v = client.commands.create_version()
outcome = client.commands.propose_claim(v, subject="hero", key="eyes", value="blue")
if outcome.is_disputed:              # disputed is a successful write, not an exception
    for f in outcome.findings:
        print(f.rule_id, f.message)

page = client.query.facts(v, as_of_seq=1)
```

Things that hold in every language:

- Pass the end user's id as `uid`. Omitting it gives the typed `uid-required` error.
- A disputed claim is returned as an outcome, not raised as an error.
- Errors are typed by problem slug.
- Each library has two surfaces: an older typed facade (`MunariumClient`) and a generated
  `ServerApiClient` that covers every documented Server operation on both transports. Some
  facade calls are not available over gRPC; the list is in
  [clients/README.md](../../clients/README.md#existing-typed-facade-transport-limitations).
  When a facade call reports `Unsupported`, use the `ServerApiClient` method.

Per-language READMEs: [Rust](../../clients/rust/README.md),
[Python](../../clients/python/README.md), [.NET](../../clients/dotnet/README.md),
[Java](../../clients/java/README.md). Task guides with snippets in all four languages:
[clients/docs/guides](../../clients/README.md#guides).

## Matrix: structured evidence

Matrix is a separate service, in
[matrix/](../../matrix/README.md). It reads PostgreSQL, MySQL,
SQL Server or immutable file exports and returns governed result tables. It is published as
`docker.io/iokaio/munarium-matrix`. Matrix 1.6.0 was published on 9 December 2026 with index
digest `sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907`. For setup and configuration, read the
[Matrix documentation](../../matrix/docs/README.md).

In interactive Mode B, Matrix 1.6.0 returns `class_selection_ambiguous` when
permitted classes tie at the highest access level.

Matrix 1.5.2 introduced these source options:

- a [local folder source](../../matrix/docs/adapters/local-folder.md), which syncs documents from a local
  or mounted folder;
- [query documents](../../matrix/docs/guides/query-documents.md): dated, point-in-time documents built
  from reviewed SQL, DynamoDB and Cosmos queries.

Neither changed the Server's wire contract, and the pin below did not move.

How Server uses it:

- The Server calls Matrix over HTTP. There is no shared code: the two agree through a versioned
  wire contract, vendored in `server/contract/matrix/` and pinned in
  `server/src/munarium-core/src/matrix_pin.rs`.
- Set `MUNARIUM_MATRIX_BASE_URL` on the Server to the address of the Matrix service.
- A runbook declares `dataViews`, each naming a contract that Matrix has already declared, and
  a research profile whose layers list sources in trust order. A source is a collection name,
  `matrix:<dataView>`, `facts:<version_id>` or `scope:<prefix>`.
- The model never writes SQL. It can only select a declared contract by name.
- A turn that uses a profile reads the layers in order. A layer that cannot answer produces a
  typed refusal block, not a transport error. What that does to the turn depends on the
  layer's `requirement` (`required`, `optional` or `fallback`).
- A runbook that declares data views fails its `verifyDataViews` step when
  `MUNARIUM_MATRIX_BASE_URL` is unset.
- `GET /v1/reports/matrix` shows whether the Matrix plane is configured and healthy.

A runbook that names no research profile behaves exactly as it did without Matrix. Source and
worked example: [the evidence hierarchy guide](../../server/docs/guides/evidence-hierarchy.md),
`server/runbooks/pipelines/diligence-hierarchy.yaml`.

## Lens: an inference endpoint for embeddings and reranking

By default the Server builds indexes with its own local embedder and calls nothing external.
Since 1.5.0 an operator can opt a collection into semantic embeddings and reranking served by a
self-hosted endpoint. [Lens 1.6.0](../../lens/README.md) is the recommended endpoint and the only one
tested for this integration. It is published on Docker Hub as
`docker.io/iokaio/munarium-lens:1.6.0` (CPU, INT8 models) and `1.6.0-cuda` (Linux amd64, GPU).
Server works without it, and Lens production qualification is pending. Any server that
implements the same three routes and passes the Server's probe can be used.

What the Server calls on the endpoint:

| Route | Purpose |
|---|---|
| `GET {base}/v1/models` | Discovery |
| `POST {base}/v1/embeddings` | Body `{"model", "input": [strings]}` |
| `POST {base}/v1/rerank` | Body `{"model", "query", "documents": [strings]}` |

Steps to enable it, each of which is required:

1. Set `MUNARIUM_INFERENCE=enabled` on every replica that serves or builds.
2. Apply a provider configuration with `provider: openai-compatible`, an explicit `endpoint`,
   the model names, `inference.embedDimensions` and `budgets.dailyTotalTokens`, using
   `POST /v1/providers` with an `rw` token. For Lens on CPU the models are
   `gte-modernbert-base-int8` and `gte-reranker-modernbert-base-int8`, and
   `embedDimensions` is `768`. Use the model names the endpoint advertises.
3. Probe it with a `mgmt` token: `POST /v1/providers/{name}/inference-probe`.
4. Bind a collection (`mgmt`), build its semantic index (`rw`), compare in shadow, then enroll
   it (`mgmt`).

Use tokens for the same tenant, and send `X-Munarium-Uid` on every one of these requests.

Server 1.6.0 accepts `embedDimensions` from 64 through 4,096 and refuses a binding outside that
range. Server 1.5.1 and 1.5.0 accept only 1,024, so the 768-dimension Lens models need 1.5.2 or later.
Each index version holds one dimension; changing the model or the dimension needs a new index
version, and existing vectors are never converted. Installing or upgrading enables none of
this; until all the steps are done every collection keeps its existing behavior. The complete
procedure, the outage policy and rollback are in
[the inference endpoints guide](../../server/docs/guides/inference-endpoints.md). When and why
to add Lens, and how to deploy and secure it, is in the [Lens guide](../../server/docs/guides/lens.md).

## A worked example of all three

[docs/lab/integration](../lab/integration/README.md) runs Server, Matrix and Lens together on
one machine with Docker Compose and fictional data. Read it before generating a combined
deployment; it is this repository's example of the three together.

| File | Use |
|---|---|
| [compose.yaml](../lab/integration/compose.yaml) | Server, Matrix, Lens CPU and three PostgreSQL services on loopback ports |
| [folder-compose.yaml](../lab/integration/folder-compose.yaml) | Overlay for the Matrix folder source, mounting one folder read-only |
| [folder.source.yaml](../lab/integration/folder.source.yaml), [tickets.source.yaml](../lab/integration/tickets.source.yaml), [documents.source.yaml](../lab/integration/documents.source.yaml) | Matrix source declarations |
| [lens.yaml](../lab/integration/lens.yaml) | The Server provider configuration for Lens at 768 dimensions |
| [runbook.yaml](../lab/integration/runbook.yaml), [shape.yaml](../lab/integration/shape.yaml) | Server shape and runbook |
| [RECORDED-RUN.md](../lab/integration/RECORDED-RUN.md) | What one run observed, including failures and open limitations |

Run its commands from `docs/lab/integration`; the Compose files and scripts use paths relative
to that directory. It needs values in an ignored `.env` copied from `.env.example`. Treat it as
a pilot: the corpus is a dozen authored documents and its numbers do not predict production
latency or quality.

## MCP: tools for agents

Since 1.5.0 the Server can expose a Model Context Protocol endpoint. It is off by default.

- Enable with `MUNARIUM_MCP=enabled`. It registers `POST /mcp` on the REST listener and
  requires authentication and `MUNARIUM_TOKEN_SECRET`.
- A caller needs a capability token that carries the `mcp` scope.
- The default route has six tools, `list`, `search`, `ask`, `get_session`, `close_session` and `get_evidence`.
- `ask` can generate text and spend tokens. New `ask` executions need
  `MUNARIUM_MCP_PAID_TOOLS=enabled`, and generation also needs a policy file named by
  `MUNARIUM_MCP_GENERATION_POLICY`.
- Ingestion, runbook authoring, index builds, token issuance and ledger writes stay
  on REST and gRPC.

Server 1.7 source adds named sets. Default builds include the worker connection
and can offer `get_evidence` and `compute_evidence` on `POST /mcp/evidence`.
The set and the tenant switch start off. The credential needs the set grant,
`mcp`, `evidence_read` and `evidence_code` for computation. Check `tools/list`
on the specific URL. The `describe` mode returns the manifest projection.
The `run` mode evaluates a short JavaScript function over one sealed CSV
table. Treat a `derived` result as unverified. See [Operate Code Mode](../../server/docs/ops/code-mode.md).

Source: [operating the MCP endpoint](../../server/docs/ops/mcp.md).

## Model providers

Anthropic, OpenAI, OpenRouter and Ollama, with the operator's own credentials. Default keys come
from `MUNARIUM_SECRET_ANTHROPIC`, `MUNARIUM_SECRET_OPENAI` and `MUNARIUM_SECRET_OPENROUTER`;
named configurations are applied with `POST /v1/providers`. Every call is bounded by an output
ceiling and recorded. Source:
[managing keys and secrets](../../server/docs/guides/managing-key-and-secrets.md),
[token budgets](../../server/docs/tokenbudgets.md),
[the Ollama guide](../../server/docs/guides/ollama.md).
