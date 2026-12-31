# Lens documentation

The [telemetry profile](../telemetry-profile.json) lists current log, metric and
request ID coverage. See `docs/reference/telemetry-profile.md` at the repository
root for the rules and examples.

Munarium Lens is the optional self-hosted embedding and reranking endpoint for
Munarium Server. Paths and commands start in `lens/` unless stated otherwise.
See the [Munarium documentation index](https://github.com/iokaio/munarium/blob/main/docs/README.md)
for other components. AI agents should start at the [AI-readable docs](ai/README.md).

## Start here

| Reader | Read in this order |
|---|---|
| Evaluator | [Lens README](../README.md), [Server compatibility and evaluation walkthrough](../README.md#using-lens-with-munarium-server), [Docker Hub README](../DOCKERHUB.md), [model runtime and model pair](design/model-runtime.md), [reranker evaluation](design/reranker-eval.md) |
| Operator | [Serving and diagnosis](operations/serving.md), [environment variables](guides/local-development.md#reference-backend), [scaling and rollback](operations/scaling.md), [verifying an image](guides/release.md#verify-an-image) |
| Developer or integrator | [Endpoint profile](reference/endpoint-profile.md), [Server provider configuration and binding](../README.md#using-lens-with-munarium-server), [local development](guides/local-development.md), [design plan](design/design-plan.md), [Contributing](../CONTRIBUTING.md) |
| Security reviewer | [Security policy](../SECURITY.md), [service authentication](operations/serving.md#service-authentication), [artifacts and offline serving](design/artifacts-and-serving.md), [replica membership and admission](design/replication.md), [third-party notices](../THIRD_PARTY_NOTICES.md) |
| Release reviewer | [Changelog](../CHANGELOG.md), [release guide](guides/release.md), [qualification and release receipts](design/qualification.md), [decision register](design/decisions.md), [history](HISTORY.md) |

## Getting started

The quick start lives outside `docs/`, in the files that GitHub and Docker Hub display.

- [Lens README](../README.md): what Lens is, a one-command local container, and model facts
- [Using Lens with Munarium Server](../README.md#using-lens-with-munarium-server): which Server versions work with Lens 1.6.0, a two-container Docker Hub evaluation, and the Server provider configuration and collection binding
- [Docker Hub README](../DOCKERHUB.md): image variants, service configuration, signature verification and the Server versions each stage requires

## Guides

Task instructions for contributors and release maintainers. [Section index](guides/README.md)

- [Run Lens locally](guides/local-development.md): build, test, probe the reference and gte backends, set environment variables, and build images from source
- [Releasing Lens](guides/release.md): rehearse and publish a Docker Hub release, and verify image signatures and attestations

## Reference

Facts to look up while integrating. [Section index](reference/README.md)

- [Endpoint profile](reference/endpoint-profile.md): routes, request and response shapes, limits and the ordered refusal codes
- [Environment variables and defaults](guides/local-development.md#reference-backend): the configuration table in the local guide
- [Server compatibility table](../README.md#using-lens-with-munarium-server): Lens 1.6.0 embeddings need Server 1.5.2 or later; the reranker also works with Server 1.5.1
- [Pinned model manifests](design/gte-manifests): the four JSON manifests compiled into the binary

## Operations

Runbooks for running Lens as a service. [Section index](operations/README.md)

- [Serving and diagnosis](operations/serving.md): service bearer, model-backed startup, readiness checks and failure diagnosis
- [Scale, drain and roll back](operations/scaling.md): the procedure to qualify for adding, draining and restoring workers
- [Upgrade from 1.5 to 1.6](operations/upgrade-1.6.md): HTTPS by default, the plaintext opt-out, readiness version and rollback

## Security

- [Security policy](../SECURITY.md): private vulnerability reporting and the security boundary
- [Service authentication](operations/serving.md#service-authentication): the pool bearer, TLS placement and rotation
- [Artifacts and offline serving](design/artifacts-and-serving.md): manifest verification before any model loads

## Release

- [Changelog](../CHANGELOG.md): changes by version
- [Releasing Lens](guides/release.md): the release workflow and image verification
- [Qualification and release receipts](design/qualification.md): the evidence a production release requires

## Design and decisions

Why Lens is built as it is; these pages also serve as the concept documentation. [Section index](design/README.md)

- [Design and implementation plan](design/design-plan.md): responsibilities, milestones LENS-0 to LENS-3, work packages and open decisions
- [Decision register](design/decisions.md): each accepted, superseded and open decision with its owner
- [Model runtime and model pair](design/model-runtime.md): the gte models, ONNX Runtime, served names and manifest digests
- [Artifacts and offline serving](design/artifacts-and-serving.md): manifest contents, model identity and startup verification
- [Replica membership and admission](design/replication.md): worker states, queue bounds and tenant placement
- [Qualification and release receipts](design/qualification.md): receipt definitions and the workspace exercise
- [Reranker evaluation](design/reranker-eval.md): the historical CPU pilot behind the model decisions

## History

- [History](HISTORY.md): the current state of the code and docs, and each significant effort and release
- [Reorganisation map](reorg-map.md): old and new paths from the December 2026 reorganisation, and files kept in place

## AI-readable docs

- [AI docs index](ai/README.md): concise, source-cited pages for agents that build against or modify Lens
