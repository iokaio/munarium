<!-- SPDX-License-Identifier: Apache-2.0 -->
# Assurance and governance services

These four Server proposals are listed
[for future consideration](PRIORITIES.md#proposals-without-work-units).
They supply checks, records and portable evidence for any authorized client.
Review existing capabilities before adding endpoints. The [ledger and review
queue](core.md#review-queue-for-disputes-findings-and-proposals) propose
support for general claim proposals, named decisions, disputes and supersession.
Applications choose how to identify candidates in documents.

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
- A machine-readable comparison linked to the approval record

**Leave out for now.** Scoring writing quality, and automatic promotion. A person still approves the release.

**Builds on.** Versioned runbooks, which are already built beside the active version and published through attributed approval. The report becomes evidence for that approval.

**Done when**

- A deliberately removed source causes a failure
- Two runs with no changes produce no retrieval differences
- The approval record links to the exact report

**Risk.** Model wording varies between runs. Gate on citations and refusals first, and treat text differences as information only.

**Confirm.** Matrix already turns verified questions into regression tests. Reuse that format if it suits document questions.

## 3. Permission Rehearsal

**Problem.** Access rules can look right in configuration and still leak in practice. A leak can stop an enterprise AI rollout.

**What it does.** Runs the same questions as several test identities, then shows which sources each one could reach. Unexpected access is a failure. So is an unexpected denial.

**First release**

- Test identities for reader, operator, outsider and AI agent
- An expected-access table for each collection
- Per-role expected and observed results
- A command that runs before launch and after each upgrade

**Leave out for now.** Impersonating real employees. Use dedicated test identities only.

**Builds on.** Tenant and role mapping, revocable sessions and Entra ID sign-on, plus the question packs from feature 2.

**Done when**

- A planted over-permission is caught
- Revoked access is confirmed as revoked within a stated time
- Refusal messages do not reveal that a restricted document exists

**Risk.** Passing shows only that the tested cases behaved. The report should state its coverage.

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
- An offline checker and a manifest of included and missing records

**Leave out for now.** Bulk export and direct connections to e-discovery systems.

**Builds on.** Point-in-time pins, retrieval provenance and the append-only ledger.

**Done when**

- Changing one character in the file makes the check fail
- The checker works with no network connection
- The manifest identifies missing records without access to a live service

**Risk.** The file can carry sensitive text out of the system. Exports need their own permission, a log entry and an option to include hashes without passages.

**Wording rule.** It shows what the system used. It does not prove the answer is true or make a system compliant.

**Confirm.** Check the repository for an existing export feature.

## Shared groundwork

- **Question packs:** one format for features 2 and 3
- **Retrieval ID:** a stable reference to what was served, used by features 1, 2 and 4
- **Result format:** return machine-readable outcomes, coverage and
  reasons for each check. Preserve the evidence needed to reproduce it.
