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

For the proposed [dedicated deployment](deployment.md#dedicated-suite-per-tenant),
check the reservation before creating, resuming or importing a tenant.
Record the operator, reason, prior revision and result. Reject a conflicting
second tenant even when two requests arrive together. Suspension and
credential rotation preserve the reservation. Retire the old mapping only
after access, pending work, data disposition and holds are reconciled.

### Recovering a tenant operation

For each proposed change, require an operation ID and expected tenant
revision. Keep a stable tenant identity through renames and suspension.
Return a scoped receipt with the installation, tenant, prior and resulting
revisions, status and outstanding work. Allow an authorized operator to
retrieve the outcome after a lost reply. Reject conflicting retries and
stale approvals. A stop during setup takes precedence over older work.
Resumption requires fresh checks. An old queued request cannot become
valid again when the tenant resumes.

Keep retirement separate from deletion. Account for credentials, active
jobs, dependent services, evidence, exports, replicas and backup expiry.
Record remaining holds, responsible owners and disposition receipts.
A restored backup must reconcile later stops, moves and deletions before
serving. Test a lost creation reply, concurrent suspension, a resumed stale
job and retirement with a held copy. Verify neighboring tenants remain
isolated and a retired identity is never reassigned.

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

**Proposed consumer handoff for SP1.** Accept a versioned requirement
sheet listing logical resources, capability versions, fields, freshness,
audience and expected checks. Exclude credentials, source addresses and
business data. Compare it with approved definitions and report gaps before
any change. Only a separately authorized operator can apply a reviewed
bundle. Return a machine-readable receipt with the request reference,
tenant, approved resource aliases and versions, revision, unresolved
requirements and decision reference. Repeating a request must not repeat
an approval. A receipt grants no access.

Offer stable links to the relevant console review or diagnostic page.
Accept only an approved destination and opaque context reference. Check
sign-in, tenant and role again, including with a shared identity provider.
Reject expired context and cross-tenant navigation. Carry no session,
credential or evidence in a link. Allow manual lookup by reference.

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

**Proposed change notifications.** Let authorized subscribers learn when
component versions, capabilities, approved bindings, source availability,
policy, revocation settings, serving membership or recovery state change.
Provide a tenant-scoped event ID, ordering cursor, affected scope, revision
and recovery epoch. Restrict subscriptions and delivery to authorized
scopes. Avoid disclosing unrelated tenants, topology or source names.

Use events to invalidate prior observations. Consumers can compare the
current [capability report](operations.md#read-only-capability-report)
after a gap or without a webhook. Test duplicates, delayed delivery, missed
events, a consumer restart and a restore that resets a local sequence.
Recheck before treating a capability as available.

### Changes to evidence already used

**Proposal for event delivery.** Let authorized consumers request a
bounded comparison for a reviewed scope after a missed notification.
Report the interval covered, checkpoint, recovery epoch, opaque reference
and revision when permitted. Distinguish unchanged, changed, incomplete
and unavailable comparisons. Apply current access before returning any
reference. Never expose the existence of a denied source through counts
or a change notice.

Test a correction to an older revision, a newly matching row for a prior
empty result, changed query membership, lost access and cursor expiry
after restore. When exact membership comparison is unavailable, report
the limitation and require a fresh authorized query. Events carry no
document content and confer no read access.
