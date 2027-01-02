# Semantic indexing and reranking through an inference endpoint

**ClearView IR-0 to IR-4, I1, I2, SC2 (Server 1.5).**
[Munarium Lens 1.6.0](../../../lens/README.md)
is the recommended self-hosted endpoint for semantic search and reranking.
See [Semantic search with Lens](lens.md) for deployment and enrollment. Inference
is opt-in and Server works without Lens. Any endpoint implementing the same
routes can be used; Lens is the reference endpoint and the only one tested for
this integration. Lens production qualification remains pending. The design is
in [airk-analysis.md §8](../design/airk-analysis.md#8-semantic-embedding-and-reranking-through-an-inference-endpoint).

Lens 768-dimensional embeddings require Server 1.5.2 or later; earlier Servers refuse that binding, while Lens reranking works from Server 1.5.1.

Since 1.7.0 Server sends `x-munarium-request-id` and `traceparent` to every
configured `openai-compatible` endpoint on the governed inference path,
including readiness and model inventory reads. Any implementation of the Lens
profile receives those headers and may ignore them. Server follows no redirects.
By default Server sends its own fresh trace and discards outside trace state.
Only `MUNARIUM_TRACE_TRUST_INBOUND=true` lets a valid outside parent continue
with valid `tracestate`. Set it only on a trusted link.

A caller-supplied request ID that passes the
[header checks](../../../docs/reference/telemetry-profile.md#following-a-request)
reaches the endpoint as written. Keep personal data and secrets out of it.
Other model provider kinds receive none of these correlation headers.

Installation alone downloads no model, makes no
inference call, rebuilds no corpus and changes no index id. Every collection
keeps the v1.4 hash path until an operator completes all of the steps
below.

## Contents

1. [What you need](#what-you-need)
2. [Turn the capability on](#turn-the-capability-on)
3. [Apply and probe the endpoint configuration](#apply-and-probe-the-endpoint-configuration)
   - [Live status and reporting](#live-status-and-reporting)
   - [Inference in the operator console](#inference-in-the-operator-console)
4. [Bind a collection](#bind-a-collection)
5. [Build the semantic index](#build-the-semantic-index)
6. [Compare in shadow](#compare-in-shadow)
7. [Enroll and verify](#enroll-and-verify)
8. [Outage policy](#outage-policy)
9. [Shared and dedicated placement](#shared-and-dedicated-placement)
10. [Roll back](#roll-back)
11. [Budgets, attribution and shadow allocation](#budgets-attribution-and-shadow-allocation)
12. [The endpoint protocol Server speaks](#the-endpoint-protocol-server-speaks)
13. [Limitations](#limitations)

## What you need

- The PostgreSQL store. Bindings, probes, attempts and semantic vectors are
  tables (migrations `0080_inference_stages.sql` and `0091_semantic_dimensions.sql`; the binding's placement
  requirement is migration `0081_inference_placement.sql`).
- An endpoint serving an embedding model at **64 through 4,096 dimensions**,
  a reranking model, or both. A semantic binding outside this range is refused.
- An `rw` token to apply the provider configuration and start the build job,
  and a management (`mgmt`) token to probe, bind, inspect, enroll and roll
  back inference. Set `RW` and `MGMT` to tokens for the same tenant.
- An acting user ID sent as `X-Munarium-Uid` with each request. Server requires
  it by default; replace `alice` in the examples with the caller's user ID.
- A builder process (`MUNARIUM_DATASTORE_BUILDER=enabled`) to run the queued
  semantic build.

## Turn the capability on

| Setting | Default | Meaning |
|---|---|---|
| `MUNARIUM_INFERENCE` | `disabled` | `enabled` allows embedding, reranking, and conformance probes. With `disabled`, probes are refused and enrolled stages report `disabled` (a refusal under `require`). Management status checks and rollback work in either setting. Any other value stops startup. |
| `MUNARIUM_INFERENCE_CONCURRENCY` | `8` | Outbound inference calls in flight per process (1 to 1,024). A call waits for a slot no longer than its own request deadline, then fails as `unavailable` with reason `queue_deadline`. |

Set the same values on every replica that serves enrolled collections and on
the builders.

## Apply and probe the endpoint configuration

Save the following provider configuration as `lens-provider.yaml`:

```yaml
apiVersion: munarium.ioka.io/v1
kind: ProviderConfig
metadata: {name: lens}
spec:
  provider: openai-compatible
  endpoint: https://lens.internal.example/v1   # /v1 is applied once
  credentialRef: {env: MUNARIUM_SECRET_LENS}   # optional bearer credential
  models:
    embed: [gte-modernbert-base-int8]
    rerank: [gte-reranker-modernbert-base-int8]
  inference:
    embedDimensions: 768       # required with models.embed
    maxBatch: 32               # inputs per embedding request
    maxRequestBytes: 65536     # serving refuses over limit, builds split between inputs, no truncation
    maxAttempts: 2             # physical attempts per call within one deadline (1-3)
    allowTestBackend: false    # true accepts "retrieval_model": false (test doubles only)
  budgets:
    dailyTotalTokens: 2000000  # required: the tenant budget that pays
    shadowDailyTokens: 100000  # optional: the shadow allocation inside that cap
```

Apply it with the `rw` token:

```console
curl -X POST -H "Authorization: Bearer $RW" -H "X-Munarium-Uid: alice" \
  -H "Content-Type: text/yaml" --data-binary @lens-provider.yaml \
  https://server.example/v1/providers
```

The kind requires an explicit HTTP(S) endpoint with no credentials, query or
fragment, and `budgets.dailyTotalTokens`: a configuration without the daily
cap is refused when applied, because every inference attempt reserves against
it. It serves embed and rerank models only, is never chosen by default
provider selection, and needs a credential only when the endpoint requires one.

An `openai-compatible` configuration is reachable **only through the governed
inference path** described in this guide: the probe, collection bindings,
semantic builds and enrolled reads, behind the deployment switch, the
placement check, a current probe and the daily cap. The generic provider
routes `POST /v1/providers/{name}/embed`, `POST /v1/providers/{name}/complete`
and `GET /v1/providers/{name}/health` (and their `ProviderService` RPCs)
refuse such a configuration with `inference-not-qualified` (409) before any
network call, whatever the switch, placement or budget. The paid `/healthai`
diagnostics never select it (it serves no completion tier).
`GET /v1/providers` and `GET /v1/providers/{name}/diagnostics` make no
provider call and list it as before. The probe and the inference stages also
refuse a stored configuration without a daily cap (one applied before the
rule): the probe with `inference-not-qualified`, the stages as `unconfigured`.

Probe it:

```console
curl -X POST -H "Authorization: Bearer $MGMT" -H "X-Munarium-Uid: alice" \
  https://server.example/v1/providers/lens/inference-probe
```

The probe checks discovery (`GET /v1/models` lists each configured model for
the right stage, at the declared dimension, and as a retrieval model unless
`allowTestBackend` is set), one embedding of two fixed synthetic passages, and
one rerank of three. It records the result with the endpoint fingerprint and
the hash of the configuration text, timed at the probe's start on the
database clock. **A probe is valid only for that text, and only when it
started after the text's latest change**: any change to the configuration is
drift, including a revert to an earlier text, and the stages report
`probe_failed` (`no_current_probe`) until a new probe passes. Re-applying
identical text is not a change. A failed probe changes nothing else.

### Lens gte configuration

For a CPU Lens endpoint, configure
`models.embed: [gte-modernbert-base-int8]` and
`inference.embedDimensions: 768`, with the gte reranker in `models.rerank`.
Use the names advertised by the endpoint. The binding can omit all instructions:

```json
{
  "expected_revision": 0,
  "provider_config": "lens",
  "embedding": {"model": "gte-modernbert-base-int8"},
  "rerank": {"model": "gte-reranker-modernbert-base-int8", "max_candidates": 20},
  "shadow": {"semantic_index": true, "rerank": true},
  "timeout_ms": 5000
}
```

These served names are for CPU INT8. For CUDA FP16 use the advertised
`gte-modernbert-base-f16` and `gte-reranker-modernbert-base-f16` names.
The endpoint's advertised model names must match the binding. The Qwen3
configuration and instructions below are an alternative for that model pair.

## Bind a collection

```console
curl -X PUT -H "Authorization: Bearer $MGMT" -H "X-Munarium-Uid: alice" \
  -H "Content-Type: application/json" \
  https://server.example/v1/collections/handbook/inference -d '{
    "expected_revision": 0,
    "provider_config": "lens",
    "embedding": {"model": "gte-modernbert-base-int8"},
    "rerank": {"model": "gte-reranker-modernbert-base-int8", "max_candidates": 20},
    "shadow": {"semantic_index": true, "rerank": true},
    "timeout_ms": 5000
  }'
```

- `expected_revision` is compare-and-set: 0 creates the binding, a stale
  value is `head-conflict`. Every change appends a history row.
- The configuration must set `dailyTotalTokens` (it cannot be applied
  without it); shadow switches need `shadowDailyTokens`.
- The embedding model, instructions, configuration name, endpoint
  fingerprint, dimension, L2 normalization and no-truncation rule together
  are the **semantic space**. Its digest (`sem-…`) is part of the semantic
  index's identity, so a change of any of them needs a new index.
- The rerank `instruction`, when set, is part of the **reranking stage
  identity**: the model name followed by `#instruct-` and a digest of the
  instruction (receipts and `stages[].identity` never carry its text).
  Without it the identity is the model name, as before. It does not affect
  the semantic space, so changing it needs no new index. See
  [Qwen3 instruction settings](#qwen3-instruction-settings).
- `policy` per stage is `require` when omitted. See [Outage policy](#outage-policy).
- `max_candidates` (2 to 100, default 20) bounds the reranked head;
  `max_document_bytes` (default 8,192) refuses, never truncates, a longer
  candidate.

A binding in state `bound` serves nothing: reads stay on the hash path.

### Qwen3 instruction settings

As an alternative, configure the Qwen3 embedding model at 1,024 dimensions
and the Qwen3 reranker. A binding can use the following model and instruction
fields instead of the gte example:

```json
{
  "embedding": {"model": "qwen3-embedding-0.6b-fp16-1024d",
                "query_instruction": "Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:"},
  "rerank": {"model": "qwen3-reranker-0.6b-fp16", "max_candidates": 20,
             "instruction": "Given a web search query, retrieve relevant passages that answer the query"}
}
```

An alternative model pair is Qwen3-Embedding-0.6B and Qwen3-Reranker-0.6B.
Under hub ADR 0029 (instruction-prefix ownership), Server owns retrieval
instructions and records them in the identity they affect; Lens, like any
endpoint, applies none. The settings take two forms:

| Setting | Form | What Server sends |
|---|---|---|
| `embedding.query_instruction` | The full literal prefix, labels and separators included. Server prepends it unchanged. | `{query_instruction}{query}` as each query `input` |
| `embedding.passage_instruction` | The full literal prefix. | `{passage_instruction}{passage}` as each passage `input` |
| `rerank.instruction` | The task text only. Server adds the labels. | `<Instruct>: {instruction}\n<Query>: {query}` as the rerank `query`; when unset, `{query}` unchanged |

Recommended values, with the model cards' example task:

| Setting | Value (JSON string) |
|---|---|
| `embedding.query_instruction` | `"Instruct: Given a web search query, retrieve relevant passages that answer the query\nQuery:"` |
| `embedding.passage_instruction` | Omit it: the card embeds documents without a prefix. |
| `rerank.instruction` | `"Given a web search query, retrieve relevant passages that answer the query"` |

- **No space after `Query:`.** The embedding card's query format is
  `Instruct: {task}\nQuery:{query}`. Because `query_instruction` is a literal
  prefix, end it with `Query:`, not `Query: `. A trailing space is a
  different prefix, so it defines a different semantic space and index, and
  it is not the card's input.
- **Server adds the rerank labels.** With `rerank.instruction` set, the
  query `orchid survey` is sent as
  `<Instruct>: Given a web search query, retrieve relevant passages that answer the query\n<Query>: orchid survey`.
  The endpoint's fixed template adds the system prompt, the role markers and
  `\n<Document>: ` before each document, so the scored prompt equals the
  Qwen3-Reranker card's byte for byte. The instruction is 1 to 1,024
  characters with no control characters, so it cannot add a label line of
  its own.
- **Unset is unchanged.** A binding without `rerank.instruction` sends the
  query exactly as before and keeps the model name as its identity. Existing
  bindings and semantic indexes keep their identities.
- **Replace the example task** with one that describes the collection's
  retrieval task once you have evidence that it helps; the cards recommend
  task-specific instructions written in English. Changing either instruction
  is a rebind (a new binding revision). An embedding instruction change also
  needs a rollback first and a new semantic index. A rerank instruction change
  takes effect on the next read and changes the reranking identity.

## Build the semantic index

The build is always a queued job:

```console
curl -X POST -H "Authorization: Bearer $RW" -H "x-munarium-uid: alice" \
  -H "Content-Type: application/json" https://server.example/v1/index-build-jobs \
  -d '{"kind": "semantic", "collection_id": "col-…"}'
```

The builder chunks the collection's complete source inventory into a **new
index version beside the active one**. It examines up to `maxBatch` pending
chunks at a time. Within each request it sends identical passage inputs,
including the binding's prefix, once and writes the validated vector to every
matching chunk. That mapping lives only for one request in one collection build.

Requests run serially. `maxRequestBytes` caps the full JSON body, including
the model name, prefix, and escaping. The same `ProviderConfig` limit applies
to serving query embedding and reranking, which refuse oversized requests.
Semantic builds split between whole inputs. Server never truncates an input to
fit the limit. An input that exceeds the limit on its own stops the build before
dispatch. Lowering the limit makes build requests smaller and can cause serving
refusals for long queries or large rerank candidate sets. The byte limit bounds
the reservation estimate at `ceil(maxRequestBytes / 4) + 32` tokens per attempt.
Actual token use depends on the endpoint.

Each physical attempt reserves budget for the inputs sent on that request and
is attributed to the initiating caller (`alice`) and the job id. Each batch of
vectors is written under the job's fence. A successful call after cancellation
can consume budget, but its vectors cannot be written under the cancelled claim.
A re-enqueued job resumes from the missing chunks. The job leaves activation to
enrollment, which requires complete coverage. Its result names the index and
coverage.

```json
{"index_version_id": "idx-…", "semantic_identity": "sem-…", "chunks": 812, "vectors": 812, "complete": true}
```

Hash-only collections and the hash index keep their v1.4 ids: the semantic
identity is appended only to the new index's identity.

A very large collection can keep the passages and vectors of its semantic index
only in the object store. The job then also builds the parts of the index and
reuses those of the semantic index before it. See
[Passages only in the parts of an index](datastore.md#passages-only-in-the-parts-of-an-index).

## Compare in shadow

With `shadow.semantic_index`, every served read of a bound collection also
searches the built semantic index in a background task and records the top-k
overlap and top-1 agreement. With `shadow.rerank`, it reranks the served head
and records how many positions moved. Records hold a query fingerprint and
chunk identities, never text (`inference_shadow_comparisons`). Shadow work
can never change a response, runs only against a ready, probed endpoint, and
is metered from the shadow allocation.

## Enroll and verify

```console
curl -X POST -H "Authorization: Bearer $MGMT" -H "X-Munarium-Uid: alice" \
  -H "Content-Type: application/json" \
  https://server.example/v1/collections/handbook/inference/enroll -d '{"expected_revision": 2}'
```

A collection served from sealed index files needs the semantic index promoted
first. [Search Servers](../ops/search-servers.md#new-versions-of-an-index)
describes the calls.

Enrollment refuses (`inference-not-qualified`, 409) unless: inference is
enabled, the configuration has a current passing probe, the semantic index
matches the binding's current space and every chunk has a vector, and the
active index is a hash index to roll back to. It then records that index as
the **prior approved index**, activates the semantic index by pointer swap
and serves both stages.

Verify with `GET /v1/collections/{id}/inference` (binding, stage readiness
without calling the endpoint, coverage, active and prior index, today's
usage by purpose) and with a search. An enrolled collection's search
response always carries `execution.stages`, one receipt per configured stage:

```json
{"stage": "embedding", "policy": "require", "policy_revision": 3, "applied": true,
 "state": "ready", "reason": null, "fallback": null, "identity": "sem-…", "scored": null}
```

`envelope.index_version` names the semantic index. For the 768-dimensional gte
binding, `envelope.provider_fingerprint` is `endpoint/sem-…/768`; for the
1,024-dimensional Qwen alternative, it ends in `/1024`. Reranking reorders
the head only and keeps every hit, score and citation identity. On a
single-collection read (`POST /v1/search`, v1.2 search and answers) it
reorders the collection's fused head.

### Multi-collection reads

Session turns and `POST /v1.2/query` merge several collections' results
before anything is reranked. Server then reranks in **groups** (design 8.6):

- **Grouping.** Enrolled members whose reranking stages share the reranking
  identity (model and instruction), the bound configuration (its name and
  text, which carry the budgets), the binding's placement requirement, the
  outage policy, `max_candidates` and `max_document_bytes` form one group.
  A member whose stage cannot reach its endpoint (for example a placement
  refusal) is a group of its own.
- **Positions only.** Each group's first `max_candidates` merged candidates
  are scored by one call and reordered only within the positions that group
  held in the merged result. Given `A1, B1, A2, C1`, a reranker preferring
  `A2` gives `A2, B1, A1, C1`, whatever B's reranker says. Unenrolled
  members keep their positions, and scores from different groups are never
  compared. The reply rules are the single-read rules: order only, every
  index exactly once, ties in merged order, no truncation, returned text
  ignored.
- **Outage (I1), per group.** Under `prefer` a failed group keeps its merged
  order with `fallback: fused_order`, and the other groups still rerank.
  Under `require` the read is refused with `inference-stage-unavailable`.
  In a turn with an explicit `collection_availability` policy the refusing
  group's members are reported unavailable (`inference_unavailable`) and
  contribute nothing instead, and `require` refuses the turn as for any
  unavailable member.
- **One query embedding per compatible group.** Before the fan-out, members
  whose embedding stages share the configuration, the placement requirement,
  the semantic space (`sem-…`: endpoint fingerprint, model, dimension,
  instructions, normalization) and the exact query inputs are embedded by one
  call. Members with a different binding or space get their own call. Each
  member still reads its own index, and a member whose active index changed
  since preparation embeds on its own.
- **Disclosure.** When a searched member is enrolled, the turn response
  (REST, SSE `done` and the native bridge) and the `/v1.2/query` response
  carry `execution: {"version": 1, "stages": [...]}`, one receipt per enrolled
  member and configured stage, each with a `collection` member (the
  collection name in a turn, its id in `/v1.2/query`). A rerank receipt's
  `scored` counts that member's candidates in the group's scored head. A
  read in which no member is enrolled carries no `execution` and is
  byte-identical to the v1.4 read. Typed gRPC `TurnResponse` gains no field
  (REST-first, like the single-read receipts).
- **Shadow.** A member with `shadow.rerank` and no serving reranker is
  grouped the same way after the merged order is fixed, and each member
  records how its group's head would have moved.

Indexes are read in their own space: pinning a historical hash index uses the
hash embedder with no endpoint call.

## Outage policy

| Policy | Embedding unavailable | Reranking unavailable |
|---|---|---|
| `require` (default) | 503 `inference-stage-unavailable` | 503 `inference-stage-unavailable` |
| `prefer` (explicit) | lexical-only search of the same index, disclosed as `fallback: lexical_only`; the vector leg is absent | the original fused order, disclosed as `fallback: fused_order` |

"Unavailable" includes a transport failure, an endpoint refusal, an invalid
reply (wrong count, duplicate or out-of-range index, wrong dimension,
non-finite value, model mismatch), an expired deadline, an exhausted budget,
a missing or stale probe, and the deployment switch being off. A failed stage
is never marked applied. Every refusal and fallback is recorded in
`inference_stage_events` with the stage, state, reason and policy revision.
Authorization, compartments and evidence checks are unchanged on every path.
In a session turn with an explicit `collection_availability` policy, a
refusing collection is reported unavailable (`inference_unavailable`) and
contributes nothing.

To change the policy, bind again with the current revision and the same
stages. Changing the configuration, the embedding space or which stages are
configured requires a rollback first.

## Shared and dedicated placement

**ClearView SC2 (hub ADR 0024, accepted).** A configuration can
declare where its endpoint's pool runs work and for whom, and a binding can
require a placement. Server checks both before it sends any content: on
serving, shadow, build and every retry, because each of them obtains its
client through the same check. With neither a declaration nor a requirement,
nothing is checked, exactly as before.

Declare the pool in the configuration's `inference` block. This example uses
the 1,024-dimensional Qwen alternative:

```yaml
  inference:
    embedDimensions: 1024
    placement:
      mode: shared                   # or dedicated
      tenants: [tenant-a, tenant-b]  # shared only: every covered tenant, this one included
      processing:                    # the pool's processing rules
        location: eu-west
        retention: none
```

- `dedicated` is a pool approved for this tenant alone. It lists no tenants;
  `processing` is optional.
- `shared` must list every tenant whose work the pool may receive and must
  declare at least one processing rule. Up to 256 tenants and 16 rules.
  Rule names are 1-64 lowercase letters, digits, `_`, `-` or `.`; values
  are 1-200 characters, compared exactly.
- A shared pool that does not list the configuring tenant receives nothing
  from it: the probe and the bind are refused (`inference-not-qualified`,
  409), and the stages of an existing binding report `unconfigured` with
  reason `placement_tenant_not_covered`. Sharing is never implied by
  omission, and this rule applies even to a binding without a requirement.

Require a placement on the binding with `placement`:

```json
"placement": {"isolation": "dedicated", "processing": {"location": "eu-west"}}
```

| Rule | Refusal reason |
|---|---|
| The configuration is shared and does not list the tenant | `placement_tenant_not_covered` |
| The binding has a requirement and the configuration declares no placement | `placement_undeclared` |
| `isolation: dedicated` and the configuration is `shared` | `placement_dedicated_required` |
| A required processing rule is not declared with the same value | `placement_processing_incompatible` |

`isolation: shared` accepts a dedicated or a shared pool. A refused bind is a
409 `inference-not-qualified` whose detail names the reason. Once bound, a
later change of the configuration that breaks the requirement turns every
stage `unconfigured` with the same reason, before any client is used: under
`require` the read is refused (503 `inference-stage-unavailable`), and under
`prefer` it takes the collection's disclosed fallback (`lexical_only`,
`fused_order`), which sends nothing.

**What a bind records.** An explicit `placement` is validated and stored. When
the request omits it, an existing binding keeps its current requirement, so a
rebind never loosens placement. A first binding to a configuration that
declares a placement records that declaration (mode and processing rules) as
its requirement. A first binding to an undeclared configuration, and an
existing Phase 6 binding rebound without `placement`, record none. The
requirement appears as `placement` in the binding response and history only
when it is set, so Phase 6 bindings keep their response shape.

**Loss of dedicated capacity.** Server never chooses another endpoint: a
binding names one configuration, and its stage policy decides what happens
when that endpoint is unavailable. If an operator repoints a configuration
whose bindings recorded `dedicated` at a shared pool, even one that covers
the tenant and passes its probe, those stages refuse with
`placement_dedicated_required` and the shared pool receives no content. Using
the shared pool requires an explicit rebind with
`"placement": {"isolation": "shared"}`, which the binding history records.

**What Server cannot check.** Server compares declarations; it cannot see
which workers stand behind an endpoint URL. A load balancer that sends a
dedicated configuration's traffic to shared workers defeats the check, so
give each pool its own endpoint and disable gateway fallbacks between pools.
Each tenant's configuration is checked on its own: Server does not compare
the tenant lists that different tenants declare for one pool, so every
participating tenant must list the same set. Lens result caches remain the
Lens deployment's responsibility under SC2. The representation is release
ready but is not yet exported through the contract process.

## Roll back

```console
curl -X POST -H "Authorization: Bearer $MGMT" -H "X-Munarium-Uid: alice" \
  -H "Content-Type: application/json" \
  https://server.example/v1/collections/handbook/inference/rollback -d '{"expected_revision": 3}'
```

Rollback reactivates the prior approved index and sets the binding to
`rolled_back`. It calls no endpoint, so it works with the endpoint down or
inference disabled, and it is a control operation that can use the
[control reserve](../ops/admission.md). The restored hash index serves without
inference. PostgreSQL reads pinned to a hash version and reads of the active
hash index restored by rollback both use exact distance ordering with chunk ID
as the tie-break, so a newer version in the collection cannot change their
candidate sets. The semantic index and the prior index are kept by index retirement while the
binding names them; enroll again (after a new probe if the configuration
changed) to return to the semantic index.

## Statement support on a completing turn

[Statement support](statement-support.md) uses the enrolled serving reranker
after generation. Its calls count against the same budget. Configure the two
limits for the exact reranking identity before enabling strict refusal.

## Budgets, attribution and shadow allocation

- **Payer.** The bound configuration's `dailyTotalTokens`, in the
  collection's own tenant, pays for every embedding and rerank call.
- **Reservation before dispatch.** Each physical attempt reserves its
  estimate (`ceil(serialized request bytes / 4) + 32`) first. A denied reservation
  sends nothing. Usage the endpoint reports settles the attempt; missing usage
  is charged at the estimate and counted as `missing_usage`. A request that
  never left Server (credential unavailable, request over `maxRequestBytes`,
  deadline already passed) is released.
- **Attribution.** Every attempt row (`inference_attempts`) names the
  purpose (`serving`, `shadow`, `build`, `probe`), the initiating caller (the
  request uid, or the caller who enqueued the build job), the collection, the
  job and the reservation.
- **Shared calls.** A multi-collection read's group embedding or group
  rerank is one physical call: it reserves once against the group's shared
  configuration and its attempt row lists every collection it served in
  `collection_ids`. Groups never span configurations, so a call is always
  charged to the budget that every member it served is bound to.
- **Shadow allocation.** `shadowDailyTokens` is carved out of
  `dailyTotalTokens`: shadow attempts reserve only from it (ledger scope
  `shadow`) and serving, build and probe attempts only from the remainder
  (scope `all`). Shadow can never consume serving capacity, and the two
  together never exceed the cap. Without the allocation no shadow work is
  authorized. Failed and discarded shadow attempts are metered like
  successful ones.
- **Deadline.** One deadline (`timeout_ms`) covers queueing for an outbound
  slot, every attempt and delivery, across both stages of a read.
  [Search statements](#search-statements-and-the-deadline) get what is left of it
  as their limit.

### Search statements and the deadline

A search statement in PostgreSQL gets the time that its request has left as its
`statement_timeout`, for its own transaction only. A lower `statement_timeout` of
the database or of Server's login stays in force, and nothing stays set on the
connection, also behind a transaction pooler. Server sends no search statement
when it finds no time left. When Server refuses a statement for that, or takes
its cancellation for the deadline, the search answers 503
`inference-stage-unavailable` with `stage=search state=unavailable
reason=deadline`, never a partial or empty result, also under `prefer`.

An MCP tool call that reaches its own deadline first ends as MCP ends any call
at that point, with an unknown outcome and the problem `storage-error`.

A question over several collections fails as a whole with the 503 refusal, with
one exception. A turn with an explicit `collection_availability` policy treats a
collection that ran into the `timeout_ms` of its own binding as it treats a
failed inference stage: the collection is `unavailable` in the coverage, with the
reason `binding_timeout`, and contributes none of its candidates. This is the
case when a search statement of the collection was ended at that time, or when
Server sent none because the time was used up, for example by waiting for a
database connection. The turn then follows the policy as for any unavailable
member: under `report` it can answer from the other collections, unless none
completed or a required research-profile layer misses the member; under
`require` it is refused with 424 `required-evidence-unavailable`. The exception
applies only while the caller has time left: once the deadline of an MCP call or
a gRPC caller is over, the collection is not reported as a gap and the question
fails.

The deadlines are:

- `timeout_ms` of the collection's binding, from the start of its read;
- `MUNARIUM_MCP_CALL_DEADLINE_SECS`, for the searches of an MCP tool call;
- the deadline of a gRPC caller (`grpc-timeout`).

The shortest one applies. There is one exception: when the embedder fails under
`prefer`, the words-only search may run for `timeout_ms` once more, because the
endpoint may have used the whole deadline. A REST search or question over a
collection without a binding has no deadline, and its statements have no limit
from Server.

A caller who goes away does not end a statement. The statement ends when it is
done or at its limit, whichever is first; that is the bound. PostgreSQL counts
the limit from the start of each exchange, not from the start of the request, so
a statement can end after the deadline:

- by the time from working the limit out to PostgreSQL starting to count it.
  Server works it out again before it sends the statement when it is more than
  5 ms old; setting it, scheduling and the network add their own time;
- for a statement that its connection does not hold prepared, by the time that
  PostgreSQL takes to parse it, which the driver asks for in an exchange of its
  own before it runs the statement. That is a statement's first use on a
  connection, and without a transaction pooler each use of the search statements
  that Server sends without a name, so that PostgreSQL plans them for their
  collection. This is a round trip. It is more when the parse waits for a lock
  on a table; then the statement can run for up to the time that was left, once
  to be parsed and once more to run.

A standby is asked only when the request has at least 450 ms left, which is
longer than all of its statements can run. A statement that the database's or the
login's own `statement_timeout` cancels is reported as a fault of the database,
unless the deadline has passed when Server reads the answer.

An index that an older release built can lack the counts of its frequent words or
its number forms. The first search that needs them counts them. When that search
has a deadline, the count runs as a task of its own without a limit, one for each
index version in a process, so that it can finish; the search waits for it only
until its deadline. Statements that run before a collection's plan is read, such
as authorization and the expansion of the query, get no limit from a binding.

## The endpoint protocol Server speaks

Server matches the Munarium Lens LENS-1 profile.

| Route | Server sends | Server requires |
|---|---|---|
| `GET {base}/v1/models` | nothing | `data[].id`; when present, `stage`, `retrieval_model` and `dimensions` must agree with the configuration |
| `POST {base}/v1/embeddings` | `{"model", "input": [strings]}` only | `data[]` with every input `index` exactly once and a finite `embedding` at the declared dimension; `model`, when present, equals the request |
| `POST {base}/v1/rerank` | `{"model", "query", "documents": [strings]}` only | `results[]` with every document `index` exactly once and a finite `relevance_score`; Server sorts by descending score, keeps input order on ties (including `-0.0` and `0.0`) and ignores any returned text |

- **Base URL.** A configured path ending in `/v1` is used as is; otherwise
  `/v1` is appended once. A private prefix (`https://gateway/lens`) is kept.
- **Instructions.** Server applies query and passage instructions as text
  prefixes and the rerank instruction as the query's `<Instruct>:` and
  `<Query>:` lines; the endpoint applies none (hub ADR 0029). See
  [Qwen3 instruction settings](#qwen3-instruction-settings).
- **Usage.** `usage.prompt_tokens`, else `usage.total_tokens`.
- **Authentication.** Optional `Authorization: Bearer`; redirects are not
  followed.
- **Deadline header.** Server sends the remaining milliseconds in
  `x-munarium-deadline-ms`. The header is optional for callers. Lens ignores
  it. Server enforces the same deadline across queueing, requests and retries.
- **Refusals.** Server reads a fixed set of JSON codes regardless of the
  response content type. It never logs, relays or stores the body. A Lens
  `service_auth_required` refusal keeps that reason. Other 401 and 403
  inference replies use `unauthorized`. Neither is retried. Server knows the
  requested stage and ignores the response's `stage` member.
- **Other endpoints.** Server also recognizes five codes Lens does not send.
  `unknown_model` and `unknown_profile` map to `unknown_model`,
  `unauthorized` and `forbidden` to `unauthorized`, and `deadline_exceeded`
  to `endpoint_deadline`. For unknown codes the HTTP status decides.
- **Retries.** Server stops on `inference_unavailable`, including when the
  endpoint runs several workers. Wait for readiness to change. Transport
  failures, `backend_not_ready`, `overloaded` and otherwise unclassified
  429, 502 and 503 replies can be retried. Each retry needs a new reservation,
  time left before the original deadline and an attempt left in `maxAttempts`.
- **Overload.** Lens sends `Retry-After: 1`. Server accepts a delay in whole
  seconds or an HTTP date. A missing header, zero or a past date allows an
  immediate retry. A repeated or unreadable header, or a wait that would
  reach or exceed the deadline, ends the call with `overloaded`.
- **Empty query.** Reranking is skipped (`not_applicable`, `empty_query`)
  because the endpoint refuses an empty query.

Server's tests replay a copy of the
[candidate Lens wire fixtures](../../../lens/fixtures/wire-v1/README.md) for the
routes Server calls: replies, refusals, and replies that Server must reject. A
list in Server's tests names every case the copy must hold.

## Limitations

[Document filters](../api/rest.md#document-filters) apply to both candidate
queries on an enrolled index. Only matching passages reach the reranker.
A filtered read skips the shadow comparison because the shadow index can
hold a different set of source versions.

- Semantic dimensions range from 64 through 4,096. In PostgreSQL the vector leg
  performs an exact scan of one index version; cost grows with dimension and
  chunk count.
- In `datastore` retrieval mode, collections that the rollout selector leaves on
  PostgreSQL are searched there. To serve a semantic index from the datastore,
  finish its vectors, run a rebuild job for its index version, promote the
  artifact and then route the collection. The artifact holds the learned
  vectors, and above `MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD` chunks it gets
  an approximate index. An artifact that an earlier release built has no learned
  vectors. Until it is rebuilt and promoted, a semantic read reports
  `unconfigured` (`engine_unsupported`), and the index cannot be activated.
- After you remove the semantic binding of a collection that the datastore
  serves, activate its hash index. An artifact with learned vectors refuses a
  hash query vector.
- A turn with collection selection searches its probe and its deep search
  with different query formulations, so each phase has its own query
  embedding. The receipt disclosed for a member is the one of the result
  that was merged.
- `POST /v1.2/query` has no availability policy: a refusing `require` group
  refuses the query.
- Server cannot verify model weights behind an endpoint. Give each model
  revision and precision a distinct served name; a change of name is a change
  of identity Server can see.
- The wire shapes of the stage receipt, the binding API (including
  `placement`), the configuration's `inference.placement` and the two problem
  types are release ready but not yet exported through the contract process.
- Placement is checked against declarations. Qualification against real
  shared and dedicated Lens pools (SC2-T1 to SC2-T3) needs a cluster; see the
  [cluster qualification plan](../design/cluster-qualification-plan.md#plan-sc2).
## Live status and reporting

With a management credential, call
`GET /v1/providers/{name}/inference-status` to check the tenant's
endpoint. Server calls `/readyz` and `/v1/models` with the stored
configuration's credential, shared outbound trust settings and a three-second
deadline per call, including a two-second connection timeout. The response
shows the configured scheme, whether inference is enabled on this replica,
readiness and model discovery, and differences for each configured model.
The check runs even on a replica with inference disabled. It makes no
embedding or reranking calls and records no attempt or budget usage.

A 200 readiness report needs `"status":"ready"` and a nonempty `stages`
array. The version is optional. Other well-formed reports give `not_ready`
with reason `not_ready`. A 503 with `backend_not_ready` gives `not_ready` with
that specific reason. An empty 200 means the endpoint answered but readiness
is `unverified` (`readiness_not_reported`). A malformed report, including
plain text `ok`, gives `error` (`invalid_reply`). A 404 means readiness is
`not_offered`. None of these states prevents a separate discovery result.

`GET /v1/reports/inference` groups recorded attempts and fallbacks by
endpoint configuration for the calling tenant. Use RFC 3339 `from`
(inclusive) and `to` (exclusive) to select a window. The default is the
24 hours ending now. Fallbacks follow the binding revision in effect when
they occurred. Latency measures the provider call for each attempt and is
recorded from 1.6.0. Percentiles use measured attempts only. With zero
samples, both percentiles are null.

For protocol qualification, start Lens with both reference stages over HTTPS.
Set `MUNARIUM_TEST_LENS_URL` to its address, `MUNARIUM_TEST_LENS_CA_FILE`
to its CA bundle and, if the listener requires a bearer,
`MUNARIUM_TEST_LENS_BEARER_FILE` to a file containing the test credential.
From `server/`, run
`cargo test -p munarium-server black_box_lens_reference_status -- --ignored`.

### Inference in the operator console

Open **Inference → Endpoints** to see the tenant's OpenAI-compatible
configurations, credential state, most recent conformance probe, enrolled
collection counts, and attempts and failures over 24 hours. The list shows
readiness when this replica has checked that configuration in the past 30
seconds. The list and endpoint detail flag plain HTTP configurations.

Open an endpoint to inspect its stored settings, probe, latency report,
recent attempts, and bindings. Credential references and values are omitted.
A `mgmt` operator runs a fresh live check on page load, even when this
replica's inference is disabled. The check calls `/readyz` and `/v1/models`
with the endpoint credential. A `view` operator sees the stored data and
the message “Live check needs the mgmt role.” The page makes no outbound
request for that operator.

An endpoint may omit `/readyz` and still list its served models. When TLS
verification fails, the detail page shows the endpoint as unreachable and
names the certificate problem. Readiness describes the worker that answered.

Use **Check now** to repeat the free live check and record the action in
the console log. **Review conformance probe** shows the target configuration
before you confirm a probe that can spend tenant budget. The equivalent
commands are `mmctl inference status <endpoint>` and
`mmctl inference probe <endpoint>`.

**Inference → Bindings** lists collections, their endpoint and models,
the declared embedding dimension, state, revision, and latest history
entry. Follow the collection link for its collection-specific details.
