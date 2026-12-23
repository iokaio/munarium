# Integration, limits and known gaps

Part of the [agent documentation](README.md). Describes the Matrix 1.6.0 checkout.

## The three Munarium products

| Product | Repository | Image | What it is |
|---|---|---|---|
| Munarium Server | [iokaio/munarium](https://github.com/iokaio/munarium) | `iokaio/munarium` | The governance authority: documents, sessions, the ledger and sealed evidence. |
| Munarium Matrix | this repository | `iokaio/munarium-matrix` | Governed, read-only access to structured sources. |
| Munarium Lens | [iokaio/munarium-lens](https://github.com/iokaio/munarium-lens) | `iokaio/munarium-lens` | An optional self-hosted embedding and reranking endpoint for the Server. |

## Matrix and Munarium Server

The Server is the authority; Matrix is a peer it calls and that calls it back.
They share no code. The only shared artefact is the wire contract in
[`contract/`](../../contract/README.md), version `0.1.0`, which the Server
vendors.

| Direction | What happens | Configuration |
|---|---|---|
| Server → Matrix | While answering a turn, the Server sends a typed `QueryIntent` for a declared contract or view (REST, or gRPC `Execute`). | On the Server: `MUNARIUM_MATRIX_BASE_URL` and `MUNARIUM_MATRIX_TOKEN` (a Matrix `rw` token). |
| Matrix → Server | Matrix seals each result as an evidence manifest and receives an `evidence_id`. Mode A uploads materialized records and synced documents. A query document seals each section, then uploads one dated Markdown document through bulk ingest. Mode C sends typed observations. | On Matrix: `MUNARIUM_MATRIX_SERVER_URL` and `MUNARIUM_MATRIX_SERVER_TOKEN_REF` (a Server `rw` token). |

Rules that decide whether the pairing works:

- **Tenant.** The Server token Matrix seals with must be scoped to the same
  tenant as the evidence it seals. The Server refuses a manifest whose declared
  tenant differs from the token's.
- **Version.** At startup Matrix compares `MUNARIUM_MATRIX_TARGET_SERVER_VERSION`
  (default `1.6.0`) with the Server's `/version`. A different major stops
  Matrix. A minor difference is logged. `GET /version` on Matrix reports the
  verdict as `server_compatibility`; anything but `exact` means an evidence id
  minted here may not resolve there. An unreachable Server gives `unknown` and
  Matrix still starts.
- **Citations.** An answer cites `evidence/<id>` with a row id; a reader
  resolves it through the Server's `GET /v1/evidence/{id}/rows`.
- **Wire contract.** The contract pin is unchanged in 1.6.0: `CONTRACT_VERSION`
  is `0.1.0` (`src/munarium-matrix-core/src/lib.rs`, `contract/VERSION`). The
  query-document and folder APIs are Matrix APIs and add nothing to it.
- **Query-document destinations.** Bind a Server collection to the document's
  output prefix, with access at least as restrictive as the declared class.
  Matrix does not send the class with the upload; the collection configuration
  controls access. Give each Matrix tenant and deployment an exclusive prefix.
  See [query documents](../guides/query-documents.md#run-and-inspect).
- **In a Server runbook**, a `dataViews` entry names the Matrix contract and
  binds its parameters. See
  [Structured evidence from a Server runbook](../guides/mode-b-query.md#structured-evidence-from-a-server-runbook).
- **`mmctl matrix`**, bundled with the Server, forwards commands to Matrix. The
  [user guide](../getting-started/user-guide.md#mxctl-and-mmctl-matrix) maps it
  to `mxctl`.

A working pairing, with both sets of variables, is in this repository's
`docker-compose.yml` (services `munarium-matrix` and `munarium-server`). The
Helm chart README shows the same for Kubernetes:
[Composition with the server chart](../../deploy/helm/munarium-matrix/README.md#composition-with-the-server-chart).

Sources: `docker-compose.yml`, `src/munarium-matrix-server/src/lib.rs`,
`src/munarium-matrix-server/src/compat.rs`, [REST reference](../api/rest.md#meta--every-role).

## Matrix and Munarium Lens

Matrix has no direct integration with Lens: no Matrix configuration or API
refers to it, and Matrix never calls a model provider. Lens serves the Server's
retrieval. Documents that Matrix materializes, syncs or publishes into the
Server are indexed by the Server, and that is where Lens can apply. Lens changes
retrieval, not the documents or their citations.

Lens is distributed as images at `docker.io/iokaio/munarium-lens`. Its
production qualification is pending. See
[Lens `v1.6.0`](https://github.com/iokaio/munarium-lens/blob/1f9e7fc2ba6c85313fc9d8b5930f02717770b468/README.md),
the Server's
[inference guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/inference-endpoints.md),
and [Lens with Matrix documents](../guides/maximizing-munarium.md#lens-better-retrieval-over-matrix-documents).

## Matrix in the Munarium Governance Platform

Matrix is the governed-read component of the platform's mediation plane. Three
integrations are planned and tracked in
[iokaio/munarium-platform](https://github.com/iokaio/munarium-platform):
registering query capabilities with Registry, accepting the platform's verified
identity context, and assembling evidence packets for Council. **None is
implemented.** Do not write code that assumes them.
Source: [README.md](../../README.md#matrix-in-the-munarium-governance-platform).

## What Matrix does not do

- It does not write to a customer source, call a model provider or write a
  Server table.
- It does not accept free SQL on any surface, MCP included.
- It does not include the Databricks, BigQuery, Snowflake, Cube or dbt adapters.
  An asset naming one is refused at execution with `adapter_not_available`.
- It does not create its database, role or schema.
- REST and gRPC serve TLS by default
  ([transport security](../security/transport.md)).
- Its image has no shell, so in-container health commands do not work.
- Its clients have no gRPC transport.
- It does not schedule query documents. A caller submits each slice date.
- It does not republish or supersede a query-document slice. A changed result
  for a reserved path is refused.
- It does not prove that a source preserves history. A past slice rests on the
  contract's declaration and the statement guard.
- It does not read file ACLs from a local folder, and it does not delete a
  Server document when a file disappears; it records a pending denial.
- It does not run a multi-class mode A sync into a shared destination.

## Known gaps

From the [release notes](../../CHANGELOG.md), the
[support matrix](../adapters/build-matrix.md) and the
[query-document guide](../guides/query-documents.md#limits):

- The cloud document connectors and both NoSQL adapters await validation against
  the vendors' services. Box, Google Drive, SharePoint Online and OneDrive ship
  as libraries and are not registered, so an asset naming them is refused.
- Cosmos DB and DynamoDB mode A does not detect deletions. Their mode B queries
  (1.5.2) are covered by an emulator and DynamoDB Local; live Azure and AWS
  qualification is pending.
- The local folder source is not yet qualified on cloud-sync mounts.
- Explicit class selection is not available. When permitted classes share the
  highest access level, Matrix refuses the request with
  `class_selection_ambiguous`; 1.5.2 read under the first one declared. Give
  classes distinct access levels or declare them on separate DataSources.
- Query documents support explicit dates only: no `latest` mirror, no recurring
  schedule and no atomic snapshot across sections.
- Sync jobs queued by 1.5.0 or 1.5.1 are refused after the upgrade and must be
  submitted again. Drain the queue first ([upgrade guide](../ops/upgrade-1.5.md)).
- Filesystem `landing` sources need an explicit root-relative manifest and
  root-relative data paths.
- A document-source denial requires an operator to act in the Server, then
  acknowledge it in Matrix.
- The Helm chart has been exercised on a single-node test cluster only; no
  ingress, TLS or autoscaling has been exercised.
- The published contract bundle's README still describes the single-repository
  layout.
- Tests against fixtures and Compose do not certify any customer database or
  live analytics platform.

Support is community-only; see [SUPPORT.md](../../SUPPORT.md). Report suspected
vulnerabilities privately as [SECURITY.md](../../SECURITY.md) describes.

## Releases to avoid

Matrix 1.5.0 and 1.5.1 are superseded. See the [release notes](../../CHANGELOG.md)
or the [OpenAPI document](../api/openapi.json).
