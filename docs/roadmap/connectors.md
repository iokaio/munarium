<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Matrix connectors

## SAP connectors

SAP OData (Open Data Protocol) is the only SAP connector planned for Matrix in 1.7.
SAP HANA and legacy SAP ECC are follow-on options.
[Matrix SAP connector design](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/design/sap-connectors.md)

| Connector | Stage | Scope |
|---|---|---|
| SAP OData | First proof-of-concept deliverable | One approved endpoint and an entity-set allowlist. Read-only extraction, bounded paging, schema checks, and controlled evidence publication. Add interactive query support only when explicitly implemented and tested. |
| SAP HANA | Follow-on option | A separate connector for approved reporting or calculation views where the customer permits database access. Qualify database privileges and business authorization separately. |
| Legacy SAP ECC | Follow-on option | Use approved Gateway/OData services where available. Scope an RFC/BAPI connector only for a demonstrated requirement and operations verified as read-only. |

**1.6 today.** Matrix has no SAP connector at `iokaio/munarium-matrix`
revision `6c8468c`. The `msgraph` connector uses OData for Microsoft Graph.
[Matrix adapter coverage](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/build-matrix.md) ·
[Microsoft Graph connector](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/msgraph.md)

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

## Ship the Microsoft Graph, Google Drive and Box connectors

**1.6 today.** Matrix contains connectors for Microsoft Graph (SharePoint
and OneDrive), Google Drive and Box, about 18,000 lines with their tests.
They are not registered with the server, so they cannot be used, and the
Matrix README calls them unregistered libraries
([architecture Matrix item 6](architecture.md#6-three-connectors-are-built-and-tested-but-not-shipped)).
SharePoint and OneDrive are the most requested document sources in
Microsoft-based organizations.

**Proposal (M).**
- Move the three connectors onto the shared identity and transport crates
  ([architecture Matrix items 1 and
  2](architecture.md#1-no-shared-cloud-identity-layer-and-identity-is-per-process)).
- Qualify each against a test tenant.
- Register them, with permission mapping (next item), and document each.
  SharePoint and OneDrive come first.

## Source permissions carried into Server

Enterprise search is trusted only if a user sees what they could see in
the source system, and no more.

**1.6 today.**
- **Mapped sources.** Matrix maps source permissions for some connectors.
  The Confluence connector reads space permissions and page restrictions,
  and maps Atlassian users and groups to Server access classes through
  `spec.aclMapping`. Unmapped principals can be skipped.
  [Confluence ACL coverage](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/confluence.md#acl-coverage-and-lag)
- **Lag and gaps.** Withdrawn permissions can take up to a full
  reconciliation cycle to reach Server. Role-derived permissions, public
  links and organization-wide sharing links are outside coverage.
- **Whole-source classes.** Object store and folder sources give every
  document one class, set by `spec.sourceClass`.
  [Object-store sources](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/document-object-stores.md)

**Proposal (M to L).**
- **Every connector.** Each connector that can read permissions maps them,
  with SharePoint, OneDrive, Google Drive and Box first.
- **Shared model.** One permission model for all connectors: source users
  and groups → directory groups → Server access classes. It uses the same
  directory groups as [directory provisioning](identity.md#directory-provisioning),
  so a person's source rights and Server rights come from one place.
- **Faster withdrawal.** Permission removals are applied from change
  notifications where the source offers them, not only on the next full
  scan. The maximum lag is reported per source.
- **Coverage reports.** A report lists, per source:
  - permissions that could not be mapped;
  - documents held back because of them;
  - the oldest unapplied change.
- **Conformance tests.** A test per connector shows that a user without
  source access gets no hits, no citations and no evidence from that
  document.

## Business application connectors

**1.6 today.** No connectors exist for ServiceNow, Salesforce, Jira or
Zendesk.

**Proposal.** Read-only document connectors that bring in:
- knowledge articles, resolved tickets and cases;
- issues and their comments;
- linked attachments.

Each one carries source permissions, and records a date and source
reference in every document. For structured reporting, the same systems
can be read as Matrix data sources where they offer a query API.

| Connector | First scope | Size |
|---|---|---|
| ServiceNow | Knowledge base and resolved incidents | M |
| Salesforce | Knowledge articles, cases and opportunities | M |
| Jira | Issues and comments in allowed projects | M |
| Zendesk | Help center articles and solved tickets | S to M |

They depend on the shared identity and transport crates.

## Mail and messages

**1.6 today.** No connectors exist for Exchange, Gmail, Microsoft Teams or
Slack messages.

**Proposal (M each).** Opt-in connectors for named mailboxes, channels and
shared folders only, never whole tenants:
- shared Exchange and Gmail mailboxes;
- Teams channels;
- Slack channels.

Messages are grouped into threads as documents, with sender and date
metadata. Personal mailboxes and direct messages are out of scope.
Retention and [legal hold](data-protection.md#data-residency-legal-hold-and-erasure)
rules apply.
