<!-- SPDX-License-Identifier: Apache-2.0 -->
# Munarium 1.7 roadmap

## Several Matrix deployments per Server

Support for managing several separate Matrix deployments from one Server
and console is planned for 1.7.

In 1.6, `MUNARIUM_MATRIX_BASE_URL` selects one Matrix deployment. For a
role-split deployment, `MUNARIUM_MATRIX_CONTROL_URL` selects the control
address of that same Matrix.

For 1.6, configure database data sources and document sources such as
Confluence together in one Matrix deployment.

## Service principal authentication for Matrix data sources

Microsoft Entra service principal authentication is planned for 1.7,
starting with Azure SQL and SQL Server, Azure Database for PostgreSQL,
and Azure Database for MySQL. The planned connection uses client
credentials with a client secret or certificate supplied through a Matrix
credential reference. Keep the credential out of the source definition.

In 1.6, the SQL Server adapter uses the SQL login in an ADO.NET or JDBC
connection string. The PostgreSQL and MySQL adapters use the database
login in their connection URLs.
[SQL Server adapter](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/src/munarium-matrix-adapter-sqlserver/src/lib.rs#L173-L194) ·
[PostgreSQL adapter](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/src/munarium-matrix-adapter-postgres/src/lib.rs#L56-L67) ·
[MySQL adapter](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/src/munarium-matrix-adapter-mysql/src/lib.rs#L61-L73)

The Cosmos DB adapter and Azure Blob document connector support managed
identity and workload identity. Their connector authentication modes
have no option for a service principal secret or certificate.
[Cosmos DB identity](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/adapters/cosmos.md#identity-and-egress) ·
[Azure Blob document sources](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/adapters/document-object-stores.md#L73-L86) ·
[Azure Blob document connector authentication](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/src/munarium-matrix-docsource-objstore/src/auth/azure.rs#L13-L62)

For 1.6, use a database login with only the grants the source needs and
supply its connection string through a Matrix credential reference.
For Cosmos DB or Azure Blob document sources, use managed identity or
workload identity.

## SAP connectors

SAP OData is the only SAP connector planned for Matrix in 1.7.
SAP HANA and legacy SAP ECC are follow-on options.
[Matrix SAP connector design](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/design/sap-connectors.md)

| Connector | Stage | Scope |
|---|---|---|
| SAP OData | First proof-of-concept deliverable | One approved endpoint and an entity-set allowlist. Read-only extraction, bounded paging, schema checks, and controlled evidence publication. Add interactive query support only when explicitly implemented and tested. |
| SAP HANA | Follow-on option | A separate connector for approved reporting or calculation views where the customer permits database access. Qualify database privileges and business authorization separately. |
| Legacy SAP ECC | Follow-on option | Use approved Gateway/OData services where available. Scope an RFC/BAPI connector only for a demonstrated requirement and operations verified as read-only. |

**1.6 today.** Matrix has no SAP connector at `iokaio/munarium-matrix`
revision `3cd27ae`. The `msgraph` connector uses OData for Microsoft Graph.
[Matrix adapter coverage](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/adapters/build-matrix.md) ·
[Microsoft Graph connector](https://github.com/iokaio/munarium-matrix/blob/3cd27aee64954b9b799a0664513cde3c0f0ff1ef/docs/adapters/msgraph.md)

**Workaround.** Where an existing adapter applies, use the landing
adapter for extracts or a supported database adapter to read from a replica.

## Cloud marketplace listings

Listing Munarium on the AWS Marketplace, the Microsoft commercial marketplace
(Azure) and Google Cloud Marketplace is under analysis for 1.7. The proposal
is one free listing per cloud: Server always installed, with Matrix and Lens
CPU as optional components. It would use an Azure Kubernetes application, an
AWS container product with Helm delivery and a Google Terraform Kubernetes app.
The charts need an external database mode, install-time TLS and secrets, a
Lens chart and an umbrella bundle first. Seller onboarding and cloud
qualification need separate maintainer decisions and approval of paid
resources. See [Cloud marketplace listings](marketplaces.md).

**1.6 today.** No listing exists. Install from the Docker Hub images and the
Server and Matrix Helm charts in their repositories.

## Built-in console help

Built-in console help is planned for 1.7. Server would bundle the guides
and serve them as console pages, with a topic index and search. Operators
could use the help without access to GitHub.

**1.6 today.** The console provides per-page purpose lines, links to the
version-pinned GitHub docs, login help, and explanatory empty and refused
states.

## Token validation library update

Move Server and Matrix from jsonwebtoken 9.3.1 to the current 10.x release
and require typed `exp` and `nbf` claims when validating operator ID tokens,
with tests that refuse wrongly typed time claims. Update the `rsa` crate used
by the document-source connectors once a stable patched release exists.

Server and Matrix are intended to run on private networks without public
internet exposure.
