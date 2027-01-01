<!-- SPDX-License-Identifier: Apache-2.0 -->
# Munarium roadmap: 1.7.0 to 1.7.3

These pages propose changes to Munarium Server, Matrix and Lens after 1.6.
Each page describes what 1.6 does today, the proposed change and the
decisions still needed. The scope covers the open services, clients,
operator tools and reusable APIs. Applications built on those interfaces
have their own release plans. Proposals remain open unless a page records
an accepted decision.

For current code and guides, see [server/](../../server/README.md),
[matrix/](../../matrix/README.md) and [lens/](../../lens/README.md). The roadmap
retains links to source revisions reviewed before [consolidation](../monorepo.md).
In work tables, Server, Matrix and Lens refer to these directories.

## Release plan

[Priorities and release plan](PRIORITIES.md) places the most important work
in four releases, 1.7.0 to 1.7.3, one every two to four weeks. It lists
everything else [for future consideration](PRIORITIES.md#for-future-consideration),
to be planned in more detail after the 1.7.x releases. On 27 December 2026
the maintainer set the cadence and the release numbers, and placed Code Mode
in 1.7. The rest of the plan is a recommendation.

**There is one release, 1.7.0.** It contains the work of all four. On these pages,
1.7.1, 1.7.2 and 1.7.3 are internal stages of that work, not versions to install.

| Release | Theme | Main items |
|---|---|---|
| [1.7.0](PRIORITIES.md#release-170-code-mode-and-mcp-tool-sets) | Code Mode and MCP tool sets | [Code Mode](codemode.md) for tables of up to 100,000 rows, [MCP tool sets](core.md#mcp-tool-sets) and [faster evidence pages](application-apis.md#u7-evidence-row-reads). |
| [1.7.1](PRIORITIES.md#release-171-larger-limits-and-answers-that-show-their-support) | Larger limits and answers that show their support | [Larger limits](limits.md) for questions, answers and evidence pages. [Statement support, metadata filters and answer feedback](core.md#work-units). For applications: [credentials that can be revoked](identity.md#application-credential-lifecycle), a [capability report](operations.md#read-only-capability-report), and original documents with page locators. |
| [1.7.2](PRIORITIES.md#release-172-governed-access-and-reviewed-answers) | Governed access and reviewed answers | [Console sign-in and custom roles](identity.md). [Quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application). A review queue, [certified answers](learning.md) and answers across collections. Larger builds and vocabularies. |
| [1.7.3](PRIORITIES.md#release-173-large-tables-large-documents-and-a-supported-platform) | Large tables, large documents and a supported platform | Streaming storage, larger documents and load-tested limits. Code Mode for 1,000,000 rows. A [support policy](lifecycle.md#support-and-version-policy), typed client models and [audit export](compliance.md#audit-export-to-security-monitoring). |
| After 1.7.x | [For Future Consideration](PRIORITIES.md#for-future-consideration) | Connectors, usage reporting, scaling changes, reporting, agents and the remaining items. They wait for more detailed planning after the 1.7.x releases. None is withdrawn. |

The other pages describe each proposal. The release plan decides its
release.

## Pages by value

The pages are grouped below by the value they are most likely to bring to
an enterprise customer, highest first. This ordering is a judgment. It
does not set delivery order. The [release plan](PRIORITIES.md) does, and
each page lists the dependencies of its work units.

## 1. Answers people trust and use

Applications need attributable answers, current permissions and evidence.

| Page | Summary |
|---|---|
| [Core capabilities and MCP tool sets](core.md) | Use cases, MCP tool sets grouped by type of work (no more than seven tools per listing, configured in the console), statement-level answer support, a review queue, answer feedback and retrieval scale. |
| [Code Mode for read-only evidence](codemode.md) | One MCP tool, `compute_evidence`, that runs a short function written by an agent against one sealed evidence table, in a separate sandbox. Planned for 1.7.0 for tables of up to 100,000 rows, and for 1.7.3 for up to 1,000,000 rows where an operator allows it. Off by default. |
| [APIs for applications](application-apis.md) | Original documents and page locators, intake review, multi-collection answers, progress, [bounded evidence reads](application-apis.md#bounded-evidence-reads), [faster evidence pages](application-apis.md#u7-evidence-row-reads), shape changes and shared results with audited access, configurable expiry (30 days by default) and fresh queries. |
| [Languages and content types](content.md) | Multilingual retrieval and answers, meeting transcripts with speaker and time citations, tables and forms with cell citations, and images. |

## 2. Connecting enterprise data and AI platforms

The more of the organization's sources and AI tools Munarium reaches, the
more questions it can answer.

| Page | Summary |
|---|---|
| [Matrix connectors](connectors.md) | Covers:<br>• SAP and Dynamics 365 connectors;<br>• shipping the built Graph, Drive and Box connectors;<br>• source permissions carried into Server;<br>• ServiceNow, Salesforce, Jira and Zendesk;<br>• mail and messages. |
| [Integrations with AI platforms and data governance](integrations.md) | Packages for agent frameworks; Foundry Agent Service; Agent2Agent (A2A); and Purview, Collibra and Alation catalogs and sensitivity labels. |
| [Model access](models.md) | Optional Microsoft Foundry model access for Server. |

## 3. Enterprise trust: security, compliance and administration

Security and compliance reviews decide whether a regulated buyer can buy
at all. Together with the pages in group 5 and the lifecycle page, these
hold the thirty enterprise-readiness items accepted on 9 December 2026.

| Page | Summary |
|---|---|
| [Identity and access](identity.md) | Covers:<br>• cloud identity for Server;<br>• cloud service principals for Matrix sources;<br>• direct sign-in for the console;<br>• directory provisioning;<br>• custom roles and two-person approval;<br>• delegated access, scheduled work and the application credential lifecycle. |
| [Secrets and data protection](data-protection.md) | External secret stores, customer-managed encryption keys, data residency, legal hold and erasure, and FIPS 140 cryptography. |
| [Governance, compliance and supply chain](compliance.md) | Audit export to security monitoring, compliance mapping and security assurance, and supply chain assurance. |
| [Tenants and administration](administration.md) | Tenant lifecycle, configuration as code, reviewed bundles, consumer requirements and receipts, console navigation and change notifications. |

## 4. Adoption and proof of value

Install the suite locally and measure answer quality on a reproducible trial.

| Page | Summary |
|---|---|
| [First-value onboarding](onboarding.md) | A local trial bundle, operator setup wizard, console authoring and generic templates. |
| [Proof of quality](quality.md) | A public, reproducible benchmark against a baseline pipeline; a reusable evaluation runner for local documents; and quality measures in the product. |

## 5. Running at enterprise scale

Large deployments need predictable capacity, recovery and visibility.

| Page | Summary |
|---|---|
| [Scaling](scaling.md) | How each of Server, Matrix and Lens scales today; what can be done now with configuration alone; and the code changes for better scaling. These include read routing, tenant placement, bounded workers, Lens session pools and batching, capacity signals, autoscaling and regional capacity. |
| [Server limits](limits.md) | Every main built-in limit on documents, builds, answers, evidence and requests, with much larger proposed values that operators can set. Covers streaming uploads, memory budgets and clear refusals. New defaults are planned for 1.7.1 and 1.7.2, and streaming storage and load-tested ceilings for 1.7.3. |
| [ONNX Runtime or Candle in Lens](onnx-v-candle.md) | Whether Lens's CUDA build could drop ONNX Runtime for the Rust Candle framework, loading FP16 safetensors and converting them once at load. Covers pros and cons, how the GPU is still used through Candle's CUDA backend, and the effect on model identity and re-indexing. Recommends a side-by-side evaluation, with Candle for CUDA and ONNX kept for CPU INT8 only if measurements justify it. |
| [Resilience and operations](operations.md) | Qualified high availability, installation identity and recovery checks, [capability definitions and verification](operations.md#capability-definitions-and-verification), read-only reports, upgrade preflight, multi-region deployment, sizing and quotas. |
| [Deployment and distribution](deployment.md) | Several Matrix deployments per Server, cloud marketplace listings, Helm charts for Lens and the suite, tested deployment designs, a [dedicated suite per tenant](deployment.md#dedicated-suite-per-tenant), offline installation, OpenShift, production settings and external databases. |
| [Alternative database backends](alt-db.md) | Which database and cloud data platforms could replace PostgreSQL as the backing store. Managed PostgreSQL services work without loss of functionality. SQL Server, Azure SQL, Oracle and MySQL would need a second store implementation. Distributed PostgreSQL-compatible engines are partial. Document stores and data warehouses fit only as sources and export destinations. |
| [Usage reporting and analytics](usage.md) | Scoped aggregates, usefulness measures, operator diagnostics, costs and governed usage datasets. |
| [Telemetry and logging](telemetry.md) | One log format, request correlation, shared metrics, optional OpenTelemetry trace export and [deployment checks](telemetry.md#7-checking-a-deployment-with-other-services) across all three products. See also [operator diagnostics and support exports](usage.md#u9-operator-diagnostics). |

## 6. Automation and continuous improvement

These pages extend Munarium from answering questions to doing governed
work and improving from its own use. They build on the groups above.

| Page | Summary |
|---|---|
| [Agents built on Munarium](agentic.md) | An architecture for autonomous and semi-autonomous agents with narrowed authority, approvals, budgets and frozen evaluations, split into elements that can be selected. Includes operator templates for evaluation, source stewardship and triage. |
| [Governed learning](learning.md) | Improvements learned from use, each measured against frozen evaluations, approved by a person and reversible. Covers:<br>• evaluation sets that grow;<br>• self-tuning retrieval;<br>• vocabulary learning;<br>• certified answers;<br>• domain-tuned Lens models. |
| [Reporting and business intelligence](reporting.md) | Governed report records, checked numbers, cited explanations, protected results, data feeds and Matrix semantic adapters. |

## 7. Foundations and product lifecycle

These pages make the other groups cheaper and safer to build, and set the
terms customers plan around.

| Page | Summary |
|---|---|
| [Code organization](architecture.md) | Structural problems in Server, Matrix and Lens that slow change, with a proposal for each. Its [Where roadmap features live](architecture.md#where-roadmap-features-live) section places every roadmap feature in a repository, crate or module. |
| [Product lifecycle](lifecycle.md) | Support and version policy, [release evidence for independent consumers](lifecycle.md#release-evidence-for-independent-consumers), the open edition boundary, console accessibility and translation, Lens on GPUs and an operator handbook. |
| [Operator console](console.md) | Built-in help in the console. |
| [Dependency maintenance](maintenance.md) | The token validation library update. |

The [cloud marketplace analysis](../marketplaces.md) is the detailed
proposal behind the marketplace listings item.

## Additional Server proposals

[AI assurance and governance](ai-assurance-and-governance.md) proposes
citation checks, answer regression tests, permission rehearsals, evidence
and verifiable evidence exports. These proposals are listed
[for future consideration](PRIORITIES.md#proposals-without-work-units).
