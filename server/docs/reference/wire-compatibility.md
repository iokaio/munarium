# Wire compatibility: integer inventory and evolution policy

P11 inventory of Server 1.2.1 / MMP v1 and the four Server SDKs at 1.1.1,
starting from `53e273e` (P10). The compatibility record supports Server minors
1.2 and 1.1. Transport capacity and supported storage ranges are separate:
an exact `u64` on the wire is not necessarily persistable in PostgreSQL `BIGINT`.
P10 erasure and continuous reauthorization are outside this work.

## Integer field inventory

Normative sources are [REST DTOs](../../src/munarium-api-types/src/lib.rs),
[typed MMP](../../proto/mmp/v1/) and the
[native bridge](../../proto/mmp/v1/server_api.proto). Integers remain JSON numbers;
typed protobuf tags and scalar types are unchanged. The native bridge carries
UTF-8 JSON bytes, not `google.protobuf.Struct` floating-point numbers.

| Field family (including request and response occurrences) | Wire carrier | Store/domain boundary |
|---|---|---|
| Ledger `seq`, `head_seq`, `expected_head`, `as_of_seq`, `fulfilled_seq`, digest `built_from_seq`; problem `expected` / `actual` | REST `u64`; protobuf `uint64` | Persisted sequence/head is `0..=9223372036854775807`. Appending at the maximum fails before mutation. A larger inclusive read pin still includes every persistable sequence; it is clamped only for the SQL bound. Expected-head values remain exact for conflicts. |
| Counter `count`, `total`, optional `budget` | REST `u64`; protobuf `uint64` | Each PostgreSQL count/budget fits nonnegative `BIGINT`; SQL aggregate totals fail with the existing storage error when their sum exceeds signed 64-bit capacity. Memory aggregates support `0..=u64::MAX` and reject sum overflow. |
| Retrieval `event_watermark`, build `watermark_seq` | REST `u64`; protobuf `uint64` | Persisted nonnegative `BIGINT`, checked on writes and reads. Index reactivation must not wrap an oversized watermark into a negative value. |
| Provider/turn `input_tokens`, `output_tokens`; P01 usage evidence components; reservation `units`, `original_units`, `accounted_units`, `held_units`, `settled_units`, reservation count | REST integers; typed completion/turn protobuf `uint64`; evidence in JSON extensions | Individual PG reservation amounts are bounded by signed 64-bit. Core usage arithmetic is checked `u64`; unknown usage is not inferred from zero or missing evidence. Sums of reservation amounts are 128-bit inside Server; a sum above signed 64-bit exhausts the budget. |
| Reports: interactions, turns, overrides, tokens, held/settled tokens, reservations, limit/remaining, requests/errors, runs/steps, active users, refusals/completions, percentiles, hierarchy/completeness totals, bucket seconds | REST `i64`; native bridge only for full reports | Signed 64-bit DTOs and SQL aggregates. In the budget report, a held or settled total above signed 64-bit has the integer 9223372036854775807, which then means "at least", and the exact total in the optional string `held_tokens_exact` or `settled_tokens_exact`. Budget ceilings above that number act as that number. Usage and cost token sums follow the same rule with [field-specific exact totals](../api/rest.md#large-token-totals). Other values that do not fit fail instead of wrapping. |
| Source/file `bytes_len`; bulk `total`, `already_present`, `stored`, `skipped_existing`, `pending`, `failed`, missing/mismatched counts | REST `u64`; typed source length `uint64` | Bulk manifest lengths persist as `BIGINT`; HTTP source payload has an independent 256 MiB ceiling and file/batch input has a 500-item ceiling. Collection `source_count` is `i64` / protobuf `int64`. |
| Digest `tier` | REST `u8`; protobuf `uint32` | REST numeric carrier maximum 255; typed gRPC must reject 256 before narrowing. This carrier limit is separate from supported digest tiers. |
| `top_k`, limits/fact limits, `max_tokens`, token budgets, embedding `dimensions`, ranks, ordinals, retries, disclosed conflicts, runbook versions | Mostly REST/protobuf `u32`; some REST `usize` or `u64` | Per-operation limits apply before allocation; the [token budget table](../tokenbudgets.md) defines the eight configured ceilings. PostgreSQL chunk/approval ordinals are nonnegative `INTEGER` (maximum 2147483647). Typed embedding dimensions use `uint32`, while the REST DTO uses `u64`. |
| Access/minimum access levels; interaction status/latency; artifact format version/file count/attempts | REST `i32`; relevant typed fields `int32` | Signed 32-bit carrier, with endpoint-specific valid values. These are not general unsigned counters. |
| Artifact bytes, evidence row windows, generation and expected/staged/serving generations | REST `i64`; native bridge | Signed 64-bit database fields, with domain checks for valid generations/window bounds. |
| Build-job history (ClearView R6/R9): per-version `attempts`, progress `units_done` / `units_total`, event `seq`; `generation`, `selected_ordinal`, `committed_generation`, `attempt_generation` | REST `i64` / `i32`; native bridge only | Nonnegative `BIGINT` / `INTEGER` columns. New members on new read-only routes; absent `units_total` means unknown, never zero. No typed protobuf message or field is added. |
| ClearView R1/C1: search `execution.version`, leg `candidate_limit` and `fetched`; turn `coverage.members[].hits` | REST `u32`/`u64`; typed `uint32`/`optional uint64`/`optional uint32` with presence | Computed per request, never persisted. `null`/unset means not measured or not searched, never zero. |
| ClearView IR/I1/I2: search `execution.stages[].policy_revision` and `scored`; inference `revision`, `expected_revision`, `timeout_ms`, `max_candidates`, `max_document_bytes`, `embed_dimensions`, `semantic_chunks`, `semantic_vectors`, usage `attempts`, `accounted_units`, `missing_usage` | REST `u64` | Binding revisions and limits are persisted as PostgreSQL `BIGINT`/`INTEGER` within their documented ranges; counts are computed per request. Daily `accounted_units` preserves the signed OpenAPI `int64` limit and adds `accounted_units_exact` only above it. REST-first: no typed gRPC field. |
| Evidence `from`, required `total`; recorded/skipped duplicate/rule counts | REST `usize` | Architecture-sized local carrier, exact integer JSON. Evidence `from` is also bounded by signed-64 audit storage; window defaults and caps remain operation-specific. |
| Model context `window_tokens`, `passages_sent`, `passages_omitted`, `reserved_output_tokens` | REST `u32`, typed `uint32` | The model window is optional. `TurnCompletion.model_context` uses tag 10 alongside `multi_collection` on tag 9. An unknown window omits its size and estimate. Passage counts and reserved output describe the request. See [model context windows](../tokenbudgets.md#model-context-windows). |
| Context estimated/budget tokens, health latency/failure counts, turn elapsed milliseconds, authoring finding totals, datastore chunk count, build `max_chars`, token `ttl_secs` | REST `u64` / `usize`; relevant typed fields `uint64` | In-memory/computed quantities are not all persisted `BIGINT`s. A token TTL above 24 hours is read as 24 hours with a [notice](../api/rest.md#requests-that-server-18-refuses), and Server 1.8 refuses it. Existing admission and resource caps remain in effect. |

The PostgreSQL implementation is in
[store-pg](../../src/munarium-store-pg/src/) and
[retrieval-pg](../../src/munarium-retrieval-pg/src/). Existing budget reservation
range checks and core checked usage sums are controls, not new fixes. SQL
aggregation failure is an error, never a truncated successful report. A total that
is too large for its integer field also has its exact text. The
inventory does not assert that every platform-sized allocation or internal
generation arithmetic site has been qualified at its theoretical maximum.

Request narrowing failures (bulk lengths, approval ordinals, evidence offsets
and typed digest tiers) use the existing `invalid-input` mapping. Unrepresentable
store/report values use the existing `storage-error` mapping. No error slug or
database migration is added. Previously wrapped negative stored values now fail
the affected unsigned reads; this change does not rewrite or repair those rows.
Valid existing data and wire payloads retain their formats. Rolling back code
requires no data conversion, but restores the former unchecked behavior.

## SDK carriers and browser boundary

| Consumer | Exact integer representation | Relevant limit |
|---|---|---|
| Rust | DTO `u64`/`i64`, serde JSON integer numbers, prost integer fields | Native type bounds; `ApiResponse` keeps bytes and can decode a typed DTO or raw value |
| Python | Arbitrary-precision `int`, JSON parser integers, protobuf integer fields | Sequence, watermark, byte-length and counter carriers enforce unsigned-64 bounds; a float/bool/string is not an integer token |
| .NET | `ulong` / `long`, `JsonElement`, protobuf unsigned/signed fields | Typed bounds; raw JSON permits exact `GetUInt64` / `GetInt64` |
| Java | `long` in the typed facade, Jackson `JsonNode`, protobuf Java `long` bit carrier | Typed nonnegative `uint64` domain is `0..=Long.MAX_VALUE`; full API raw JSON supports exact large integer nodes. A fractional JSON number must not truncate to an integer |
| Browser JavaScript (no official Server SDK in this tree) | Ordinary `JSON.parse` uses `Number` | Exact only through `2^53 - 1`; parsing `9007199254740993` this way loses information before a reviver can repair it |

Applications requiring larger browser integers must use a lossless JSON parser
on the response text or an integer-aware intermediary. Do not convert an already
rounded `Number` to `BigInt`. P11 does not silently change v1 numeric members to
strings. An additive exact representation needs a separate contract proposal
with old/new precedence and conflict rules.

## Unknown-field and presence policy by direction

| Direction/surface | Existing policy retained and tested |
|---|---|
| REST requests | Unknown object members remain permissive. Known fields must satisfy their types and endpoint validation. Unknown fields cannot opt a caller into new authority. No global `deny_unknown_fields`. |
| Typed protobuf requests | Unknown tags are skipped. Existing scalar-zero sentinels remain; the typed clients reject explicit zero when it cannot be distinguished from omission. Native bridge JSON retains explicit zero/null/empty-list distinctions. |
| REST typed responses | Added fields are tolerated. Missing optional fields and explicit null map to absent where the DTO declares an option. Evidence row pages require a non-null integer `total` in OpenAPI. The Rust DTO keeps `Option<usize>` for compatibility and decodes omission or null as `None`. Typed evidence clients reject either case. Rust/Python typed governance enums reject unknown strings; Java/.NET string members preserve them, and disputed predicates treat only explicit `accepted` as non-disputed. Java/.NET primitive members can default to zero when absent. Consumers must not infer permission or success from an unrecognized string. |
| Typed protobuf responses | Unknown fields are skipped. Unknown/unset claim status, provenance and finding severity decode conservatively as disputed, emergent and block. Raw enum values must never become accepted/witnessed/info by default. |
| Extension maps / full API responses | Preserve raw JSON, unknown fields and opaque IDs without inventing domain meaning. Reading a future usage quality string does not establish known usage. |
| SSE | Existing parsers ignore unknown event kinds/stages as documented and retain terminal done/error handling. New stages must not become successful completion. Reuse the existing SSE controls. |
| Persisted documents | Apply each document's schema/version policy. JSONB metadata is an extension point; governed artifact/version formats retain their version checks. Wire tolerance is not permission to decode every persisted future version. |
| Native bridge | `body` remains bytes with content type; endpoint JSON rules apply after routing. Protobuf additions to the wrapper are independent of additions inside the body. |

Presence is field-specific: optional null and omission may both mean absent;
explicit zero and an empty list can have real semantics. The old typed proto3
sentinels are not retroactively given presence. Use the full API for those cases.

## Compatibility evidence

Boundary fixtures exercise `2^53 - 1`, `2^53`, `2^53 + 1`, signed-64 maximum,
maximum-plus-one and unsigned maximum as appropriate to the carrier. Invalid
JSON numbers include negative, fractional, boolean, string and oversized values.
PostgreSQL tests seed only test-owned rows near the sequence limit, then exercise
ordinary writes/reads/pins; no production sequence setter or enormous write loop
is introduced.

Synthetic previous/current response fixtures cover the 1.1 baseline and additive
usage/optional metadata, missing/null fields, future fields/enums and opaque IDs.
They qualify current decoders against those shapes; they are not an execution
claim for every previously published SDK/server binary. The full named API still
requires Server 1.2; Server 1.1 compatibility applies to the historical typed
facades described in [the SDK record](../../../clients/compatibility.json).

The actual SDK source references are `clients-v1.1.0` at
`afd3eb7bfcea253ce7f48f7060c72c23e26920c0` and `clients-v1.1.1` at
`95af0e76160bfe024c4954bc66f0bf72d714a7a1`. Their completion-reader source blobs
are identical: Rust wire DTOs `c17f221d4777182ed6df0a102c1fcd188a9f2d47`, Python
models `2e6c903a572e162e283972c1403f252e1e9119be`, .NET models
`4143483013bb439b4d25cc1f394352f5acf5510f`, and Java provider models
`37b4aed21be319618f6fd00c69365da6d73493c6`. The Rust fixture freezes the previous
seven-field completion reader and decodes current additive responses with both
models, using current serializer dependencies. This is previous-release model
compatibility evidence, distinct from the supported Server minor-version policy
and from executing released binaries. It does not attest that older clients have
the conservative unknown-enum fixes introduced here.

No normative DTO fields, proto tags, generated SDK files or locked contracts
change. Source and generated versions remain Server wire crates 1.2.1, SDKs
1.1.1 and MMP major 1. The existing publisher/generator and drift checks remain
automatic; no re-vendoring is needed for tests or conversion implementation fixes.

Validation results and exact regression commands are recorded with
[P11 in the implementation plan](../design/lessons-from-vcp-impl.md#11-wire-compatibility).

## ClearView release status

By maintainer decision of 20 November 2026, the ClearView wire additions are
release ready for Server 1.5: R1 execution disclosure, C1 coverage, R11 retry
hints, C2 `error_code`, the inference stage receipts and routes, and the MCP
endpoint. They are no longer experimental. Hub decision records (ADRs)
0020–0028, which hold their shared semantics, were accepted as written on
20 November 2026. Opt-in and default-off behavior is unchanged: each addition
below still returns the v1.4 bytes unless a caller or operator selects it.
Export through the contract publisher and re-vendoring remain separate steps.

## ClearView phase 2: explain a retrieval result

Additions in Server 1.5. Each is opt-in or an
optional member; nothing new is persisted, and no existing DTO type, member,
protobuf tag or default changes.

### R1: search execution disclosure

- `SearchRequest.disclose_execution` (REST) and
  `HybridSearchRequest.disclose_execution = 6` (typed gRPC) request an
  `execution` object. Omitted or `false` returns the v1.4 response.
- The REST response is `DisclosedSearchResponse`, which flattens the unchanged
  `SearchResponse` and adds `execution` only when requested, so the bytes of a
  response without it are exactly v1.4's. Server tests compare those bytes.
- Since 1.7.0 `POST /v1.2/search` has the same request field and response
  member. That request refuses unknown fields, so an older Server answers the
  field with `invalid-input`. A collection with inference stages returns
  `execution` there without the field too.
- Typed gRPC adds `HybridSearchResponse.execution = 3` (a message, so it has
  presence) and `SearchLegExecution` proto3 `optional` fields: an unmeasured
  count or exhaustion state is unset, never zero. REST serializes it as `null`.

### C1: explicit partial multi-collection reads

The shared semantics are hub ADR 0021 (accepted 20 November 2026). Its open
choices are taken as follows:

| ADR 0021 open choice | Choice in this implementation |
|---|---|
| Wire spelling of the policy selector | `collection_availability` on the turn request: REST/SSE enum string, typed gRPC `string` tag 7 where `""` is v1.4. Unknown values are `invalid-input` on both. |
| Per-member outcome and reason fields | `coverage` (`policy`, `complete`, `members[]`, `withheld_claims`) on `CoveredTurnResponse`, which flattens the unchanged v1.4 `TurnResponse`; typed gRPC `TurnResponse.coverage` tag 9. Outcomes `complete`, `empty`, `unavailable`; stages `search`, `probe`; reasons `no_active_index`, `engine_unavailable`, `search_failed`. |
| Whether `require` is offered natively | Offered, explicit only. It refuses with the existing `required-evidence-unavailable` slug before query expansion or completion spends. |
| A shared deadline across members | Not introduced. Members keep the request's existing bounds. |

- Without a policy the turn response, the SSE sequence and the typed response
  are unchanged; a response without `coverage` serializes byte for byte as v1.4.
- SSE `probe` and `retrieval` stages gain optional `outcome`/`reason` members
  only under an explicit policy. No stage is added or renamed.
- A turn's `coverage` is returned, not written to the transcript, so
  `GET /v1/sessions/{id}` is unchanged.

### R11: retry guidance

Problems may carry `retryable`/`retry_action` for the slugs listed in
[retry guidance](../api/errors.md#retry-guidance), and gRPC adds the same keys to
existing `ErrorInfo` metadata. Other problems serialize exactly as before.

## ClearView phase 6: optional inference stages

Additions in Server 1.5 (IR-0 to IR-4, I1, I2). A collection that is not
enrolled, and every deployment that never enables and binds the endpoint,
produces exactly the v1.4 wire bytes and index ids (COMPAT-T4).

- **Search.** `SearchExecutionDto.stages` (`SearchStageDto[]`) is serialized
  only when non-empty, so an R1 disclosure of an unenrolled collection is
  unchanged. A read of an enrolled collection always carries `execution`
  with `stages`, whether or not `disclose_execution` was set: its response is
  not a v1.4 response, and an I1 fallback must be disclosed. Typed gRPC
  `HybridSearch` has no collection filter, so it never reads an enrolled
  collection and gains no field.
- **Multi-collection reads (IR-3).** `CoveredTurnResponse` (REST, SSE
  `done`, native bridge) and the `/v1.2/query` response gain an optional
  `execution` member (`ReadExecutionDto`: `version`, `stages`), serialized
  only when a searched member is enrolled, so a read of unenrolled
  collections is byte-identical. Its receipts carry an optional
  `collection` member, which `SearchStageDto` serializes only when set: a
  single-collection receipt is unchanged. Typed gRPC `TurnResponse` gains no
  field (REST-first); `/v1.2/query` over `ServerApiService` carries the JSON
  member as is.
- **Conflict report of a single question (1.7.0).** The requests of `/v1.2/query`
  and `/v1.2/answers` accept an optional boolean `multi_collection`, default false.
  The response has the member `multi_collection` only if it was true. Both
  operations over `ServerApiService` carry the JSON unchanged. These requests
  refuse unknown fields, so Servers before 1.7.0 answer `invalid-input`
  and never a reply without the report.
- **Provider configuration.** `spec.provider: openai-compatible`,
  `spec.models.rerank`, `spec.inference` (`embedDimensions`, `maxBatch`,
  `maxRequestBytes`, `maxAttempts`, `allowTestBackend`) and
  `spec.budgets.shadowDailyTokens` are optional and omitted when unset, so an
  existing configuration serializes unchanged. `rerank`, `inference` and
  `shadowDailyTokens` are refused on other kinds. `ProviderId` gains
  `openai_compatible`.
- **Build jobs.** `IndexBuildJobRequest.kind` accepts `semantic`; existing
  kinds are unchanged.
- **New operations.** `POST /v1/providers/{name}/inference-probe`,
  `GET/PUT /v1/collections/{id}/inference`,
  `POST /v1/collections/{id}/inference/enroll` and
  `POST /v1/collections/{id}/inference/rollback`, with the DTOs in
  `munarium_api_types::inference`. They are added to the generated full-API
  operation catalog (`ServerApiService` and the four SDK families).
- **Problems.** `inference-stage-unavailable` (503) and
  `inference-not-qualified` (409) are new slugs with retry guidance; no
  existing slug changes.

| ADR 0023 open choice | Choice in this implementation |
|---|---|
| Shadow quota and its allocation | `budgets.shadowDailyTokens` on the bound configuration is carved out of `dailyTotalTokens`: shadow attempts reserve only from it (ledger scope `shadow`), serving, build and probe attempts only from the remainder (scope `all`). Absent authorizes no shadow work. |
| Wire spelling of the stage policy | `policy: "require" \| "prefer"` per stage on the binding; omitted is `require`. |
| Refusal types | `inference-stage-unavailable` for a refused read; `inference-not-qualified` for management preconditions. |
| Stage receipt | `execution.stages[]`: `stage`, `policy`, `policy_revision`, `applied`, `state`, `reason`, `fallback`, `identity`, `scored`, and `collection` on a multi-collection read. |

### SDK status

The generated full-API operation catalog is unchanged (no operation is added),
and the native bridge carries the new JSON members without regeneration. The
hand-written typed facades do not expose the new members yet; REST callers can
read them from raw JSON.

- R1: Python's committed `retrieval_pb2` stubs are regenerated. The new
  request field breaks exhaustive `prost` literals of `HybridSearchRequest`
  without `..Default::default()`. The official Rust client's gRPC transport
  sets the field explicitly to its v1.4 value (`8f81f7f`), because its facade
  does not return `execution` yet.
- C1: Python's committed `session_pb2` stubs are regenerated. The new
  request field breaks exhaustive `prost` literals of `TurnRequest` in the same
  way. The official Rust client sets it explicitly to `""`, the v1.4 value
  (`8f81f7f`).

## Server 1.7 MCP tool sets

MMP v1 adds the optional `mcp_sets` array to the REST token issue request
and token listing, gRPC `IssueAccessTokenRequest` tag 7 and `AccessTokenInfo`
tag 11, and the capability-token claim. Existing JSON and protobuf encodings
are unchanged when no set is supplied. An omitted or empty request grants
entry to `research` when the token carries `mcp`. Token listings omit the
REST member when the issuance audit has no set restriction. The two new
entry problems are `mcp-set-not-granted` and `mcp-set-unavailable`.

**Rust source break.** The generated gRPC structs and the shared REST DTOs now
have one more public field. Applications constructing any of these messages
with a complete Rust literal must set `mcp_sets: None` on the REST DTO or
`mcp_sets: Vec::new()` on the gRPC type to retain the old behavior. A Rust
client compiled against the 1.6 wire crates keeps its original wire behavior.
Match the Rust client and wire crate minor versions when upgrading, since the
1.6 client uses exhaustive literals.

See [the MCP operator guide](../ops/mcp.md#roll-out-and-roll-back-tool-sets)
for mixed versions and rollback.
