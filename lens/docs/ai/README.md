# Munarium Lens: AI-readable docs

> Munarium Lens is an optional self-hosted HTTP service that computes text
> embeddings and reranks passages for Munarium Server. It ships as a container
> image with verified models inside and makes no downloads when serving.

These pages are written for AI agents that call Lens from other code, deploy
its image, or change this repository. They describe Lens `v1.6.0` (`1f9e7fc2ba6c85313fc9d8b5930f02717770b468`) and
its published Docker Hub images, as of 9 December 2026 UTC. Each page names the source files
its statements come from; when a page and a source disagree, the source wins.
Before editing this repository, read [AGENTS.md](../../AGENTS.md).

## Pages

- [Overview](overview.md): what Lens is, why it exists, architecture, data flow, invariants, limits and known gaps
- [Docker image](docker.md): image names and tags, a minimal compose file, ports, volumes, health checks and authentication
- [HTTP API](api.md): the five routes, request and response shapes, and refusal codes
- [Configuration](configuration.md): every `LENS_*` environment variable with its default and range
- [Integration](integration.md): how Lens works with Munarium Server and Munarium Matrix, and what client libraries exist
- [Development](development.md): exact commands for building, testing and checking, and a map of the source

## Authoritative references

- [Endpoint profile](../reference/endpoint-profile.md): the full wire behaviour
- [Local development guide](../guides/local-development.md): the maintained environment variable table and model details
- [Serving and diagnosis](../operations/serving.md): service authentication and startup diagnosis
- [Release guide](../guides/release.md): release process and image signature verification
- [Decision register](../design/decisions.md): accepted, superseded and open decisions
- [History](../HISTORY.md): releases and significant changes
- [Documentation index](../README.md): every document, by section

## Status to keep in mind

- Production qualification is pending. Default limits are placeholders for local checks, not measured capacity.
- Lens 1.6.0 is current. Images are published on Docker Hub. The crate is not published.
- Lens 1.6.0 embeddings have 768 dimensions and need Munarium Server 1.5.2 or later. The reranker also works with Server 1.5.1. See [Integration](integration.md) for Server and Matrix 1.6.0.
