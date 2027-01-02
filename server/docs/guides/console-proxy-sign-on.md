<!-- SPDX-License-Identifier: Apache-2.0 -->
# Deploy console proxy sign-on

Use an OpenID Connect (OIDC) proxy in front of `/admin` to give operators
individual console identities. The proxy handles the browser sign-in and
passes the signed ID token on each request. Server verifies that token,
looks up the operator's tenant and role, and issues its own revocable
console session. Applications continue to use their existing REST, gRPC
and MCP credentials.

## Enable sessions and map operators

1. Complete the [console fleet cutover](../design/console-sessions.md#cutover)
   with `MUNARIUM_CONSOLE_SESSIONS=enabled` before switching to proxy sign-on.
   On the single-process memory store the setting is the fleet mode.
2. Register a web client with your identity provider. Use
   `https://<console-host>/oauth2/callback` as its redirect URI with
   oauth2-proxy. Put the client secret and the proxy cookie secret in the
   proxy's secret store.
3. Mount a version 1 YAML identity map. Each rule selects one signed claim
   and grants access to one tenant.

```yaml
version: 1
operators:
  - match: {role: "Console.Maintainer"}
    tenant: example
    server: mgmt
    matrix: [mgmt, rw]
  - match: {group: "console-observers"}
    tenant: example
    server: view
    matrix: [mgmt]
```

The selector can be `role` (an entry of `roles`), `group` (an entry of
`groups`), `subject` (the `sub` claim), or `oid` (the directory object
ID). An optional `issuer` restricts the rule to an exact issuer.
`mgmt` allows console operations subject to existing action checks.
`view` allows reads. A matching management grant takes precedence over a
view grant for the same tenant. Grants to multiple Server tenants are
refused. A rule with only `matrix` grants no Server role.

Server re-reads the map on use. Replace the file atomically, or update a
whole projected ConfigMap volume in Kubernetes. A failed update leaves the
last valid map active and raises a warning. Remove a rule with a valid map
update to withdraw its grant. For Entra, prefer groups assigned to the
application (`ApplicationGroup`) or app roles. A group-overage reference
does not grant group access. Server records the `groups_overage` reason if
the operator otherwise has no grant. Use `oid` for individual Entra rules
that must survive a new app registration.

Set the following on Server and restart it. Keep the API authentication
settings for your deployment.

| Variable | Value |
|---|---|
| `MUNARIUM_CONSOLE_AUTH` | `proxy` |
| `MUNARIUM_CONSOLE_SESSIONS` | `enabled` |
| `MUNARIUM_CONSOLE_OIDC_ISSUER` | Exact issuer URL in the ID token's `iss` |
| `MUNARIUM_CONSOLE_OIDC_AUDIENCE` | The proxy's OIDC client ID |
| `MUNARIUM_CONSOLE_IDENTITY_MAP_FILE` | Path to the mounted YAML |
| `MUNARIUM_CONSOLE_OIDC_JWKS_URL` | Optional key-set URL for issuers without discovery |
| `MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER` | `Authorization` by default |
| `MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL` | Optional HTTPS identity-provider logout URL |
| `MUNARIUM_CONSOLE_TOKEN_SIGN_IN` | `enabled` by default. Set to `disabled` for proxy-only access |

Server must reach the issuer's discovery and key endpoints. To trust a
private issuer CA, supply its PEM bundle through
`MUNARIUM_CA_BUNDLE_FILE`. Use HTTPS for the issuer and key endpoint.
Server queries DNS for both IPv4 and IPv6 addresses and can connect over
IPv4 on Docker networks without an IPv6 route. Use the issuer's hostname
so DNS can pick up address changes and TLS can verify the hostname.
Server retries the key-set fetch for an unfamiliar key ID (`kid`) at most
once every 60 seconds. During rotation, publish the old and new keys
together for more than a minute so Server has time to pick up the new key.

The ID token must carry a numeric `exp`. It may omit `nbf`, but an `nbf`
that is present must be a number. Server allows 60 seconds of clock
difference for both.

## Custom console roles

Add `roles` to the version 1 operator file. Map each subject, directory
object, group or directory role to a built-in or custom Server role. For
example, members of the audit team can read the audit trail. Those who also
belong to the token team can review and issue tokens in the same tenant.

```yaml
version: 1
roles:
  - name: auditor
    permissions: [audit.read]
  - name: issuer
    permissions: [tokens.read, token.issue]
operators:
  - match: {group: audit-team}
    tenant: example
    server: auditor
  - match: {group: token-team}
    tenant: example
    server: issuer
```

Every matching rule contributes its permissions. All matching Server grants
must name the same tenant. A role with an empty list grants nothing.
Server rejects a blank, duplicate or reserved role name, an unknown permission
or an unknown Server role at startup. Names are case-sensitive. Reserve
`view` and `mgmt` for the built-ins and `ro` and `rw` for API credentials.
`view` grants all reads and no changes. `mgmt` grants all reads and actions.
API credentials retain their existing roles. Matrix reads its own `matrix`
grants independently. Upgrade Matrix before sharing a file that contains
`roles` with it, or mount a separate file without that section on older versions.

Grant the read permission for a page **and** the action permission to submit
a change. Existing checks still apply, including the separate same-tenant
`rw` credential where required. A view-only proxy can only reduce access.
The console uses the same read permission for a page, its details, reviews
and refreshes. A link to another area still requires that area's permission.

| Read permission | Pages | Action permissions |
|---|---|---|
| `overview.read` | Overview and needs attention | None |
| `reviews.read` | Review queue and item history | `review.change` |
| `traffic.read` | Traffic, endpoints and usage | None |
| `retrieval.read` | Collections, tiered storage and build jobs | `collection.index.activate`, `inference.enroll`, `inference.rollback` |
| `sessions.read` | Conversation sessions and turns | None |
| `runbooks.read` | Runbooks, shapes, chronology rules and runs | `run.step.approve` |
| `evaluations.read` | Evaluations, their questions and results. Answers need `sessions.read` too | `evaluation.start` (with `token.issue`), `evaluation.stop`, `evaluation.delete` |
| `inference.read` | Inference endpoints, bindings and providers | `inference.check`, `inference.probe` |
| `tokens.read` | Capability tokens | `token.issue`, `token.revoke` |
| `audit.read` | Audit trail, console actions and gate findings | None |
| `mcp.read` | MCP activity and whole-table reads | None |
| `tool-sets.read` | MCP tool sets and history | `mcp.tool-set.preview`, `mcp.tool-set.create`, `mcp.tool-set.update`, `mcp.tool-set.enable`, `mcp.tool-set.disable`, `mcp.tool-set.retire` |
| `console-sessions.read` | Console sessions | `console-session.revoke` |
| `operators.read` | Operator identities and mapping rules | None |
| `platform.read` | Health and settings | None |
| `matrix.read` | Matrix status, sources, documents, jobs, journal, verification, mappings, registry and authoring | `matrix.source.probe`, `matrix.source.introspect`, `matrix.source.sync`, `matrix.docsource.sync`, `matrix.querydoc.run`, `matrix.docsource.reset-pass`, `matrix.denial.acknowledge`, `matrix.verify`, `matrix.mapping.run`, `matrix.mapping.promote`, `matrix.mapping.demote`, `matrix.mapping.rollback`, `matrix.asset.validate`, `matrix.asset.export`, `matrix.asset.apply` |

Server checks the file on each request. A proxy group change takes effect
when the proxy forwards a token with the updated claims. Direct OIDC uses
the claims saved at sign-in until the person signs in again. Revoke the
session to require a new sign-in. Shared credentials have no directory
claims. The console labels a combined custom grant `custom`. Session storage
uses the `view` class for custom grants and keeps no permission list. The
current mapping determines what the person can do.

## Two-person approval

Omit `approvals` or use `approvals: []` to keep single-operator behavior.
To require two people, enable proxy or direct sign-in with PostgreSQL and
add a top-level list to the operator file. For example, these rules let
one group propose a token and another group decide.

```yaml
version: 1
approvals: [token.issue]
roles:
  - name: proposer
    permissions: [approvals.read, approval.file, tokens.read, token.issue]
  - name: reviewer
    permissions: [approvals.read, approval.approve, approval.decline, tokens.read, token.issue]
operators:
  - {match: {group: support}, tenant: example, server: proposer}
  - {match: {group: supervisors}, tenant: example, server: reviewer}
```

The deployment operator must restart every replica with the same list.
Drain replicas with the old settings before allowing traffic. The list
applies to every tenant. Tenants and the console cannot edit it. An unknown
or repeated name stops startup. Matrix ignores this list in a shared file.
Older Matrix versions need a separate file.

Open **Two-person approval** on the overview or go to `/admin/approvals`.
Enter a command and a reason. For example, to request a query token, enter

```json
{"action":"token.issue","request":{"uid":"reader","access_level":1,"scopes":["query"],"ttl_secs":600}}
```

The following names are the complete list of settings. Use each name as
the command's `action` unless the table describes a wrapper.

| Setting | Command fields and scope |
|---|---|
| `source.retention.deny` | `path` permanently denies a source at its stable path. |
| `source.retention.erase` | `path` denies the source and requests cleanup of the PostgreSQL original. Holds and other owners can still block cleanup. |
| `index.promote` | `index_version_id`, `expected_staged_generation` and `expected_serving_generation` (zero for no serving binding). The usual fleet and artifact checks apply. |
| `collection.index.activate` | `collection_id`, `index_version_id` and `expected_active` (null for no active version). This covers the explicit collection pointer change. |
| `shape.index.activate` | `shape_ref`, `index_version_id` and `expected_active` (null for no active version). This covers the activation of a finished shape version, not the start of its build. While the name is listed, `POST /v1/indexes/{shape_ref}/build` is refused unless it has `activate=false`. A version 1 runbook can still activate a shape index through its own cutover step, which one person may approve. |
| `token.issue` | `request` contains the access-token issue body. |
| `token.revoke` | `jti` identifies the token. This also gates application management and application-grant revocation of the same token. |
| `console-session.revoke` | `session_id` is the public ID for administrative revocation. Personal sign-out remains available. |
| `console.sign-in-settings` | `settings` is the digest of the settings. See [Sign-in settings](#sign-in-settings). The name changes nothing until two people approve settings for the first time. |
| `application.register`, `application.replace`, `application.set-state`, `application.issue-key`, `application.revoke-key` | Use `{"action":"application","request":{...}}` with the existing application management body. Its inner `action` is `register`, `replace`, `set_state`, `issue_key` or `revoke_key`. `bind_workload` needs `application.issue-key` and `unbind_workload` needs `application.revoke-key`. The inner `revoke_token` command uses `token.revoke`. |

To change a shape index under `shape.index.activate`, first build it with
`POST /v1/indexes/{shape_ref}/build?activate=false`. The reply contains
the version ID. The shape keeps serving its present version and that
version's watermark. Then file the request with that ID, so that its ten
minutes start after the build. The request becomes stale when either
version changes. A build of unchanged sources finds the version that is
already active and cannot refresh its watermark through this list.
Update all replicas before using `activate=false`, because an older
replica ignores it and activates the version.

Holds, release of holds, runbook cutover, inference enrollment, application
description, key exchange, listing and receipt lookup remain separate
operations.
Server has no console editor for sign-in configuration. Two people can
approve the configuration with `console.sign-in-settings`.
Static, management, shared and asserted identities cannot perform a listed
change. The ordinary API and console actions return
[`two-person-approval`](../api/errors.md#problem-two-person-approval)
before changing the target. This includes typed gRPC and the REST bridge.
MCP exposes none of these writes. A memory store cannot execute a listed
operation.

A different named person opens the request, checks the exact arguments,
reason, versions and digest, and approves or declines within ten minutes.
For each index change the approver must also type the target ID and
provide an `rw` credential for the same tenant. The credential stays out of
the request record. Both people must have `approvals.read` and the target
permission including its page read. The proposer needs `approval.file`.
The reviewer needs `approval.approve` or `approval.decline` for that decision.

Server checks both live sessions, the current mapping and the target again.
If the mapping file becomes unreadable or invalid, ordinary sign-in can
use the last valid map. Filing and deciding requests require a successful
read. Restore a valid file before trying again.
Keep both sessions active. Direct sign-in uses the claims from sign-in.
For proxy sign-in, Server uses the latest verified claims presented on
that session and checks their expiry. Directory changes invisible to those
claims require a refreshed sign-in or revocation. Equal issuer and subject,
or a shared directory object ID under the same issuer, identify one person
across sign-in methods. Different subjects without a common object ID and
accounts at different issuers cannot be linked reliably. Assign only
individual accounts to these roles.

A changed target or elapsed deadline requires a new request. A successful
decision and the target change commit together. Reopen the request after
a lost reply to see the recorded outcome. New credentials appear once.
If a reply containing a credential is lost, revoke the credential and
request another. The queue retains commands, reasons and public receipts
in PostgreSQL, so keep secrets out of reasons and command fields. Audit,
trace and audit export correlate the filing and decision by opaque request
ID. They exclude the command, reason and credential.

## Sign-in settings

Without this setting, whoever edits the operator file or the environment of
Server decides alone who may sign in to the console. Add
`console.sign-in-settings` to `approvals` to require two people. It needs
PostgreSQL.

What the requirement does once it is in force:

- A person gets only what the approved settings **and** the present operator
  file both give. A new rule or a wider role waits for approval. A removed
  rule or a lost permission works at the next request.
- Server does not start with settings that let more in than the approved
  ones. It names the reason and stores the settings for a decision. Settings
  that let less in start at once.
- A name that you take out of `approvals` keeps its requirement on a running
  replica, and the next start is refused. A name that you add counts from the
  next start, without a decision.

The approved settings contain the issuer, audience, key address, token header
or redirect address, the reference to the client secret, extra trust anchors
and plain HTTP for the issuer, the session times, the first-run token, disabled
authentication, the `approvals` list, the operator rules with their roles, and
the static `mgmt` tokens as long as token sign-in is on. Tokens are stored as
fingerprints. They do not contain `ro` and `rw` tokens, the database address,
the value of the client secret, notes or the sign-out address. You can change
these alone.

### Put it in force

The settings belong to the whole deployment, and their requests show the rules
of every tenant. So `mgmt` is not enough here: a role has to name the
permission. Give it to at least three people of the tenant that runs the
deployment, so that two remain when one leaves. Management operators of that
tenant can read the requests.

```yaml
version: 1
approvals: [console.sign-in-settings]
roles:
  - name: sign-in-author
    permissions: [approvals.read, approval.file, console.sign-in-settings]
  - name: sign-in-checker
    permissions: [approvals.read, approval.approve, approval.decline, console.sign-in-settings]
operators:
  - {match: {group: platform-leads}, tenant: example, server: sign-in-author}
  - {match: {group: platform-leads}, tenant: example, server: sign-in-checker}
```

1. Update every replica to a version that knows the name. A previous version
   refuses an operator file that contains it, and a running one keeps its last
   valid rules and raises a warning.
2. Add the name and the roles to the file and restart every replica. Nothing
   changes yet. The startup log and **Needs attention** say that the settings
   are not in force.
3. Open `/admin/approvals`. It lists the settings of the replicas with the
   command to enter, for example
   `{"action":"console.sign-in-settings","settings":"<digest>"}`. One person
   files it and another approves it. Server answers `409` unless every live
   replica reports these same settings and none is
   [unconfirmed](../ops/clustering.md#replicas-that-stop-or-lose-contact). The
   page names the replica that it waits for. A replica of a previous version
   does not report settings, so it is found too. Later changes do not need
   this.

### Change the settings later

- **Operator file.** Edit it. Within 15 seconds the approvals page offers the
  new content. The request shows each added and removed line. After the
  approval the new rules work on every replica without a restart.
- **Environment.** Start a replica with the new settings. It stops, and the
  approvals page of a replica that still runs offers them. After the approval
  the next start succeeds. If you have only one replica, run
  `munarium-server sign-in-settings propose` with the new settings first. It
  prints the difference and whether a start would be refused. A rollout has to
  keep at least one ready replica, otherwise no console is left for the
  approval.
- **Nobody may sign in through the identity provider any more.** Write
  `operators: []`. It works at the next request and needs no approval. Another
  issuer, audience, key address, token header, redirect address or secret
  reference always waits, also if you remove the value, because Server then
  uses discovery, the default header or a client without a secret.

Stored settings that nobody approves can be removed after 30 days. Run
`propose` or restart a replica to offer them again.

An entry that you remove and put back exactly as it was works again without a
new decision. Approve the shorter list to make a removal last. To end the
requirement, approve settings without the name.

Each `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID` has its own approved settings. While
one environment of a database requires approval, a start in an environment
without approved settings is refused. Two people approve its first settings in
the environment that is in force. A copy of the database that has received its
own installation ID with `recovery-epoch clone` also needs a new decision. End
the requirement on the copy as described below and approve its settings again.

### If nobody can approve

If too few approvers are left or the issuer is gone, run this on the host with
the database settings of Server:

```console
munarium-server sign-in-settings end --actor "on call" --reason "an approver left"
```

It ends the requirement, and the operator file alone counts again. Rules that
waited for approval work at once, so read the file first. The change is
recorded as made by one person. The approvals page, **Needs attention** and the
startup log show this until two people approve settings again.
`munarium-server sign-in-settings status` prints the last changes.

### What it does not cover

- A person who can write to the database, replace the program, or start a
  previous version with a file that does not contain the name.
- Membership of groups and directory roles and the keys of the issuer, which
  its administrators control, and the proxy in front of Server.
- `matrix` grants. Matrix reads the same file itself, and a new grant counts
  there without approval.
- The environment of a replica that is running. It counts until the restart. A
  static token that you remove stops working when each replica has restarted.
- A replica of another environment that was running before the requirement
  began. It needs approved settings at its next start.

## Proxy and Server both serve HTTPS

Send the console's public traffic through oauth2-proxy. Set
`OAUTH2_PROXY_COOKIE_SECRET` from the proxy secret and put the client
registration and issuer in the provider YAML. Use these core options
alongside `--alpha-config=<file>`, substituting the public name and
the operator email domain.

```text
--redirect-url=https://<console-host>/oauth2/callback
--email-domain=<operator-email-domain>
--cookie-secure=true
--cookie-refresh=30m
--skip-provider-button=true
--skip-auth-route=GET=^/$
--auth-logging=false
--request-logging=false
```

In oauth2-proxy 7.12.0, `--alpha-config` selects the core flag set. Legacy
flags such as `--provider`, `--upstream`, `--scope`,
`--pass-authorization-header` and `--code-challenge-method` cause an
unknown-flag startup error. Move the listener, upstream, provider, PKCE
and header injection settings into the YAML. Map legacy
`OAUTH2_PROXY_CLIENT_ID`, `OAUTH2_PROXY_CLIENT_SECRET` and
`OAUTH2_PROXY_OIDC_ISSUER_URL` to `providers[].clientID`,
`providers[].clientSecret` (or `clientSecretFile`) and
`providers[].oidcConfig.issuerURL`. Those environment variables supply a
value only when the YAML explicitly expands them with `${...}`. To
convert an existing deployment, run `--convert-config-to-alpha` with its
legacy settings before switching to `--alpha-config`. Keep the conversion
output private if it contains secrets.
[v7.12.0 configuration loader](https://github.com/oauth2-proxy/oauth2-proxy/blob/v7.12.0/main.go)

Use this fragment in the OIDC provider entry. The
[rehearsal configuration](../../q01/proxy.yaml) shows the listener,
upstream and request header configuration as well.

```yaml
oidcConfig:
  # Merge this into the existing oidcConfig.
  insecureSkipNonce: true
loginURLParameters:
  - name: nonce
    allow:
      - pattern: '^mcs-[0-9a-f]{32}$'
```

Set `insecureSkipNonce: true` explicitly. Alpha YAML defaults it to false
in 7.12.0. If omitted, the proxy adds a second nonce on the re-entry
authorization request, which can break the callback. Its nonce check
also rejects refreshed ID tokens that omit the nonce. The proxy still
validates state and S256 PKCE. Server verifies the signed ID token and
checks the one-time nonce for session re-entry. Preserve the header
injection that replaces inbound Authorization with `Bearer <ID token>`. For a
managed proxy, pass the nonce from the explicit start URL to the IdP
authorization request, and choose an IdP that echoes it in the ID token.
[v7.12.0 OIDC provider](https://github.com/oauth2-proxy/oauth2-proxy/blob/v7.12.0/providers/oidc.go)
[OpenID Connect nonce and refresh rules](https://openid.net/specs/openid-connect-core-1_0.html#RefreshTokenResponse)

oauth2-proxy 7.12.0 emits a `Gap-Auth` response header containing the
signed-in email or username. It has no setting to suppress the header.
If an outer NGINX reverse proxy serves browsers, add
`proxy_hide_header Gap-Auth;` to its route to oauth2-proxy.
[oauth2-proxy 7.12.0 source](https://github.com/oauth2-proxy/oauth2-proxy/blob/v7.12.0/oauthproxy.go)

Choose the proxy's email admission policy for your organization. Set
`OAUTH2_PROXY_COOKIE_REFRESH` (equivalent to `--cookie-refresh`) to at
most half the ID-token lifetime. For a one-hour token, use `30m` and allow
the `offline_access` scope so the proxy can refresh. Send the ID token as
`Authorization: Bearer <ID token>`. Leave access-token forwarding off
and use the Redis session store (`--session-store-type=redis`) when large
group claims would exceed the ingress cookie/header limits.

Use the hostname on Server's certificate as the upstream hostname. Use
a certificate from an authority the proxy already trusts, or add your CA
to its system trust store. With oauth2-proxy 7.12, you can mount a PEM
bundle containing the normal trusted roots and your Server CA and point
`SSL_CERT_FILE` to it. Test that the proxy rejects an untrusted upstream.
The proxy's provider CA option applies to the identity
provider only. Keep upstream verification enabled.

When ingress-nginx sits on a hop to Server, use `backend-protocol: HTTPS`
(`GRPCS` for direct gRPC, on its separate route). Configure
`proxy-ssl-secret` with the upstream CA in `ca.crt`, set
`proxy-ssl-verify: "on"`, and set `proxy-ssl-name` to the name on
Server's certificate. These annotations take the
`nginx.ingress.kubernetes.io/` prefix. The controller also uses
`tls.crt` and `tls.key` in that Secret when you configure backend
client-certificate authentication. Check the configuration supported by
your controller version.
[oauth2-proxy options](https://oauth2-proxy.github.io/oauth2-proxy/configuration/overview/),
[ingress-nginx upstream TLS](https://kubernetes.github.io/ingress-nginx/user-guide/nginx-configuration/annotations/#backend-certificate-authentication)

## HTTPS ends at the proxy

Use this deployment on a network where you trust the proxy-to-Server hop
to carry the ID token and session cookie in cleartext. Set
`MUNARIUM_TLS=disabled` and
`MUNARIUM_CONSOLE_PUBLIC_URL=https://<console-host>` on Server and point
the proxy upstream to `http://<server-host>:8080/`. Keep HTTPS and
secure cookies on the public side. Server uses the configured HTTPS origin for console redirects and sign-in
links, keeps cookies secure, and sends HSTS. Every console page shows that
TLS ends upstream and the hop to Server is plain HTTP. Forwarded scheme
headers have no effect on those decisions. HSTS is omitted for
`localhost` and IP literals. The listener choice is independent of outbound
issuer TLS.

![Console overview with the TLS terminated upstream banner](../design/server-ui-1.6/screenshots/plaintext-overview-1440x900.png)

*The banner identifies the plain HTTP hop even when the public console uses HTTPS.*

## First-run token sign-in

Set `MUNARIUM_CONSOLE_BOOTSTRAP=enabled` to issue a temporary management
token for `tenant-default`. This requires `MUNARIUM_STORE=postgres`,
`MUNARIUM_AUTH_MODE=static` and token sign-in mode. Bootstrap is off by
default. Any static `mgmt` token from the effective `MUNARIUM_STATIC_TOKENS`
or `MUNARIUM_STATIC_TOKEN_FILE` configuration prevents issuance, regardless
of tenant. `MUNARIUM_TOKEN_SECRET` and its file form issue data-plane
capability tokens and do not provide a management credential.

Start all replicas with the same console and authentication configuration.
One replica prints the token to its startup log. Restrict access to that
log and use the token at `/admin/login` within 24 hours. PostgreSQL stores
the hash, tenant, issue time and expiry. Expiry or retirement leaves the
database record in place and the database never issues another token.
While the credential is active, the login page points to the startup log
and the overview shows **Bootstrap token still in use**. The console
action log records the sign-in kind as `bootstrap`.

With `MUNARIUM_CONSOLE_SESSIONS=legacy`, the bootstrap token travels
in the legacy browser cookie just like a static management token. Use
`MUNARIUM_CONSOLE_SESSIONS=enabled` and enable the console fleet so
the browser carries an opaque, revocable session handle. See the
[console sessions cutover](../design/console-sessions.md#cutover).

To retire it before expiry, configure a static `mgmt` token for
`tenant-default` or enable proxy sign-on, then restart Server with the
replacement configuration. Bootstrap sessions also stop working at
expiry or retirement.

## Managed proxies and recovery

Configure managed proxies to overwrite the forwarded identity header after
authentication and to suppress token, cookie and identity-header logging.
For a proxy that sends the raw signed ID token in a dedicated header, name
that header with `MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER`, and expose the
proxy's sign-in and sign-out through `/oauth2/start` and
`/oauth2/sign_out` on the public host. Plain identity, group and
access-token headers grant no access.

Open `/admin/operators` to confirm the Server tenant, role and identity.
Use the console action report to review sign-ins, sign-outs and refusals
once Server has verified a tenant. For refusals before tenant verification,
use the redacted log and `munarium_console_signin_refused_total` counter.
If a token expires before the proxy refreshes it, the console shows an
amber **stale sign-in** notice. Follow **Sign in again** through
`/oauth2/start` to reopen the console page. Review any action before
submitting it again.

### Sign-out and revocation

Set `MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL` to the provider's end-session URL
and allowlist its host in oauth2-proxy with `--whitelist-domain`. Server
validates the URL at startup. **Sign out** ends the Server session and
sends the browser through `/oauth2/sign_out` to clear the proxy cookie
before visiting the configured URL. Without this setting, the identity
provider's SSO session survives sign-out. The IdP can reuse SSO during a
deliberate sign-in, and Server still requires the new authorization.

For Microsoft Entra, use
`https://login.microsoftonline.com/<tenant-id>/oauth2/v2.0/logout` and add
a `post_logout_redirect_uri` query parameter with the URL-encoded public
console origin, including its trailing slash. Register that return URI
on the Entra app and allowlist `login.microsoftonline.com` in oauth2-proxy.
Let anonymous `GET /` requests reach Server with oauth2-proxy's
`--skip-auth-route=GET=^/$`. Server serves the **Signed out** page at this
route even when sign-out clears only the proxy cookie. Reopening `/admin` should
show Entra's sign-in or account picker. [Microsoft Entra sign-out](https://learn.microsoft.com/en-us/entra/identity-platform/v2-protocols-oidc#send-a-sign-out-request)

After sign-out or revocation, the old console cookie is refused. The same
tenant, issuer and subject can open a replacement only with a verified
ID token that echoes the one-time nonce in **Sign in again**. Choose
that link from the **Signed out** or **Session revoked** page. It starts
at `/oauth2/start?rd=<page>&nonce=<challenge>`. A new authorization can
reuse IdP SSO and restores access immediately even if the IdP backdates
`iat` and `nbf`. Refresh and plain page reloads cannot supply the nonce.
If the link returns to the same refusal, check the proxy's nonce
forwarding and the IdP's ID token configuration.

![Session revoked page with the Sign in again link](../design/server-ui-1.6/screenshots/session-revoked-1440x900.png)

*Choose **Sign in again** to open a replacement session.*

Successful re-entry clears the pending end. Later expiry shows
**Your sign-in needs refreshing**, and a fresh browser can sign in
normally. When no end is pending, losing a console cookie can leave an
older row live until it expires or is revoked. Existing sessions keep
their own handles and are independently revocable.

On the memory store, the first sign-in for each tenant, issuer and subject
after startup also requires **Continue sign-in**. A restart loses the
previous session ends, so this step prevents an old proxy cookie from
reopening an ended session. PostgreSQL keeps those ends across restarts
and only requires a challenge when an end is pending.

For break-glass access, open `/admin/login?token=1` on a protected
direct route to Server, or configure the proxy to let that specific login
through without requiring an identity-provider session. Use a Server
management token for the affected tenant. After disabling token sign-in,
recover by re-enabling it in Server's deployment settings and restarting.
