# Application credentials

A registered application can act as itself or request [read grants for a user
or a scheduled service](#read-grants-for-a-user-or-a-scheduled-service).
In the default mode its key exchanges for a short-lived capability token. Server assigns the
application ID and uses it as the token subject. An accountable owner names
the person or team responsible for review. The owner is never the subject.

## Prepare the replicas

Use TLS, static authentication and one shared PostgreSQL database. Apply
migration 0109 through normal Server startup. Keep the existing static tokens
and HS256 secret while older tokens are in circulation. Revocation checks
default to on. Each PostgreSQL replica reads the indexed issuance row at use.
Application tokens also require the live registration. The HS256 opt-out
`MUNARIUM_TOKEN_REVOCATION_CHECK=false` cannot disable Ed25519 checks.

Set `MUNARIUM_TOKEN_ED25519_FILE` to a protected file containing the JSON
below, or supply its contents in `MUNARIUM_TOKEN_ED25519`. The inline value
takes precedence. Replace the placeholders in your secret store. Use standard
base64 with padding, PKCS#8 DER for the signing key and raw 32-byte public
keys for verification. Key identifiers are distinct, 1 to 64 ASCII letters,
digits, dots, underscores or hyphens. Never reuse an identifier.

```json
{
  "signing": {"kid": "current", "key": "<base64 private key>"},
  "verification": [{"kid": "previous", "key": "<base64 public key>"}]
}
```

Server derives the active public key. Omit the verification list when there
are no other keys. To roll out or rotate, first install the new public key
on every replica, under its future identifier. A bundle with only public keys
can verify Ed25519 tokens while ordinary issuance still uses the HS256 secret.
Restart each replica after changing its bundle. Once all replicas can verify
the new key, move it from the verification list to the signing slot on
issuers and retain the previous public key until its last token expires.
Older HS256-only replicas refuse Ed25519 tokens. Complete the upgrade before
enabling issuance. A server without a bundle keeps HS256 and static tokens.

## Register and issue a key

Send JSON to `POST /v1/applications` or call `ServerApiService.ManageApplication`
with the same JSON body. Use a static `mgmt` bearer and the operator UID in
`X-Munarium-Uid` or `munarium-uid`. The credential determines the tenant.
Only a management credential can grant [audit access](../ops/mcp.md#give-an-auditor-access)
to a named person. Application registration and key exchange both reject
`audit_read`, `ops_read`, `review` and any other scope reserved for named people,
even when the request also includes ordinary scopes.
The management role itself cannot read evidence. All deadlines and token
lifetimes below are in seconds, with absolute times measured from the Unix epoch.

```json
{
  "action": "register",
  "operation_id": "register-reader-1",
  "registration": {
    "name": "manual-reader",
    "owner": "Support engineering",
    "scopes": ["query"],
    "access_level": 2,
    "compartments": ["manuals"],
    "runbooks": ["support"],
    "max_ttl_secs": 300,
    "expires_at": 1924992000
  }
}
```

Use the returned `application_id` for subsequent operations. Set the expiry
to the next required review if it comes first. The maximum lifetime is 1 to
86,400 seconds. The registration begins active at revision 1.

| Action | Fields in addition to `action` and `application_id` | Effect |
| --- | --- | --- |
| `describe` | None | Read the current registration, state, revision and key metadata. |
| `issue_key` | `operation_id`, `expires_at` | Receive `key_id` and a one-time `key`. The key must expire by the registration deadline. |
| `revoke_key` | `operation_id`, `key_id` | Stop new exchanges with that key. |
| `revoke_token` | `operation_id`, `jti` | Refuse the issued token at its next use. |
| `replace` | `operation_id`, current `revision`, complete `registration` | Replace the ceiling and advance its revision. |
| `set_state` | `operation_id`, current `revision`, `state` | Set `active`, `suspended` or permanent `revoked` and advance the revision. |

Store the returned key in the application's secret store. Server retains a
SHA-256 digest. Issue a second key to rotate, switch the workload, then
revoke the old key or let it expire. At most two keys can be live. Key
retirement stops new exchanges. Revoke a token or the whole application
to stop existing tokens. Successful exchanges update last use at most once
every five minutes per key.

## Exchange and use as the application

Send the key as the bearer in the authorization header or metadata on
`POST /v1/application-tokens` or `ServerApiService.ExchangeApplicationKey`.
Supply the registration's tenant and ID. Never put an application key in JSON,
a URL, an operation ID or the UID header.

```json
{
  "tenant": "example",
  "application_id": "<returned application ID>",
  "operation_id": "request-42",
  "scopes": ["query"],
  "access_level": 1,
  "compartments": ["manuals"],
  "runbooks": ["support"],
  "ttl_secs": 120
}
```

Each list is explicit. An empty runbook list permits no runbook. At least
one scope is required. A request outside the registration is refused as a
whole. Choose a lifetime that ends by the review deadline. Use the returned
`token` as the data-plane bearer and omit the UID or supply the application
ID. Keep the `jti` for revocation. The receipt also identifies the application,
registration revision, key, signing key and expiry.

Retry a mutation with the same operation ID, body, tenant and operator UID
or application key. The transaction stores a permanent receipt. An exact
retry returns public fields only. Changed inputs return `idempotency-mismatch`.
If the first response was lost, revoke the identifier from the receipt and
issue again with a fresh operation ID. Keep IDs unique within the caller's
tenant and use the same key for reconciliation while it remains valid.

Every use checks current authority. A narrower registration stops an issued
token that exceeds it, even on another replica. An open session also requires
the presented application token to cover its stored level, compartments and
runbook. Start a new session if clearance has fallen. Database failure refuses
application tokens. A failed database read returns `storage-error` on REST
and MCP and `INTERNAL` on gRPC. Keep the credential during an outage.
A missing issuance row still returns `unauthenticated`. See the
[error registry](../api/errors.md) for owner refusals.

The restricted `application_audit` table records successful operations.
Replicas count unknown, incorrect, expired, revoked and suspended keys
separately per tenant, application and reason in fixed five-minute windows
on the PostgreSQL clock. The same limit applies to failed grant proofs,
denied grant authority and proof reuse. A recorded key ID is one example.
Refused token
uses are counted per tenant, token ID and reason in the same windows.
`refusal_window` gives the window start and `attempt_count` gives the
number of attempts. Individual records have no window and count as one.
An unknown application leaves no row. `access_tokens` retains issuance
and revocation metadata.

## Read grants for a user or a scheduled service

Use a separate registration for each mode. Add `"grant_kind": "user"` or
`"grant_kind": "service"` to the registration above. The mode is permanent.
Those keys require a grant request on every exchange. Omit the field to
keep the original self-only mode. Apply migration 0121 and upgrade all
replicas before enabling grants. Older replicas reject the new registration
shape and cannot verify the new Ed25519 `grant-` token IDs.

### Configure tenant rules

Set `MUNARIUM_GRANT_POLICY_FILE` on each replica to a protected local JSON
file. Replace the example IDs with the two IDs returned at registration.
Use a positive revision per tenant. Tenant and rule IDs may contain 1–100
ASCII letters, digits, periods, hyphens or underscores. Use public labels
because startup errors identify invalid rules by tenant, rule and index.

```json
[
  {
    "tenant": "example",
    "revision": 1,
    "rules": [
      {
        "id": "support-readers",
        "application_id": "application-reader",
        "purpose": "support",
        "principal": {
          "kind": "user",
          "issuer": "https://identity.example",
          "audience": "munarium-example",
          "group": "support"
        },
        "scopes": ["query"],
        "access_level": 1,
        "compartments": ["manuals"],
        "runbooks": ["support"],
        "max_ttl_secs": 300
      },
      {
        "id": "nightly",
        "application_id": "application-reports",
        "purpose": "daily-report",
        "principal": {
          "kind": "service",
          "service_id": "report-job",
          "owner": "Support engineering",
          "review_at": 1924992000,
          "suspended": false
        },
        "scopes": ["query"],
        "access_level": 1,
        "compartments": ["manuals"],
        "runbooks": ["support"],
        "max_ttl_secs": 180
      }
    ]
  }
]
```

For a user, specify exactly one of `subject` and `group`. The first compares
the signed subject exactly. The second requires the group in a complete
signed group list. Server makes no directory query. A missing or ambiguous
match for this application, purpose and principal refuses the request.
Use one Server audience per issuer in a tenant and keep the issuer and
audience pair unique to that tenant. All its rules must agree on
`jwks_url` if supplied. Otherwise Server discovers the signing keys from
the configured issuer. Use HTTPS. Plain HTTP is limited to loopback tests
when outbound policy permits it.

Increase the tenant revision whenever any rule changes, including a
service suspension or review extension. Restart the replicas with the new
file. The first replica activates the revision and rules digest in
PostgreSQL. A lower revision or different rules at the same revision
fail startup. A replica with missing or stale rules cannot issue or use
a grant for that tenant. To withdraw all rules across the fleet, activate
a higher revision with `"rules": []` before removing the tenant locally.
Removing the file on one replica only disables grants there.

### Exchange

Use the same key, route and request fields as for self exchange. Add one
of the following objects to the JSON body under `grant`.

```json
{
  "rule_id": "support-readers",
  "purpose": "support",
  "identity_token": "<fresh signed identity token for this Server>"
}
```

```json
{"rule_id": "nightly", "purpose": "daily-report"}
```

The service supplies no user proof. Its ID must differ from its owner and
application. A suspension or elapsed review stops issuance and use. No
grant can extend past its registration or service review deadline.

Server checks the application key before contacting the issuer. It
rechecks the key and registration under lock before issuing. For a user,
the issuer signature, key type, issuer, sole audience and time checks must
pass. The proof must be unexpired, issued within ten minutes and at most
60 seconds ahead of the Server clock. If present, the authorized party must
match the audience. A UID, static credential or header cannot prove a user.
A wrong or additional audience fails before proof consumption because
Server cannot treat a token for another recipient as its own.

The first eligible application to complete the exchange consumes the
proof across all applications. PostgreSQL records a unique digest of the
issuer and assertion ID, or the issuer and signed input when the token
has no ID. This prevents a second issuance even in concurrent requests.
The proof names Server as recipient. It does not select which eligible
application may present it first. Protect it in transit and issue a fresh
one for each exchange. Each renewal needs current issuer keys. A key
outage returns `issuer-keys-unavailable`. Already issued grants remain
usable under their existing limits until expiry or loss of authority.

Both modes allow only `query` and `evidence_read`. Answer feedback and
named-person scopes are excluded. The complete request must fit both the
registration and the matching rule, including level, compartments, runbooks
and lifetime. The maximum is 900 seconds. The response adds `kind`,
`subject`, `uid`, `purpose` and `policy_revision` to the receipt. Use
this opaque UID or omit the UID on reads. It identifies the principal
within this tenant and application. A different principal cannot inherit
an open session. A changed registration or tenant rule revision invalidates
all affected grants at the next use, even if the rights would still fit.
A renewed grant must still cover the saved session clearance.

### List, reconcile and revoke

Send an active key as bearer to `POST /v1/application-grants` or
`ServerApiService.ManageApplicationGrants`. Include `tenant` and
`application_id` in every body. Only this application's grants are visible.

| Action | Additional fields | Result |
| --- | --- | --- |
| `list` | Optional `after` | Up to 50 grants ordered by ID, including expired and revoked records. Supply `next` as `after` until it is null. |
| `receipt` | `operation_id` | Public issuance or revocation receipt, also available after key rotation. |
| `revoke` | `operation_id`, `jti` | Stops the named grant at its next use on every replica. |

For example, send `{"tenant":"example","application_id":"application-reader","action":"list"}`.
Grant operation IDs are unique per application across exchange and
revocation. An exact retry returns the receipt without a bearer. Changed
inputs conflict. If the response was lost, look up the receipt, revoke the
grant and start again with a new operation ID and fresh proof for a user.

The interaction record and restricted answer trace identify the application
and subject. Trace attribution follows the issuing grant used for that turn.
Older records may lack this link. Restrict access to the policy, audit
history, receipts and backup copies as identity data. Credential endpoints
omit request bodies from interaction history and redact responses.

Before serving a restored database, reconcile revocations, policy revisions,
registrations, key state and consumed proofs with the latest authoritative
records. A missing grant row fails closed. A stale backup alone cannot
show events after the backup. If current records are unavailable, keep the
deployment offline, retire affected keys and grants, advance policy revisions
and wait out outstanding proofs before enabling fresh exchanges.

Cloud workload identity and console administration are outside this API.
