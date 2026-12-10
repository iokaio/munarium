<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Cloud identity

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
  [Microsoft Foundry model access](models.md#microsoft-foundry-model-access)).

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
credential. The [example AKS deployment](../../server/deploy/terraform/example-aks/README.md)
uses workload identity for Blob storage; it is illustrative and has not
been applied end to end.

**Workaround.** Use a database login with only the grants Server needs,
supplied from the cloud's secret store, and rotate it there.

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
