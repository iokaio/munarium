# Public answer-quality benchmark

This bundle contains seven fictional source documents, eight visible cases, and an
offline grader for saved results. It implements the corpus, answer keys, and grader
in [QA1](../roadmap/quality.md#work-units). The fixture checks exercise the grader
with constructed turns. They provide no measurements of Server retrieval,
generation, latency, or cost.

## Corpus and case splits

| Corpus | Files | Cases | What the cases exercise |
| --- | ---: | ---: | --- |
| Policy and regulation | 3 | 4 | An effective date, an absent fee, and the same question asked with two levels of access |
| Technical manuals | 2 | 2 | A revision-qualified clearance and a display-symbol lookup |
| Structured tables | 2 | 2 | Numbers from explicit rows and columns, with units |
| Total | 7 | 8 | Four development and four validation cases |

The sources, questions, and expected answers are original fictional fixtures
distributed with this repository under [Apache-2.0](../../LICENSE). The corpus is
delivered as Markdown, with Markdown tables for the structured cases. The
[versioned inventory](inventory.json) lists every source file relative to
`docs/benchmark/corpus/`. The [key](answer-keys/answer-key.json) records the
synthetic caller, question, expected sources, exact acceptable answers, and
expected refusals. Related questions and source material stay in the same split.
Tune against development and use validation at decision points. Both splits and
their keys are public. A true held-out evaluation would need independently
authored cases unavailable during tuning, with its population and access
arrangements agreed before a run.

## Source plan and key isolation

Before preparing a source folder, run both checks from the repository root
with Python 3.10 or later. Keep the checked files unchanged through delivery.

```console
python scripts/qa1_evidence.py
```

The [isolation check](../../scripts/qa1_evidence.py) compares the entire
corpus directory, the inventory and the seven source digests in the
[reviewed support key](answer-keys/citation-support.json). This catches
unlisted files, links, renamed keys and pasted fragments, even in files
whose names look ordinary. Review the sources and the passages together
before changing any digest. The check trusts that reviewed key. An answer
such as a date can legitimately appear in the sources.

The check runs the offline QA2 search for all eight questions with the
specified caller permissions. Each search must return evidence. Every hit
must be a literal excerpt from a listed source the caller can read. The
report identifies the corpus and retrieval recipe and counts queries and
hits. Only the grader reads the keys. Search receives the checked source
bytes, question, caller and recipe. With `--bundle PATH`, check a local copy
of this bundle. A second check looks for question text, case IDs
(including Code Mode) and distinctive key fields in the sources even
when their digests have been updated. It folds case and whitespace and
cannot rule out paraphrases. This test covers these files and this search. It cannot
inspect a separate Server index, mount or upload.

Then list the paths for delivery.

```console
python scripts/qa1_benchmark.py plan --corpus docs/benchmark/corpus --inventory docs/benchmark/inventory.json --key docs/benchmark/answer-keys/answer-key.json
```

The command returns a sorted JSON array of corpus-relative paths. Select only
those files for delivery and preserve their relative paths. Bind the four
collections with these disjoint literal directory prefixes.

| `filenamePrefix` | Access level | Compartments |
| --- | ---: | --- |
| `policy/public/` | 0 | None |
| `policy/restricted/` | 1 | `maintenance-planning` |
| `manuals/` | 0 | None |
| `tables/` | 0 | None |

Each source matches one prefix. The caller settings in the key describe the
permissions a future runner must enforce before returning evidence or sending
it to a model.

Keep `docs/benchmark/answer-keys/` on the grader side. Keep the key, inventory,
grading scripts, and result records outside corpus uploads, server mounts,
searchable prefixes, and generation inputs. If using a folder source, mount
only a corpus directory populated from the returned list, and use the
collection prefixes above. Never mount the benchmark directory or repository root. Send
the question and caller context to the tested system. Keep the expected answers
and grading notes local.

The plan checks resolved path containment and refuses overlap with the key
directory. It refuses corpus paths containing the same case-insensitive name
markers as the [authoring set check](../../server/src/munarium-authoring/src/setcheck.rs):
`answer_key`, `answer-key`, `answerkey`, `ground_truth`, `ground-truth`,
`groundtruth`, and `seeded_findings`. The [offline regression suite](../../scripts/test_qa1_benchmark.py)
checks refusal of key-marked inputs and of a root that contains the key directory,
with an ordinary neighboring name accepted. This is a local path check. Check
the actual upload list, mounts, and searchable prefixes before a future run.
Name markers cannot identify arbitrary key content in an ordinary document.

Inventory paths, saved hit paths, citation paths, and key evidence expectations
use the same lowercase ASCII, corpus-relative spelling. Separate path segments
with a single forward slash. Each segment starts with a letter or digit and
can contain lowercase letters, digits, periods, underscores, and hyphens.
Trailing periods and Windows reserved device names such as `nul` and `com1`
are refused, including with an extension. Use `policy/public/closure-notice.md`
as written and keep the logical path identical across the corpus and saved turn.
A `must_not_cite` prefix may end with one forward slash for a directory.

## Grade saved results

The [grader](../../scripts/qa1_benchmark.py) uses the Python standard library.
Grade evidence first using saved hits with completion absent. Then grade answers
with saved completions and their references. Both operations are local:

```console
python scripts/qa1_benchmark.py grade --key docs/benchmark/answer-keys/answer-key.json --raw saved-results.json
python scripts/qa1_evidence.py --raw saved-results.json
python -m unittest discover -s scripts -p "test_qa1_benchmark.py"
python -m unittest discover -s scripts -p "test_qa1_evidence.py"
```

The raw file is a JSON object with `schema_version: 1` and a nonempty `run_id`.
Its `rows` field is an array of objects. Each has a nonblank string `id` from
the key and a nonempty `reason`. Each row records a `status` of
`completed`, `abstained`, `failed`, `interrupted`, or `unexecuted`.
Completed or abstained rows carry a saved `turn` with `hits` and optional
`completion`. Each hit has `source_path` and saved `text`. A malformed hit path
hard-fails the case before path comparisons. A non-null completion must be an
object with string `text`, even for an evidence-only case. Each key case has a
nonblank `ask` question. A completion can carry normalized `citations`,
each an object with `source_path`. Record explicit answer references in that
array, using an empty array for an answer with no references and omitting the
field when references are unavailable. The grader validates supplied citations
for completed or abstained turns even when the evidence hard-fails. It excludes hard-failed cases from citation and number coverage.
Populate the array from what the answer
actually cited. The grader does not parse citations from prose or add the
retrieved paths to a completion. Preserve the original wire responses and the
mapping to these normalized rows.

`elapsed_ms` is the caller-observed round trip in milliseconds. Use `null` or
a nonnegative number within the finite floating-point range. Zero is valid.
When `usage` is an object it requires both `input_tokens` and `output_tokens`.
Each value is a nonnegative integer or `null`. Use `usage: null` if both counts
are unavailable. A null count makes the row's usage unknown, while two known
counts can include zero. Keep raw files and output in the operator's
results area outside any upload or mount. The command writes a JSON scorecard
to stdout and leaves its inputs intact. Exit 0 means the checks that apply
passed, 1 means at least one case failed, 2 means the inputs or invocation were
invalid, and 3 means a planned check was unavailable with no case failure.
Evidence-only grading of a case with an answer expectation therefore leaves
its answer pending. Preserve reasons and counts for failed and unrun rows.
The CLI limits each JSON input to 2 MiB and plan entries, rows, hits, and
references to 512 each. The number check allows 512 distinct numeric tokens per
answer text or cited hit text after normalization. A larger count returns exit 2.

### Citation support for short answers

Use `qa1_evidence.py --raw` for the combined report. It repeats the isolation
check and checks every saved hit against the same sources and caller rules.
If present, `source_content_hash` must be the source's SHA-256 in lowercase
hex. This catches a saved excerpt from a key even if the corpus has since
been cleaned. It says nothing about documents that a separate search
never returned. Preserve the original run inputs alongside the saved hits.

The report includes the original scorecard under `qa1`. Its `pending_c11`
fields remain for compatibility with the CLI. Read the two top-level
measures for this benchmark. The separate C11 check tests relevance.
Here each of the six answerable questions expects one short statement.
For example, a citation for the feed-guide clearance must show the rule for
revision B. The number alone is insufficient. For a table lookup the saved
evidence must include the relevant header, row and context.

For an accepted answer, a cited path earns support when its saved hits
contain all the listed passages after folding whitespace. Each passage
must occur within one hit. References identify paths, so repeated paths
count once per answer and hits on the same path can supply different
passages. A listed wrong answer earns no support, even when it quotes
a value elsewhere in the same table. An explicit empty citation list
leaves a known statement unsupported. Missing references, unlisted prose,
missing answers and unavailable turns remain unjudged. A canonical refusal
makes no statement. Any citations on it remain unjudged.

Both shares divide supported by judged, with `null` for zero judged.
Check the counts and case reasons alongside each share. A missing turn
has no observable citation count. An invented answer to an unanswerable question can
leave both shares at 100% while QA1 fails the answer. Isolation errors,
including a hit outside the caller's scope, stop grading with exit 2
before a scorecard can be issued. Diagnostics identify the case and,
for a known source, the path. Otherwise the combined command preserves
QA1 failures and exits 1 for any unsupported verdict, 2 for invalid input
including an isolation failure and 3 for incomplete coverage without a
failure. This heuristic measures agreement with the listed passages for
these answers. It cannot establish general semantic support or grade
paraphrases and multiple claims.

| Q1 measure | What this grader can report |
| --- | --- |
| Citation accuracy | Share of judged cited paths that support the short answer. QA1 also counts resolved references separately. |
| Supported statements | Share of judged short answers with at least one supporting citation. |
| Unsupported numbers | A lexical check reports answers containing at least one unmatched numeric token out of answers checked. It compares digit forms against only the saved text of resolved cited hits. It cannot verify units, the correct row, arithmetic, approximate values, or spelled-out numbers. Omitted references or missing cited text can leave a row unscored. |
| Correct refusals | Counts canonical `Insufficient evidence.` refusals out of planned unanswerable cases, with or without the final period. Evidence hard-fail or a failed citation or number check excludes the case from the numerator. Additional answer text fails the refusal check. A separate evidence check can still fail the whole case. |
| Answer correctness | Counts matching whole answers out of planned exact-answer cases. Evidence hard-fail excludes a case from the numerator. Other failed evidence checks or failed citation or number checks can fail the whole case while the exact answer still counts. Leading and trailing whitespace is ignored, and the key lists accepted variants. The comparison cannot establish semantic correctness. |
| Latency and cost | Reports nearest-rank p50 and p95 over passed cases with observed latency and gives the sample count. Token totals cover answers with both counts known, alongside the count of answers with unknown usage. Divide totals by the known-answer count to get tokens per known answer. Zero is a recorded count. Currency cost is unavailable. |

## Run the QA2 baseline

Use Python 3.10 or later and Git from a checkout. Run these commands from the
repository root. Choose a fresh results directory outside the benchmark,
uploads, mounts and public result indexes. Keep these files together.

```console
python scripts/qa2_baseline.py ../qa2-evidence
python scripts/qa1_benchmark.py grade --key docs/benchmark/answer-keys/answer-key.json --raw ../qa2-evidence/raw.json
python scripts/qa2_compare.py grade ../qa2-evidence
```

The [runner](../../scripts/qa2_baseline.py) writes evidence to `raw.json` and
run information to `record.json`. It checks the key's location and file
metadata through the QA1 plan and alias checks. It never opens the key.
Use ordinary files for the inventory, questions, recipe and corpus. The
runner rejects paths that resolve elsewhere and files with multiple hard links.
The recorded Git HEAD omits uncommitted edits. Preserve a separate patch
identity if running from a modified tree.
The [questions](questions.json) contain only the eight IDs, questions and
callers. Grading checks them against the key. Use the same questions, original
source bytes, logical paths and collection permissions for both arms.

The middle command prints the ordinary QA1 scorecard. Exit 3 is expected
when the evidence checks pass and answers are pending. The last command
runs the same grader and saves a separate `graded.json`. The QA2 commands
exit 0 when they produce the requested records or comparison and 2 on
invalid input. Inspect the saved scorecard's `exit_code` for grading status.
Existing files are never replaced.

### Retrieval recipe

[Recipe version 1](recipe.json) fixes the following steps.

1. Check the inventory and assign each logical path to exactly one collection
   from the table above. For each caller, keep only documents at or below
   their level whose required compartments they hold. This happens before
   chunking, counting or ranking. Only the full corpus identity covers
   every file regardless of caller.
2. Decode Markdown as UTF-8 without changing line endings. Split each file
   from offset zero into consecutive 800-character chunks without overlap.
   Characters are Unicode code points. Extract runs of ASCII letters and
   digits and lowercase them. Use the distinct question terms in sorted order.
3. Score chunks by BM25 with `k1 = 1.2`, `b = 0.75` and 28-digit decimal
   arithmetic. For each matching term add
   `ln((N + 1) / (df + 0.5)) × tf × (k1 + 1) / (tf + k1 × (1 − b + b × length / average))`.
   Here `N` counts readable chunks, `df` counts those containing the term,
   `tf` counts occurrences in this chunk, and lengths count tokens.
4. Take up to five positive scores, highest first. Break ties by ascending
   logical path, then ascending character offset. Keep at most 2,000 characters
   of hit text in rank order, truncating the final hit to its fitting prefix.
   These exact paths and texts are the saved evidence and responder context.
   No match yields an empty hit list.

For an offline interface check, run
`python scripts/qa2_baseline.py ../qa2-fixed --fixed`. The responder takes
the question, caller and selected hits. It always returns `Offline fixture.`
with no citation list, timing or token counts. This exercises the completion
format only. A future model adapter must record the model, exact revision,
prompt and generation settings, token limits, input and output token counts,
and elapsed time with its measurement boundaries. Use identical generation
conditions for both arms and preserve their original responses. No model
client is included.

### Compare saved grades

The [comparison tool](../../scripts/qa2_compare.py) takes a baseline grade
first and a Server grade second. It never starts Server. Given an independently
prepared Server directory with the two input files described below, run

```console
python scripts/qa2_compare.py grade ../qa2-server
python scripts/qa2_compare.py compare ../qa2-evidence/graded.json ../qa2-server/graded.json
```

Each arm supplies QA1 `raw.json` and a version 1 `record.json` made with
`seal("qa2_run", ...)` from [frozen_eval.py](../../scripts/frozen_eval.py).
Use its `digest` for canonical JSON identities. Byte identities are
`sha256:` followed by the lowercase hexadecimal SHA-256 of the original
bytes, including line endings. The record fields passed to `seal` are

| Field | Value |
| --- | --- |
| `arm`, `recipe` | `baseline` and the recipe file's byte identity, or `server` and the byte identity of its frozen retrieval settings |
| `corpus`, `collections` | Digest of the map from approved logical path to source byte identity, and digest of the recipe's collection rules |
| `cases`, `responder` | Ordered question records including callers, and `evidence` or `fixed-v1` |
| `commit`, `runtime` | Evaluated 40-digit Git revision and runtime version. The baseline records HEAD and the Python implementation and version |
| `raw` | Digest of the QA1 raw object |
| `failed`, `unrun` | In plan order, IDs with execution status `failed`, and IDs interrupted, unexecuted or missing from the raw rows |

Grading binds the run record, raw rows, QA1 scorecard, key byte identity and
grader identity into a `qa2_grade` record. The grader identity covers the
QA1 script, frozen evaluation helpers and lab grader in that order using
their LF-normalized source identities. A bare QA1 scorecard lacks the input
identities needed for comparison. The comparison checks both grades against
the current public bundle and grader, recomputes scores, requires matching
responder modes and reports each arm's own recipe. A different corpus,
question, planned case, caller or grading version stops the comparison.
A missing saved row stays visible as unexecuted under its planned ID.

The JSON output pairs case outcomes and reasons, reports planned counts,
completed or abstained counts (`executed`), missing IDs, summaries and QA1
measures. The eight visible fictional cases can show differences in retrieved
paths and checked outcomes on those inputs. They cannot establish general
quality, statistical significance or a release decision. The records check
internal consistency. They cannot prove that an external runner followed its
declared settings. No decision threshold or winner is assigned.

## Comparison scope and first frozen run

For a future comparison, apply the same permissions and measurement boundaries
to both arms. Record any pipeline differences that remain. The existing
[P13 conventional retrieval arm](../../server/docs/guides/frozen-evaluation.md#local-live-qualification-and-calibration)
uses its own histories and scripted responder. Keep it separately labelled
when discussing comparisons.

For the first frozen baseline, review the expected evidence and refusal cases
first. Pin the evidence checks and run them on the permitted retrieval
outputs before grading generation. Freeze the commit, exact corpus and key
identities, case and caller rules, format adapter and grader versions, pipeline
settings, and the selected model and revision. Record the runtime, hardware
class and owner, concurrency and repetitions, timing boundaries, and warm or
cold state. Check environment availability and expiry. Identify the cost
authority and a spending limit before scheduling any paid work. The first run's
model and revision, hardware, environment, owner, cost authority, and any
spending limit are undecided. This fixture bundle requires no paid resources.

Set decision thresholds before a qualifying run. Record outcome, evidence,
latency, and cost thresholds, minimum coverage and sample sizes, and how
missing rows affect the verdict. Numeric qualification thresholds remain
undecided. The fixture assertions and restricted-path checks are correctness
controls. If a model or person grades beyond the deterministic checks, freeze
the rubric and report grader agreement and disagreements separately.

Use the [frozen-evaluation record pattern](../../server/docs/guides/frozen-evaluation.md)
for the future campaign: preregister a content-identified manifest, keep raw
outcomes immutable, then append content-identified grading receipts tied to
the manifest, raw outcomes, and grading revision. Keep the identity of the
evaluated version, settings, run date, failed and skipped cases, coverage
counts, and costs with each run. Keep the benchmark result index separate
from this guide and from the existing [P13 results index](../../server/conformance/results/README.md).
A future results entry should point to reviewed, publishable records by
identity and distinguish measured runs from fixture checks, with a new result
for each authorized release run. There are no QA1 result records to index yet.
The exact index location and QA1 campaign record integration remain undecided.

## Repository and publication

The maintainer chose this public monorepo on 27 December 2026 for release
1.7.0. Revisit the repository choice when benchmark publication is sought,
including whether to move to a separate public repository for subsequent work.
The repository decision and any QA4 release benchmark run and result
publication need separate dispositions. Select the evaluated release and
authorize its run and publication before publishing measurements. C11 statement
support and QA4 execution and publication remain separate work.
[Recorded roadmap decision](../roadmap/quality.md#decisions-needed)

## Statement support

[Thirty-one fictional pairs](statement-support/cases.json) each give one sentence,
its cited passage, a label and a reason. Six `choose` rows are for selecting
limits for a specific served model revision. Freeze those limits before
scoring the 25 `measure` rows. The SHA-256 of the UTF-8 file with LF endings is
`293eb6259a181e96c635fe9bc68b36153a94d51aa0857d76715f706fb9f241aa`.
Two people did not independently label these cases. The public split is small
and gives no basis for a claim about customer data.

Keep the labels out of requests to a scorer. Record one finite numeric score
for each measuring id in a JSON object, for example `{"measure-07": 0.1, ...}`.
From the repository root, substitute the chosen limits for the example values.

```console
python scripts/statement_support.py scores.json --weak 0.2 --supported 0.8
```

The command prints `false_support` (fraction of the 20 unsupported statements
called supported) and `retained_support` (fraction of the five supported
statements classified weak or supported). It passes at most 5% false support
and at least 80% retained support. Exit 0 means pass, 1 means miss and 2 means
the input is invalid or incomplete. A missing score never counts as a match.
A miss does not change the limits and is not repeated on the same pairs. The
fixed-score [tests](../../scripts/test_statement_support.py) exercise both
thresholds.

One real model was measured once, on 2 January 2027:
`gte-reranker-modernbert-base-int8` missed the threshold with 9 of 20
unsupported statements called supported (5 of 5 supported ones were kept).
The [guide](../../server/docs/guides/statement-support.md#what-was-measured)
gives the rule for the limits and what follows from it. These pairs are now
known for that model and cannot choose new limits for it.
See [statement support](../../server/docs/guides/statement-support.md).

## Multi-collection answers

The [input](multi-collection/input.json) fixes the document hits, index pins,
context selection, answer and proposed conflicts. The [expected results](multi-collection/expected.json)
distinguish a reported conflict from a failed verification or an omitted pair.
From `server/`, run
`cargo test --locked -p munarium-server --lib multi_collection::tests::frozen`.
The same cases check a runbook turn and a single question.
This offline check exercises [attribution and quotation verification](../../server/docs/guides/multi-collection.md).
It does not measure conflict detection by a real model.

## Code Mode accuracy fixtures

The [43 questions](codemode/questions.json) concern four fictional lantern
depot exports. They cover the [six uses of Code Mode](../roadmap/codemode.md#uses-the-design-already-supports)
and six questions the export cannot answer. These public cases measure this
particular workload. Anyone who has seen the keys can reproduce the answers.

Run the offline checks from the repository root with Python 3.10 or later
and SQLite with JSON functions.

```console
python scripts/qa1_benchmark.py cm-check
python -m unittest discover -s scripts -p "test_qa1_codemode*.py"
```

[The generator](../../scripts/qa1_tables.py) uses seed 170007 and emits
240, 5,000 and 100,000 shipping rows, plus 27 warehouse shifts. It quotes every non-null cell, including empty
text. The shipping line identifies a row. Lot codes repeat. `fill %` is
non-additive. A mean weighted by units is possible (cm05), but total capacity
utilization needs the missing capacities (cm37). An absent exclusion count
means unknown (cm38). Keep the generated CSV bytes unchanged when sealing.
[Fixture identities](codemode/fixtures.json) bind the bytes, schemas and questions.

The shift export has 300 columns. Each of 48 bays has six counts. The depot
and the number of cases loaded are far apart. The filter combines a shift,
a release decision and two bay counts. Pallets returned and cases returned
are different fields. The free-only `wide_limit()` fixture extends these same
rows to 32 MiB, with spaces at the end of the last shift note. The paid
schedule never uses this larger export.

`cm-check` regenerates the tables, compares the [key](answer-keys/codemode.json)
with [Python](../../scripts/qa1_oracle.py) and [SQLite](../../scripts/qa1_sql.py)
using separate CSV decoders and exact money arithmetic, then grades each
reference and likely mistake. For missing facts both methods check the
available fields or dates. The interpretation of a missing fact still depends
on the question author. The first and last 1,000 rows alone must give a
different answer for each answerable medium and large case except cm23,
which asks about a specific range. Exit 0 reports the identities and counts.
Exit 2 reports a missing input or disagreement. This runs no model.

The [grader](../../scripts/qa1_codemode.py) accepts one JSON object, optionally
in one Markdown code fence. Its only fields are `standing` and `value`.
An `answered` or `uncertain` value must be non-null. A `cannot_answer`
refusal or an `unanswered` attempt must carry null. Uncertainty survives
even when the value is right. A wrong uncertain value and a wrong confident
value count separately. A refusal is correct only on a missing-fact case.
The grader keeps unreadable finals separate, including duplicate fields,
non-finite literals and extra prose. It compares arrays in order, objects
by key and booleans strictly. Plain decimal strings and equivalent numbers
match. Money is exact. Rounded shares and means allow half a unit of the
last requested place. No unit or thousands separator is inferred.

Keep the key and both reference implementations outside all model inputs,
mounts and searchable paths. Only CSV and its manifest go to Server.

### Code Mode evaluation plan

[The paired runner](../../scripts/qa1_run.py) measures the
[QA1 evidence client](../../scripts/qa1_mcp.py) version 1 with each
provider's direct text API. It says nothing about presentation in Claude Code,
Codex or another product. The client passes the name, description and input
schema from `tools/list` as JSON in the prompt. It interprets a single call
object or a final answer each turn. It supplies no vendor-native tools, file
access, web search, shell or earlier sessions.

Run this rehearsal without credentials or a network from the repository root.
Each output directory must be new, private, outside every checkout and outside
all mounts, uploads and searchable prefixes.

```console
python scripts/qa1_benchmark.py cm-check
python scripts/qa1_benchmark.py cm-plan ../cm-offline
python scripts/qa1_benchmark.py cm-run ../cm-offline
python scripts/qa1_benchmark.py cm-grade ../cm-offline
```

The scripted client asks for the row count or two pages, checks the replies
and returns `unanswered`. Neither this rehearsal nor the live Server trial
can produce an accuracy pass. Use the same code, settings, artifacts and
question bytes for the trial and the paid evaluation.

#### Order and decision

There are 344 trials. Run the 43 questions on each model once with MCP
`2026-07-28` and once with `2025-11-25`. Run modern then legacy, and Haiku
then Luna within each revision. Run this order first on the original 40 and
then on the three shift questions. Within each group sort by the SHA-256 of the compact
JSON array of seed, revision, model and question ID. Pair the two arms
immediately and alternate which goes first, starting with compute. The plan
pins this sequence, settings, script identities, tables, keys and candidate.

* **Compute** starts with `describe`. The model supplies the program,
  evidence ID and returned hash. The client allows another distinct program
  after a result or a program error. It waits one second and repeats once
  unchanged only after `compute-timeout`, `compute-unavailable` or `overloaded`.
  Other refusals end tool use. Each attempt is recorded. The client checks
  the derived marking and identifies the cited table and hash when rendering
  a computation. It preserves the model's standing and complete final text.
* **Paging** starts with the manifest from `get_evidence` on the same seal,
  using a grant without `evidence_code`. The model chooses cursors, sizes and
  when to answer. Each page has at most 120 rows, or 16 for shifts. The allowance is 240 rows
  delivered, repeats included, at any offsets. Every small row fits. Medium
  and large trials can read at most 4.8% and 0.24% respectively. For compact
  delivery, the client sends every cell in column order with a header.
  It retains the original tool reply privately. At the limit the client asks
  for a final answer. A guess is graded as given. An unanswered trial adds
  nothing to the confident error count, which favors paging. Report the
  number unanswered alongside the verdict.

The shift manifest is presented once, as ordered column names with shared
types and exceptions, the key and nullability. Repeating this header for
each page would displace cells. The scripted sizing check with the tool
listing fit 27 shifts. The 28th caused a page to be withheld at the input
bound. Before a paid run require all 27 rows and zero replacements in each
of the 12 wide paging rehearsals. The 16-row page cap also keeps the
duplicated structured and text reply within the default MCP response limit.

Each trial allows eight requests, including corrections, 196,608 input tokens
in total and 2,048 output tokens per request. Reserve one input token per
serialized UTF-8 byte plus 4,096 for framing, at most 65,536 per request.
Debit actual usage after each reply. Ask for a final answer before another
turn would exceed the allowance. If the latest reply cannot fit, give an
explicit allowance notice and keep the full reply in the trace. Report the
number of replacements in each arm. Row allowances and successful runs count
what the client received, including any reply that the model did not see.

Each arm sees instructions for its own tool. The client accepts one whole
JSON object, optionally in a single Markdown code fence, for either a call
or a final answer. An unavailable tool or malformed call gets a local refusal
and consumes a request. An unreadable nonempty reply gets a neutral request
for the expected format if another turn is available. Never ask again after
a readable final answer. Empty replies, output cut at the limit and tool
requests on the final turn count as unreadable. This can count against
compute under the decision rule below.

[Decision D31](../../server/docs/design/code-mode-decision.md#before-the-tool-may-be-switched-on-in-a-release)
uses the grand total. **Any higher total of wrong answers presented as right
with Code Mode holds it back.** Also require the comparison to pass counting
every unreadable compute final as confidently wrong and no unreadable paging
final as wrong. A truncated or empty model final is unreadable. Missing
pairs or successful computations in fewer than 80% of answerable compute
trials leave the evaluation incomplete. Report per-model, revision, size and
use counts separately. The `wide` section shows the shift trials, including
unanswered paging trials, replaced replies, final requests forced by the input
limit (`input_limited`) and attempts using eight requests (`request_limit`).
`without_wide` reports the
decision on the original 40 for comparison. Only the grand total decides
the result. This comparison
does not establish statistical significance or clear other release checks.

#### Cost and stop rules

Prices checked on 1 January 2027 UTC in USD per million tokens. The rate
columns are input, output, cache read and the two cache write lifetimes.

| Direct API model | Input tokens per request | Input | Output | Read | Short write | Long write |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [claude-haiku-5-5](https://platform.claude.com/docs/en/models/overview) | through 100,000 | 0.10 | 0.50 | 0.01 | 0.125 | 0.20 |
| Same | above 100,000 | 0.50 | 2.50 | 0.05 | 0.625 | 1.00 |
| [gpt-6-luna](https://developers.openai.com/api/docs/models/gpt-6-luna) | through 272,000 | 0.10 | 0.50 | 0.01 | 0.125 | 0.25 |
| Same | above 272,000 | 0.20 | 0.75 | 0.02 | 0.25 | 0.50 |

[Anthropic pricing](https://platform.claude.com/docs/en/about-claude/pricing.md)
uses 5 minutes and 1 hour. [OpenAI standard pricing](https://developers.openai.com/api/docs/pricing)
uses 30 minutes and 12 hours. Use standard global processing only, no
surcharges. Use Messages with thinking disabled for Haiku and Responses with
reasoning effort none for Luna. [Accounting](../../scripts/qa1_model.py)
uses integer billionths of USD (`nusd`). It uses the reported cache breakdown
and the [default OpenAI write lifetime](https://developers.openai.com/api/docs/guides/prompt-caching)
when no extended lifetime is requested.

Each model and arm has 86 trials, at most 688 requests, 16,908,288 input
and 1,409,024 output tokens. At the most expensive short-context input rate
for every token, including retries, the estimate is an upper bound.

| Model | Calculation per arm, USD | Both arms, USD |
| --- | --- | ---: |
| Haiku | 16.908288 × 0.20 + 1.409024 × 0.50 = 4.0861696 | 8.1723392 |
| Luna | 16.908288 × 0.25 + 1.409024 × 0.50 = 4.9315840 | 9.8631680 |

Reserve **USD 18.0355072** for the 344 comparison trials.
The price check expires at the end of the UTC day. Recheck both sources on
the start date. A price or tier change requires a new reviewed plan before
starting. An estimate is no authority to call a provider.

#### Local candidate and qualification

Use one disposable loopback Server built with `code-mode`, its isolated
PostgreSQL and the standard worker. Enable MCP and its tool sets. For the
test tenant, enable both the `evidence` set and its separate
`compute_evidence` switch. Both are off by default. Obtain the Server revision and
Server and worker SHA-256 identities from the build. Use only fictional data.
Set `CM5_URL` to the HTTP origin on 127.0.0.1 with its port. Give
`CM5_READ_TOKEN` the evidence set, `mcp` and `evidence_read`, and
`CM5_CODE_TOKEN` the same grants plus `evidence_code`. Keep all credentials
in the process environment. Set `CM5_EVIDENCE_ID` to the seal of the
[worked example](../roadmap/codemode.md#one-worked-example). For seeding
only, give `CM7_SEAL_TOKEN` the `evidence` scope and UID `cm7-sealer`.

```console
python scripts/qa1_benchmark.py cm-qualify ../cm-example
python scripts/qa1_benchmark.py cm-seed ../candidate.json --tenant lantern --revision <commit> --server <sha256:digest> --worker <sha256:digest>
python scripts/qa1_benchmark.py cm-plan ../cm-trial --mode trial --candidate ../candidate.json
python scripts/qa1_benchmark.py cm-run ../cm-trial
python scripts/qa1_benchmark.py cm-grade ../cm-trial
```

Qualification checks discovery or initialization, listings for both grants,
the example digests, two pages and the displayed result. Keep the four
private transcripts with the candidate. The [scripted tests](../../scripts/test_qa1_codemode_run.py)
check repeats and failures on both revisions. The broader
[MCP client checks](../../server/docs/ops/mcp-client-qualification.md)
remain separate. A fake worker proves only the client and protocol path.

#### Native tool check before the comparison

First verify that the candidate includes the reviewed plain-object schemas
for the evidence set. Check the form of every other tool schema on the same
build separately, including `ask` and `usage_report` when their updates are
present. Only the two evidence tools are sent to providers. The comparison
sends definitions as text and cannot establish native tool acceptance.

The [native check](../../scripts/qa1_native.py) uses the four-row qualification
example and the code grant. The local planning step compares the name,
description and input schema of each actual tool on both revisions. It
freezes the listings, the initial requests, the candidate, the example
identity and the source identities. Require review of the frozen plan and
the following request rules. Keep the example sealed on the same Server.

```console
python scripts/qa1_benchmark.py cm-native-plan ../cm-native --candidate ../candidate.json
```

Use one conversation per provider in the order Haiku, Luna. Replace
`{id}` with the example evidence ID in this question.

> Use the compute_evidence tool to count the rows with the state queued or ready for each dome in the sealed table {id}. Answer in one short sentence.

Map the two definitions in Server order to [Messages tools](https://platform.claude.com/docs/en/agents-and-tools/tool-use/define-tools)
with `input_schema` or [Responses functions](https://developers.openai.com/api/docs/guides/function-calling/)
with `parameters` and `strict: false`. Keep the schemas intact. Use automatic
selection and disable parallel calls. Pass at most one `describe`, then
one `run` on that example to Server. Return the exact MCP text with the
matching call ID, retaining the provider's preceding output. The third
reply ends the conversation even if it contains a tool call. An answer
without a call is a recorded outcome. Never retry or change the question.

For each provider allow three requests of at most 65,536 input and 2,048
output tokens. At the rates above the maxima are 0.196608 × 0.20 +
0.006144 × 0.50 = USD 0.0423936 for Haiku and 0.196608 × 0.25 +
0.006144 × 0.50 = USD 0.052224 for Luna. Reserve **USD 0.0946176** for
this batch alone. The combined maximum is USD 18.1301248, below USD 18.14.
A call with an unknown charge consumes its full reservation.

Obtain a separate reservation and explicit start for this plan. Use the
start fields below with its own plan ID, reference and `reserved_nusd` of
94617600. A start for one batch cannot start the other. Only then run

```console
python scripts/qa1_benchmark.py cm-native-run ../cm-native --start ../native-start.json
```

Keep the private trace and report. A schema rejection retains the screened
HTTP 400 reply and ends that conversation. The other provider still runs.
A provider policy stop ends the whole batch immediately. Other failures,
including HTTP 401, 429, 5xx and timeouts, end the whole batch as unknown.
Do not retry. If an accepted response contains parallel calls, malformed
arguments or a cut-off reply, record its usage and the reason, skip dispatch
and continue with the other provider. The comparison records the native
report ID at each start and in each raw receipt. Require two accepted responses for the same candidate
before starting the comparison. Acceptance means the provider processed
the requests. Report the calls made and answer separately. This check
does not enter the accuracy score.

#### Paid run and records

After the joined candidate passes the free trial, freeze the paid plan with
`cm-plan ../cm-paid --mode paid --candidate ../candidate.json`. Obtain a
separate budget reservation and explicit start from the coordinator for that
plan. Record the decision in a private JSON object with exactly these fields.

| Field | Required value |
| --- | --- |
| `plan` | The printed plan ID |
| `action`, `previous` | `"start"`, null initially. On authorized continuation use `"resume"` and the last raw receipt ID |
| `reference` | The decision ID, using letters, digits, underscore or hyphen |
| `date_utc`, `prices_checked` | The current UTC date as YYYY-MM-DD and true after checking both price pages |
| `reserved_nusd` | 18035507200 for the combined evaluation |

The record binds the run to a decision. Its authenticity is checked by the
operator. Only now supply `ANTHROPIC_API_KEY` and `OPENAI_API_KEY` and run
`cm-run ../cm-paid --native ../cm-native --start ../start.json`. Never put credentials in files
or command arguments. Run `cm-grade ../cm-paid` separately.

The runner reserves each request before sending it and stops before spending
beyond the reservation. Unknown usage costs the full request reservation.
A provider refusal, unexpected provider response, changed identity or
accounting failure stops the run. Preserve the trace and report the trial
and reason. Never retry a provider policy error. A transport interruption
or HTTP 429, 500, 502, 503, 504 or 529 leaves a named incomplete trial. With
a new decision for that receipt, use `cm-run` with `--native ../cm-native --resume --start` and
the new record. One restart of that trial is allowed within its remaining
limits. If the trial has no requests or input left, or is interrupted twice,
the next authorized continuation records it as closed and incomplete and
moves to the next trial. The missing pair keeps the evaluation incomplete.
Earlier costs stand and completed trials never run again. A hard
crash without a receipt needs manual reconciliation. Never delete a start
record to continue.

Retain the plan, start records, JSONL traces, raw receipts and linked grades
in private storage. They contain program text, tool replies and model output.
Only the local grader opens the answer key. A command returns 0 on success,
1 for a hold, 2 for invalid input or 3 for interrupted or incomplete work.
A rehearsal is always labelled separately. No release decision follows
from a scripted result.
