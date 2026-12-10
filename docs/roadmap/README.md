<!-- SPDX-License-Identifier: Apache-2.0 -->
# Munarium 1.7 roadmap

Planned 1.7 changes, grouped by category. Each item describes the planned
change, what 1.6 does today and a workaround for 1.6 where one exists.

| Category | Scope | Items |
|---|---|---|
| [Code organization](architecture.md) | Structural changes in Server, Matrix and Lens that make later changes easier. | [Shared problems](architecture.md#problems-shared-by-all-three) · [Server](architecture.md#server) · [Matrix](architecture.md#matrix) · [Lens](architecture.md#lens) |
| [Telemetry and logging](telemetry.md) | One log format, request ID, metric convention and optional trace export across Server, Matrix and Lens. | [1.6 today](telemetry.md#16-today) · [Proposal](telemetry.md#the-proposal) · [Work units](telemetry.md#work-units) · [Decisions needed](telemetry.md#decisions-needed) |
| [Deployment and distribution](deployment.md) | How Server, Matrix and Lens are deployed and obtained. | [Several Matrix deployments per Server](deployment.md#several-matrix-deployments-per-server) · [Cloud marketplace listings](deployment.md#cloud-marketplace-listings) |
| [Cloud identity](identity.md) | How Server and Matrix authenticate to cloud resources. | [Cloud identity for Server deployments](identity.md#cloud-identity-for-server-deployments) · [Cloud service principals for Matrix data sources](identity.md#cloud-service-principals-for-matrix-data-sources) |
| [Model access](models.md) | How Server reaches AI models. | [Microsoft Foundry model access](models.md#microsoft-foundry-model-access) |
| [Matrix connectors](connectors.md) | New data sources for Matrix. | [SAP connectors](connectors.md#sap-connectors) · [Microsoft Dynamics 365 connectors](connectors.md#microsoft-dynamics-365-connectors) |
| [Operator console](console.md) | Changes to the Server operator console. | [Built-in console help](console.md#built-in-console-help) |
| [Dependency maintenance](maintenance.md) | Library and dependency updates. | [Token validation library update](maintenance.md#token-validation-library-update) |

The [cloud marketplace analysis](../marketplaces.md) is the detailed
proposal behind the marketplace listings item.
