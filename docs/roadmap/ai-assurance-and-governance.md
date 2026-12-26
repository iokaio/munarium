# Munarium: proposed roadmap features

Five small features for enterprise teams running applied AI on governed records. They are listed in suggested build order.

These are proposals based on Ioka's public pages, read on 25 December 2026. Sizes are relative estimates, not schedules. Items marked **Confirm** depend on something the public pages did not settle.

| Order | Feature | Component | Size | Main buyer |
|---|---|---|---|---|
| 1 | Citation Gate | Server | Small | AI application owners |
| 2 | Answer Regression Gate | Server | Medium | AI platform teams |
| 3 | Permission Rehearsal | Server | Small | Security and identity teams |
| 4 | Evidence Pack | Server | Small | Audit, legal and compliance |
| 5 | Decision Capture | Server | Small to medium | Architecture and governance groups |

Features 1 to 3 could ship together as an "AI release assurance" set: check each answer, check each release, check each role.

---

## 1. Citation Gate

**Problem.** A model can cite a document it was never shown. The answer looks well sourced, and a reader has no quick way to tell.

**What it does.** Checks an answer's citations before the answer reaches the user. For each one, it asks:

- Was this passage served to the model for this request?
- Does the passage hash match the stored source?
- Has the source been superseded or withdrawn?
- Is the caller still allowed to see it?

It returns pass, warn or block, with a machine-readable reason for each citation.

**First release**

- One Server API call that takes an answer, its citations and a retrieval ID
- Per-collection settings for warn or block
- A log entry for every blocked answer

**Leave out for now.** Judging whether the passage supports the claim. That is a harder, probabilistic problem and should not be mixed with exact checks.

**Builds on.** Server's retrieval provenance, immutable index versions and access controls.

**Done when**

- A citation to an unserved document is always caught in the test set
- A citation to a superseded source is flagged with its replacement
- Added delay is measured and published

**Risk.** Buyers may read "pass" as "true." The interface should say "citation verified," never "answer verified."

**Confirm.** Server 1.4 added repaired-answer checks. Establish what those already cover, then extend them rather than duplicate them.

**Later.** A standalone version for retrieval apps that do not use Munarium. It would need its own record of what was served.

---

## 2. Answer Regression Gate

**Problem.** Changing a model, runbook or index can quietly change answers. Teams often find out from users.

**What it does.** Runs a fixed question set against the current and proposed versions, then reports what changed:

- Citations gained, lost or replaced
- Refusals that became answers, and answers that became refusals
- Expected sources no longer retrieved
- Token use and response time

**First release**

- A question-pack file with expected sources and expected refusals
- A command that compares two versions and returns a pass or fail code for CI
- A readable report for the person approving the release

**Leave out for now.** Scoring writing quality, and automatic promotion. A person still approves the release.

**Builds on.** Versioned runbooks, which are already built beside the active version and published through attributed approval. The report becomes evidence for that approval.

**Done when**

- A deliberately removed source causes a failure
- Two runs with no changes produce no retrieval differences
- The approval record links to the exact report

**Risk.** Model wording varies between runs. Gate on citations and refusals first, and treat text differences as information only.

**Confirm.** Matrix already turns verified questions into regression tests. Reuse that format if it suits document questions.

**Why now.** Ioka's Server page lists the lack of an automatic release-comparison engine as a current limitation.

---

## 3. Permission Rehearsal

**Problem.** Access rules can look right in configuration and still leak in practice. A leak can stop an enterprise AI rollout.

**What it does.** Runs the same questions as several test identities, then shows which sources each one could reach. Unexpected access is a failure. So is an unexpected denial.

**First release**

- Test identities for reader, operator, outsider and AI agent
- An expected-access table for each collection
- A side-by-side report by role
- A command that runs before launch and after each upgrade

**Leave out for now.** Impersonating real employees. Use dedicated test identities only.

**Builds on.** Tenant and role mapping, revocable sessions and Entra ID sign-on, plus the question packs from feature 2.

**Done when**

- A planted over-permission is caught
- Revoked access is confirmed as revoked within a stated time
- Refusal messages do not reveal that a restricted document exists

**Risk.** Passing shows only that the tested cases behaved. The report should state its coverage.

**Why now.** Ioka's multi-agent paper reports that authorization defects shipped in 1.5.2 and were fixed in 1.5.3. It also says live Entra ID runs exposed problems a mock had missed, so this should run against a real identity provider.

---

## 4. Evidence Pack

**Problem.** Months later, an auditor or lawyer asks what an answer was based on. A screenshot is not enough, and giving them system access is slow.

**What it does.** Exports one answer as a portable file containing:

- The question, answer and time
- Cited passages with source hashes
- Index version, ledger position and runbook version
- The role under which access was granted
- Known gaps, such as a missing approval record

A small offline checker confirms the file has not been altered.

**First release**

- Export from the operator console and the API
- One documented, signed file format
- An offline checker and a printable summary

**Leave out for now.** Bulk export and direct connections to e-discovery systems.

**Builds on.** Point-in-time pins, retrieval provenance and the append-only ledger.

**Done when**

- Changing one character in the file makes the check fail
- The checker works with no network connection
- Someone outside the project can follow the printed summary

**Risk.** The file can carry sensitive text out of the system. Exports need their own permission, a log entry and an option to include hashes without passages.

**Wording rule.** It shows what the system used. It does not prove the answer is true or make a system compliant.

**Confirm.** Check the repository for an existing export feature.

---

## 5. Decision Capture

**Problem.** Decisions sit in design documents and meeting notes. When people leave, the reasons go too, and AI tools treat old and current decisions alike.

**What it does.** Finds likely decisions in documents already in a governed collection and proposes each one as a ledger claim. A reviewer accepts, edits or rejects it. A conflict with an accepted decision becomes a recorded dispute.

**First release**

- Markdown and Word documents that follow a recognizable decision format
- A review queue showing the original passage beside the proposed claim
- Fields for owner, date, status and what it replaces

**Leave out for now.** Chat messages and meeting transcripts, where decisions are ambiguous and privacy concerns are higher.

**Builds on.** The append-only fact ledger, deterministic write gates and recorded disputes.

**Done when**

- Nothing enters the ledger without a named reviewer
- Every claim links to its source passage
- A replaced decision stays visible as history

**Risk.** Too many weak proposals will exhaust reviewers. Start with strict matching and track the acceptance rate.

**AIRK link (optional).** AIRK already extracts decisions from local documents. It could export candidates for this queue, but Munarium should own review and acceptance.

---

## Shared groundwork

- **Question packs:** one format for features 2 and 3
- **Retrieval ID:** a stable reference to what was served, used by features 1, 2 and 4
- **Report style:** one layout for pass, warn and fail, so approvers learn it once

## Open questions

1. Which features belong in the Apache-2.0 Server, and which in Munarium Enterprise?
2. Does the planned Governance Platform already include any of these?
3. Which feature would current evaluation customers use first?

The Munarium GitHub README and the Lens page could not be read for this work. Check both for overlap before committing.

## Sources

- [Munarium Server](https://ioka.io/server)
- [Munarium Matrix](https://ioka.io/matrix)
- [Munarium suite](https://ioka.io/suite)
- [Whitepaper list](https://ioka.io/whitepapers), including *The Citation Never Read* and *Prove What Your AI Knew*
- [Multi-Provider AI Agents in Practice](https://ioka.io/whitepapers/multi-provider-ai-agents-in-practice)
- [Governance Platform business guide](https://ioka.io/whitepapers/munarium-governance-platform-business-guide)
