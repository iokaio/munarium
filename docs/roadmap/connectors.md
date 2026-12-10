<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Matrix connectors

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
Matrix data sources](identity.md#cloud-service-principals-for-matrix-data-sources)).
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
