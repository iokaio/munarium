# munarium-server REST API

This source reference targets **Server 1.5.0**. MMP stays
major 1, and existing `/v1` and `/v1.2` route prefixes remain unchanged. See the
[1.5 release and upgrade guide](../guides/server-1.5.md) for upgrade duties.

Management-only `GET/POST /v1/source-retention` lists durable source policy or
applies denial, holds and optional PostgreSQL original-byte cleanup. See
[source retention](../ops/source-retention.md) for exact scope and restore duties.

Management-only `GET/POST /v1/session-holds` lists, sets and ends holds that keep the turns
of a session beyond the [session retention](../guides/server-1.7.md#remove-old-turns).

PostgreSQL management callers can inspect or activate tenant-scoped guarded
command recovery at `GET/POST /v1/command-recovery`, and inspect claim metadata
at `GET /v1/command-recovery/receipt?key=...`. See the
[activation, retry and rollback contract](../ops/command-recovery.md).

**Server 1.6.0 additions (unreleased).** `GET /v1/sessions/{id}` returns each
recorded turn's `skipped` list: the permitted collections the turn did not
search, each as `{collection, reason}`, where `reason` is `no_active_index`.
An empty list means none was skipped. The member is absent on turns recorded
before 1.6.0 (migration `0097_session_turn_skipped.sql` adds the column), which
did not record it. `SessionService.GetSession` carries the same array as
`SessionTurn.skipped_json`, empty when not recorded.

**ClearView additions (Server 1.5, release ready).** Each is opt-in or
an optional member; an omitted option returns the v1.4 response byte for byte.
See [wire compatibility](../reference/wire-compatibility.md#clearview-phase-2-explain-a-retrieval-result).

- `POST /v1/search` accepts `disclose_execution: true` (R1) and then adds an
  `execution` object: `version` (1), `engine` (`postgresql` or `datastore`),
  `lexical_domain`, and `legs[]` with `leg`, `candidate_limit`, `fetched` and
  `exhausted`. A `null` member was not measured by that engine; it is unknown,
  never zero. PostgreSQL reports neither fetch counts nor exhaustion.
  Since 1.7.0 `POST /v1.2/search` accepts the same field and returns the same
  object. Older Servers refuse the field there with `invalid-input`.
- A runbook version with `spec.completion.multiCollection: true` adds
  [`completion.multi_collection`](../guides/multi-collection.md) to completed
  answers and their transcripts. It identifies cited collections, unsearched
  visible collections and pairs of verified quotations. The list is never exhaustive.
  Since 1.7.0 `POST /v1.2/query` and `POST /v1.2/answers` accept
  [`multi_collection: true`](../guides/multi-collection.md#ask-a-single-question)
  and return the same report in `multi_collection`.
- A completing turn can return [`completion.statement_support`](../guides/statement-support.md#read-the-receipt)
  when its pinned runbook opts in. A strict refusal returns HTTP 424
  `statement-support-refused` or a terminal SSE `error`. No new request field is needed.
- `POST /v1/sessions/{id}/turns` and `/turns/stream` accept
  `collection_availability` (C1, the shared semantics in hub ADR 0021, accepted).
  Omitted keeps v1.4: a member with no active index is listed in `skipped` and
  any other member failure fails the turn. `report` returns the verified,
  authorized results of the members that completed and a `coverage` object:
  `policy`, `complete`, `members[]` (`collection`, optional `layer`, `stage`
  `search` or `probe`, `outcome` `complete`, `empty` or `unavailable`, `hits`,
  and a content-free `reason`: `no_active_index`, `engine_unavailable`,
  `search_failed`, `inference_unavailable` or `binding_timeout`) and
  `withheld_claims` (`absence`, `exhaustive_coverage`
  while any member is unavailable). Only collections the session can see
  appear; a hidden collection contributes no outcome, name, count or
  diagnostic. A completion over a partial read receives a coverage notice
  forbidding absence and exhaustive-coverage claims across the read. The answer
  is refused with 424 `required-evidence-unavailable` under `require` when any
  visible member is unavailable, under `report` when no member completed, and
  when a required research-profile layer is missing a member. Authorization,
  `source-denied`, invalid input and provider errors still fail the turn.
  Streamed `probe` and `retrieval` stages carry the same `outcome` and `reason`.
- Problems (R11) may carry `retryable` and `retry_action` (`repeat`,
  `retry_later`, `reread`, `inspect_outcome`). See [errors.md](errors.md#retry-guidance).

Token accounting evidence uses management-only `GET /v1/budgets/{id}/evidence`,
`GET /v1/budgets/{id}/adjustments`, `POST /v1/budgets/{id}/adjustments`, and
`GET /v1/reports/budget-usage?day=YYYY-MM-DD`. See
[late token evidence](../tokenbudgets.md#late-token-evidence-and-accounting-quality)
for decimal strings, correction replay, original-day debt and report coverage.

Optional monetary accounting uses `GET /v1/reports/money`,
`GET /v1/monetary/prices`, `POST /v1/monetary/prices` and
`POST /v1/monetary/observations` (PostgreSQL, management role). The existing
`GET /v1/reports/cost` remains token-only. See the
[monetary accounting contract](../guides/monetary-accounting.md) for schemas,
coverage, tariff semantics and reconciliation.

Server 1.1 accepts `ollama` on the existing provider routes with an explicit base
endpoint and optional credentials. Named health checks verify configured models;
`/healthai` covers cloud defaults in legacy mode, or capped tenant configs in
[managed diagnostics mode](../tokenbudgets.md#operator-diagnostics). See the
[Ollama guide](../guides/ollama.md) for configuration, routing and limitations.

Session turns with `complete: true` apply an allowed `model_override` to both
model-based query expansion and answer generation. Without an override, each
task retains its configured runbook model. Invalid or disallowed overrides are
rejected before query-expansion provider calls, even when expansion is optional.
Server 1.1.1 corrects the original 1.1.0 behavior, which applied the override
only to answer generation. Selecting a higher tier also applies it to expansion
and can increase that step's cost and latency. Progress events report actual provider/model
identities for each paid step.

**Status: live.** Every `/v1` and `/v1.2` route (Command/Query, shapes, ingest, retrieval, providers,
runbooks) plus the meta routes carries OpenAPI annotations, and the spec declares the
`bearerAuth` security scheme. This document is the human guide; the machine
truth is [openapi.json](openapi.json) (generated from the `munarium-api-types` structs by
`munarium-server openapi`, served live at `GET /openapi.json`, browsable at `GET /docs`).

## Base URL and versioning

Core routes remain under `/v1/`; Server 1.2 adds `/v1.2/` vocabulary, search and answer routes. Server 1.2.1 adds collection queries, governance and publication authorization under the same `/v1.2/` prefix. The REST plane listens on **:8080** in-container and is
served on **:443** through the gateway in deployed environments.

```
https://<host>/v1/...
```

## Authentication and the uid contract

`Authorization: Bearer <token>` — choose the credential for the operation.

- **Static token** (`MUNARIUM_AUTH_MODE=static`): maps to `tenant:role`, role ∈
  `rw | ro | mgmt`. The control plane (shapes, providers, runbooks, ledger)
  takes `rw`/`ro`; the management plane (`POST /v1/access-tokens`, reports)
  takes `mgmt`.
- **Application key** for `POST /v1/application-tokens` and
  `POST /v1/application-grants`. Both accept the key as bearer without a UID. See [application credentials](../guides/application-credentials.md).
- **Capability JWT** signed with HS256 or Ed25519 by
  `POST /v1/access-tokens`. Application exchange always signs with Ed25519.
  Tokens carry `{sub, ten, lvl, cmp, scopes, rb, jti, exp}` and can include
  `mcp_sets` on ordinary issuance.
  Data-plane credentials for sessions, search, checked answers and publication
  authorization (`query`), file ingestion (`ingest`), collection vocabulary
  management (`vocabulary`), and the `findings`/`evidence` service operations.
  Governance reads and writes require static `rw` credentials.

The token issue request accepts `mcp_sets` as an optional array of up to 16
distinct set names. Absent or empty means `research` for MCP. The token listing
includes `mcp_sets` when the issuance audit records a nonempty claim.
See [MCP tool sets](../ops/mcp.md#tool-sets).

Only management may issue `ops_read` to a named holder. Combine it with
`mcp` and `"mcp_sets":["operator"]` for [operational summaries](../ops/mcp.md#give-an-operations-assistant-access).
It grants no access to native management reports or actions. The gRPC
`AdminService` accepts the same scope and set names.

OIDC is deliberately **not** implemented: user authentication belongs to the
enterprise API-management layer in front of munarium-server — the full rationale
and division of responsibilities is [../security-posture.md](../security-posture.md).

**UID contract.** Except for application key exchange and grant management, each `/v1` or `/v1.2` request must carry `X-Munarium-Uid: <uid>` — the
end-user id the API-management layer authenticated. Missing → `400
uid-required`, unless the bearer is a capability JWT: there the token's `sub`
supplies the uid, since the header could only agree with it anyway. With a
capability JWT a header that is present must equal the token's `sub`
→ `403 uid-mismatch` otherwise. The uid attributes every log line and every
row in the interaction audit (requests + responses, bodies capped at
`MUNARIUM_INTERACTION_BODY_MAX`). Application management and exchange omit
request bodies and redact responses in interaction records. Responses echo a valid `x-munarium-request-id` or supply a new one, including on early refusals. See [Following a request](../../../docs/reference/telemetry-profile.md#following-a-request).

Every request is tenant-scoped by its token. There is no cross-tenant read path outside the Admin API.

### Capability report

`GET /v1/capabilities` requires a capability JWT with `capabilities_read`.
Existing scopes and static roles grant no report access. See the
[report fields and catalogue](capabilities.md) for version handling,
status reasons, freshness and recovery continuity.

## Session transcripts

For an access token, `GET /v1/sessions/{id}` checks current permission for
each collection that contributed a stored passage, including hits and
provenance envelopes. A search that returned no passage adds no requirement.
The same check applies to ordinary turns, reports and the MCP session page.
If any required permission is missing, the entire read returns 403 without
naming the collection. Restoring access makes the stored turns readable
again. Static control and management credentials keep their existing access.

`GET /v1/sessions/{id}` returns all turns. For a long session, read it in
parts: `limit` is the largest number of turns to return, the earliest first,
and `after_ordinal` leaves out all turns up to that number. A reply with fewer
turns than `limit` is the last one. The check above then covers the turns that
are returned.

`POST /v1/sessions/{id}/close` checks the caller before closing, then checks
whether the transcript may be returned. A 403 can mean that the session is
closed and the turns were withheld. Repeating the close is safe.

## Idempotency

Every **core command** request (the version/claim/event/promise/anchor/counter writes under
`/v1/versions...`) **requires** an `Idempotency-Key` header. Replaying the same key
with the same request body returns the recorded response; the same key with a different body is
rejected with problem type `idempotency-mismatch` (HTTP 422). Records are namespaced per
transport plane: reusing one key for a REST command and its gRPC twin is a mismatch (422),
never a cross-format replay. The un-keyed writes (shapes, sources,
ingests, index build, providers, runbooks, approve) take no key — repeating a
source upload with the same tenant, path and bytes preserves the current source —
and `PUT /v1/versions/{id}/digests` (an upsert by definition) is exempt.
The [feedback and proposal](#answer-feedback-and-vocabulary-proposals)
and [review](#review-queue) POSTs also require a key. Review actions
share a separate tenant key space across both transports. See [idempotency scope](errors.md#idempotency-scope).

## Optimistic concurrency

Command bodies accept `expected_head` (the lineage head seq you read). A mismatch returns
HTTP 409 with problem type `head-conflict` — a normal, retryable outcome: re-read, re-decide, retry.

## Point-in-time reads

Source denial applies to pinned as well as active index versions. Affected
versions return HTTP 410 `source-denied` on read, activation or rollback.
From Server 1.5.3, rerunning a prefix- or media-bound collection's runbook
builds a new version without denied matches. Search resumes after cutover.
[Source retention](../ops/source-retention.md#read-and-rebuild-behavior)

Ledger query routes accept `?as_of_seq=N`.
One pin bounds everything: facts, anchors, promises (a promise fulfilled after the pin reads back
**open**), counters — and digests are rebuilt deterministically at the pin, never served stored.
`as_of_date=YYYY-MM-DD` on ComposeContext is declared in the contract but **not yet implemented**
— the server rejects it explicitly (`invalid-input`).

Collection queries use `effective_on` to select business-effective publications;
this is separate from a ledger sequence pin. See the
[collection query contract](../guides/collection-vocabularies.md#collection-queries-and-publication-governance-121).

## Time of a fact read

`GET /v1/versions/{id}/facts` with `limit` reads only the newest facts, so its
time does not grow with the number of claims in the version and its parents.
Set `limit` when you need the latest facts only. With `scope_prefix`, Server
passes over the claims of other scopes. A scope with many recent facts is as
fast. A scope with few facts, or a wrong one, takes a walk over all claims.

Both need one check of all stored claims after the upgrade to 1.7. Server makes it
[by itself](../guides/server-1.7.md#check-that-stored-claims-can-be-read) in the
background. Until it is done, they take the time of a full read.

These still read every claim of the version and its parents, and take longer as
they grow:

- a fact read without `limit` and `scope_prefix`;
- a context with `as_of_seq`, or for a version without stored digests;
- the facts layer of a turn without `newestFacts` and without a scope. See
  [facts of a long version](../guides/evidence-hierarchy.md#facts-of-a-long-version);
- every claim or event that you append, unless you change
  [how its checks read](#append-checks-on-large-versions);
- platform records and activations.

Example with 50 facts from 100,000 claims on one idle PostgreSQL: the newest 50
took 1 to 2 ms, a scope without any fact 41 ms. The transfer of all claims alone
took about 270 ms. Measure with your own data.

## Append checks on large versions

Each append checks the proposed claims against the facts and anchors of the
version and its parents. By default Server reads all claims for that, so an
append takes longer as they grow. `MUNARIUM_GATE_READS` changes it:

| Value | What an append reads |
|---|---|
| `full` | All claims. The default |
| `compare` | All claims, and then by key. The result of `full` counts. Server counts each difference in `munarium_gate_reads_total{read="different"}` and logs the version |
| `keyed` | Only the claims and anchors with the proposed keys, and for a correction a claim with its subject |

With `compare` or `keyed`, one Server builds three indexes in the background:
`claims_newest_of_key`, `claims_newest_of_subject` and `anchors_of_key`. Reads
and writes go on meanwhile. Plan for the disk space and the load of the builds: in
a test the two indexes on claims took 35 percent of the size of the table. Each
later append writes them too. Do not upgrade Server during a build: a migration
that changes `claims` would wait for its end, and all writes behind it.

Appends go on reading all claims until the indexes are valid and the
[stored claims are checked](../guides/server-1.7.md#check-that-stored-claims-can-be-read).
They always do so for versions with chronology rules.
`munarium_gate_reads_total{read="whole"}` counts these appends.

If the database role of Server does not own the tables, the log has a warning. Then
run these statements as the owner, each outside a transaction. If one is
interrupted, drop its index and run it again.

```sql
CREATE INDEX CONCURRENTLY claims_newest_of_key ON claims
    (tenant_id, version_id, hashtextextended(subject || '.' || key, 0), seq);
CREATE INDEX CONCURRENTLY claims_newest_of_subject ON claims
    (tenant_id, version_id, hashtextextended(subject, 0), seq);
CREATE INDEX CONCURRENTLY anchors_of_key ON anchors
    (tenant_id, version_id, hashtextextended(detail_key, 0), seq);
```

Use `compare` first, until the count of `different` has stayed at 0 under your own
load. Then set `keyed`. To go back, set `full`. You can then drop the three
indexes. Keep the constraint, which fact reads use.

## Document filters

To search Markdown files under `notes/` in the collection `manuals`, send this
body to `POST /v1/search`.

```json
{
  "query": "pump calibration",
  "filter": {
    "collections": ["manuals"],
    "source_path_prefixes": ["notes/"],
    "media_types": ["text/markdown"]
  }
}
```

Use exactly one collection name or ID in a `/v1/search` filter. On
`POST /v1.2/search`, `POST /v1.2/query` and session turns (including streams),
keep the existing collection selection and omit `collections` **inside** the
filter. Session creation binds the runbook. Supply the restriction on each
turn. Document-only research profiles support filters. Profiles that also
select Matrix data views or ledger facts refuse them.

`document_date` takes an object. Every other metadata key takes a nonempty
array of nonblank strings. Any value in one list may match. Every supplied
key must match the same source.

| Key | Match |
|---|---|
| `source_path_prefixes` | Literal, case-sensitive start of the stored relative source path. Use a trailing slash for a directory. No absolute paths, empty components, backslashes or traversal. Characters such as `%`, `_` and `*` stand for themselves. |
| `media_types` | Exact media type supplied at ingest. |
| `document_date` | The [date stated at upload](#document-dates), for example `{"from": "2026-01-01", "to": "2026-03-31"}`. Give `from`, `to` or both as `YYYY-MM-DD`. Both days belong to the range. |
| `publication_ids` | Only on a [governed collection query](../guides/collection-vocabularies.md#collection-queries-and-publication-governance-121). Only publications in scope on `effective_on` qualify. |

The settings `MUNARIUM_METADATA_FILTER_MAX_VALUES` and
`MUNARIUM_METADATA_FILTER_MAX_VALUE_BYTES` default to 16 entries per metadata
key and 1024 UTF-8 bytes per entry. Unsupported keys, malformed paths, invalid
lists and invalid combinations return [invalid-input](errors.md#problem-invalid-input).
A document without a stated date matches no range. Upload time, publication
dates and file properties never stand in for it.

Server checks access first and limits both lexical and vector candidates
before ranking, fusion and reranking. Filters use the selected index version's
path, media type and document date even after a replacement upload. Older indexes may supply
paths from stored chunk provenance. When the index lacks the requested kind
of metadata, Server refuses the read. Rebuild the collection to add metadata
to an older version with unchanged sources. The rebuild keeps its index ID.
Once recorded, metadata stays fixed. A later build with a changed media type
or document date creates a different version even when the path and bytes are
unchanged. An index built before document dates were recorded refuses a date
range until you build it again.
Server never substitutes the current source catalog.

A filtered response echoes `filter`. The flag
`documents_without_metadata_left_out: true` describes the rule that a missing
value cannot match. It does not count exclusions or disclose whether such
documents exist. Turn envelopes record the restriction even for retrieval
without completion. Omitting the new keys preserves the old response shape.
Earlier servers can reject new search keys or silently ignore a turn filter.
Upgrade Server first and check the echo before relying on a filtered result.

## Route map

The operator console uses the same collection activation, inference enrollment
and rollback, and access-token issuance operations shown below. Index activation
requires an `rw` credential. Enrollment and rollback require `mgmt` and the
current `expected_revision`. [Console collection and token reviews](../guides/console.md#collections)

| Group | Method + path | gRPC twin |
|---|---|---|
| Command | `POST /v1/versions` | `CommandService/CreateVersion` |
| Platform authority | `GET` / `POST /v1/platform/{tenant}/authority` — explicit mTLS platform profile; see [authority ceremony](../reference/platform-stage1.md) | `ServerApiService/GetPlatformAuthority`, `TransitionPlatformAuthority` |
| Platform records | `POST /v1/platform/{tenant}/records` — authenticated append, lookup, archive, replay and pinned retained-record checkpoint export; experimental [Stage 2 action operations](../reference/platform-stage2.md) | `ServerApiService/PlatformRecords` |
| Platform activation | `POST /v1/platform/{tenant}/activation` — governed coordinator apply and participant lookup/head; [Stage 2](../reference/platform-stage2.md) | `ServerApiService/PlatformActivation` |
| | `POST /v1/versions/{id}/claims` (optional `origin` block — connector provenance, returned on every claim read; `null` on model-extracted claims) | `ProposeClaim` |
| | `POST /v1/versions/{id}/events` | `AppendEvents` (batch, gated as one unit) |
| | `POST /v1/versions/{id}/promises` | `OpenPromise` |
| | `POST /v1/versions/{id}/promises/{key}/fulfill` | `FulfillPromise` |
| | `POST /v1/versions/{id}/anchors` | `LockAnchor` |
| Query | `GET /v1/versions/{id}/head` | `GetHead` |
| | `GET /v1/claims/{id}` | `GetClaim` |
| | `GET /v1/versions/{id}/facts?scope_prefix=&as_of_seq=&limit=&statuses=` | `SliceFacts` |
| | `GET /v1/versions/{id}/lineage` | `GetLineage` |
| | `GET /v1/versions/{id}/anchors?as_of_seq=` | `ListAnchors` |
| | `GET /v1/versions/{id}/promises?status=&as_of_seq=` | `ListPromises` |
| | `GET /v1/versions/{id}/context?scope=&budget_tokens=&as_of_seq=` | `ComposeContext` |
| | `POST/GET /v1/versions/{id}/counters` · `PUT/GET /v1/versions/{id}/digests` | `RecordCounts`/`CounterTotals` · `UpsertDigest`/`ListDigests` |
| Retrieval | `POST /v1/search` | `HybridSearch` |
| | `GET /v1/indexes/{shape_ref}` · `POST /v1/indexes/{shape_ref}/build?version_id=&activate=` | `GetIndexVersion` |
| Ingest | `PUT /v1/sources` (body = bytes; `X-Content-Sha256` verified before commit; optional [`X-Document-Date`](#document-dates)) | `PutSource` |
| | `GET /v1/sources/{source_id}` — metadata, never the bytes: `source_id`, `filename`, `media_type`, `content_hash`, `bytes_len`, `storage_backend`, `blob_uri`, `extraction_status`, `extraction_method`, `document_date`, `created_at` | `ServerApiService` |
| | `POST /v1/versions/{id}/ingests` | `RecordIngest` |
| Shapes/Runbooks | `POST /v1/shapes` · `POST /v1/runbooks` · `POST /v1/runbooks/{ref}/runs` · `GET /v1/runs/{id}` · `POST /v1/runs/{id}/steps/{n}/approve` | `RunbookService/*` |
| [Tenant and application quotas](../ops/quotas.md) | `GET /v1/quotas`, `PUT /v1/quotas` (management role, designated operator for tenant changes) | `ServerApiService.GetQuotas`, `ServerApiService.SetQuota` |
| [Evaluations](#evaluations) | `GET /v1/evaluations` · `GET /v1/evaluations/{id}` (management role, read only, PostgreSQL) | `ServerApiService.ListEvaluations`, `ServerApiService.GetEvaluation` |
| [Server limits](#server-limits) | `GET /v1/limits` (authenticated static role, read only) | `ServerApiService.GetLimits` |
| Token budgets (2026-09-02) | `GET /v1/max-tokens` (any authenticated role: the eight per-call output-token ceilings in effect for the tenant, flattened, plus `source` = `tenant` \| `environment` and `updated_at`) · `POST /v1/max-tokens` (rw: **replace the whole set** — all eight fields required, a missing one is 400 `invalid-input`, each range-checked; no partial update, no delete — post the environment values to return to them). Precedence per call: the runbook's own `completion.maxTokens` / `modelQueryExpansion.maxTokens` > this replacement > `MUNARIUM_MAX_TOKENS_*` > the built-ins. Persisted per tenant on Postgres (migration 0031), cached per replica with the registry TTL. Reference: [../tokenbudgets.md](../tokenbudgets.md) | `ServerApiService` |
| Providers | `POST /v1/providers` · `GET /v1/providers` (2026-08-23: free introspection — every applied config + the synthesized defaults with the concrete model each fast/capable tier resolves to; zero provider calls, `credentialRef` never echoed, only `credential_ok`) · `GET /v1/providers/{name}/health` · `POST /v1/providers/{name}/complete` · `POST /v1/providers/{name}/embed` (these three refuse an `openai-compatible` configuration with `inference-not-qualified` before any network call: an inference endpoint is reachable only through the governed inference path) · `POST /v1/providers/{name}/inference-probe` (mgmt: the [inference endpoint](../guides/inference-endpoints.md) conformance probe of an `openai-compatible` configuration) · `GET /healthai` | `ProviderService/*` (healthai + the list are `ServerApiService`) |
| Capabilities | `GET /v1/capabilities` (explicit `capabilities_read` scope) | `ServerApiService/GetCapabilities` |
| Applications | `POST /v1/applications` (mgmt) · `POST /v1/application-tokens` and `POST /v1/application-grants` (application key) | `ServerApiService` |
| Access tokens | `POST /v1/access-tokens` (mgmt; mints a capability JWT) · `GET /v1/access-tokens?uid=&active=` · `POST /v1/access-tokens/{jti}/revoke` | `AdminService` and `ServerApiService` |
| Collections | `POST/GET /v1/collections` · `GET /v1/collections/{id}` — **no DELETE route exists anywhere** (physical deletion = [../ops/index-deletion-runbook.md](../ops/index-deletion-runbook.md)); `/v1/search` accepts `filter: {"collections": ["<name-or-id>"]}` · `POST /v1/collections/{id}/activate-index` (2026-08-31, rw: the §7.3 logical activation as a compare-and-swap — `{index_version_id, expected_active}`; a mismatch answers `activated: false` with the pointer untouched, a version that [search Servers](../ops/search-servers.md#new-versions-of-an-index) still open answers `waits: true` and becomes active by itself, and a datastore-routed collection refuses a version with no verified `serving` binding, so the order is build → promote → activate) · `GET/PUT /v1/collections/{id}/inference` · `POST /v1/collections/{id}/inference/enroll` · `POST /v1/collections/{id}/inference/rollback` (mgmt: bind, enroll and roll back a collection's [inference stages](../guides/inference-endpoints.md); enrolled reads add `execution.stages` to `/v1/search`, and a turn or `/v1.2/query` that searches an enrolled member adds `execution.stages` with one receipt per enrolled member, each naming its `collection`) | `ServerApiService` |
| Datastore plane (2026-08-30/31; Postgres store only — the memory store answers 400 `invalid-input`) | The derived-index tier beside PostgreSQL (operator commands: [../ops/mmctl.md](../ops/mmctl.md) "`mmctl datastore`"; artifact contract: [../../contract/datastore/README.md](../../contract/datastore/README.md)). Every operation names a LOGICAL version; an `artifact_id` (sha256 of the manifest) appears only in answers, never as a parameter that grants access. `GET /v1/index-artifacts/{index_version_id}` (rw: the version's catalogued artifacts — `sealed \| verified \| failed \| retired` — and its `staged \| shadow \| serving` bindings with generations) · `POST /v1/index-artifacts/{index_version_id}/verify` (rw: re-read the stored bytes, re-verify manifest and components; `verified: false` carries a bounded `detail`) · `POST /v1/index-artifacts/{index_version_id}/rebuild` (rw: build the version again; outcome `published \| converged \| already_built \| deferred`, the last meaning another node holds the build) · `POST /v1/index-artifacts/backfill` `{collection_id}` (rw: build every serving-required version of a collection — `active` and `within_horizon` — answering `complete` only when EVERY required version has a verified artifact) · `POST /v1/index-artifacts/{index_version_id}/bind` `{slot: staged \| shadow, artifact_id, expected_generation?, reason?}` (rw: `serving` is deliberately not bindable here) · `POST /v1/index-artifacts/{index_version_id}/promote` `{expected_staged_generation, expected_serving_generation, reason?}` (rw: staged → serving as a CAS against BOTH generations; refused unless a fleet gate reads every node's heartbeat and staged-open residency) · `POST /v1/index-build-jobs` `{kind: backfill \| rebuild \| direct, collection_id \| index_version_id, max_chars?, watermark_seq?, correlation_id?}` (rw: the durable request — the request path never builds; a process with `MUNARIUM_DATASTORE_BUILDER=enabled` claims it, SKIP-LOCKED, lease-lapsed re-offer, attempt ceiling) · `GET /v1/index-build-jobs` · `GET /v1/index-build-jobs/{job_id}` (any role: `pending \| running \| succeeded \| failed \| cancelled \| superseded`, attempts, `claimed_by`, bounded `result`, a safe `error` and, for a classified failure, a stable `error_code` from the [build-job failure codes](errors.md#build-job-failure-codes)) · `POST /v1/index-build-jobs/{job_id}/cancel` (rw: commits `cancelled` at once and frees the target; the worker stops at its next safe boundary) · `GET /v1/index-build-jobs/{job_id}/versions?cursor=&limit=` (any role, tenant-scoped: one page of the job's per-version outcomes, `history: recorded \| partial \| unavailable`, where `unavailable` marks a v1.4 job whose empty page means unknown) · `GET /v1/index-build-jobs/{job_id}/progress` (any role, tenant-scoped: the current claim's fenced `phase`, `units_done`, `units_total` (absent when unknown) and `last_advance_at`) · `GET /v1/index-build-jobs/{job_id}/events?cursor=&limit=` (any role, tenant-scoped: the job's trigger-recorded transitions oldest first, `gap: true` when retention pruned history after the cursor, and a `next_cursor` bound to the tenant and job; a cursor for another tenant or job is 400 `invalid-input`; on these three reads a `job_id` or version cursor outside `^[A-Za-z0-9][A-Za-z0-9._:-]{0,199}$` is 400 `invalid-input` before any work) · `GET /v1/retrieval-rollout/{scope_kind}/{scope_id}` (any role: which engine serves a `collection` or `shape` — `serving: postgres \| datastore`, `prewarm_staged`, `required_versions_policy`, `generation`) · `PUT /v1/retrieval-rollout` (rw: create or CAS-change a scope's selector; selecting `datastore` is gated on serving-required completeness, selecting `postgres` — the rollback — is refused only while the active version has its passages only in the parts of its index). Serving refusals are 503 `datastore-unavailable` (no fallback past selection). CLI: `mmctl datastore status\|verify\|rebuild\|backfill\|bind\|promote\|rollout\|jobs` ([../ops/mmctl.md](../ops/mmctl.md)); a whole-corpus cutover, and its rollback, is `rollout set` over each of the corpus's scopes | `ServerApiService` |
| Runbooks v2 | `GET /v1/runbooks?include_removed=` (per-collection access requirements) · `GET /v1/runbooks/{name}` (info + versions + model defaults) · `POST /v1/runbooks/validate?suggest=&provider=&model=&tier=` · `POST /v1/runbooks/{ref}/remove-request` → `POST /v1/runbooks/{ref}/remove-confirm` (double-pass soft removal) | `ServerApiService` |
| Guided authoring (2026-08-19) | `GET /v1/authoring/patterns` · `GET /v1/authoring/patterns/{id}` (the dev-guide §19 catalog with embedded exemplars; any role) · `POST/GET /v1/authoring/drafts` · `GET/DELETE /v1/authoring/drafts/{id}` · `PUT /v1/authoring/drafts/{id}/answers` (§16-ordered interview → deterministic materialization) · `POST /v1/authoring/drafts/{id}/validate` (per-document + `set.*` cross-document findings) · `POST /v1/authoring/drafts/{id}/assist` (BYOK drafting; degrades to `assist_note` keyless) · `POST /v1/authoring/drafts/{id}/export` (hash-manifested bundle; 409 `authoring-draft-invalid` on error findings) · `POST /v1/authoring/drafts/{id}/apply` — drafts are rw + postgres-store only; deploy to prod with `mmctl bundle apply -f bundle.json` through the existing shapes/runbooks routes | `ServerApiService` |
| [Certified answers](#certified-answers) | `PUT /v1.2/collections/{id}/certified-answers` · `GET/POST /v1/certified-answers` · `GET /v1/certified-answers/{id}` · `POST /v1/certified-answers/{id}/withdraw` | `ServerApiService` |
| [Review queue](#review-queue) | `GET /v1/reviews` · `GET/POST /v1/reviews/{id}` | `ServerApiService` |
| [Feedback and proposals](#answer-feedback-and-vocabulary-proposals) | `GET/POST /v1/answer-feedback` · `GET/POST /v1/vocabulary-proposals` | `ServerApiService` |
| Sessions | `POST /v1/runbooks/{name}/sessions` · `POST /v1/sessions/{id}/turns` (multi-collection access-filtered retrieval + optional completion with policy-gated `model_override`) · `POST /v1/sessions/{id}/turns/stream` (2026-08-23: the same turn as SSE — `progress` events at the real stage boundaries (per-collection retrieval, merge, model resolution, each paid completion with token counts, each verification pass), terminated by exactly one `done` (the full TurnResponse) or `error` (problem+json); auth/refusals before the stream starts answer plain problem+json; delivered live — the capture middleware passes `text/event-stream` through unbuffered (same-day fix: it buffered every /v1 body at first, so the sequence arrived in one burst) and records the interaction at END of stream with the turn's session/runbook attribution and the terminal event's status via the handler's `StreamOutcome` slot; `ServerApiService/TurnStream` gRPC twin) · optional **`research_profile`** on the turn body: runs the turn through a named evidence hierarchy from the runbook's `retrieval.researchProfiles`, layering documents, Matrix data views (a `dataViews` entry with `kind: metric_view` or `data_view` is asked with a **semantic intent** the runbook's `intent` model task composes from the view's declared measures and dimensions — names, never SQL — and refuses `intent-unresolved` as a block when none was produced; `kind: contract`, the default, posts the structured query exactly as before) and pinned ledger facts in declared trust order, and returns an `EvidenceHierarchyDecision` on the response plus `profile`/`layer_start`/`layer_source`/`layer_complete`/`coverage`/`compose` SSE stages. Absent — and with no `retrieval.defaultResearchProfile` — the turn executes and serializes **exactly** as before, which is the invariant the whole feature is built around. A named-but-undeclared profile is 400 `unknown-research-profile`; a REQUIRED layer producing nothing is 424 `required-evidence-unavailable`, naming the layer and never its sources · `GET /v1/sessions/{id}` · `POST /v1/sessions/{id}/close` (2026-08-17: idempotent lifecycle end — owner or rw/mgmt; further turns answer 409 `session-not-open`) — capability JWT (`query` scope) + uid | `SessionService`; `ServerApiService` includes streaming |
| Governance reads (2026-08-17; findings write 2026-08-28) | `GET /v1/versions/{id}/findings?severity=&rule_id=&rule_prefix=&as_of_seq=&limit=` (the persisted gate findings — until now findings rode only the write response; `rule_prefix=gate.` or `matrix.` selects a family) · **`POST /v1/versions/{id}/findings`** (file findings computed outside the gates — Munarium Matrix's `matrix.discrepancy-candidate`; warn/info only, a `block` is 400; stamped at the current head seq; idempotent by content `(rule_id, detail.evidence_ref, detail.claim_id)`, no `Idempotency-Key`; static rw or a capability token with the new `findings` scope) · `GET /v1/versions/{id}/promises?overdue_scope=&final=` (adds kernel-computed `gate.promise-unfulfilled` warn findings to the response) | `ServerApiService` |
| Sealed evidence (2026-08-28) | `POST /v1/evidence` — seal an artifact **inline** (manifest + `bytes_base64` in one round-trip, up to 8 MiB decoded) or take a single-use upload **grant** (omit the bytes) · `PUT /v1/evidence/{id}/bytes?grant=` · `POST /v1/evidence/{id}/commit` (re-reads and re-verifies both hashes; commit is the moment the artifact becomes citable, so it is the moment the claim must be true) · `GET /v1/evidence/{id}` (the manifest itself, **unwrapped** — the contract says this route returns an `EvidenceManifest`, so it does; a 200 already means `committed`, since pending answers 409 and purged 410 — access-checked, audited) · `GET /v1/evidence/{id}/rows?from=&limit=` ([audited CSV pages](#evidence-row-pages); Parquet artifacts can be sealed and replayed) · `GET /v1/evidence/{id}/accesses?limit=` (**mgmt**: who resolved it and how it went, never what was read) · **`DELETE /v1/evidence/{id}`** (**mgmt**: purge the bytes now; refuses `evidence-on-hold` under a legal hold, which is what makes a hold mean anything; the metadata row survives with `purged_at` so every citation keeps resolving as `evidence-expired` rather than `not-found`) · **`POST /v1/evidence/{id}/legal-hold`** (**mgmt**, `{hold: bool}`: a hold blocks deletion and never reading, and survives the artifact's own expiry indefinitely). A retention **janitor** sweeps expired, unheld artifacts on `MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS` (0 = disabled, the default: a janitor nobody configured, deleting regulated data on a schedule nobody chose, is worse than one that never runs); it deletes bytes BEFORE marking the row, so a failure is self-healing rather than a row that claims to be purged while its bytes remain. The manifest is the vendored contract's `EvidenceManifest` (`contract/matrix/evidence-manifest.schema.json`), carried verbatim. Auth: static rw, or a capability token with the new `evidence` scope — which must additionally **dominate** the class the manifest declares, so a principal cannot seal evidence it could not itself read. Idempotent by the domain tuple `(tenant, logical_result_hash, policy_version, authorization_class)` — note `artifact_hash` is absent from it, so re-serializing one logical result does not mint a second artifact; the seal route deliberately does not consult the header-keyed `Idempotency-Key` store the other commands use, because the domain key is the stronger guarantee (it holds across replicas and across headers) (corrected 2026-09-02; the earlier "idempotent twice over" wording described a header layer the route never had). Named `ServerApiService` RPCs in Server 1.2 | `ServerApiService` |
| Chronology rules (2026-08-17) | `POST /v1/chronology-rules` (YAML asset, rw) · `GET /v1/chronology-rules/{name}` — the sixth gate's arming surface: a version created with metadata `{"chronology_rules": "<name>"}` runs `check_chronology` on every gated write; certain violations join the findings stream. `mmctl apply -f` kind-sniffs the asset | `ServerApiService` |
| Ingestion | `POST /v1/ingest` · `POST /v1/ingest/batch` (base64 files; explicit `collections` or declarative runbook matchers; clearance-checked) — capability JWT (`ingest` scope) + uid | `ServerApiService` |
| Bulk upload sessions (2026-08-19) | `POST /v1/ingest/bulk` (open with a manifest of `{filename, sha256, bytes_len, media_type}` and an optional [`document_date`](#document-dates); the server diffs it against `sources` and answers with the `needed` work list) · `POST /v1/ingest/bulk/{id}/chunk` (≤5,000 files/chunk, same envelope as batch; each file verified against its manifest sha256 — a mismatch fails per-file, never the chunk; storage/binding identical to single ingest) · `GET /v1/ingest/bulk/{id}?include_needed=` (progress + resume work list) · `POST /v1/ingest/bulk/{id}/complete` (finalize: every entry re-verified against `sources`; `incomplete` names what is missing or hash-drifted). Per-document idempotent — re-sending a failed chunk wholesale re-writes nothing already stored; a re-run over an already-loaded corpus needs zero bytes. Sessions expire after 7 days. Same auth as ingest. `mmctl bulk upload --dir <dir> --prefix <p/>` drives the whole flow | `ServerApiService` |
| Answer trace | `GET /v1/audit/sessions/{session_id}/turns/{ordinal}` ([details](#answer-trace)) | `ServerApiService.TraceAnswer` |
| Reports | `GET /v1/reports/usage?group_by=uid\|session\|runbook\|collection` · `GET /v1/reports/audit` ([cursor paging](#report-pages) with a legacy `before` filter) · `GET /v1/reports/cost` (mgmt role) · `GET /v1/reports/budgets` (2026-09-01, mgmt: today's spending-cap ledger per provider config × tier — held/settled tokens, reservations — beside each scope's configured `spec.budgets.dailyTokens` or opt-in `dailyTotalTokens` (`all` scope) ceiling and the remaining balance; read through the enforcer's own UTC-day window expression so the report and the 429 `daily-cap-reached` refusal cannot disagree about which day it is; a configured cap with no traffic yet still gets a zero row; when a token total is above 9223372036854775807, its integer is that number and `held_tokens_exact` or `settled_tokens_exact` has the exact total as text, see [large totals](../tokenbudgets.md#large-totals)) | `ServerApiService` |
| Reports, dashboard views (2026-08-17) | `GET /v1/reports/timeseries?window=1h\|24h\|7d\|30d&plane=` (bucketed count/4xx/5xx/p50/p95 over the interactions trail — aggregates across every instance on the shared database; `plane` is `rest`, `grpc` or, from ClearView, `mcp`) · `GET /v1/reports/endpoints?window=&limit=` (from 1.6.0 each REST row is a route template such as `GET /v1/sessions/{id}`; calls recorded before then, calls that matched no route, gRPC calls and MCP calls keep their recorded `method`) · `GET /v1/reports/runbooks?window=` · `GET /v1/reports/sessions?window=` (mgmt role) | `ServerApiService` |
| Reports, evidence hierarchy (2026-08-28) | `GET /v1/reports/evidence?window=` — per-layer turns/refusals/completeness and p50/p95, read from the `session_turns.hierarchy` decision the turn persists. The operational question it answers is *which layer is quietly refusing*: a layer that refuses on most turns still returns 200, so the answers get thinner while every other dashboard stays green. · `GET /v1/reports/matrix` — whether the structured-evidence plane is configured at all (distinct from configured-and-failing), the **per-instance** circuit-breaker state, and every data view declared across the tenant's applied runbooks (mgmt role) | `ServerApiService` |
| Reports, replica diagnostics (ClearView SCALE-3) | `GET /v1/reports/scale` (mgmt role) — the **answering replica's** identity (`instance_id`, version, configured `MUNARIUM_REPLICA_COUNT`, whether it runs the build loop), its SQL pool (`max_connections`, `open`, `idle`, `in_use`; null on the memory store) and admission pools per plane, plus the caller's tenant's durable build-job backlog (`pending`, `running`, oldest pending age). A failed or timed-out backlog read returns `build_queue.status: unavailable` with null counts, never zeros. `observed_replicas` counts the live replica heartbeats (migration 0087) in the answering replica's `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID`, and `replica_membership` lists them (replica id, instance id, version, plane, configured count, capabilities, seconds since the heartbeat) with `exceeds_configured: true` when more are live than `replica_count`; `unconfirmed` lists replicas that stopped reporting in the last 10 minutes [without signing off](../ops/clustering.md#replicas-that-stop-or-lose-contact), `quota_configuration_mismatch` is true when live replicas name different quota operators, and `quota_setting_missing` names live replicas without the operator of an active quota; the live replica entries also carry `mcp_generation_policy_sha256` when a policy is loaded, and membership reports `mcp_generation_policy_mismatch: true` when a live digest differs from the answering replica. A failed or timed-out heartbeat read returns `replica_membership.status: unavailable` and `observed_replicas: null`, never 0. v1.4 processes write no heartbeat and are not counted ([SCALE-3 membership](../design/scale-out.md#scale-3-replica-membership)). Each replica answers for its own pools, so repeat the call per pod; `/metrics` carries the all-tenant backlog ([clustering](../ops/clustering.md#replica-pool-and-queue-diagnostics)) | `ServerApiService` |
| Operator console (2026-08-17; control plane 2026-08-27) | `GET /admin` (overview with control-plane inventory tiles) + traffic/endpoints/usage/providers/runbooks/collections/storage/sessions/tokens/audit/console-actions/findings/health pages, the `/admin/matrix` group (health, sources, jobs, journal, verification, mappings, registry and author), and the viewers `/admin/runbooks/{ref}`, `/admin/shapes/{ref}`, `/admin/chronology-rules/{name}`, `/admin/runs/{id}`, `/admin/collections/{id}`, `/admin/sessions/{id}`, and the read-only build-job pages `/admin/build-jobs` and `/admin/build-jobs/{job_id}` (state, recorded progress, event history and per-version outcomes from the `/v1/index-build-jobs` reads; ClearView U12) — server-rendered HTML + inline SVG, zero JS. mgmt bearer, or browser login at `/admin/login` (HttpOnly cookie). Outside the interaction audit for `/v1` routes and outside the OpenAPI contract, like `/docs`. The tokens, sessions and findings lists are bounded keyset pages (`?limit=`, default 50, at most 200, and an opaque `before=` cursor from the "older" link), each showing how many rows match, up to 10,000 (ClearView U8); token issuance has its own form page at `GET /admin/tokens/issue`. Navigation groups the pages into eight groups with sub-tabs (overview, traffic, retrieval, runbooks, matrix, inference, access and audit, platform; 1.6.0). See the [console guide](../guides/console.md) for inference, operators, settings, and reviewed Matrix and collection actions. Every page carries the same header (title, purpose, tenant, instance, store mode and read time; U1 and U2). Token and run-step actions use the same calls as their `/v1` twins. `POST /admin/tokens/issue` and token revocation (mgmt, like `/v1/access-tokens`) — revocation is reviewed first (`GET` or the v1.4 `POST /admin/tokens/{jti}/revoke` returns the review and never revokes) and acts only on `POST /admin/tokens/{jti}/revoke/confirm` with the typed jti (ClearView U4), and run-step approval, which takes the **rw** credential in the form because approval is an rw operation — the mgmt session alone cannot approve. Approval is reviewed first too (`GET` or the v1.4 `POST /admin/runs/{id}/steps/{n}/approve` returns the review and never approves) and acts only on `POST /admin/runs/{id}/steps/{n}/approve/confirm` with the typed run id and the rw token, under a heavy admission slot on the REST plane like `POST /v1/runs/{run_id}/steps/{ordinal}/approve` (503 `overloaded` notice with `Retry-After: 1` when there is none). With the opt-in `MUNARIUM_CONSOLE_SESSIONS=enabled` the browser login issues a revocable session instead of storing the token in the cookie, `POST /admin/logout` signs out, and `GET /admin/console-sessions` lists the tenant's sessions, each revoked through the review `GET /admin/console-sessions/{session_id}/revoke` and the typed confirmation `POST /admin/console-sessions/{session_id}/revoke/confirm` ([console sessions](../design/console-sessions.md)). Every POST carries a CSRF synchronizer token (per boot, or per session under console sessions); a proxy sending `X-Munarium-Admin-View-Only: 1` gets every action form rendered as a note (docs/security-posture.md). The former `/admin/authoring` pages were removed 2026-08-27 — authoring stays on `/v1/authoring/*` and `mmctl author` | HTTP browser UI; actions have separate API twins |
| MCP endpoint (ClearView, opt-in) | `POST /mcp` — present only with `MUNARIUM_MCP=enabled`; otherwise the path is not routed (404). JSON-RPC 2.0 over Streamable HTTP, unary JSON responses, protocol revisions `2026-07-28` (`server/discover`, `tools/list`, `tools/call`) and `2025-11-25` (`initialize` handshake). A capability JWT with the `mcp` scope plus each tool's operation scope; static tokens are refused. The built-in `research` set serves six tools over native session, search, query and evidence reads. With both MCP switches enabled, `POST /mcp/{set}` serves other enabled tenant sets and checks the set grant before reading the body; publication authorization uses REST. `GET`/`DELETE` answer 405. Outside `/v1` and outside the OpenAPI contract, like `/admin`; the console page `GET /admin/mcp` shows MCP activity and links `mcp` tokens to the token-revocation review. See [operating the MCP endpoint](../ops/mcp.md) | HTTP only |
| Admin | No `/v1/admin/*` tenant-management routes; token operations use `/v1/access-tokens` | `AdminService` serves Issue/List/RevokeAccessToken; CreateTenant/ListTenants/Usage remain `UNIMPLEMENTED` |
| Ops | `GET /healthz` · `GET /readyz` · `GET /version` · `GET /openapi.json` · `GET /docs` — plus the ops plane (:9090, never via ingress): `/healthz`, `/readyz`, `/metrics` (Prometheus text) | `ServerApiService` for documented meta operations; `grpc.health.v1.Health` for health; Swagger UI and Prometheus exposition remain HTTP |

Runbook checkpoints and required ledger transitions commit together when a run
names a version; runs without a version have checkpoint-only history. Existing
history gaps remain unknown. Approval retries validate state under the run's lease.
Another Server continues a run whose Server stopped. Posting a new run does
not resume an older run. See [run recovery](../ops/clustering.md#diagnosing-a-crash-orphaned-run)
for effect/checkpoint ambiguity and rollout limits.

`GET /admin/` serves the same overview as `GET /admin`. Proxy sign-in
links use `/admin` as the overview return path.

The browser console supports proxy sign-on, management-token sign-in and
an opt-in first-run token for the default tenant. Console browser sessions
and the bootstrap token are scoped to `/admin`. For the sign-in and
transport settings, see the [sign-on guide](../guides/console-proxy-sign-on.md).

`GET /admin` shows Server, Matrix and inference status and previews up to
five attention items. `GET /admin/attention` shows the full list for the
signed-in tenant. The error-rate tile opens `GET /admin/audit?errors=1`,
which filters the browser audit trail to statuses of 400 or higher.
See [Overview and Needs attention](../guides/console.md#overview-and-needs-attention).

Matrix operations use browser forms at `/admin/matrix/actions/{action}/{target}`.
Source probe and introspection use one CSRF-protected POST. Other actions
open a GET review and submit a POST confirmation tied to that review. Reset,
acknowledgement, and mapping decisions also require the typed target.
Mapping confirmations carry the reviewed reconcile run or active promotion.
Matrix returns HTTP 409 `stale_review` if that state changes before the write.
Server records an attempt before calling Matrix and sends the Server audit
row ID as `x-munarium-request-id`. For a shared credential, Server sends the
typed bearer on the action with `X-Munarium-Expected-Tenant` set to the
console tenant. See [Matrix action roles and commands](../guides/console.md#run-a-matrix-action).

The [Matrix author page](../guides/console.md#author-assets) uses
`GET /admin/matrix/author` to load the editor and applied YAML,
`POST /admin/matrix/author` to seed or validate a draft,
`POST /admin/matrix/author/export` to render or download exports, and
`GET /admin/matrix/author/apply` and `POST /admin/matrix/author/apply`
for apply guidance and typed confirmation. These routes return HTML
or file attachments. Matrix author requests use the above console
authentication and CSRF controls.

## Multipart bulk manifests

Use these operations with the same tenant credentials and `ingest` scope as
`POST /v1/ingest/bulk`. The single-request route still accepts 1 to 100,000
entries and returns its full `needed` list. For a larger corpus use the
following sequence. All five new operations also have named methods on
`ServerApiService`.

1. `POST /v1/ingest/bulk/manifest` with `{"total":100001,"label":"archive"}`.
   Only `total` is required. The per-session limit is
   `upload.bulk_session_documents` (default and maximum 1,000,000).
   At most four sessions per tenant may be `collecting`.
2. `POST /v1/ingest/bulk/{bulk_id}/parts` with `{"part":1,"files":[…]}`.
   Each entry contains `filename`, `sha256`, `bytes_len` and `media_type`,
   and optionally a [`document_date`](#document-dates).
   Both limits apply to each part, 8 MiB including JSON framing and
   1 to 100,000 entries. Send consecutive part numbers from 1.
   Retry a lost reply with the same entries in the same order.
   Changed parts, gaps, duplicate paths and totals above the declaration
   fail without adding any entries.
3. `POST /v1/ingest/bulk/{bulk_id}/seal` once the received count equals
   `total`. Sealing changes `collecting` to `open` and starts a fresh
   seven-day deadline. A second seal leaves the deadline unchanged.
   To abandon a collecting session use `POST /v1/ingest/bulk/{bulk_id}/cancel`.
   These four POST operations return `bulk_id`, `status`, `total` and `received`.
4. `GET /v1/ingest/bulk/{bulk_id}/needed?limit=1000` returns pending and
   failed filenames as `needed` in UTF-8 byte order. Pass the URL-encoded
   `next_after` as `after` on the next request. Stop when it is absent.
   The page size is 1 to 1,000 and defaults to 1,000. Pages reflect current
   file status. Start again from the first page after a failed chunk.
5. Use the existing `POST /v1/ingest/bulk/{bulk_id}/chunk` and
   `POST /v1/ingest/bulk/{bulk_id}/complete` operations. Completion
   checks the current content hashes and document dates. Only sealed sessions accept these
   operations. Only open sessions accept chunks.

`GET /v1/ingest/bulk/{bulk_id}` reports progress without returning filenames
for pending files. While collecting, it includes `received`, `next_part` and
`part_sizes` in part order. Pass `next_parts_after` as `parts_after` for
another page of up to 1,000 part sizes. Multipart sessions refuse
`include_needed=true`. Collecting and open sessions each expire after seven
days. A cancelled or expired session cannot resume. See the
[loading guide](../guides/loading-corpora.md) for upgrade and retry instructions.

## Server limits

Active [quota rows](../ops/quotas.md) include `used` for this tenant across replicas.
Use `GET /v1/limits` to size a request. Send a static bearer and the usual
user ID. Disabled authentication or invalid credentials give 401. A data-plane
capability gives 403. Read the `limits` array by `name`, ignoring unfamiliar
rows and fields. Keep existing limits if a replica lacks this operation.

Each row gives unit, description, minimum, default, maximum, current
`value`, source, scope, owner, class and a `fixed` flag. For example,
`request.bytes` is fixed at 8388608. The eight `tokens.*` rows use the
same tenant replacement or process configuration as `GET /v1/max-tokens`.
Environment includes built-in defaults. Request, collection, provider and
runbook rows show fallbacks before an individual policy is selected.
Null values mean inactive or explicit policy required. A null default
means no fallback. A null maximum leaves the bound to the parser or platform.
MCP concurrency defaults to zero, selecting half the ordinary slots, at least one.

`out_of_range` says what happens to a value outside the range. Most rows
say `refused`. `adjusted_until_1.8` and `accepted_until_1.8` mark requests
that [Server 1.8 will refuse](#requests-that-server-18-refuses). On a
console page, `adjusted` means that the page shows the nearest permitted
size and says so. `capped` marks a bound that Server keeps by itself, for
example by dropping an old cache entry.

`request.memory_bytes` reports the [shared buffer budget](../ops/admission.md#memory-for-large-requests-and-replies).
For an enabled builder, the maximum for `build.preparation_bytes` is the
smaller of 1 GiB and half that pool. A pending job can report
`waiting_memory` on its [progress read](../guides/datastore.md#progress-and-event-history).
The staging check uses `build.spool_bytes` plus any seal budget and outstanding
space for running attempts.

`request.small_bytes` is the public sign-in limit. For requests with bodies,
credential and route checks precede size and capacity checks. A rejected
credential can therefore give 401 or 403 even for an oversized upload or a
busy replica. A valid caller with an oversized declaration gets 413 before
a capacity refusal. Stop sending on the first refusal. Use `Expect: 100-continue`
on HTTP/1.1 to wait for acceptance before sending large files. Read the
response while sending. A client that keeps writing after the server closes
the connection can see a socket error before it reads the refusal.

The `vocabulary.groups` and `vocabulary.phrases` rows show the current
write bounds. They rise from 200 and 12 to 5,000 and 50 when all expected
replicas report support. During an upgrade, `source` is `replica_fleet` when
the older bounds apply. You can still keep the existing groups or remove
whole groups in place. The fixed `vocabulary.bytes` limit is 16 MiB of UTF-8
phrase text across all groups in a collection. The server checks the complete
result of each edit. The fixed `vocabulary.additions` limit of 2,400
cuts further additions to the question. See [partial edits and matching](../guides/collection-vocabularies.md#edit-groups-in-parts).

Only request acceptance limits qualify for future automatic increases
after resource protections and replica compatibility checks. Spending,
identity, answer and shared resource changes require review. This report
changes no settings. See [refusals](errors.md#limit-refusals).

### Questions, passages and citations

Supply a nonempty question of up to 32,000 UTF-8 bytes to the query, answers
and vocabulary search endpoints or MCP `ask`. Query and collection-based MCP
requests take up to 64 collections. Each collection still requires access.
More collections can increase elapsed time. The query still searches 20
indexes at once by default. The session default remains four.

| Limit | Default | Maximum | Who chooses the value |
| --- | ---: | ---: | --- |
| `query.passages` | 24 | 50 | Collection publisher |
| `query.context_chars` | 60,000 | 200,000 | Collection publisher |
| `query.candidates` | 12 | 100 | Collection publisher |
| `answer.sources` | 32 | 200 | Operator via `MUNARIUM_ANSWER_MAX_SOURCES` |
| `answer.source_bytes` | 100,000 | 1,048,576 | Operator via `MUNARIUM_ANSWER_MAX_SOURCE_BYTES` |
| `answer.citations` | 4 | 50 | Operator via `MUNARIUM_ANSWER_MAX_CITATIONS` |
| `answer.bytes` | 16,000 | 64,000 | Operator via `MUNARIUM_ANSWER_MAX_BYTES` |

Each of the four checked-answer settings has a minimum of 1. Server refuses
to start with a zero limit and names the setting in the error.

The two source limits apply to supplied passages on `/v1.2/answers`. The
last two rows apply to checked answers on both `/v1.2/query` and
`/v1.2/answers`. Each quote must occur in the cited passage. Answer bytes
measure the narrative. Source bytes measure the sum of the passage texts.
The whole JSON request must also fit `request.bytes`, including escaping
and metadata. The [query policy](../guides/collection-vocabularies.md)
measures serialized passage bytes for `query.context_chars`.

A session turn has no citation limit of its own. It keeps its nonempty
question check and its runbook budgets. See [sentence support](../guides/statement-support.md).
An answer or session completion includes `model_context` with the numbers
of passages sent and omitted, the output reservation and the
[window rule](../tokenbudgets.md#model-context-windows). Retrieval can also
return `shortened_stages`. See [sizing](../guides/retrieval-sizing.md#long-questions).
Older responses can omit both fields.

**Rolling upgrade.** Keep requests and configuration within the older
replicas' limits until every replica has been updated. An older replica
rejects questions over 8,000 bytes on these routes, more than 32 query
collections or 16 MCP collections, and policies above 32 passages or 100,000
context bytes. It still enforces the four checked-answer defaults above
and cannot honor higher settings. Enable larger values and model windows
only after the upgrade. Larger requests can cost more. Their effect on
answer quality has not been measured.

### Requests that Server 1.8 refuses

These requests still work in Server 1.7. Each answer carries one
`x-munarium-limit-notice` header for each limit, and gRPC sends the same
text as response metadata:

```text
x-munarium-limit-notice: limit=report.rows; requested=5000; used=1000; refused-from=1.8
```

Look for this header in your client or proxy, or watch
[`munarium_limit_notices_total`](../observability.md), and correct the
requests before you upgrade to 1.8.

| Request | Limit | In Server 1.7 |
|---|---|---|
| `limit` of the `audit` report | `report.rows`, 1 to 1,000 | The nearest permitted value is used. |
| `limit` of the `endpoints` report | `report.endpoints`, 1 to 1,000 | The nearest permitted value is used. |
| `limit` of an [evidence row page](#evidence-row-pages) | `evidence.rows`, 1 to 10,000 | The nearest permitted value is used. |
| `limit` of the accesses of an evidence artifact | `evidence.accesses`, 1 to 1,000 | The nearest permitted value is used. |
| `ttl_secs` of a new access token | `token.ttl_seconds`, 1 to 86,400 | The nearest permitted value is used. |
| `top_k` of a search | `search.top_k`, 1 to 100 | 0 means 10. A larger number is read as 100. |
| `top_k` of a session turn | `session.top_k`, 1 to 100 | 0 means 10. A larger number is used as sent, within the candidates that the runbook allows. |
| `max_tokens` of a direct completion | `tokens.complete_request`, at least 1 | 0 is read as 1. |

In typed gRPC messages, 0 means that the field is not set. Server uses the
default and sends no notice.

The token form of the console already refuses a lifetime outside its range,
and MCP a number of evidence rows outside 1 to 10,000.

Three settings give a warning instead of a header:

- A runbook with `completion.verification.maxRetries` above 2 stays valid,
  and Server makes at most 2 corrective completions. Validation reports
  `completion.verification-retries-above-limit`.
- `MUNARIUM_TOKEN_TTL_SECS` can be 1 to 86,400. Server uses the nearest
  permitted value for any other number and logs a warning at startup. The
  settings page shows the value in use.
- `mmctl bulk upload --chunk-files` above 5,000 sends 5,000 files at a time and
  prints a warning.

### Lists that end early

Some lists have no cursor. When more rows match than the answer holds, it
has `"truncated": true`. Without that field the list is complete.

| List | Rows | To see others |
|---|---|---|
| `GET /v1/versions/{id}/findings` | `limit`, or 1,000 | Narrow with `severity`, `rule_id`, `rule_prefix` or `as_of_seq`, or raise `limit`. |
| `GET /v1/access-tokens` | The newest 500 | Narrow with `uid` or `active=true`. |
| `GET /v1/evidence/{id}/accesses` | `limit`, or 100 | Raise `limit`, up to 1,000. |
| `GET /v1/index-build-jobs` | The newest 50 | Read a job by its ID. |

`ServerApiService` returns the REST answer with this field, and the typed
gRPC list of access tokens has it too. Servers before 1.7 never send it.

### Upgrading request limits

Multipart bulk uploads start after the last replica has been updated. Earlier
versions cannot find multipart sessions, even after sealing. Until then
`POST /v1/ingest/bulk/manifest` returns 400 `invalid-input` and names the
older replica. See [replica upgrades](../guides/loading-corpora.md#upgrade-a-replicated-installation)
for the migration and storage requirements.

Finish updating **all Server replicas first**. During a rolling update an
older replica can refuse a request a newer one accepts, ignore a new paging
parameter or return a smaller page. Check `GET /v1/limits` on each replica
before sending larger requests or following cursors. Restart any unfinished
traversal after the update. An explicit deployment setting still applies.

| Request | Limit in Server 1.7.0 | What counts |
|---|---|---|
| Ordinary JSON | `request.bytes`, 8 MiB | Entire body. Upload routes and public sign-in keep their own limits. |
| `POST /v1/ingest/batch`, one chunk of a bulk upload, or `IngestFiles` | `upload.batch_files`, 5,000 files | Files. The whole request still has at most 256 MiB. Server 1.6 accepts 500. |
| Inline seal | `evidence.seal_bytes`, 8 MiB | Decoded artifact bytes. |
| `POST /v1/evidence` or `ServerApiService.Seal` | `evidence.request_bytes`, 13,281,964 bytes | Entire JSON body, including up to 11,184,812 bytes for base64 of an 8 MiB artifact and 2 MiB for the manifest and framing. |
| `PUT /v1/sources` or `PutSource` | `document.bytes`, 1 GiB by default with the file store or an object store | The document. Above 256 MiB every Server must [support it](../ops/admission.md#large-documents). |
| MCP | `mcp.input_bytes`, 4 MiB by default | Entire JSON-RPC request. See [MCP settings](../ops/mcp.md). |

The seal envelope and the decoded limit both apply. Direct Server callers
can omit `bytes_base64` to request a single-use upload grant, put the bytes
and commit. The grant lasts 15 minutes. An artifact still cannot exceed
256 MiB. [Memory admission](../ops/admission.md#memory-for-large-requests-and-replies)
can refuse a request below these limits.

From Server 1.7.0, the [raw REST PUT](../ops/admission.md#raw-evidence-uploads)
shares temporary disk space with original downloads. It allows 60 seconds
without data and 540 seconds to receive the body. A timeout leaves the
grant available for another attempt until it expires.

### Sealing results from Matrix

Keep Matrix at its default 1 MiB through the Server upgrade. Verify both
Server seal limits above. Then update Matrix and raise its inline seal
setting and the query's `limits.maxBytes` together, within the source
limit. Raising only one leaves the smaller limit in force. The Matrix
default of 500 rows stays. Matrix sends canonical CSV inline and cannot
seal a result above 8 MiB. If a Server still refuses, inspect the reported
limit before submitting a smaller result.

## Report pages

Use a management credential for every page of `GET /v1/reports/{report}`.
Set `limit` to the number of rows you want. While `next_cursor` is present
and non-null, send it as `cursor` to the same report with the same filters.
You can change the page size. On `audit` and `endpoints`, a value below 1
selects one row. A value above 1,000 selects 1,000 rows. For example,
`GET /v1/reports/audit?limit=5000` returns up to 1,000 entries and a
`next_cursor` if more follow. The answer has a notice, because these two
reports will return HTTP 400 [starting in Server 1.8](#requests-that-server-18-refuses).
Request 1 to 1,000 rows and follow `next_cursor` for the rest. Other paged
reports, including `console-actions`, already return HTTP 400 for a limit
outside their range.

Omit `order` or use the fixed value below.
A damaged cursor, a different tenant, filter or order returns
[invalid-input](errors.md#limit-refusals). A cursor grants no access.

| Report | Default | Maximum requested | Order and unique key |
|---|---:|---:|---|
| `endpoints` | 20 | 1,000 | `requests_desc_route` |
| `console-actions` | 50 | 1,000 | `at_desc_id_desc` |
| `audit` | 100 | 1,000 | `created_desc_id_desc` |
| `usage` | 500 | 500 | `interactions_desc_key` |
| `cost` | all | 1,000 | `tokens_desc_provider_model` |
| `money` | whole window | 1,000 | `submitted_id` |
| `budget-usage` | whole day | 1,000 | `reservation_id` |
| `budgets` | all | 1,000 | `config_tier` within the UTC day |
| `inference` | all | 1,000 | `provider_config` |
| `evidence` | all layers | 1,000 | `profile_layer` |
| `matrix` | all views | 1,000 | `runbook_view` in paged mode |
| `scale` | all replicas | 1,000 | `instance_replica` within the environment |

Keys ascend unless marked `desc`. Each page starts strictly past the last
key, even if that row has disappeared. Later inserts cannot shift existing
rows across a page boundary. For rankings by requests, interactions or
tokens, Server uses the first page's database visibility for inserts so
that later traffic cannot change the ranking. Pages read live data. A
deleted row can disappear, and corrections can change reported values.
Use `cursor` for tied audit timestamps. The older `before` and `next_before`
only compare timestamps.

Without paging, `money` and `budget-usage` still refuse more than 10,000
records. With an explicit page, `totals_scope` is `page` and counts and
totals cover only the returned attempts or reservations. Evidence totals
and fleet summaries still describe the whole report. The fixed windows of
`timeseries` and `sessions` and the state groups in `runbooks` fit one
response. See the [client examples](../../../clients/docs/guides/tokens-and-reports.md#report-pages).

### Audit pages with bodies

With `bodies=true`, Server stops at the requested row count or at
`MUNARIUM_REPORT_AUDIT_BYTES`, whichever comes first. The setting defaults to
8 MiB (8,388,608 bytes) and accepts positive byte counts. It covers the
uncompressed UTF-8 JSON reply including metadata and continuation fields.
If the first entry is larger, Server sends it whole on its own page. This
allows a reader to continue past a record captured under a larger setting.
The gRPC `Audit` method uses the same JSON page. The dashboard requests
metadata only. Server [reserves memory](../ops/admission.md#memory-for-large-requests-and-replies)
for the largest page before it reads the rows, and returns 503 `overloaded` if
that does not fit now. Ask for fewer rows with `limit` to need less.

**Follow `next_cursor` even on a short page.** A 1.6 client that treats fewer
rows than requested as the end can miss later entries. For example, 100 rows
with two ordinary 32 KiB captures each generally fit at the default setting.
A request for more than about 125 such rows can return a shorter page.
Metadata and encoding affect the exact count. When more rows remain, both
`next_cursor` and the legacy `next_before` refer to the last entry sent.
A timestamp alone can skip rows that share that time. An exactly full final
page can still have `next_before`. Use the absence of `next_cursor` to stop.

## Certified answers

PostgreSQL only. [Walk through an example](../guides/certified-answers.md).
A named collection owner with static write access sets `{"enabled":true}`
or `{"enabled":false}` through `PUT /v1.2/collections/{id}/certified-answers`.
Every selected collection starts disabled.

The following operations require [review authority](#review-queue) and
current evidence access. A reviewer cannot decide their own question.

| Request | Input and result |
| --- | --- |
| `GET /v1/certified-answers` | Supply optional `after` and `limit` (1 to 100, default 25). Returns `items` in increasing ID order without their text and a nullable `next_after`. |
| `GET /v1/certified-answers/{id}` | Returns a candidate, certified, withdrawn or invalid record with decision history. Cleared content is null. |
| `POST /v1/certified-answers` | Send a numeric candidate `id` and a nonblank `reason` of at most 2,048 UTF-8 bytes. Returns the certified record. |
| `POST /v1/certified-answers/{id}/withdraw` | Supply a `reason` with the same limit. Returns the withdrawn record. |

`POST /v1.2/query` and a completing first session turn accept
`decline_certified` (default false). On reuse the query or the turn's
`completion` includes `certification` with numeric `id` and RFC 3339
`reviewed_at`. Both token counts are zero. Usage rows with hits include
`certified_answers`. Ordinary replies omit these fields.

## Review queue

Send `X-Munarium-Uid` with a static `mgmt` credential or use a named JWT
with the explicit `review` scope and matching uid. Only management can
issue this scope. A JWT sees invalidation notices, flags and proposals within current clearance,
including runbook access for flags. Only management sees disputes and
findings. Static `ro`, `rw` and disabled authentication grant no access.
Every operation, including replay, checks current access. Hidden and
unknown items give the same 404.

`GET /v1/reviews` returns `items` and a nullable `next_cursor`. Optional
filters are `kind` (`certification`, `flag`, `proposal`, `dispute`, `finding`), `collection`
(collection ID), `assignee` (uid) and `state` (`open` by default, covering
`unassigned` and `assigned`, or either state separately, `decided`,
`ended` or `all`). The page size `limit` defaults to 25 and accepts 1 to
100. Pass `next_cursor` as `cursor` with the same caller and filters,
including limit. Items sort by kind (`certification`, `dispute`, `finding`, `flag`,
`proposal`), then by ID within that kind. Claim IDs use byte order and
numeric IDs use numeric order. Each page reads current state, so a
subject that ends between requests leaves the open list.

`GET /v1/reviews/{id}` returns `item`, `subject` and up to 25 actions in
`history`, oldest first within the page. Start with the latest page and
pass a non-null `next_before` as `before` for earlier actions. Read
`item.head` before writing. A new item starts at zero. An ended item
has `ended_by`. A withdrawn or corrected record has a null subject.

`POST /v1/reviews/{id}` requires a fresh `Idempotency-Key` of 1 to 256
bytes per logical operation and a JSON body such as

```json
{"expected_head":0,"action":"assign","reason":"Checking the cited source"}
```

`assign` takes an unassigned item for the caller. The owner can `release`
it or `decide` it. Management can release any live assignment. A release
records the acting reviewer and returns the item to the unassigned list.
Only the assignee can decide. Use `reopen` on a decided, live item. Each successful
write returns the appended action with its new head, actor, time and
identity checks. The optional `reason` accepts 2,048 UTF-8 bytes.
A decision adds `decision` and may add `superseding_claim` or
`vocabulary_revision` according to the
[decision table](../guides/review-queue.md#take-an-item-and-record-the-result).
A decision never applies the linked change. `actor_kind` and `author_kind`
identify each name's source. `separation_checked` can be true only for
a decision with two distinct `capability` identities. A matching name
is always refused, including for `asserted`, `console` or `unknown`
identity sources. `author_unknown` means the name itself is absent.

## Evaluations

These two reads return the [evaluations that an operator ran in the
console](../guides/console-evaluations.md). They need the management role of the
tenant and PostgreSQL. No route uploads, starts or changes an evaluation. Use the
console, or `mmctl eval` on your computer.

`GET /v1/evaluations` lists them with the newest first. Send `limit` (1 to 100,
default 25), and `next_before` of the reply as `before` for older ones.

`GET /v1/evaluations/{id}` returns:

- `evaluation`: runbook version, state, progress, the caller of the questions, the
  limits and whether the keys are still stored;
- `result`: null until the run has finished, then the measures, the frozen pins and
  `valid_frozen`, in the form of an [`mmctl eval`](../guides/evaluation-cli.md#read-the-measures)
  result without its rows;
- `rows`: the questions in the order of the file, from `after`, at most `limit`.
  Send `next_after` as `after` for more. A row has the outcome, the score, the
  session ID, the served sources and the answer text from the session. If a source
  of the answer was withdrawn, `withheld` says so and there is no answer.

The reply never has an expected answer or an expected path. Failed checks name
what was missing, such as `a required source was not served`.

## Answer feedback and vocabulary proposals

Use these append-only records to report a problem or suggest a change. Both
POSTs require a named uid and a fresh `Idempotency-Key` (1–256 bytes). The
Server supplies the author and UTC timestamp. A successful POST returns 200
with `id`, `author`, `author_kind`, `created_at` and `content`.
`author_kind` distinguishes a `capability` token subject from an
`asserted` name. Treat a missing kind on older records as `unknown`.
A record never changes an answer, document, index or vocabulary.

### Flag a turn

`POST /v1/answer-feedback` takes the session id, the positive turn ordinal,
one category (`wrong`, `outdated` or `unsupported`) and an optional note.

```json
{"session_id":"ses-example","ordinal":1,"category":"outdated","note":"The dates changed in March."}
```

Use the session's `query` scope. Only the owner of the stored session and
turn can flag it. `content.answer` includes the submitted `feedback`, pinned
`runbook_ref`, `collections_searched`, `indexes` by collection, envelope
`source_ids` and hit `citations` (collection, chunk id, source id, path and
content hash). Server takes these identities from the stored turn. It omits
passages, scores and generated text. An empty note is treated as absent.

### Propose vocabulary groups

`POST /v1/vocabulary-proposals` uses the `vocabulary` scope because the
proposal describes a replacement for the collection's term groups. Send
the collection id, current revision (zero before the first vocabulary),
proposed groups and a nonblank reason.

```json
{"collection_id":"col-example","revision":7,"groups":[["car","automobile"]],"reason":"Both terms occur in the manual."}
```

`content.vocabulary` holds the proposal. The same group rules apply as for
the vocabulary PUT. A stale revision fails with `invalid-input`. To apply a
proposal, a person reviews the current vocabulary and uses the existing
revision-checked `PUT /v1.2/collections/{id}/vocabulary` with the desired
settings and groups.

### Read and correct records

`GET /v1/answer-feedback` requires `query`. With that scope alone, you see
only your own flags. The Server selects your rows before paging, so other
authors' flags cannot cause a continuation. Reading a colleague's flags
also requires `vocabulary`, the scope for maintaining collection vocabulary.
`GET /v1/vocabulary-proposals` still requires `vocabulary`.

Read `records` in increasing id order. Pass `limit` (1–100,
default 25) and the preceding page's `next_after` as `after`. Stop when
`next_after` is null. A page can be short or empty with a continuation when
the scan or byte limit is reached. New records receive later ids.

To correct or withdraw an entry, submit another complete record with a
fresh key and one optional `link`, for example `"link":{"corrects":42}` or
`"link":{"withdraws":42}`. The earlier id must have the same author, kind and
target. The page retains both records.

For a new entry the caller must currently be able to read every collection
involved. Authors can read their own history after a clearance change.
Other readers need current clearance for all searched collections or the
proposal's collection. Only the author can read a flag with no searched
collection. Feedback also requires permission for the pinned runbook name.
The Server rechecks tenant, scope, token and retention on every call. A
missing turn or a withheld source prevents reading or replaying its flag.

An identical retry on the same protocol returns the stored record while
the receipt is retained. A different valid request, author, operation or
protocol under the same tenant key returns `idempotency-mismatch`. Use the
same key and body after an uncertain outcome. The key store holds only the
request digest and record id. No interaction body is captured on these routes.

The startup [settings](../reference/settings.md#limits) default to 1,000
retained records per tenant and uid across both kinds, 2,048 UTF-8 bytes per
note or reason, and 32,768 bytes each for the encoded submission including
author and the stored record including provenance. A full allowance returns
`rate-limited`. Tenant owners manage retained history as described in the
[retention inventory](../ops/retention-inventory.md). Session close and expiry
preserve history. Live sessions and collection vocabularies require PostgreSQL.
A memory Server has no live catalog and cannot accept a missing target.

During an originals move, `DELETE /v1/evidence/{evidence_id}` can
return HTTP 409 `evidence-delete-retry`. The bytes remain in storage.
After the operator retires the old copies, repeat the authorized DELETE.
`originals status` lists affected tenants and evidence IDs. The gauge
`munarium_evidence_delete_retries` counts those requests without exposing
identifiers. It is absent when the database count is unavailable.

## Evidence row pages

`GET /v1/evidence/{id}/rows` returns JSON objects in sealed CSV record order.
`from` is zero-based and defaults to 0. `limit` defaults to 100 and can be
1 to 10,000. Server 1.7 uses the nearest permitted value for any other
number, and [Server 1.8 refuses it](#requests-that-server-18-refuses). `total` counts the data records and `has_more` indicates
whether another page follows.

Starting with Server 1.7.0, a sealed NULL returns as JSON `null`. A quoted
empty string returns as `""`, and all other cells return as strings with the
sealed text, including decimal scale and line breaks. Each object uses the
manifest's column names by position. A blank data record in a one-column
table represents one NULL row.

A file with malformed CSV, invalid UTF-8, incorrect record widths or duplicate
manifest column names returns [`evidence-malformed`](errors.md#problem-evidence-malformed).
Bytes that fail length or hash verification return
[`evidence-hash-mismatch`](errors.md#problem-evidence-hash-mismatch). Server
checks access and records an audit entry when resolving each page, including
pages served from a verified table in cache.

A page whose [memory](../ops/admission.md#memory-for-large-requests-and-replies)
does not fit now returns 503 `overloaded`. If the table had to be read first,
the access is recorded already. An access record can therefore show a page that
was not delivered.

The [gRPC bridge](grpc.md#evidence-row-pages) and
[MCP `get_evidence`](../ops/mcp.md#tools) return the same cell values.
See the [design record](../design/evidence-pages-1.7.0.md) for version and
compatibility details.

## Large token totals

The following fields keep their integer type. If a total exceeds
9223372036854775807, the integer stays at that limit and means “at least”.
Use the adjacent decimal string for display and arithmetic. It appears only
above the limit. A client that ignores it understates the total.

| Response | Fields with an optional `_exact` companion |
|---|---|
| `GET /v1/reports/usage`, every grouping | `completion_input_tokens`, `completion_output_tokens` |
| `GET /v1/reports/cost`, ordered by exact combined spend | `input_tokens`, `output_tokens` |
| Collection inference binding, per purpose for the current UTC day | `usage[].accounted_units` |

For example, when `input_tokens_exact` is `"9223372036854775808"`,
`input_tokens` is `9223372036854775807`. At exactly the limit the integer
stands alone. Budget admission uses the full sum.

## Console actions report

`GET /v1/reports/console-actions` requires a management credential. It lists
attempts from the caller's tenant, newest first. Filter by exact `operator`
(subject), `product`, `action`, or `outcome`, and by `from` (inclusive)
and `to` (exclusive) in RFC 3339. Set `limit` to 1–1,000 (default 50).
Pass the returned `next_cursor` as `cursor` with the same filters to read
the next page. A null cursor marks the last page.

Each row's `id` is its action request ID. `unknown` means the audit has no
definitive result. Check the Matrix journal before retrying a write with an
unknown outcome. `refusal_code` identifies a recorded refusal. Matrix applies
and mapping decisions can carry a `decision_id` and `reason` alongside the
request ID. The report excludes credentials and
form secrets. See the [security posture](../security-posture.md#console-action-audit).

## Inference status and report

| Operation | Management response |
|---|---|
| `GET /v1/providers/{name}/inference-status` | Fresh `readiness` and `models` checks for the named tenant configuration, with the configured `scheme` and `host`, replica `inference_enabled` flag and a per-model `comparison`. |
| `GET /v1/reports/inference?from=&to=` | An inclusive RFC 3339 start and exclusive end, with `endpoints` grouped by provider configuration. Each row has attempt outcome and reason counts, fallback counts and reasons, latency sample count, and p50/p95 milliseconds. |

Use `mmctl inference status <endpoint>` for the live status route or monitor
stored observations in the [inference console](../guides/inference-endpoints.md#inference-in-the-operator-console).
The console's reviewed probe and `mmctl inference probe <endpoint>` use
the existing conformance probe operation.

Live checks return their states and reason codes in the response body.
Readiness is `ready` only for a 200 report with `"status":"ready"` and
at least one stage. An incomplete but parseable report gives `not_ready`.
An empty 200 gives `unverified` with reason `readiness_not_reported`.
Malformed reports give `error` with reason `invalid_reply`. These rules
apply independently of model discovery.
The report defaults to the 24 hours ending now. See
[live status and reporting](../guides/inference-endpoints.md#live-status-and-reporting).

## Provider selection: default rule, tiers, and /healthai

Complete/embed routes normally address an applied ProviderConfig by `{name}`. The
reserved name **`default`** (which `POST /v1/providers` refuses as a config name)
engages the **default-provider rule**: anthropic first, openai second, openrouter
third — the first family with a usable credential serves the request. Within a
family, applied configs (sorted by name) beat the server's synthesized env-backed
default (`credentialRef: {env: MUNARIUM_SECRET_ANTHROPIC|OPENAI|OPENROUTER}` — inject
your provider keys into the server's environment under these names).

Request fields on `complete` (and `provider` on `embed`):

- `provider` — family override (`anthropic|openai|openrouter`); only honored with
  the `default` name.
- `tier` — `fast` (lesser model) or `capable`. Resolves via the config's
  `models.fast`/`models.capable` override, else the built-in table:

| Family | `fast` | `capable` |
|---|---|---|
| anthropic | `claude-haiku-4-5` | `claude-sonnet-5` |
| openai | `gpt-5.4-mini` | `gpt-5.4` |
| openrouter | `deepseek/deepseek-v4-flash` | `z-ai/glm-5.2` |

- `model` — any model the selected provider supports; always wins over `tier`.
  With neither: the config's first `models.complete` entry, else the built-in
  capable model. Responses echo the serving `provider` and resolved `model`.

**`GET /healthai`** in legacy mode (authenticated, any role — each call spends real provider
tokens) live-probes all nine built-in models with a tiny completion and returns
per-check `ok/skipped/latency_ms/detail` plus an overall `healthy` (all
configured providers passed, at least one credential present). Families whose
`MUNARIUM_SECRET_*` env var is unset are reported `skipped`.

With `MUNARIUM_MANAGED_PROVIDER_DIAGNOSTICS=true`, `/healthai` and named provider
health require management access on every transport. Paid probes use applied
tenant configurations with `budgets.dailyTotalTokens` through the normal gateway;
missing caps or credentials skip the config, without env-default fallback.
`GET /v1/providers/{name}/diagnostics` is a free management-only REST/native RPC
surface for credential readiness, source kind and an explicitly configured
`credentialAlias`. It never returns the reference or secret. See
[operator diagnostics](../tokenbudgets.md#operator-diagnostics) for compatibility.

## Worked example

```bash
TOK="Authorization: Bearer devtoken"

# create a lineage root
VER=$(curl -s -H "$TOK" -H "Idempotency-Key: $(uuidgen)" -X POST \
  localhost:8080/v1/versions -d '{}' | jq -r .version_id)

# propose a claim (gates run in the command path)
curl -s -H "$TOK" -H "Idempotency-Key: $(uuidgen)" -X POST \
  localhost:8080/v1/versions/$VER/claims \
  -d '{"claim_type":"fact","subject":"hero","key":"eyes","value":"green","expected_head":0}'

# read facts at head, then pinned
curl -s -H "$TOK" "localhost:8080/v1/versions/$VER/facts"
curl -s -H "$TOK" "localhost:8080/v1/versions/$VER/facts?as_of_seq=1"

# a conflicting plain claim comes back 200 with the claim recorded DISPUTED
# and gate findings in the response body — blocked, never dropped.
```

## Errors

`application/problem+json` everywhere — see [errors.md](errors.md) for the full registry
(problem type ↔ HTTP status ↔ gRPC code ↔ extension members, and the `gate.*` rule-id table).
Retry guidance (`retryable`, `retry_action`) is described in
[errors.md](errors.md#retry-guidance); an absent or unrecognized action
authorizes no automated replay.

## Client libraries

Official clients (Rust, Python, .NET, Java — REST **and** gRPC, conformance-proven against
this server) live under [clients/](../../../clients/README.md) with per-plane usage guides. Prefer
them over hand-rolled HTTP: they encode the write loop, idempotency, pins, and the typed
error registry for you.

The complete `ServerApiClient` sends every operation once, including reads,
writes and streams; see its [transport contract](../../../clients/docs/guides/server-1.2.md#contract-and-representation).

Default legacy retry contract for the older typed client planes: idempotency keys are recorded **after**
the command completes, so there is no in-flight reservation. A client that
re-sends a command whose request may already have been delivered can execute
it twice. The official clients retry commands only on connect-phase failures
and explicit load-shed; reads retry freely.

Tenants explicitly activated for [guarded recovery](../ops/command-recovery.md)
record claims before execution. Unknown outcomes remain `command-unresolved`
instead of permitting duplicate execution; client retry policies are unchanged.

`PUT /v1/sources` and the gRPC stream `PutSource` accept documents up to
`document.bytes`: 1 GiB by default with the file store or an object store, and
256 MiB with PostgreSQL. Other upload routes accept requests up to 256 MiB. A large document waits in a temporary file and not in memory. See
[large documents](../ops/admission.md#large-documents).

**`X-Filename` is required** on `PUT /v1/sources`, as is `filename` on
`POST /v1/ingest[/batch]` and `SourceHeader.filename` on the gRPC stream. The
filename is the source's *logical path*: its identity, its location in object
storage, and the string a runbook collection's `filenamePrefix` matches with a
literal `starts_with`. A source without one could never be bound to a
collection, so it is rejected rather than stored unreachable. Paths are
validated — traversal (`..`), absolute, drive-qualified, and backslash paths
are refused, because the path becomes an object-store key.

The response carries `source_id` (stable, derived from the path) alongside
`content_hash` (integrity of the bytes). `already_existed` is true only when
that path already held those exact bytes with the same document date;
re-uploading a path with new content or another date is an update and returns
false, because a rebuild is then owed.

### Document dates

State the calendar date of a document when you upload it. Searches can then
[filter by a range of dates](#document-filters). The date is optional, and
Server takes it from nowhere else. Write a real day as `YYYY-MM-DD`. Any other
form is `invalid-input`, and nothing of that file is stored.

| Upload | Where the date goes |
|---|---|
| `PUT /v1/sources` | `X-Document-Date` header |
| `POST /v1/ingest`, `POST /v1/ingest/batch` | `document_date` of the file |
| Bulk session | `document_date` of the manifest entry, and the same value on the file in the chunk. A file whose date differs from its entry fails. |
| gRPC `PutSource`, `IngestFiles` | `SourceHeader.document_date`, `IngestFile.document_date`. An empty string states no date. |

**An upload without a date removes an earlier date.** Each upload replaces
everything known about its path. The result then has no `document_date` and
says `document_date_removed: true`. Clients and `mmctl` from before this
field state no date. When such a client uploads a dated file again, the
date is gone and the client does not mention it. Send the file once more
with its date to restore it. `GET /v1/sources/{source_id}` shows the stored
date.

A date belongs to the index version that was built with it. To apply a new,
changed or removed date, build the collection index again. A new
[semantic index](../guides/inference-endpoints.md#build-the-semantic-index)
copies the vectors of unchanged chunks from an earlier version in the same
vector space and requests vectors only for the other chunks, so a changed date
alone causes no requests. An index that keeps its
passages only in the parts has
[its own rule](../guides/datastore.md#passages-only-in-the-parts-of-an-index). During a
rolling upgrade, replicas of the earlier release ignore dates, so upload
dated files after the last replica is upgraded.

`GET /v1/sources/{source_id}` answers "did this land, and where?" — the
observability route for object storage. `storage_backend` names the
`MUNARIUM_SOURCE_STORE` backend the bytes went to; `blob_uri` is the recorded,
credential-free location. `extraction_status` is `null` until an index build
first touches the source, then `ok` (text extracted), `empty` (extraction ran
but produced no text — a scan with no text layer; calling it ok would hide
the miss), or `failed`; `extraction_method` records how (and is reset with the
status when the source's bytes change).

Wherever a request *supplies* a `content_hash` (ingest records, runbook
`contentHashes` bindings), it must be a full 64-character hex sha-256 digest —
anything else is `invalid-input`.

## Server 1.2 vocabulary, search and answers

All documented REST operations also have named native RPCs on "mmp.v1.ServerApiService" and methods in all four Server SDKs. See the [complete API guide](../../../clients/docs/guides/server-1.2.md) for the generated operation catalog and transport behavior.


| Method and path | Authorization | Behavior |
|---|---|---|
| `GET /v1.2/vocabulary-settings` | Static control-plane credential | Read tenant defaults and revision |
| `PUT /v1.2/vocabulary-settings` | Static `rw` | Replace defaults using the last revision |
| `GET /v1.2/collections/{id}/vocabulary` | `vocabulary` capability or static `rw` | Read terms, configuration, generation status and revision |
| `PUT /v1.2/collections/{id}/vocabulary` | Same, with collection clearance | Replace terms and configuration |
| `PATCH /v1.2/collections/{id}/vocabulary` | Same | Update enabled, auto_generate or groups. Use [group_offset and group_remove_count](../guides/collection-vocabularies.md#edit-groups-in-parts) to edit part of the list at the supplied revision |
| `POST /v1.2/collections/{id}/vocabulary/refresh` | Same | Generate and activate a replacement from samples |
| `GET /v1.2/collections/{id}/vocabulary/revision` | `query`, with collection clearance | Read revision only, for answer-cache invalidation |
| `POST /v1.2/search` | `query` | Search an explicit collection and optional pinned index with its vocabulary |
| `POST /v1.2/answers` | `query` for every supplied collection | Verify pinned passages, generate a narrative and return checked citations |
| `GET /v1.2/collections/{id}/governance` | Static `rw` | Read retained publication metadata and query policy (1.2.1) |
| `PUT /v1.2/collections/{id}/governance` | Static `rw` | Append a revision-checked governance snapshot (1.2.1) |
| `POST /v1.2/query` | `query`, with collection clearance | Server selects governing publications, retrieves and composes (1.2.1) |
| `GET /v1.2/collections/{id}/publications/{publication_id}` | `query`, with collection clearance | Authorize an original's identity for the optional `effective_on` date; never serve bytes (1.2.1) |
| `GET /v1.2/collections/{id}/originals/{source_id}/{sha256}` | `query`, with collection clearance | Download one retained version, with required `index_version` |

### Download an original

Use the reference's `source_id`, lowercase `source_content_hash` as `sha256`,
and `index_version`. For a governed reference use `parent_collection_id` as
`id` and supply `publication_id`. A legacy reference can use `collection_id`
when the pin identifies a single publication. An ordinary collection uses
`collection_id` without a publication. Pass the original `effective_on` for a
historical publication. Historical clearance still applies.

Each request checks current authorization, membership and retention, verifies
the complete stored length and SHA-256, then rechecks access. Replacement at
a logical path does not preserve the old bytes. Server reads 64 KiB at a time
and stages the requested bytes in an anonymous temporary file. Even a small
range reads the entire stored file, but it reserves only the range length.
If the [temporary disk budget](../ops/admission.md#temporary-disk-for-original-downloads)
is full, Server returns 503 `overloaded` before writing any file bytes.

A full GET returns 200. Supply one `Range: bytes=0-65535`, open-ended or suffix
range, or the equivalent `range` query value, for 206 with `Content-Range`.
Multiple or unsatisfiable ranges return 416. Both success responses carry
`Content-Length` and `X-Content-Sha256` (lowercase hex) for the returned bytes.
Discard incomplete or unverified output. The attachment name is `original.bin`.
Server preserves a valid stored media type essence, otherwise uses
`application/octet-stream`, and sets `nosniff`, a sandbox content security
policy and `private, no-store`. It never renders the file or gives a store URL.

A missing pin and insufficient collection clearance both return 404. Authorized
reads of removed, replaced, denied or withdrawn originals return 410
`evidence-expired`. Stored length or digest damage returns 409
`evidence-hash-mismatch` before a file body starts. See the
[error registry](errors.md) and [retention guide](../ops/source-retention.md).

See [collection vocabularies and file references](../guides/collection-vocabularies.md) for request schemas, defaults, authorization and upgrade requirements.

## Durable governance policies

Memory-version metadata can pin an immutable governance profile; omitted legacy
configuration retains legacy text comparison. See the
[policy and upgrade contract](../ops/governance-policy-upgrade.md) for creation,
explicit transitions, companion findings, exports and collection rebuilds.
Unknown profiles, undeclared transitions and external `governance.` findings are
`invalid-input`; a stale transition head is `head-conflict`. REST and native gRPC
share the same version creation and command evaluation behavior.

## Answer trace

Use `GET /v1/audit/sessions/{session_id}/turns/{ordinal}` with a one-based
turn ordinal and a management credential or a named `audit_read` credential.
`ServerApiService.TraceAnswer` and [MCP trace_answer](../ops/mcp.md#give-an-auditor-access)
return the same JSON document. A missing turn and a turn in another tenant both
return 404. PostgreSQL must record the read before it runs. Failure returns
503 `mcp-audit-unavailable`.

The trace identifies the user, time, runbook revision, collections, index
versions, source and chunk IDs, source hashes, evidence IDs, model, token
counts, checks and outcome. Citations describe stored retrieval hits. They
do not prove that every hit supported a particular sentence. When recorded,
the invocation identifies the set, protocol and self-reported client name.
A client may supply the name under `io.modelcontextprotocol/clientInfo` in
`params._meta`. This label does not establish application identity. Older
turns can lose the link when their operation receipt expires. A turn no longer
names its application and grant after the
[retention time of identity records](../guides/application-credentials.md#keep-tokens-and-their-history-for-a-limited-time).

A hierarchy layer records the evidence ID. Its logical result hash is
`not_recorded`. The trace never opens the current artifact to fill that gap.
The trace checks the current level, compartments and retention of every
referenced artifact. A missing, pending, expired or purged artifact withholds
text across the turn. Expiry takes effect even before a purge.

When present, `statement_support` shows the stored mode, counts and rows
with UTF-8 byte positions and result labels. A refusal has `outcome`
`refused`. Cleared readers see the stored empty answer. A stored
`multi_collection` summary shows only `compared`, `partial`, `unverified`
and the number of `conflicts`. It omits quotations and unsearched names.

A recorded value appears directly. `{"state":"not_recorded"}` means no value
was found in the stored records. `{"state":"withheld"}` means the reader
cannot see it. The stored `filter` can name source paths. It follows the
same rule as question, answer and passage text. Readers need permission
for the runbook, every searched collection and every referenced artifact,
including level and compartments.
Missing clearance information, inactive collections or a retention refusal
withhold text across the turn. The trace checks current permissions and
retention but never fills historical fields from live indexes or models.
