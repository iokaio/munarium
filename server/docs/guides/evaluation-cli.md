# Evaluate a collection with mmctl

To run the same question file on Server and read the result in a browser, see
[evaluations in the console](console-evaluations.md). Server then stores the
expected answers. With `mmctl` they stay on your computer.

Use a PostgreSQL Server, an approved index, a completing runbook at a named
version and a fixed local responder for this example. Memory mode cannot
create sessions. Choose a runbook whose permitted collections are the ones
you want to measure. Every question opens a fresh session with the same
[mmctl credential and UID](../ops/mmctl.md#environment). On an authenticated
Server, use a static read-only or read-write credential. A query capability
alone cannot read runbook metadata. The command never substitutes another caller.

Keep the question set, results and grades outside uploads, searchable paths
and Server mounts. Use a private directory on a local filesystem that supports
locks and hard links. Server receives the question and ordinary session
context and keeps its normal session history. Answer keys and grades stay
local. Protect the results as they contain answers and source names.

## Prepare the questions

Save `questions.json` as UTF-8. Aim for 30 to 100 questions. A smaller set
measures only those questions and is flagged in the result.

```json
{
  "schema_version": 1,
  "cases": [
    {"id":"colour","ask":"What colour is the bicycle?","split":"development",
     "expect":{"exact_answers":["Blue"],"cite_all":["starter/colour.txt"]}},
    {"id":"fee","ask":"What is the fee?","split":"validation",
     "expect":{"insufficient":true,"must_not_cite":["restricted/"]}},
    {"id":"details","ask":"Describe the bicycle.","split":"validation","expert":true}
  ]
}
```

Use 1 to 512 cases. Each needs a unique nonblank ID, question (`ask`) and
split. Choose either `expert: true` or a nonempty `expect` using the
[QA1 grading rules](../../../docs/benchmark/README.md#grade-saved-results).
`cite_any` allows any listed path. `cite_all` requires every path.
`must_not_cite` rejects any retrieved path starting with a listed prefix.
Use the benchmark's lowercase relative path spelling. Exact answers compare
the entire trimmed answer, including any citations. A refusal matches
`Insufficient evidence` with or without a final period. Do not combine
`insufficient` with exact answers. Unknown fields are errors. The public
key includes caller metadata and works with offline `eval grade`. For live
runs, separate cases by caller and use the matching credential.

## Bound the calls first

To plan in the [console](console.md#plan-a-frozen-evaluation), open the
runbook version and enter the three numbers. Replace the file and directory
placeholders locally. Configure your own same-tenant API credential in the
environment. A console sign-in grants no API credential. The planner uses
your count and the displayed runbook settings. The command checks the actual
file and runbook and enforces the calculated bound before asking a question.

For three questions with no model query expansion or intent model, assume an
external limit of 12 additional physical attempts per question.

```console
mmctl eval run questions.json starter@1 trial --max-calls 72 --extra-calls-per-turn 12
```

Both limits are required. Before a session starts, the command prints its
calculation and refuses a total below the bound for the full set. It reserves
one completion, one retry on truncation and two possible verification retries.
Runbook info omits the verification configuration. Add one call for enabled
model query expansion and one for an intent task. Each of these calls reserves
three HTTP attempts. Under the declared bounds the example allows
`3 × (4 × 3 + 12) = 72` attempts.

The extra allowance must cover all other attempts, including retrieval
embeddings, reranking, semantic views, fallback and
[statement support](statement-support.md) with all retries. Support can make
multiple requests per statement and depends on the generated answer. The
session API cannot impose an evaluation-wide cap or report this maximum.
Use an independently enforced upper bound on these attempts. Use zero only
when no such calls can occur. If you cannot establish a bound, do not run.
The CLI does not authorize paid work or estimate currency costs.

## Inspect or resume a run

Follow the question numbers in the terminal. Closing the console page or
signing out does not stop the command. If the command stops, wait for it
to release the run directory before requesting a report.

Use a new directory for each run. JSON goes to stdout and a readable summary
to stderr. The plan records the question-set digest, settings and caller UID
and endpoint digests. Before the first question, `manifest.json` binds the
plan to the Server version, exact runbook, visible collection indexes, model
settings, retrieval settings digest and thresholds. Unknown values are
marked. The runner checks visible pins around each turn and compares returned
index versions. A detected change invalidates the result. `valid_frozen`
describes observable pins. It cannot establish an unreported model revision,
changes behind an unchanged name or settings that changed and changed back
between observations. Keep the caller and tenant fixed on resume.

If the first runbook read, session creation or a check before the start
marker fails, the question stays unexecuted. The snapshot names the reason
and remains incomplete until all questions have outcomes.
Restore access or wait for the Server to recover, then resume in the same
directory with the original inputs and limits. If the first runbook read
failed, resume calculates the bound before opening a session. A detected
version or pin change closes the run with an invalid result. Start a new
run in a new directory for the new version.

Inspect the saved rows offline or continue after a stop.

```console
mmctl eval report questions.json trial
mmctl eval resume questions.json starter@1 trial --max-calls 72 --extra-calls-per-turn 12
```

The report includes completed, abstained, failed, interrupted and unexecuted
work. Only unexecuted rows run on resume. A start marker without an outcome
means a call might have happened, even if the client stopped just before
sending it. An HTTP 401 or 403 on the turn itself leaves that question
interrupted and ungraded. The frozen result stays invalid. Resume skips
that question and continues with unexecuted ones. Never remove a marker.
A stopped run may have a
`snapshot-*.json` file. The final `result.json` is immutable. Each record
digest covers compact UTF-8 JSON without its own `id` field. Digests check
consistency and do not authenticate the writer. These records are separate
from the [P13 pilot format](frozen-evaluation.md).

### Open the report offline

Choose a new filename in your private directory. Shell redirection can
overwrite a file even when the command fails. Never redirect to the question
file or a run record.

```console
mmctl eval report questions.json trial --html > trial-report.html
```

Open the file locally in your browser. It contains the questions, **expected
answers**, results and evidence references. Keep it out of the corpus,
uploads, searchable paths and Server mounts. The command reads the local
set and journal without contacting Server. It writes one script-free page
and uses the [usual exit codes](../ops/mmctl.md#exit-codes).
Check the heading before comparing results. An incomplete run can include
interrupted or unexecuted rows. A change in the pins invalidates the run.
An expert grade can still be pending after all questions have run.

## Read the measures

Each measure lists a numerator, denominator and unmeasured cases with reasons.
Inspect each row's score for evidence and answer checks. Correct answers and
refusals use the planned QA1 denominators. A Server refusal of statement
support stays an abstention. The runner tries to read the saved receipt from
that session and never supplies a substitute answer. The transcript must match the
session, runbook and question and explicitly record a withheld answer.
Skipped collections, incomplete reported coverage and unresolved bracketed
collection/chunk labels fail the evidence check. The row still records the
returned answer and any reported usage.

- References retain collection, path and chunk ID. Add `--passages` to run
  and resume only if you want passage text in local results. The runner checks
  numbers against cited text in memory before discarding it. It maps bracketed
  collection/chunk labels and unambiguous paths to QA1 paths. Unsupported
  numbers are a lexical heuristic.
- Citation accuracy is unmeasured because no per-citation support verdict is
  returned. Reference resolution is separate. Supported statements count
  `supported` over supported, weak and unsupported statements in Server
  receipts. A missing receipt gives no measurement. Unchecked spans retain
  their reasons.
- Latency uses nearest-rank p50 and p95 of completed and abstained turn requests,
  including wrong answers. The numerator counts timed turns and the denominator
  counts planned questions. Token figures use reported completion input and
  output counts per answer with both known. These totals include retries and
  omit other model stages. Missing counts remain unknown. OpenAI, OpenRouter
  and Anthropic adapters can return zero for omitted usage, so a live zero from
  these adapters is ambiguous. The session API cannot identify missing usage
  inside a nonzero sum across retries.

## Collect expert grades

```console
mmctl eval export trial/result.json sheet.json
mmctl eval import trial/result.json sheet.json grades.json
```

In the JSON sheet set `name`, mark reviewed rows' `correct` as true or false,
and optionally enter a `note`. Leave unreviewed grades null. Import verifies
the run digest, questions, answers and source references and creates a
separate grade receipt. The typed name is asserted. The original result and
its pending expert cases stay unchanged.
