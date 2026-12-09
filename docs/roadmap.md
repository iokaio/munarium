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

## Cloud service principals for Matrix data sources

Matrix is planned to reach data sources as a specific cloud principal in
1.7, chosen per source. Each source would name its principal through a
Matrix credential reference, so separate sources can run under separate
identities, each granted only the access its source needs. The
principal's secret, certificate or token file stays out of the source
definition.

### Azure

Microsoft Entra service principal authentication is planned first, for Azure SQL and SQL Server, Azure Database for PostgreSQL,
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

### AWS and Google Cloud

The same per-source model is planned for AWS and Google Cloud:

- **AWS.** A source would name an IAM role that Matrix assumes, starting
  from its own workload identity. Planned uses are IAM database
  authentication for Amazon RDS and Aurora PostgreSQL and MySQL, and S3
  document sources.
- **Google Cloud.** A source would name a service account that Matrix
  impersonates, starting from its own workload identity. Planned uses are
  IAM database authentication for Cloud SQL for PostgreSQL and MySQL, and
  Cloud Storage document sources.

**1.6 today.** The S3 document connector uses the identity of the Matrix
process: web identity, ECS task credentials, EKS Pod Identity or the EC2
instance role. Every S3 source in one Matrix deployment shares that
identity. The Cloud Storage connector uses the metadata server, GKE
Workload Identity Federation or a federated principal, and also accepts a
service account key per source through an `env:` or `file:` reference.
The database adapters use database logins.
[Object-store document sources](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/document-object-stores.md)

**Workaround.** Where S3 sources need separate access, run them in
separate Matrix deployments, each with its own role. For Cloud Storage,
give each source its own service account key reference.

## Cloud identity for Server deployments

Running Server on Azure, AWS or Google Cloud under a cloud identity is
planned for 1.7. Server would authenticate as its workload identity or a
named service principal, with no stored password or key, to:

- its PostgreSQL database: Microsoft Entra authentication for Azure
  Database for PostgreSQL, IAM database authentication for Amazon RDS and
  Aurora PostgreSQL, and IAM database authentication for Cloud SQL for
  PostgreSQL;
- its source and artifact stores;
- the model endpoint, when the endpoint accepts that identity (see
  [Microsoft Foundry model access](#microsoft-foundry-model-access)).

The identity can be a managed identity, Azure workload identity or an
Entra service principal with a certificate or client secret on Azure; an
IAM role through IRSA, EKS Pod Identity or an ECS task role on AWS; and a
service account through GKE Workload Identity Federation on Google Cloud.
Deployment guides and chart values for each cloud would accompany it.

**1.6 today.** The source and artifact stores already use cloud identity:
Azure Blob uses a system-assigned or user-assigned managed identity
(`MUNARIUM_AZURE_CLIENT_ID`), S3 uses the standard AWS credential chain
including IRSA and instance profiles, and Cloud Storage uses the metadata
server or a service account key reference. The database uses the password
in `MUNARIUM_DATABASE_URL`. Model endpoints use an optional bearer
credential. The [example AKS deployment](../server/deploy/terraform/example-aks/README.md)
uses workload identity for Blob storage; it is illustrative and has not
been applied end to end.

**Workaround.** Use a database login with only the grants Server needs,
supplied from the cloud's secret store, and rotate it there.

## Microsoft Foundry model access

An optional integration with Microsoft Foundry (formerly Azure AI Foundry)
for model access is planned for 1.7. Operators could point Server at
embedding, rerank and completion models deployed in their own Foundry
project. Server would authenticate with Microsoft Entra ID, using the
identity described in [Cloud identity for Server
deployments](#cloud-identity-for-server-deployments), or with a Foundry
API key supplied through a credential reference.

The integration would be off by default. Foundry embedding and rerank
models would use the existing governed inference path, with the same
enrolment, conformance probe, daily token budgets, outbound TLS rules and
audit as any other inference endpoint. Foundry completion models would be
a provider configuration like the existing hosted providers. Server would
send nothing to Foundry unless an operator configures it.

**1.6 today.** Server calls the operator's own model endpoints:
Anthropic, OpenAI, OpenRouter, native Ollama and `openai-compatible`
endpoints such as Lens. An `openai-compatible` endpoint accepts an
optional static bearer credential, not an Entra token.
[Inference endpoints](../server/docs/guides/inference-endpoints.md)

**Workaround.** Use Lens or another `openai-compatible` endpoint inside
your network.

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

## Microsoft Dynamics 365 connectors

Matrix connectors for Microsoft Dynamics 365 are planned for 1.7. The
Dynamics 365 apps store their data in three different places, each with
its own API, so the plan is three connectors rather than one per app.

| Connector | Dynamics 365 apps covered | Planned scope |
|---|---|---|
| Dataverse | Sales, Customer Service, Field Service, Contact Center and Project Operations, plus the Dataverse tables of Customer Insights | Read-only extraction of an allowlist of tables through the Dataverse Web API, with change tracking for incremental runs. Respects the security roles of the application user that Matrix signs in as. |
| Finance and operations | Finance, Supply Chain Management, Commerce and Human Resources | Read-only extraction of an allowlist of public data entities through the environment's OData endpoint, with bounded paging and schema checks. |
| Business Central | Business Central | Read-only extraction of an allowlist of API pages for the named companies through the Business Central API, with bounded paging. |

Each connector would read one approved environment and sign in with a
Microsoft Entra service principal (see [Cloud service principals for
Matrix data sources](#cloud-service-principals-for-matrix-data-sources)).
That principal is registered in Dynamics as an application user, or as a
Microsoft Entra application in Business Central, and granted read access
only to the tables or entities the source covers. Matrix would send no
writes or actions to Dynamics. Customer Insights data held outside
Dataverse, and Dynamics 365 Copilot features, are out of scope.

The connectors cover the Dynamics 365 cloud services only. On-premises
and earlier Dynamics ERP products are out of scope: Business Central
on-premises, Dynamics NAV, Dynamics AX, Dynamics GP and Dynamics SL.

**1.6 today.** Matrix has no Dynamics 365 connector at
`iokaio/munarium-matrix` revision `6c8468c`.
[Matrix adapter coverage](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/build-matrix.md)

**Workaround.** Copy the tables you need into a database Matrix already
reads, such as Azure SQL Database, and read it with the SQL Server
adapter. Or export them as CSV or JSONL snapshots with a landing manifest
to a file share or Azure Blob container, and read them with the landing
adapter.
[Landing adapter](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/build-matrix.md#landing)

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
