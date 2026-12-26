<!-- SPDX-License-Identifier: Apache-2.0 -->
# Munarium 1.7 roadmap

These pages propose the 1.7 changes to Munarium Server, Matrix and Lens.
Each page describes what 1.6 does today, the proposed change and the
decisions still needed. Except where a page records an accepted decision,
nothing here is decided.

For current code and guides, see [server/](../../server/README.md),
[matrix/](../../matrix/README.md) and [lens/](../../lens/README.md). The roadmap
retains links to source revisions reviewed before [consolidation](../monorepo.md).
In work tables, Server, Matrix and Lens refer to these directories.

The pages are grouped below by the value they are most likely to bring to
an enterprise customer, highest first. This ordering is a judgment. It
does not set delivery order: [Code organization](architecture.md) sets the
order of the refactors, and each page lists the dependencies of its work
units.

[Priorities and build sequence](PRIORITIES.md) turns all of these pages
into one recommended build order. It groups every work unit into
milestones and steps, with at most two features built at the same time,
and shows the critical path and the open decisions that would change the
order.

## 1. Answers people trust and use

This is the reason to buy Munarium: cited, verified answers, delivered
where people already work.

| Page | Summary |
|---|---|
| [Core capabilities and MCP tool sets](core.md) | Use cases, MCP tool sets grouped by type of work (no more than seven tools per listing, configured in the console), statement-level answer support, a review queue, answer feedback and retrieval scale. |
| [User-facing experience](askthefilesux.md) | Server capabilities that every end-user application needs: original documents with page locators, intake review, multi-collection answers, answer details and progress, and permission-checked result sharing with evidence, audit logging, configurable expiry (30 days by default) and chat updates. Also proposes a reference web app, embeddable components, Teams and Slack apps, and Office add-ins. |
| [Languages and content types](content.md) | Multilingual retrieval and answers, meeting transcripts with speaker and time citations, tables and forms with cell citations, and images. |

## 2. Connecting enterprise data and AI platforms

The more of the organization's sources and AI tools Munarium reaches, the
more questions it can answer.

| Page | Summary |
|---|---|
| [Matrix connectors](connectors.md) | Covers:<br>• SAP and Dynamics 365 connectors;<br>• shipping the built Graph, Drive and Box connectors;<br>• source permissions carried into Server;<br>• ServiceNow, Salesforce, Jira and Zendesk;<br>• mail and messages. |
| [Integrations with AI platforms and data governance](integrations.md) | Packages for agent frameworks; Microsoft 365 Copilot, Copilot Studio and Foundry Agent Service; Agent2Agent (A2A); and Purview, Collibra and Alation catalogs and sensitivity labels. |
| [Model access](models.md) | Optional Microsoft Foundry model access for Server. |

## 3. Enterprise trust: security, compliance and administration

Security and compliance reviews decide whether a regulated buyer can buy
at all. Together with the pages in group 5 and the lifecycle page, these
hold the thirty enterprise-readiness items accepted on 9 December 2026.

| Page | Summary |
|---|---|
| [Identity and access](identity.md) | Covers:<br>• cloud identity for Server;<br>• cloud service principals for Matrix sources;<br>• direct sign-in for the console;<br>• directory provisioning;<br>• custom roles and two-person approval;<br>• the application credential lifecycle. |
| [Secrets and data protection](data-protection.md) | External secret stores, customer-managed encryption keys, data residency, legal hold and erasure, and FIPS 140 cryptography. |
| [Governance, compliance and supply chain](compliance.md) | Audit export to security monitoring, compliance mapping and security assurance, and supply chain assurance. |
| [Tenants and administration](administration.md) | Tenant lifecycle, configuration as code, and events and webhooks. |

## 4. Adoption and proof of value

These pages shorten the time from first look to a confident purchase:
something working quickly, measured quality and ready-made content for an
industry.

| Page | Summary |
|---|---|
| [First-value onboarding](onboarding.md) | A trial bundle, a setup wizard, authoring in the console, a template library and a hosted sandbox. |
| [Proof of quality](quality.md) | A public, reproducible benchmark against a baseline pipeline; a customer evaluation kit for the customer's own documents; and quality measures in the product. |
| [Industry solution packs](solutions.md) | Packaged templates, evaluation sets, agent templates, reports and connector guidance for one industry, starting with financial services compliance and IT operations. |

