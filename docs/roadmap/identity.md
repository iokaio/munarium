<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Identity and access

## Cloud identity for Server deployments

Running Server on Azure, AWS or Google Cloud under a cloud identity is
planned. Server would authenticate as its workload identity or a
named service principal, with no stored password or key, to:

- its PostgreSQL database: Microsoft Entra authentication for Azure
  Database for PostgreSQL, IAM database authentication for Amazon RDS and
  Aurora PostgreSQL, and IAM database authentication for Cloud SQL for
  PostgreSQL;
- its source and artifact stores;
- the model endpoint, when the endpoint accepts that identity (see
  [Microsoft Foundry model access](models.md#microsoft-foundry-model-access)).

Supported cloud identities per platform:
- **Azure:** a managed identity, Azure workload identity or an Entra service
  principal with a certificate or client secret.
- **AWS:** an IAM role through IAM Roles for Service Accounts (IRSA), EKS Pod
  Identity or an ECS task role.
- **Google Cloud:** a service account through GKE Workload Identity Federation.

Deployment guides and chart values for each cloud would accompany it.

**1.6 today.** The source and artifact stores already use cloud identity:
- **Azure Blob:** system-assigned or user-assigned managed identity
  (`MUNARIUM_AZURE_CLIENT_ID`).
- **Amazon S3:** the standard AWS credential chain, including web-identity
  federation (IRSA) and instance profiles.
- **Google Cloud Storage:** the metadata server or a service account key
  reference.

The database uses the password in `MUNARIUM_DATABASE_URL`, and model endpoints
use an optional bearer credential. The [example AKS deployment](../../server/deploy/terraform/example-aks/README.md)
uses workload identity for Blob storage; it is illustrative and has not
been applied end to end.

**Workaround.** Use a database login with only the grants Server needs,
supplied from the cloud's secret store, and rotate it there.

## Cloud service principals for Matrix data sources

Matrix is planned to reach data sources as a specific cloud principal,
chosen per source. Each source would name its principal through a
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
[SQL Server adapter](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-adapter-sqlserver/src/lib.rs#L173-L194) ·
[PostgreSQL adapter](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-adapter-postgres/src/lib.rs#L56-L67) ·
[MySQL adapter](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-adapter-mysql/src/lib.rs#L61-L73)

The Cosmos DB adapter and Azure Blob document connector support managed
identity and workload identity. Their connector authentication modes
have no option for a service principal secret or certificate.
[Cosmos DB identity](../../matrix/docs/adapters/cosmos.md#identity-and-egress) ·
[Azure Blob document sources](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/document-object-stores.md#L73-L86) ·
[Azure Blob document connector authentication](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-docsource-objstore/src/auth/azure.rs#L13-L62)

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
[Object-store document sources](../../matrix/docs/adapters/document-object-stores.md)

**Workaround.** Where S3 sources need separate access, run them in
separate Matrix deployments, each with its own role. For Cloud Storage,
give each source its own service account key reference.

## Direct sign-in for the console

**1.6 today.** Operators sign in through an identity-aware proxy
(OpenID Connect (OIDC) through oauth2-proxy), or with the emergency
break-glass token. Server verifies the proxy's ID token and maps it to an
operator, tenant and role.

**Proposal (M).**
- OIDC sign-in built into Server, using the authorization code flow with
  Proof Key for Code Exchange (PKCE), so a deployment needs no separate
  proxy. The proxy route stays supported.
- Organizations that use Security Assertion Markup Language (SAML) 2.0
  connect through their identity provider's OIDC support, for example
  Microsoft Entra ID, Okta or Keycloak, rather than through SAML built into
  Server.

## Directory provisioning

**1.6 today.** Operators are mapped to tenants and roles in configuration.
Nothing adds or removes them automatically when someone joins or leaves
the organization.

**Proposal (M).**
- A System for Cross-domain Identity Management (SCIM) 2.0 endpoint for users
  and groups. Removing a user ends their console sessions at once and is
  audited.
- Directory groups map to roles (see the next item).
- Bind accounts to a verified issuer and stable subject. Preserve audit
  history on provider changes. Test reused email addresses, incomplete
  memberships, duplicate events and an older update arriving after
  removal. Stale information must never reinstate a grant.
- Measure delivery delay separately from enforcement across replicas.
  Show the last successful reconciliation. Hold dependent actions if
  membership cannot be verified within the configured time.

## Custom roles and two-person approval

**1.6 today.** API credentials have one of three roles: `ro`, `rw` or
`mgmt`. Console operators have a fixed role. Console writes are reviewed
and bound to a decision ID, but one operator can approve their own
change.

**Proposal (M).**
- Roles defined as named sets of permissions, with directory groups
  mapped to them.
- A setting that requires a second operator to approve destructive or
  high-impact actions, with both approvals in the audit. Examples are
  deleting a source, promoting an index and changing sign-in settings.

## Application credential lifecycle

**1.6 today.** Applications use one of two kinds of credential:
- **Static tokens:** listed in `MUNARIUM_STATIC_TOKENS` or a file, with no
  expiry.
- **Capability tokens:** signed with a shared HMAC-SHA256 (HS256) secret,
  valid for one hour by default and 24 hours at most. Issuing one is
  audited. Revocation is checked only when
  `MUNARIUM_TOKEN_REVOCATION_CHECK=true`, and the default is off.

**Proposal (M).**
- Registered applications with scoped, expiring keys stored only as
  hashes. Rotation allows an overlap period, and a last-used time is
  recorded.
- Capability tokens signed with asymmetric keys that have key IDs and can
  be rotated.
- Revocation checking on by default.
- Applications that run in a cloud can sign in with their [workload
  identity](#cloud-identity-for-server-deployments) instead of holding a
  key.

### Delegated access and scheduled work

**Proposed requirements for the application credential lifecycle.** In 1.6 an application authenticates
the user and requests a token through a
[management credential](../../server/docs/security-posture.md#4-capability-tokens-what-they-are-and-what-they-are-not).
A reporting application should be able to request a brief, read-only
grant without acquiring general management rights.

- Bind each registered caller to a tenant, eligible subjects or groups,
  permitted operations, clearance, compartments, runbooks and a maximum
  lifetime. Verify who may represent whom. A user ID alone cannot establish
  delegation. Limit grants to the intersection of the registration,
  current subject authority and requested purpose. Refuse wider requests.
- Give unattended work a distinct service identity, accountable owner,
  explicit scope and review or expiry date. Identify the calling workload
  separately. Suspension or overdue review stops renewal and subsequent
  reads. Never silently switch a scheduled report to its owner's identity.
- Let callers inspect and revoke only their own grants. Reconcile an
  uncertain issue or revocation by operation ID without returning bearer
  values in reports. Expose equivalent results and refusal reasons
  through REST and gRPC, with client conformance checks.
- Correlate tenant, caller, subject, principal type, purpose, authorization
  revision, issuance, use, denial and revocation in restricted audit using
  the [request ID](telemetry.md). Preserve attribution across key rotation.
  Keep credentials and identity details out of ordinary diagnostics.

**Acceptance checks.** Issue a read for a permitted user and a separate
scheduled report. Refuse another tenant, an unapproved subject, a wider
scope and a suspended service identity. Revoke a valid grant before expiry
and verify the next use is refused on every serving replica. Distinguish
revocation from natural expiry. Repeat during renewal, failover and
[recovery](operations.md#coordinated-recovery-checks). Verify an existing
search session cannot retain a removed clearance.

**Open decisions.** Specify acceptable delegation proofs and the maximum
enforcement delay when the directory is unreachable. Preserve the
[additional limits for agent runs](agentic.md#ag-03-agent-identity-and-credential-broker).
