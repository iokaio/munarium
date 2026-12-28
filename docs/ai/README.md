# Munarium for AI agents

> Munarium Server is a governed-memory service for AI applications: an append-only fact ledger
> with governance in the write path, document retrieval that returns provenance with every
> answer, declarative shapes and runbooks, and bring-your-own-key model providers. It is one
> container image, `docker.io/iokaio/munarium`, with REST on port 8080 and gRPC on port 50051,
> backed by PostgreSQL 16 with pgvector. Client libraries exist for Rust, Python, .NET and Java.

These pages are written for an AI agent that has been asked to build software that uses
Munarium, or to work in this repository. They are short, factual and cite the files they were
checked against. Paths are relative to the repository root of
[iokaio/munarium](https://github.com/iokaio/munarium) unless a page says otherwise.

**Versions.** These pages describe **Server 1.6.0** and **client libraries 1.6.0** at
their respective tags `v1.6.0` and `clients-v1.6.0`. Server, Matrix and Lens images were published on 9 December 2026 UTC.
See the [client registry status](../../clients/README.md#installation-and-publication)
for 1.6.0 packages. When a page and the code disagree, the code
and the references linked from each page are right.

**If you will change this repository,** read [AGENTS.md](../../AGENTS.md) first. It holds the
rules for commits, checks and protected files, and it takes precedence over these pages. For work
in `matrix/`, `lens/` or `demo/`, also read that directory's `AGENTS.md` and its own agent pages:
[Matrix](../../matrix/docs/ai/README.md), [Lens](../../lens/docs/ai/README.md) and
[Demo](../../demo/docs/ai/README.md).

## Pages

- [overview.md](overview.md): what Munarium is, why it exists, its components and the invariants
  it guarantees.
- [architecture.md](architecture.md): the parts of the Server, how a write and a question flow
  through it, and where the source of truth for each behavior lives in the code.
- [docker.md](docker.md): how to run the published image in another project, with a minimal
  Compose file, ports, volumes, health checks, authentication and image tags.
- [configuration.md](configuration.md): the environment variables you are most likely to set,
  with defaults, and where the complete table is.
- [api.md](api.md): the REST and gRPC entry points, authentication headers, and common tasks
  with exact commands.
- [integrations.md](integrations.md): how Server works with Matrix and Lens, the MCP endpoint
  for agents, and the client SDKs with install commands.
- [limits.md](limits.md): limits, known gaps and things that are easy to get wrong.

## Authoritative references

Use these when you need more than a summary.

- [REST guide and route map](../../server/docs/api/rest.md)
- [OpenAPI document](../../server/docs/api/openapi.json), also served by a running Server at
  `GET /openapi.json`
- [gRPC guide](../../server/docs/api/grpc.md) and
  [generated gRPC reference](../../server/docs/api/grpc-reference.md)
- [Error registry](../../server/docs/api/errors.md)
- [Generated Server settings reference](../../server/docs/reference/settings.md)
- [Container guide and publication record](../../server/CONTAINER.md)
- [Getting started](../../server/docs/guides/getting-started.md)
- [Semantic search with Lens](../../server/docs/guides/lens.md)
- [Matrix, Server and Lens integration pilot](../lab/integration/README.md), a runnable Compose
  example of the three together
- [Client libraries](../../clients/README.md)
- [Index of all documentation](../README.md)
