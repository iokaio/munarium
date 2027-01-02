# Check each answer sentence against its citations

A completing session turn can compare each statement with the document passages
it cites. This measures relevance. A passage that discusses the right topic can
still contradict a number, date or conclusion. The check is off by default.

> **Warning.** With the local reranker, 9 of 20 unsupported statements were called supported.
> Do not use the result to release an answer or to skip a review.
> See [what was measured](#what-was-measured).

A session turn has no citation limit of its own. The existing check uses
the document passages in the prompt. A retrieved passage left out to fit
the [model window](../tokenbudgets.md#model-context-windows) cannot support
a statement. `answer.citations` applies only to stateless checked answers.

## Configure a runbook version

Set `spec.completion.statementSupport` on a new runbook version. For example,
keep your existing model and collections and use this completion block.

```yaml
completion:
  promptTemplate: |
    Answer from the documents. Cite each sentence with [collection/chunk_id]
    using the supplied citation_id values.
    {context}
    Question: {query}
  verification: { quotes: true, citations: true, maxRetries: 1 }
  statementSupport: disclose
```

| Mode | What the caller gets |
| --- | --- |
| `off` or omitted | Original response. No support calls, receipt or change to the prompt. |
| `disclose` | Unchanged final answer plus `completion.statement_support`. |
| `refuse` | Answer and receipt only if every statement is `supported`. Any `weak`, `unsupported` or `not_checked` result gives `statement-support-refused` (HTTP 424, gRPC `FAILED_PRECONDITION`). |

`supported` is a score of the configured model. It is not a check that the
passage says the same. `refuse` therefore holds back answers with a low score.
An answer that passes it can still be wrong.

A different mode fails runbook parsing. Use `complete: true`. Retrieval-only
turns, stateless collection questions and `/v1.2/answers` have no support stage.
MCP `ask` with `runbook` follows the session rules. A turn uses its pinned
runbook version even if a newer one is published.

## Set the two limits

[Enroll a reranker](inference-endpoints.md#enroll-and-verify) for each collection.
Use a distinct served name for each model revision and precision. Copy its
reranking stage identity, including the instruction digest when present, into
`MUNARIUM_STATEMENT_SUPPORT_LIMITS`. Set the same value on each replica and
restart. Here is a fictional example for a fixed scorer.

```json
{"model_revision":"fixed-v1","weak":0.2,"supported":0.8}
```

There are no default scores. One configuration covers one exact identity.
The two numbers must be finite and `weak` must be smaller than `supported`.
Malformed settings stop startup. Omission disables scoring while preserving the
requested disclosure or refusal. A server cannot detect model replacement
behind an unchanged served name. Change the name when replacing a model.

After the last corrective completion, Server resolves bracketed
`[collection/chunk_id]` labels and unambiguous bracketed source paths against
whole document envelopes included in the prompt. It ignores ordinary brackets
such as `[sic]`. An unresolved slash label, an ambiguous path or a sealed row
without a document passage cannot earn support. No further retrieval runs.
Server rechecks collection identity, current access and source retention before
dispatch. A missing citation is `unsupported` with reason `uncited`. A bare
citation without an alphanumeric claim is `unsupported` with `no_claim`.

For each sentence, the enrolled serving reranker receives the sentence with
the citations removed and only its own whole passages. Repeated references to
the same passage count once. Batches respect collection boundaries and the
candidate cap. Each physical attempt uses the existing placement, readiness,
permit, retry and tenant budget checks. Time runs from the start of the support
stage against the shortest applicable collection timeout. The best score across
all cited passages determines the result only when every passage was scored.
Scores at or above the upper minimum are `supported`, scores at or above only
the lower minimum are `weak`, and lower scores are `unsupported`.

| `not_checked` reason | What happened |
| --- | --- |
| `passage_not_readable` | A label did not resolve uniquely to a served document or the passage could no longer be used. |
| `not_enrolled` | No usable enrolled serving reranker, including disabled inference or a missing readiness check. |
| `missing_limits` | The operator supplied no limits. |
| `model_revision` | The selected identity differs from the configured identity or the endpoint reports another model. |
| `passage_too_long` | A document or the request exceeded an input limit. Server does not shorten it. |
| `budget_exhausted` | The tenant budget refused the attempt. |
| `timeout` | The deadline expired, including time waiting for a permit. |
| `unreachable` | The endpoint or a dependency was unavailable after applicable retries. |
| `invalid_response` | The reply failed validation. |

## What was measured

On 2 January 2027 the reranker that Lens ships for processors,
`gte-reranker-modernbert-base-int8` (upstream revision
`f7481e6055501a30fb19d090657df9ec1f79ab2c`), scored the
[31 fictional pairs](../../../docs/benchmark/README.md#statement-support) once.
It missed the threshold that was set before the run.

| | Result | Needed |
| --- | --- | --- |
| Unsupported statements called `supported` | 9 of 20 | at most 1 |
| Supported statements called `supported` or `weak` | 5 of 5 | at least 4 |

Six other pairs chose the limits by a rule that was also set before the run.
It takes the highest score of an unsupported and the lowest score of a supported
statement among the six. If the second is higher, `weak` lies one third and
`supported` two thirds of the way between them. If not, as here, `weak` is the
second score and `supported` the next number above the first.

Among the 25 measured pairs, five unsupported statements scored above the
lowest supported one. We assume, without having measured it, that a reranker
scores whether two texts are about the same thing and not whether one supports
the other. The set is small and fictional. It shows a gross failure and gives no
error rate for your documents. Another reranker needs its own measurement with
pairs that were not used before.

## Read the receipt

`completion.statement_support` holds `mode`, `refused`, counts named `supported`,
`weak`, `unsupported`, `not_checked` and `not_statement`, and ordered `results`.
Use `completion.statement_support.unsupported` to count unsupported sentences.
Each row has `start`, `end`, `result`, `passages` and, when applicable, `reason`,
`model_revision` and `limits`. Slice the original answer's UTF-8 bytes from
`start` inclusive to `end` exclusive. The ranges include whitespace, cover the
answer in order and contain no copy of the text.

The splitter follows these rules. They are deterministic conventions for
model output and can misread punctuation in other formats.

- Each line starts a new span. Blank lines join the preceding span when possible.
  A Markdown heading with leading hashes followed by whitespace and a table
  separator line are `not_statement`. In a pipe-led table, each cell is separate.
  Outside such tables a pipe is ordinary text.
- Periods, exclamation marks, question marks and `。！？` end a sentence even
  without a following space. Keep closing punctuation, adjacent bracket labels
  and trailing whitespace with the preceding sentence. A question is
  `not_statement`. Bracket contents do not split a sentence.
- Preserve decimal points between digits and a numbered-list marker at the
  start of a line followed by whitespace. The fixed abbreviation list is `Dr.`, `Mr.`, `Mrs.`,
  `Ms.`, `Prof.`, `etc.`, `e.g.`, `i.e.`, `vs.`, `U.S.`, `U.K.`, `Fig.` and `No.` before a number.

The receipt lives in the turn's existing completion JSON and follows its
retention. A capability reading a transcript with support receipts must still
permit the runbook and cover the session's clearance and compartments. The same
check applies before starting a completion with support enabled.
A stored [multi-collection report](multi-collection.md) also requires current
access to every named collection. A missing or inaccessible collection
refuses the whole transcript read or close before any close is written.
Restoring access returns the original report. Static control and management
credentials retain their existing access.


A refusal persists the receipt
with empty answer text and without verification excerpts. Its problem detail
contains counts and fixed reason codes. Streaming sends only progress metadata
before the final `done` or `error` event. Read the session before retrying a
refused turn because the turn and its spend are recorded.

See the [frozen fictional cases](../../../docs/benchmark/README.md#statement-support)
for the offline scoring command and its limits.
