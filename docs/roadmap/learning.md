<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Governed learning

Most AI systems either never improve or change without anyone noticing.
Governed learning lets Munarium get better from its own use, with every
improvement measured, reviewed and reversible:

1. The suite proposes a change.
2. It measures the change against frozen evaluations.
3. A person approves it.
4. It can be rolled back.

Nothing changes what readers receive without passing those steps.

Nothing on this page is decided.

## 1.6 today

The mechanisms governed learning needs already exist. What is missing is
the loop that connects them.

| Mechanism | What it gives learning |
|---|---|
| [Frozen evaluation](../../server/docs/guides/frozen-evaluation.md) | Fixed question sets with immutable outcomes |
| Index candidates, shadow comparison and cutover approval ([Lens guide](../../server/docs/guides/lens.md)) | A way to try a change beside the current version and promote it only after review |
| Versioned runbooks and shapes | Every configuration change is a new version |
| The append-only ledger with supersession and disputes | Corrections never overwrite history |
| [Collection vocabularies](../../server/docs/guides/collection-vocabularies.md) | Versioned terms that steer search |

## Principles

1. **Every learned change is a candidate.** It is a new version of
   something that already has versions: an index, a runbook, a
   vocabulary, a model enrollment or a ledger claim. It never edits the
   live version.
2. **Measured before promoted.** A candidate must match or beat the
   current version on the frozen evaluation set, with no loss on any case
   marked critical.
3. **People promote.** Promotion uses the existing cutover and approval
   paths. Learning never promotes itself.
4. **Reversible.** Rolling back is the existing rollback path. Each
   promotion records what it replaced.
5. **Feedback is data, not truth.** User feedback and flags become
   evaluation cases only after a person curates them.
6. **Tenant data stays in the tenant.** Nothing learned from one tenant's
   data is used for another tenant.

## L1 Evaluation sets that grow

**What.** Each collection's evaluation set grows from real use.

**Design.** These become candidate evaluation cases:
- flagged answers;
- resolved disputes;
- unanswered topics from [usage U5](usage.md#u5-answer-usefulness-and-content-gaps);
- questions from the [customer evaluation kit](quality.md#q2-customer-evaluation-kit).

A knowledge owner reviews each case, writes or confirms the expected
answer, and adds it to a new version of the frozen set. Cases can be
marked critical, meaning no candidate may get them wrong.

**Size.** M.

## L2 Self-tuning retrieval

**What.** The suite searches for better retrieval settings for each
collection and proposes them as candidates.

**Design.**
- **What is tuned.** An offline job tries variations of:
  - chunk size and overlap;
  - lexical and semantic fusion weights;
  - rerank depth;
  - filters;
  - vocabulary use.

  It scores each against the collection's frozen set.
- **Output.** The best variation becomes a candidate runbook version or
  index build. It is compared in shadow and promoted by a person.
- **Cost.** The job runs within a budget, and only on collections whose
  owners turn it on.

**Size.** L.

**Depends on.** L1.

## L3 Vocabulary learning

**What.** Learn the organization's synonyms and acronyms from how people
ask.

**Design.** When a question fails and the rephrased question succeeds,
the pair suggests a synonym or acronym. Repeated pairs become vocabulary
proposals with examples, for the collection owner to approve, through
the core [`curation` set](core.md#curation-new).

**Size.** M.

## L4 Content gap loop

**What.** Unanswered topics become curation tasks.

**Design.** Unanswered and poorly supported topics from usage U5 create
curation tasks for the knowledge owner. Once agents exist, the
[knowledge curation template](agentic.md#6-agent-templates) can draft the
missing content for review.

**Size.** S.

**Depends on.** Usage U5.

## L5 Certified answers

**What.** Reuse a reviewed answer for the same question until its evidence
changes.

**Design.**
- **Certifying.** A knowledge owner certifies an answer. The certified
  answer records every evidence ID and claim it used.
- **Reuse.** The same or an equivalent question returns the certified
  answer, marked as certified, with the date it was reviewed. Equivalence
  is decided by a reviewed rule, not by a model alone.
- **Invalidation.** Superseding or disputing any evidence behind the
  answer invalidates it automatically, and the owner is notified.
- **Benefit.** Certified answers are fast, cost no model tokens and are
  consistent.

**Size.** M.

## L6 Domain-tuned Lens models

**What.** Opt-in fine-tuning of Lens's embedding and rerank models on a
tenant's own documents, inside the customer's environment.

**Design.**
- **Training data.** Pairs drawn from the collection and its evaluation
  set, using the same governance as the documents.
- **Where it runs.** A job runs on the customer's own hardware and
  produces a new model artifact with a pinned manifest.
- **Enrolling.** The new model is enrolled through the existing inference
  enrollment, compared in shadow, and promoted only if it beats the
  current model on the frozen set.
- **Data stays put.** No tenant data leaves the deployment.

**Size.** L.

**Depends on.** L1, and Lens's model catalog from [architecture Lens
item 3](architecture.md#3-the-model-family-is-wired-in).

## L7 Agent memory consolidation

**What.** Agents' findings over many runs become well-formed ledger claims.

**Design.** A consolidation step merges repeated agent findings into
claims, with supersession and provenance. It goes through the same review
path as people's claims.

**Size.** M.

**Depends on.** [Agents](agentic.md) and the core `memory` set.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| LR1 | Growing evaluation sets (L1) | Server | M | Core C5 (answer feedback) |
| LR2 | Certified answers (L5) | Server | M | None |
| LR3 | Vocabulary learning (L3) | Server | M | Core C6 (`curation` set) |
| LR4 | Content gap loop (L4) | Server | S | Usage UR7 (U5) |
| LR5 | Self-tuning retrieval (L2) | Server | L | LR1 |
| LR6 | Domain-tuned Lens models (L6) | Lens, Server | L | LR1, [Lens model catalog](architecture.md#3-the-model-family-is-wired-in) |
| LR7 | Agent memory consolidation (L7) | Server | M | Agents AG-01 to AG-05, core C3 (`memory` set) |

## Decisions needed

1. **Who may turn on self-tuning.** **Recommendation:** the collection
   owner, per collection, with a budget.
2. **Equivalent questions for certified answers.** **Recommendation:**
   exact or normalized matches in 1.7. Semantic matching follows only
   after it is measured against frozen cases.
3. **Fine-tuning location.** **Recommendation:** only on the customer's
   own infrastructure, never on a hosted service.
