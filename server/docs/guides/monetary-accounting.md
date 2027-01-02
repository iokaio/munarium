# Optional monetary accounting (P14)

The existing `GET /v1/reports/cost` remains a **session completion token** report:
its turn counts and provider/model totals have not changed. Monetary reporting is
separate and requires PostgreSQL. No prices are downloaded or assumed; without a
catalog the token APIs work as before and monetary amounts are unknown. Local
endpoints are not implicitly free. These reports are accounting evidence, not a
provider invoice or a monetary admission limit.

## Scope and coverage

PostgreSQL-backed gateway completions (including structured/helper calls) and
embedding cache misses record each HTTP submission before sending. Retries share
an invocation ID but have separate attempt IDs and submission-time price pins.
A failure to commit an attempt prevents that submission. Cancellation, transport
failure, exhausted retry, invalid JSON, or a lost observation write leaves an
unresolved attempt at its conservative estimate. A pre-send crash can therefore
overcount attempts; it must never imply zero liability. Failed attempts are not
presumed free, even for HTTP 429. Embedding cache hits create no attempts.
Accounted units retain the gateway's existing token estimate when evidence is
incomplete; that heuristic is not a guaranteed upper bound on provider charges.
Unresolved liability remains explicit even if the estimate is small or zero.

The scope is `recorded_gateway_http_attempts`. Memory servers, legacy records,
older binaries, direct custom providers bypassing the HTTP adapter, `/healthai`
probes, document intelligence and infrastructure bills are outside this scope.
Their unknown attempt count is `unrecorded_attempts: null`; there is no fabricated
backfill. `entire_tenant_bill` is always false. During a rolling upgrade, old
writers keep working but their calls remain outside coverage. Upgrade all gateway
writers before relying on this scope.

## Management API

All operations require the tenant's static management token (or existing
development auth-disabled mode). They share handlers with native gRPC
`ServerApiService`; no separate typed monetary protobuf service is introduced.
Capability and `rw`/`ro` tokens cannot administer tariffs or read reports.
Bodies are UTF-8 JSON on both transports.

| REST | Native RPC | Purpose |
|---|---|---|
| `GET /v1/monetary/prices` | `MonetaryPrices` | Read immutable tenant tariffs |
| `POST /v1/monetary/prices` | `AddMonetaryPrice` | Append a tariff; identical repeats are idempotent |
| `POST /v1/monetary/observations` | `AddMonetaryObservation` | Append usage/cost reconciliation |
| `GET /v1/reports/money?from=...&to=...` | `MonetaryReport` | Submission-window report with coverage and attempt detail |

