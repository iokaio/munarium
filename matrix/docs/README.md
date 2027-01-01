# Munarium Matrix documentation

See the [telemetry profile](../../docs/reference/telemetry-profile.md) for current log, metric and request ID coverage.
The [log event catalog](log-events.md) lists alert codes and operator actions.

Start with the [Matrix README](../README.md) to run Matrix. Paths and commands
in these guides start in `matrix/` unless stated otherwise. See the
[Munarium documentation index](../../docs/README.md) for other components.

**AI agents:** read [ai/README.md](ai/README.md). It is a short, structured
description of how Matrix works, why it exists and how to run its Docker image
in another project.

## Start here

Pick the path that matches why you are reading.

| You are | Read, in order |
|---|---|
| **Evaluating** whether Matrix fits | [Repository README](../README.md) → [use cases](guides/maximizing-munarium.md) → [architecture](concepts/architecture.md) → [adapter support matrix](adapters/build-matrix.md) → [known gaps in 1.6.0](ai/integration.md#known-gaps) → [technical guide](guides/technical/matrix-technical-guide.md) |
| **Operating** a deployment | [Helm chart](../deploy/helm/munarium-matrix/README.md) → [user guide](getting-started/user-guide.md) → [operator console](guides/admin-ui.md) → [runbooks](ops/runbooks.md) → [upgrade to 1.6](ops/upgrade-1.6.md) |
| **Developing or integrating** against Matrix | [User guide](getting-started/user-guide.md) → [mode B guide](guides/mode-b-query.md) → [query documents](guides/query-documents.md) → [REST reference](api/rest.md) → [refusal registry](errors.md) → [client libraries](../clients/README.md) → [wire contract](../contract/README.md) |
| **Reviewing security** | [SECURITY.md](../SECURITY.md) → [architecture](concepts/architecture.md) → [console removal](security/admin-ui.md) → [operator identity](security/operator-identity.md) → [transport security](security/transport.md) → [refusal registry](errors.md) → [MCP reference](api/mcp.md) → [conformance scenarios](../conformance/SCENARIOS.md) |
| **Reviewing a release** | [Release notes](../CHANGELOG.md) → [image release guide](ops/image-release.md) → [Docker Hub README](../CONTAINER.md) → [contract publication](contract-publication.md) → [client release notes](../clients/CHANGELOG.md) → [history](HISTORY.md) |
| **Contributing** | [CONTRIBUTING.md](../CONTRIBUTING.md) → [AGENTS.md](../AGENTS.md) → [architecture](concepts/architecture.md) → [conformance scenarios](../conformance/SCENARIOS.md) |

## Getting started

The first document to follow once Matrix is running.

| Document | What it covers |
|---|---|
| [User guide](getting-started/user-guide.md) | Author a DataSource, a QueryContract and a ClaimMapping; apply them with `mxctl`; prove them against the source; read a refusal. |
| [Quickstart](../README.md#quickstart) | Run the tests and start the development stack from a checkout. |

## Guides

Task-oriented explanations of each mode, of query documents and of the operator console.

| Document | What it covers |
|---|---|
| [Getting the most from Munarium Server](guides/maximizing-munarium.md) | Why materialized and dated documents, thirteen use cases, a source-to-answer how-to, Lens retrieval, what to materialize, and honest limits. |
| [Mode A: materialize](guides/mode-a-materialize.md) | Render source rows into a governed collection, and why a watermark cannot see a delete. |
| [Mode B: verified query](guides/mode-b-query.md) | Contracts, metric views and native data views on one execution path, and what makes a result sealable. |
| [Query documents](guides/query-documents.md) | Declare dated, multi-section documents, run slices, inspect evidence and understand publication limits. |
| [DynamoDB query documents](guides/dynamodb-query-documents.md) | Capture a reviewed DynamoDB query, understand history and consistency, and run the local Server search fixture. |
| [Mode C: reconcile](guides/mode-c-reconcile.md) | Shadow first, the two promotion gates, and why rollback is supersession. |
| [Operator console](guides/admin-ui.md) | Move to the Server console or operate Matrix directly with mxctl. |

## Concepts

How Matrix is built and why.

| Document | What it covers |
|---|---|
| [Architecture](concepts/architecture.md) | Three modes, seven guarantees, the runtime roles, the four ground rules, and how a query flows. |
| [Technical guide](guides/technical/matrix-technical-guide.md) | A long-form technical evaluation and enterprise integration guide, with diagrams. Its Enterprise adapter descriptions identify capabilities outside this repository. |

## Reference

Exact behaviour: APIs, adapters, refusals, the contract and the tested scenarios.

### APIs

| Document | What it covers |
|---|---|
| [REST](api/rest.md) | The REST surface by role, beside the generated [openapi.json](api/openapi.json). |
| [gRPC](api/grpc.md) | The gRPC query stream and query-document control operations. |
| [MCP](api/mcp.md) | The MCP toolset: pre-declared tools from the assets, no free SQL, an evidence id on every answer. |
| [Conversational planners](api/planner.md) | The planner seam: the planner proposes, Matrix decides. |

### Adapters and connectors

| Document | What it covers |
|---|---|
| [Adapter support matrix](adapters/build-matrix.md) | What each adapter can do and what it refuses: mode A and B support, replay level, the run behind each row, and which adapters are in this repository. |
| [Azure Cosmos DB](adapters/cosmos.md) | Materialization, partition scope and watermark coverage for Cosmos DB for NoSQL. |
| [DynamoDB](adapters/dynamodb.md) | Table projection, scan checkpoints, PartiQL query configuration and refusals, credential setup and local qualification. |
| [Document sources](adapters/document-sources.md) | Binary document sync, class-specific ingest and operator denials; the connector interface. |
| [Local folder](adapters/local-folder.md) | Mount a read-only folder, sync documents and retrieve the fictional example. |
| [Object stores](adapters/document-object-stores.md) | Setup and coverage for Azure Blob Storage, Amazon S3 and Google Cloud Storage. |
| [Box](adapters/box.md) | Setup, download qualification, coverage and ACL lag. |
| [Confluence Cloud](adapters/confluence.md) | Space configuration, read-only credentials, and content, ACL and deletion coverage. |
| [Dropbox](adapters/dropbox.md) | Setup, revision and ACL coverage, and change lag. |
| [Google Drive](adapters/gdrive.md) | Configuration and content, permission and deletion coverage. |
| [SharePoint Online and OneDrive](adapters/msgraph.md) | Coverage, authentication, version pinning and ACL limits. |

### Refusals, contract and conformance

| Document | What it covers |
|---|---|
| [Refusal registry](errors.md) | The six closed classes, every code, and which refusals spend budget. Kept honest by a test. |
| [Wire contract](../contract/README.md) | The Matrix wire contract, its versioning rule, and how the Server vendors it. |
| [Conformance scenarios](../conformance/SCENARIOS.md) | Every scenario, its tier, and the guarantee it proves. Generated; a test fails if it drifts. |
| [Client libraries](../clients/README.md) | The Python, .NET and Java clients, their packages and compatibility. Per language: [Python](../clients/python/README.md), [.NET](../clients/dotnet/README.md), [Java](../clients/java/README.md). |

### Fixtures worth reading

| Document | What it covers |
|---|---|
| [T0 fixture](../fixtures/t0/README.md) | The adversarial fixture and every trap planted in it. See also its [landing export](../fixtures/t0/landing/README.md). |
| [ClearView fixtures](../fixtures/clearview/README.md) | Fictional mode A, B and C evaluation inputs. |
| [Local folder example](../fixtures/local-folder/README.md) | A fictional Docker example that syncs a mounted folder and retrieves it through Server. Its sample document is [report.md](../fixtures/local-folder/documents/report.md). |
| [Query-document example](../fixtures/query-documents/README.md) | A dated, multi-section query document over PostgreSQL, run slice by slice. |
| [DynamoDB query-document example](../fixtures/dynamodb-query-document/README.md) | The DynamoDB Local walkthrough behind the DynamoDB query-document guide. |
| [Cosmos query fixture](../fixtures/cosmos-query/README.md) | A Cosmos SQL contract captured against the emulator. |

`fixtures/assets/` is documentation in its own right: `valid/` holds complete,
annotated assets, and `invalid/` holds one file per fail-closed rule, named for
the finding it produces.

## Operations

Running, upgrading and recovering a deployment.

| Document | What it covers |
|---|---|
| [Helm chart](../deploy/helm/munarium-matrix/README.md) | Deploy the roles beside Munarium Server; lockstep, credential references and egress. |
| [Export journal metadata](ops/audit-export.md) | Configure delivery, verify batches and recover after an outage. |
| [Runbooks](ops/runbooks.md) | Direct Matrix commands, resnapshotting, retention and legal holds, and the circuit breaker. |
| [Upgrade from 1.5 to 1.6](ops/upgrade-1.6.md) | TLS by default, Server lockstep, database migrations, and the move to Server's console. |
| [Upgrade from 1.0 to 1.5](ops/upgrade-1.5.md) | Migrations, pool sizing, Server lockstep, Confluence key rotation and operational changes. |
| [Environment variables](../README.md#environment) | The configuration table in the Matrix README. |

## Security

| Document | What it covers |
|---|---|
| [SECURITY.md](../SECURITY.md) | How to report a vulnerability, supported versions, and what Matrix defends and assumes. |
| [Matrix console removal](security/admin-ui.md) | Where to find the operator console after upgrading to 1.6. |
| [Transport security](security/transport.md) | HTTPS by default from 1.6.0: the REST and gRPC listeners, the outbound rule for calls to Server and the issuer, the five settings, certificates and the explicit plaintext opt-outs. |
| [Operator identity](security/operator-identity.md) | How Matrix verifies, maps and journals an operator that Server's console acts for (1.6.0): the two credentials, the mapping file, the settings, and the refusals. |

## Release

| Document | What it covers |
|---|---|
| [Release notes](../CHANGELOG.md) | What each version adds, changes and leaves open. |
| [Client release notes](../clients/CHANGELOG.md) | The same for the client libraries. |
| [Image release](ops/image-release.md) | Rehearse, publish and verify Matrix container images. |
| [Docker Hub README](../CONTAINER.md) | The source of the repository page for `docker.io/iokaio/munarium-matrix`: the published image, its digest and how to verify its signature. |
| [Contract publication](contract-publication.md) | Publish and verify the Server consumer profile. |
| [Third-party notices](../THIRD_PARTY_NOTICES.md) | Licences of the dependencies in the shipping graph. Generated. |

## Design and history

| Document | What it covers |
|---|---|
| [ClearView transfer inventory](design/clearview-transfer.md) | A pinned source inventory, the Matrix destinations and the remaining Server cutover evidence. |
| [Query-document coordination design](design/query-document-design.md) | Declaration and history names shared with the NoSQL work. |
| [Roadmap](roadmap.md) | Work planned after 1.6.0, starting with the 1.7 SAP connectors. |
| [SAP connectors design note](design/sap-connectors.md) | How a read-only SAP OData adapter fits Matrix in 1.7, the HANA and ECC follow-on options, testing without a customer system, and the proposed work breakdown. |
| [History](HISTORY.md) | The current state of the code and documentation, and each significant effort and release. |
| [Reorganization map](reorg-map.md) | What moved in the December 2026 documentation reorganization, what stayed and why. |

## For AI agents

| Document | What it covers |
|---|---|
| [Agent index](ai/README.md) | The entry point, in `llms.txt` style. Also reachable from the root [llms.txt](../llms.txt). |
| [Overview](ai/overview.md) | What Matrix is, why, the architecture, the invariants, and where each lives in the code. |
| [Run the Docker image](ai/run-with-docker.md) | Image names and tags, a tested Compose file, ports, health checks, authentication and environment variables. |
| [APIs, clients and common tasks](ai/apis-and-clients.md) | REST, gRPC, MCP, `mxctl`, the client libraries and exact commands. |
| [Integration, limits and known gaps](ai/integration.md) | How Matrix works with Munarium Server and Lens, and what it does not do. |

## Project and policy

| Document | What it covers |
|---|---|
| [CONTRIBUTING.md](../CONTRIBUTING.md) | The contribution process, the sign-off requirement and the gates. |
| [AGENTS.md](../AGENTS.md) | Instructions for AI agents changing this repository; Claude Code reads it directly. |
| [SUPPORT.md](../SUPPORT.md) | What support exists and what does not. |
| [CODE_OF_CONDUCT.md](../CODE_OF_CONDUCT.md) | The code of conduct. |
| [TRADEMARK.md](../TRADEMARK.md) | The trademark policy. |

## Documentation tooling

| Tool | What it does |
|---|---|
| [scripts/doclint.py](../scripts/doclint.py) | Fails on a relative link that does not resolve in any Markdown file, and on a cited conformance cycle with no committed results file. Runs in `test.ps1` and CI. |

## The one rule that shapes everything

Matrix never depends on a Munarium Server crate, and the Server never depends on
a Matrix crate. `contract/` is the only thing they share, and CI fails the build
if the dependency graph says otherwise. Everything Matrix needs from the Server
it gets over REST, against schemas that are versioned and vendored.
