<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Usage reporting and analytics

This page proposes how business owners and administrators would see,
across the whole suite:
- how well the system is running;
- how it is used;
- how useful it is;
- what to change or scale to improve response times and value.

It is about Munarium's own usage. Business reporting on customer data is
covered in [Reporting and business intelligence](reporting.md).

Nothing on this page is decided. Each proposal (`U1` to `U11`) states the
design, its size and its dependencies, so a plan can take all of them or a
selection. The "1.6 today" statements were checked at Server `467e087` and Matrix
[`6c8468c`](https://github.com/iokaio/munarium-matrix/tree/6c8468c50235b74212408c44ecb193dc8b8a7e1d).

## The questions this answers

| Reader | Questions |
|---|---|
| Business owner | Who uses it, and is use growing? Which teams and applications get value? What does it cost per team and per answer? Are people getting good answers? |
| Administrator | Is it healthy? Where is time spent in a slow answer? What is about to run out: capacity, budget, queue? Which sources or collections need attention? |
| Knowledge owner | Which documents are cited, and which never are? What do people ask that the content cannot answer? Which sources are stale? |
| Capacity planner | How close is each component to its limits? When will we need more replicas, Lens capacity or budget? |

## 1.6 today

The suite already records much of the raw data. It is spread across
products and replicas, kept only for short windows, and has no business
dimensions or usefulness measures.

### Server

Server records an interaction row for each request, with uid, tenant,
plane, route, status, latency and capped request and response bodies
(`MUNARIUM_INTERACTION_BODY_MAX`). The management reports read from it
([REST reference](../../server/docs/api/rest.md)):

| Report | What it shows |
|---|---|
| `/v1/reports/usage` | Use grouped by uid, session, runbook or collection |
| `/v1/reports/timeseries` | Count, 4xx, 5xx, p50 and p95 per plane (REST, gRPC, MCP), over 1 hour, 24 hours, 7 days or 30 days |
| `/v1/reports/endpoints` | Busy or failing routes, by route template |
| `/v1/reports/runbooks`, `/v1/reports/sessions` | Runbook and session activity |
| `/v1/reports/evidence` | Turns, refusals, completeness and latency per evidence layer. Shows which layer is quietly refusing while answers still return 200 |
| `/v1/reports/inference` | Inference availability, stage latency and fallback counts |
| `/v1/reports/cost`, `/v1/reports/budgets`, `/v1/reports/budget-usage`, `/v1/reports/money` | Token cost, today's spending against caps, and optional monetary accounting |
| `/v1/reports/matrix` | Whether Matrix is configured, the circuit-breaker state and declared data views |
| `/v1/reports/scale` | The answering replica's pools, admission slots, build backlog and live replica membership. Each replica answers only for itself |
| `/v1/reports/audit`, `/v1/reports/console-actions` | The interaction audit trail and reviewed console writes |

Other views:
- **Console.** Shows Traffic, Endpoints, Usage, Health and Matrix Status
  pages from these reports ([console guide](../../server/docs/guides/console.md)).
- **Metrics.** `/metrics` carries request, provider, admission, database
  pool, index build and MCP metrics, without tenant or user labels.

### Matrix

Matrix has its own reports:
- `activity`;
- `budgets`;
- `checkpoints`;
- `drift`;
- `queues`;
- `refusals`;
- `sync-runs`;
- `verifications`.

It also has a journal of every query and operator action, and a `/metrics`
endpoint
([Matrix server](https://github.com/iokaio/munarium-matrix/tree/6c8468c50235b74212408c44ecb193dc8b8a7e1d/src/munarium-matrix-server/src)).

### Lens

Lens reports readiness and limits at `/readyz` and nothing else. It has no
metrics ([telemetry](telemetry.md#16-today)).

### Gaps

| Gap | Effect |
|---|---|
| No suite-wide view | Server, Matrix and Lens are reported separately, and replica diagnostics are per pod |
| Short windows, no rollups | The longest window is 30 days, computed from raw rows. No trends over quarters, and raw rows hold request bodies that should not be kept that long |
| No business dimensions | Use is grouped by uid, collection or runbook, not by team, application, cost center or use case |
| No usefulness measures | Nothing records whether answers were supported, followed up, rated or left unanswered |
| No time breakdown | p95 latency is known per plane, not where the time went: waiting, retrieval, reranking, Matrix, model generation |
| No capacity view | Limits are visible one at a time. Nothing forecasts when they will be reached or recommends what to scale |
| Cost without value | Token cost is known. Cost per answer, per team or per outcome is not |
| No export | Usage data is JSON in the console. BI tools cannot read it |

## Principles

1. **Aggregates by default.** Usage reports show counts, rates and
   percentiles for groups. Per-user detail is a separate, management-only
   view, used for a stated purpose and recorded in the audit.
2. **Small groups are hidden.** Business reports suppress any group with
   fewer than five distinct users, so a report cannot single out a person.
   The threshold is configurable per tenant.
3. **No question text in usage data.** The usage store holds no question
   text, answers or document content. Topics come from clustering
   ([U5](#u5-answer-usefulness-and-content-gaps)), and examples stay behind
   management access.
4. **Raw rows are short-lived; aggregates are long-lived.** Interaction
   rows keep their current retention rules. Hourly and daily aggregates
   are kept for years and contain no content.
5. **Tenant isolation holds.** A tenant sees only its own usage. A
   deployment-wide view for the service operator shows totals without
   tenant detail unless the operator holds management rights for each
   tenant.
6. **Recommendations are advice.** The system explains what it would
   change and why. People make the change, as for every operator action.

## Proposals

### U1 Usage store and rollups

**What.** A durable usage store with hourly and daily aggregates across
Server, Matrix and Lens.

**Design.**
- **Collection.** A rollup job in Server reads:
  - interaction rows;
  - session turns and their evidence-layer decisions;
  - MCP invocations;
  - index build jobs;
  - Matrix's reports through its management API;
  - Lens metrics.
- **Facts.** It writes fact rows with these dimensions:
  - tenant;
  - application (credential);
  - business labels ([U2](#u2-business-labels));
  - collection and runbook;
  - plane and route template;
  - tool set and tool;
  - agent and agent version, once [agents](agentic.md) exist;
  - outcome class;
  - product.
- **Measures:**
  - request counts;
  - distinct users;
  - latency percentiles;
  - tokens, priced cost and unpriced use;
  - refusals by reason;
  - citations and support results.
- **Retention.** Hourly rows are kept for 90 days and daily rows for
  three years, both configurable.
- **Rollup behavior.** Rollups can be re-run for a window. Their results
  are the same each time, so a late Matrix report or a replica outage can
  be filled in afterwards.
- **Fleet view.** This replaces per-replica reading for trends. The live
  `/v1/reports/scale` report stays for current state.

**Size.** M.

**Depends on.** Nothing new. Lens figures need [telemetry T2](telemetry.md#work-units).

### U2 Business labels

**What.** Usage grouped the way the business thinks about it.

**Design.**
- **Labels.** Administrators attach labels to applications (credentials),
  collections, runbooks and agents: business unit, cost center, use case,
  environment (production or test). Labels come from a short list each
  tenant defines.
- **Grouping.** Reports group and filter by any label.
- **Unlabeled use.** Shown as "unlabeled", never hidden.
- **Where they are set.** In the console, or through
  [configuration as code](administration.md#configuration-as-code).

**Size.** S.

**Depends on.** U1. Per-application labels work best with the [application
credential lifecycle](identity.md#application-credential-lifecycle).

### U3 Service health scorecard

**What.** A single answer to "is it running well?", for each product and
for the suite.

**Design.**
- **Service-level objectives.** Each deployment sets targets for:
  - availability: share of requests not failing for server-side reasons;
  - latency: p95 per plane and per key route;
  - freshness: Matrix sync lag per source.
- **Error budgets.** The scorecard shows the remaining error budget for
  the period, and the burn rate.
- **Two kinds of refusal.** Refusals are split into:
  - expected: denied access, budget reached, out of policy;
  - unexpected: a dependency unavailable, a layer refusing, a timeout.

  Only unexpected refusals count against reliability.
- **Coverage.** Server, Matrix and Lens appear side by side, with the
  version of each.
- **Alerts.** Fast budget burn raises a Needs attention entry and, once
  available, an [event](administration.md#events-and-webhooks).

**Size.** M.

**Depends on.** U1. Lens figures need telemetry T2.

### U4 Where the time goes

**What.** A breakdown of response time by stage, so administrators know
what to fix or scale.

**Design.**
- **Stage timings.** Each session turn and MCP call records the
  milliseconds it spent in each stage. No content is recorded.

  | Stage | What it covers |
  |---|---|
  | Admission wait | Time queued before a slot was free |
  | Lexical retrieval | Keyword search |
  | Semantic retrieval | Embedding and vector search |
  | Lens rerank | Reranking through Lens |
  | Matrix | The call to Matrix, plus the time the source took |
  | Model generation | Time to first token and total |
  | Evidence assembly and checks | Building and checking the answer |

- **Reporting.** The usage store keeps percentiles per stage, so a
  report can show, for example: "p95 of 4.2 s for runbook X: 61% model
  generation, 22% Matrix, 9% admission wait".
- **Traces.** These durable timings complement traces from the
  [telemetry](telemetry.md#4-optional-trace-export-with-opentelemetry)
  work. Traces show single requests; stage timings show trends.

**Size.** M.

**Depends on.** U1.

### U5 Answer usefulness and content gaps

**What.** Measures of whether people get useful answers, and what the
content cannot answer.

**Design.**
- **Measures per collection, runbook, tool set and business label:**

  | Measure | Meaning |
  |---|---|
  | Supported answers | Share of answer statements with supporting citations, from core [statement support](core.md#statement-level-answer-support) |
  | Empty answers | Share of questions with no usable evidence |
  | Skipped collections | How often a turn skipped a collection, and why |
  | Layer refusals | Refusals per evidence layer (exists in `/v1/reports/evidence`) |
  | Follow-up rate | Share of answers followed by a rephrased question in the same session |
  | Feedback | Ratings and flags from users, through the core [answer feedback](core.md#answer-feedback-and-quality-tracking) |

- **Content gaps.**
  - Unanswered and poorly supported questions are grouped into topics,
    using Lens embeddings, on a schedule.
  - Reports show each topic's size, trend and the collections searched.
  - Example questions in a topic are visible only to management users
    and knowledge owners, under the same access rules as the source
    sessions, and the access is audited.
- **Action.** A knowledge owner can turn a gap topic into a curation task.
  Once agents exist, the [knowledge curation
  template](agentic.md#6-agent-templates) can pick it up.

**Size.** M.

**Depends on.** U1, core C11 (statement support) and core answer feedback
(C5). Topic grouping needs Lens or another enrolled embedding endpoint.

### U6 Content and source health

**What.** What the content owners should look after.

**Design.**
- **Per collection:**
  - document count;
  - last ingest;
  - share of documents cited in the last 30 and 90 days;
  - documents never cited;
  - most-cited documents;
  - superseded documents still being cited;
  - index version age.
- **Per Matrix source.** Built from Matrix's existing reports:
  - sync lag;
  - last successful sync;
  - drift and verification failures;
  - refusal reasons;
  - query volume;
  - budget use.
- **Combined.** A list of the collections and sources that most need
  attention, ranked by how much they are used.

**Size.** S to M.

**Depends on.** U1.

### U7 Capacity and scaling advisor

**What.** How close each component is to its limits, when it will reach
them, and what to change.

**Design.**
- **Utilization.** Over time, for:
  - Server admission slots per plane;
  - the database connection pool;
  - the build queue;
  - Matrix queues and source budgets;
  - Lens admission and model run time;
  - provider token budgets and rate-limit refusals;
  - replica count against configured count.
- **Forecasts.** A simple trend model shows when each limit will be
  reached at current growth, with its uncertainty.
- **Recommendations.** Rules that state the evidence and the expected
  effect, and link to the
  [sizing guide](operations.md#sizing-guide-and-performance-baselines).
  Examples:

  | Signal | Recommendation |
  |---|---|
  | Admission waits are a large share of p95, and CPU is below target | Raise admission slots, or add a Server replica |
  | Lens rerank dominates p95, and Lens admission is saturated | Add a Lens replica or a GPU node; see [Lens on GPUs](lifecycle.md#lens-on-gpus-in-production) |
  | Matrix time dominates, from one source | Move that source's views to a replica database or a materialized table |
  | Daily budget is reached before the day ends | Raise the budget, or cap the runbooks using it most |
  | Semantic retrieval is slow on large collections | Use the approximate semantic index proposed in [core](core.md#retrieval-filters-and-scale) |
  | Build jobs wait longer than the target | Add a builder replica |

- **Advice only.** The advisor never changes configuration. Each
  recommendation links to the console page or guide where a person makes
  the change.

**Size.** M.

**Depends on.** U1, U4. Lens figures need telemetry T2.

### U8 Cost and value

**What.** What the suite costs, who uses that spend, and what it delivers.

**Design.**
- **Model cost.** Priced model cost from the existing money accounting,
  with unpriced use shown separately, never as zero.
- **Infrastructure cost.** Administrators enter unit costs, such as cost
  per Server replica-hour, Lens GPU-hour or GB of storage. The suite
  combines them with measured use. Entered costs are labeled as
  estimates.
- **Cost views:**
  - cost per answer, per collection, per runbook, per agent and per
    business label;
  - budget burn forecasts.
- **Value.** Shown as the measured outcomes, never as an invented
  return-on-investment figure:
  - answers given;
  - supported answers;
  - agent proposals accepted;
  - questions resolved without escalation.

  The business may add its own value assumptions, such as minutes saved
  per supported answer. Each is recorded with its owner and shown as an
  assumption.

**Size.** M.

**Depends on.** U1, U2.

### U9 Usage pages in the console

**What.** A Usage section in the console, for both audiences.

**Design.**
- **Executive overview:**
  - active applications and users, with small groups hidden;
  - questions and answers;
  - supported-answer rate;
  - health scorecard;
  - cost;
  - top business labels;
  - trend over 12 months.
- **Administrator pages:**
  - health (U3);
  - time breakdown (U4);
  - usefulness and gaps (U5);
  - content and source health (U6);
  - capacity (U7);
  - cost (U8).
- **Drill-down.** Every chart links to the filtered list behind it.
- **Monthly report.** A scheduled usage report built as a governed report
  ([reporting R1 and R4](reporting.md#r1-governed-report-definitions)) and
  published to a fixed audience as PDF or Excel.

**Size.** M.

**Depends on.** U1 to U8 for each page. Pages can ship as their data
becomes available.

### U10 Usage data in BI tools

**What.** Usage data in the organization's own BI tools.

**Design.**
- **Datasets.** The usage store's aggregates published as datasets through
  the [governed BI data service](reporting.md#r5-governed-bi-data-service),
  with the same suppression and access rules.
- **Templates.** Power BI, Tableau and Superset templates from the
  [suite analytics pack](reporting.md#r8-suite-analytics-pack).
- **Grafana.** Live operational dashboards, from the telemetry work.

**Size.** S once reporting R5 exists.

**Depends on.** U1, reporting R5 and R8.

### U11 Privacy controls for usage data

**What.** Settings that keep usage reporting within an organization's
privacy rules.

**Design.**
- **Per-tenant settings:**
  - the suppression threshold;
  - whether per-user views are allowed at all;
  - retention of hourly and daily rows;
  - whether gap-topic examples may be shown.
- **Audit.** Every per-user view and every example shown is recorded.
- **Pseudonymous IDs.** With the
  [log redaction setting](telemetry.md#1-one-log-format), usage reports
  show keyed pseudonyms instead of uids.

**Size.** S.

**Depends on.** U1.

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| UR1 | Usage store, rollup job, retention (U1) | Server | M | None |
| UR2 | Matrix report intake into rollups (U1) | Server, Matrix | S | UR1 |
| UR3 | Lens usage figures (U1) | Lens, Server | S | Telemetry T2 |
| UR4 | Business labels (U2) | Server, clients | S | UR1 |
| UR5 | Stage timings on turns and MCP calls (U4) | Server | M | UR1 |
| UR6 | Health scorecard and objectives (U3) | Server | M | UR1 |
| UR7 | Usefulness measures and gap topics (U5) | Server | M | UR1, core C5, C11 |
| UR8 | Content and source health (U6) | Server | S | UR1, UR2 |
| UR9 | Capacity advisor (U7) | Server | M | UR1, UR5 |
| UR10 | Cost and value (U8) | Server | M | UR1, UR4 |
| UR11 | Console Usage section and monthly report (U9) | Server | M | UR1 to UR10 as available; reporting RP1, RP4 |
| UR12 | Usage datasets and templates (U10) | Server, `munarium-bi` | S | UR1, reporting RP6, RP12 |
| UR13 | Privacy controls (U11) | Server | S | UR1 |

## Choosing a scope

| Scope | Units | What it delivers |
|---|---|---|
| **Running well** | UR1, UR2, UR5, UR6, UR13 | Health scorecard and time breakdown across Server and Matrix, with long-term trends |
| **How it is used** | Running well plus UR4, UR10, UR11 (overview pages) | Adoption, business labels, cost per team and an executive overview |
| **How useful it is** | UR7, UR8 on top of UR1 | Supported-answer rates, content gaps and content health |
| **Scale and improve** | UR3, UR9 on top of Running well | Capacity forecasts and scaling recommendations, including Lens |
| **Full** | All | Everything on this page, with BI export |

## Decisions needed

1. **Where the usage store lives.** In Server's database, or a separate
   analytics store? **Recommendation:** Server's PostgreSQL, in its own
   schema with additive migrations. The aggregates are small, and a
   separate store would add a component to deploy. Revisit if aggregate
   volume grows beyond what the sizing guide allows.
2. **Per-user views.** Allowed by default, or off until a tenant turns them
   on? **Recommendation:** off by default. Management users can turn them
   on per tenant, and each use is audited.
3. **Suppression threshold.** **Recommendation:** five distinct users by
   default, configurable per tenant, never below three.
4. **Gap-topic examples.** May knowledge owners see example questions?
   **Recommendation:** yes, under the same access rules as the sessions
   they came from, with each view audited and examples kept for at most
   the raw interaction retention.
5. **Value assumptions.** Should the suite show estimated value, such as
   time saved? **Recommendation:** only figures the business enters, shown
   as assumptions with an owner, never computed by the suite.
6. **Scaling actions.** Should the advisor be able to apply changes?
   **Recommendation:** no in 1.7. It recommends; people act through the
   console or deployment tooling.
