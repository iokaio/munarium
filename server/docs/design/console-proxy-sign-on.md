<!-- SPDX-License-Identifier: Apache-2.0 -->
# Console sign-on through an authenticating proxy (1.5.4)

Status: proposed for maintainer review. Planned for Server 1.5.4 and Matrix 1.5.4. This record covers both consoles; the Matrix plan links here.

## Context

The Server and Matrix operator consoles (`/admin`) sign an operator in by asking
them to paste a static management token. The deployment author chooses that
token in configuration (`MUNARIUM_STATIC_TOKENS` entries of the form
`token:tenant:mgmt` on Server, and the management token on Matrix). The
products never generate or reveal a token. An operator who did not write the
deployment must find the value in a secret store. Changing it means editing
configuration and restarting.

Inside an organization, operators have already signed in to the organization's
identity provider. Asking them for a second, shared, long-lived secret is
friction, and it weakens attribution: every operator who uses the same
management token appears as the same principal.

Reaching the console over the network is not authorization. The console issues
and revokes credentials, approves runbook gates and promotes Matrix mappings.
Per-user audit, tenant isolation and role checks must still hold. Any page the
operator's browser loads can send cross-site requests to an internal address,
and deployments widen over time (a load balancer, VPN or demo ingress). Network
placement alone therefore cannot replace a sign-in.

## Proposal

Add an opt-in console sign-on mode in which an authenticating reverse proxy in
front of the console signs the operator in with the organization's OpenID
Connect identity provider. Server and Matrix implement the same contract so that
one proxy can front both consoles.

1. **Mode.** `MUNARIUM_CONSOLE_AUTH=proxy` (Server) and the equivalent Matrix
   setting enable the mode. The default stays `token`, so existing deployments
   are unchanged. The mode covers `/admin` only. The `/v1`, gRPC and MCP planes
   keep their bearer credentials.
2. **Verified identity, not trusted headers.** The proxy forwards the operator's
   OIDC ID token, for example oauth2-proxy's `X-Forwarded-Access-Token` /
   `Authorization: Bearer` pass-through, or the equivalent header from a
   managed proxy. The console verifies the token itself:
   - signature against the configured issuer's published keys, with a bounded
     key cache;
   - exact issuer and audience;
   - expiry and not-before, with small clock skew.
   Plain identity headers such as `X-Forwarded-User` or `X-Forwarded-Email` are
   never trusted on their own. A request that bypasses the proxy therefore
   cannot assert an identity.
3. **Explicit mapping.** A mapping file names which identities receive console
   access, and with which tenant and role (`mgmt`, or view-only). It matches on
   the issuer plus subject, or on a group or role claim. An identity that maps
   to nothing is refused with a content-free 403. There is no default tenant
   and no "any authenticated user" rule. Group membership is the recommended
   way to grant access.
4. **Sessions and audit.** A verified sign-in creates a revocable, server-side
   console session bound to the mapped tenant and role. Server reuses its
   existing console sessions (`mcs1_` handles). Matrix has no server-side
   session today (its console cookie holds the management token itself), so
   this change adds one to Matrix; token sign-in on Matrix moves to it as well. CSRF protection is unchanged. Audit records carry
   the issuer, subject and a display name, so each operator is recorded
   individually. A session never outlives the ID token's expiry by more than
   the configured idle window.
5. **Break-glass.** Token sign-in remains available in proxy mode unless an
   operator explicitly disables it, so a broken identity provider cannot lock
   the operator out.
6. **Fail closed.** If the issuer's keys cannot be fetched, the token is
   malformed or expired, or the mapping file cannot be read, the sign-in is
   refused and the reason is logged without token contents.

### Sign-in improvements outside proxy mode

These complete the same 1.5.4 change for deployments that keep token sign-in:

- **Login page guidance.** The page explains what a management token is, the
  `token:tenant:mgmt` form, and links to the setup guide.
- **First-run bootstrap.** When no management credential is configured, the
  product generates one at first start, prints it once to the startup log,
  stores only its hash, and requires an operator to replace it. Whether this
  is on by default is a maintainer decision (see open questions).
- **Evaluation mode.** Document `MUNARIUM_AUTH_MODE=disabled` with the console
  bound to loopback only, for local evaluation, with a warning that it must
  never be exposed. If the console does not work in that mode today, fix it or
  say so.

## Alternatives

- **Trust network placement.** Rejected for the reasons in Context.
- **Trust plain identity headers from the proxy, restricted by source address.**
  This is common, but a misrouted request or an extra network path lets any
  caller assert an identity. A shared secret header reduces this but still
  relies on configuration that is easy to get wrong. Verifying a signed token
  removes the dependency.
- **Native OIDC in each product (authorization-code flow, client secrets,
  redirect handling).** This works without a proxy but puts a full OIDC client,
  its secrets and its redirect surface in both products. The proxy approach
  reuses infrastructure organizations already run, and keeps the products'
  part to token verification and mapping. Native OIDC can follow later if
  needed.
- **Mutual TLS client certificates.** Strong, but heavy to distribute to
  people's browsers.

## Verification plan

- **Unit and integration tests in each product:**
  - valid token;
  - wrong issuer;
  - wrong audience;
  - expired token;
  - bad signature;
  - unknown key id;
  - an unmapped identity;
  - a plain `X-Forwarded-*` header without a token (refused);
  - a key-fetch failure (refused);
  - session creation, audit fields and CSRF;
  - break-glass token sign-in;
  - token mode unchanged.
  Tests use a locally generated test issuer and keys only.
- **Live qualification** with a real identity provider: the maintainer's Entra
  ID tenant, with oauth2-proxy in front of disposable local Server and Matrix
  containers. It covers:
  - one app registration;
  - group-based mapping;
  - sign-in, sign-out and revocation;
  - one operator who is mapped and one who is not.
  Client secrets and tenant identifiers stay in ignored local files and never
  appear in tracked files, receipts or logs.
- **Documentation:** a deployment guide with an oauth2-proxy example and notes
  for managed proxies.

## Open questions

1. Is first-run bootstrap on by default, or opt-in?
2. Should proxy mode allow view-only roles in 1.5.4, or `mgmt` only?
3. Can token sign-in be disabled entirely in proxy mode, or must break-glass
   always remain?
