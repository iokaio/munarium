<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Resilience and operations

## Qualified high availability and disaster recovery

Each product would have stated recovery targets and a high-availability
setup tested on real clusters.

**1.6 today.**
- **Server:** has a [backup and point-in-time restore
  guide](../../server/docs/ops/backup-restore.md) for a CloudNativePG
  cell and for managed PostgreSQL, and a [clustering
  guide](../../server/docs/ops/clustering.md).
- **Cluster qualification:** the plan is written, but its runs are
  deferred until the planned work is code-complete and paid resources are
  approved.
- **Matrix:** has upgrade guides but no backup and restore guide for its
  store.
- **Lens:** keeps no state.

**Proposal.**
1. Publish recovery-point and recovery-time targets for each supported
   deployment design (S).
2. Write a Matrix backup and restore guide (S).
3. Run the cluster qualification plan for Server and Matrix with several
   replicas, including node loss, database failover and a timed restore
   drill from backup (L; needs approval of paid resources).
4. Document object store versioning and replication, which source
   documents and artifacts need (S).

### Coordinated recovery checks

**Proposal for the restore drill.** Record a recovery point an application
can compare with its own backup. Include Server database time and ledger
position, matching source and artifact versions, Matrix store and source
positions, and component versions. Mark unaligned copies explicitly.
Each operator retains control of their backups.

- Give the logical installation an opaque identity that survives a routine
  replica change. A separate clone or replacement must have a distinct
  identity. Advance a recovery epoch on restore or loss of continuity.
  Keep independent evidence outside the restored backup so an old epoch
  cannot appear current. Flag unknown continuity until reconciled.
- Return the installation identity, epoch and recovery reference to
  authorized consumers in a form they can compare with their own records.
  Test a restore to the same service version and address. A consumer must
  still be able to detect that earlier observations no longer apply.
- Exercise a planned pause and independently timed backups. Follow the
  [Server restore gates](../../server/docs/ops/backup-restore.md) and
  reconcile corrections already accepted by Server under the
  [Matrix rollback procedure](../../matrix/docs/ops/upgrade-1.6.md).
- Reconcile later denials, revoked grants and suspended applications
  against independently retained authority. Keep affected access closed
  if continuity is uncertain. Test an old token and a revoked identity.
- Let authorized clients check previously cited revisions. Exercise a
  missing artifact, a newer revision and an unchanged reference after a
  storage move. A denial must never disclose a restricted source.
- Record elapsed time, any loss interval, outstanding checks and the
  operator's release decision. Repeat the checks after failover.

