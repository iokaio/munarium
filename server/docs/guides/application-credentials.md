# Application credentials

Use a registered application for a service that acts as itself. Its key can
only be exchanged for a short-lived capability token. Server assigns the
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

## Exchange and use

Send the key as the bearer in the authorization header or metadata on
`POST /v1/application-tokens` or `ServerApiService.ExchangeApplicationKey`.
Supply the registration's tenant and ID. Never put a credential in JSON,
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

The restricted `application_audit` table records each successful operation
and each refusal after a matching key separately. Replicas count unknown
key IDs and wrong key proofs in separate rows per tenant and application
in fixed five-minute windows on the PostgreSQL clock. A recorded key ID is
one example. Refused token uses are counted per tenant, token ID and reason
in the same windows. `refusal_window` gives the window start and
`attempt_count` gives the number of attempts. Individual records have no
window and count as one. An unknown application leaves no row.
`access_tokens` retains issue and revocation metadata.

## Further work

Delegating for a user still requires verified issuer and audience, current
directory authority and a purpose. A user ID alone cannot establish delegation.
Scheduled work needs its own workload identity and review policy. The next
part must stop issuance and renewal when the directory is unavailable and
bound existing delegated grants to 15 minutes. Cloud identity and console
administration remain outside this API.
