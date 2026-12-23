# Munarium Matrix: documentation for AI agents

> Munarium Matrix is a read-only Rust service that gives Munarium Server
> governed access to structured data. It registers data sources, materializes
> record collections, runs pre-declared query contracts, and seals the exact
> typed evidence behind an answer into Munarium Server. It answers anything it
> cannot do with a typed refusal. From 1.5.2 it also syncs a mounted local
> folder and publishes dated query documents. Published image:
> `docker.io/iokaio/munarium-matrix:1.6.0`.

These pages are written for an AI agent that must use Matrix from another
project or change Matrix. They are short, factual and cite the file
each claim comes from. Where a page and the code disagree, the code is right;
report the difference. Paths and commands start in [matrix/](../../README.md)
unless stated otherwise.

**Versions.** These pages describe Matrix **1.6.0**, published on 2026-12-09
from [`main` at `6c1a506`](https://github.com/iokaio/munarium-matrix/commit/6c1a506859f5e3fb2a67d5980fef319e44c227fd).
The Python, .NET and Java clients are published at 1.6.0. The Server wire
contract remains `0.1.0`.

**HTTPS by default and console operations in Server.** Use Server's
`/admin` for the console or `mxctl` for direct Matrix operation.
REST and gRPC serve TLS and need
`MUNARIUM_MATRIX_TLS_CERT_FILE` and `MUNARIUM_MATRIX_TLS_KEY_FILE`, or
`MUNARIUM_MATRIX_TLS=disabled` to serve plain HTTP as before. Matrix calls
Munarium Server and the operator issuer only over verified `https://`, trusting
the public roots plus `MUNARIUM_MATRIX_CA_BUNDLE_FILE`, unless
`MUNARIUM_MATRIX_OUTBOUND_TLS=optional`. These outbound clients follow no
redirect, and nothing turns certificate verification off. The ops port stays
plain HTTP. See the [upgrade guide](../ops/upgrade-1.6.md) and
[transport security](../security/transport.md) for deployment steps.

## Pages

- [Overview](overview.md): what Matrix is, why it exists, the architecture, the
  data flow, the rules that never bend, and where each lives in the code.
- [Run the Docker image](run-with-docker.md): image names and tags, a
  minimal Compose file, ports, volumes, health checks, authentication and every
  environment variable with its default.
- [APIs, clients and common tasks](apis-and-clients.md): REST, gRPC and MCP entry
  points, the `mxctl` CLI, the Python, .NET and Java clients with install
  commands, and exact commands for common tasks.
- [Integration, limits and known gaps](integration.md): how Matrix works with
  Munarium Server and Munarium Lens, what Matrix does not do, and the gaps in
  1.6.0.

## Authoritative references

Use these when a task needs more detail than the pages above.

- [Architecture](../concepts/architecture.md): modes, guarantees, roles, ground rules.
- [User guide](../getting-started/user-guide.md): authoring and applying assets, `mxctl`.
- [REST reference](../api/rest.md) and the generated [OpenAPI document](../api/openapi.json).
- [gRPC reference](../api/grpc.md) and [`matrix.proto`](../../proto/matrix/v1/matrix.proto).
- [MCP reference](../api/mcp.md).
- [Transport security](../security/transport.md): TLS listeners, outbound trust and the opt-outs, from 1.6.0.
- [Refusal registry](../errors.md): every refusal class and code.
- [Query documents](../guides/query-documents.md): declaration, runs, and the rules for past slices.
- [Local folder source](../adapters/local-folder.md): mounting and syncing a read-only folder.
- [Docker Hub README](../../CONTAINER.md): the published image, its digest and how to verify its signature.
- [Use cases](../guides/maximizing-munarium.md): what to materialize and why, with limits.
- [Adapter support matrix](../adapters/build-matrix.md): what each adapter can and cannot do.
- [Wire contract](../../contract/README.md): the JSON Schemas shared with the Server.
- [Conformance scenarios](../../conformance/SCENARIOS.md): the behaviour that is tested.
- [Release notes](../../CHANGELOG.md) and [history](../HISTORY.md).
- [Documentation index](../README.md): every document, for human readers.

## If you are changing Matrix

Read [AGENTS.md](../../AGENTS.md) first. It governs work here: the read-only
rule, the Enterprise boundary, the checks to run and how to commit.