`from` and `to` are required RFC 3339 instants, inclusive/exclusive respectively.
An empty window is rejected. For more than 10,000 attempts, narrow the
window or request [pages](../api/rest.md#report-pages). In paged mode
`totals_scope` is `page`. Coverage and subtotals apply to that page only.
Each page reads one PostgreSQL statement snapshot and selects the latest
observation per attempt. Returned revision/price
IDs identify that calculation; corrections do not erase original observations.
Authorized database audit readers can inspect all `monetary_observations` rows.

Coverage separately counts priced, missing-price, missing-usage, unknown-category
and unresolved attempts; these categories can overlap. Observed input/output
totals are **known subtotals**, independent of conservative `accounted_units`.
Unknown counts are `null` in individual records. Monetary totals are grouped by
currency, never converted or added across currencies. Micro-unit amounts and
aggregate token counts are decimal integer strings to preserve browser precision.
A subtotal is not the entire tenant bill.

## Immutable fictional tariff

These rates are fictional, not current provider prices. Supply all fields:

```json
{
  "id": "fictional-usd-2026-09",
  "provider": "ollama",
  "route": "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
  "model": "fictional-model",
  "currency": "USD",
  "valid_from": "2026-09-01T00:00:00Z",
  "valid_until": "2026-10-01T00:00:00Z",
  "basis": "inclusive",
  "rates": {
    "input": {"micro_units": 1, "per_tokens": 3},
    "output": {"micro_units": 0, "per_tokens": 1}
  }
}
```

A micro-unit is one millionth of the named currency. Numerators are nonnegative
u64 integers, denominators positive u64 integers; zero explicitly means free.
Use integer-capable JSON clients above 2^53. Unknown fields/category names fail
validation. IDs cannot be reused with different content. Overlapping windows for
the same provider/route/model are rejected, including different currencies, so
selection is unambiguous across replicas.

`route` is lowercase SHA-256 of the adapter's canonical JSON
`{"url": effective_request_url, "routing": configured_openrouter_downstream_or_null}`.
It distinguishes endpoints, completion/embedding paths and configured routing.
Use the hash from a recorded attempt, or compute it with
`munarium_providers::accounting::route_identity` from operator-owned configuration. No URL,
credential, prompt or completion text is stored in the monetary ledger. Provider
and model are the resolved request selection; the tariff must cover the route's
pricing, including any gateway-managed downstream choice.
URLs with userinfo or query parameters other than `api-version` are recorded as
`unpriceable-route`; potentially credential-bearing values are not even hashed
into accounting identifiers. Such attempts retain unknown-price coverage.

`inclusive` applies input/output rates to totals including cache input and
reasoning output. Additional cache/reasoning rates are forbidden to avoid double
charging. Anthropic cache counts are added to its exclusive input count;
OpenAI-compatible cache/reasoning counts are already subsets. Ollama uses its
prompt/evaluation counts. Missing counts remain unknown, never inferred from the
stable response's zero defaults.

`partitioned` requires six rates and six known counts: `input`, `output`,
`cache_read`, `cache_write`, `reasoning`, `context`. Subtract cache from input and
reasoning from output before charging those categories separately. Subsets cannot
exceed their parent. Context is a separate billable unit with an operator-defined
fixed rate; context-tier applicability must be established by operator evidence.
Adapters do not attest every partition count, so partitioned pricing generally
needs reconciliation. Unknown response usage categories prevent automatic pricing.
A missing/expired tariff or absent required rate remains unknown, even for zero
token counts.

For each category calculate `ceil(tokens * micro_units / per_tokens)` with u128
intermediates, sum with checked arithmetic, and require the result to fit u64.
Rounding is per category, per attempt. At the example rate, 1 and 3 input tokens
each cost 1 micro-unit; 4 cost 2. Overflow rejects calculation; automatic recording
leaves the durable attempt unresolved for reconciliation. It never wraps or
saturates into a plausible price.

## Unknown prices and token budgets

A reply can have reliable token counts and still an unknown price, for example when
it was served by a priority tier. The daily token budget (`dailyTotalTokens`) and
MCP generation settlement reserve separate pre-send amounts for the same call; each
settles against its own reservation according to the reported counts:

| Reported counts | PostgreSQL daily budget | MCP settlement |
|---|---|---|
| Both counts reported, reliable, `u64` sum fits | Reported sum (keeps its reservation if above `i64::MAX`) | Reported sum (stored up to `i64::MAX`, `settled`) |
| Both counts reported, unreliable, `u64` sum at or below that budget's reservation | Its reservation | Exact reservation (`uncertain`) |
| Both counts reported, unreliable, `u64` sum above that budget's reservation | Reported sum (keeps its reservation if above `i64::MAX`) | Reported sum (stored up to `i64::MAX`, `settled`) |
| One count reported, the other missing or malformed | Larger of its reservation and that count (keeps its reservation if above `i64::MAX`) | Exact reservation (`uncertain`) |
| Both counts missing, or `input + output` overflows `u64` | Its reservation | Exact reservation (`uncertain`) |

A sum that does not fit in `u64` counts as missing, so both budgets keep their own
pre-send reservations. For a `u64` sum above PostgreSQL `BIGINT` max (`i64::MAX`),
the PostgreSQL daily budget rejects the settlement update and keeps its reservation,
while MCP settlement clamps the stored value at `i64::MAX`. When several stored
amounts add up to more than `i64::MAX`, both budgets are
[exhausted and stay readable](../tokenbudgets.md#large-totals).

Which replies have reliable counts and known prices:

| Reply | Price | Counts |
|---|---|---|
| Standard billing, or a service tier or region that the reply does not state | From the tariff | Reliable |
| Another service tier, region or speed, given as text | Unknown | Reliable |
| OpenAI-compatible cache writes that fit in the input | Unknown | Reliable |
| Anthropic one-hour cache writes, with a breakdown that matches their total | Unknown | Reliable |
| OpenAI-compatible null for `cached_tokens`, `reasoning_tokens` or `total_tokens` | Unknown | Reliable |
| A missing or malformed input or output count, or null or malformed Anthropic `cache_read_input_tokens` or `cache_creation_input_tokens` (leaves input missing) | Unknown | Missing or incomplete |
| A sum `input + output` that does not fit in `u64` | Unknown | Overflow (counts as missing) |
| A part larger than its total or a wrong `total_tokens` | Unknown | Unreliable |
| Null or malformed values in any other field the adapter reads | Unknown | Unreliable |
| A field in `usage` that the adapter does not know | Unknown | Unreliable |
| Anthropic server tool requests, or text, audio, image or other detail counts above zero | Unknown | Unreliable |

With 5,000 tokens reserved and unreliable counts, a reported sum of 54 settles at
5,000 and a sum of 99,000 settles at 99,000. MCP settlement above its reservation
is recorded as [usage above the reservation](../ops/mcp.md), also when the counts
are unreliable.

An unknown price is never zero, and no multiplier is applied for another tier. A
null OpenAI-compatible `service_tier` counts as not stated.

When a part is larger than its total, or `input + output` or OpenAI-compatible cache
parts overflow `u64`, no monetary observation is recorded and the attempt stays
unresolved at its pre-send estimate. Cache parts are compared only with a reported
input. If `prompt_tokens` is absent, overflowing cache parts still record an unpriced
observation with `accounted_units` at least the pre-send estimate. When Anthropic's
exclusive `input_tokens + cache_read + cache_write` overflows `u64`, `input` is
recorded as unknown (`null`), MCP keeps its exact reservation, and the attempt stays
unpriced with `accounted_units` at least the pre-send estimate.

Two amounts follow other rules:

- `accounted_units` in the monetary report stays at least at the pre-send estimate
  while a usage category is unknown, also when the budgets use the reported tokens.
- The per-tier `dailyTokens` budget uses the counts in the completion response. It
  does not check the details above.

### Cache tokens

| | `inclusive` tariff | `partitioned` tariff |
|---|---|---|
| Anthropic cache reads and five-minute writes | Input rate | Needs reconciliation |
| Anthropic one-hour writes | Unknown | Needs reconciliation |
| OpenAI-compatible cache reads | Input rate | Needs reconciliation |
| OpenAI-compatible cache writes | Unknown | Needs reconciliation |

A partitioned tariff needs all six counts. No adapter reports `context`, so an
operator observation must supply it. Anthropic one-hour writes and OpenAI-compatible
nonzero cache writes also set `unknown_categories` because one integer cannot separate
multiple retention rates; reconciliation must supply an applicable tariff and verified
categories.

A provider can charge less than its input rate for a cache read and more for a
cache write. An inclusive tariff charges both at the input rate, so its result can
be above or below the invoice. It also does not cover discounts, taxes, regional
surcharges or tool fees. Reconcile with the invoice when these matter.

### Attempt observers

An `AttemptObserver` in `munarium_providers::accounting` receives the counts and a
list of fixed `ReplyNote` labels through `finish_with_notes`. By default this calls
`finish`, so existing observers need no change. An observer that ignores the notes
should treat `unknown_categories` as unreliable counts. `counts_reliable` applies
the rules above. More labels can be added later, so a `match` on `ReplyNote` needs a
wildcard arm. The labels contain no provider text, and the Server does not store them.

`reply_model` passes on the model name exactly as the provider wrote it. Never log or
store raw provider text from `reply_model`; compare it with an expected identifier first.

### Changes from earlier versions

| Reply | Before | Now |
|---|---|---|
| Anthropic standard tier, region, speed, cache breakdown, thinking tokens or zero server tool counts | Unknown price, unreliable counts | Price from the tariff, reported tokens |
| Anthropic other tier, region or speed, or one-hour cache writes | Unknown price, unreliable counts | Unknown price, reported tokens |
| OpenAI-compatible tier other than `default`, given as text | Price from the tariff, reported tokens | Unknown price, reported tokens |
| OpenAI-compatible tier that is empty or not text | Price from the tariff, reported tokens | Unknown price, unreliable counts |
| OpenAI-compatible nonzero cache writes | Recorded as zero, unknown price, unreliable counts | Recorded, unknown price, reported tokens |
| OpenAI-compatible null `cached_tokens`, `reasoning_tokens` or `total_tokens` | Price from the tariff | Unknown price |
| A wrong or malformed `total_tokens` | Price from the tariff, reported tokens | Unknown price, unreliable counts |
| OpenAI-compatible part larger than its total | Reported tokens in the budgets | Unreliable counts |
| Anthropic `thinking_tokens` above `output_tokens` | Unreliable counts, unpriced observation recorded | Unreliable counts, no observation, attempt unresolved |
| Counts in doubt because of an unknown field, detail or nonzero Anthropic server tool counts, with a sum above the MCP reservation | MCP keeps its reservation | MCP uses the reported sum (stored up to `i64::MAX`) |

OpenAI-compatible includes OpenRouter and custom endpoints. An endpoint that reports
its own tier name now has an unknown price. Record it with an operator observation.
Anthropic `thinking_tokens` above `output_tokens` now also carries `output_detail`.
Earlier observations are not recalculated. Requests, completion responses, status-200
error/refusal adapter behavior and the defaults for an absent tier or region are
unchanged.

## Corrections and late evidence

An observation body is:

```json
{
  "id": "fictional-reconciliation-1",
  "attempt_id": "attempt-id-from-report",
  "previous_revision": 0,
  "usage": {
    "input": 4, "output": 2,
    "cache_read": null, "cache_write": null,
    "reasoning": null, "context": null,
    "unknown_categories": false
  },
  "accounted_units": 6,
  "resolved": true,
  "evidence_ref": "fictional-provider-receipt-1",
  "price_id": null
}
```

Use the report's current revision (`0` means no observation). A new ID with a stale
revision fails. Repeating the identical ID/body returns the original calculation
without another charge; reusing an ID with different content fails. Corrections
need a new ID, current revision and evidence reference. Only safe receipt IDs
belong in `evidence_ref`, never invoice bodies, credentials or private URLs.
Accounted units must cover observed tokens; incomplete/unresolved observations
must also retain at least the pre-send estimate. This report does not change the
separate daily token admission ledger.
Management operators attest this evidence; the server does not independently
verify provider invoices.

The submission-time snapshot remains valid for that work after expiry. Late
usage uses that snapshot; today's catalog never reprices historical work. For an
initially unpriced attempt, an operator may name `price_id` with applicability
evidence. It must match provider/route/model and the original submission window.
Once established, that pin cannot change. A request outside a tariff's validity
window cannot be reconciled against that tariff.

## Migration, rollback and validation

Migration `0037_monetary_accounting.sql` adds three tables, indexes and append-only
triggers. It neither rewrites existing data nor estimates legacy usage. Catalog
insertion serializes per tenant; observations serialize per attempt with revision
checks. Database roles with DDL privileges remain trusted operators. Backups
retain price/observation identities; a restore only preserves its recorded
horizon. No erasure or retention deadline is implied; see the
[retention inventory](../ops/retention-inventory.md).

Old binaries can read token state after migration but do not record monetary
attempts. Rollback creates a coverage gap: retain all tables, pins and observations
and resume with a compatible writer. Never edit migration history to hide a gap.
New binaries can continue token-only operation with an empty price catalog.

Focused checks from `server/` (PostgreSQL requires a disposable test database):

```powershell
cargo test --locked --offline -p munarium-core -p munarium-store-pg --test money
cargo test --locked --offline -p munarium-server providers_api::usage_tests
cargo test --locked --offline -p munarium-server money_api::tests
cargo test --locked --offline -p munarium-server money_api::settlement_tests
cargo test --locked --offline -p munarium-providers --test accounting_notes --test accounting_usage
cargo test --locked --offline -p munarium-server --features json-arbitrary-precision money_api::tests
cargo test --locked --offline -p munarium-server docs_coverage
```

Fixtures and tariffs are fictional. No live provider, price lookup or paid
qualification is needed.
Without `MUNARIUM_TEST_DATABASE_URL`, the database-dependent tests print an
unavailable notice and return early; that is not PostgreSQL coverage.
