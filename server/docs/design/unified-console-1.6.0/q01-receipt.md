<!-- SPDX-License-Identifier: Apache-2.0 -->
# Q-01 live sign-on receipt

Live Entra run 2 passed 16 of 16 main checks and 5 of 5 upstream checks.
It verified the fixes for run 1 findings F1–F3. The [Q-01 runbook](q01-runbook.md)
describes both transport modes.

| Run metadata | Value |
|---|---|
| Date | 2026-12-09 UTC |
| Server version, revision and image digest | 1.6.0, `c1f8879b5cb5a04e4f524424b32256077f637ec6`, `sha256:2603e58c8478b5c19e83dbb42ac5b45168f798d5145d31a8df18208896925497` |
| Matrix version, revision and image digest | 1.6.0, `3cd27aee64954b9b799a0664513cde3c0f0ff1ef`, `sha256:b9e92708e469cb0e1b1317231e64c29fbc5b32e992901b6f40a52a0404242b43` |
| Lens version, revision and image digest | 1.6.0, `5f6bca8d4dda0e29eac05e18777171854ea5aa07`, `sha256:98716be472409e7f3288d565ecae47ff09a8179c38f2e52f3a3278780aad5d2e` |
| oauth2-proxy version and image digest | 7.12.0, `sha256:d7846f48bebb5ba9adcadf84c9a188ec2b7e022dc7f00ad5ff3acb9f2eaeab97` |
| PostgreSQL and checker image digests | PostgreSQL `sha256:9b05db12a35460fff0587e009f9326e414a53e9484555547f96d214a2ba98ef7`, checker `sha256:e987ef38c5e336d1474b2d2a0570d2ed4a61b1e4d885c129055895f9ddef664b` |

| Pass | Step and acceptance check | Outcome |
|---|---|---|
| Main | Server qualified Lens over HTTPS during startup | PASS |
| Main | Matrix verified Server HTTPS at startup | PASS |
| Main | Direct forwarded headers refused by Server | PASS |
| Main | Direct forwarded headers refused by Matrix | PASS |
| Main | Break-glass sign-in works and is labelled | PASS |
| Main | Matrix journal and Server action match on request ID and subject | PASS |
| Main | Harbour register CDC sync completed | PASS |
| Main | Mapped management sign-in | PASS |
| Main | Revocation recorded, both viewer reloads refused and deliberate sign-in restored access | PASS |
| Main | Sign-out recorded and Entra sign-in or account picker shown | PASS |
| Main | mapped viewer can read and sees no actions | PASS |
| Main | unmapped sign-in refused by Server | PASS |
| Main | main plaintext banner absent | PASS |
| Main | main transport item absent | PASS |
| Main | console session cookie is Secure | PASS |
| Main | console sends HSTS | PASS |
| Upstream | upstream sign-in | PASS |
| Upstream | upstream banner on console pages | PASS |
| Upstream | upstream transport item present | PASS |
| Upstream | console session cookie is Secure | PASS |
| Upstream | console sends HSTS | PASS |
| Both | Disposable containers, networks, volumes and trusted CA cleaned up | Complete |

## Observations and deviations

- A trailing slash on `/admin/` returned HTTP 404, and oauth2-proxy exposed
  the `Gap-Auth` response header. Q01-FIX2 addresses both.
- The Matrix 24-hour refusal count increased from 0 to 7 during the main
  pass. The audit match and CDC completion checks passed.
- The report observed several live session rows for one browser. This
  behavior is documented in the [proxy sign-on guide](../../guides/console-proxy-sign-on.md).
- The viewer signed in twice. Docker Desktop crashed during the upstream
  pass, and the maintainer reran that pass.

## Q01-FIX2 qualification

F4 was a deliberate sign-in refusal that persisted for about five minutes
after revocation because Entra backdated the ID token's `iat`. F5 was the
risk that a proxy refresh would restore a revoked session. Q01-FIX2
(`192bdd1a315099c1194b41b0f5f6c7f4f7679ee3`) requires a one-time re-entry
nonce after an explicit session end.

On 2026-12-08, the maintainer accepted the automated rehearsal as
qualification for F4 and F5. Its mock identity provider backdates `iat`
by five minutes and issues refresh tokens. Live run 2 qualifies Entra
itself. The acceptance decision requires no further live retest.

Both rehearsal transport passes succeeded on `192bdd1`. The main pass
recorded these five results.

- PASS F5 revoke: revoked browser stays refused after proxy refresh
- PASS F4 revoke: immediate deliberate sign-in accepts a backdated ID token
- PASS F5 sign-out: signed-out browser stays refused after proxy refresh
- PASS F4 sign-out: immediate deliberate sign-in accepts a backdated ID token
- PASS Ordinary fresh browser sign-in works after deliberate re-entry

The upstream pass recorded these five transport results.

- PASS Upstream sign-in
- PASS Upstream console session cookie is Secure
- PASS Upstream console sends HSTS
- PASS Upstream transport item present
- PASS Upstream banner on console pages
