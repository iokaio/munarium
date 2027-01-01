# The REST API

Port **8180**. The machine-readable spec is
[`openapi.json`](openapi.json), generated from the code and checked against it
on every run of `test.ps1` and in CI — `openapi --check` compares the binary's
own document against the committed copy and exits 1 on drift. From `matrix/`,
check or regenerate the file with the server binary.

```powershell
cargo run -q -p munarium-matrix-server --bin munarium-matrix -- openapi --check docs/api/openapi.json
cargo run -q -p munarium-matrix-server --bin munarium-matrix -- openapi > docs/api/openapi.json
```

Ops (`/metrics`, liveness) is on **9190**, its own listener.
[gRPC](grpc.md) is on **50151**; it serves query execution and query-document control operations.

## Shape

- **Bearer token** on everything but the meta routes. Three roles: `ro`, `rw`,
  `mgmt`. From 1.6.0 Server's console may also send an operator's ID token in
  `X-Munarium-Operator-Token`; see [Identity](#identity).
- Matrix handler errors use `application/problem+json` with a `matrix:` slug.
  A [typed refusal](../errors.md) travels in the body when an operation emits one.
  Malformed route or query parameters can be rejected before the handler runs.
- Writes record redacted journal entries. A pass reset records an entry when
  it clears an active pass or the caller supplies a decision ID.
- **Role gating is structural.** A `sync` container answers 404 on the
  registry because it does not mount those routes at all.

## Meta — every role

| Route | |
|---|---|
| `GET /healthz` | Liveness. Unauthenticated. |
| `GET /readyz` | Readiness; 503 while draining, so a load balancer stops routing before in-flight work finishes. |
| `GET /version` | Build, role, contract version — and the **lockstep** answer: `server_version`, `target_server_version`, `server_compatibility`. Anything but `exact` means an evidence id minted here may not resolve there. From 1.6.0 it adds `server_configured`, false when `MUNARIUM_MATRIX_SERVER_URL` is unset (then `unknown` means "no Server configured", not "Server did not answer"), and `capabilities`, the management features this process serves: `operator-identity` on every role, and `reports`, `jobs`, `config-effective`, `journal-refusals` (refusals are journaled and jobs carry their errors) and `journal-filters` on `control` and `all`. A Matrix without the field is 1.5.x. |
| `GET /openapi.json`, `GET /docs` | This surface, machine- and human-readable. |

The capability list advertises these write and authentication features.

| Capability | Roles | Client use |
|---|---|---|
| `conditional-decisions` | `control`, `all` | Send the reviewed promotion, gate run, document pass or latest asset version with a decision. |
| `expected-tenant` | Every role | Require the credential to resolve to the expected tenant. |
| `decision-id-correlation` | `control`, `query`, `all` | Send a decision ID alongside the request correlation ID. |
| `query-document-runs` | `control`, `all` | Enqueue a declared query-document slice. |

## Identity

From 1.6.0. See [operator identity](../security/operator-identity.md) for the
model, the mapping file and the settings.

| Route | |
|---|---|
| `GET /v1/whoami` | What Matrix resolved for the caller: `tenant`, `roles`, `operator`, `issuer`, `subject`, `display_name`, and the `actor` and `via` it journals. Any authenticated caller, on every role. A description, not an authorization. |

Two request headers apply to every authenticated `/v1` route:

| Header | |
|---|---|
| `X-Munarium-Operator-Token` | An operator's OIDC ID token, sent beside the service bearer. With `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc` Matrix verifies it, maps it to a tenant and roles, and runs the request as that operator; the bearer's own role grants nothing. Without that setting the request is refused with `400 operator_auth_not_configured`. Refusals: `401 operator_token_invalid`; `403 operator_not_mapped`, `operator_groups_overage`, `operator_mapping_ambiguous`, `operator_tenant_mismatch`. |
| `X-Munarium-Console-Session` | Server's console session id under token sign-in. **Labelling only**: it never grants, removes or changes a role, a tenant or any authorization decision; every route answers exactly as it would for the bearer alone. It labels the journal row `via = server-console-shared`, `actor = shared:<tenant>:<roles>`, which is honest that the call was not verified as a person. Ignored when an operator token is present. A malformed value is `400 console_session_invalid`. |

Plain identity headers (`X-Forwarded-User`, `X-Forwarded-Email`,
`X-Forwarded-Groups`, `X-Forwarded-Access-Token`, `X-Auth-Request-*`,
`Remote-User`) are never read.

Send `X-Munarium-Expected-Tenant` with an authenticated request to require the
credential to belong to that tenant. Matrix compares the value exactly. A
different tenant or multiple header values returns `403 tenant_mismatch`.
With authentication disabled, the header returns `403 tenant_unverified`.
Both refusals occur before the operation runs. A client can send the
credential and expected tenant directly on the action request.

Successful responses for registry apply, mapping promotion, demotion and
rollback, document pass reset and denial acknowledgement include a
`principal` in the `GET /v1/whoami` shape. Source probes and introspection,
contract and view verification, and queued sync, mapping and query-document
runs also return the acting principal. The field is optional in the response
schema for compatibility with older producers.

## Registry — `control`

Asset lists return JSON summaries. Asset detail GETs return the stored YAML
verbatim as `text/yaml`. The OpenAPI document includes the response media types
and JSON schemas for registry reads, apply and validation.

Assets are **immutable once applied**. A correction is a new version; apply is
idempotent by `name@version`, and re-applying identical bytes answers
`unchanged: true` rather than minting a second version.

| Route | |
|---|---|
| `POST /v1/assets` | Apply an asset, with the kind selected by parsing the YAML. Matrix 1.5 adds `DocumentSource` and accepts `cosmos` and `dynamodb` as `DataSource` adapter kinds. |
| `POST /v1/assets/validate` | Run the same validators without applying. A valid asset can carry advisory findings. If valid YAML fails to deserialize as a `DocumentSource`, Matrix returns a redacted `DocumentSource did not parse` finding. |
| `GET/POST /v1/{datasources,contracts,metricviews,dataviews,mappings}` | List (`?all_versions=true` for history) and apply. |
| `GET /v1/{kind}/{name}` | The applied YAML, **verbatim** — the bytes Matrix stored, not a re-serialisation of a parse. |

When applying a reviewed draft, send `X-Munarium-Expected-Asset-Version`
with the latest version you reviewed for that kind and name. Send `absent`
for a new asset. Matrix also accepts the original `0` spelling. Matrix
checks the reviewed state in the apply transaction and returns
`409 stale_review` if it has changed. Omit the header for an unconditional
apply. Versions remain immutable.

## Query documents

Apply a declaration through `POST /v1/assets` or `POST /v1/query-documents`.
List declarations with `GET /v1/query-documents` and retrieve one with
`GET /v1/query-documents/{name}`. An `rw` caller queues a slice with
`POST /v1/query-documents/{name}/runs` and JSON `{ "slice": "YYYY-MM-DD" }`.
`GET /v1/query-documents/{name}/slices` reports each declared date, the latest
job and publication status. See the [query-document guide](../guides/query-documents.md)
for history, authorization and immutable-path limits.

## Sources — `control`

| Route | |
|---|---|
| `POST /v1/datasources/{name}/probe` | Check reachability using the DataSource principal. A refusal is an **answer** here — `reachable: false` with a typed reason — not a 5xx. |
| `POST /v1/datasources/{name}/introspect` | Prove the role posture and read the schema as the DataSource principal sees it. Refuses a superuser, an owner, or a role holding DML. Add `?draft=contract` to seed a contract draft from that schema. |
| `POST /v1/datasources/{name}/sync` | **Enqueue** a materialization run for a single-class source. Multi-class sources are refused when distinct destinations cannot be verified. A landing source with a class-specific credential returns 403 `policy_delegation_unavailable` before enqueue, even if asset registration succeeded. |
| `POST /v1/datasources/{name}/planner/ask` | Ask a [conversational planner](planner.md). Executes nothing. |

`/healthdata` reports **registration, not connectivity**. Probing every source
on a health call would turn a health endpoint into an outbound-traffic
amplifier, which is why reachability is the explicit per-source act above.

### Authoring a contract from introspection

On `control` and `all`, `GET /version` advertises `author-seed`. Call
`POST /v1/datasources/{name}/introspect?draft=contract` with an `rw` credential.
The successful response adds `draft_contract_yaml` to the posture and schema
report. Omit `draft` for the original report.

With `mxctl`, run `introspect <source> --draft` to print the YAML or
`introspect <source>` to read the report as JSON.

The draft is a starting point for the author to complete. It parses as
`QueryContract` YAML. Submit it to `POST /v1/assets/validate` and the unedited
draft returns two findings, `contract.no-statement` and
`result.not-identifiable`. Each includes a one-based `line` in the submitted
YAML, for the statement and result columns respectively. Supply the
statement and an identifiable result schema, then validate again before
applying.

A successful console apply appears in `GET /v1/reports/drift`. A later
successful apply of the same kind, name and version clears that entry,
including when the same bytes are reapplied. `mxctl apply -f <file> --request-id <id>`
sends the ID in `X-Munarium-Request-Id` for journal correlation.
Send `X-Munarium-Decision-Reason` on an asset apply to record the reason on its
journal entry, independently of the decision ID and request ID. A conditional
apply that advances a mapping version returns `409 stale_review` if the
reviewed version has an active promotion.
See the [operator command table](../ops/runbooks.md#operate-matrix-when-server-is-unavailable).

## Document sources and denials — `control`, Matrix 1.5+

These routes also mount on `all`. They operate within the caller's tenant.
For source lookups, a bare `name` resolves the current applied version and
`name@version` selects a specific version. Sync runs on `sync` or `all` and
rejects a queued asset version that has been superseded before execution.

| Method and path | Access | Request and result |
|---|---|---|
| `GET /v1/document-sources` | Any authenticated role | `200` with `AssetListResponse`. Pass `?all_versions=true` for history. |
| `POST /v1/document-sources` | `rw` | Send the asset YAML. Returns `200` with `ApplyResponse`, `400` on parse failure, `409` on a conflicting asset version or `422` with validation findings. Uses the same generic handler as `POST /v1/assets`. |
| `GET /v1/document-sources/{name}` | Any authenticated role | `200` with the stored YAML as `text/yaml; charset=utf-8`, or `404` when absent. |
| `POST /v1/document-sources/{name}/sync` | `rw` | No body. `202` with `JobAccepted` (`accepted: 1`, one job ID in `jobs`, and `detail`). Returns `404` for a missing asset or `422` with `adapter_not_available` for an unregistered connector. |
| `GET /v1/document-sources/{name}/status` | `mgmt` | Pass the URL-encoded vendor item ID as `?itemId=…`. `200` with `DocumentSourceItemStatus` for the last committed, still-bound upload in the asset's scope. Missing sources, missing uploads and retired uploads return `404`. |
| `GET /v1/document-sources/{name}/skips` | `mgmt` | `200` with observed skipped items and reasons. Pass `limit` (default 100, clamped to 1–100) and the previous page's `next` as `after`. An incomplete scan preserves earlier entries; a completed scan removes entries it did not observe. |
| `GET /v1/document-sources/{name}/pass` | `mgmt` | Returns the current `assetRef` and active `enumerationId`. The enumeration ID is null when there is no active pass. |
| `POST /v1/document-sources/{name}/reset-pass` | `mgmt` | No body. Clears an active enumeration and its cursor. For a conditional reset, send `expectedAssetRef` and `expectedEnumerationId` together as query parameters using the values from the pass read. A changed or finished pass returns `409 stale_review`. With both parameters omitted, `reset: false` leaves a completed checkpoint in place. |
| `GET /v1/document-denials` | `mgmt` | `200` with `PendingDocumentDenials`. Pass `limit` (default 100, clamped to 1–100) and use the previous page's `next` as `after`. IDs sort ascending. Start again without `after` to pick up events added during a paginated sweep. |
| `POST /v1/document-denials/{id}/acknowledge` | `mgmt` | No body. `200` with `id` and `acknowledged: true`, including repeat calls. An invalid ID or an event absent from the tenant returns `404`. Acknowledge after confirming the separate Server denial. |

A management route rejects an authenticated caller without `mgmt` with `403`.

| Schema | JSON fields |
|---|---|
| `DocumentSourceItemStatus` | `assetRef`, `itemId`, `serverPath`, and `provenance` (an object for derived content, otherwise `null`). |
| `PendingDocumentDenial` | `id` (`ddn-` followed by a UUID), `assetRef`, `itemId`, `reason` (`deleted`, `moved` or `acl_removed`), `observedAt` (UTC date-time), and nullable `mappedClass` and `serverPath`. |
| `PendingDocumentDenials` | `events` (array of `PendingDocumentDenial`) and `next` (last returned ID when more events exist, otherwise `null`). |

The [document-source guide](../adapters/document-sources.md) covers the YAML
schema, derived content provenance, and operator denial workflow.

## Execution — `query`

| Route | |
|---|---|
| `POST /v1/{contracts,metricviews,dataviews}/{name}/execute` | One handler for all three: the intent's `kind` selects the path, and the route segment only says which registry to look in. |
| `POST /v1/{contracts,metricviews,dataviews}/{name}/verify` | Run the asset's verified questions — its regression suite. |

**Verify answers 200 even when questions fail.** A failed question is a
*result*, not a transport error, so the body carries per-question outcomes and
the caller inspects `failed`. `mxctl verify` exits **3** on a non-zero `failed`,
which is what lets CI tell a broken contract from a broken command.

Execute and verify answer **403** with `class_selection_ambiguous` when the
classes they would choose between tie at the highest access level; see
[how a class is chosen](../guides/mode-b-query.md#how-a-class-is-chosen).

A semantic view executes only after a **passing verification on record**, and
the definition fingerprint is re-read before every execute: a definition that
moved is `metric_view_changed` until someone verifies it again.

**Where the time went.** Every `execute` answer carries a `Server-Timing`
header (since 2026-08-30):

```
Server-Timing: total;dur=48, source;dur=11, seal;dur=29, matrix;dur=8
```

`total` is the wall clock around the whole call; `source` is the engine's own
statement window as the adapter recorded it; `seal` is canonicalize + manifest
+ the one round-trip into the server; `matrix` is what is left — bind,
compile, budget, transport — and is the only one Matrix could make smaller. It
is a header rather than a body field because the body is the vendored
contract's `EvidenceBlock`, and a measurement is not something an answer
cites. The same three numbers land on the journal row (`duration_ms`,
`source_ms`, `seal_ms`), which is how the measurement harness pairs a
server-side turn with the execute it triggered.

## Reconciliation — `control`

| Route | |
|---|---|
| `POST /v1/mappings/{name}/run` | Enqueue one pass for each source authorization class. |
| `GET /v1/mappings/{name}/promotion` | Mode, state, the two gates with their minimums, and the latest run. |
| `GET /v1/mappings/{name}/gate-history` | The gates over time — the monitoring surface for the thresholds. |
| `POST /v1/mappings/{name}/promote` | Checks every gate against the latest completed run before recording the promotion. To require the reviewed run and mapping version, send `expected_run` with `run_id` from `latest_run` and `mapping_version` from the reviewed mapping. If either changes or a promotion is already active, the conditional request returns `409 stale_review`. |
| `POST /v1/mappings/{name}/demote` | Closes the active promotion. The change takes effect on the next reconcile poll. |
| `POST /v1/mappings/{name}/rollback` | Undo by **supersession**, never deletion. History is not rewritten, and the rollback claims carry `origin.kind = "rollback"` so a reviewer sees both moves. |

All three mapping decisions require `decision_id` and accept an optional
`reason`. The management journal exposes both fields on successful decisions.
When `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc`, Matrix records the authenticated
caller for promotion and ignores the body's `actor`. When operator identity is
off, the legacy promotion request may name an actor. The response's
`principal` always describes the authenticated caller.

For a conditional demotion or rollback, send `expected_promotion` with
`mapping_version` copied from `promoted_version` and `promoted_at` copied
verbatim from `GET /v1/mappings/{name}/promotion`. The timestamp is part of
the promotion row's primary key, so the review pins a specific row even
when the same decision ID is reused. A missing or different active promotion
returns `409 stale_review` before a new decision takes effect.

A conditional rollback reserves the reviewed promotion and its proposal set
before contacting Server. Retry a partial failure with the same decision ID
and reviewed promotion to resume the reserved work. A completed retry returns
the saved result. A different decision ID for the same promotion, or a retry
while another attempt is running, returns `409 stale_review`. If an attempt
stops without releasing its claim, retry after its lease expires.
Omit `expected_promotion` to use the legacy behavior.

## Management — `control`, `mgmt`

From 1.6.0. Reads for Server's unified console and for `mxctl`. Each needs
the `mgmt` role (`401` without a valid token, `403 forbidden` for `ro` or
`rw`) and answers for the caller's tenant only; the tenant is never a
parameter. They are served where the registry is, by `control` and `all`.
A read that is answered is not journaled. A `403` is, under the caller's
tenant with the code `forbidden` and the read's own kind (`read_report_<name>`,
`read_jobs`, `read_job` or `read_effective_config`); see
[Audit](#audit--mgmt). A malformed parameter is
`400 management_parameter_invalid` ([registry](../errors.md#management-reads));
an empty parameter is treated as absent.

| Route | |
|---|---|
| `GET /v1/reports/queues` | Job counts by `queue` (`sync`, `reconcile`) and `state`, with `oldest_age_seconds`. |
| `GET /v1/reports/activity?hours=` | Journal rows per `kind` in the window, `total` and `refused`. `hours` is 1 to 720, default 24, echoed back. |
| `GET /v1/reports/refusals?hours=` | Refusals by `code` and journal `kind` in the window, most frequent first, at most 25. |
| `GET /v1/reports/budgets` | The budget ledger, `held`, `settled` and `released` units per source, for the current hour window, which is the window the ceiling is enforced over. |
| `GET /v1/reports/sync-runs?source=&limit=` | Recent sync runs, newest first; `limit` 1 to 200, default 50. A stopped run carries its refusal's message. |
| `GET /v1/reports/checkpoints?source=` | Stored sync checkpoints. |
| `GET /v1/reports/verifications` | The latest verification on record per query contract, metric view and data view: passed, failed, fingerprint and time. |
| `GET /v1/reports/drift` | Assets whose latest successful apply came from an operator console (`via` `admin-ui`, `server-console` or `server-console-shared`). Each entry includes `kind`, `asset_ref` (`name@version`), `applied_at` and the apply's `request_id` and `decision_id` when present. |
| `GET /v1/jobs?queue=&kind=&state=&source=&cursor=&limit=` | Jobs from both queue tables, newest first. `queue` is `sync` or `reconcile`, as in the queue report; `kind` is `sync`, `document`, `query-document` or `mapping`; `state` is `queued`, `running`, `done`, `failed` or `refused`; `source` matches a source, document source, query document or mapping name, with or without `@version`. `limit` 1 to 200, default 50. Pass `next_cursor` back as `cursor` for the next page; it is absent on the last. A failed or refused job carries `error_code` and `error_message` from its own columns (migration 0018), on both queues; a query-document job recorded before 1.6.0 falls back to its stored refusal. |
| `GET /v1/jobs/{id}` | One job. Another tenant's job is the same `404` as one that does not exist. |
| `GET /v1/config/effective` | Every `MUNARIUM_MATRIX_` setting the process runs with: `name` without the prefix, `value`, `default`, `source` (`environment` or `default`) and `class`. A `secret` setting's value is only `present` or `absent`: the database URL, the static tokens (with this tenant's token count by role) and `SERVER_TOKEN_REF` (with its reference when it has a reference form, and whether it resolves). A `file` setting shows its configured path. Its `detail` is `present` if the process could open the file for reading at startup and `absent` for missing files, unreadable files, directories and unset paths. The status stays fixed until restart. The response exposes only the path and status for the file. The `FILE_ROOT` and `FOLDER_ROOT` directory mount paths use class `deploy` and have no `detail`. A URL setting loses any user name, password, query string and fragment. `secret_references` lists each secret reference this tenant's applied data sources and document sources name, the assets that name it, and whether it resolves now; a value that does not have a reference form is counted, not shown. `ambient_credentials` names the AWS and Azure variables the adapters read, present or absent. The transport settings (`TLS`, `TLS_CERT_FILE`, `TLS_KEY_FILE`, `OUTBOUND_TLS`, `CA_BUNDLE_FILE`) are reported the same way: a mode, or a file path, never a certificate or key. `warnings` names test hooks that are set and each transport opt-out in force. No secret value is read into the response. |

A drift entry with `kind: null` comes from an older journal row that recorded
only the reference. A later successful apply of that reference clears the
legacy entry regardless of kind. Use entries with a recorded kind when
marking individual registry assets.

## Audit — `mgmt`

`GET /v1/journal` — every operation, with `via` naming the plane it arrived on
(`api`, `grpc`, `mcp`, `admin-ui`, and from 1.6.0 `server-console` and
`server-console-shared`), and `actor` naming who caused it: a verified
operator as `<issuer>#<subject>` with `actor_display` beside it, a shared
console call as `shared:<tenant>:<roles>`, a static token as
`<tenant>:<roles>`. Payloads are **redacted at write time**: a
parameter value is customer data. An `execute` row carries `duration_ms` and,
since 2026-08-30, `source_ms` and `seal_ms` — the two pieces of that time that
are not Matrix's own (see *Where the time went* above).

| Parameter | |
|---|---|
| `kind` | One journal kind, such as `apply`, `probe`, `execute` or `reconcile`. |
| `source` | One source name, or a document source's `name@version`. |
| `refusals` | `true` returns only rows with a refusal code. |
| `from` | Inclusive lower bound on `created_at`. Use an RFC 3339 timestamp with an offset or `Z`. |
| `to` | Inclusive upper bound on `created_at`, in the same format as `from`. |
| `asset` | Exact recorded `asset_ref`, such as `crm@1` or the bare name on a refusal. |
| `request_id` | Exact recorded request ID. Use the operation's `X-Munarium-Request-Id` to find its journal entries, including refusals. |
| `cursor` | Opaque `next_before` token from the preceding page. |
| `limit` | 1 to 500; default 100. |

The journal is served over REST on `control` and `all`. It combines the
filters and returns only the caller's tenant. Empty parameters use their
defaults. Matrix trims surrounding spaces from `kind`, `source`, `asset` and
`request_id` and limits each to 200 bytes. Time bounds support microseconds.
URL-encode the plus sign in an offset as `%2B`. Invalid parameters, including
an out-of-range `limit` or a `from` later than `to`, return
`400 management_parameter_invalid`.

Journal entries with a known registry kind include `asset_kind` alongside
`asset_ref`. The entry's `kind` and the `kind` filter identify the operation,
such as `apply`. Older entries omit `asset_kind`.

The response contains `entries`, newest first, with descending journal ID
breaking timestamp ties. It includes `next_before` only when another row
matches. To continue, send that value as `cursor` with the same filters.

The Rust client supports filters through `MatrixClient::journal_page`.
With `mxctl journal`, use `--from`, `--to`, `--asset`, `--request-id` and
`--cursor`. When another page is available, the command prints the continuation
flag in text output and returns `next_before` with `--json`.

**Refusals are journaled** from 1.6.0. A write refused before or after it
started leaves a row with `outcome = refused`, its class and its
`refusal_code`: probe, introspect, sync and mapping-run scheduling, verify,
apply (`asset_invalid` when the YAML fails), promote, demote, rollback,
planner questions, query-document runs over REST and gRPC (a slice that is
not a date included), document-source administration, and execute, including
refusals before the budget step on REST, gRPC and MCP. An MCP `tools/call`
refused before execution (a tool that is not declared, arguments that do not
bind) is an `execute` row with `via = mcp`; its JSON-RPC answer is unchanged.
A `403` from a role check is journaled under the caller's tenant with the
code `forbidden`, on REST and gRPC writes and on management reads; that read
row's kind is `read_journal`, `read_document_status`, `read_document_skips`,
`read_document_denials`, or for the [management reads](#management--control-mgmt)
`read_report_<name>` (`queues`, `activity`, `refusals`, `budgets`, `sync_runs`,
`checkpoints`, `verifications`, `drift`), `read_jobs`, `read_job` or
`read_effective_config`.

Use `X-Munarium-Request-Id` to correlate a request with its `request_id` in
the journal. Send `X-Munarium-Decision-Id` on a management write to record
the operator decision separately as `decision_id`. A route with a
`decision_id` in its body uses that value. Both fields are available on
successful and refused operations that reached the journal. A denial
acknowledgement records the denial ID in `asset_ref`. Matrix counts
authentication refusals in `munarium_matrix_auth_refused_total`. A
probe of an unreachable source and a planner answer that admitted nothing now
carry the refusal's code. The workers journal every refused job and every
reconcile pass with `via = scheduler` (`sync`, `document_sync`,
`query_document_run`, `reconcile`), and a refused job keeps its code and
message in its own `error_code` and `error_message` columns rather than in
`run_id`. The journal codes that are not typed refusals are listed in
[refusals in the journal](../errors.md#refusals-in-the-journal).

## Elsewhere

Matrix 1.6 removes the built-in console. See the [upgrade guide](../ops/upgrade-1.6.md).

`/mcp` **is** in it, as one path with one verb — JSON-RPC puts the method in
the body, and describing the individual MCP methods here would invent an
OpenAPI shape for a protocol that already has its own schema, giving two
descriptions to drift apart. `tools/list` is the authoritative description of
what a deployment offers, and it is generated from the assets.
