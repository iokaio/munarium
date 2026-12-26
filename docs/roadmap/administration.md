<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Tenants and administration

## Tenant lifecycle

Operators would create, suspend, export and delete tenants through the API
and the console, and report each tenant's use.

**1.6 today.**
- **Tenant ID:** a column on each table, set by the credential a request
  uses: for example, `token:tenant:role` in `MUNARIUM_STATIC_TOKENS`.
- **Tenant routes:** the [REST reference](../../server/docs/api/rest.md)
  has no tenant management routes. The gRPC `AdminService` calls
  `CreateTenant`, `ListTenants` and `Usage` return `UNIMPLEMENTED`.
- **Usage:** reported through `/v1/reports/usage`.

**Proposal (M to L).**
- Tenant records with a name, status and settings.
- API and console operations to create, suspend and resume a tenant.
- Export a tenant's data in a documented format.
- Delete a tenant under the retention and [legal
  hold](data-protection.md#data-residency-legal-hold-and-erasure) rules.
- Usage reports per tenant that can feed chargeback.
- Implement the `AdminService` calls to match.

## Configuration as code

Operators would keep sources, collections, runbooks, roles and limits in
files under version control and apply them with review, instead of making
changes one by one.

**1.6 today.** Matrix assets are YAML documents applied through its API or
the console's Matrix editor. Server shapes, runbooks and collections are
created through the API or `mmctl`, not in the console. Nothing compares a
set of files with what is deployed.

**Proposal.**
1. A declarative bundle format covering Server and Matrix objects.
2. An `mmctl apply` command that shows a diff with `--dry-run`, applies
   changes in dependency order and is safe to repeat (M).
3. Later, a Terraform provider or a Kubernetes operator built on the same
   format (L).

**Recommendation:** start with step 2, which serves GitOps pipelines with
no new runtime component.

### Versioned configuration installation (SP1)

A reusable bundle declares compatible service versions, required resources
and the definitions to install. Check compatibility and permissions before
applying it. Show a dry-run diff and submit ordinary versioned definitions
through the same approval paths as individual edits. Reapplying an unchanged
bundle must leave the active definitions unchanged.

| Unit | What | Owner | Size | Depends on |
|---|---|---|---|---|
| SP1 | Version checks and reviewed installation of reusable configuration bundles | Server | S | Configuration as code |

## Events and webhooks

Other systems would learn about important changes without polling. Examples
are ServiceNow, Microsoft Teams, Slack and deployment pipelines.

**1.6 today.** No product sends notifications. The console's Needs
attention list shows problems only to someone looking at it.

**Proposal (M).** An event catalog, using the `event.name` codes from
the [telemetry profile](telemetry.md#1-one-log-format):
- ingest finished;
- index built, approved or promoted;
- build failed;
- Matrix source sync failed;
- certificate near expiry;
- a new Needs attention entry.

Events are delivered as CloudEvents to HTTPS endpoints:
- each delivery is signed with an HMAC shared-secret signature;
- failed deliveries are retried and then parked;
- deliveries are audited.

Payloads carry identifiers and status, never content.
