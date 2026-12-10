<!-- SPDX-License-Identifier: Apache-2.0 -->
# 1.7 roadmap: Reporting and business intelligence

This page proposes how the Munarium suite takes part in reporting and
business intelligence (BI). It covers two routes:
- **Directly.** Server produces governed, AI-written reports whose numbers
  come from sealed evidence and whose statements carry citations.
- **Through BI tools.** A select set of popular BI stacks reads governed
  datasets from the suite, and asks Munarium to explain the numbers they
  show.

Nothing on this page is decided. Each proposal (`R1` to `R8`) states what
1.6 does today, the design, its size and its dependencies, so an
implementation plan can take all of them or a selection.
[Choosing a scope](#choosing-a-scope) gives example selections.

The "1.6 today" statements were checked at Server `467e087` and Matrix
[`6c8468c`](https://github.com/iokaio/munarium-matrix/tree/6c8468c50235b74212408c44ecb193dc8b8a7e1d).

## Summary

- **Munarium's advantage is trustworthy numbers with explanations.**
  - Matrix runs only reviewed queries and seals their exact results.
  - Server cites sealed rows and recomputes declared totals from them.
  - Documents explain why a number moved.

  A BI tool shows the number. Munarium can show where it came from and
  what the documents say about it.
- **Direct reports.** Versioned report definitions combine sealed tables
  with cited narrative. They are rendered as HTML, PDF, Word and Excel,
  and published to fixed audiences on a schedule.
- **BI tools.** A read-only, governed data service: an OData (Open Data Protocol)
  HTTP feed for live queries, plus Apache Parquet columnar snapshots for
  lakehouses and warehouses. On top of that sit:
  - an "explain this number" API that BI tools call for cited
    commentary;
  - connectors and extensions for Power BI (with Fabric and Excel),
    Tableau, Looker, Qlik Sense, Apache Superset and Grafana.
- **Shared metric definitions.** Matrix would read the metrics already
  defined in a customer's Power BI, Tableau or Looker semantic layer, so
  Munarium and the dashboards agree on what a metric means.

## 1.6 today

| Capability | Where | What it does | Limit for reporting |
|---|---|---|---|
| Verified queries | Matrix [Mode B](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/guides/mode-b-query.md) | Runs reviewed `QueryContract`s, `MetricView`s over a metric layer the source owns (Databricks, Cube, dbt), and `DataView`s over one fact table. A model never writes SQL. Results are sealed as evidence | No feed for BI tools; results are reached one question at a time |
| Query documents | Matrix [query documents](https://github.com/iokaio/munarium-matrix/blob/6c8468c50235b74212408c44ecb193dc8b8a7e1d/docs/guides/query-documents.md) | Run several reviewed contracts for a declared date and publish their sealed results as a dated Markdown document | Markdown only; no narrative, schedule or audience |
| Sealed evidence | Server [REST reference](../../server/docs/api/rest.md) | `POST /v1/evidence` seals an artifact. `GET /v1/evidence/{id}/rows` returns up to 1,000 rows per call as canonical CSV, audited per call. Parquet is sealed but not decoded. Legal holds block purging | Paged CSV is too slow for BI refreshes |
| Evidence hierarchy | Server [evidence hierarchy](../../server/docs/guides/evidence-hierarchy.md) | Answers combine document hits and complete tables in a declared order. Citations name sealed row IDs. Declared totals are recomputed from sealed cells | Per-answer only; no report object |
| Reports API | Server REST reference | Management reports such as `usage`, `audit`, `cost`, `budgets`, `money`, `timeseries`, `evidence` and `inference` | Operational data about Munarium, not business reporting; JSON only |
| Console dashboards | Server [console guide](../../server/docs/guides/console.md) | Server-rendered dashboards over the reports API | Fixed views for operators |
| Metrics | Server and Matrix `/metrics` | Prometheus text, which Grafana reads already | Operational only |
| Office files as input | Server [citation locators](../../server/docs/reference/citation-locators.md) | XLSX, XLS, ODS and CSV are cited to the cell, and DOCX to the paragraph | Input only; no Office output |

No BI connector, OData feed, warehouse export or BI extension exists.

## Principles

1. **Numbers come only from sealed evidence.** A figure in a report or
   narrative must trace to a sealed cell, or to a declared derivation
   recomputed from sealed cells. A model may choose among reviewed
   queries and fill their typed parameters. It never writes SQL, DAX,
   LookML or any other query at question time.
2. **Every statement is cited.** Narrative statements cite document
   passages or sealed rows. A statement without support is removed, or
   marked unsupported using the statement checks proposed in
   [core](core.md#statement-level-answer-support).
3. **The same authorization everywhere.** A BI user sees only what their
   credential may see in Server and Matrix: tenant, access level,
   compartments and query scopes. A feed never runs with a broader
   service identity than the person or application using it.
4. **Copies leaving the suite are governed exports.** A snapshot written
   to a warehouse is outside Munarium's control once written. Each
   exported dataset is approved, labeled, recorded in the audit and
   limited to the data its destination is allowed to hold
   ([decision 2](#decisions-needed)).
5. **Freshness and point in time are explicit.** Every dataset and report
   carries its `as_of` date, the sealed evidence IDs it used and when it
   was produced. Re-running a report for the same `as_of` reproduces the
   same numbers.
6. **No content in telemetry.** Report and feed activity follow the
   [telemetry profile](telemetry.md#principles).

## Proposals

### R1 Governed report definitions

**What.** A report becomes a versioned object in Server. It is to
reporting what a runbook is to retrieval.

**1.6 today.** Matrix query documents publish dated Markdown from several
reviewed contracts. Server has no report object.

**Design.**
- **Contents of a report definition:**
  - title, owner, tenant and audience;
  - an `as_of` rule, such as "last business day";
  - an ordered list of sections.
- **Section types:**
  - **Table.** One reviewed Matrix contract, metric view or data view,
    with fixed parameters, rendered from its sealed result.
  - **Chart.** A table section drawn as a bar, line or stacked chart,
    from the same sealed cells.
  - **Narrative.** A question answered with citations from named
    collections and earlier table sections ([R2](#r2-cited-narrative-on-numbers)).
  - **Findings.** Open disputes and findings from the ledger for the
    report's scope.
- **Versions.** Each saved definition is immutable and hashed, like agent
  versions in [AG-01](agentic.md#ag-01-agent-definitions-and-registry).
- **Report runs.** A run produces a report instance that records:
  - every evidence ID used;
  - the model and runbook versions;
  - any sections that failed, which are labeled in the output rather
    than left out silently.
- **Disputes.** A disputed claim stays visible in the report.

**Size.** M.

**Depends on.** Matrix verified queries, which exist. Narrative sections
need R2.

### R2 Cited narrative on numbers

**What.** AI-written commentary that explains the numbers in a report or
dashboard, citing both the sealed figures and the documents that explain
them.

**1.6 today.** An answer can combine document hits and complete tables in
one response, with row citations and recomputed totals. Nothing produces
commentary for a table on request.

**Design.**
- **Inputs.** A narrative section receives:
  - the sealed table or tables of its report;
  - a question, such as "explain the change in open pipeline by region
    since last quarter";
  - the collections to search for explanations: board minutes, sales
    notes, incident reports.
- **Numbers.** The model may only state figures that exist in the sealed
  cells or that a declared derivation computes, such as a difference or a
  percentage change. The number checks proposed in
  [core](core.md#turn-time-parameters-for-structured-evidence) verify each
  figure before the section is accepted.
- **Causes.** A cause is stated only with a document citation. Otherwise
  the section says "no documented explanation found".
- **Output.** Each statement carries its citations. A reader can click
  through to the sealed row or the source passage.

**Size.** M.

**Depends on.** Core turn-time parameters and number checks (C12) and
statement support checks (C11).

### R3 Questions answered from governed metrics

**What.** A person asks a business question in plain language and gets a
governed number with an explanation.

**1.6 today.** Data views exist, but their parameters are bound when the
view is authored. An agent reaches Matrix only through per-query MCP tools.

**Design.**
- **Choosing a metric.** The question is matched against the catalog of
  reviewed contracts, metric views and data views, using their
  descriptions. Lens can help rank candidates.
- **Running it.** The model selects one and fills its typed parameters
  within declared ranges. Matrix runs it, seals the result and cites it.
- **Explaining it.** The answer reports:
  - which metric definition was used;
  - the parameters;
  - the `as_of` date;
  - what was not covered.
- **No match.** If no reviewed query fits, the answer says so and offers
  to file a request for a new contract. It never improvises a query.

**Size.** M.

**Depends on.** Core turn-time parameters (C12) and the `analyst` tool set
(C4).

### R4 Report outputs and distribution

**What.** Reports are rendered in the formats business readers use, and
delivered on a schedule to fixed audiences.

**1.6 today.** Matrix query documents are Markdown. Server has no
rendering or distribution.

**Design.**
- **HTML and PDF.**
  - Citations appear as numbered references with links back to Server.
  - Each report has a footer recording its `as_of` date, evidence IDs and
    report version.
- **Word (DOCX).**
  - The same content, for teams that edit reports after review.
  - Edits made afterwards are outside Munarium's record. The footer says
    so.
- **Excel (XLSX).**
  - Each table section becomes a sheet with its sealed rows.
  - Each sheet has a provenance block naming its evidence ID, source and
    `as_of`.
  - Narrative goes on a separate sheet with its citations.
- **Storage and audience.** Outputs are protected artifacts with a fixed
  audience, as in [AG-09](agentic.md#ag-09-protected-outputs-and-publication).
  Publishing to a new audience needs review.
- **Schedules.** Reports run on schedules through the scheduled research
  template ([T2](agentic.md#6-agent-templates)), or through a simple
  report scheduler when no agent is needed.
- **Email and outside delivery.** Out of scope for 1.7, as decided in
  agent decision D6.

**Size.** M.

**Depends on.** R1. Schedules need AG-13 or a simple scheduler.

### R5 Governed BI data service

**What.** A read-only service that BI tools and warehouses use to read
governed datasets.

**1.6 today.** Sealed rows are available 1,000 at a time as CSV through
the evidence API. Nothing else is exposed for BI.

**Design.** It has two delivery paths.

1. **Live feed: OData v4.**
   - A read-only OData endpoint on Server lists the datasets the caller
     may read.
   - **Datasets offered:**
     - the latest sealed result of each reviewed Matrix contract, metric
       view or data view that an operator has published for BI;
     - report instances from R1;
     - answer and citation metadata: question IDs, collections, citation
       counts, support results;
     - Munarium's own usage, cost, quality and agent data
       ([R8](#r8-suite-analytics-pack)).
   - **Queries.** Supports `$select`, `$filter`, `$orderby`, `$top`,
     `$skip` and server-driven paging over sealed results. It never
     passes a query through to a source: filters apply to sealed rows
     only.
   - **Clients.** Power BI, Excel, Tableau and Qlik can all read OData.
   - **Columns.** Every row carries `as_of`, `evidence_id`, `row_id`,
     `source` and `sealed_at`.
2. **Snapshots: Parquet (and Delta Lake as an option).**
   - On a schedule, approved datasets are written as Parquet files to an
     object store the customer controls: Azure Data Lake Storage, S3 or
     Cloud Storage.
   - Each snapshot carries a manifest: dataset, version, `as_of`,
     evidence IDs, row counts and a content hash.
   - Lakehouses and warehouses read these directly: Microsoft Fabric
     through OneLake shortcuts, Databricks, Snowflake through external
     stages, and BigQuery through external tables.
   - Writing to the store uses the deployment's
     [cloud identity](identity.md#cloud-identity-for-server-deployments).

**Dataset publication.** An operator publishes a dataset in the console.
This is a reviewed write that sets:
- its columns;
- its classification label;
- the credentials or groups that may read it from the feed;
- the destinations allowed for snapshots.

A dataset that draws on compartmented sources can be published to the feed
under normal authorization. It cannot be snapshotted unless its
destination is approved for that compartment (decision 2).

**Identity.**
- Feed callers sign in with the
  [application credentials](identity.md#application-credential-lifecycle)
  or with OpenID Connect (OIDC).
- Each feed request is authorized as that caller, so row and compartment
  rules apply per user.
- Snapshots are written under the dataset's publication policy, and every
  write is audited.

**Size.** L. The feed is M, snapshots M, and dataset publication S.

**Depends on.** Identity work for
[direct sign-in and application credentials](identity.md#direct-sign-in-for-the-console).
[Audit export](compliance.md#audit-export-to-security-monitoring) for recording exports.

### R6 "Explain this number" API

**What.** A BI tool sends the number a user is looking at, with its filters,
and gets back a cited explanation.

**1.6 today.** No such API exists.

**Design.**
- **Request.** `POST /v1/explain` takes:
  - a dataset and its row or cell identity, from R5's columns, or a
    metric name with parameters;
  - an optional comparison, such as the previous period;
  - a question;
  - the collections to search.
- **Processing.** Server re-reads the sealed evidence, runs R2's
  narrative under the caller's authority, and returns:
  - statements with citations;
  - support results;
  - what was not searched.
- **Budgets.** Each call spends model budget, so it is gated by the
  caller's quota and the collection's generation policy.

**Size.** M.

**Depends on.** R2, R5.

### R7 BI semantic layers as Matrix sources

**What.** Matrix reads metrics already defined in a customer's BI semantic
layer, so Munarium answers and dashboards use the same definitions.

**1.6 today.** Matrix `MetricView`s overlay metric layers that a source
owns (Databricks, Cube and dbt), without copying their definitions.

**Design.** New metric-view adapters, each running reviewed, parameterized
queries against the BI tool's own query interface:

| BI semantic layer | Proposed access |
|---|---|
| Power BI semantic models | Power BI's XML for Analysis (XMLA) endpoint, with reviewed Data Analysis Expressions (DAX) queries |
| Tableau published data sources | Tableau's data query API for published sources |
| Looker models | Looker's query API, running saved LookML explores |

- The same Mode B rules apply: reviewed definitions only, typed
  parameters, sealed results.
- Each adapter is checked against the vendor's current API documentation
  during design.
- Sign-in uses the per-source
  [cloud service principals](identity.md#cloud-service-principals-for-matrix-data-sources)
  where the vendor supports them.

**Size.** M per adapter. Power BI first.

**Depends on.** The Matrix [identity and transport
crates](architecture.md#1-no-shared-cloud-identity-layer-and-identity-is-per-process).

### R8 Suite analytics pack

**What.** Ready-made datasets and dashboards about Munarium itself: usage,
cost, budgets, audit volume, answer quality, review backlog and agent
outcomes.

**1.6 today.** The reports API serves this data as JSON, and the console
shows fixed dashboards. Grafana can read `/metrics`.

**Design.**
- **Datasets.** The reports API data published through R5 as datasets.
- **Dashboard templates:**
  - a Power BI template (`.pbit`);
  - a Tableau workbook;
  - Superset dashboards;
  - Grafana dashboards, from the [telemetry](telemetry.md#6-operator-assets)
    work.
- **Labeling.** Templates contain no data and are versioned with each
  release.

**Size.** S to M.

**Depends on.** R5 for the BI datasets. The Grafana dashboards depend on
telemetry T7.

## BI tool stacks

These stacks were selected for how widely they are used in enterprises,
plus Apache Superset as an open-source option and Grafana for operations.
Every stack uses the same R5 data service and R6 explain API; only the
packaging differs.

| Stack | Data path | AI path | Packaging | Priority |
|---|---|---|---|---|
| **Power BI, Fabric and Excel** | OData feed through a certified-style Power Query custom connector with Entra sign-in. Fabric reads Parquet snapshots through OneLake shortcuts. Excel uses the same Power Query connector | A Power BI custom visual and an Excel add-in that show R6 explanations for the selected data point | Power Query connector, custom visual, Excel add-in, `.pbit` templates | 1 |
| **Tableau** | OData through Tableau's built-in connector at first. Then a connector built with the Tableau Connector SDK for sign-in and dataset discovery | A Tableau dashboard extension showing R6 explanations for selected marks | Connector, dashboard extension, workbook templates | 1 |
| **Looker and Looker Studio** | Looker reads Parquet snapshots loaded into the customer's warehouse (BigQuery, Snowflake or PostgreSQL), with a generated LookML view per dataset. Looker Studio uses a community connector over the OData feed | Looker action or extension calling R6 | Generated LookML, community connector | 2 |
| **Qlik Sense** | Qlik's REST connector over the OData feed, or snapshots in the customer's warehouse | A Qlik extension calling R6 | Connection guide, extension | 2 |
| **Apache Superset** | Snapshots loaded into the customer's PostgreSQL or warehouse. Superset reads them through its usual database drivers | Not in 1.7 | Load scripts, dashboard templates | 3 |
| **Grafana** | Prometheus `/metrics` (exists) and the R8 datasets | Not in 1.7 | Dashboards from the telemetry work | 3 |

**What is not proposed.**
- A JDBC or ODBC driver, or a SQL endpoint over sealed data. It would add
  a large query surface that the OData feed and snapshots already cover.
  Revisit if customers need SQL access ([decision 3](#decisions-needed)).
- Writing back from BI tools into Munarium. BI tools only read.

## Governance of reports and exports

| Concern | Rule |
|---|---|
| Lineage | Every figure links: report or dataset → sealed evidence ID → reviewed query version → Matrix source → `as_of` |
| Reproducibility | A report or dataset re-run for the same `as_of` returns the same numbers. A changed query definition produces a new version, never a silent change |
| Freshness | Each dataset states its refresh schedule and last `as_of`. Stale datasets are labeled in the feed and in reports |
| Classification | Datasets and reports carry the highest classification of their inputs. BI extensions show it |
| Export record | Every snapshot write and every feed read of a classified dataset is audited, and flows to the [audit export](compliance.md#audit-export-to-security-monitoring) |
| Revocation | Revoking a user's access stops feed reads at once. Copies already in a warehouse are outside Munarium's control, which is why snapshots need approved destinations |
| Legal hold | Sealed evidence under a legal hold cannot be purged (exists today). A report instance that cites held evidence inherits the hold |
| Disputes | Disputed claims and open findings stay visible in reports and datasets, flagged as disputed |

## Work units

| Unit | What | Repositories | Size | Depends on |
|---|---|---|---|---|
| RP1 | Report definitions, versions and report runs (R1) | Server, clients | M | None |
| RP2 | Cited narrative with number checks (R2) | Server | M | Core C11, C12 |
| RP3 | Questions answered from governed metrics (R3) | Server, Matrix | M | Core C4, C12 |
| RP4 | HTML, PDF, DOCX and XLSX rendering, protected outputs (R4) | Server | M | RP1 |
| RP5 | Dataset publication in the console (R5) | Server | S | Identity work for OIDC |
| RP6 | OData v4 feed (R5) | Server | M | RP5 |
| RP7 | Parquet snapshots to object stores (R5) | Server | M | RP5, cloud identity |
| RP8 | Explain API (R6) | Server, clients | M | RP2, RP6 |
| RP9 | Power BI connector, custom visual and Excel add-in | New `munarium-bi` repository | M | RP6, RP8 |
| RP10 | Tableau connector and dashboard extension | `munarium-bi` | M | RP6, RP8 |
| RP11 | Looker LookML generator, Looker Studio connector, Qlik extension | `munarium-bi` | M | RP6, RP7, RP8 |
| RP12 | Superset load scripts and templates; suite analytics pack (R8) | Server, `munarium-bi` | S | RP6, RP7 |
| RP13 | Power BI semantic model adapter (R7) | Matrix | M | Matrix identity and transport crates |
| RP14 | Tableau and Looker semantic layer adapters (R7) | Matrix | M each | RP13 |

## Choosing a scope

| Scope | Units | What it delivers |
|---|---|---|
| **Direct reports** | RP1, RP2, RP4 | Governed, cited reports in HTML, PDF, Word and Excel, with no BI tool needed |
| **BI data** | RP5, RP6, RP7, RP12 | Governed datasets for any OData client or lakehouse, plus Munarium's own analytics |
| **AI in BI tools** | BI data plus RP2, RP8, RP9, RP10 | Power BI, Excel and Tableau users get cited explanations next to their numbers |
| **Shared metrics** | RP3, RP13, RP14 | Munarium answers use the same metric definitions as the customer's dashboards |
| **Full** | All | Everything on this page |

## Decisions needed

1. **Where reports live.** Should report definitions be a new Server object,
   or an extension of Matrix query documents? **Recommendation:** a Server
   object. Reports combine Matrix tables with Server documents, ledger
   findings and narrative. Matrix query documents stay as one type of
   table section.
2. **Compartmented data in exports.** May a dataset built from
   compartmented sources be written as a snapshot? **Recommendation:**
   only to a destination an operator has approved for that compartment,
   with two-person approval. The live feed, which authorizes each reader,
   is the default for such data.
3. **SQL access.** Should 1.7 include a SQL endpoint or ODBC/JDBC driver?
   **Recommendation:** no. OData and snapshots cover the selected stacks.
   Revisit when a customer needs SQL access.
4. **Integration packaging.** Where should the Power BI, Tableau and other
   connectors and extensions live? **Recommendation:** a new
   `munarium-bi` repository with its own release cycle. Marketplace
   certification for Power BI and Tableau would be a later business
   decision.
5. **First stacks.** Which stacks come first? **Recommendation:** Power BI
   (with Fabric and Excel) and Tableau in 1.7. Looker, Qlik and Superset
   follow on demand.
6. **Narrative cost.** Who pays for model use from BI explain calls?
   **Recommendation:** the caller's quota and the collection's generation
   policy, as for any other answer. BI extensions show the cost when it is
   known.
