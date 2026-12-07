<!-- SPDX-License-Identifier: Apache-2.0 -->
# Console sign-on through an authenticating proxy (1.6.0)

Status: proposed for maintainer review. This is now a 1.6.0 record. It was
first written for 1.5.4 and covered two consoles. The maintainer has since
decided that 1.5.4 carries only a dependency fix, that the Server console
becomes the single operator UI in 1.6.0, and that Matrix's console is
removed in 1.6.0. This record is updated to match the
[unified console plan](unified-console-1.6.0/README.md), whose
[integration page](unified-console-1.6.0/integration.md) holds the detailed
specification. Where the two differ, the plan is the later text and should
be corrected to agree.

## Context

The Server operator console (`/admin`) signs an operator in by asking them
to paste a static management token. The deployment author chooses that
token in configuration (`MUNARIUM_STATIC_TOKENS` entries of the form
`token:tenant:mgmt`). The product never generates or reveals a token. An
operator who did not write the deployment must find the value in a secret
store. Changing it means editing configuration and restarting.

Inside an organization, operators have already signed in to the organization's
identity provider. Asking them for a second, shared, long-lived secret is
friction, and it weakens attribution: every operator who uses the same
management token appears as the same principal.

Reaching the console over the network is not authorization. From 1.6.0 the
console issues and revokes credentials, approves runbook gates, activates
indexes, enrolls inference endpoints, promotes Matrix mappings and applies
Matrix assets. Per-user audit, tenant isolation and role checks must still
hold, in Server and in Matrix. Any page the operator's browser loads can
send cross-site requests to an internal address, and deployments widen over
time (a load balancer, VPN or demo ingress). Network placement alone
therefore cannot replace a sign-in.

## Proposal

Add an opt-in console sign-on mode in which an authenticating reverse proxy in
front of the console signs the operator in with the organization's OpenID
Connect identity provider. Server verifies the operator's token for the
console. Matrix verifies the same token on its management API when Server
acts for that operator.

1. **Mode.** `MUNARIUM_CONSOLE_AUTH=proxy` enables the mode. The default
   stays `token`, so existing deployments are unchanged. The mode covers
   `/admin` only. The `/v1`, gRPC and MCP planes keep their bearer
   credentials. Proxy mode requires revocable console sessions
   (`MUNARIUM_CONSOLE_SESSIONS=enabled` and the console fleet mode
   `enabled`).
2. **Verified identity, not trusted headers.** The proxy forwards the operator's
   OIDC ID token, for example oauth2-proxy's `Authorization: Bearer`
   pass-through, or the equivalent header from a managed proxy. The console
   verifies the token itself:
   - signature against the configured issuer's published keys, with a bounded
     key cache;
   - exact issuer and audience;
   - expiry and not-before, with small clock skew.
   Plain identity headers such as `X-Forwarded-User` or `X-Forwarded-Email` are
   never trusted on their own. A request that bypasses the proxy therefore
   cannot assert an identity.
3. **Explicit mapping.** A mapping file names which identities receive console
   access, and with which tenant and role (`mgmt` or `view`). It matches on
   the issuer plus subject, or on a group or role claim. An identity that maps
   to nothing is refused with a content-free 403. There is no default tenant
   and no "any authenticated user" rule. Group membership is the recommended
   way to grant access.
4. **Sessions and audit.** A verified sign-in creates a revocable,
   server-side console session (the existing `mcs1_` handles) bound to the
   mapped tenant and role and to the operator's issuer and subject. Every
   later request must carry a token that verifies and names the same
   operator. CSRF protection is unchanged. Server records each console
   action with the issuer, subject and a display name, so each operator is
   recorded individually. A session never outlives the ID token's expiry by
   more than the configured idle window.
