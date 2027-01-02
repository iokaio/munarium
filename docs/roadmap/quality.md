<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Proof of quality

Munarium's claims are that every answer is cited, every number is
verified, and nothing unsupported is presented as fact. Buyers believe
measured, reproducible evidence more than feature lists. This page
proposes how to publish that evidence, and how a customer can produce the
same evidence on their own documents during a trial.

Nothing on this page is decided.

## 1.6 today

- **Frozen evaluation.** Frozen manifests, immutable outcomes and a
  retrieval-quality runner exist
  ([frozen evaluation](../../server/docs/guides/frozen-evaluation.md)).
- **Governance lab.** A runnable lab builds a disposable Server, a corpus
  slice and an answer key held by a grader ([lab](../lab/README.md)).
- **Integration pilot.** The Matrix, Server and Lens pilot compares
  Server's built-in local embedder and Lens semantic retrieval with a
  [recorded run](../lab/integration/RECORDED-RUN.md), and states its limits.
- **Nothing published.** No public benchmark, comparison with other
  approaches or customer evaluation kit exists.

## Q1 Public benchmark

**What.** A published, reproducible benchmark of answer quality, with the
data, scripts and results anyone can re-run.

**Design.**
- **Corpora.** Public corpora with known answers:
  - a policy and regulation set;
  - a technical manual set;
  - a structured set with questions whose answers are numbers from tables.
- **Measures:**

  | Measure | Meaning |
  |---|---|
  | Citation accuracy | Share of citations that support the statement they are attached to |
  | Supported statements | Share of answer statements with supporting evidence |
  | Unsupported numbers | Share of answers stating a number that is not in the evidence |
  | Correct refusals | Share of unanswerable questions where the system says it cannot answer |
  | Answer correctness | Graded against an answer key held outside the corpus |
  | Latency and cost | p50 and p95 latency, and tokens per answer |

- **Comparison.** The same questions are run through a basic
  retrieval-augmented generation pipeline using the same model and
  documents, so the difference comes from Munarium's design, not the
  model.
- **Re-runs.** Results are published with each minor release, with model
  versions, settings and the date. Failed and skipped cases are reported.
- **Grading.** A deterministic grader where possible. Where a model or
  person grades, the grading rules and agreement rates are published.

**Size.** M to set up, S per release.

## Q2 Frozen evaluation runner

**What.** A reusable evaluation runner for a collection and a local
question set. Expose the same results to operators and authorized clients.

**Design.**
- **Inputs.** An operator:
  1. chooses a collection;
  2. writes 30 to 100 questions with expected answers, or has subject
     experts grade answers afterwards;
  3. runs the evaluation.
- **Answer keys.** Kept outside the corpus and the searchable prefixes,
  following the existing lab rules.
- **Output.** Return the benchmark measures, failed questions and
  authorized evidence references as a structured result. Preserve
  refusals and missing evidence for comparison.
- **Running it.** Run it in the console, or locally with the command line if
  the answer keys must stay outside Server.
- **Reuse.** Its question set becomes the starting evaluation set for
  [governed learning](learning.md).

**Size.** M.

**1.7.2 progress.** The [runbook planner](../../server/docs/guides/console.md#plan-a-frozen-evaluation)
shows a model call bound and commands for the selected version.
[mmctl eval](../../server/docs/guides/evaluation-cli.md)
runs a local set through fresh sessions, checks visible index versions, reports
measures and accepts separate expert grades. A small set measures only that
set. Follow progress in the terminal and read the HTML report offline.
The [console](../../server/docs/guides/console-evaluations.md) also starts a
run on Server and shows its results. Server then stores the expected answers in
one PostgreSQL table, outside sources, indexes, prompts and sessions. `mmctl`
remains the way without keys in Server. Measurements with a real model are
open.

## Q3 Quality in the product

**What.** Show the same quality measures for a live deployment.

**Design.** The supported-statement and refusal measures appear in the
[usage reports](usage.md#u5-answer-usefulness-and-content-gaps), so quality
is monitored after the trial, not only measured once.

**Size.** Covered by usage U5.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| QA1 | Benchmark corpora, answer keys and grader (Q1) | This repository through 1.7.2 | M | None |
| QA2 | Baseline retrieval pipeline for comparison (Q1), available offline | This repository through 1.7.2, reconsider `munarium-bench` at publication | S | QA1 |
| QA3 | Frozen evaluation runner, operator console and CLI (Q2) | Server | M | Core C11 for statement support |
| QA4 | Release benchmark run and publication (Q1) | `munarium-bench` | S per release | QA1, QA2 |

## Decisions needed

1. **Where the benchmark lives.** **Recommendation:** a separate public
   `munarium-bench` repository, so its corpora and results do not enlarge the
   product repositories, and so others can contribute systems to compare.
   **Decided 27 December 2026:** in this repository for 1.7.0 to 1.7.2. A
   separate repository is considered again when publication is sought.
2. **Comparison with named products.** **Recommendation:** compare only
   with a documented baseline pipeline, not with named commercial
   products. **Decided 27 December 2026:** as recommended.
