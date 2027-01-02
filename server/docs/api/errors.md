# Error registry

One kernel error surface (`munarium_core::KernelError`), mapped centrally to both planes.
REST: RFC 9457 `application/problem+json`, `type` = `https://munarium.ioka.io/problems/<slug>`.
gRPC: `tonic::Status` with structured details in `grpc-status-details-bin` — a
`google.rpc.Status` carrying one `google.rpc.ErrorInfo`:

- `reason` — the problem slug below (the one cross-transport error key),
- `domain` — `mmp.ioka.io`,
- `metadata` — the same extension member names as the REST problem+json:
  `expected`/`actual` on `head-conflict`; `gate_findings` (a JSON-encoded array of
  gate findings, identical shape to the REST member — plus `findings_total`, and
  `findings_truncated: "true"` when the list was capped to fit the HTTP/2 trailer
  size limit) on `policy-rejection`; `shape_ref` on `shape-violation`;
  `kind`/`id` on `not-found`.

Clients must key on the slug (REST `type`, gRPC `ErrorInfo.reason`) — never on
English message text.

## Retry guidance

When REST sends `Retry-After`, typed gRPC services and the
`ServerApiService` bridge include a `google.rpc.RetryInfo` detail in the
same status as `ErrorInfo`. Its `retry_delay` is the same number of seconds.
Load shedding gives one second. HTTP 429 gives 60 seconds except for the
daily cap, which resets at UTC midnight. A run that another instance executes (HTTP 409) gives
no delay. Read details by type, in any order. Older Servers may omit the
delay. A delay alone never authorizes a retry.

The operator console can return an HTML sign-in page with HTTP 401 for a
missing or invalid proxy ID token, or HTTP 403 when a verified identity has
no applicable grant or attempts a write as `view`. Console sign-in
diagnostics record a redacted reason such as `groups_overage`, separately
from the API problem slugs in this registry. See the
[proxy sign-on guide](../guides/console-proxy-sign-on.md).

While an explicit session end is pending, a proxy request without a live
console handle or a verified ID token bearing the current one-time nonce
gets an HTML HTTP 401. The audit records `signed_out` or
`session_revoked` in `refusal_code`. **Sign in again** starts a new OIDC
authorization. Successful re-entry clears the pending end, and later
expiry of the replacement session is reported as `session_required`.

