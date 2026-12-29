<!-- SPDX-License-Identifier: Apache-2.0 -->
# Server plan for resolving the evidence behind a draft

**Accepted for M1 only · 29 December 2026**

M1 covers a written walkthrough of one fictional case. Implementation and later milestones require separate decisions.

The Server coordinator owns the read examples and compatibility checks in the [master plan](https://github.com/iokaio/munarium-platform/blob/main/docs/planning/master.md). The two applications must be able to cite the same fictional record and recognize when they cannot rely on it. Start with existing public reads. Keep service authorization, retention, agent state and service operations in Server. A read grants no authority to queue a draft.

## M1 · Walk through one public client case

Use [suite source at 6ef82c6](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/README.md) and the [Clients 1.6 compatibility record](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/clients/compatibility.json#L1-L46) as planning references. Keep the released 1.6 behavior distinct from [1.7 row changes](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/server/docs/design/evidence-pages-1.7.0.md#L4-L69). These are expected observations. Verify build, image and fixture digests before reporting an execution.

**S1** uses tenant Birch with identifier `workshop-a`. The [Platform example](https://github.com/iokaio/munarium-platform/blob/main/docs/planning/platform.md) concerns procedure P7 at business revision 12. Its supporting citation is `[evidence/ev-52b58e0a52c64723b56013647b49d28d#P7]`. Assume one complete sealed CSV row keyed by `procedure_id` with value `P7` and procedure text `Inspect weekly`. Use simple text without nulls or embedded line breaks. No caller must create or seal evidence for the walkthrough.

1. Use HTTPS REST and current tenant authority for `evidence_read`. Bind the caller to the token subject. Check [access constraints](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/server/docs/security-posture.md) and reject a conflicting asserted identity.
2. Resolve the [manifest and row](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/clients/docs/guides/evidence.md#L7-L41). For the ID above, expect `GET /v1/evidence/{id}` to return a committed manifest. Record tenant, artifact ID, source, applicable contract or provider version, policy version, logical and artifact hashes, completeness, replay level, available snapshot data and observation time. The [manifest](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/server/src/munarium-core/src/evidence.rs#L356-L386) distinguishes result identity from stored bytes. A JSON page cannot verify the stored-byte digest.
3. Expect `GET /v1/evidence/{id}/rows?from=0&limit=1` to return P7, offset zero, total one and no further page. Match by key. Refuse inconsistent, missing, incomplete or unsupported data. Recheck access on each read.
4. Before the [application commit](https://github.com/iokaio/munarium-platform/blob/main/docs/planning/apps.md), repeat the required reads under current authority and compare the approved bindings. The application owns the business revision and current local grants. A sealed artifact can survive an upstream edit. Observation time cannot substitute for a required source snapshot.

**Boundary.** Token revocation checks are [optional](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/server/docs/security-posture.md). Two successful reads cannot guarantee immediate upstream withdrawal detection or make a later application transaction atomic with Server. Use an explicit rule for acceptable evidence age and authority in the fictional case. If the application needs stronger guarantees than it can establish, leave the queue empty and report the gap. No new endpoint or SDK is a prerequisite for S1.

## Verification and failure handling

| Case | Expected result from the consumer |
|---|---|
| Complete matching read | Return the citation, applicable version information, observed time and stated limits. Keep the queue decision local. |
| Wrong tenant, missing or expired authority, insufficient clearance or compartments | Stop on 401, 403 or tenant-local 404. Record a protected reason without exposing restricted details. Never fall back to cached permission. |
| Pending artifact or integrity error, purge, malformed page, missing key or inconsistent totals | Stop on 409, 410, malformed content or unexpected structure. Preserve the failure category. Never treat a partial row as evidence. |
| Changed evidence, lost access between reads, missing required time reference or timeout | Withhold the write. Retry only safe transient reads under the same pins and current authority. Reassess changed inputs before another decision. |
| Reply lost after application commit | The application looks up the original operation. A new Server read cannot resolve whether a queue write occurred. |

Compare the [REST handlers](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/server/src/munarium-server/src/evidence_routes.rs#L116-L182) with the [full gRPC interface](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/server/docs/api/grpc.md#L47-L54). Record [older client limitations](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/clients/docs/guides/evidence.md#L71-L114) explicitly. Keep search index versions, ledger sequence numbers and application revisions distinct. S1 requires neither search, ledger access nor an agent worker.

## Conditional work after M1

- **M2.** Review the shared identity and approval decision under the [hub decision process](https://github.com/iokaio/munarium-platform/blob/main/GOVERNANCE.md#decisions) required by [D9](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/docs/roadmap/agentic.md#L52-L66). Pin inputs, expected outcomes, prior reader support, test owners and effort limits. Defer any library until an owner, independent build, licensing, versioning and support model are agreed.
- **M3-S.** After separate approval, verify S1 and the failure table through supported clients. Include the generated API, older interfaces and [Python evidence packaging](https://github.com/iokaio/munarium/blob/6ef82c64197e9af86219221732b5bb15247ba5c9/clients/python/src/munarium_client/evidence_package/_reads.py#L86-L123). Test withdrawal across page reads. Keep mixed replicas and 1.7 null versus empty text in a separate compatibility check. Report exact revisions, observed results, skipped checks and differences to Apps and Platform.
- **M4.** Help both consumers reproduce the same inputs. Keep the independent team's instructions public. Verify that access failures and changed pins produce the expected [C1–C7 outcomes](https://github.com/iokaio/munarium-platform/blob/main/docs/planning/platform.md#the-shared-cases). Leave application recovery with its owner.
- **M5.** Return the measured integration effort and maintenance implications. Price any service extension separately. A new guarantee about current grants, source revisions or distributed transactions requires a separate decision.

Preserve Rust, Python, .NET and Java clients, protocol compatibility, Matrix's pinned contract and readers, Lens, Demo, optional MCP access and independent publishing. Inventory imports, generated bindings and downstream builds before changing any package. Prepare readers before writers. On disagreement, pause the affected claim and restore the last verified compatible read path. Never restore access by weakening a permission check or replaying a write.
