# Capability report

Use `GET /v1/capabilities` or `mmp.v1.ServerApiService/GetCapabilities`
with an empty `ServerApiRequest`. Both return the same JSON representation
(inside `ServerApiResponse.body` on gRPC). Request a capability JWT with
the explicit `capabilities_read` scope through the [token issuer](rest.md#authentication-and-the-uid-contract).
The token determines the tenant. The usual subject, expiry and revocation
rules apply. No static role or other scope includes this grant. On its own
it grants no data access, token issuance or administrative changes.

```console
curl --fail --cacert "$CA" -H "Authorization: Bearer $REPORT_TOKEN" "$BASE/v1/capabilities"
```

## Read a response

In report format 1, check `report_version` before interpreting fields.
`tenant_id` identifies the caller's tenant. `coverage` is always
`answering_replica`. Two calls during a rollout can reach different builds
or settings. `component_versions.server` is the responding binary's version.
`component_versions.matrix_contract` is the wire version compiled into
Server. Server makes no request to Matrix, Lens or a model provider.

Compare `installation_id`, `continuity` and `recovery_epoch` before reusing
a prior observation. In PostgreSQL, `current` means the installation UUID
and epoch match an independently retained pair supplied at startup.
`unknown` means that evidence is missing, invalid or different. Memory
stores report `ephemeral` and a fresh UUID at each start. Only `current`
has a non-null epoch. A match cannot detect an unannounced restore within
the same epoch. Follow the [restore procedure](../ops/backup-restore.md#installation-identity-and-recovery-epoch)
even then. Invalidate prior results on a changed identity, changed epoch or
uncertain history. Keep the operator's record outside the backup.

For the same tenant, installation and catalogue, compare
`configuration_revision` for equality. This opaque value covers only
the effective store type, revocation flag, MCP enablement and presence
of a Matrix endpoint, plus audit export enablement. It excludes secrets, addresses and provider
configuration. It can return to an earlier value. Heartbeats and observations
can change without a configuration change. Compare `observed_at` (UTC) and
individual entries as well. A read keeps the normal interaction audit
without the report body. It changes no business records.

## Catalogue 3

Each entry in `capabilities` has an `id`, integer `version`, `status`, fixed
`reason`, `observed_at` and `stale`. The table states the proposition being
assessed. Require a known identifier and version with a fresh `enabled`
result before relying on it. Ignore unknown fields and identifiers. Treat
missing entries and unfamiliar status or reason codes as unverified.
A new meaning requires a new version and matching suffix. Keep prior
definitions when adding entries and increment `catalogue_version`.

| Identifier | Version | Meaning |
|---|---|---|
| `server.report.1` | 1 | This replica serves the capability report. |
| `server.token.revocation.1` | 1 | This replica consults recorded revocations for capability token IDs. Requires PostgreSQL. |
| `server.mcp.1` | 1 | This replica enables the MCP endpoint. Individual tools require their own grants. |
| `matrix.contract.1` | 1 | The configured Matrix service matches the compiled wire contract. A configured URL alone cannot verify a match. |
| `server.peer.version.1` | 1 | Live heartbeats in this environment agree with this build version. A difference rules out exact agreement. |
| `server.replica.coverage.1` | 1 | Every serving replica has been checked. |
| `server.active.checks.1` | 1 | Active checks have verified the configured services. |
| `server.target.comparison.1` | 1 | This installation meets the requirements of a target release. |
| `server.audit.export.1` | 1 | This replica is configured to export audit metadata. Delivery is checked separately. |
| `server.review.1` | 1 | This replica serves the review queue. Review rights and current subject access are required. |
| `server.certified.answers.1` | 1 | This replica supports certified answers in PostgreSQL. Each collection requires explicit opt-in. |

The revocation entry reports whether the replica checks recorded revocations
for all capability token IDs. With the HS256 check disabled, Ed25519 tokens
still undergo revocation checks. An application token also requires a live
registration that still permits the grant on every request.

| Status | Reason | Interpretation |
|---|---|---|
| `enabled` | `serving`, `configured_on` | The report is being served or the local feature is enabled with its prerequisites. |
| `disabled` | `configured_off` | The setting is off or no Matrix endpoint is configured. |
| `incompatible` | `version_mismatch` | A live heartbeat in this deployment environment reports a different build. This concerns exact version equality only. |
| `unverified` | `not_checked`, `partial_coverage`, `observation_expired` | Server has no check result, sees only part of the deployment or has only expired observations. |
| `unavailable` | `postgres_required` | The revocation setting is on but the memory store cannot consult the PostgreSQL revocation list. |

The observation time for a local setting is the time Server inspected it.
For peer versions, Server uses the newest differing live heartbeat, otherwise
the newest live heartbeat. If only expired rows remain, the newest retains
its original timestamp and `stale` is true. Expiry uses the database clock.
After pruning, there may be no observation at all. Agreement among observed
builds cannot establish complete coverage. Active checks, replica coverage
and target comparison always remain unverified in this version.

This catalogue omits store readiness, authentication mode, inference stage
availability, live component discovery, the limits table, application
credentials and original documents. A report cannot establish access to a
particular resource. See the [OpenAPI contract](openapi.json) for wire types.
