<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Industry solution packs

A solution pack packages what a team in one industry needs to get value
quickly:
- templates;
- evaluation sets;
- agent templates;
- report definitions;
- connector guidance;
- a deployment checklist.

Packs turn the suite's general capabilities into answers to specific
business problems, which is what buyers in regulated industries look for.

Nothing on this page is decided.

## 1.6 today

There are no packs. The pieces they would build on are in other parts of
the roadmap:
- the [template library](onboarding.md#o4-template-library);
- [agent templates](agentic.md#6-agent-templates) and the [business case
  scenarios](agentic.md#8-conceptual-business-case-scenarios);
- [report definitions](reporting.md#r1-governed-report-definitions);
- the [customer evaluation kit](quality.md#q2-customer-evaluation-kit).

## What a pack contains

| Part | Example for financial services compliance |
|---|---|
| Shape and runbook templates | Policy handbook, regulatory update, control library |
| Evaluation set | Fictional questions with expected answers and critical cases |
| Agent templates | Regulatory change curation (T1), compliance review (T3) |
| Report definitions | Monthly control evidence report, regulatory change log |
| Connector guidance | Which sources to connect, and how to map their permissions |
| MCP tool sets | Suggested sets for analysts and auditors |
| Deployment checklist | Data residency, legal hold, audit export and retention settings to review |
| Sample data | A fictional corpus for trials |

## Proposed packs

| Pack | Main use cases | Business cases |
|---|---|---|
| Financial services compliance | Regulatory change, control evidence, policy questions | [BC1](agentic.md#bc1-regulatory-change-at-a-retail-bank) |
| Life sciences quality | Procedure versions in force, inspection readiness, deviation evidence | [BC7](agentic.md#bc7-audit-readiness-for-pharmaceutical-quality) |
| Healthcare operations | Clinical procedures and policies across sites | [BC3](agentic.md#bc3-clinical-procedure-knowledge-in-a-hospital-network) |
| Procurement and contracts | Contract obligations, supplier terms against orders | [BC2](agentic.md#bc2-supplier-contract-obligations-at-a-manufacturer) |
| IT and service operations | Runbooks, incident knowledge, support articles | [BC4](agentic.md#bc4-it-operations-knowledge-at-a-software-company), [BC8](agentic.md#bc8-support-knowledge-from-resolved-cases-at-a-retailer) |
| Insurance claims | Guideline questions, guideline change quality | [BC5](agentic.md#bc5-claims-guidelines-at-an-insurer) |
| Public sector records | Evidence packs for records requests, policy questions | None yet |

## Design

- **Format.** A pack is a versioned [configuration bundle](administration.md#configuration-as-code)
  plus documents. Installing a pack creates ordinary definitions that go
  through the usual validation and approval.
- **Compatibility.** Packs state the Server, Matrix and Lens versions they
  were tested with, and each pack's evaluation set must pass on those
  versions before release.
- **Content.** Pack content is fictional or openly licensed. Packs never
  contain customer material.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| SP1 | Pack format and installer | Server | S | Configuration as code |
| SP2 | First two packs: financial services compliance and IT operations | New `munarium-solutions` repository | M each | SP1, onboarding OB2 (template library), agent templates |
| SP3 | Further packs | `munarium-solutions` | M each | SP2 |

## Decisions needed

1. **Open or separate.** Are packs part of the open suite?
   **Recommendation:** the pack format and one or two reference packs are
   open. Deeper industry packs can be offered separately; see the
   [edition boundary](lifecycle.md#edition-and-licensing-boundary).
2. **First packs.** **Recommendation:** financial services compliance and
   IT operations. One serves the most regulated buyer, and the other the
   most common internal use.
