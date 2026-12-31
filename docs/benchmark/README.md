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

Run locally from the repository root with Python 3.10 or later:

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
python -m unittest discover -s scripts -p "test_qa1_benchmark.py"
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

| Q1 measure | What this grader can report |
| --- | --- |
| Citation accuracy | The semantic share of citations supporting their statements awaits C11 or a reviewed grading method. QA1 reports resolved references out of provided references as a separate path-level check. It can resolve a path to more than one saved hit. |
| Supported statements | The share of claims supported by evidence awaits C11 or a reviewed grading method. No statement-support score is computed. |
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

The maintainer chose this public monorepo on 27 December 2026 for 1.7.0 through
1.7.2. Revisit the repository choice when benchmark publication is sought,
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
Only a miss on an enrolled model would prompt consideration of a separate Lens
stage. The fixed-score [tests](../../scripts/test_statement_support.py)
exercise both thresholds. Accuracy with a real model remains unmeasured.
See [statement support](../../server/docs/guides/statement-support.md).

## Multi-collection answers

The [input](multi-collection/input.json) fixes the document hits, index pins,
context selection, answer and proposed conflicts. The [expected results](multi-collection/expected.json)
distinguish a reported conflict from a failed verification or an omitted pair.
From `server/`, run
`cargo test --locked -p munarium-server --bin munarium-server frozen_multi_collection_answers`.
This offline check exercises [attribution and quotation verification](../../server/docs/guides/multi-collection.md).
It does not measure conflict detection by a real model.