5. **Operator identity reaches Matrix.** When the operator reads or acts on
   Matrix through the console, Server forwards the token of the request in
   hand in `X-Munarium-Operator-Token`, alongside a Matrix service token
   that identifies Server. Matrix verifies the operator token itself, by
   the same rules as item 2, resolves its own mapping to a tenant and a set
   of Matrix roles, runs the request with that authority, and journals the
   operator as the actor. Server stores no operator token and holds no
   Matrix write credential. Server never substitutes a shared token for a
   proxy-signed operator. The comparison with a Server-signed delegation is
   in the plan's
   [identity pass-through](unified-console-1.6.0/integration.md#identity-pass-through)
   section.
6. **Break-glass.** Token sign-in remains available in proxy mode unless an
   operator explicitly disables it with
   `MUNARIUM_CONSOLE_TOKEN_SIGN_IN=disabled`, so a broken identity provider
   cannot lock the operator out. A token session is labelled break-glass in
   the console and in every action record. Under token sign-in the Matrix
   pages run in the plan's
   [shared-credential mode](unified-console-1.6.0/integration.md#shared-credential-mode):
   reads use the service token, and each Matrix write needs a Matrix `rw`
   token typed for that action. Matrix journals such actions as
   `server-console-shared`.
7. **Fail closed.** If the issuer's keys cannot be fetched, the token is
   malformed or expired, or the mapping file cannot be read at startup, the
   sign-in is refused and the reason is logged without token contents. A
   mapping file that fails to parse on reload keeps the last good mapping
   and raises a "needs attention" item.

### Matrix has no console

The earlier form of this record gave Matrix's console the same proxy mode
and a new server-side session. Neither is built. Matrix's `/admin` is
removed in 1.6.0, so Matrix needs no browser session, cookie or CSRF token.
Its part is items 2, 3 and 5 applied to its management API, behind
`MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`. With that setting off, Matrix
authenticates static tokens exactly as in 1.5.

### Sign-in improvements outside proxy mode

These complete the same 1.6.0 change for deployments that keep token sign-in:

- **Login page guidance.** The page explains what a management token is, the
  `token:tenant:mgmt` form, and links to the setup guide.
- **First-run bootstrap.** Opt-in with `MUNARIUM_CONSOLE_BOOTSTRAP=enabled`.
  When no management credential is configured, Server generates one at
  first start, prints it once to the startup log, stores only its hash,
  accepts it for 24 hours, and shows a "needs attention" item until an
  operator replaces it.
- **Evaluation mode.** `MUNARIUM_AUTH_MODE=disabled` with the console bound
  to loopback only, for local evaluation. The console already admits every
  caller in that mode. Server warns at startup and in "needs attention"
  when authentication is disabled on a non-loopback listener.

## Alternatives

- **Trust network placement.** Rejected for the reasons in Context.
- **Trust plain identity headers from the proxy, restricted by source address.**
  This is common, but a misrouted request or an extra network path lets any
  caller assert an identity. A shared secret header reduces this but still
  relies on configuration that is easy to get wrong. Verifying a signed token
  removes the dependency.
- **Native OIDC in each product (authorization-code flow, client secrets,
  redirect handling).** This works without a proxy but puts a full OIDC client,
  its secrets and its redirect surface in the product. The proxy approach
  reuses infrastructure organizations already run, and keeps the products'
  part to token verification and mapping. Native OIDC can follow later if
  needed.
- **Mutual TLS client certificates.** Strong, but heavy to distribute to
  people's browsers.
- **A Server-signed delegation to Matrix, or one shared Matrix token.**
  Compared in the plan. The first makes Server able to act as any operator;
  the second removes per-person audit in Matrix. The second survives only
  as the labelled shared-credential mode under token sign-in.

## Verification plan

- **Unit and integration tests in Server (console) and Matrix (management
  API):**
  - valid token;
  - wrong issuer;
  - wrong audience;
  - expired token;
  - bad signature;
  - unknown key id;
  - an unmapped identity;
  - a plain `X-Forwarded-*` header without a token (refused);
  - a key-fetch failure (refused);
  - in Server: session creation, the `view` role, audit fields and CSRF;
  - in Matrix: an operator token without a service token (refused), a
    tenant mismatch (refused), no fallback to the service token's role, and
    the journal actor;
  - break-glass token sign-in and its label;
  - token mode unchanged.
  Tests use a locally generated test issuer and keys only.
- **Live qualification** with a real identity provider: the maintainer's Entra
  ID tenant, with oauth2-proxy in front of disposable local Server, Matrix
  and Lens containers. It covers:
  - one app registration;
  - group-based mapping;
  - sign-in, sign-out and revocation;
  - one operator who is mapped and one who is not;
  - one Matrix action, found in Server's console actions and in the Matrix
    journal under the same operator and request id.
  Client secrets and tenant identifiers stay in ignored local files and never
  appear in tracked files, receipts or logs.
- **Documentation:** a deployment guide with an oauth2-proxy example and notes
  for managed proxies.

The work units are S-06, S-07, M-03, X-01 and Q-01 in the plan's
[work breakdown](unified-console-1.6.0/work-breakdown.md#work-units).

## Open questions

Each has a recommended default, recorded in the plan's
[open questions](unified-console-1.6.0/work-breakdown.md#open-questions).
The maintainer has not yet accepted them.

1. Is first-run bootstrap on by default, or opt-in? **Recommended: opt-in.**
   It changes the posture of an existing deployment and writes a credential
   to a log.
2. Should proxy mode allow view-only roles, or `mgmt` only? **Recommended:
   allow `view`.** The console already has a view-only rendering path, and
   more people will need to look at three products than to change them.
3. Can token sign-in be disabled entirely in proxy mode, or must break-glass
   always remain? **Recommended: it can be disabled, explicitly, and only
   in proxy mode.** Break-glass stays the default.
4. Does Matrix verify the operator's token itself, or accept a delegation
   signed by Server? **Recommended: verify the token itself.**
