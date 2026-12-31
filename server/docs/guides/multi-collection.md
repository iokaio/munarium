# Read an answer across collections

A completing runbook turn can show the documents behind each statement and
put two conflicting quotations side by side. The model proposes differences.
Server verifies the origin of both quotations. **An empty list never
establishes agreement.** A model can miss disagreements or interpret compatible
statements as conflicting. Accuracy with a real model has not been measured.

## Enable the report

Set `spec.completion.multiCollection` on a new runbook version. Keep your
existing collections, models and steps. For example, under `spec` use

```yaml
completion:
  multiCollection: true
  promptTemplate: |
    Answer the question using the supplied documents.
    {context}
    Question: {query}
```

Start a new session on that version and send a turn with `complete: true`.
The option defaults to false. Omitting it or setting it to false leaves the
prompt and response unchanged. Retrieval-only turns have no completion report.
The option has no effect on stateless `POST /v1.2/query`.

## Read the result

REST, the final SSE `done` event and MCP runbook `ask` return
`completion.multi_collection`. The gRPC field is `TurnCompletion.multi_collection`.
Use the same turn's `completion.text`, `hits` and `envelopes` to display the evidence.

- Each entry in `statements` identifies a half-open UTF-8 byte range
  `[start, end)` in the final answer, using the
  [statement boundaries](statement-support.md#read-the-receipt) even when
  scoring is off. Each verified citation gives its `collection`, `chunk_id`
  and `index_version`. A statement with no verified citations has
  `uncited: true` and an empty list. A citation identifies a passage.
  It cannot establish the truth of the statement.
- `compared` lists collections whose pinned document hits reached the model.
  A searched collection with no served hit appears only in
  `collections_searched`. `not_searched` lists visible collections outside
  the search, including ones omitted by routing or unavailable during the read.
  Hidden collections contribute no name, count or outcome.
- `partial` is true when a visible collection went unsearched or the
  [availability report](../api/rest.md) is incomplete. With
  `collection_availability: require`, an unavailable required member still
  refuses the turn. `exhaustive` is always false, even for a complete read.
- Each item in `conflicts` has a `left` and a `right` side. Both give
  a collection, chunk ID, index version and exact `quote`. Use both sources
  when presenting a conflict. Server selects no winner.

## What qualifies

Server asks the completion model for a JSON object with an `answer` string
and a `conflicts` array. Each side names a served `citation_id` and copies a
`quote`. A plain narrative still gets statement attribution. Server checks
only the final attempt after retries. No extra search or model call is needed.

With a [declared model window](../tokenbudgets.md#model-context-windows),
Server includes the comparison instructions when fitting the prompt.
A retrieved passage omitted from the prompt cannot support a statement,
a citation or either side of a conflict. Read `completion.model_context`
to see how many passages reached the model.

Bracketed citation IDs and unambiguous source paths can identify statements.
A conflict requires the full document citation ID on each side. Server checks
each quotation as an exact, nonblank substring of that hit at the served pin.
It never substitutes a matching quotation from another document or index.
Same-collection pairs and identical quotations after whitespace
normalization are omitted. The `unverified` count includes proposals with a
missing or unverifiable side. Names outside the visible set are ignored before
counting. The [support scorer](statement-support.md) does not decide whether
statements conflict. A strict support refusal withholds the report as well.

The [limits table](../api/rest.md) bounds the reply at 262,144 bytes, the
first 32 visible proposals examined and each quotation at 2,048 bytes.
An oversized reply fails the completion. An oversized quotation makes that
proposal unverified. Later proposals are omitted.

## Read a stored turn

The session transcript preserves the report in the completion JSON. It never
recomputes a comparison against today's index. Capability holders must still
have access to the session, runbook and every named collection. Losing access
refuses the entire read or close with `session access required`. Restoring
access returns the original report. Source retention still applies. A new
turn can use the collections that remain visible.

See the [fictional cases](../../../docs/benchmark/README.md#multi-collection-answers)
for the evidence and expected outcomes.
