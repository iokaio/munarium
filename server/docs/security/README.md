# Server security

Material for a security review of Munarium Server. To report a suspected vulnerability, follow
the private route in [SECURITY.md](../../../SECURITY.md); do not open a public issue. The index
of all Server documentation is [../README.md](../README.md).

| Document | What it is |
|---|---|
| [authority-audit.md](authority-audit.md) | How authority is constructed and rechecked: entry points, transport checks, retained contexts and their limits |
| [compliance-readiness.md](compliance-readiness.md) | A worklist of candidate control topics, repository evidence and operating receipts for an assessment |

Security pages that stay elsewhere:

| Document | What it is |
|---|---|
| [../security-posture.md](../security-posture.md) | The trust model: why the API-management layer is the security boundary, the uid contract, capability tokens and credential posture. Start here |
| [../panic-boundaries.md](../panic-boundaries.md) | The production panic policy and its enforced lints |
| [../guides/managing-key-and-secrets.md](../guides/managing-key-and-secrets.md) | Provider keys, Docker secrets, rotation and revocation |
| [../ops/retention-inventory.md](../ops/retention-inventory.md) | Declared retention by schema and artifact |
| [../ops/source-retention.md](../ops/source-retention.md) | Source denial, holds and cleanup |
