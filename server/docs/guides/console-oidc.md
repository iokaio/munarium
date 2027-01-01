<!-- SPDX-License-Identifier: Apache-2.0 -->
# Sign in to the console with OpenID Connect

Use direct OpenID Connect (OIDC) when Server should handle browser sign-in
at `/admin`. Operators sign in at your identity provider and select
**Continue to the console**. Server applies the current tenant and role
mapping and creates a revocable session. REST, gRPC and MCP clients keep
their existing credentials.

## Prepare the deployment

1. Use PostgreSQL. Complete the [console fleet cutover](../design/console-sessions.md#cutover)
   on every replica before switching sign-in modes. Keep a working management
   token and a way to change deployment settings during the cutover.
2. Register a client for the authorization code flow with PKCE S256. For
   `https://console.example`, register the exact redirect URI
   `https://console.example/admin/oidc/callback`. Allow a top-level GET
   callback. Exclude its query string, cookies and authorization headers from
   ingress and access logs. Forward the callback directly to Server.
3. Check that the issuer publishes discovery metadata at
   `<issuer>/.well-known/openid-configuration`. Use HTTPS. Discovered
   authorization, token, signing-key and optional end-session URLs may
   use different hosts. Each must satisfy the outbound TLS policy. An
   HTTPS issuer always requires HTTPS endpoints. Only a loopback test
   issuer with the plaintext opt-out can use HTTP on loopback. Server
   checks the discovery issuer exactly. The transport policy permits
   private HTTPS hosts. Restrict network egress to trusted destinations.
   For a private CA, set `MUNARIUM_CA_BUNDLE_FILE` to the trusted PEM bundle.
4. Mount the [version 1 operator map](console-proxy-sign-on.md#enable-sessions-and-map-operators).
   Choose a claim the provider includes in the ID token with the `openid`
   scope. Grant the first operator `mgmt` for the intended tenant. A minimal
   example follows.

```yaml
version: 1
operators:
  - match: {subject: "example-subject"}
    tenant: example
    server: mgmt
```

## Configure each replica

```text
MUNARIUM_STORE=postgres
MUNARIUM_CONSOLE_SESSIONS=enabled
MUNARIUM_CONSOLE_AUTH=oidc
MUNARIUM_CONSOLE_PUBLIC_URL=https://console.example
MUNARIUM_CONSOLE_OIDC_ISSUER=https://identity.example
MUNARIUM_CONSOLE_OIDC_AUDIENCE=console-client
MUNARIUM_CONSOLE_IDENTITY_MAP_FILE=/etc/munarium/operators/operators.yaml
```

Use the exact issuer and the registered client ID as the audience. The public
URL is an origin. Server builds the callback from it and ignores forwarded
host and scheme headers. Only loopback permits HTTP for the browser origin,
and an HTTP origin requires a plaintext listener.

For a public client, leave `MUNARIUM_CONSOLE_OIDC_CLIENT_SECRET_REF` unset.
For a confidential client, select HTTP Basic client authentication and set
the reference to an environment variable name or a `file:/path/to/secret`
reference. Restart after rotation. The optional `MUNARIUM_CONSOLE_OIDC_JWKS_URL`
overrides key retrieval. Discovery is still required. Remove proxy header
and proxy sign-out settings and disable console bootstrap.

With [Helm](../../deploy/helm/munarium/README.md), set `console.auth=oidc`,
`console.sessions=enabled`, `tls.publicUrl` and the corresponding `console.oidc`
values. Mount the operator ConfigMap through `mappingConfigMap`. A confidential
client uses `clientSecretName` to select a Secret containing `client-secret`.

## Switch from the proxy and back

Keep the existing [proxy deployment](console-proxy-sign-on.md) and its
registered callback available until direct sign-in works. Use a separate
test host with its own registered redirect URI or switch traffic to a
consistently configured set of replicas. Keep the proxy and direct callbacks
on their respective routes. Verify the mapping with the new client, since
the subject identifier can change between registrations. In a fresh browser,
open `/admin/operators` and check the issuer, tenant and role. Verify sign-out
and emergency access before retiring the old route.

To return to proxy mode, route the browser through the proxy, restore its
callback, audience, header and sign-out settings, remove the direct client
secret reference and select `MUNARIUM_CONSOLE_AUTH=proxy`. Set the token
switch explicitly on both sides. Proxy mode defaults to enabled and direct
mode defaults to disabled. Verify sign-in again in a fresh browser. A direct
session cannot serve as a proxy session or vice versa. Use proxy mode when
Matrix requires the forwarded ID token. Direct sign-in retains no provider
tokens and offers no substitute Matrix credential.

## Recover access and end a session

To allow emergency access, set `MUNARIUM_CONSOLE_TOKEN_SIGN_IN=enabled` on
every replica and restart. This also enables static management bearer access.
Use a protected route to `/admin/login?token=1` and enter a management token
for the affected tenant. Restore `disabled` and restart after recovery. A
provider outage never enables this option.

A sign-in attempt lasts five minutes and is valid once in the browser that
started it. Starting again replaces that browser's binding. The database
holds up to 20,000 attempts, including recently used entries. Each
start removes up to 64 expired entries. At capacity the oldest entry
makes way for the new attempt. A flood can evict a pending sign-in before
its callback arrives and consume database capacity. The operator must
start again if that happens. Rate-limit unauthenticated sign-in starts at
the ingress, including access to protected console pages under `/admin`
that starts sign-in automatically.

Each Server process shares one discovery fetch across concurrent requests.
It caches validated addresses for one hour, the signing-key cache lifetime,
and failures for one minute. The next request after expiry fetches a fresh
document without a restart. Sign-out uses the same cache, so an outage
can still send the browser to a cached provider address after local logout.

Server accepts ID tokens issued within five
minutes with 60 seconds of clock tolerance. For a refusal, use the request ID
on the page to find the reason in the Server log. Before a tenant is known,
Server counts the refusal and writes a redacted event without a tenant.

Session idle and absolute limits apply after sign-in. Server keeps the identity
fields needed to apply the [current role mapping](console-proxy-sign-on.md#custom-console-roles)
on each request. File changes apply to live sessions. Group and directory role
changes require a new sign-in because the stored claims come from sign-in.
Replace the mapping with a valid
file to withdraw a grant. A malformed update leaves the last valid map in
force. Revoke a session on **Console sessions** to end that handle across
replicas. Sign out ends the local session first. If discovery supplies an
end-session URL, the browser then visits it. If the provider is unavailable,
the local session still ends. Provider SSO may survive and allow another
deliberate sign-in.