## 5. Running at enterprise scale

Large deployments need predictable capacity, recovery and visibility.

| Page | Summary |
|---|---|
| [Scaling](scaling.md) | How each of Server, Matrix and Lens scales today; what can be done now with configuration alone; and the code changes for better scaling. These include read routing, tenant placement, bounded workers, Lens session pools and batching, capacity signals, autoscaling and regional capacity. |
| [ONNX Runtime or Candle in Lens](onnx-v-candle.md) | Whether Lens's CUDA build could drop ONNX Runtime for the Rust Candle framework, loading FP16 safetensors and converting them once at load. Covers pros and cons, how the GPU is still used through Candle's CUDA backend, and the effect on model identity and re-indexing. Recommends a side-by-side evaluation, with Candle for CUDA and ONNX kept for CPU INT8 only if measurements justify it. |
| [Resilience and operations](operations.md) | Qualified high availability and disaster recovery, zero-downtime upgrades, multi-region active-passive deployment, a sizing guide and rate limits and quotas. |
| [Deployment and distribution](deployment.md) | Covers:<br>• several Matrix deployments per Server;<br>• cloud marketplace listings;<br>• Helm charts for Lens and the whole suite;<br>• tested deployment designs;<br>• installation without internet access;<br>• OpenShift;<br>• production settings and external databases in the charts. |
| [Alternative database backends](alt-db.md) | Which database and cloud data platforms could replace PostgreSQL as the backing store. Managed PostgreSQL services work without loss of functionality. SQL Server, Azure SQL, Oracle and MySQL would need a second store implementation. Distributed PostgreSQL-compatible engines are partial. Document stores and data warehouses fit only as sources and export destinations. |
| [Usage reporting and analytics](usage.md) | How well the suite runs, how it is used, how useful its answers are, and what to scale or improve, for business owners and administrators. |
| [Telemetry and logging](telemetry.md) | One log format, one request ID, shared metric conventions and optional OpenTelemetry trace export, across all three products. |

## 6. Automation and continuous improvement

These pages extend Munarium from answering questions to doing governed
work and improving from its own use. They build on the groups above.

| Page | Summary |
|---|---|
| [Agents built on Munarium](agentic.md) | An architecture for autonomous and semi-autonomous agents with narrowed authority, approvals, budgets and frozen evaluations, split into elements that can be selected. Includes agent templates and eight business case scenarios. |
| [Governed learning](learning.md) | Improvements learned from use, each measured against frozen evaluations, approved by a person and reversible. Covers:<br>• evaluation sets that grow;<br>• self-tuning retrieval;<br>• vocabulary learning;<br>• certified answers;<br>• domain-tuned Lens models. |
| [Reporting and business intelligence](reporting.md) | Governed reports written by AI with cited narrative and checked numbers, a governed data service for BI tools, and integrations with Power BI, Tableau, Looker, Qlik, Superset and Grafana. |

## 7. Foundations and product lifecycle

These pages make the other groups cheaper and safer to build, and set the
terms customers plan around.

| Page | Summary |
|---|---|
| [Code organization](architecture.md) | Structural problems in Server, Matrix and Lens that slow change, with a proposal for each. Its [Where 1.7 features live](architecture.md#where-17-features-live) section places every roadmap feature in a repository, crate or module. |
| [Product lifecycle](lifecycle.md) | Covers:<br>• the support and version policy;<br>• the boundary between the open edition and anything offered separately;<br>• console accessibility and translation;<br>• Lens on GPUs in production;<br>• an operator handbook;<br>• a hosted trial. |
| [Operator console](console.md) | Built-in help in the console. |
| [Dependency maintenance](maintenance.md) | The token validation library update. |

The [cloud marketplace analysis](../marketplaces.md) is the detailed
proposal behind the marketplace listings item.

## Additional Server proposals

[AI assurance and governance](ai-assurance-and-governance.md) proposes
citation checks, answer regression tests, permission rehearsals, evidence
exports and decision capture. These five proposals have their own suggested
order and are outside the current 1.7 build sequence.
