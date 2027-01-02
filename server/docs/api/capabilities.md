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

## Features that need PostgreSQL

`postgres_features` lists every feature without a complete memory store, with
its `id`, `description` and `support` on this replica:

| Support | Interpretation |
|---|---|
| `stored` | PostgreSQL is configured and holds the records of the feature. |
| `refused` | The feature needs PostgreSQL. Its routes refuse the request, or Server does not start with its setting. |
| `not_recorded` | The feature answers, but Server keeps no record of the call. |
| `until_restart` | The feature answers. Its records last until the process ends, as all records of the memory store do. |

With PostgreSQL, every entry reports `stored`. Without it:

| Feature | On the memory store | Covers |
|---|---|---|
| `retrieval` | `refused` | Collections, sources, indexes, search and answers from them. |
| `original_documents` | `refused` | Reading the original file of a source. |
| `ingest` | `refused` | Uploads of documents, single, in batches and in bulk. |
| `session_holds` | `refused` | Holds on the turns of sessions. |
| `source_retention` | `refused` | Retention and removal of sources. |
| `vocabulary_settings` | `refused` | Vocabulary settings of a tenant. |
| `certified_answers` | `refused` | Certified answers. |
| `inference` | `refused` | Inference endpoints of a collection, their checks and their report. |
| `runbooks` | `refused` | Stored runbooks and their runs. Checking a runbook works on both stores. |
| `sessions` | `refused` | Question sessions and their turns. |
| `evaluations` | `refused` | Evaluation runs from the console and their results. |
| `authoring` | `refused` | Drafts of runbook sets. The pattern catalog works on both stores. |
| `usage_reports` | `refused` | Reports of usage, cost, audit, evidence, sessions, runbooks and Matrix. |
| `monetary_budgets` | `refused` | Price lists, recorded costs and their report. |
| `command_recovery` | `refused` | Protection against running a command twice after an interruption. |
| `index_artifacts` | `refused` | The catalog of index files, their checks, bindings and rebuilds. |
| `index_promotion` | `refused` | Putting a checked index file into service. |
| `index_build_jobs` | `refused` | The queue of index builds. |
| `retrieval_rollout` | `refused` | The choice between PostgreSQL search and index files for each scope. |
| `mcp_tools` | `refused` | Calls of MCP tools, and named tool sets. Each call needs its audit record. |
| `quotas` | `refused` | Limits on requests and stored bytes. On the memory store, Server does not start with a quota operator. |
| `audit_export` | `refused` | Export of audit metadata. On the memory store, Server does not start with an export file. |
| `applications` | `refused` | Registered applications, their keys, tokens and grants. |
| `answer_trace` | `refused` | The stored trace of an answer. Each read needs its audit record. |
| `access_token_records` | `refused` | The list of issued capability tokens and their revocation. |
| `access_token_issue` | `not_recorded` | Issue of capability tokens. Without a record, a token stays valid until it expires. |
| `interaction_audit` | `not_recorded` | The record of each request. |
| `provider_settings` | `until_restart` | Model providers and token limits of a tenant. |

`stored` says nothing about a setting that turns a feature on. Ignore unknown
identifiers, and treat an unfamiliar `support` value as unverified. The field
was added in 1.7.0. Earlier Servers omit it.