For a [dedicated installation](deployment.md#dedicated-suite-per-tenant),
restore into isolation and verify the intended tenant, installation identity,
component endpoints, model and index versions, store ownership and backup
provenance before restoring traffic. Reject a backup for another installation
or a stale assignment. Prove that the former writer is fenced, old access
cannot resume and no other installation was rewound. Measure the loss
interval and recovery time independently. If a shared dependency was also
restored, identify and verify every affected installation.

## Zero-downtime upgrades

Operators would upgrade without an outage and know in advance whether an
upgrade will succeed.

**1.6 today.** Migrations are additive. The documented rollback is to
restore a pre-upgrade backup with its matching configuration. Whether
replicas of different versions can run side by side during a rolling
update is not stated for each release.

**Proposal.**
1. A compatibility rule that replicas of the previous minor version and
   the new one can run together during a rollout, with a CI test that runs
   both against one database (M).
2. A `preflight` command for each product that checks the configuration,
   pending migrations, the versions of the other products and free
   capacity, before any change is made (M).
3. CI that upgrades from each of the previous two minor versions with real
   data (M).
4. Helm hooks that run the preflight and migrations in order (S).

### Read-only capability report

The [release plan](PRIORITIES.md) schedules a first part of this proposal on
its own, ahead of the preflight commands that read it, so that an
application can check an installation before it relies on a capability. The
first part is the report and its permission, the
[installation identity and recovery epoch](#coordinated-recovery-checks) it
carries, and the catalogue of capability identifiers. The bounded checks,
the coverage of serving replicas and the comparison with a target release
follow with preflight.

**Proposal for preflight.** Provide a versioned Server report under a
dedicated permission that grants no evidence access, token issuance or
administrative changes. Scope it to the caller's tenant. Report observed
component versions, contract compatibility, enabled capabilities, revocation
enforcement, observation time and configuration revision. Distinguish
disabled, incompatible, unverified and unavailable states. Flag stale
observations. Exclude credentials, internal addresses, source names, user
details and other tenants' configuration.

Compare reports before and after upgrades, configuration changes and
restores. Test a missing optional component, Matrix version mismatch,
disabled revocation checks, mixed replica settings and an unauthorized
caller. A positive report cannot replace permitted and denied requests
against the actual source. Use the same status meanings in REST, gRPC
and the preflight command.

### Capability definitions and verification

**Proposed additions to preflight.** Publish a versioned catalogue of
stable capability identifiers, meanings, prerequisites, supported
operations, verification methods, status codes and deprecations. Give a
changed meaning a new incompatible version. A catalogue describes what a
release can do. The tenant report describes the observed installation.

Bind the report to the installation identity, recovery epoch, tenant,
catalogue version and observation window. Include the configuration and
serving replica set revisions, scoped to what the caller may know. Give
clients a cheap way to compare revisions and detect missed
[notifications](administration.md#events-and-webhooks). Mark partial
coverage and unknown observations explicitly.

| Question | Proposed evidence through Server |
|---|---|
| Does Matrix match? | Compare expected and observed contract identities per authorized connection. Distinguish an exact match, mismatch, unreachable service and unchecked pairing. Give the times and outcomes of the last structured check and evidence reference resolution. |
| Can the configured inference stage run? | Report availability by stage, required or preferred mode, time and outcome of the last bounded check and any fallback. Separate an absent optional Lens instance from a failed required stage. |
| Are all serving replicas consistent? | Report coverage of the current serving set, disagreement on configuration or revocation enforcement and any unchecked members. Never infer cluster success from a single response. Recheck on membership change. |

Provide bounded, operator-approved checks with fictional fixtures, timeouts,
rate limits and audit references. Keep execution permission separate from
report access. Test allowed, denied, incomplete and stale results. A read
of the report must never trigger ingestion, token issuance, an inference
charge or a change to a business record.

For a planned change, let an authorized consumer compare a versioned list
of requirements with the current report and a proposed target release.
Return known incompatibilities, missing information and checks that must
be repeated on site. A target release cannot prove the state of a future
deployment. Exercise the comparison offline using exported, scoped records.

## Multi-region active-passive deployment

A standby deployment in a second region would take over when the primary
region is lost.

**1.6 today.** Nothing describes running in more than one region.

**Proposal (L, after high availability is qualified).** Document and test
a warm standby:
- a PostgreSQL replica in the second region;
- replicated object stores;
- Server and Matrix in the standby region in read-only mode;
- a documented promotion and DNS failover procedure with a measured
  recovery time.

Active-active writes are out of scope, because the ledger's ordering
depends on one primary database.

**Additional qualification checks.** Exercise the loss of the busiest
availability zone with the database writer and active workers together.
Measure surviving capacity and acknowledged data continuity. Qualify a
regional promotion separately. Verify that the old writer remains blocked
through restart, record replication gaps across databases and object stores,
and recheck permissions, credentials and evidence references before opening.
Measure interruption until dependent reads and background work both recover.
Rehearse return to the original region as a second reviewed handover after
resynchronization. Report each untested failure scope explicitly.

## Sizing guide and performance baselines

Operators would choose node sizes and replica counts from published
numbers.

**1.6 today.** The [retrieval
sizing](../../server/docs/guides/retrieval-sizing.md) and [measuring
performance](../../server/docs/guides/measuring-performance.md) guides
explain how to calculate and measure. No reference sizes or published
baseline results exist.

**Proposal (M).** Define small, medium and large reference deployments
by corpus size, request rate and the number of Matrix sources. For each,
publish:
- CPU, memory and storage for Server, Matrix, Lens and PostgreSQL;
- measured throughput and latency from the existing benchmark tools.

Local runs can establish the method. Cloud runs need approval of paid
resources.

## Rate limits and quotas per tenant and application

One tenant or application would not be able to use up capacity shared with
others.

**1.6 today.**
- **Server:** limits concurrent requests per process through
  [admission](../../server/docs/ops/admission.md), and bounds model use through
  per-call output token ceilings, daily token caps on provider configurations
  and per-collection MCP generation policies.
- **Request limits:** nothing limits requests per tenant or per
  credential.
- **Ingest and storage:** no quotas.

**Proposal (M).**
- Rate limits and quotas per tenant and per credential: requests per
  minute, ingest bytes per day and stored bytes.
- Limits are shared across replicas through the database.
- Requests over a limit get 429 with `Retry-After`.
- The console shows each tenant's use against its limits.
- Admission stays as the per-process overload guard.

These quotas limit how much a tenant uses over time. [Server
limits](limits.md) cover how large one request, document or answer may be.
The higher limits proposed there depend on these quotas. Count every
[Code Mode](codemode.md) attempt, including failures.

For [bounded evidence reads](application-apis.md#bounded-evidence-reads),
count each query in a batch and each page against the caller's allowance.
Limit simultaneous work, rows, bytes, elapsed time and aggregate query cost.
Reserve capacity before starting a batch and account for work already done
on cancellation. Test that a slow or oversized batch cannot exhaust another
tenant's allocation across replicas. Publish safe refusal and retry guidance.
