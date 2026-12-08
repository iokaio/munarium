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
[SQL Server adapter](https://github.com/iokaio/munarium-matrix/blob/8034d4d8882e298d723802c6f30237a3aa35b0e6/src/munarium-matrix-adapter-sqlserver/src/lib.rs#L173-L194) ·
[PostgreSQL adapter](https://github.com/iokaio/munarium-matrix/blob/8034d4d8882e298d723802c6f30237a3aa35b0e6/src/munarium-matrix-adapter-postgres/src/lib.rs#L56-L67) ·
[MySQL adapter](https://github.com/iokaio/munarium-matrix/blob/8034d4d8882e298d723802c6f30237a3aa35b0e6/src/munarium-matrix-adapter-mysql/src/lib.rs#L61-L73)

The Cosmos DB adapter and Azure Blob document connector support managed
identity and workload identity. Their connector authentication modes
have no option for a service principal secret or certificate.
[Cosmos DB identity](https://github.com/iokaio/munarium-matrix/blob/8034d4d8882e298d723802c6f30237a3aa35b0e6/docs/adapters/cosmos.md#identity-and-egress) ·
[Azure Blob document sources](https://github.com/iokaio/munarium-matrix/blob/8034d4d8882e298d723802c6f30237a3aa35b0e6/docs/adapters/document-object-stores.md#L73-L86) ·
[Azure Blob document connector authentication](https://github.com/iokaio/munarium-matrix/blob/8034d4d8882e298d723802c6f30237a3aa35b0e6/src/munarium-matrix-docsource-objstore/src/auth/azure.rs#L13-L62)

For 1.6, use a database login with only the grants the source needs and
supply its connection string through a Matrix credential reference.
For Cosmos DB or Azure Blob document sources, use managed identity or
workload identity.