An expired or retired first-run token returns the console's invalid-token
page, and a session issued from it must sign in again. If Server cannot read
the bootstrap store while checking a first-run token, the console returns
HTTP 503. Bootstrap configuration errors are reported at startup. See [first-run token sign-in](../guides/console-proxy-sign-on.md#first-run-token-sign-in).

The [console actions report](rest.md#console-actions-report) uses
`invalid-input` for an invalid cursor, limit or time window and
`storage-error` when the audit store cannot be read. A row's
`refusal_code` describes the action's recorded outcome.

Matrix source, document, verification, and mapping actions record the Matrix
refusal code when Matrix rejects a request. `tenant_mismatch` means the supplied credential belongs to a
different tenant. `matrix_capability_missing` means the configured Matrix
process does not advertise the feature required for the action.
`tenant_unverified` returns HTTP 403 when Matrix authentication is
disabled and Matrix cannot verify the tenant for a shared-credential action.
`stale_review` returns HTTP 409, and `typed-mismatch` returns HTTP 422.
`invalid-slice-date` returns HTTP 422 when a query-document run has an
invalid date. Enter the date in `YYYY-MM-DD` format.
Open a fresh review to confirm a changed target. If the result says the
outcome is unknown, check the Matrix journal by request ID before retrying.
See [Matrix console actions](../guides/console.md#run-a-matrix-action).

[Matrix Author](../guides/console.md#author-assets) returns an HTML refusal
with HTTP 413 for drafts over 256 KiB. A confirmation that no longer matches
the review or a Matrix `stale_review` returns HTTP 409. Validate the draft
again to review the current applied version. Author records other Matrix
refusals as `matrix-refused` in the Server console action report. The
console refusal page shows the Matrix reason.

The [live inference status](rest.md#inference-status-and-report) represents
upstream failures in its response body. The TLS reason codes shared with
inference probes and attempts are `tls_not_trusted`, `tls_name_mismatch`,
`tls_expired`, `tls_not_yet_valid`, `tls_handshake_failed` and
`plaintext_refused`. A 401 from the endpoint produces
`service_auth_required`, and a 404 from its readiness route produces
`readyz_not_offered`.

The inference console uses these TLS codes to explain an unreachable endpoint.
The Needs attention page links TLS handshake failures to the affected
product and marks a timed-out or unreadable check **unavailable**.
The console records a probe confirmation against a changed configuration as
`stale-plan` and returns HTTP 409. Open a fresh review to confirm the current
configuration.

The console returns 409 when a collection action's signed review no longer
matches the current state, and 422 when the typed collection ID differs from the
reviewed ID. Reopen the collection and review the current version or binding.
[Console collection reviews](../guides/console.md#collections)

**ClearView R11.** Some problems carry two optional members,
identical in REST problem+json and as gRPC `ErrorInfo.metadata` keys of the
same names (`"true"`/`"false"` and the action string):

| Slug | `retryable` | `retry_action` | Meaning |
|---|---|---|---|
| `quota-exceeded` | `true` only for `requests_per_minute` | `repeat` for that minute refusal, otherwise `retry_later` | The request did no work. Respect the indicated wait and the original request deadline. |
| `overloaded` by a [search Server](../ops/search-servers.md) | `false` | `retry_later` | No search Server had a free place. The operation may have paid for a query embedding or expansion before. |
| `overloaded` | `true` | `repeat` | Shed at admission before any handler ran. The identical request may be repeated after `Retry-After`. A large request, or a read with a large reply, can also be shed when its reservation would exceed the process memory budget. Nothing was changed then. |
| `rate-limited`, `daily-cap-reached`, `extraction-deferred`, `run-locked`, `database-busy`, `originals-paused`, `datastore-unavailable`, `issuer-keys-unavailable`, `inference-stage-unavailable`, `mcp-audit-unavailable`, `mcp-allowance-exhausted`, `mcp-accounting-unavailable`, `compute-timeout`, `compute-unavailable` | `false` | `retry_later` | Wait for the limiting condition to clear. Repeat only a safe read or a request under a documented idempotency key. Otherwise decide again later. |
| `head-conflict`, `inference-not-qualified` | `false` | `reread` | Read the current head (or the collection's inference state) and make a fresh decision. Never replay the stale request. |
| `command-unresolved` | `false` | `inspect_outcome` | The guarded command's outcome is unknown. Inspect it ([guarded command recovery](../ops/command-recovery.md)) before explicitly authorizing a new key. Never replay automatically. |

Every other slug carries neither member, including `artifact-blocked`: a fleet block
clears only after a verified repair, never by waiting. An absent, unknown or future action
authorizes **no** automated replay, and `retryable` is never `true` without
`repeat`. A v1.4 client ignores both members; problems without guidance
serialize exactly as before. Session turns remain non-retryable in the
official clients regardless of these members.

`retryable` governs a direct repeat of the same request, subject to any
`Retry-After` delay. On a provider-budget 429, `retryable: false` rules out
an immediate repeat and `retry_later` means wait for the budget window to reset.

## Limit refusals

A limit refusal keeps the existing problem type and status. Its detail names
the limit, bound and size when known. For example, a 8388609-byte ordinary
JSON request returns 413 `invalid-input` with `request.bytes` and the 8388608-byte
limit. A stream can exceed its bound before its full size is known. Use
[the report](rest.md#server-limits) for numeric values.

An overlong question or collection list gives 400 `invalid-input` with
`question.bytes`, `query.collections` or `mcp.collections` and the fixed
bound. A supplied passage set over `answer.sources` or `answer.source_bytes`
also gives 400. The deployment operator sets those bounds. If even the
question with its required framing and output reservation exceeds a known
`contextWindows` value, Server returns 400 before model dispatch. Reduce the
question or ask the provider administrator to verify that model's window.
A model reply exceeding `answer.citations` or `answer.bytes` fails provider
validation. A false quotation still fails the entire checked answer.

An oversized seal envelope names `evidence.request_bytes`. Excess decoded
bytes name `evidence.seal_bytes`. MCP request refusals name `mcp.input_bytes`.
A full shared buffer pool returns `overloaded` with `request.memory_bytes`.
An original download or raw evidence PUT that cannot reserve temporary space
returns `overloaded` with `download.disk_bytes` and the configured process limit.
When an evidence PUT declares a different length from the manifest, Server
returns 409 `evidence-hash-mismatch` before reserving upload quota or disk.
A [raw evidence upload](../ops/admission.md#raw-evidence-uploads) returns 400
`invalid-input` after 60 seconds without data (`evidence.upload_idle_seconds`)
or 540 seconds total (`evidence.upload_seconds`). Retry from the beginning
with the same grant if it is still valid.
Any other REST, gRPC or MCP request body that [stops arriving](../ops/admission.md#request-bodies-that-stop-arriving)
returns 400 `invalid-input` and names `request.idle_seconds`, by default after
60 seconds. gRPC returns `INVALID_ARGUMENT`. Send the request again.
A [PostgreSQL original read](../ops/admission.md#postgresql-original-reads)
can also return 503 `overloaded` when it times out waiting for capacity or
staging the document. Wait for `Retry-After` before repeating the request.
Paged reports refuse invalid sizes and name
`report.list`, `report.console_rows` or `report.usage_rows`. The audit and
endpoints reports and a few other requests still adjust the size and send a
notice. [Server 1.8 refuses them](rest.md#requests-that-server-18-refuses)
with HTTP 400.
Invalid or mismatched cursors return `invalid-input`
(400 or `INVALID_ARGUMENT`). Restart with the intended filters.

## Problem types

Each slug's row carries a stable anchor, `#problem-<slug>`. The operator console
links every problem slug it shows to that anchor, and `docs_coverage` checks that
every slug the server emits has one.

The first gRPC code is the typed service mapping. Where it differs, the
bridge code applies when `ServerApiService` translates the handler's HTTP
response. Admission on the outer gRPC connection can still reject a call
before dispatch with the typed code. Use the problem slug to distinguish
overload from other failures.

| Slug | HTTP | gRPC code | Meaning / extensions |
|---|---|---|---|
| `head-conflict`<a id="problem-head-conflict"></a> | 409 | `ABORTED` | optimistic `expected_head` mismatch. Extensions: `expected`, `actual`. Re-read and make a fresh decision; do not replay the stale request automatically. |
| `policy-rejection`<a id="problem-policy-rejection"></a> | 422 | `FAILED_PRECONDITION` (bridge `INVALID_ARGUMENT`) | block-severity gate findings. The claim IS recorded (`disputed`) and the rejection is itself a ledger event. Extensions: `gate_findings` (rule_id, severity, message, detail), `policy_citation`. |
| `shape-violation`<a id="problem-shape-violation"></a> | 422 | `FAILED_PRECONDITION` (bridge `INVALID_ARGUMENT`) | event body failed its shape's JSON Schema at the command gate. Extensions: `shape_ref`, `policy_citation`. Recorded as an event. |
| `idempotency-mismatch`<a id="problem-idempotency-mismatch"></a> | 422 | `INVALID_ARGUMENT` | same `Idempotency-Key`, different request hash. |
| `command-unresolved`<a id="problem-command-unresolved"></a> | 409 | `FAILED_PRECONDITION` | guarded command is executing or its outcome is unknown. Inspect the outcome before authorizing a new key; never automatically re-execute. See [guarded command recovery](../ops/command-recovery.md). |
| `source-denied`<a id="problem-source-denied"></a> | 410 | `FAILED_PRECONDITION` | The tenant's retention policy denies the source, the requested index version or the public session copy. Explicit bindings to denied sources also refuse a rebuild. Activation and rollback refuse affected versions. See [source retention](../ops/source-retention.md). |
| `overloaded`<a id="problem-overloaded"></a> | 503 | `RESOURCE_EXHAUSTED` (bridge `UNAVAILABLE`) | load shed: the instance is at `MUNARIUM_MAX_CONCURRENCY` in-flight /v1 (REST) or /mmp.v1 (gRPC) requests. REST responses carry `Retry-After: 1`. A large request, or a read with a large reply, also gets this refusal if it does not fit into the free [request memory](../ops/admission.md#memory-for-large-requests-and-replies). Code Mode also returns this refusal for a full queue, a tenant or token at its limit, or a queue wait that expires while a compatible worker is linked. Health/meta routes never shed. Emitted since 2026-08-17. With the opt-in [admission classes](../ops/admission.md) it is also returned when a heavy request meets a full `MUNARIUM_HEAVY_CONCURRENCY`, or when a control request finds no ordinary slot and cannot use the reserve (the reserve is full or the caller lacks the route's role). With [search Servers](../ops/search-servers.md) it is also returned when none of them has a free place for the search. |
| `session-turns-removed`<a id="problem-session-turns-removed"></a> | 410 | `FAILED_PRECONDITION` | The session exists, but its turns were removed after the [session retention](../guides/server-1.7.md#remove-old-turns). The detail has the time of the removal and the days of the retention. A hold on such a session is refused with it too. |
| `session-not-open`<a id="problem-session-not-open"></a> | 409 | `FAILED_PRECONDITION` (bridge `ABORTED`) | a turn (or lifecycle action) against a session that is closed or expired; the detail names the actual state. Added 2026-08-17 with `POST /v1/sessions/{id}/close`. |
| `statement-support-refused`<a id="problem-statement-support-refused"></a> | 424 | `FAILED_PRECONDITION` | The pinned runbook requires support for every statement. The answer contained weak, unsupported or unchecked statements. Inspect the [receipt](../guides/statement-support.md#read-the-receipt) before submitting another turn. |
| `required-evidence-unavailable`<a id="problem-required-evidence-unavailable"></a> | 424 | `FAILED_PRECONDITION` (bridge `INTERNAL`) | a REQUIRED layer of the turn's research profile produced no evidence, so the turn refuses rather than answering from an incomplete hierarchy. The detail names the **layer** and its refusal code, never the layer's sources — a caller who cannot see a source must not learn it exists from the shape of a refusal. With an explicit `collection_availability` policy it is also returned when the answer requires a member collection that could not be searched: any unavailable member under `require`, no completed member under `report`, or a required layer missing a member (refusal code `collection_unavailable`). A collection named in that detail is one the session can see; hidden collections are never searched or named. |
| `unknown-research-profile`<a id="problem-unknown-research-profile"></a> | 400 | `INVALID_ARGUMENT` | the turn named a `research_profile` the session's pinned runbook does not declare. Fails closed rather than falling back to the document path: silently answering a different question than the one asked is the worse failure. |
| `run-locked`<a id="problem-run-locked"></a> | 409 | `ABORTED` | this runbook run is already executing on another instance, which holds its [lease](../ops/clustering.md#diagnosing-a-crash-orphaned-run). The same answer ends a request whose instance lost that lease. Poll `GET /v1/runs/{run_id}` and retry when it settles. |
| `not-found`<a id="problem-not-found"></a> | 404 | `NOT_FOUND` | extensions: `kind`, `id`. |
| `invalid-input`<a id="problem-invalid-input"></a> | 400 | `INVALID_ARGUMENT` | malformed request outside schema concerns. [Document filters](rest.md#document-filters) also return this code for unknown keys, unsupported scope, empty or oversized lists, invalid paths, malformed [date ranges](rest.md#document-dates) or missing index metadata. |
| `unauthenticated`<a id="problem-unauthenticated"></a> | 401 | `UNAUTHENTICATED` | missing/invalid bearer token. |
| `forbidden`<a id="problem-forbidden"></a> | 403 | `PERMISSION_DENIED` | Valid token with the wrong tenant or role, a request or issued grant outside the current registration, or an application token that cannot cover the open session. |
| `quota-exceeded`<a id="problem-quota-exceeded"></a> | 429 | `RESOURCE_EXHAUSTED` | The [tenant or application quota](../ops/quotas.md) named in `quota` is exhausted. See `Retry-After` or gRPC `RetryInfo`. |
| `rate-limited`<a id="problem-rate-limited"></a> | 429 | `RESOURCE_EXHAUSTED` | per-tenant limits or provider budget (rpm/tpm) exhausted — including an upstream provider 429 that survived the retry policy (2026-09-01; previously flattened into `provider-error`). REST responses carry `Retry-After: 60` (the rpm window's upper bound). |
| `daily-cap-reached`<a id="problem-daily-cap-reached"></a> | 429 | `RESOURCE_EXHAUSTED` | the (provider config × tier) daily token cap is exhausted (spending caps, 2026-09-01: `spec.budgets.dailyTokens`, UTC-day window, migration 0029). The detail names the config, tier, remaining/limit and the reset; REST responses carry `Retry-After` = seconds to midnight UTC. Recovery differs from `rate-limited`: wait for the window, or re-send on a cheaper tier. |
| `extraction-deferred`<a id="problem-extraction-deferred"></a> | 429 | `RESOURCE_EXHAUSTED` | An isolated PDF did not acquire an extraction slot before the queue deadline and the build policy is `MUNARIUM_PDF_EXTRACTION_DEFERRED=fail`. Retry after extraction capacity returns. A queued build records `extraction_deferred`. |
| `provider-error`<a id="problem-provider-error"></a> | 502 | `UNAVAILABLE` | upstream LLM failure, refused/malformed/unsupported completion, or session token exhaustion after its single bounded retry; extensions: `provider`, `endpoint_fingerprint` (never key material). Dispatched calls retain their accounted usage even when no answer is returned. |
| `storage-error`<a id="problem-storage-error"></a> | 500 | `INTERNAL` | backend failure. |
| `originals-paused`<a id="problem-originals-paused"></a> | 503 | `UNAVAILABLE` | The operator paused original and evidence writes or the writer lost its lease. REST sends `Retry-After: 5`. Check the operation outcome before retrying. |
| `database-busy`<a id="problem-database-busy"></a> | 503 | `UNAVAILABLE` | every database connection of this Server was in use, and none became free within 30 seconds. Before 1.7.0 this was `storage-error`. REST responses carry `Retry-After: 5`. Compare `munarium_db_pool_connections` and `_idle` with the [pool math](../ops/clustering.md#pool-math), then raise `MUNARIUM_DB_MAX_CONNS` or add Servers. |
| `datastore-unavailable`<a id="problem-datastore-unavailable"></a> | 503 | `UNAVAILABLE` | a scope selected to serve from the datastore could not be served from its artifacts. There is deliberately **no fallback past selection**: a replica that agreed to serve a scope from the datastore leaves the traffic pool rather than silently answering from PostgreSQL, so the two engines can never be confused for each other. Recovery is an operator action, never a request-path one — `PUT /v1/retrieval-rollout` with `serving: postgres` (the rollback, never gated) or `mmctl datastore rollout set <collection|shape> <id> postgres` per scope for a whole corpus. |
| `artifact-blocked`<a id="problem-artifact-blocked"></a> | 409 | `FAILED_PRECONDITION` | **ClearView ART1/ART2.** A build refused in `MUNARIUM_ARTIFACT_DAMAGE_MODE=enforce` because its result (a reused, converged, uploaded or reconciled artifact) carries an active fleet block. Returned by the synchronous `POST /v1/index-artifacts/{index_version_id}/rebuild` and its gRPC route; a queued job records `artifact_blocked`. The detail names only the index version, artifact and incident ids. Nothing was published or bound. Not transient and carries no retry hint: the block clears only after a verified repair ([artifact damage](../ops/artifact-damage.md#builds-of-a-blocked-artifact)). An unavailable integrity check in `enforce` is `datastore-unavailable` instead. |
| `inference-stage-unavailable`<a id="problem-inference-stage-unavailable"></a> | 503 | `UNAVAILABLE` | **ClearView I1.** A read of an inference-enrolled collection whose configured stage could not run under the `require` policy (the default). The detail is content-free: `stage=<embedding\|reranking> state=<disabled\|unconfigured\|probe_failed\|unavailable\|budget_exhausted> reason=<code> policy=require policy_revision=<n>`. No partial or fallback result is returned. Recovery is an operator action: restore the endpoint or budget, re-probe after a configuration change, explicitly select `prefer`, or roll the collection back. A search of which Server refuses a statement for lack of time, or takes its cancellation for the deadline of the request, answers the same problem with the detail `stage=search state=unavailable reason=deadline`, also under `prefer` and on a collection without a binding. A question over several collections fails as a whole with it, except that under an explicit `collection_availability` policy a collection that ran into the `timeout_ms` of its own binding, while the caller has time left, is reported `unavailable` with the reason `binding_timeout`; the policy then applies as for any unavailable member, and `require` refuses with `required-evidence-unavailable`. See [inference endpoints](../guides/inference-endpoints.md#outage-policy) and [search statements](../guides/inference-endpoints.md#search-statements-and-the-deadline). |
| `inference-not-qualified`<a id="problem-inference-not-qualified"></a> | 409 | `FAILED_PRECONDITION` (bridge `ABORTED`) | **ClearView IR-1 to IR-4.** An inference management operation whose precondition is not met: inference disabled on the deployment, no `dailyTotalTokens` or `shadowDailyTokens` for what was asked, no current passing probe, an incomplete or mismatched semantic index, a change that requires rollback first, a state that does not permit the transition, or (SC2) a placement the configuration does not satisfy, with a `placement_*` reason. Also the refusal of the generic provider routes (`/v1/providers/{name}/embed`, `/complete`, `/health` and their `ProviderService` RPCs) for an `openai-compatible` configuration, which is reachable only through the governed inference routes; nothing is sent. The detail names the unmet condition. |

### platform identity/token slugs (emitted by the server layer, not the kernel)

| Slug | HTTP | gRPC code | Meaning |
|---|---|---|---|
| `two-person-approval`<a id="problem-two-person-approval"></a> | 403 | `PERMISSION_DENIED` | The deployment lists this operation in `approvals`. Two named people must use the [console approval queue](../guides/console-proxy-sign-on.md#two-person-approval). |
| `uid-required`<a id="problem-uid-required"></a> | 400 | `INVALID_ARGUMENT` | `X-Munarium-Uid` header (REST) / `munarium-uid` metadata (gRPC) missing on a `/v1` / `mmp.v1` call while `MUNARIUM_REQUIRE_UID=true` (the default) **and** the bearer is not a capability JWT — when it is, the token's `sub` supplies the uid and the call proceeds. Feedback and proposals always require a named uid. |
| `uid-mismatch`<a id="problem-uid-mismatch"></a> | 403 | `PERMISSION_DENIED` | the asserted uid differs from the capability token's `sub` claim. |
| `token-expired`<a id="problem-token-expired"></a> | 401 | `UNAUTHENTICATED` | The verified token, key or registration has expired. HS256 retains 30 seconds of leeway. |
| `token-revoked`<a id="problem-token-revoked"></a> | 401 | `UNAUTHENTICATED` | The token, key or application is revoked. Only HS256 can opt out of revocation checks. |
| `issuer-keys-unavailable`<a id="problem-issuer-keys-unavailable"></a> | 503 | `UNAVAILABLE` | The [grant exchange](../guides/application-credentials.md) could not verify the issuer's current keys. Check for an existing receipt by operation ID. A new grant requires fresh proof. |
| `application-suspended`<a id="problem-application-suspended"></a> | 401 | `UNAUTHENTICATED` | The verified credential belongs to a suspended application. An unknown or incorrect credential receives only `unauthenticated`. |
| `scope-missing`<a id="problem-scope-missing"></a> | 403 | `PERMISSION_DENIED` | the capability token lacks the scope the endpoint requires (`review` for the review queue, `query` for sessions, turns and answer feedback, `vocabulary` for proposals, `ingest` for file ingestion, `findings` for filing findings, `evidence` for the evidence plane). |
| `override-not-allowed`<a id="problem-override-not-allowed"></a> | 403 | `PERMISSION_DENIED` | an API model override named a provider the runbook's `models.allowOverrides` policy does not permit. |
| `removal-not-confirmed`<a id="problem-removal-not-confirmed"></a> | 409 | `FAILED_PRECONDITION` (bridge `ABORTED`) | runbook removal is double-pass: no pending request, wrong `removal_id`, or the 15-minute confirmation window expired. |
| `authoring-draft-invalid`<a id="problem-authoring-draft-invalid"></a> | 409 | `FAILED_PRECONDITION` (bridge `ABORTED`) | an authoring draft cannot export/apply while error-severity findings exist (or it has no documents yet) — export and apply re-validate inline; the detail lists the finding codes. |
| `runbook-removed`<a id="problem-runbook-removed"></a> | 410 | `NOT_FOUND` (bridge `FAILED_PRECONDITION`) | the exact name@version was soft-removed; its data is retained but the runbook is inaccessible. |

### Sealed evidence slugs

The structured-evidence plane. Note what the refusals deliberately do **not**
say: `evidence-forbidden` describes neither the artifact nor its class, because
learning "this exists and is above you" is itself a disclosure; and
`evidence-grant-invalid` covers four distinct causes under one slug so a caller
cannot probe for valid grant ids.

| Slug | HTTP | gRPC code | Meaning |
|---|---|---|---|
| `evidence-forbidden`<a id="problem-evidence-forbidden"></a> | 403 | `PERMISSION_DENIED` | the session does not **dominate** the artifact's authorization class (level, or a missing compartment). Also returned when a caller tries to SEAL above its own clearance — a principal may not mint evidence it could not itself read. |
| `evidence-expired`<a id="problem-evidence-expired"></a> | 410 | `NOT_FOUND` (bridge `FAILED_PRECONDITION`) | The named RPC uses `FAILED_PRECONDITION`. A retained original has been withdrawn, denied, replaced or removed, or evidence retention purged the bytes. The metadata row survives precisely so this is distinguishable from a 404: the citation was real, and the retention policy is the honest reason it no longer resolves. |
| `evidence-not-committed`<a id="problem-evidence-not-committed"></a> | 409 | `FAILED_PRECONDITION` (bridge `ABORTED`) | the manifest is registered but the bytes were never committed. A pending artifact is not evidence yet. |
| `original-range`<a id="problem-original-range"></a> | 416 | `OUT_OF_RANGE` | The original download accepts one satisfiable bytes range, in the Range header or the range query field. |
| `evidence-hash-mismatch`<a id="problem-evidence-hash-mismatch"></a> | 409 | `FAILED_PRECONDITION` (bridge `ABORTED`) | the caller's Code Mode hash differs from the manifest, or the stored bytes disagree with its `artifact_hash` or `bytes_len`. The detail distinguishes a stale request from damaged storage. A failed page read returns no rows. A damaged original returns no file bytes. |
| `evidence-malformed`<a id="problem-evidence-malformed"></a> | 422 | `INVALID_ARGUMENT` | a sealed CSV artifact cannot be decoded into rows under its manifest schema: invalid UTF-8, malformed CSV syntax, missing header, header or row width mismatch, or duplicate column names in the manifest. |
| `evidence-grant-invalid`<a id="problem-evidence-grant-invalid"></a> | 403 | `PERMISSION_DENIED` | the upload grant is unknown, expired, already spent, or bound to a different artifact. One slug for all four, on purpose. |
| `evidence-delete-retry`<a id="problem-evidence-delete-retry"></a> | 409 | `FAILED_PRECONDITION` (bridge `ABORTED`) | The bytes remain in storage. Repeat DELETE after the old copies have been retired. |
| `evidence-on-hold`<a id="problem-evidence-on-hold"></a> | 409 | `FAILED_PRECONDITION` (bridge `ABORTED`) | the artifact is under legal hold and cannot be purged. Distinct from `evidence-expired`: that one says the bytes are already gone, this one says they are deliberately being kept. A hold blocks deletion and never reading. |
| `result-too-large`<a id="problem-result-too-large"></a> | 413 | `RESOURCE_EXHAUSTED` | the artifact exceeds 8 MiB decoded. Direct Server callers can request an upload grant. On the MCP endpoint, also a tool result over `MUNARIUM_MCP_RESULT_MAX_BYTES`; the detail names a smaller limit or cursor, or the recovery read for an operation that ran. Also a read whose largest reply does not fit into the whole [request memory](../ops/admission.md#memory-for-large-requests-and-replies); the detail says what makes the reply smaller, or which setting to raise. |

### MCP endpoint slugs

ClearView ([operating the MCP endpoint](../ops/mcp.md)). These
are returned only by the opt-in MCP routes (`POST /mcp` and, when enabled,
`POST /mcp/{set}`). `mcp-set-not-granted` and `mcp-set-unavailable` are HTTP
`application/problem+json` entry refusals returned before reading the request
body, like `scope-missing`. The remaining slugs below are returned inside a
tool result with `isError: true` whose structured content is the problem and
whose `_meta["io.munarium/problem"]` is the slug. The two generation slugs and
`mcp-accounting-unavailable` are raised only under an MCP tool call; native
routes never return any of these. Entry refusals (`unauthenticated`,
`token-expired`, `token-revoked`, `application-suspended`, `scope-missing`,
`uid-mismatch`, `forbidden`,
`mcp-set-not-granted`, `mcp-set-unavailable`) keep their registered meanings
and HTTP statuses, with a `Bearer` challenge on 401.

| Slug | HTTP | gRPC code | Meaning |
|---|---|---|---|
| `mcp-set-not-granted`<a id="problem-mcp-set-not-granted"></a> | 403 | `PERMISSION_DENIED` | the token's `mcp_sets` claim does not list the requested tool set (whether or not the set exists), or the path segment is not a granted set name. Returned as an HTTP problem at entry with no retry guidance. |
| `mcp-set-unavailable`<a id="problem-mcp-set-unavailable"></a> | 404 | `NOT_FOUND` | the token's `mcp_sets` claim lists the requested tool set, but the set is not currently served (unknown, disabled, retired, empty, over the seven-tool limit, or `/mcp/research`). Returned as an HTTP problem at entry with no retry guidance; server logs and metrics record the specific cause. |
| `mcp-audit-unavailable`<a id="problem-mcp-audit-unavailable"></a> | 503 | `UNAVAILABLE` | Server could not confirm a durable audit record. Admission failures carry `executed: false`. A keyed call can be recovered with the same operation key. After a Code Mode run, failure to confirm completion withholds the result and reports `executed: true` when the worker confirmed execution. If a commit acknowledgement is lost and the database stays unreachable, the record can still show completion and its digest even though the caller received no result. A run has no operation key. |
| `mcp-tool-unavailable`<a id="problem-mcp-tool-unavailable"></a> | 403 | `PERMISSION_DENIED` | the tool or argument form is not offered on this deployment: the execution form of a generating tool with `MUNARIUM_MCP_PAID_TOOLS=disabled`, or any keyed execution with `MUNARIUM_MCP_EXECUTION=recovery-only`. The recovery form (the operation key alone) stays available. Recovery-only mode also disables `compute_evidence` run while allowing describe. |
| `mcp-operation-conflict`<a id="problem-mcp-operation-conflict"></a> | 409 | `FAILED_PRECONDITION` | the operation key already identifies a call with different arguments. Nothing ran. Recover with the key alone, or choose a new key for new work. |
| `mcp-operation-key-invalid`<a id="problem-mcp-operation-key-invalid"></a> | 400 | `INVALID_ARGUMENT` | the operation key cannot admit work: expired, beyond `MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS`, expiring before the work deadline, or expired before dispatch. Nothing ran. A client never extends a key or mints a replacement automatically. |
| `mcp-generation-not-authorized`<a id="problem-mcp-generation-not-authorized"></a> | 403 | `PERMISSION_DENIED` | an MCP call reached a model stage that is not authorized because generation is disabled, a contributor lacks an owner or allowances, the contributors lack a common payer, or the generation policy is unconfirmed across live replicas. Refused before the provider is contacted for that attempt. |
| `mcp-allowance-exhausted`<a id="problem-mcp-allowance-exhausted"></a> | 429 | `RESOURCE_EXHAUSTED` | the next physical model attempt does not fit the call's request allowance or a contributor's UTC-day allowance, also when the recorded spend is above 9223372036854775807. Refused before dispatch with nothing reserved. Earlier stages of the same call may have run and been charged. |
| `mcp-accounting-unavailable`<a id="problem-mcp-accounting-unavailable"></a> | 503 | `UNAVAILABLE` | the generation accounting store could not read the spend or reserve the attempt, so no model call was made. Spend that is known to be too high is `mcp-allowance-exhausted`. |
| `program-invalid`<a id="problem-program-invalid"></a> | 400 | `INVALID_ARGUMENT` | The source is empty, does not parse or uses an unsupported language feature. Server rejects empty source before contacting the worker or storing a program. |
| `program-failed`<a id="problem-program-failed"></a> | 422 | `FAILED_PRECONDITION` | The program threw or returned a value outside the JSON contract. |
| `program-limit`<a id="problem-program-limit"></a> | 422 | `RESOURCE_EXHAUSTED` | The program reached its work, memory or output limit. |
| `evidence-not-computable`<a id="problem-evidence-not-computable"></a> | 422 | `FAILED_PRECONDITION` | The table does not meet the standard profile’s evidence kind, format, column, row or byte requirements. If one whole declaration exceeds the page budget, both modes report `column_name_too_long` with limit `column_declaration_bytes`. |
| `evidence-incomplete`<a id="problem-evidence-incomplete"></a> | 422 | `FAILED_PRECONDITION` | The table was truncated or its CSV header or row count disagrees with the manifest. |
| `compute-timeout`<a id="problem-compute-timeout"></a> | 504 | `DEADLINE_EXCEEDED` | The run or request exceeded its deadline. No result was released. A slow program will likely time out again. Reduce its work before retrying. |
| `compute-unavailable`<a id="problem-compute-unavailable"></a> | 503 | `UNAVAILABLE` | Server could not reach a compatible worker or verify its response, or the engine failed after starting the program (`engine_fault`). The same input may cause the same fault again. |

For wide tables, repeat `describe` with `column_offset` set to the previous
`next_column_offset` and the same `artifact_hash`. A different hash gives
`evidence-hash-mismatch`. A negative offset or one at or beyond
`total_columns` gives `invalid-input`. Stop when the reply omits
`next_column_offset`. No page splits a declaration.

The maximum size in `limits.column_declaration_bytes` counts the encoded
column declarations in both the structured result and the escaped text copy.
Server subtracts 8192 bytes for fixed fields, the encoded coverage in both
copies and the JSON-RPC ID (at least 1024 bytes reserved) from
`MUNARIUM_MCP_RESULT_MAX_BYTES`. If one declaration alone exceeds that
budget, shorten the name or annotations or raise the reply limit.
Coverage is never abbreviated. If the list of denied columns leaves too
little room for one declaration, every page and run returns `result-too-large`
before contacting the worker. The detail gives the number of denied names
and the required reply limit. With the default limit of 262144 bytes,
the two-column example fits 485 denied names of 256 ASCII digits each.
A 486th name exceeds the limit. Escaping and longer declarations can
reduce this count. Check `limits.output_bytes` before a run. Server reserves
room for the full coverage and both copies of the result.

Only MCP problems can add `line` and `column` (one-based positions in the
submitted program), `limit` or `reason`. Error text is limited to 1 KiB.
For temporary worker outages, wait before making a new attempt. Server can reconnect for up to two seconds if a connection closes or is refused during setup or the worker compatibility check. Server never retries a program automatically.

## Session transcripts

An access token must still permit every collection that supplied a stored
passage, including for ordinary turns. Otherwise a transcript read returns
`forbidden` (403, gRPC `PERMISSION_DENIED`) and withholds all turns. The
reply identifies neither the collection nor the failed check.

A close can return the same refusal before the write or after the session
has been closed and the transcript withheld. Repeating the close is safe.
Restoring permission makes the original turns readable again.

## Review queue

[Certified answers](rest.md#certified-answers) use existing problem types.
Invalid pages or reasons return 400. Missing review authority or a decision
on one's own question returns 403. An unknown or inaccessible answer
returns 404. A conflicting decision or a lock timeout while reviewing
returns 409. Read the current state before deciding again. A failed reuse
check follows ordinary question handling and exposes no separate problem
type.

A [review change](rest.md#review-queue) requires an `Idempotency-Key`.
Reusing the same tenant review key across REST and gRPC with the same
item, actor and action returns the recorded result after access checks.
A different request gets `idempotency-mismatch` (422). An outdated head
gets `head-conflict` (409) with `expected` and `actual`. Missing or hidden
items return 404. A self-decision returns 403. Invalid filters, links,
keys, sizes or state transitions return 400.

## Idempotency scope

The `Idempotency-Key` header (REST) / `idempotency-key` metadata (gRPC) is
required for both [record creates](rest.md#answer-feedback-and-vocabulary-proposals)
and the command operations. The two command planes differ by one operation. **gRPC: all eight `CommandService` RPCs** — CreateVersion,
ProposeClaim, AppendEvents, OpenPromise, FulfillPromise, LockAnchor,
RecordCounts, UpsertDigest. **REST: the seven twins under `/v1/versions...`**
— `PUT /v1/versions/{id}/digests` (an upsert by definition) takes no key,
while its gRPC twin `UpsertDigest`, like every other command RPC, requires
one. Replaying the same key with the same body returns the recorded response;
the same key with a different body is `idempotency-mismatch` (422).

Command records are **plane-namespaced**: the stored request hash carries a `rest:` /
`grpc:` prefix, so reusing one Idempotency-Key for a REST command and its gRPC
twin is a 422 `idempotency-mismatch` — never a cross-format replay of a
response encoded for the other plane.

Idempotency is **not** enforced on the un-keyed writes
(shapes, sources, ingests, index build, providers, runbooks, approve) — source
repeating a source upload at the same path with the same bytes preserves the
same current source instead.

### Feedback and proposal errors

For the record creates, use a 1–256 byte nonblank key. A replay checks the
tenant, uid, protocol, operation and decoded request, then reads the original
record under current authority. An identical retry uses no further allowance.
A conflicting request returns `idempotency-mismatch` (422). Receipt retention
uses the normal key policy. The record and receipt are written together.

Missing keys, invalid categories or links, malformed bodies, stale vocabulary
revisions, oversized records and bad page limits return `invalid-input` (400).
A missing identity returns `uid-required` (400). Missing the route's required
scope returns `scope-missing` (403). A caller with `query` alone can list
their own answer feedback. The Server omits other authors' flags without
an error or a continuation for those flags.
A missing or unreadable target, another person's turn,
or a link outside the author's target returns `not-found` (404). The combined
per-author record ceiling returns `rate-limited` (429). Retrying cannot free
a slot. The tenant owner must review retention or the configured limit.

## Content-hash inputs

Wherever a request *supplies* a `content_hash` (ingest records, runbook
`contentHashes` bindings), it must be a full 64-character hex sha-256 digest —
anything else is `invalid-input` (400 / `INVALID_ARGUMENT`). Truncated or
non-hex values are rejected rather than matched loosely, because the hash is
an integrity claim, not a search term.

## Gate rule ids (`gate_findings[].rule_id`)

The gates' dotted rule vocabulary:

| Rule | Severity | Fires when |
|---|---|---|
| `gate.anchor-consistency` | block | claim/correction value differs from a locked anchor for the same `subject.key` |
| `gate.ledger-conflict` | block | a plain claim contradicts current accepted canon (declared supersessions exempt); suppressed when the same claim_key already drew an anchor finding |
| `gate.orphaned-reference` | warn | a correction targets canon never established |
| `gate.meta-leakage` | warn | AI/boilerplate markers in output text |
| `gate.lexical-similarity` | warn | ≥ 90% similar to a previous unit's text |
| `gate.chronology-order` / `-deadline` / `-duration` | warn (rule may declare block) | declaratively-armed calendar rules; fires only on CERTAIN violations |
| `gate.promise-unfulfilled` | warn | open promise past its due scope / final unit |
| `gate.counter-budget` | warn | whole-document frequency budget exceeded |
| `shape.schema-violation` | block | event body fails its shape's JSON Schema |

Backfill mode (`mode: backfill`) downgrades blocks to warns — conflicts in an existing corpus are
surfaced (claims disputed, findings filed) but never block.

## Build-job failure codes

A failed build job (`GET /v1/index-build-jobs`, `GET /v1/index-build-jobs/{job_id}`)
carries `error_code` only when the builder classified the failure's typed cause as it
recorded it (Server v1.5, ClearView C2; migration 0047). These are job outcomes, not
request errors: the read itself succeeds. Codes are lowercase snake case of at most 64
characters, enforced on write. Clients key on `error_code`, never on `error` text.
Each code's row carries a stable anchor, `#job-failure-<code>`, which the console's
build-job page links to.

| Code | Recorded when | `error` |
|---|---|---|
| `attempts_exhausted`<a id="job-failure-attempts_exhausted"></a> | the final attempt's lease expired before it completed, and expired-claim cleanup failed the job | build job failed: its final attempt stopped renewing its lease before completing |
| `invalid_input`<a id="job-failure-invalid_input"></a> | the build refused the job's target or parameters (`invalid-input` cause) | build job failed: the build refused the job's target or parameters |
| `not_found`<a id="job-failure-not_found"></a> | something the job names no longer exists (`not-found` cause) | build job failed: something the job names no longer exists |
| `storage_error`<a id="job-failure-storage_error"></a> | a storage-layer failure (`storage-error` cause); the driver text goes to the server log only | build job failed: a storage error occurred; see the server log |
| `staging_space`<a id="job-failure-staging_space"></a> | a spooled direct build needs more space than is available on the staging volume | build job failed: insufficient staging space before direct build extraction |
| `datastore_unavailable`<a id="job-failure-datastore_unavailable"></a> | a datastore artifact could not be read or written (`datastore-unavailable` cause) | build job failed: a datastore artifact could not be read or written |
| `provider_error`<a id="job-failure-provider_error"></a> | an upstream model provider call failed (`provider-error` cause) | build job failed: an upstream model provider call failed |
| `artifact_blocked`<a id="job-failure-artifact_blocked"></a> | the build was refused in `MUNARIUM_ARTIFACT_DAMAGE_MODE=enforce` because its result is a fleet-blocked artifact (`artifact-blocked` cause); not transient, a verified repair clears it ([artifact damage](../ops/artifact-damage.md#builds-of-a-blocked-artifact)) | build job failed: its result is an artifact blocked by artifact damage; repair is required |
| `extraction_deferred`<a id="job-failure-extraction_deferred"></a> | isolated PDF extraction reached its queue deadline with the deferred policy set to `fail` | build job failed: isolated PDF extraction was deferred; retry when extraction capacity returns |

Any other cause is unclassified: `error` is the generic message "build job failed; no
classified cause was recorded for this failure" and `error_code` is omitted. The same
applies to every failure recorded before migration 0047 and to a free-text failure
written by a v1.4 builder during rollout. Server never derives a code from stored text
and does not rewrite those rows; their original text remains in the database for the
operator. A successful, pending, running or cancelled job omits both members.

**Displayed-text change (v1.5).** In v1.4, `error` returned the stored error string,
which for a storage failure was the database driver's message. From v1.5 it is one of
the messages above. Scripts that matched `error` text must move to `error_code` where
one exists; a failure without a code has no stable machine-readable cause.

## Document default refusals

[`munarium-server document-defaults`](../guides/document-intelligence.md#review-document-defaults)
prints the reviewed effect as JSON. On exit 3, `reason` distinguishes a stale
preview, a failed preflight or a busy build or adoption. Check
`effect.refusals` for missing reports, the number of live replicas, replicas
that stopped reporting without signing off, affected processes,
memory requirements or running jobs. No switch or history row changes on
refusal. Review the new output before accepting again.

## Console fleet cutover refusals

`munarium-server console-fleet enable` (Server v1.5, ClearView LOGIN1; migration 0087)
runs the cutover preflight before it switches a deployment environment's console fleet
mode to `enabled`. A refusal writes nothing, exits with status 3 and prints
`{"result": "refused", "reason": <code>, "live_replicas": <count or null>}`. The codes
name the failed rule only; `console-fleet status` and
[`munarium-server replicas status`](../ops/clustering.md#replicas-that-stop-or-lose-contact)
name the replicas. This is an
operator command, not an HTTP problem type. See
[console sessions](../design/console-sessions.md#cutover).

| Code | Refused when |
|---|---|
| `membership_unavailable` | the replica heartbeats could not be read |
| `replica_lacks_console_sessions` | a live replica does not report the `console-sessions` capability (its `MUNARIUM_CONSOLE_SESSIONS` is not `enabled`) |
| `replica_unconfirmed` | a replica stopped reporting less than 10 minutes ago without signing off and may still serve |
| `replica_shortfall` | fewer replicas are live than expected: a v1.4 replica, one of unknown version or one whose heartbeat fails may be serving |
| `replica_excess` | more replicas are live than expected |

Before 1.7.0 the code `replica_count_mismatch` reported a live replica whose
`MUNARIUM_REPLICA_COUNT` differed from `--expected-replicas`. The configured count
is no longer compared.

`console-fleet disable` is never refused. A usage error exits with status 2 and a
database that cannot be reached with status 1 (status 2 when the failure occurs after
connecting).

`munarium-server replicas confirm-stopped` uses the same exit statuses. Its refusals are
`replica_live`, when the replica still reports, and `replica_unknown`, when there is no
heartbeat with this replica id in the deployment environment.

## Platform action records

Experimental [Stage 2 records](../reference/platform-stage2.md) use existing error families:
`invalid-input` for invalid canonical shapes/digests or missing prerequisites,
`forbidden` for current identity, producer, scope or recovery refusal, and
`idempotency-mismatch` for changed immutable identities. Exhausted storage
contention returns a storage failure; no error is an acknowledgement. REST and
`PlatformRecords` gRPC share these checks and the existing error mapping.

## Durable governance policies

Memory-version metadata can pin an immutable governance profile; omitted legacy
configuration retains legacy text comparison. See the
[policy and upgrade contract](../ops/governance-policy-upgrade.md) for creation,
explicit transitions, companion findings, exports and collection rebuilds.
Unknown profiles, undeclared transitions and external `governance.` findings are
`invalid-input`; a stale transition head is `head-conflict`. REST and native gRPC
share the same version creation and command evaluation behavior.
