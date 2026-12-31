<!-- SPDX-License-Identifier: Apache-2.0 -->
# Roadmap: Telemetry and logging

This page proposes one telemetry standard for Server, Matrix and Lens:
- the same log format and settings;
- one request ID and trace context carried across all three;
- the same metric conventions;
- optional trace export through OpenTelemetry.

An operator would then follow a single request from the console through
Server, Matrix and Lens with one ID, in one log query and one tracing tool.

The current state below was read at Server `467e087`, Matrix
[`6c8468c`](https://github.com/iokaio/munarium-matrix/tree/6c8468c50235b74212408c44ecb193dc8b8a7e1d)
and Lens
[`f004632`](https://github.com/iokaio/munarium-lens/tree/f0046322d45d6754eedec46d6a51ef80425da29e).

## 1.6 today

| | Server | Matrix | Lens |
|---|---|---|---|
| Logging | `tracing`. Filter `MUNARIUM_LOG`, default `info`. `MUNARIUM_LOG_FORMAT=json` for JSON lines | `tracing`. Filter `MUNARIUM_MATRIX_LOG`, default `info`. `MUNARIUM_MATRIX_LOG_FORMAT=json` | 13 `eprintln!`/`println!` calls. No levels, no structure |
| Metrics | Hand-written Prometheus text at `/metrics` on the ops listener (port 9090). Durations in seconds | Hand-written Prometheus text at `/metrics` on the ops listener (port 9190). Durations in milliseconds | None |
| Health | `/healthz`, `/readyz` on the ops listener | `/healthz`, `/readyz`, `/version` on the ops listener | `/healthz`, `/readyz` on the API listener |
| Request ID | Generates `x-munarium-request-id` and returns it on every response. The console audit returns it as `x-request-id` | Accepts `x-munarium-request-id` from Server and records it in the journal | Neither accepts nor logs one. Server does not send one to Lens |
| Traces | No export. The [architecture](../../server/docs/concepts/architecture.md) lists OpenTelemetry export as not yet built, and the [developer guide](../../server/docs/guides/dev-guide.md) calls trace export a non-goal until a backend needs it | No export | No export |

Server and Matrix share good rules that the proposal keeps:
- **No tenant, user or instance labels on metrics.** Per-tenant analysis
  lives in Server's interaction records and reports API, and in Matrix's
  journal.
- **Route labels use the route template, never the raw path.**
- **Logging can never stop a process from starting.**

The gaps:
- **No shared request ID.** A request cannot be followed into Lens. The
  console audit returns its ID under a different header name than every
  other Server response.
- **Inconsistent units and names.** Matrix durations are in milliseconds
  (`munarium_matrix_execute_duration_ms`), Server's in seconds, so one
  dashboard cannot compare them. Each product names its settings
  differently.
- **No trace export.** Finding where a slow request spent its time across
  three services takes manual log correlation.
- **Nothing from Lens.** Lens produces no structured logs and no metrics.

## Principles

1. **Telemetry carries no content.**
   - Logs, metrics and spans never contain:
     - request or response bodies;
     - query text, document text, prompts or embeddings;
     - credentials, tokens, cookies or connection strings;
     - user identifiers.
   - A tenant ID may appear in logs and spans, where operators need it,
     but never as a metric label.
   - This extends the current metric rules to every signal.
2. **Audit is not telemetry.** Server's ledger, interaction records and
   console audit, and Matrix's journal, stay the durable record of who did
   what. Telemetry may be sampled, dropped or switched off, and must never
   be the only record of an action.
3. **Off by default, open standards when on.** Logs go to standard output
   and metrics to Prometheus text, as today. Trace export uses OpenTelemetry
   Protocol (OTLP) and only starts when an operator sets a collector endpoint.
   No vendor agent or SDK ships in the images.
4. **Telemetry fails open and stays bounded.** A missing or slow collector
   never stops startup or delays a request. Export queues have a fixed size
   and drop the oldest data first, and Server counts dropped spans in
   `/metrics`.
5. **One written profile, tested in each workspace.** The standard is a
   versioned telemetry profile document with checks in each component's
   CI, the same way the products share wire contracts. It does not create a
   code dependency between the services.

## The proposal

### 1. One log format

All three products write logs through `tracing` with the same settings and
fields.

**Settings.** Each product would accept the same three names. Matrix's
current names stay as aliases for at least one minor release.

| Setting | Values | Default |
|---|---|---|
| `MUNARIUM_LOG` | A `tracing` filter, such as `info` or `info,munarium_matrix=debug` | `info` |
| `MUNARIUM_LOG_FORMAT` | `json` or `text` | `json` in the published images, `text` elsewhere |
| `MUNARIUM_LOG_REDACT_TENANT` | `true` replaces the tenant ID with a keyed hash in logs and spans | `false` |

**Fields.** JSON lines use OpenTelemetry semantic-convention names, so any
log pipeline can parse them without per-product rules.

| Field | Meaning |
|---|---|
| `timestamp` | RFC 3339 UTC with milliseconds |
| `level` | `ERROR`, `WARN`, `INFO`, `DEBUG`, `TRACE` |
| `service.name` | `munarium-server`, `munarium-matrix` or `munarium-lens` |
| `service.version` | The release version |
| `service.instance.id` | Pod or host name, or a random ID per process |
| `event.name` | A stable dotted code, such as `matrix.execute.refused` or `lens.stage.load_failed` |
| `message` | Human-readable text. Dashboards and alerts match on `event.name`, never on `message` |
| `request_id` | The Munarium request ID, when the event belongs to a request |
| `trace_id`, `span_id` | When tracing is active |
| `tenant_id` | When the event belongs to a tenant and redaction is off |
| `error.code` | The problem code a client would see, such as `inference-not-qualified` |

Events that operators alert on get an entry in a generated event catalog
for each product: code, level, meaning and action. Server's error registry
already works this way for API problem codes.

### 2. One request ID and trace context

- **Request ID.** All three use `x-munarium-request-id`.
  - **Server:** creates one when a request arrives without it, returns it
    on every response, and sends it on every call to Matrix and Lens.
  - **Console audit:** keeps returning `x-request-id` for one minor
    release, then switches to the standard header.
  - **Matrix and Lens:** accept the ID, log it and return it. Matrix
    already records it in its journal.
- **Trace context.** All three accept and send W3C `traceparent` and
  `tracestate` headers, also on gRPC calls. When trace export is off,
  Server still creates and forwards a trace ID, so logs from all three can
  be joined on `trace_id`.
- **Untrusted callers.** An inbound `traceparent` from outside the
  deployment is honored only when `MUNARIUM_TRACE_TRUST_INBOUND=true`.
  Otherwise Server starts a new trace and logs the caller's trace ID as a
  link, so outside callers cannot force sampling or join traces.

### 3. One set of metric conventions

All three serve Prometheus text at `GET /metrics` on an ops listener that is
not exposed through ingress. Lens gains an ops listener (proposed port
9290) for `/metrics`. `/healthz` and `/readyz` stay where they are for
compatibility, and are also served on that listener.

| Convention | Rule |
|---|---|
| Names | `munarium_<product>_<subsystem>_<what>_<unit>`. Server's current names without a product segment keep working |
| Units | Base units only: seconds and bytes. Counters end in `_total` |
| Buckets | One shared duration bucket set from 5 ms to 60 s, so the products' histograms can be compared and summed |
| Labels | Only bounded labels: route template, gRPC method, status class, outcome, adapter or connector kind, model stage. Never tenant, user, source ID, instance, model input or parameter values |
| Build info | Each product exposes `munarium_<product>_build_info{version, revision}` |
| Contract metrics | Each side of a cross-product call counts it with the same outcome labels: Server's Matrix and Lens calls, Matrix's Server-facing requests, Lens's requests |

**Renames.** Matrix's millisecond histograms get second-based twins. Both
are emitted for one minor release, then the millisecond names are
removed. Server's names stay as they are.

**Lens metrics** to add:
- requests by route and outcome;
- request duration;
- admission slots and shed requests per stage;
- input tokens per stage;
- stage load state;
- ONNX Runtime execution time.

### 4. Optional trace export with OpenTelemetry

All three would export spans over OTLP when an operator configures it. This
reverses Server's documented non-goal for traces only. Metrics stay
hand-written Prometheus text, which keeps the dependency cost limited to
tracing.

**Settings.** The standard OpenTelemetry environment variables, so existing
collectors and Helm values work unchanged:
- `OTEL_EXPORTER_OTLP_ENDPOINT`. Unset means no export and no exporter
  started.
- `OTEL_EXPORTER_OTLP_PROTOCOL`, either `grpc` or `http/protobuf`.
- `OTEL_TRACES_SAMPLER` and `OTEL_TRACES_SAMPLER_ARG`. The default is
  parent-based, 10% of root traces.
- `OTEL_RESOURCE_ATTRIBUTES` for deployment-specific attributes.

The collector connection follows each product's outbound TLS rule, so a
plaintext `http://` endpoint needs the same explicit opt-out as any other
plaintext target.

**Spans.** A small, fixed set, named so a trace reads as the product's
architecture:

| Product | Spans |
|---|---|
| Server | Inbound HTTP and gRPC request, MCP tool call, session turn, runbook step, retrieval stage (lexical, semantic, rerank, assembly), database transaction, Matrix call, model provider call, index build phase |
| Matrix | Inbound request, statement execution, adapter call (with adapter kind), document sync page, materialization and reconciliation phase, credential token fetch (without the token) |
| Lens | Inbound request, admission wait, tokenization, model run, output validation |

Span attributes follow the same no-content rule as logs: counts, sizes,
durations, codes and kinds, never values. A test in each workspace runs a
representative request with an in-memory exporter. It fails if any
attribute value matches the request's own content, such as query text,
document text or a credential.

**Dependencies.** `opentelemetry`, `opentelemetry-otlp` and
`tracing-opentelemetry`, behind a Cargo feature that the published images
enable. A build without the feature has no exporter code at all.

### 5. The telemetry profile

A versioned document, [telemetry profile v1](../reference/telemetry-profile.md) in this
repository, states:
- the settings;
- the log fields;
- the request and trace headers;
- the metric conventions;
- the span names.

Matrix and Lens link to it at a pinned revision, the same way they link
to the wire contracts. Each workspace carries a test that checks against
the profile version it implements:
- **Log lines:** parse a line and check its field names.
- **Metric names:** check the names and units in `/metrics`.
- **Headers:** check that requests propagate the request and trace
  headers.

Each product keeps its own small setup module rather than sharing a Rust crate
across workspaces, which would create the first code dependency between the
services (see [Decisions](#decisions)).

### 6. Operator assets

- **Grafana dashboards.** One JSON dashboard per product, plus one
  cross-product request view, under each component's deploy folder. They
  are built only from the profile's metric names.
- **Alerts.** Example Prometheus alert rules for readiness, error rate,
  admission shedding, telemetry queue drops and audit write failures.
- **Helm charts.** Server and Matrix chart values for the OTLP endpoint and
  log format, and the same values in the planned Lens chart.
- **Console.** The Server console's monitoring pages read Matrix and Lens
  health through their existing endpoints. This proposal adds no telemetry
  backend to the console.

### 7. Checking a deployment with other services

**Proposed acceptance checks for T1, T4, T6 and T7.** Let an operator
verify a deployment with a calling application and a local collector.
Keep the [decisions below](#decisions) in force, including optional trace
export and Prometheus metrics.

- Include the telemetry profile version, supported and enabled signals,
  propagation coverage and last check time in the scoped
  [capability report](operations.md#read-only-capability-report). Show
  missing or unverified hops. Omit destinations, resource attributes,
  credentials and internal addresses. A disabled exporter is a valid state.
- Follow a fictional request through Server, Matrix and an enabled Lens.
  Repeat with a denied request, a retry and an untrusted incoming trace.
  Match the response ID to the correct attempt even when a new trace starts
  or sampling omits spans. Keep identifiers out of metric labels.
- Check both OTLP transports with local collection and no Internet access.
  Disconnect the collector, fill the queue and reconnect. Show drops and
  gaps, preserve service availability and verify the required audit records
  independently. A missing interval cannot count as healthy operation.
- Supply an example collector policy for a destination that permits no
  tenant identity. Remove tenant IDs and pseudonyms, including resource
  attributes, before forwarding. Test the output with fictional markers.
  Keep local diagnostics separate from [reviewed support exports](usage.md#u9-operator-diagnostics).

## Work units

| Unit | What | Components | Size | Depends on |
|---|---|---|---|---|
| T1 | Telemetry profile document and conformance tests | Server, Matrix, Lens | S | None |
| T2 | Lens: `tracing`, JSON logs, ops listener and metrics | Lens | M | T1 |
| T3 | Common log settings and fields, Matrix aliases, event catalogs | Server, Matrix | S | T1 |
| T4 | Request ID and `traceparent` propagation, console audit header | Server, Matrix, Lens | M | T1 |
| T5 | Metric renames, shared buckets, contract metrics | Server, Matrix | S | T1 |
| T6 | OTLP trace export behind a feature, spans, no-content test | Server, Matrix, Lens | M | T4 |
| T7 | Dashboards, alert rules, Helm values | Server, Matrix, Lens | M | T5, T6 |

T2 to T5 can run in parallel once T1 is merged. Together they give
consistent logs, request IDs across all three products and comparable
metrics, without any new export dependency. T6 is the only unit that adds
dependencies. It reverses a documented non-goal, which decision 2 below
approves, so T6 must also update Server's architecture document and
developer guide.

## Decisions

The maintainer accepted these on 9 December 2026:

1. Published images log JSON by default.
2. Server's architecture non-goal is reversed for OpenTelemetry trace
   export only. Export stays off by default, and metrics stay
   Prometheus text.
3. Tenant IDs appear in logs and spans by default.
   `MUNARIUM_LOG_REDACT_TENANT` gives deployments pseudonymous logs.
4. For this roadmap the shared standard is a profile document with identical small
   modules in each product, not a shared crate.
