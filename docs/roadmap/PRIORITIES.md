<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap priorities and release plan: 1.7.0 to 1.7.3

On 27 December 2026 the maintainer set three things. [Code Mode](codemode.md)
is part of 1.7. A new release ships every two to four weeks. The next four
releases are numbered 1.7.0, 1.7.1, 1.7.2 and 1.7.3, and everything else waits
for more detailed planning after them.

**Since 1 January 2027 there is one release, 1.7.0, with the work of all four.**
1.7.1, 1.7.2 and 1.7.3 are internal stages and not versions to install. The
plan below keeps their numbers, and with them the codes of the features.

The rest of this page is a recommendation built on those points. It places the
most important work in the four 1.7.x releases and lists everything else under
[For Future Consideration](#for-future-consideration). It also allows for
[applications built on the published interfaces](#what-an-application-can-build-on-release-by-release)
while these releases are under way. Accepted decisions
recorded on the source pages remain in force.

| Release | Theme | What a user or operator gets | Features | Points |
|---|---|---|---:|---:|
| [1.7.0](#release-170-code-mode-and-mcp-tool-sets) | Code Mode and MCP tool sets | An agent gets an answer from a table of up to 100,000 rows in two calls. Operators group MCP tools into sets. Evidence pages are faster and complete. | 13 | 25.5 |
| [1.7.1](#release-171-larger-limits-and-answers-that-show-their-support) | Larger limits and answers that show their support | Larger questions, answers and evidence pages, with every limit listed in one place. Each statement in an answer is checked against its sources. Applications get credentials that can be revoked, a report of what an installation supports, and original documents. | 15 | 26 |
| [1.7.2](#release-172-governed-access-and-reviewed-answers) | Governed access and reviewed answers | Quotas, console sign-in, custom roles, a review queue, certified answers, and larger builds and vocabularies. | 14 | 26 |
| [1.7.3](#release-173-large-tables-large-documents-and-a-supported-platform) | Large tables, large documents and a supported platform | Streaming uploads, larger documents, Code Mode for 1,000,000 rows, load-tested limits, a support policy, typed client models and audit export. | 9 | 26 |
| [After 1.7.x](#for-future-consideration) | For Future Consideration | Everything else. It waits for more detailed planning after the 1.7.x releases. Nothing is withdrawn. | 178 | Not counted |

This is a planning page. No feature, qualification, benchmark, outside
assessment or release is shown as completed by its place here. No entry
authorizes a paid run, a publication or a deployment.

## How to read this page

A **feature** is one work unit, or a small bundle of closely related units from
one page. Its cell names every unit ID it includes. The linked source page owns
the feature's scope and acceptance checks.

Each release has **two lanes**, A and B. A lane builds one feature at a time,
in the order listed. A feature starts when its lane is free and everything
under "Needs" is finished. There is never a third active feature.

A scheduled feature has a **code** made of its release, lane and position:
**1.7.1-B3** is the third feature in lane B of release 1.7.1. Features under For
Future Consideration have codes from **F1** upward. Those codes exist only so
that "Needs" can point to them. They set no order.

**Sizes** are the source pages' own estimates: S is a bounded local change, M a
coordinated feature, and L a storage, consistency or cross-product change. The
sources give no durations. To compare releases, this page counts **S as 1
point, M as 2 and L as 4**. A range counts as its midpoint, and a bundle as the
sum of its parts.

**D** marks an open decision, or a decision record to write first. **E** marks
an outside dependency, such as an approved environment, a budget or a published
release. "Optional" means select the item only for the stated need.
"Unnumbered" means the source gives the proposal no work-unit ID. "Not sized"
means the source gives no estimate.

Terms used below: business intelligence (**BI**); Model Context Protocol (**MCP**);
OpenID Connect (**OIDC**, user sign-in); Container Storage Interface (**CSI**, used
for secret mounts); Web Content Accessibility Guidelines (**WCAG**);
high availability/disaster recovery (**HA/DR**); Agent2Agent (**A2A**, an agent
interoperability protocol); and Federal Information Processing Standards
(**FIPS**, here the cryptographic validation standard). An application programming
interface (**API**) is consumed by a software development kit (**SDK**) or
command-line interface (**CLI**). Transport Layer Security (**TLS**) protects
connections. A Helm chart is a Kubernetes deployment package.

The plan covers the public services, clients and operator tools. Existing
interfaces were checked against Server `476786b`. The earlier service analysis
used Server `dd60da0`. Matrix connector coverage was inspected at
[`6c8468c50235b74212408c44ecb193dc8b8a7e1d`](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/adapters/document-sources.md#connector-coverage).
This plan is not evidence of new connector or production qualification.

**This page decides the release.** The other roadmap pages describe each
proposal without naming a release, except Code Mode and Server limits.

## How the releases were chosen

1. **Every release ships something a user or operator can see.** A refactor
   enters a release only when a feature in the four releases edits that code.
2. **Code Mode leads.** 1.7.0 holds Code Mode and what it needs: evidence paging
   and MCP tool sets. The large profile follows in 1.7.3, when streaming storage
   exists.
3. **Larger limits come next.** New defaults arrive in 1.7.1. Streaming storage,
   larger documents and the load tests that open the ceilings arrive in 1.7.3.
4. **Value order after that.** The [README](README.md) ranks the pages by
   value to an enterprise customer. Answers people trust come first, then
   governed access.
5. **A feature is ready when its own source page says so.** The earlier build
   sequence added cautious ordering of its own. This plan keeps a prerequisite
   only where the source page states it, or where two features edit the same
   code. [What this plan changes](#what-this-plan-changes) lists the cost.
6. **No release waits on an outside party.** Work that needs an approved test
   tenant, a paid environment or an outside assessor is under For Future
   Consideration until that dependency is available.
7. **A release fits two lanes for about three weeks.** Each release is planned
   at 25 to 26 points. This assumes one lane finishes about four points a
   week: an S in a day, an M in two to three days, an L in a week. That is an
   assumption, not a measurement. 1.6.0 moved faster, but it was console work
   with no outside dependency.
8. **An interface that applications build on comes early.** Applications are
   built on the published interfaces while these releases are under way. An
   application team builds its access layer and its evidence views once, so
   the interfaces those depend on are placed in 1.7.1, ahead of features that
   only add to an existing interface.
   [What an application can build on](#what-an-application-can-build-on-release-by-release)
   lists them by release.

**Check the pace after 1.7.0.** Compare the points planned with the weeks taken.
If 1.7.0 takes more than four weeks, cut each later release by the same ratio
and move its last features to the next release. If it takes less than two
weeks, the later releases can ship sooner. Do not pull in work from
[For Future Consideration](#for-future-consideration): it waits for the
planning after 1.7.x.

## Categories

Priorities describe value and urgency. Dependencies and size decide the
release. P4 is the conditional tail within any category.

| Category | Priority | Roadmap items and reason |
|---|---|---|
| Foundations and refactors | P1 | [Architecture](architecture.md), [maintenance](maintenance.md) and [telemetry](telemetry.md). Stable boundaries, contracts and measurements reduce rework across the plan. |
| Trust and administration | P1 | [Identity](identity.md), [data protection](data-protection.md), [compliance](compliance.md), [administration](administration.md) and [lifecycle](lifecycle.md). These determine whether enterprise access, review and retention requirements can be met. |
| Answers and application APIs | P1 | [Core](core.md), [application APIs](application-apis.md), [Code Mode](codemode.md), [content](content.md) and [console help](console.md). Supported answers, usable citations and review make the product useful; uncommon content types can follow. Code Mode is a maintainer priority for 1.7.0. |
| Adoption and proof | P1 | [Onboarding](onboarding.md) and [quality](quality.md). Validate a local trial and a reproducible evaluation before making quality claims. |
| Data and integrations | P2 | [Connectors](connectors.md), [integrations](integrations.md), [model access](models.md) and [reporting](reporting.md). Prioritize existing document connectors and governed access, then broader systems and governed feeds. |
| Scale and operations | P2 | [Scaling](scaling.md), [Server limits](limits.md), [operations](operations.md), [deployment](deployment.md), [usage](usage.md), [alternative databases](alt-db.md) and [Lens runtime choice](onnx-v-candle.md). Measure first; add complexity only where capacity or deployment requirements justify it. Larger limits are the exception: they start in 1.7.1. |
| Automation and learning | P3 | [Agents](agentic.md) and [learning](learning.md). Build on identity, review, budgets and evaluation; higher autonomy and model tuning belong after those controls. |

The [README](README.md) says the trust and administration, scale and operations,
and lifecycle pages hold the thirty enterprise-readiness items accepted on
9 December 2026. That status is preserved. An accepted item listed under For
Future Consideration is still accepted. It waits for the planning after
1.7.x.

## Release 1.7.0: Code Mode and MCP tool sets

**25.5 points:** 12.5 in lane A and 13 in lane B. With the waits between lanes, the longer lane runs to 13 points, a little over three weeks at the assumed pace.

**What ships**

- **Evidence pages** that are faster, larger and correct, client libraries that refuse an incomplete page, and a count of how often agents read whole tables (UX11 to UX13).
- **MCP tool sets:** a versioned tool catalog, routes and set claims, and the console Tool sets page (C1, C1a).
- **Code Mode, standard profile:** the `compute_evidence` tool for tables of up to 100,000 rows, in a separate compute worker. The default Server build includes the tool and its connection to the worker. Tenants start with the tool off (CM1 to CM7).
- **Groundwork for 1.7.1:** typed Server settings, and the benchmark corpus with its answer keys and grader (QA1).

**Lane A.** Server: the evidence API, the MCP endpoint and the console.

| Code | Feature, units and size | Needs | Points |
|---|---|---|---:|
| 1.7.0-A1 | [Faster, larger and correct evidence pages](application-apis.md#u7-evidence-row-reads)<br>`UX11` · M<br>**D: compatibility of returning null values** | — | 2 |
| 1.7.0-A2 | [Versioned MCP tool catalog, sets, routes and claims](core.md#work-units)<br>`C1` · M<br>**D: record/export shared semantics before consumer code** | — | 2 |
| 1.7.0-A3 | [Console Tool sets editor and credential preview](core.md#work-units)<br>`C1a` · M | 1.7.0-A2 | 2 |
| 1.7.0-A4 | [Typed Server settings and role enum](architecture.md#5-settings-are-strings-read-anywhere)<br>Unnumbered · S to M | — | 1.5 |
| 1.7.0-A5 | [The `compute_evidence` tool: describe, run, checks, completion record and stored programs](codemode.md#work-units)<br>`CM5` · M | 1.7.0-A1, 1.7.0-A2, 1.7.0-B3 | 2 |
| 1.7.0-A6 | [On/off switch and the `evidence` tool set](codemode.md#work-units)<br>`CM6` · S | 1.7.0-A3, 1.7.0-A5 | 1 |
| 1.7.0-A7 | [Benchmark corpus, answer keys and grader](quality.md#work-units)<br>`QA1` · M<br>**D: benchmark repository and baseline scope** | — | 2 |

**Lane B.** The compute worker, which is a new binary and image; then client libraries and the evaluation.

| Code | Feature, units and size | Needs | Points |
|---|---|---|---:|
| 1.7.0-B1 | [Decision record: the exception for agent-written code, the scope, the tool set and the result contract](codemode.md#work-units)<br>`CM1` · S<br>**D: record before any Code Mode code** | — | 1 |
| 1.7.0-B2 | [Worker trial: interpreter, limits, repeatable results and isolation in Kubernetes](codemode.md#work-units)<br>`CM2` · M<br>**D: interpreter build** | 1.7.0-B1 | 2 |
| 1.7.0-B3 | [Compute worker: image, supervisor, private connection and chart](codemode.md#work-units)<br>`CM3` · L | 1.7.0-B2 | 4 |
| 1.7.0-B4 | [Independent containment review](codemode.md#work-units)<br>`CM4` · M<br>**Must pass before the tool can be enabled in a release** | 1.7.0-B3 | 2 |
| 1.7.0-B5 | [Complete-page checks in the clients, and a count of whole-table reads](application-apis.md#u7-evidence-row-reads)<br>`UX12` · S; `UX13` · S | 1.7.0-A1 | 2 |
| 1.7.0-B6 | [Agent accuracy evaluation and client qualification](codemode.md#work-units)<br>`CM7` · M<br>**Must pass before the tool can be enabled in a release** | 1.7.0-A5, 1.7.0-A6 | 2 |

**Release checks**

- The acceptance checks for [evidence row reads](application-apis.md#u7-evidence-row-reads) and [tool sets](core.md#work-units) pass.
- The Code Mode [acceptance tests](codemode.md#acceptance-tests) pass. The final image must pass the containment review (CM4), the second safety review and the accuracy evaluation (CM7).
- Code Mode is the reason for this release, so this page recommends waiting for both reviews and CM7. Shipping 1.7.0 without the tool instead is the maintainer's decision.

Code Mode ships before tenant quotas exist. In 1.7.0 one credential may run one program at a time. Quotas count every attempt from 1.7.2.

**If the release runs late.** Typed Server settings (1.7.0-A4) and the benchmark corpus (1.7.0-A7) can move to 1.7.1 without affecting Code Mode.

## Release 1.7.1: Larger limits and answers that show their support

**26 points:** 12 in lane A and 14 in lane B. With the waits between lanes, the longer lane runs to 14 points, about three and a half weeks at the assumed pace.

**What ships**

- **One table of limits**, with `GET /v1/limits`, refusals that name the limit, and a console view. Server authenticates before it reads a large body and keeps a memory budget for each process (SL1, SL2).
- **Larger defaults** for evidence, MCP and report pages (SL6), and for questions, context, answers and citations (SL5).
- **Statement support:** each statement in an answer is checked against its sources, measured on the benchmark and its baseline (C11, QA2).
- **For applications:** credentials with a lifecycle, asymmetric signing, delegated grants and revocation that is checked by default; a **read-only capability report**, tied to an installation identity and a recovery epoch; and **original documents and page locators** (UX1).
- **Metadata filters** for retrieval (C13) and **answer feedback records** (C5).
- **Maintenance and groundwork:** the token library update, the Server subsystem lifecycle, the crate layering repair and the Lens wire fixtures.

**Lane A.** Server: limits, admission, settings, startup and the capability report.

| Code | Feature, units and size | Needs | Points |
|---|---|---|---:|
| 1.7.1-A1 | [One typed table of limits, `GET /v1/limits`, clear refusals, refusal counters and the console view](limits.md#work-units)<br>`SL1` · M<br>**D: defaults at upgrade, and who may raise a limit** | 1.7.0-A4 | 2 |
| 1.7.1-A2 | [Authenticate before reading large bodies, and a per-process memory budget](limits.md#work-units)<br>`SL2` · M | 1.7.1-A1 | 2 |
| 1.7.1-A3 | [Larger evidence, MCP and report pages](limits.md#work-units)<br>`SL6` · M<br>**Review the Matrix defaults in the same change** | 1.7.0-A1, 1.7.1-A1, 1.7.1-A2 | 2 |
| 1.7.1-A4 | [Read-only capability report, installation identity and recovery epoch](operations.md#read-only-capability-report)<br>Unnumbered · counted as M<br>**Split from product preflight (F122), which the source sizes as one item. D: capability identifiers and status meanings** | 1.7.0-A4 | 2 |
| 1.7.1-A5 | [Server subsystem lifecycle and narrow handles](architecture.md#3-appstate-holds-everything-and-startup-is-two-very-long-functions)<br>Unnumbered · M | 1.7.0-A4 | 2 |
| 1.7.1-A6 | [Larger questions, context, answers and citations, with frozen evaluation](limits.md#work-units)<br>`SL5` · M<br>**D: model context window** | 1.7.0-A7, 1.7.1-A1, 1.7.1-B3 | 2 |

**Lane B.** Answer quality, retrieval, Lens fixtures, application credentials and client libraries.

| Code | Feature, units and size | Needs | Points |
|---|---|---|---:|
| 1.7.1-B1 | [Baseline retrieval comparison](quality.md#work-units)<br>`QA2` · S | 1.7.0-A7 | 1 |
| 1.7.1-B2 | [Lens/Server golden wire fixtures (Lens item 1)](architecture.md#1-the-wire-profile-has-no-machine-checked-contract)<br>Unnumbered · M | — | 2 |
| 1.7.1-B3 | [Statement support with a measured reranker](core.md#work-units)<br>`C11` · M<br>**The reranker missed the frozen criteria. The guide warns; the Lens stage is not built in 1.7** | 1.7.0-A7, 1.7.1-B2 | 2 |
| 1.7.1-B4 | [Feedback and proposal records](core.md#work-units)<br>`C5` · S | — | 1 |
| 1.7.1-B5 | [Repair crate layering and retrieval abstraction (Server item 6)](architecture.md#6-crate-dependencies-do-not-match-the-documented-layering)<br>Unnumbered · S | — | 1 |
| 1.7.1-B6 | [Metadata retrieval filters](core.md#work-units)<br>`C13` · M | 1.7.1-B5 | 2 |
| 1.7.1-B7 | [Token verifier library update and typed time claims](maintenance.md#token-validation-library-update)<br>Unnumbered · S | — | 1 |
| 1.7.1-B8 | [Application credential lifecycle, asymmetric signing and revocation](identity.md#application-credential-lifecycle)<br>Unnumbered · M | 1.7.1-B7 | 2 |
| 1.7.1-B9 | [Original documents and page locators](application-apis.md#work-units)<br>`UX1` · M | — | 2 |

**Release checks**

- The [limits acceptance checks](limits.md#acceptance) pass for SL1, SL2, SL5 and SL6.
- A revoked application credential is refused on every serving replica, and a wider grant than the registration allows is refused. These are the [acceptance checks for delegated access](identity.md#delegated-access-and-scheduled-work).
- The capability report gives its caller no evidence access and no token. A restored installation reports a new recovery epoch.
- Values above the new defaults stay closed until the load test in 1.7.3 (SL8). The [limits page](limits.md#work-units) requires that test before a ceiling ships.
- The frozen evaluation shows what statement support and the larger answer limits do to answer quality.

**If the release runs late.** Metadata filters (1.7.1-B6) and the layering repair they need (1.7.1-B5) can move to 1.7.2. Application credentials (1.7.1-B8), the capability report (1.7.1-A4) and original documents (1.7.1-B9) should not move: application work planned against 1.7.1 builds on them.

## Release 1.7.2: Governed access and reviewed answers

**26 points:** 13 in lane A and 13 in lane B. With the waits between lanes, the longer lane runs to 13 points, a little over three weeks at the assumed pace.

**What ships**

- **Quotas** for each tenant and application credential. Quotas count Code Mode attempts and supply the tenant values in the limits table.
- **Direct sign-in** to the console with OpenID Connect, and **custom roles with two-person approval**.
- **Two more tool sets:** `audit`, with an answer trace, and the read-only `operator` set (C8, C9). Collection and lineage policy for tool sets (C2).
- **A review queue** (C7), **certified answers** that are withdrawn when their evidence changes (LR2), **answers across several collections** with conflicts reported (UX3), and a **frozen evaluation runner** (QA3).
- **Larger defaults** for builds and vocabularies (SL7).
- **Groundwork:** the telemetry profile (T1), the Server library entry point, and the store boundaries that streaming storage needs in 1.7.3.

**Lane A.** Server: identity, access, MCP tool sets and build limits.

| Code | Feature, units and size | Needs | Points |
|---|---|---|---:|
| 1.7.2-A1 | [Server library entry point](architecture.md#1-the-product-lives-in-one-binary-crate)<br>Unnumbered · S | 1.7.1-A5 | 1 |
| 1.7.2-A2 | [Build and vocabulary limits](limits.md#work-units)<br>`SL7` · M | 1.7.1-A1, 1.7.1-A2 | 2 |
| 1.7.2-A3 | [Direct OIDC console sign-in; retain the proxy path](identity.md#direct-sign-in-for-the-console)<br>Unnumbered · M | 1.7.1-B7 | 2 |
| 1.7.2-A4 | [Custom roles and two-person approval](identity.md#custom-roles-and-two-person-approval)<br>Unnumbered · M | 1.7.1-B8, 1.7.2-A3 | 2 |
| 1.7.2-A5 | [Tenant/application request, ingest and storage quotas](operations.md#rate-limits-and-quotas-per-tenant-and-application)<br>Unnumbered · M | 1.7.1-B8 | 2 |
| 1.7.2-A6 | [Audit scope, tool set and answer trace](core.md#work-units)<br>`C8` · M | 1.7.0-A2 | 2 |
| 1.7.2-A7 | [Read-only operator set](core.md#work-units)<br>`C9` · S | 1.7.0-A2 | 1 |
| 1.7.2-A8 | [Collection and lineage tool-set policy](core.md#work-units)<br>`C2` · S | 1.7.0-A2 | 1 |

**Lane B.** Review, answers and evaluation, then the store boundaries.

| Code | Feature, units and size | Needs | Points |
|---|---|---|---:|
| 1.7.2-B1 | [Shared review queue](core.md#work-units)<br>`C7` · M | 1.7.1-B4 | 2 |
| 1.7.2-B2 | [Certified answers with evidence invalidation](learning.md#work-units)<br>`LR2` · M<br>**D: exact/normalized matching first; current access still checked** | 1.7.1-B3, 1.7.2-B1 | 2 |
| 1.7.2-B3 | [Multi-collection answers with conflict reporting](application-apis.md#work-units)<br>`UX3` · M | 1.7.1-B3 | 2 |
| 1.7.2-B4 | [Frozen evaluation runner](quality.md#work-units)<br>`QA3` · M | 1.7.1-B3 | 2 |
| 1.7.2-B5 | [Telemetry profile and conformance tests](telemetry.md#work-units)<br>`T1` · S | — | 1 |
| 1.7.2-B6 | [SQL ratchet, feature store traits and tenant query helper; assess row-level security](architecture.md#2-sql-lives-in-the-http-crate-and-memory-and-postgresql-modes-fork-everywhere)<br>Unnumbered · S then M to L | 1.7.2-A1 | 4 |

**Release checks**

- Quota refusals and two-person approval pass the checks on their source pages.
- The [limits acceptance checks](limits.md#acceptance) pass for SL7.
- A certified answer is withdrawn when its evidence changes, and current access is still checked.
- The `audit` and `operator` sets ship with their own client checks. The combined qualification of every set (C15) is F4 and waits for the remaining sets.

**If the release runs late.** The evaluation runner (1.7.2-B4), the `operator` set (1.7.2-A7) and the tool-set policy (1.7.2-A8) can move to 1.7.3. The store boundaries (1.7.2-B6) cannot: 1.7.3-A1 needs them.

## Release 1.7.3: Large tables, large documents and a supported platform

**26 points:** 12 in lane A and 14 in lane B. With the waits between lanes, the longer lane runs to 14 points, about three and a half weeks at the assumed pace.

**What ships**

- **Streaming storage** for sources and evidence, larger uploads, and bulk manifests in parts (SL3). **Larger documents:** extraction, OCR, spreadsheets and Word files (SL4).
- **Code Mode, large profile:** tables of up to 1,000,000 rows where an operator allows it (CM8).
- **Measured capacity:** an initial capacity baseline (SC12), then load tests at the new defaults and ceilings, with published sizing (SL8). Passing them opens the ceilings.
- **A supported platform:** one version source for each product with a compatibility record, the support policy and public interface boundary, and one API regeneration command with typed client models and a canonical gRPC surface.
- **Audit export** to security monitoring.

**Lane A.** Server: storage, extraction and limits.

| Code | Feature, units and size | Needs | Points |
|---|---|---|---:|
| 1.7.3-A1 | [Streaming source and evidence storage, larger uploads and bulk manifests in parts](limits.md#work-units)<br>`SL3` · L<br>**D: PostgreSQL as a document store** | 1.7.1-A2, 1.7.2-B6 | 4 |
| 1.7.3-A2 | [Large profile: tables of up to 1,000,000 rows](codemode.md#work-units)<br>`CM8` · M | 1.7.0-B4, 1.7.0-B6, 1.7.3-A1 | 2 |
| 1.7.3-A3 | [Larger documents: extraction, OCR, spreadsheets, Word files and the reuse cache](limits.md#work-units)<br>`SL4` · L | 1.7.1-A2 | 4 |
| 1.7.3-A4 | [Load tests at the new defaults and ceilings, and published sizing](limits.md#work-units)<br>`SL8` · M<br>**D: which customer sizes to test first** | 1.7.1-A3, 1.7.2-A2, 1.7.1-A6, 1.7.3-A1, 1.7.3-A3, 1.7.3-B1 | 2 |

**Lane B.** Versions, interfaces, policy, measurement and audit export.

| Code | Feature, units and size | Needs | Points |
|---|---|---|---:|
| 1.7.3-B1 | [Capacity measurements, load scenarios and sizing receipts; the initial baseline uses existing tools](scaling.md#work-units)<br>`SC12` · M<br>**D: workloads and objectives; E for any paid baseline** | — | 2 |
| 1.7.3-B2 | [One version source per product and suite compatibility checks](architecture.md#problems-shared-by-all-three)<br>Include the [machine-readable compatibility record](lifecycle.md#release-evidence-for-independent-consumers).<br>Unnumbered · S per product | — | 3 |
| 1.7.3-B3 | [Support policy and public interface boundary](lifecycle.md#support-and-version-policy)<br>Define [release checks for contracts, SDKs and independent clients](lifecycle.md#release-evidence-for-independent-consumers).<br>Unnumbered · S + S<br>[Edition boundary](lifecycle.md#edition-and-licensing-boundary)<br>**D: maintainer/business decisions** | 1.7.3-B2 | 2 |
| 1.7.3-B4 | [One API regeneration command, typed SDK models, canonical gRPC and CLI client (Server item 4)](architecture.md#4-one-endpoint-change-touches-about-24-files-across-three-api-surfaces)<br>Unnumbered · S + M + S + S<br>Older gRPC methods are frozen and remain supported. | — | 5 |
| 1.7.3-B5 | [Durable audit export to security monitoring](compliance.md#audit-export-to-security-monitoring)<br>Unnumbered · M | 1.7.2-B5 | 2 |

**Release checks**

- The remaining [limits acceptance checks](limits.md#acceptance) pass, including the interrupted-upload and mixed-replica checks.
- A limit's ceiling is published only for the sizes the load test covered.
- The support policy states which interfaces are supported. Nothing in this plan needs a breaking change. Removing or freezing an interface needs its own decision.

**If the release runs late.** Audit export (1.7.3-B5) and larger documents (1.7.3-A3) can move to the planning after 1.7.x. If larger documents move, the load test covers the remaining limits.

## Order across the four releases

Four chains set the earliest date for the work at their ends. Start each one
on time.

- **Code Mode in 1.7.0:** decision record (1.7.0-B1) → worker trial (1.7.0-B2) →
  compute worker (1.7.0-B3) → tool (1.7.0-A5) → switch and tool set (1.7.0-A6) →
  accuracy evaluation (1.7.0-B6). The containment review (1.7.0-B4) runs beside
  the tool. The tool also needs evidence paging (1.7.0-A1) and tool sets
  (1.7.0-A2).
- **Limits to large tables:** typed settings (1.7.0-A4) → limits table (1.7.1-A1)
  → memory budget (1.7.1-A2) → streaming storage (1.7.3-A1) → Code Mode large
  profile (1.7.3-A2) and the load tests (1.7.3-A4). Streaming storage also needs
  the Server chain: subsystem lifecycle (1.7.1-A5) → library entry point
  (1.7.2-A1) → store boundaries (1.7.2-B6).
- **Answer quality:** benchmark corpus (1.7.0-A7) → statement support (1.7.1-B3)
  → larger answers (1.7.1-A6), certified answers (1.7.2-B2), answers across
  collections (1.7.2-B3) and the evaluation runner (1.7.2-B4).
- **Application access:** token library update (1.7.1-B7) → application
  credentials (1.7.1-B8) → quotas (1.7.2-A5) and custom roles (1.7.2-A4).

| Delay point | What it holds |
|---|---|
| 1.7.0-B1 to 1.7.0-B3 | All of Code Mode. A failed worker trial stops the tool until the design changes. |
| 1.7.0-A2 | Code Mode, and every later tool set. |
| 1.7.0-A4 | The limits table and everything built on it. |
| 1.7.0-A7, 1.7.1-B3 | Larger answers, certified answers, answers across collections and the evaluation runner. |
| 1.7.1-A2 | Larger pages, builds, uploads and documents. |
| 1.7.1-B7, 1.7.1-B8 | Quotas, custom roles, and application work that needs narrow credentials. |
| 1.7.2-B6 | Streaming storage, and so the Code Mode large profile and the load tests. |
| 1.7.3-B1 | The load tests that open the ceilings. |

## What an application can build on, release by release

Applications that use the published interfaces have their own release plans.
This table is for a team that builds one while these releases are under way.
It names an interface from the release that ships it. An application should
plan the work that depends on it for the following release, and should check
the installation, not the version number, before relying on it.

| After | An application can rely on | Until then |
|---|---|---|
| 1.7.0 | Faster, complete evidence pages, and client libraries that refuse an incomplete page (1.7.0-A1, 1.7.0-B5). MCP tool sets (1.7.0-A2). `compute_evidence` on one sealed table of up to 100,000 rows, where the operator has turned it on (1.7.0-A5). | Page through evidence and check each page for completeness in the application. |
| 1.7.1 | Registered application credentials: scoped, expiring, revocable, with delegated grants (1.7.1-B8). The read-only capability report, with the installation identity and recovery epoch (1.7.1-A4). Original documents and page locators (1.7.1-B9). Statement support (1.7.1-B3), feedback records (1.7.1-B4) and metadata filters (1.7.1-B6). The limits table (1.7.1-A1). | Keep the management credential in one isolated component and issue short-lived tokens from it. Prove each capability with a permitted and a denied request. Show a passage or a reference, and say that the original is not available. |
| 1.7.2 | Quotas for each tenant and credential (1.7.2-A5). The shared review queue (1.7.2-B1). Certified answers (1.7.2-B2). Answers across several collections (1.7.2-B3). Custom roles and two-person approval (1.7.2-A4). The telemetry profile (1.7.2-B5). | Keep review tasks and their outcomes in the application. Ask one collection at a time. Limit the application's own call rate. |
| 1.7.3 | The compatibility record and support policy (1.7.3-B2, 1.7.3-B3). Typed client models and one gRPC surface (1.7.3-B4). Streaming uploads and larger documents (1.7.3-A1, 1.7.3-A3). Audit export (1.7.3-B5). | Test the version combinations the application supports, and pin them by digest. |
| After 1.7.x | Change notices for evidence already used (F49). One source-permission model for every connector (F20). Turn-time Matrix parameters and number checks (F5). Document intake review (F12). Scoped ledger access (F2). | Recheck the revisions the application has cited on a schedule. Bind only a source whose permission coverage passes a permitted and a denied test. Use a reviewed query with fixed parameters. Keep decision records in the application. |

Before a feature that adds a published interface starts, its source page
should state the interface and give a fictional example. Treat that
description as a candidate until the release ships. The [release evidence for independent consumers](lifecycle.md#release-evidence-for-independent-consumers)
arrives in full with 1.7.3.

**What this review changed.** The plan was checked on 27 December 2026
against the needs of applications built alongside it. Three things changed:

- The application credential lifecycle moved from 1.7.2 to 1.7.1. An application
  that issues tokens for its users should build that part once, against
  narrow credentials and revocation that is checked by default.
- The capability report was split from product preflight (F122) and
  placed in 1.7.1. It is the Server part of that proposal. The preflight
  commands, the chart hooks and the checks across replicas stay with
  F122.
- To make room, the build and vocabulary limits (SL7) and the tool-set
  policy (C2) moved from 1.7.1 to 1.7.2. Nothing left the four releases. They
  now hold two more points than before.

## What this plan changes

The earlier build sequence had 135 steps and drew its first release line after
step 93. It could not ship every two to four weeks. It also built boundaries
before the features that use them. This plan ships features first where their
source page allows it.

Each of these orderings was a cautious choice on this page, not a prerequisite
stated by a source page. This plan drops them:

- Evidence paging, tool sets, metadata filters and original documents no
  longer wait for the Server feature crates (F71, F72) or for API
  regeneration (1.7.3-B4).
- Tool sets ship before the MCP crate is extracted. The
  [architecture page](architecture.md#order-relative-to-the-refactors) asks
  for the opposite order. New MCP and evidence code goes in modules shaped
  for the later move.
- Application credentials no longer wait for cloud identity (F43).
  Console sign-in no longer waits for the console extraction (F69).
- Code Mode no longer waits for tenant quotas. It has a simpler limit until
  1.7.2.
- The capacity baseline uses existing measurement tools. It does not wait for
  the usage store (F89) or stage timings (F90).
- Audit export follows the telemetry profile. It does not wait for versioned
  Matrix contracts (F82).

**What this costs.**

- Features built before a refactor must be moved by it later. The
  [architecture page](architecture.md#4-one-endpoint-change-touches-about-24-files-across-three-api-surfaces)
  counts about 24 files for one endpoint change until 1.7.3-B4 lands, and four
  releases add endpoints first.
- Most Matrix and Lens work waits. The four releases are mainly Server
  releases.
- Connectors, usage reporting, scaling changes, reporting and agents all wait
  for the planning after 1.7.x.

## Decisions needed before each release

| Release | Decision | Source | Needed before |
|---|---|---|---|
| 1.7.0 | The written exception that lets one tool take agent-written code, with its scope, tool set and result contract. **Decided 27 December 2026:** [accepted](../../server/docs/design/code-mode-decision.md) | [Code Mode](codemode.md#who-controls-it) | 1.7.0-B1 |
| 1.7.0 | Which interpreter build the worker uses | [Code Mode](codemode.md#open-decisions) | 1.7.0-B2 |
| 1.7.0 | Shared tool-set semantics, recorded and exported before consumer code. **Decided 27 December 2026:** [record accepted](../../server/docs/design/mcp-tool-sets-decision.md); the export follows the Server change | [Core](core.md#work-units) | 1.7.0-A2 |
| 1.7.0 | Whether an evidence page may return null values to existing clients. **Decided 27 December 2026:** yes, on the existing route, only where the sealed file holds a null | [Application APIs](application-apis.md#u7-evidence-row-reads) | 1.7.0-A1 |
| 1.7.0 | The benchmark repository and the scope of the baseline. **Decided 27 December 2026:** in this repository for 1.7.0 to 1.7.2; one documented baseline pipeline, no named products | [Quality](quality.md#decisions-needed) | 1.7.0-A7 |
| 1.7.1 | Which limits rise at upgrade, and who may raise a limit | [Server limits](limits.md#decisions-needed) | 1.7.1-A1 |
| 1.7.1 | How Server learns a model's context window | [Server limits](limits.md#decisions-needed) | 1.7.1-A6 |
| 1.7.1 | The capability identifiers, and what each status means | [Operations](operations.md#capability-definitions-and-verification) | 1.7.1-A4 |
| 1.7.1 | Which delegation proofs are acceptable, and the longest enforcement delay when the directory cannot be reached | [Identity](identity.md#delegated-access-and-scheduled-work) | 1.7.1-B8 |
| 1.7.1 | Decided: the reranker missed the frozen criteria. 1.7 keeps the warning; the Lens support stage is for a later release | [Core](core.md#work-units) | 1.7.1-B3 |
| 1.7.2 | Certified answers match exact or normalized questions first. Semantic matching needs evidence | [Learning](learning.md#decisions-needed) | 1.7.2-B2 |
| 1.7.3 | Whether PostgreSQL stores documents larger than 256 MiB | [Server limits](limits.md#decisions-needed) | 1.7.3-A1 |
| 1.7.3 | Which customer sizes the load tests use, and the workloads and objectives for the baseline. A paid baseline needs cost authority | [Server limits](limits.md#decisions-needed), [scaling](scaling.md#decisions-needed) | 1.7.3-B1, 1.7.3-A4 |
| 1.7.3 | The support policy and the edition boundary. These are maintainer and business decisions | [Lifecycle](lifecycle.md#support-and-version-policy) | 1.7.3-B3 |
| 1.7.3 | **Decided.** Keep the older methods and fields. Add new RPCs to `ServerApiService`. | [Architecture](architecture.md#suggested-order) | 1.7.3-B4 |

## Coverage

Every work unit is placed exactly once: **150 numbered units**, of which
36 are in the four releases. There are **51 scheduled features**
and **178 features** under For Future Consideration. The units are the 134 from
the earlier sequence, plus CM1 to CM8 and SL1 to SL8.

The index repeats names and IDs only to locate their owning rows. It creates
no extra work. A feature that links to two pages is listed under the first.

| Source page | Numbered units → code | Unnumbered work → code |
|---|---|---|
| [administration](administration.md) | SP1 → F58 | Declarative configuration bundles and reviewed mmctl apply → F48; Event catalog and audited webhook delivery → F49; Tenant lifecycle, export, deletion and AdminService parity → F56 |
| [agentic](agentic.md) | AG-01 → F144; AG-02 → F145; AG-07 → F145; AG-03 → F146; AG-15 → F148; AG-04 → F149; AG-06 → F150; AG-10 → F150; AG-05 → F151; AG-11 → F152; AG-12 → F153; AG-13 → F153; AG-08 → F154; AG-09 → F155; AG-17 → F156; AG-16 → F157; AG-14 → F158; AG-18 → F159; AG-19 → F164 | Scoped Matrix journal reads for source-steward agents → F147; Evaluate operator templates T4, T5 and T6 → F160 |
| [alt-db](alt-db.md) | DB1 → F166; DB2 → F167; DB3 → F169; DB5 → F171; DB4 → F173; DB6 → F175 | — |
| [application-apis](application-apis.md) | UX11 → 1.7.0-A1; UX12 → 1.7.0-B5; UX13 → 1.7.0-B5; UX1 → 1.7.1-B9; UX3 → 1.7.2-B3; UX2 → F8; UX10 → F9; UX4 → F12; UX5 → F13 | — |
| [architecture](architecture.md) | — | Typed Server settings and role enum → 1.7.0-A4; Server subsystem lifecycle and narrow handles → 1.7.1-A5; Lens/Server golden wire fixtures (Lens item 1) → 1.7.1-B2; Repair crate layering and retrieval abstraction (Server item 6) → 1.7.1-B5; Server library entry point → 1.7.2-A1; SQL ratchet, feature store traits and tenant query helper; assess row-level security → 1.7.2-B6; One version source per product and suite compatibility checks → 1.7.3-B2; One API regeneration command, typed SDK models, canonical gRPC and CLI client (Server item 4) → 1.7.3-B4; Temporarily exclude unregistered Graph/Drive/Box crates from default workspace members (Matrix item 6) → F66; Matrix shared identity resolver → F67; Matrix shared HTTP transport → F68; Extract console and adopt templates (Server items 1 and 9) → F69; Matrix factory registry and typed connections (Matrix items 3–4) → F70; Extract MCP feature crate (Server item 1) → F71; Extract inference, evidence, sessions and runbooks (rest of Server item 1) → F72; Generic Matrix connector state and provenance → F73; Lens API, pipeline, loading and transport split (Lens item 2) → F74; Move Server tests by feature and share store fixtures → F75; Lens image-builder checks and multi-target Dockerfile (Lens item 5) → F76; Split Matrix routes by resource → F77; Matrix pin loading and audited CI baseline structure (Server item 7) → F78; Lens model catalog and loaders (Lens item 3) → F79; Lens per-stage limits and retained readiness failure categories (Lens item 6) → F80; Matrix database test groups, emulator tiers and conformance split → F81; Version Matrix contracts, publish console profile and assess generated clients → F82 |
| [codemode](codemode.md) | CM5 → 1.7.0-A5; CM6 → 1.7.0-A6; CM1 → 1.7.0-B1; CM2 → 1.7.0-B2; CM3 → 1.7.0-B3; CM4 → 1.7.0-B4; CM7 → 1.7.0-B6; CM8 → 1.7.3-A2 | — |
| [compliance](compliance.md) | — | Durable audit export to security monitoring → 1.7.3-B5; Product and cross-product threat models → F51; Shared-responsibility control mapping → F53; Security whitepaper from the mapping and assessed evidence → F55; Chart signing, provenance and release-scan workflow wiring → F57 |
| [connectors](connectors.md) | — | Shared source-permission mapping, withdrawal and coverage checks → F20; Qualify and register Graph, Drive and Box; restore default membership → F21; ServiceNow knowledge and resolved incidents → F22; Salesforce knowledge, cases and opportunities → F23; Jira issues and comments → F24; Zendesk articles and solved tickets → F25; SAP OData read-only extraction → F33; Dynamics 365 Dataverse connector → F34; Dynamics 365 finance and operations connector → F35; Dynamics 365 Business Central connector → F36; Shared Exchange mailbox connector → F38; Shared Gmail mailbox connector → F39; Named Teams-channel ingestion → F40; Named Slack-channel ingestion → F41 |
| [console](console.md) | — | Built-in role-aware console help → F7 |
| [content](content.md) | CT1 → F10; CT2 → F11; CT3 → F14; CT4 → F15; CT5 → F16 | — |
| [core](core.md) | C1 → 1.7.0-A2; C1a → 1.7.0-A3; C11 → 1.7.1-B3; C5 → 1.7.1-B4; C13 → 1.7.1-B6; C8 → 1.7.2-A6; C9 → 1.7.2-A7; C2 → 1.7.2-A8; C7 → 1.7.2-B1; C4 → F1; C3 → F2; C6 → F3; C15 → F4; C12 → F5; C10 → F6; C14 → F17; C16 → F18 | Qualify larger Lens input limits → F19 |
| [data-protection](data-protection.md) | — | Residency labels and tenant/collection/source legal holds → F42; CSI secret mounts and cloud-managed encryption guidance → F45; Safe live reload of file-based secrets → F46; Native cloud/Vault secret references → F50; Envelope encryption for documents, artifacts and connector credentials → F52; Erasure workflow, ledger tombstones and index rebuilds → F54; FIPS build and algorithm/boundary documentation for each product → F59 |
| [deployment](deployment.md) | — | Lens CPU/GPU Helm chart → F102; Server chart external PostgreSQL mode and required settings → F104; Suite chart wiring → F105; Several Matrix deployments: connection registry and keyed clients → F116; Production chart controls and resource settings → F120; Offline bundles, model delivery and blocked-egress test → F124; Tested VM, on-premises and cloud deployment designs → F125; OpenShift images, charts and qualification → F131 |
| [identity](identity.md) | — | Application credential lifecycle, asymmetric signing and revocation → 1.7.1-B8; Direct OIDC console sign-in; retain the proxy path → 1.7.2-A3; Custom roles and two-person approval → 1.7.2-A4; Cloud identity for Server database, stores and models → F43; Per-source Matrix cloud principals: Azure, then AWS and Google Cloud → F44; Directory provisioning and group-to-role mapping → F47 |
| [integrations](integrations.md) | IN1 → F26; IN2 → F27; IN3 → F28; IN5 → F29; IN7 → F31; IN8 → F32; IN6 → F37 | — |
| [learning](learning.md) | LR2 → 1.7.2-B2; LR3 → F142; LR4 → F143; LR1 → F161; LR7 → F162; LR5 → F163; LR6 → F165 | — |
| [lifecycle](lifecycle.md) | — | Support policy and public interface boundary → 1.7.3-B3; CUDA distribution license review → F101; Console accessibility checks/fixes and translation catalogs → F106; Qualify the existing ONNX target on cloud and on-premises GPUs → F114; Suite operator handbook and tested incident procedures → F129 |
| [limits](limits.md) | SL1 → 1.7.1-A1; SL2 → 1.7.1-A2; SL6 → 1.7.1-A3; SL5 → 1.7.1-A6; SL7 → 1.7.2-A2; SL3 → 1.7.3-A1; SL4 → 1.7.3-A3; SL8 → 1.7.3-A4 | — |
| [maintenance](maintenance.md) | — | Token verifier library update and typed time claims → 1.7.1-B7 |
| [models](models.md) | — | Optional Microsoft Foundry model provider → F30 |
| [onboarding](onboarding.md) | OB1 → F60; OB2 → F61; OB4 → F62; OB3 → F63; OB5 → F64 | — |
| [onnx-v-candle](onnx-v-candle.md) | OC1 → F168; OC2 → F168; OC3 → F170; OC4 → F170; OC5 → F172; OC6 → F174; OC7 → F176; OC8 → F177; OC9 → F178 | — |
| [operations](operations.md) | — | Read-only capability report, installation identity and recovery epoch → 1.7.1-A4; Tenant/application request, ingest and storage quotas → 1.7.2-A5; Matrix backup and restore guide → F99; Recovery-point and recovery-time targets → F100; Object-store versioning and replication guidance → F103; Mixed-version compatibility rule and upgrade CI → F121; Product preflight commands and ordered chart hooks → F122; Multi-replica HA/DR qualification → F126; Active-passive region design and test → F127 |
| [quality](quality.md) | QA1 → 1.7.0-A7; QA2 → 1.7.1-B1; QA3 → 1.7.2-B4; QA4 → F65 | — |
| [reporting](reporting.md) | RP13 → F132; RP1 → F133; RP2 → F134; RP3 → F135; RP5 → F136; RP6 → F137; RP14 → F138; RP7 → F139; RP8 → F140; RP4 → F141 | — |
| [scaling](scaling.md) | SC12 → 1.7.3-B1; SC1 → F107; SC6 → F108; SC5 → F109; SC10 → F110; SC2 → F111; SC7 → F112; SC8 → F113; SC4 → F115; SC11 → F117; SC3 → F118; SC9 → F119; SC13 → F123; SC14 → F128; SC15 → F130 | — |
| [telemetry](telemetry.md) | T1 → 1.7.2-B5; T3 → F83; T2 → F84; T5 → F85; T4 → F86; T6 → F87; T7 → F88 | — |
| [usage](usage.md) | UR1 → F89; UR13 → F89; UR5 → F90; UR2 → F91; UR3 → F92; UR4 → F93; UR6 → F94; UR8 → F94; UR7 → F95; UR9 → F96; UR10 → F96; UR11 → F97; UR12 → F98 | — |
| [ai-assurance-and-governance](ai-assurance-and-governance.md) | — | Four proposals, listed under [Proposals without work units](#proposals-without-work-units). |

## For Future Consideration

These 178 features wait for more detailed planning after the 1.7.x releases.
The maintainer set that on 27 December 2026. None is withdrawn, and none
has a release number. Each keeps its source page, its size and its work-unit
IDs.

"Needs first" repeats the earlier build sequence, including its cautious
ordering. A code such as 1.7.2-A5 points to a scheduled feature. Recheck the
source page when an item is selected: its real prerequisites may be fewer.

### Next in line

This list is a starting point for the planning that follows the 1.7.x
releases. It is a recommendation, not an order, and it moves nothing into a
1.7.x release.

1. **Interfaces that applications are waiting for.** Change notices for
   evidence already used (F49), which need the common event catalog
   (F83). The shared source-permission model with its coverage report
   (F20). Turn-time Matrix parameters and number checks (F5).
   Document intake review (F12). Scoped ledger access through the
   governed `memory` set (F2). Take these in the order application
   teams ask for them.
2. **The trial bundle** (F60). It has no prerequisite on its source page.
   It needs a decision on sample licensing and certificates.
3. **Legal holds and residency labels** (F42).
4. **The rest of telemetry:** Lens logs and metrics (F84), metric
   conventions (F85) and request context (F86).
5. **Shipping the built connectors.** Graph, Drive and Box are built but not
   shipped (F21). They need source permissions (F20), the Matrix
   identity, transport and factory work (F67, F68, F70), and an
   approved test tenant for each.
6. **More tool sets:** the Matrix `analyst` set (F1) and `curation`
   (F3). Then the combined client qualification (F4) and the
   framework packages (F26).
7. **The Server feature crates** (F69, F71, F72). Their cost rises
   with each feature built before them.
8. **The usage store and stage timings** (F89, F90), which answer
   details and progress events (F8) need.
9. **Directory provisioning** (F47) and **cloud identity** (F43).

### Answers, tool sets, application APIs and content

The four releases take the items that need nothing outside their own release. The rest wait for more tool sets, for stage timings, or for a decision on first languages. **Plan first** when an application team needs intake review, shared results or a named content type.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F1 | [Matrix analyst set and bounded, filtered listings](core.md#work-units)<br>`C4` · M | F82 |
| F2 | [Governed memory set and scoped ledger access](core.md#work-units)<br>`C3` · L | 1.7.2-A8 |
| F3 | [Curation tool set](core.md#work-units)<br>`C6` · M | 1.7.1-B4, 1.7.2-A8 |
| F4 | [Qualify every new set on both protocol revisions](core.md#work-units)<br>`C15` · M | 1.7.0-A3, F1, F2, F3, 1.7.2-A6, 1.7.2-A7 |
| F5 | [Turn-time Matrix parameters and number checks](core.md#work-units)<br>`C12` · M | F82 |
| F6 | [Fixed prompts and reference resources](core.md#work-units)<br>`C10` · S | F4 |
| F7 | [Built-in role-aware console help](console.md#built-in-console-help)<br>Unnumbered · S to M | F69 |
| F8 | [Answer details and real progress events](application-apis.md#work-units)<br>`UX2` · S to M | F90 |
| F9 | [Immutable shared results, access checks, audit, expiry and update linkage](application-apis.md#work-units)<br>`UX10` · M to L<br>**D: changes to existing expiries; retain required 30-day configurable default** | 1.7.2-A3, 1.7.1-B8, 1.7.3-B5 |
| F10 | [Multilingual Lens model family](content.md#work-units)<br>`CT1` · M<br>**D: choose first languages and frozen cases** | F79, F80 |
| F11 | [Language detection, multilingual answers and vocabularies](content.md#work-units)<br>`CT2` · M<br>**D: supported languages and evaluation coverage** | 1.7.3-B4, F10 |
| F12 | [Document intake review](application-apis.md#work-units)<br>`UX4` · M to L | 1.7.2-A4, 1.7.2-B1, 1.7.1-B9 |
| F13 | [Shape-version changes with shadow rebuild and approved cutover](application-apis.md#work-units)<br>`UX5` · M to L | F72 |
| F14 | [Tables and forms with cell citations](content.md#work-units)<br>`CT3` · M | 1.7.3-B4 |
| F15 | [Transcript ingestion with speaker/time citations](content.md#work-units)<br>`CT4` · M<br>**D: generated-text marking; opt-in sources** | F20 |
| F16 | [Image descriptions and citations](content.md#work-units)<br>`CT5` · M<br>**D: generated-text marking and configured processing** | 1.7.3-B4 |
| F17 | [Approximate semantic index](core.md#work-units)<br>`C14` · L<br>**D: retrieval measurements must justify thresholds** | 1.7.1-B6, 1.7.3-B1 |
| F18 | [Semantic indexes in Datastore mode](core.md#work-units)<br>`C16` · L | F17 |
| F19 | [Qualify larger Lens input limits](core.md#matrix-and-lens)<br>Unnumbered · M<br>**Optional; D: customer workload and frozen quality cases** | F79, F110 |

### Connectors, integrations and model access

Every connector needs an approved test environment. Most also need the Matrix identity, transport and factory work in the code organization group. A release on a fixed cadence cannot wait for an outside tenant. **Plan first** when a test tenant is approved for a named connector.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F20 | [Shared source-permission mapping, withdrawal and coverage checks](connectors.md#source-permissions-carried-into-server)<br>Unnumbered · M to L | F82, F47 |
| F21 | [Qualify and register Graph, Drive and Box; restore default membership](connectors.md#ship-the-microsoft-graph-google-drive-and-box-connectors)<br>Unnumbered · M<br>**E: approved test tenants for each connector** | F66, F44, F20 |
| F22 | [ServiceNow knowledge and resolved incidents](connectors.md#business-application-connectors)<br>Unnumbered · M<br>**E: qualification environment** | F20 |
| F23 | [Salesforce knowledge, cases and opportunities](connectors.md#business-application-connectors)<br>Unnumbered · M<br>**E: qualification environment** | F20 |
| F24 | [Jira issues and comments](connectors.md#business-application-connectors)<br>Unnumbered · M<br>**E: qualification environment** | F20 |
| F25 | [Zendesk articles and solved tickets](connectors.md#business-application-connectors)<br>Unnumbered · S to M<br>**E: qualification environment** | F20 |
| F26 | [LangChain, LangGraph and LlamaIndex packages, including memory](integrations.md#work-units)<br>`IN1` · M<br>**D: integration repository** | 1.7.3-B3, 1.7.1-B3, 1.7.1-B6, 1.7.2-A5, F4 |
| F27 | [Other framework packages, including memory](integrations.md#work-units)<br>`IN2` · M | F26 |
| F28 | [Tested OAuth gateway and broker example](integrations.md#work-units)<br>`IN3` · S<br>**Core gateway decision is accepted; do not add an issuer** | 1.7.2-A3, 1.7.2-A5 |
| F29 | [Foundry Agent Service tool registration](integrations.md#work-units)<br>`IN5` · S | F4, F28 |
| F30 | [Optional Microsoft Foundry model provider](models.md#microsoft-foundry-model-access)<br>Unnumbered · not sized<br>**Optional; E: configured endpoint and model budget** | F43 |
| F31 | [Purview labels mapped to access classes](integrations.md#work-units)<br>`IN7` · M<br>**D: hold back unmapped labels** | F21 |
| F32 | [Catalog lineage for Purview, Collibra and Alation](integrations.md#work-units)<br>`IN8` · M | F31 |
| F33 | [SAP OData read-only extraction](connectors.md#sap-connectors)<br>Unnumbered · not sized<br>**D/E: approved endpoint and connector design; no implied interactive queries** | F82, F108 |
| F34 | [Dynamics 365 Dataverse connector](connectors.md#microsoft-dynamics-365-connectors)<br>Unnumbered · not sized<br>**E: approved environment** | F82, F44, F108 |
| F35 | [Dynamics 365 finance and operations connector](connectors.md#microsoft-dynamics-365-connectors)<br>Unnumbered · not sized<br>**E: approved environment** | F82, F44, F108 |
| F36 | [Dynamics 365 Business Central connector](connectors.md#microsoft-dynamics-365-connectors)<br>Unnumbered · not sized<br>**E: approved environment** | F82, F44, F108 |
| F37 | [Inbound and outbound A2A](integrations.md#work-units)<br>`IN6` · M<br>**Optional; D: delegation demand** | F157 |
| F38 | [Shared Exchange mailbox connector](connectors.md#mail-and-messages)<br>Unnumbered · M<br>**Optional; D/E: named opt-in mailbox and retention scope** | F42, F20 |
| F39 | [Shared Gmail mailbox connector](connectors.md#mail-and-messages)<br>Unnumbered · M<br>**Optional; D/E: named opt-in mailbox** | F42, F20 |
| F40 | [Named Teams-channel ingestion](connectors.md#mail-and-messages)<br>Unnumbered · M<br>**Optional; D/E: opt-in channels** | F42, F20 |
| F41 | [Named Slack-channel ingestion](connectors.md#mail-and-messages)<br>Unnumbered · M<br>**Optional; D/E: opt-in channels** | F42, F20 |

### Identity, data protection, compliance and administration

Release 1.7.1 takes application credentials. Release 1.7.2 takes quotas, sign-in and roles. Release 1.7.3 takes audit export. The remaining items are larger designs, such as encryption, erasure and tenant lifecycle, or need cloud environments. **Plan first** when a regulated buyer names a requirement. Its whole chain moves with it.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F42 | [Residency labels and tenant/collection/source legal holds](data-protection.md#data-residency-legal-hold-and-erasure)<br>Unnumbered · S + M | F72 |
| F43 | [Cloud identity for Server database, stores and models](identity.md#cloud-identity-for-server-deployments)<br>Unnumbered · not sized | 1.7.3-B4 |
| F44 | [Per-source Matrix cloud principals: Azure, then AWS and Google Cloud](identity.md#cloud-service-principals-for-matrix-data-sources)<br>Unnumbered · not sized | F70 |
| F45 | [CSI secret mounts and cloud-managed encryption guidance](data-protection.md#external-secret-stores)<br>Unnumbered · S + S<br>[Cloud-managed encryption guidance](data-protection.md#customer-managed-encryption-keys) | F43, F44 |
| F46 | [Safe live reload of file-based secrets](data-protection.md#external-secret-stores)<br>Unnumbered · M | F42, F45 |
| F47 | [Directory provisioning and group-to-role mapping](identity.md#directory-provisioning)<br>Unnumbered · M | 1.7.2-A4 |
| F48 | [Declarative configuration bundles and reviewed mmctl apply](administration.md#configuration-as-code)<br>Unnumbered · M for apply; format not separately sized | F61, F82, 1.7.2-A4 |
| F49 | [Event catalog and audited webhook delivery](administration.md#events-and-webhooks)<br>Unnumbered · M | F83, 1.7.1-B8 |
| F50 | [Native cloud/Vault secret references](data-protection.md#external-secret-stores)<br>Unnumbered · M<br>**Optional: CSI plus reload may suffice** | F46 |
| F51 | [Product and cross-product threat models](compliance.md#compliance-mapping-and-security-assurance)<br>Unnumbered · M | 1.7.2-A4, 1.7.3-B5 |
| F52 | [Envelope encryption for documents, artifacts and connector credentials](data-protection.md#customer-managed-encryption-keys)<br>Unnumbered · L<br>**D: key ownership and erasure-compatible key scope** | F73, F46 |
| F53 | [Shared-responsibility control mapping](compliance.md#compliance-mapping-and-security-assurance)<br>Unnumbered · M<br>**Supports customer audits; not a certification** | 1.7.3-B3, F51 |
| F54 | [Erasure workflow, ledger tombstones and index rebuilds](data-protection.md#data-residency-legal-hold-and-erasure)<br>Unnumbered · L<br>**D: settle historical reads and backups in a design record before implementation** | F52 |
| F55 | [Security whitepaper from the mapping and assessed evidence](compliance.md#compliance-mapping-and-security-assurance)<br>Unnumbered · S<br>**State any outside assessment as pending until completed** | F53 |
| F56 | [Tenant lifecycle, export, deletion and AdminService parity](administration.md#tenant-lifecycle)<br>Unnumbered · M to L | 1.7.2-A5, F89, F54 |
| F57 | [Chart signing, provenance and release-scan workflow wiring](compliance.md#supply-chain-assurance)<br>Unnumbered · S; S to M; S<br>**D: response targets. Apply to every selected chart revision; publication needs its own authority** | 1.7.3-B3, F105 |
| F58 | [Versioned configuration installation](administration.md#versioned-configuration-installation-sp1)<br>`SP1` · S | F48 |
| F59 | [FIPS build and algorithm/boundary documentation for each product](data-protection.md#fips-140-cryptography)<br>Unnumbered · M<br>**Optional; D/E: required validated boundary and qualified distribution** | 1.7.1-B8, F57 |

### Onboarding and proof of quality

The benchmark, its baseline and the evaluation runner are scheduled. Console authoring and the setup wizard wait for the console extraction. The release benchmark waits for a published release and separate publication authority.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F60 | [Trial Compose wrapper, sample content and trial certificates](onboarding.md#work-units)<br>`OB1` · M<br>**D: sample licensing/certificate policy and how to supply the Try a question page without trial-only product code. Use a Compose wrapper, published images and wrapper-level loopback acknowledgement; any console addition must be reusable and follow the extracted console.** | F69 |
| F61 | [Template format and first ten templates](onboarding.md#work-units)<br>`OB2` · M<br>**D: generic template coverage** | F72 |
| F62 | [Console shape and runbook editors](onboarding.md#work-units)<br>`OB4` · L | F61 |
| F63 | [Console collection creation and uploads](onboarding.md#work-units)<br>`OB3` · M | F69 |
| F64 | [Setup wizard and connector editors](onboarding.md#work-units)<br>`OB5` · M | F21, F48, F63 |
| F65 | [Release benchmark run and publication](quality.md#work-units)<br>`QA4` · S per release<br>**E: selected published release and separate publication authority; freeze the evaluated version, record deferred branches, and rerun affected cases for later releases** | 1.7.1-B1, 1.7.2-B4 |

### Code organization and maintenance

The four releases take only the refactors that their own features edit. The rest still reduce later cost, but ship nothing a user sees. Most Matrix and Lens items are here. **Plan first** before the connector, multilingual or agent work that depends on them.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F66 | [Temporarily exclude unregistered Graph/Drive/Box crates from default workspace members (Matrix item 6)](architecture.md#6-three-connectors-are-built-and-tested-but-not-shipped)<br>Unnumbered · S<br>**Keep explicit connector tests; restore default membership when registered** | — |
| F67 | [Matrix shared identity resolver](architecture.md#1-no-shared-cloud-identity-layer-and-identity-is-per-process)<br>Unnumbered · L | — |
| F68 | [Matrix shared HTTP transport](architecture.md#2-no-shared-http-transport-for-adapters)<br>Unnumbered · M | F67 |
| F69 | [Extract console and adopt templates (Server items 1 and 9)](architecture.md#9-the-console-is-html-strings-inside-the-server-binary)<br>Unnumbered · L | 1.7.2-B6 |
| F70 | [Matrix factory registry and typed connections (Matrix items 3–4)](architecture.md#3-adapter-kinds-are-a-closed-list-hard-coded-in-the-server)<br>Unnumbered · M + M<br>[Typed Matrix connections](architecture.md#4-connection-settings-are-an-untyped-map)<br>**Non-exhaustive enums wait for the next major adapter interface.** | F68 |
| F71 | [Extract MCP feature crate (Server item 1)](architecture.md#1-the-product-lives-in-one-binary-crate)<br>Unnumbered · part of L crate split | F69 |
| F72 | [Extract inference, evidence, sessions and runbooks (rest of Server item 1)](architecture.md#1-the-product-lives-in-one-binary-crate)<br>Unnumbered · rest of L crate split | F71 |
| F73 | [Generic Matrix connector state and provenance](architecture.md#5-a-new-connector-needs-server-modules-and-a-migration)<br>Unnumbered · M | F70 |
| F74 | [Lens API, pipeline, loading and transport split (Lens item 2)](architecture.md#2-librs-does-everything)<br>Unnumbered · M | 1.7.1-B2 |
| F75 | [Move Server tests by feature and share store fixtures](architecture.md#8-tests-are-compiled-into-the-binary-and-named-after-tickets)<br>Unnumbered · M | F72 |
| F76 | [Lens image-builder checks and multi-target Dockerfile (Lens item 5)](architecture.md#5-pull-requests-never-build-the-images)<br>Unnumbered · S to M | — |
| F77 | [Split Matrix routes by resource](architecture.md#9-restrs-holds-every-route)<br>Unnumbered · S to M | F70 |
| F78 | [Matrix pin loading and audited CI baseline structure (Server item 7)](architecture.md#7-repinning-matrix-requires-a-governed-ci-baseline-edit)<br>Unnumbered · S to M | — |
| F79 | [Lens model catalog and loaders (Lens item 3)](architecture.md#3-the-model-family-is-wired-in)<br>Unnumbered · M | F74 |
| F80 | [Lens per-stage limits and retained readiness failure categories (Lens item 6)](architecture.md#6-limits-and-load-failures-are-coarse)<br>Unnumbered · S | F84 |
| F81 | [Matrix database test groups, emulator tiers and conformance split](architecture.md#8-ci-runs-database-tests-by-name-and-no-emulator-tiers)<br>Unnumbered · S to M | F77 |
| F82 | [Version Matrix contracts, publish console profile and assess generated clients](architecture.md#7-the-contract-version-does-not-move)<br>Unnumbered · M<br>**D: contract version/grace policy; publisher and consumer changes together** | F73, 1.7.3-B4, F77, F78 |

### Telemetry and usage

The telemetry profile is scheduled. The usage store, timings and reports follow it. **Plan first** when an operator needs usage figures or a shared trace across the suite.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F83 | [Common logs, aliases and event catalogs](telemetry.md#work-units)<br>`T3` · S | 1.7.0-A4, F70, 1.7.2-B5 |
| F84 | [Lens logs, ops listener and metrics](telemetry.md#work-units)<br>`T2` · M | F74, 1.7.2-B5 |
| F85 | [Metric conventions and contract counters](telemetry.md#work-units)<br>`T5` · S | 1.7.2-B5 |
| F86 | [Request and trace context across the suite](telemetry.md#work-units)<br>`T4` · M | F83, F84 |
| F87 | [Optional trace export and no-content checks](telemetry.md#work-units)<br>`T6` · M | F86 |
| F88 | [Dashboards, alerts and telemetry values for current/planned charts](telemetry.md#work-units)<br>`T7` · M | F85, F87 |
| F89 | [Usage store, rollups and privacy controls; store first, controls before exposure](usage.md#work-units)<br>`UR1`, `UR13` · M + S<br>**D: store location, retention and privacy defaults** | 1.7.2-B6, 1.7.2-B5 |
| F90 | [Durable stage timings](usage.md#work-units)<br>`UR5` · M | F86, F89 |
| F91 | [Matrix report intake](usage.md#work-units)<br>`UR2` · S | F89 |
| F92 | [Lens usage figures](usage.md#work-units)<br>`UR3` · S | F84, F89 |
| F93 | [Usage metadata and grouping](usage.md#work-units)<br>`UR4` · S | F48, F89 |
| F94 | [Health scorecard and content/source health](usage.md#work-units)<br>`UR6`, `UR8` · M + S<br>**D: service objectives** | F91, F92 |
| F95 | [Answer usefulness and gap topics](usage.md#work-units)<br>`UR7` · M<br>**D: audited topic-example access; needs an enrolled embedding endpoint** | 1.7.1-B3, 1.7.1-B4, F89 |
| F96 | [Capacity advice and measured costs](usage.md#work-units)<br>`UR9`, `UR10` · M + M<br>**D: advisory only, separate unpriced use** | F93, 1.7.3-B1 |
| F97 | [Operator usage diagnostics](usage.md#work-units)<br>`UR11` · M | F94, F95, F96 |
| F98 | [Governed usage datasets](usage.md#work-units)<br>`UR12` · S | F89, F137, F139, F156 |

### Scale, operations, deployment and lifecycle

Release 1.7.1 takes the capability report. Release 1.7.3 takes the capacity baseline, version sources and support policy. Scale changes wait for that baseline. Qualification runs need approved environments and budgets. **Plan first** when a measurement shows a limit, or a buyer names a deployment target.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F99 | [Matrix backup and restore guide](operations.md#qualified-high-availability-and-disaster-recovery)<br>Unnumbered · S<br>**Document supported procedure and its verification limits; no paid drill prerequisite** | — |
| F100 | [Recovery-point and recovery-time targets](operations.md#qualified-high-availability-and-disaster-recovery)<br>Unnumbered · S<br>**D: state targets per deployment design; qualification remains separate** | 1.7.3-B3 |
| F101 | [CUDA distribution license review](lifecycle.md#lens-on-gpus-in-production)<br>Unnumbered · S<br>**D: maintainer license decision** | — |
| F102 | [Lens CPU/GPU Helm chart](deployment.md#lens-helm-chart-and-a-suite-chart)<br>Unnumbered · M<br>**GPU distribution follows license decision** | F76, F88, F101 |
| F103 | [Object-store versioning and replication guidance](operations.md#qualified-high-availability-and-disaster-recovery)<br>Unnumbered · S | — |
| F104 | [Server chart external PostgreSQL mode and required settings](deployment.md#external-database-mode-in-the-charts)<br>Unnumbered · S to M | F43 |
| F105 | [Suite chart wiring](deployment.md#lens-helm-chart-and-a-suite-chart)<br>Unnumbered · M | F102, F104 |
| F106 | [Console accessibility checks/fixes and translation catalogs](lifecycle.md#console-accessibility-and-translation)<br>Unnumbered · M + M<br>**External WCAG review remains separately gated** | F64 |
| F107 | [Replica coordination and shared rate reservations](scaling.md#work-units)<br>`SC1` · M | F72, 1.7.3-B1 |
| F108 | [Matrix bounded workers, admission and source fairness](scaling.md#work-units)<br>`SC6` · M | F77, 1.7.3-B1 |
| F109 | [Fair background work and quota integration](scaling.md#work-units)<br>`SC5` · M | 1.7.2-A5, 1.7.3-B1 |
| F110 | [Lens execution slots and admission alignment (Lens item 4); integrate existing stage limits](scaling.md#work-units)<br>`SC10` · M<br>**Measure defaults; reuse completed limits and logging** | F80, 1.7.3-B1 |
| F111 | [Freshness-checked read routing and connection budgets](scaling.md#work-units)<br>`SC2` · L<br>**D: eligible reads and primary fallback** | F107 |
| F112 | [Matrix connection reuse and bounded connector work](scaling.md#work-units)<br>`SC7` · M | F108 |
| F113 | [Resumable Matrix reconciliation](scaling.md#work-units)<br>`SC8` · L | F82, F112 |
| F114 | [Qualify the existing ONNX target on cloud and on-premises GPUs](lifecycle.md#lens-on-gpus-in-production)<br>Unnumbered · M<br>**E: GPU environments and paid-resource authority** | F101, F110 |
| F115 | [Retrieval tier integration and bounded caches](scaling.md#work-units)<br>`SC4` · L<br>**D: cache scope; reuse completed retrieval work** | F18 |
| F116 | [Several Matrix deployments: connection registry and keyed clients](deployment.md#several-matrix-deployments-per-server)<br>Unnumbered · not sized | F82 |
| F117 | [Bounded tensor batching](scaling.md#work-units)<br>`SC11` · M<br>**D/E: measured defaults and GPU qualification; recheck after batching** | F114 |
| F118 | [Tenant placement and reviewed migration](scaling.md#work-units)<br>`SC3` · L<br>**D: measured contention or residency need** | F111, F56 |
| F119 | [Placement across Matrix deployments](scaling.md#work-units)<br>`SC9` · M | F108, F116 |
| F120 | [Production chart controls and resource settings](deployment.md#production-settings-in-the-charts)<br>Unnumbered · S to M<br>**Autoscaling itself is a separate feature, SC13** | F105, 1.7.3-B1 |
| F121 | [Mixed-version compatibility rule and upgrade CI](operations.md#zero-downtime-upgrades)<br>Unnumbered · M + M<br>**D: compatibility rule; test both rollout overlap and upgrades with real data** | 1.7.3-B4, 1.7.3-B3, F107 |
| F122 | [Product preflight commands and ordered chart hooks](operations.md#zero-downtime-upgrades)<br>Unnumbered · M + S<br>**Preflight first, then hooks. The capability report that preflight reads is 1.7.1-A4** | F105, F121 |
| F123 | [Bounded autoscaling and drain policies](scaling.md#work-units)<br>`SC13` · M<br>**D: opt-in limits and drain policy** | F107, F108, F109, F110, F120 |
| F124 | [Offline bundles, model delivery and blocked-egress test](deployment.md#installation-without-internet-access)<br>Unnumbered · M | F57, F122, F123 |
| F125 | [Tested VM, on-premises and cloud deployment designs](deployment.md#tested-deployment-designs)<br>Unnumbered · L<br>**E: owners and authorized environments; cloud runs need cost authority** | F120, F122 |
| F126 | [Multi-replica HA/DR qualification](operations.md#qualified-high-availability-and-disaster-recovery) and [timed recovery checks](operations.md#coordinated-recovery-checks)<br>Unnumbered · L<br>**E: approved environments and paid-run authority** | F99, F100, F103, F108, F125 |
| F127 | [Active-passive region design and test](operations.md#multi-region-active-passive-deployment)<br>Unnumbered · L<br>**E: approved regional environments; one writer** | F42, F126 |
| F128 | [Regional capacity and recovery qualification](scaling.md#work-units)<br>`SC14` · L<br>**E: approved failover load and resource budget** | F118, F119, F127 |
| F129 | [Suite operator handbook and tested incident procedures](lifecycle.md#operator-handbook)<br>Unnumbered · M | F126 |
| F130 | [Agent capacity shares and scheduled-work limits](scaling.md#work-units)<br>`SC15` · M | F109, F158 |
| F131 | [OpenShift images, charts and qualification](deployment.md#openshift-support)<br>Unnumbered · M<br>**Optional; E: OpenShift test environment** | F124 |

### Reporting

Governed reports build on statement support, turn-time number checks and reviewed datasets. Structured business sources are in the connectors group.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F132 | [Power BI semantic-model adapter](reporting.md#work-units)<br>`RP13` · M<br>**D/E: reviewed vendor API and authorized environment** | F73, F44 |
| F133 | [Governed report definitions, versions and runs](reporting.md#work-units)<br>`RP1` · M<br>**D: Server report object** | 1.7.3-B4 |
| F134 | [Cited narrative with checked numbers](reporting.md#work-units)<br>`RP2` · M | 1.7.1-B3, F5, F133 |
| F135 | [Questions over governed metrics](reporting.md#work-units)<br>`RP3` · M | F1, F5 |
| F136 | [Reviewed dataset publication](reporting.md#work-units)<br>`RP5` · S<br>**D: classification and approved audiences** | 1.7.2-A4, 1.7.3-B5 |
| F137 | [Governed OData feed](reporting.md#work-units)<br>`RP6` · M | F136 |
| F138 | [Tableau and Looker semantic adapters, one at a time](reporting.md#work-units)<br>`RP14` · M each<br>**Optional; D/E: vendor API and environment** | F132 |
| F139 | [Approved Parquet snapshots](reporting.md#work-units)<br>`RP7` · M<br>**D: destination policy and two-person approval for compartmented exports** | F136 |
| F140 | [Explain API](reporting.md#work-units)<br>`RP8` · M | 1.7.2-A5, F134, F137 |
| F141 | [Protected report outputs](reporting.md#work-units)<br>`RP4` · M | F134, F155 |

### Agents and governed learning

Agents need identity, review, budgets and evaluation first. Certified answers are scheduled in 1.7.2. The other learning items need the curation set, usage measures or agent runs.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F142 | [Vocabulary learning](learning.md#work-units)<br>`LR3` · M | 1.7.2-B1, F3 |
| F143 | [Content-gap review proposals](learning.md#work-units)<br>`LR4` · S | 1.7.2-B1, F95 |
| F144 | [Agent definitions, immutable versions and runbook hashes](agentic.md#ag-01-agent-definitions-and-registry)<br>`AG-01` · M<br>**D: record shared semantics under accepted agent decision D9** | 1.7.0-A3 |
| F145 | [Durable run/step records, then autonomy enforcement](agentic.md#ag-02-run-records-and-run-states)<br>`AG-02`, `AG-07` · M + S<br>[Autonomy levels](agentic.md#ag-07-autonomy-levels) | F144 |
| F146 | [Agent identity and narrowed credential broker](agentic.md#ag-03-agent-identity-and-credential-broker)<br>`AG-03` · L | 1.7.1-B8, F144 |
| F147 | [Scoped Matrix journal reads for source-steward agents](agentic.md#6-agent-templates)<br>Unnumbered · not sized<br>**Publish/re-vendor any changed contract; reads remain scoped** | F82, 1.7.2-A7 |
| F148 | [Console Agents page](agentic.md#ag-15-console-agents-page)<br>`AG-15` · M | F144 |
| F149 | [Worker queue, claims and recovery](agentic.md#ag-04-run-queue-worker-claims-and-recovery)<br>`AG-04` · L | F145, F146 |
| F150 | [Run budget reservations and stop controls](agentic.md#ag-06-budgets-and-cost-accounting)<br>`AG-06`, `AG-10` · M + S<br>[Pause and stop switches](agentic.md#ag-10-pause-and-stop-switches) | 1.7.2-A5, F145, F146 |
| F151 | [Optional agent worker](agentic.md#ag-05-agent-worker)<br>`AG-05` · M | F1, 1.7.2-A8, F149, F150 |
| F152 | [Agent durable audit and tracing](agentic.md#ag-11-audit-and-tracing)<br>`AG-11` · S | F87, 1.7.3-B5, F145 |
| F153 | [Manual/API triggers, then bounded schedules](agentic.md#ag-12-manual-and-api-runs)<br>`AG-12`, `AG-13` · S + S<br>[Schedules](agentic.md#ag-13-schedules)<br>**Do not enable a template until its evaluation passes** | F150 |
| F154 | [One-use approval binding and two-person review](agentic.md#ag-08-approval-binding-and-two-person-approval)<br>`AG-08` · L | 1.7.2-A4, 1.7.2-B1, F145 |
| F155 | [Protected internal outputs and fixed audiences](agentic.md#ag-09-protected-outputs-and-publication)<br>`AG-09` · M | F145 |
| F156 | [Run views and outcome reporting](agentic.md#ag-17-run-views-and-reporting)<br>`AG-17` · M | F150 |
| F157 | [Agent dry runs and frozen evaluation](agentic.md#ag-16-dry-runs-and-evaluation-before-enabling)<br>`AG-16` · L<br>**E: separate budgeted authority for live evaluation; passing evidence before enablement** | F148, F151, F152, F154, F155 |
| F158 | [Event triggers with bounded causal chains](agentic.md#ag-14-event-triggers)<br>`AG-14` · M | F49, F153, F157 |
| F159 | [Agent definitions as code](agentic.md#ag-18-agent-definitions-as-code)<br>`AG-18` · S | F48, F144 |
| F160 | [Evaluate operator templates T4, T5 and T6](agentic.md#6-agent-templates)<br>Unnumbered · not separately sized<br>**D/E: require held-out assessment for each template** | 1.7.2-A7, F147, F130 |
| F161 | [Curated growing evaluation sets](learning.md#work-units)<br>`LR1` · M | 1.7.2-B1, 1.7.2-B4, F95 |
| F162 | [Reviewed agent-memory consolidation](learning.md#work-units)<br>`LR7` · M | F2, F157 |
| F163 | [Budgeted self-tuning retrieval candidates](learning.md#work-units)<br>`LR5` · L<br>**Optional; D: collection-owner opt-in and budget** | F161 |
| F164 | [External-runtime protocol and conformance](agentic.md#ag-19-external-runtime-protocol)<br>`AG-19` · M<br>**Optional; D: external runtime adopter** | F157 |
| F165 | [Tenant-local Lens fine-tuning](learning.md#work-units)<br>`LR6` · L<br>**Optional; D/E: customer hardware, data governance and model scope** | F79, F161 |

### Alternative databases and the Lens runtime

Each item needs committed demand: a customer who requires another database, or measurements that justify another Lens runtime. Managed PostgreSQL qualification is the first step and needs an approved service environment.

| Code | Feature, units and size | Needs first |
|---|---|---|
| F166 | [Managed PostgreSQL service qualification](alt-db.md#work-units)<br>`DB1` · S each<br>**E: approved service test environment; full multi-cloud deployment designs are not a prerequisite** | F104 |
| F167 | [Store guarantee traits and conformance suite](alt-db.md#work-units)<br>`DB2` · M<br>**Optional; D: committed demand for another backend** | 1.7.2-B6 |
| F168 | [Freeze Candle comparison inputs, then audit model mapping and licenses](onnx-v-candle.md#work-units)<br>`OC1`, `OC2` · M + S<br>**Optional; D: experiment, thresholds and target platforms** | 1.7.3-B1 |
| F169 | [SQL Server/Azure SQL store](alt-db.md#work-units)<br>`DB3` · L<br>**Optional; D/E: committed customer need and qualification** | F167 |
| F170 | [Explicit runtime catalog, Candle backend and verified weights/loading](onnx-v-candle.md#work-units)<br>`OC3`, `OC4` · M + M<br>**Optional; D: model implementation owner** | F79, F168 |
| F171 | [Matrix store traits and second backend](alt-db.md#work-units)<br>`DB5` · M to L<br>**Optional; Server backend must be proven first** | F169 |
| F172 | [CUDA package and platform checks](onnx-v-candle.md#work-units)<br>`OC5` · M<br>**Optional; D: platform floor and distribution obligations** | F76, F170 |
| F173 | [Oracle store](alt-db.md#work-units)<br>`DB4` · L<br>**Optional; D/E: customer demand and engine qualification** | F167 |
| F174 | [Candle execution-slot and batching integration](onnx-v-candle.md#work-units)<br>`OC6` · M<br>**Optional** | F117, F170 |
| F175 | [Distributed PostgreSQL-compatible engine assessment](alt-db.md#work-units)<br>`DB6` · M<br>**Optional; D: measured need and chosen engine** | F167 |
| F176 | [Approved CPU/GPU comparison and runtime decision](onnx-v-candle.md#work-units)<br>`OC7` · L<br>**Optional; E: hardware/cost authority; retaining ONNX is a valid result** | F172, F174 |
| F177 | [Distinct model identity, shadow evaluation, re-index and rollback](onnx-v-candle.md#work-units)<br>`OC8` · L<br>**Optional; D: accepted candidate only** | F176 |
| F178 | [Candle CPU quantization or Metal investigation](onnx-v-candle.md#work-units)<br>`OC9` · M<br>**Optional; D: separate scope; not required for Candle CUDA** | F176 |

### Proposals without work units

These proposals have no work-unit IDs. They are decisions or follow-on
projects, not forgotten units.

| Option and source | Source size | Prerequisites and reason it waits |
|---|---|---|
| [Assurance and governance services](ai-assurance-and-governance.md) | Not sized as units | Four Server proposals: a citation check, answer regression tests, permission rehearsals and an evidence pack. Review existing capabilities and the review queue (1.7.2-B1) first. |
| [Code Mode beyond large tables](codemode.md#uses-beyond-large-tables) | Not sized as units | Four small extensions and five larger ones. The 1.7.0 tool and its accuracy evaluation come first and show which uses agents attempt. Each larger extension needs its own decision record. |
| [Cloud marketplace listings](deployment.md#cloud-marketplace-listings) | Not sized here | Suite chart, external database mode, TLS/secrets and cloud qualification; seller onboarding and marketplace acceptance depend on outside parties and maintainer decisions. |
| [Terraform provider or Kubernetes operator](administration.md#configuration-as-code) | L | The declarative bundle and apply command first. Add a new runtime/controller only for demonstrated deployment demand. |
| [Outside security assessment](compliance.md#compliance-mapping-and-security-assurance) | Not sized | Threat models and a reference deployment first; budget and maintainer selection of an assessor remain open. The whitepaper must state what has actually been assessed. |
| [Commissioned accessibility review](lifecycle.md#console-accessibility-and-translation) | Not sized | Automated checks and fixes first; the independent WCAG review requires a budget. Automated checks alone are not an external conformance assessment. |
| [SAP HANA and legacy ECC RFC/BAPI options](connectors.md#sap-connectors) | Not sized here | Demonstrated customer demand, source authorization and distribution/licensing decisions. SAP OData is the planned SAP connector; do not imply interactive queries or support for every SAP access route. |
| [A separate console process](architecture.md#9-the-console-is-html-strings-inside-the-server-binary) | Not separately sized | Extracted console and admin API first; an extra deployment unit needs a reason. |
| [Additional primary-store engines](alt-db.md#decisions-needed) beyond the table's candidates | L per relational engine in the source summary | Customer need and full conformance first. NoSQL/warehouse primary stores are not proposed; use supported source/export paths instead. |
| [SQL/ODBC/JDBC BI access](reporting.md#decisions-needed) | Not sized | Revisit on demand after governed feeds and snapshots. |
| [Higher-authority or external agent effects](agentic.md#2-decisions) | Not proposed for this scope | Accepted decisions keep operator actions with people and outputs internal. A broader design and authority would be separate work. |
| [Patched RSA dependency](maintenance.md#token-validation-library-update) | Within the maintenance proposal; no separate size | Wait for a suitable stable patched release. The token-verifier update does not depend on inventing one. |

### Ownership where proposals overlap

Overlapping proposals have one owner:

- Console extraction covers Server items 1 and 9; later feature extraction
  finishes the remaining crates.
- Matrix item 6 has two explicit stages: temporary default-workspace exclusion,
  then qualified registration and restoration. Explicit connector tests remain.
- Lens item 6 owns stage limits and readiness failures. Its execution-slot
  item 4 then integrates those controls; batching is separate.
- Capacity work includes the operations sizing method and initial baseline.
  Later scale changes rerun affected scenarios as acceptance work.
- Review [evidence changes](administration.md#changes-to-evidence-already-used)
  with F49, [key recovery](data-protection.md#customer-managed-encryption-keys)
  with F52 and F54, and [regional failback](operations.md#multi-region-active-passive-deployment)
  with F100 and F127. Estimate additions separately. Existing dependencies
  and qualification approvals still apply.
- Review the [dedicated suite profile](deployment.md#dedicated-suite-per-tenant)
  with tenant lifecycle (F56), recovery targets (F100) and deployment
  qualification (F125). Review [operation receipts and retirement](administration.md#recovering-a-tenant-operation)
  with F56 and interrupted handovers with the conditional SC3 migration
  work (F118). Size any additional work before scheduling it.
- Review [telemetry interoperability](telemetry.md#7-checking-a-deployment-with-other-services)
  with T1, T4, T6 and T7. Review the
  [support export](usage.md#u9-operator-diagnostics) with UR11 and UR13.
  Estimate any additional implementation work before scheduling it.
- Review [bounded evidence reads](application-apis.md#bounded-evidence-reads)
  with UX2 (F8) and their resource limits with tenant quotas (1.7.2-A5).
  Estimate the extension separately before adding implementation work.
- Core indexes precede retrieval/cache integration. Chart resource controls
  precede autoscaling. Signing is workflow wiring applied to every chart revision;
  offline packaging waits for finished controls, drain behavior and upgrade hooks.
- Scoped Matrix journal reads are new work distinct from Server operator tools.
  Their contract and scoped authorization must exist before source-steward evaluation.

### Decisions that would reorder these items

Resolve each choice on its owning page. The
[thirty accepted enterprise-readiness items](README.md), and the accepted
[core](core.md#decisions), [telemetry](telemetry.md#decisions) and
[agent](agentic.md#2-decisions) decisions, remain constraints. Selecting an
item does not authorize a publication, a paid run or a hosted service.

| Decision source | What changes in the order or scope |
|---|---|
| [Architecture boundaries](architecture.md#suggested-order) | Contract version and grace rules affect F82. Non-exhaustive adapter enums wait for a major interface. A separate console process stays deferred. |
| [Core semantics](core.md#work-units) and [agent D9](agentic.md#2-decisions) | Record/export agreed semantics before 1.7.0-A2 and F144 consume them. This is contract preparation, not reopening accepted authority decisions. |
| [Support policy](lifecycle.md#support-and-version-policy) and [edition boundary](lifecycle.md#edition-and-licensing-boundary) | Set support, deprecation and open/separate boundaries at 1.7.3-B3, with 1.7.3, before compatibility promises, framework packages and backend support claims. |
| [Erasure design](data-protection.md#data-residency-legal-hold-and-erasure) | Key scope, historical reads and backups govern encryption through tenant deletion. A regulated buyer can advance that chain; unresolved erasure keeps deletion deferred. |
| [Deployment targets](deployment.md#tested-deployment-designs), [recovery](operations.md#qualified-high-availability-and-disaster-recovery) and [FIPS](data-protection.md#fips-140-cryptography) | Select required clouds, restricted networks and crypto boundaries. Only their qualification branches move; each still needs environment and cost authority. Recovery documentation does not wait for those runs. |
| [Content](content.md#decisions-needed) | First languages determine F10 and F11. Frozen cases precede a support claim. Generated-text marking constrains transcripts/images. |
| [Onboarding](onboarding.md#decisions-needed) and [trial boundary](architecture.md#adoption-pages) | Sample licensing and certificate policy gate F60. Resolve the Try a question page against the published-image/no-trial-only-code boundary; use wrapper-level loopback acknowledgement. A reusable console addition, if needed, follows the console refactor. Generic template coverage affects F61. |
| [Quality](quality.md#decisions-needed) | Repository and baseline choices affect 1.7.0-A7 and 1.7.1-B1. Named-product comparisons add evidence work without blocking the customer kit. F65 waits for the selected published release and separate publication authority. |
| [Shared results](application-apis.md#decisions-needed) | Retain the configurable 30-day default at F9. Require an explicit audited action to change existing expiries. |
| [Integrations](integrations.md#decisions-needed) | Repository choice changes packaging. Live queries and held-back unmapped labels remain requirements. Copying content into another index needs a new governance design. |
| [Usage storage and privacy](usage.md#decisions-needed) | A separate analytics store adds infrastructure before F89. Set per-user defaults, suppression and topic-example access before exposure, especially F95. |
| [Usage costs and actions](usage.md#decisions-needed) | Keep unpriced use separate at F96. Automatic advisor actions need a separate authority design; advice remains advisory and chart autoscaling explicitly configured. |
| [Scale workloads and topology](scaling.md#decisions-needed) | Choose workload/objectives at 1.7.3-B1, before 1.7.3. Measured database contention advances routing/placement; queue contention advances workers. No external broker is assumed. |
| [Read, cache and Lens policy](scaling.md#decisions-needed) | Read eligibility gates F111; cache scope gates F115. Conservative Lens defaults remain until slot/GPU/batching measurements. Autoscaling follows coordination and drain checks. |
| [Report ownership and export](reporting.md#decisions-needed) | Moving definitions to Matrix changes F133 and its consumers. Snapshot destinations and two-person approval gate F139; the live feed can proceed independently. |
| [Explain calls](reporting.md#decisions-needed) | Apply caller quotas and collection budgets before returning explanations. |
| [Learning](learning.md#decisions-needed) | Exact/normalized certified-answer matching keeps 1.7.2-B2 bounded; semantic matching needs evidence. Owner budgets and customer-local training gate F163 and F165. |
| [Database choices](alt-db.md#decisions-needed) | Managed PostgreSQL qualification (F166) stays the first database step, needing external-database chart mode rather than every cloud deployment design. Committed SQL Server/Oracle demand selects a backend after guarantee traits and full conformance. |
| [Candle](onnx-v-candle.md#decisions-needed) | Set experiment boundary, numeric precision, tolerances, owner and platform floor before comparison. Retaining ONNX ends migration; accepting Candle requires F177 and does not automatically select quantization or Metal. |
