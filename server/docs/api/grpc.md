# munarium-server gRPC API

**The proto files under [../../proto/mmp/v1/](../../proto/mmp/v1/) are normative.** This document
covers connections, metadata conventions, and the two gRPC planes. The generated message/service
reference is [grpc-reference.md](grpc-reference.md). Run
`python tools/gate_catalog.py regenerate` from `server/` to refresh it
along with the [other API files](../guides/validation.md#regenerate-the-server-api-files).
CI checks the reference against the compiled descriptors.

## Upload admission

Send the bearer credential and caller ID as metadata. The Server checks
authority and reserves space before giving a large message to the decoder.
The bridge checks the mapped REST route. For platform and evidence uploads
put the path and query parameters before the body in the protobuf message.
Server reads at most 64 KiB of parameters to check tenant or upload grant.
Signed operations and delegation chains are checked from the bounded record.
The public health and reflection services accept messages up to 65536 bytes.
See [admission](../ops/admission.md) for the shared process budget.

## Services

`mmp.v1.ServerApiService` is the canonical gRPC surface. Add new operations
to the REST API and [regenerate the named RPCs](../guides/validation.md#regenerate-the-server-api-files).

The eight typed services from `CommandService` through `AdminService` in
the table below are frozen. They keep their methods and fields, receive
corrections and gain no new methods. Clients built for 1.6 can continue to
use them through 1.7.x. No removal date is set.

For [application credentials](../guides/application-credentials.md),
`ServerApiService.ManageApplication` takes management authorization.
`ExchangeApplicationKey` and `ManageApplicationGrants` take the application
key in bearer metadata and need no `munarium-uid`. Both use the small
64 KiB frame limit. For a user, pass the identity token only in the
exchange body's `grant.identity_token` field. The three methods use the same
JSON, operation IDs, receipts and refusal slugs as REST.

Optional monetary accounting is available through `ServerApiService`:
`MonetaryPrices`, `AddMonetaryPrice`, `AddMonetaryObservation`, and
`MonetaryReport`. They use the same management authorization, tenant isolation,
JSON bodies and handlers as REST. See the
[monetary accounting guide](../guides/monetary-accounting.md).

| Service | Purpose |
|---|---|
| `mmp.v1.ServerApiService` | Server 1.2 complete named API: every documented REST operation, including vocabulary, answers, reports, authoring, source metadata, bulk ingest and server-streaming turns. Same handlers, authorization and audit as REST. See the [complete API guide](../../../clients/docs/guides/server-1.2.md). |
| `mmp.v1.CommandService` | writes through the gates: CreateVersion, ProposeClaim, AppendEvents, OpenPromise, FulfillPromise, LockAnchor, RecordCounts, UpsertDigest |
| `mmp.v1.QueryService` | GetHead, GetClaim, SliceFacts, GetLineage, ListAnchors, ListPromises, ComposeContext, CounterTotals, ListDigests — every read takes `as_of_seq` |
| `mmp.v1.RetrievalService` | HybridSearch (+ ProvenanceEnvelope), GetIndexVersion; collection twins: CreateCollection, ListCollections, GetCollection |
| `mmp.v1.IngestService` | PutSource (client-streaming, hash-verified, current bytes per tenant/path), RecordIngest; REST twin: IngestFiles (1..500, native bytes, per-item outcomes) |
| `mmp.v1.RunbookService` | ApplyShape, ApplyRunbook, RunRunbook, GetRun, ApproveStep; REST twins: ListRunbooks, GetRunbookInfo, ValidateRunbook, RequestRemoval, ConfirmRemoval |
| `mmp.v1.ProviderService` | ApplyProviderConfig, ProviderHealth, Complete, Embed |
| `mmp.v1.SessionService` | CreateSession / Turn / GetSession / CloseSession — data-plane auth (capability JWT + `munarium-uid`). Streaming turns use `ServerApiService/TurnStream`. |
| `mmp.v1.AdminService` | **partially served** (2026-08-18): Issue/List/RevokeAccessToken (mgmt role — the tokens plane's gRPC twin); CreateTenant/ListTenants/Usage answer UNIMPLEMENTED honestly |
| `grpc.health.v1.Health` | standard health checking (tonic-health) |

Server reflection is enabled (tonic-reflection), so `grpcurl` needs no local protos.

**ClearView fields (Server 1.5, release ready).** Fresh tags only; no
existing tag, type or default changes, and an older client's request selects
the v1.4 behavior:

- `RetrievalService/HybridSearch`: `HybridSearchRequest.disclose_execution = 6`
  (`false` = v1.4) and `HybridSearchResponse.execution = 3`, a
  `SearchExecution` whose legs use proto3 `optional` fields so an unmeasured
  count or exhaustion state is unset, not zero (R1).
- `SessionService/Turn`: `TurnRequest.collection_availability = 7`
  (`""` = v1.4, `report`, `require`; anything else is `INVALID_ARGUMENT`) and
  `TurnResponse.coverage = 9` (C1). The semantics are those of the REST turn in
  [rest.md](rest.md); streamed turns use `ServerApiService/TurnStream`, whose
  `progress` and `done` JSON match the REST SSE stream.
- Every `ErrorInfo` may carry `retryable` and `retry_action` metadata (R11), as
  described in [errors.md](errors.md#retry-guidance).

## Capability report

Call `ServerApiService/GetCapabilities` with an empty `ServerApiRequest`
and a `capabilities_read` bearer in the authorization metadata. The
`ServerApiResponse.body` bytes carry the same [versioned JSON report](capabilities.md)
as `GET /v1/capabilities`, scoped to the calling tenant and answering replica.

## Evaluations

`ServerApiService.ListEvaluations` and `ServerApiService.GetEvaluation` return the
JSON of [the two REST reads](rest.md#evaluations) and need the management role.

## Limits

`ServerApiService.GetQuotas` and `ServerApiService.SetQuota` accept the
usual management bearer and UID metadata. Use the [quota guide](../ops/quotas.md)
for the application query parameter and JSON change body. An exhausted
quota returns `RESOURCE_EXHAUSTED` with `ErrorInfo.reason` set to
`quota-exceeded`, a `quota` metadata field and `RetryInfo`.

`ServerApiService.GetLimits` takes an empty `ServerApiRequest` and the usual
bearer and user metadata. Decode the body as [GET /v1/limits](rest.md#server-limits)
JSON. Older replicas can return `UNIMPLEMENTED`.

A call that [Server 1.8 will refuse](rest.md#requests-that-server-18-refuses)
carries `x-munarium-limit-notice` in its initial response metadata, with the
same text as the REST header.

`QueryCollections`, `ComposeAnswer` and `SearchCollection` carry the
[REST response fields](rest.md#questions-passages-and-citations) in their JSON
bodies. For a typed session turn, read `TurnResponse.shortened_stages` and
`TurnCompletion.model_context` (field 10). Older servers omit this field.
Field 9 remains `TurnCompletion.multi_collection`. `QueryCollections` and
`ComposeAnswer` accept [`multi_collection`](../guides/multi-collection.md#ask-a-single-question)
in their JSON request and return the report in their JSON reply.
An absent `window_tokens` means the window is unknown.

For [report pages](rest.md#report-pages), put `limit` and `cursor` in
`ServerApiRequest.query_parameters` alongside the filters. Read `next_cursor`
from the JSON reply. REST and the named RPCs accept each other's cursors.
`Seal` uses the same [JSON envelope and decoded limits](rest.md#upgrading-request-limits)
as REST. The gRPC message allows another 65,536 bytes for parameters and
protobuf framing. This allowance does not increase the JSON limit.

## Session transcripts

`GetSession` checks the access token's present permission for every
collection with stored passages, including hits and provenance envelopes
on ordinary turns. A search with no passages adds no requirement. If access
is missing, the whole read returns `PERMISSION_DENIED` without identifying
the collection. Restoring access restores the original turns. Static control
and management credentials keep their existing access. To read a part of the
turns, call `ServerApiService.GetSession` with the query parameters `limit` and
`after_ordinal`, as in [REST](rest.md#session-transcripts).

`CloseSession` checks the caller before closing and checks the transcript
afterwards. A `PERMISSION_DENIED` reply can mean the session is closed and
the turns were withheld. Repeating the close is safe.

## Certified answers

`ServerApiService` exposes `SetCertifiedAnswers`, `ListCertifiedAnswers`,
`GetCertifiedAnswer`, `CertifyAnswer` and `WithdrawCertifiedAnswer`. Use
the [REST fields and access rules](rest.md#certified-answers) with `id` in
`path_parameters`, pagination in `query_parameters` and JSON in `body`.
A typed session turn accepts `decline_certified` and returns
`TurnCompletion.certification` on reuse. A replica without these operations
returns `UNIMPLEMENTED`.

## Review queue

Use `ServerApiService.ListReviews`, `GetReview` and `ChangeReview` with the
[REST fields and access rules](rest.md#review-queue). Supply `id` in
`path_parameters`, filters in `query_parameters`, and the JSON change in
`body`. Set `idempotency-key` metadata for a change. REST and gRPC share
review operation keys. On `ABORTED` read the item again and decide whether
to submit a new action with its current head.

## Answer feedback and vocabulary proposals

`ServerApiService` exposes `CreateAnswerFeedback`, `ListAnswerFeedback`,
`CreateVocabularyProposal` and `ListVocabularyProposals`. Use the
[REST record bodies, permissions and pagination rules](rest.md#answer-feedback-and-vocabulary-proposals).
Set `idempotency-key` metadata for both creates, with a distinct key per
protocol. List requests send `after` and `limit` as query parameters. A key
conflict returns `INVALID_ARGUMENT` with reason `idempotency-mismatch`.
An older Server can return `UNIMPLEMENTED` before dispatch.

## Evidence row pages

`ServerApiService/DownloadOriginal` streams the [original attachment](rest.md#download-an-original)
as `ServerApiResponse.body` fragments. Set path parameters `id`, `source_id`
and `sha256` and the required query parameter `index_version`. The query
also accepts `publication_id`, `effective_on` and a single `range` such as
`bytes=0-1023`. Initial metadata includes `x-content-sha256` and
`x-content-length` for the selected bytes and `x-content-range` on a
partial response. An empty file may have no fragments. Require successful
terminal status and verify length and digest before keeping the file.

`ServerApiService/GetRows` forwards `evidence_id` as a path parameter and
`from` and `limit` as query parameters. Its response body contains the same
JSON bytes as the [REST page](rest.md#evidence-row-pages), including JSON
`null` for a sealed NULL from Server 1.7.0. `evidence-malformed` is carried
in `ErrorInfo.reason` with `INVALID_ARGUMENT`. The row operation is available
through the full API bridge.

## The two gRPC planes

Both serve the identical services — the conformance suite diffs their answers.

### 1. Direct TCP port (50051)

In 1.6, the direct listener serves TLS using the same
`MUNARIUM_TLS_CERT_FILE` and `MUNARIUM_TLS_KEY_FILE` as REST.
For a private CA, pass the CA file to your client and use the certificate's
hostname. The experimental platform profile uses its own certificate,
key, and client CA for mutual TLS. [Platform Stage 1](../reference/platform-stage1.md)

`MUNARIUM_TLS=disabled` explicitly keeps REST and gRPC plaintext outside
the platform profile. Use `grpcurl -plaintext` only with that listener
or with a 1.5 plaintext listener. [Transport security](../guides/transport-security.md)
Disable the listener with `MUNARIUM_GRPC_ADDR=disabled`.

```bash
grpcurl -cacert ca.crt localhost:50051 list
grpcurl -cacert ca.crt localhost:50051 grpc.health.v1.Health/Check
grpcurl -cacert ca.crt \
  -H "authorization: Bearer <token>" \
  -H "munarium-uid: user-1" \
  -d '{"version_id":"memv-...","as_of_seq":"5"}' \
  localhost:50051 mmp.v1.QueryService/SliceFacts
```

### 2. Gateway plane (443, gRPC over HTTP/2)

A production gateway terminates TLS on 443 and routes gRPC to port 50051 and
REST to port 8080. Since 1.6.0 the shipped Helm Gateway declares **HTTPS on
port 443** with the certificate in `gateway.tls.secretName`, and re-encrypts to
Server; `gateway.tls.enabled: false` is the explicit plaintext opt-out (HTTP
on port 80). Locally, `docker compose --profile gateway up` demonstrates the
routing on port 8443 over TLS, with Envoy's certificate from the generated set.

```bash
# a configured TLS-terminating ingress routing gRPC to port 50051
grpcurl -H "authorization: Bearer <token>" \
  <your gRPC host>:443 grpc.health.v1.Health/Check

# authenticated query through that configured TLS ingress
grpcurl -H "authorization: Bearer <token>" -H "munarium-uid: user-1" \
  -d '{"version_id":"<existing-version-id>"}' <your-gRPC-host>:443 mmp.v1.QueryService/GetHead

# local compose gateway (TLS; trust the generated CA copied out of the tls-init service)
grpcurl -cacert munarium-tls/ca.crt localhost:8443 grpc.health.v1.Health/Check
```

Deployment note: unless disabled, the direct:50051 listener runs in-container, but whether it is
reachable from outside depends on the platform exposing a raw TCP port. The Helm chart does
so with a LoadBalancer Service (`directGrpc.enabled`); a platform with a single HTTP ingress
reaches gRPC through the 443 gateway plane instead.

## Metadata conventions

| Key | Applies to | Semantics |
|---|---|---|
| `authorization` | all | `Bearer <token>`; tenant scope derives from the token |
| `idempotency-key` | all Command RPCs and both record creates | required; replay-same-request returns the recorded outcome; replay-different-request fails `INVALID_ARGUMENT` (mmp:idempotency-mismatch) |
| `munarium-uid` | `mmp.v1.*` RPCs except `ExchangeApplicationKey` | required end-user id asserted by the API-management layer; missing → `INVALID_ARGUMENT` (mmp:uid-required) unless the bearer is a capability JWT, whose `sub` then supplies the uid; when present it must equal that `sub` → `PERMISSION_DENIED` (mmp:uid-mismatch). gRPC interaction rows record the call envelope (method, uid, tenant, latency) — full body capture is the REST plane. |

Set appropriate deadlines on bounded reads (`grpcurl -max-time`, tonic
`Request::set_timeout`). The Server sheds requests at its concurrency limit
(`RESOURCE_EXHAUSTED` with `overloaded` details); it does not configure a blanket
gRPC request timeout. Session turns can spend provider tokens after a client
disconnects, so the official clients exempt turns from automatic deadlines and
retries. Inspect the session transcript before submitting a replacement turn.

**platform parity (landed 2026-08-18):** the platform surface has gRPC
twins, every one calling the SAME op function as its REST handler:

- `SessionService` (`session.proto`, new) — CreateSession / Turn /
  GetSession / CloseSession. Data-plane auth: capability JWT (or static
  token) + `munarium-uid` metadata, query scope + revocation enforced exactly
  like REST; a turn against a non-open session answers
  `FAILED_PRECONDITION` (mmp:session-not-open). Turn interaction rows carry
  session/runbook attribution. `TurnCompletion.statement_support` (tag 8)
  carries [sentence results](../guides/statement-support.md#read-the-receipt) when enabled.
  A strict refusal returns `FAILED_PRECONDITION` with `statement-support-refused`.
  `TurnCompletion.multi_collection` (tag 9) carries the optional
  [statement citations and paired quotations](../guides/multi-collection.md).
  `SessionTurn.completion_json` preserves the report.
  Earlier messages omit the field. Older decoders ignore it.
- `AdminService` — now **served**: IssueAccessToken / ListAccessTokens /
  RevokeAccessToken (mgmt role). The tenant-lifecycle RPCs remain declared
  and answer `UNIMPLEMENTED` honestly (tenancy is provisioned out of band). The issued JWT is never stored — the gRPC capture
  layer records no bodies by construction.
  Server 1.7 adds repeated `mcp_sets` at tag 7 on `IssueAccessTokenRequest`
  and tag 11 on `AccessTokenInfo`. An empty issue list has the same meaning
  as omitting it in REST. See [MCP tool sets](../ops/mcp.md#tool-sets).
- `RunbookService` — ListRunbooks / GetRunbookInfo / ValidateRunbook /
  RequestRemoval / ConfirmRemoval (additive).
- `IngestService.IngestFiles` — the batch ingest plane (ingest scope);
  bytes ride native (no base64 on this plane); per-item outcomes.
- `RetrievalService` — CreateCollection / ListCollections / GetCollection.

**Server 1.2 complete API:** `ServerApiService` adds named RPCs for reports,
index builds, `/healthai`, multi-collection search and all other documented
REST operations. HTML `/admin` pages, Swagger UI and Prometheus output retain
their browser/tool-specific representations. The declared tenant-lifecycle
placeholders have no implemented REST counterpart and remain unimplemented.

Historical platform verification on 2026-08-18 used grpcurl against the pg store:
shape→collection→runbook→ingest→session→turn→close end-to-end, with the
close→turn refusal and UNIMPLEMENTED tenant RPCs captured.

## Status codes

Source retention reports `FAILED_PRECONDITION` with `source-denied` for
affected index versions, direct reads and explicit-bind rebuild failures.
Prefix- and media-bound rebuilds record exclusions and can activate a new
version under the same rules as REST. [Source retention](../ops/source-retention.md#read-and-rebuild-behavior)

Full mapping in [errors.md](errors.md). Every error status carries structured details in
`grpc-status-details-bin`: a `google.rpc.Status` with one `google.rpc.ErrorInfo` whose
`reason` is the problem slug, `domain` is `mmp.ioka.io`, and `metadata` mirrors the REST
problem+json extensions — never parse English message text. The two you must handle in
write loops:

- `ABORTED` — optimistic head conflict (`expected_head` stale). `ErrorInfo.metadata` carries
  `expected`/`actual` (same member names as the REST problem+json). Re-read head, retry.
- `FAILED_PRECONDITION` — policy rejection. The claim was recorded **disputed**, not dropped;
  gate findings (dotted `gate.*` rule ids) ride in `ErrorInfo.metadata.gate_findings`
  (with `findings_total` / `findings_truncated` when the trailer cap applied).

Auth failures are typed: missing/invalid token → `UNAUTHENTICATED`; a valid `ro` token on a
command → `PERMISSION_DENIED`.

## Retry contract

For legacy Command RPCs, idempotency keys are recorded **after** a command completes, so there is no
in-flight reservation: re-sending a command whose request may already have
been delivered can execute it twice. `UNAVAILABLE` on an established stream
does not tell the client whether the Server is still executing the call.
The typed clients repeat a gRPC command with the same idempotency key only
when `ErrorInfo.reason` is `overloaded`. This means admission refused the
request before execution. Reads also retry transient failures within the
configured attempt limit. Turns, provider calls and `ServerApiClient` calls
are sent once. Rate limits, daily caps and held run locks return immediately.

For an eligible retry, wait for the longer of the usual backoff and
`google.rpc.RetryInfo.retry_delay`. This optional detail accompanies
`ErrorInfo` whenever REST sends `Retry-After`. The [error registry](errors.md)
lists the codes on each surface. All four clients return the error with its
delay if the wait exceeds the timeout for an attempt. Java gRPC also checks
the remaining context deadline. An absent or invalid hint leaves the usual
backoff in place.

Deadline expiry arrives as `CANCELLED` ("Timeout expired", from the client's own
timeout layer) or `DEADLINE_EXCEEDED` (server-side); both are transport
faults, and neither makes a command safe to re-send.

`IngestService.PutSource` takes messages of up to 256 MiB. The whole document can
be larger, up to [`document.bytes`](../ops/admission.md#large-documents). The
clients' chunk helpers frame at 1 MiB, so a single message never approaches
tonic's 4 MiB default.

## Client libraries

Official clients (Rust, Python, .NET, Java) speak this plane natively — see
[clients/](../../../clients/README.md). They decode the structured error details, enforce the
proto3 zero-sentinel rules, and surface the documented transport gaps as typed errors.

## Plane parity notes

`ServerApiService.InferenceStatus` and `ServerApiService.InferenceReport`
provide the same management operations, tenant scope and response payloads as
the [REST inference routes](rest.md#inference-status-and-report).

`ServerApiService.ConsoleActionsReport` serves the
[console actions report](rest.md#console-actions-report) with the same
management authorization, filters and response as REST. Pass the filters
as `query_parameters` and send the management bearer and uid as metadata.

- Server 1.2 supplies a named `ServerApiService` RPC for every documented REST
  operation, including reports, findings, chronology rules, provider budgets,
  authoring, bulk ingest, artifact administration and streaming turns. Operator
  role requirements are preserved; being a management operation is not a
  transport exception. `/admin` HTML and `/docs` Swagger UI remain browser
  representations, not additional programmatic APIs.
- The complete API request preserves optional query values (including zero),
  explicit JSON null and 64-bit integers. Existing specialized RPCs retain their
  historical proto3 scalar conventions; use the complete API for exact REST
  payload parity. Both dispatch to the same validation and service code.
- `ClaimOrigin` is on both transports. Findings reads/writes, `rule_prefix`,
  overdue-promise filters and per-call token budgets are also available through
  the complete API. See [token budgets](../tokenbudgets.md).
- `ApplyShape` accepts an optional `version_id`; when set, the publication is recorded as a
  ledger claim and `event_id` is returned — identical to REST `POST /v1/shapes?version_id=`.
- `ApplyRunbookResponse.event_id` and `ApproveStepResponse.event_id` are **reserved-empty** on
  both planes today (runbook application records no ledger event; the approval transition's
  event id is not yet surfaced).
- `GetRunResponse.version_id` and `CompleteRequest`/`EmbedRequest.version_id` exist as of the
  client program's C5 pass: run-lineage attribution and invocation provenance are now identical
  on both planes (both run the shared `op_get_run` / `op_complete` / `op_embed` implementations).
- `ComposeContextRequest.as_of_date` is unsupported and returns `INVALID_ARGUMENT`.
- For [document filters](rest.md#document-filters), encode the REST filter
  object in `HybridSearchRequest.filter_json` (field 4) or
  `TurnRequest.filter_json` (field 8). An empty string leaves retrieval
  unrestricted by metadata. The typed search RPC requires a metadata
  key alongside the collection. For the older collection-only filter use
  the JSON RPC or REST. Filtered responses return `filter_json` and
  `documents_without_metadata_left_out` on fields 4 and 5 for search and
  10 and 11 for turns. Each turn collection envelope carries `filter_json`
  on field 3. JSON request RPCs accept the REST `filter` member. Older
  servers can ignore unknown protobuf fields. Verify the response echo.
- `SourceHeader.document_date` (field 5) and `IngestFile.document_date`
  (field 6) state the [document date](rest.md#document-dates). Results carry
  the stored `document_date` and `document_date_removed`. An empty string
  states no date and removes an earlier one.

Server 1.2 vocabulary CRUD/settings/refresh, explicit vocabulary-scoped search and
checked narrative answers under `/v1.2/` have native RPCs and methods in all four
Server SDKs. Existing gRPC session turns also use the shared collection-vocabulary
retrieval path. Hit metadata carries pinned source locations. See the
[1.2 guide](../guides/collection-vocabularies.md).

## Durable governance policies

Memory-version metadata can pin an immutable governance profile; omitted legacy
configuration retains legacy text comparison. See the
[policy and upgrade contract](../ops/governance-policy-upgrade.md) for creation,
explicit transitions, companion findings, exports and collection rebuilds.
Unknown profiles, undeclared transitions and external `governance.` findings are
`invalid-input`; a stale transition head is `head-conflict`. REST and native gRPC
share the same version creation and command evaluation behavior.
