<!-- SPDX-License-Identifier: Apache-2.0 -->
# Q-01 live sign-on receipt

Record the run date and the source revisions, versions and image digests
from both pass receipts produced by the [runbook](q01-runbook.md). For
local builds, record the image ID. Record the result even if a check fails.
Keep account, tenant, domain, client and person identifiers out of this page.

| Run metadata | Value |
|---|---|
| Date | Pending |
| Server version, revision and image digest | Pending |
| Matrix version, revision and image digest | Pending |
| Lens version, revision and image digest | Pending |
| oauth2-proxy version and image digest | Pending |
| PostgreSQL and checker image digests | Pending |

| Pass | Step and acceptance check | Outcome |
|---|---|---|
| Main | Start with verified TLS and no opt-outs | Pending |
| Main | Mapped management signs in | Pending |
| Main | Mapped viewer reads without actions | Pending |
| Main | Server refuses unmapped sign-in | Pending |
| Main | Management submits a Matrix action, with matching request ID and subject in both audit stores | Pending |
| Main | Server refuses direct forwarded headers | Pending |
| Main | Matrix refuses direct forwarded headers | Pending |
| Main | Break-glass sign-in works and is labelled | Pending |
| Main | Revocation refuses the old console session | Pending |
| Main | Sign-out ends console and proxy sessions | Pending |
| Main | No plaintext banner | Pending |
| Main | No transport item under Needs attention | Pending |
| Main | Secure console session cookie | Pending |
| Main | HSTS on console response | Pending |
| Upstream | Sign-in over HTTPS to the proxy | Pending |
| Upstream | TLS terminated upstream banner on console pages | Pending |
| Upstream | Transport item under Needs attention | Pending |
| Upstream | Secure console session cookie | Pending |
| Upstream | HSTS on console response | Pending |
| Both | Disposable containers, networks, volumes and trusted CA cleaned up | Pending |
