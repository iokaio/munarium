<!-- SPDX-License-Identifier: Apache-2.0 -->
# Compliance readiness worklist

Use this worklist to plan an assessment of a named deployment. The SOC 2,
ISO/IEC 27001 and ISO/IEC 42001 topics below are candidate mappings for an
independent assessor to review. The control criteria and standard editions,
assessed entity and service boundary, operating period, evidence retention and
assessment budget are open. Each row needs a named owner, a confirmed
applicability decision and a review date. The roles describe who would supply
evidence once the boundary is agreed. [Readiness proposal](../design/competitive-alignment.md#4-compliance-turn-engineering-evidence-into-a-readiness-record)

## Server and deployment worklist

| Candidate topic and applicability to confirm | Evidence role | Repository design and verification evidence | Operating evidence for the assessed period |
|---|---|---|---|
| SOC 2 logical access and ISO/IEC 27001 identity and access. Include the identity provider, gateway and token broker for a managed deployment. | Deployment identity and access owners and Server operator | The deployment authenticates users and asserts their identity. Server enforces tenant scoping, capability scopes, clearance and compartments. Capability token deny-list checks require `MUNARIUM_TOKEN_REVOCATION_CHECK=true`. [Security posture](../security-posture.md) · [Authority audit](authority-audit.md) · [Revocation configuration](../../README.md#configuration-env-vars) | **Missing.** Deployment boundary and identity-provider configuration, access reviews, samples of issuance and removal, and a revocation test against the deployed setting. |
| SOC 2 and ISO/IEC 27001 audit and monitoring. Scope each enabled transport and its storage. | Server operator and audit owner | Native REST and gRPC interaction capture is best effort. If MCP is enabled, tool execution requires acknowledged durable PostgreSQL admission. Its additional interaction row is best effort. [MCP durable admission](../ops/mcp.md#durable-admission-a6) · [Interaction capture](../../src/munarium-server/src/middleware.rs) · [Interaction queue and writer](../../src/munarium-server/src/interactions.rs) | **Missing.** Samples of native capture and drop monitoring. Where MCP is enabled, collect admitted calls with their durable records and verify that admission failures refuse execution. |
| SOC 2 and ISO/IEC 27001 change control, secure development and incident response. Scope the release and incident processes for the service. | Release engineering and security response owners | CI defines repository gates. The validation guide defines qualification outcomes and receipts. The security policy defines private vulnerability reporting. [Repository CI](../../../.github/workflows/repo-hygiene.yml) · [Server CI](../../../.github/workflows/server-ci.yml) · [Validation receipts](../guides/validation.md#outcomes-and-receipts) · [Security policy](../../../SECURITY.md) | **Missing.** Approved change and deployment samples, review and remediation records, evidence of gate coverage over time, and incident exercise results. |
| SOC 2 and ISO/IEC 27001 confidentiality, retention and availability. Include backups, original files, evidence stores and downstream copies as applicable. | Data retention and recovery owners | The retention inventory tracks copies, removal modes and holds. The restore guide covers PostgreSQL and calls for separate handling of object storage. [Retention inventory](../ops/retention-inventory.md) · [Restore procedure](../ops/backup-restore.md) | **Missing.** Approved retention and hold schedules, purge and hold samples, and recovery drills that cover the actual database, object stores and downstream obligations. |
| ISO/IEC 42001 AI governance, evaluation, oversight and suppliers. Scope enabled inference, generation and external processing. | AI-system, provider and oversight owners | Server documents model evidence boundaries and citation checks, frozen evaluations and optional monetary accounting. [Model evidence](../concepts/model-evidence.md) · [Frozen evaluation](../guides/frozen-evaluation.md) · [Accounting coverage](../guides/monetary-accounting.md#scope-and-coverage) | **Missing.** AI-system inventory and scope, risk and impact assessment, approved providers and processing terms, accountable human oversight, evaluation results and operational monitoring for the deployed profiles. |

## When Matrix is in scope

| Candidate topic and applicability to confirm | Evidence role | Repository design and verification evidence | Operating evidence for the assessed period |
|---|---|---|---|
| Source access and reconciliation. Scope the adapters, source roles and Matrix modes actually deployed. | Matrix operator and source owners | Matrix owns source-role posture checks, adapter capability and refusal behavior, execution journaling and recorded promotion decisions. Server owns its access checks when serving the sealed artifact. The review covered public Matrix sources at `0cc2812c555ff4fb730d29810510a453eab9765b`. Proprietary adapter coverage remains unverified. [Matrix architecture](https://github.com/iokaio/munarium-matrix/blob/0cc2812c555ff4fb730d29810510a453eab9765b/docs/architecture.md) · [Matrix refusals](https://github.com/iokaio/munarium-matrix/blob/0cc2812c555ff4fb730d29810510a453eab9765b/docs/errors.md) · [Matrix reconciliation](https://github.com/iokaio/munarium-matrix/blob/0cc2812c555ff4fb730d29810510a453eab9765b/docs/guides/mode-c-reconcile.md) · [Server evidence access](../api/rest.md) | **Missing.** Deployed adapter and source-role inventory, samples of permitted and refused calls with journal entries, and shadow-run and promotion decision records where reconciliation is enabled. |

## Receipts to review

- Use the ClearView local compatibility and backup-restore receipts and the MCP
  client rehearsals as engineering evidence tied to their named builds and
  environments. The exact-candidate release receipts, including the two Server
  MCP client transcripts, remain open in the release plan. Keep those release
  receipts separate from samples of the service operating over the assessed
  period. [Local compatibility receipts](../design/compat-local-receipts.md) ·
  [Local MCP rehearsals](../design/implementation-ledger.md#21-november-local-qualification-rehearsals) ·
  [ClearView release evidence](../design/README.md#release-evidence)
- For each operating sample, record the control, named owner, deployment and
  configuration, operating period, expected and observed result, limitations,
  receipt location and review date. Verify the receipt's identity and leave the
  gap open when the period or result is missing. Link only sanitized receipts
  from the public repository and keep confidential audit material in the
  assessment's authorized store. Have the independent assessor confirm the
  mapping and applicability for the agreed engagement.
  [Validation receipt fields](../guides/validation.md#outcomes-and-receipts) ·
  [Assessment scope and evidence](../design/competitive-alignment.md#4-compliance-turn-engineering-evidence-into-a-readiness-record) ·
  [Repository material rules](../../../AGENTS.md#public-repository-and-operational-boundaries)
