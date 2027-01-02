<!-- SPDX-License-Identifier: Apache-2.0 -->
# Operator identity

From 1.6.0, Munarium Server's console is the single operator UI for Server,
Matrix and Lens. When an operator signs in to that console through an
authenticating OIDC proxy, Server acts on Matrix **for that person**: Matrix
verifies who they are itself, authorizes the call against its own mapping,
and records them in its journal. This page describes what Matrix accepts,
how to configure it, and what it refuses.

Operator identity is off by default. With `MUNARIUM_MATRIX_OPERATOR_AUTH`
unset or `disabled`, Matrix authenticates static tokens exactly as in 1.5,
and `mxctl` and existing automation are unchanged.

## What a call carries

A management call from Server's console in proxy sign-on mode carries two
credentials:

```text
Authorization: Bearer <Matrix service token>
X-Munarium-Operator-Token: <the operator's OIDC ID token>
x-munarium-request-id: <console action id>
```

- The **service token** is an ordinary Matrix static token
  (`token:tenant:role`). It identifies the calling Server and its tenant.
  Role `ro` is enough: in this path the service token's role grants nothing.
- The **operator token** is the ID token the proxy forwarded to Server on
  the request in hand. Server never stores it.

Both are required. An ID token passes through browsers and proxies, so it is
never a Matrix credential on its own.

## What Matrix checks, in order

| Step | Check | On failure |
|---|---|---|
| 1 | The service token authenticates, as in 1.5 | `401 unauthenticated` |
| 2 | The operator token is at most 64 KiB and is a JWT signed with an asymmetric algorithm (`RS*`, `PS*`, `ES256`, `ES384`, `EdDSA`) by a key in the issuer's published key set, found by its `kid`. The key must be published for signatures (not `use: enc`), must be of the algorithm's type (RSA for `RS*`/`PS*`, P-256 for `ES256`, P-384 for `ES384`, Ed25519 for `EdDSA`), and, if it declares an `alg`, that `alg` | `401 operator_token_invalid` |
| 3 | `iss` equals `MUNARIUM_MATRIX_OPERATOR_ISSUER` exactly; `aud` contains `MUNARIUM_MATRIX_OPERATOR_AUDIENCE` exactly; `azp`, if present, equals that audience; `exp` is present; `exp` and `nbf` are non-negative numbers and hold with 60 s of skew (`nbf` may be absent, because several identity providers omit it, but not `null` or a string); `sub` is present | `401 operator_token_invalid` |
| 4 | The mapping file grants the identity Matrix roles in exactly one tenant | `403 operator_not_mapped`, `operator_groups_overage` or `operator_mapping_ambiguous` |
| 5 | That tenant is the service token's tenant | `403 operator_tenant_mismatch` |
| 6 | The route's own role check, against the mapped roles | `403 forbidden` |

