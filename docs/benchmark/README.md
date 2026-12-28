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

## Comparison scope and first frozen run

QA2 would compare Server with one basic retrieval-and-generation pipeline.
Apply the same caller permissions before either arm retrieves or builds context.
Freeze one simple retrieval recipe with the document representation, chunking,
ranking, top-k, deterministic tie order, and context budget. Pass its ranked
evidence to the same version of the generation model under the same generation
and token settings. Give both arms the same document bytes, logical paths,
questions, permissions, and measurement boundaries. Record any pipeline
differences that remain. This comparison names no products and is specified
here for future implementation. The existing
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
authorize its run and publication before publishing measurements. QA2 pipeline
implementation, C11 statement support, and QA4 execution and publication remain
separate work. [Recorded roadmap decision](../roadmap/quality.md#decisions-needed)
