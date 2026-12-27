<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Resilience and operations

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