A failed operator token **never** falls back to the service token's role.
A request that carries the operator header to a Matrix without operator
identity configured is refused with `400 operator_auth_not_configured`
rather than served under the bearer alone. Two `X-Munarium-Operator-Token`
headers are refused. Every code is in the [refusal registry](../errors.md#operator-identity).

The 403 answers are content-free: they name no subject, group, tenant or
rule. The 401 detail names the reason category (expired, wrong audience,
unknown key id, issuer keys unavailable) and never the token.

A symmetric algorithm is refused before the key set is consulted, so the
classic confusion (an `HS256` token keyed with the issuer's public key) never
reaches a key. `alg: none` does not parse as a header at all.

**Why `azp`.** OpenID Connect lets an ID token carry several audiences, with
`azp` naming the client it was actually issued to. A token issued to another
application that merely lists this proxy's client id among its audiences is
not a sign-in to this proxy, so Matrix refuses it. Tokens without `azp`
(Entra's ID tokens, for example) are judged on `aud` alone.

**Why two 403 codes for "not allowed here".** `operator_not_mapped` and
`operator_tenant_mismatch` are kept apart as the 1.6.0 console plan
specifies. Both answer only a caller that already holds a valid service
token, which in this path is Server, and they call for different fixes: a
missing mapping rule, or a service token for the wrong tenant. Neither body
names the subject, the tenant or the rule.

**Plain identity headers grant nothing.** Matrix never reads
`X-Forwarded-User`, `X-Forwarded-Email`, `X-Forwarded-Preferred-Username`,
`X-Forwarded-Groups`, `X-Forwarded-Access-Token`, `X-Auth-Request-*`,
`X-Remote-User` or `Remote-User`. A request that reaches Matrix without the
proxy cannot assert an identity with them.

## Roles

The mapping grants a set of Matrix roles. `require_rw` and `require_mgmt`
keep their meaning and are evaluated against the set:

| Mapped roles | Can |
|---|---|
| `[mgmt]` | Read the journal and administer document sources. Cannot apply, sync, probe, promote or run anything. |
| `[mgmt, rw]` | Everything the console offers. |
| `[ro]` | Read the registry. |

`mgmt` alone still cannot write, for an operator exactly as for a static
token.

## The mapping file

`MUNARIUM_MATRIX_OPERATOR_MAP_FILE` names a YAML file. It has the same format
as Server's console identity mapping, so one file can be mounted into both
products. Matrix ignores the optional top-level `approvals` list and the `roles` section that defines Server
console permissions. Each rule matches **one** claim and names one tenant:

```yaml
version: 1
operators:
  # Recommended: groups assigned to the application, or app roles.
  - match: { group: "00000000-0000-0000-0000-000000000001" }
    tenant: acme
    server: mgmt            # Server's console role; Matrix ignores it
    matrix: [mgmt, rw]      # Matrix's roles; omit to grant nothing here
    note: Platform operators
  - match: { role: "Munarium.Observer" }
    tenant: acme
    server: view
    matrix: [mgmt]
  # One person, by the directory's stable object id (Entra `oid`).
  - match: { oid: "00000000-0000-0000-0000-000000000002" }
    tenant: acme
    matrix: [mgmt, rw]
```

| Key | Meaning |
|---|---|
| `match` | Exactly one of `subject` (the `sub` claim), `oid`, `group` (an entry of the `groups` claim) or `role` (an entry of the `roles` claim). E-mail is not a key: it is not a stable identifier. |
| `issuer` | Optional. A rule that names another issuer never matches. |
| `tenant` | The Matrix tenant the rule grants. |
| `matrix` | Matrix roles: any of `rw`, `ro`, `mgmt`. A rule without it grants nothing in Matrix. |
| `server`, `note` | Read so a shared file parses; not used by Matrix. |

Every matching rule counts. Rules for one tenant add their roles together.
Rules that grant two different tenants are refused as ambiguous, rather than
resolved by file order. There is no default tenant and no "any authenticated
user" rule. An unknown key, a second match key, an unknown role or an empty
tenant is a startup error. The file is read at startup; restart Matrix after
changing it.

**Entra ID notes.** Entra's `sub` is pairwise per application, so it changes
if the app registration is replaced; `oid` is the stable directory object
id. A user in many groups gets a token whose `groups` claim is replaced by a
reference (group overage). Matrix detects that and refuses with its own
reason, `operator_groups_overage`, and never calls the directory to resolve
it: that would need a directory credential in Matrix. Use groups assigned to
the application (`groupMembershipClaims=ApplicationGroup`) or app roles
(`role:` rules) to keep tokens small and the mapping exact.

## Settings

| Setting | Default | Meaning |
|---|---|---|
| `MUNARIUM_MATRIX_OPERATOR_AUTH` | `disabled` | `oidc` turns operator identity on. Requires `MUNARIUM_MATRIX_AUTH_MODE=static`. |
| `MUNARIUM_MATRIX_OPERATOR_ISSUER` | — | The exact issuer (`iss`), for example `https://login.microsoftonline.com/<tenant-id>/v2.0`. Required with `oidc`. |
| `MUNARIUM_MATRIX_OPERATOR_AUDIENCE` | — | The exact audience (`aud`): the proxy's OIDC client id. Required with `oidc`. |
| `MUNARIUM_MATRIX_OPERATOR_MAP_FILE` | — | Path to the mapping file. Required with `oidc`. |
| `MUNARIUM_MATRIX_OPERATOR_JWKS_URL` | discovery | The key-set URL, for an issuer without OpenID discovery. Otherwise Matrix reads `jwks_uri` from `<issuer>/.well-known/openid-configuration`. |

Startup fails (exit 2) if `oidc` is set and a required value is missing, a
URL is not `https://` while `MUNARIUM_MATRIX_OUTBOUND_TLS` is `required` (the
default; `optional` accepts `http://`, see
[transport security](transport.md)), or
the mapping file cannot be read or parsed.

## The issuer's keys

- Matrix fetches the key set in the background at startup, retrying with
  backoff (1 s up to 60 s), then refreshes it hourly and keeps the last good
  set if a refresh fails. **Startup never waits for the issuer.** Until the
  first fetch succeeds, every operator token is refused with
  `operator_token_invalid` ("issuer keys unavailable"), and static tokens
  work as always.
- A token signed with a key id Matrix has not seen triggers one refetch, at
  most once a minute, so an issuer's key rotation is picked up without
  letting a stream of bad tokens hammer the issuer.
- Matrix resolves the issuer's host with its own DNS resolver (hickory), not
  the C library's. In the static musl image on an IPv4-only container
  network, the C library's resolver was observed to return only IPv6
  addresses for a major identity provider, which made every fetch fail.
- Redirects are not followed, both documents are capped at 1 MiB, a key set
  of more than 64 keys is refused, and fetch errors are logged without the
  URL.
- **Egress.** Matrix must reach the issuer's discovery and key endpoints. If
  network policy restricts Matrix's egress, allow those hosts.

## The journal

Every journal row written for a caller names it in `actor`:

| Caller | `actor` | `actor_display` | `via` |
|---|---|---|---|
| A verified operator | `<issuer>#<subject>` | The `name` claim, else `preferred_username`, else `email` | `server-console` |
| Server's console in shared-credential mode | `shared:<tenant>:<roles>` | — | `server-console-shared` |
| A static token | `<tenant>:<roles>` | — | the route's plane, usually `api` |

Before 1.6.0, `actor` was empty on every row except promote's.

`via` is decided by how the caller authenticated, never by a request field.
An apply in place with either console value raises the "drifted from git"
flag, as the 1.5 console's `admin-ui` did, and a later apply by any other
plane clears it. Rows written by the 1.5 console keep `via = admin-ui`; they
are not rewritten.

**Promotions.** With operator identity on (`MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`),
`PromoteRequest.actor` is ignored for **every** caller: a verified operator
is recorded as themself, a shared console call as its shared label, and a
static token as `<tenant>:<roles>`. Nobody can name somebody else. With
operator identity off, the 1.5.3 behaviour is kept: a caller may name the
person it acts for, and the promotion defaults to the credential.

Display names are cleaned before they are stored or shown: control
characters and Unicode bidirectional formatting characters (overrides,
embeddings, isolates and marks) are removed, so a name cannot be made to
render as somebody else's, and the result is capped at 200 characters.

## Shared-credential mode

Under token sign-in, Server's console has no operator token. It then calls
Matrix with a static token and `X-Munarium-Console-Session: <console session
id or "legacy">`. Matrix records `via = server-console-shared`,
`actor = shared:<tenant>:<roles>`, and the session id in the row's payload
(the row stays marked redacted: the session id is not request data).

**The header is labelling only.** It grants no role, removes none, and
changes no authorization decision: every route answers a request with it
exactly as it answers the same bearer without it, apart from the refusal of
a malformed value below. Its only effect is that the journal row says
honestly that a shared credential, not a verified person, made the call. A value that is not 1 to 128 letters, digits, `.`,
`_`, `:` or `-` is refused with `console_session_invalid`. When an operator
token is present, the session header is ignored.

## `GET /v1/whoami`

Any authenticated caller, on every role. It returns what Matrix resolved:
`tenant`, `roles`, `operator` (true for a verified operator), `issuer`,
`subject`, `display_name`, the `actor` and `via` Matrix would journal, and
`auth_disabled`. Server's console uses it to show the operator what Matrix
thinks of them and which actions to offer. It is a description, not an
authorization: every route still checks the caller itself. See the
[REST reference](../api/rest.md#identity).

## Scope and known limits

These are deliberate in 1.6.0 and recorded so nobody mistakes them for
coverage:

- **REST and MCP operator identity.** The REST and MCP endpoints share
  operator authentication. Server's console uses REST. The gRPC query plane
  authorizes and journals calls using the static credential.
- **A static token is named by its credential.** Its `actor` is
  `<tenant>:<roles>`, which identifies the token's grant, not a person or a
  particular token. Two tokens with the same tenant and role journal the
  same actor. Per-person audit needs operator identity.
- **The header without operator identity is refused, not ignored.** A
  request carrying `X-Munarium-Operator-Token` to a Matrix with operator
  identity off is `400 operator_auth_not_configured`, so a misconfigured
  deployment fails loudly instead of quietly running the console as the
  service token.
- **Stale keys.** If every refresh fails, Matrix keeps verifying against the
  last key set it loaded, for as long as refreshes keep failing. A key the
  issuer has withdrawn stays trusted until a refresh succeeds. The refresh
  failures are logged at `warn` on every retry. An issuer key compromise is
  handled at the issuer and by restarting Matrix once its keys are
  reachable.

## What this does not defend against

- **A compromised Server** can replay the tokens of operators who use the
  console during the compromise, until each token expires, with those
  operators' roles. It cannot act as an operator who is not signed in, and
  it cannot raise anyone's role. Keep the service token `ro` in a
  proxy-only deployment, so Server holds no Matrix write credential.
- **A stolen ID token and a stolen service token together** act as that
  operator until the ID token expires. Short token lifetimes and network
  policy that admits only Server to Matrix's API limit this.
- **Revocation** takes effect at token expiry or when the mapping file
  changes and Matrix restarts. Matrix does not call the identity provider
  per request.

## Tests

The verification cases run against a locally generated issuer and key on
every test run: `cargo test -p munarium-matrix-server --lib operator`. The
token checks (size, algorithm, key type, key use, `azp`, the refetch limit)
and the key fetch (body cap, redirects, timeout, the discovery issuer, the
`jwks_uri` scheme, against a local stub issuer) are in
`operator::security_tests`; each was checked to fail with its guard
removed. The journal case runs on PostgreSQL in `test.ps1 -Postgres`. Two black-box
scenarios check the deployed service:
`identity.plain_forwarded_headers_grant_nothing` and
`identity.an_operator_token_is_never_a_credential_alone` in the
[conformance registry](../../conformance/SCENARIOS.md). A live sign-in
through a real identity provider is qualified separately, in Munarium's
1.6.0 release qualification.
