<!-- SPDX-License-Identifier: Apache-2.0 -->
# Telemetry profile v1

Use this profile to interpret logs, request identifiers and Prometheus
scrapes from Server, Matrix and Lens. It records the behavior covered by
the workspace checks. A request cannot yet be traced end to end.

**No content.** Never put request or response bodies, query text, document
text, prompts, embeddings, credentials, tokens, cookies, connection strings
or user identifiers in logs, metrics or spans. Use counts, durations, sizes,
codes and kinds. A tenant ID may appear in logs and spans by default, never
as a metric label. The request ID identifies an attempt, not a user.
Use the request ID to find the user in the tenant's audit records.
Protect startup output separately. The optional [first-run console sign-in](../../server/docs/guides/console-proxy-sign-on.md#first-run-token-sign-in)
prints a temporary management credential to stderr.

**Audit is separate.** Keep the Server ledger, interaction records, console
audit and Matrix journal as the durable record. Operators must be able to
drop, sample or disable telemetry without losing that record. A logging
configuration error must never prevent startup.

## Current coverage

`met` means the checked path meets the rule. A unit number is a gap.
[T2–T7](../roadmap/telemetry.md#work-units) cover Lens instrumentation,
common logging, propagation, metrics, export and operator assets,
respectively. The table covers the current source and image recipes.

| Rule | Server | Matrix | Lens | Requirement and current behavior |
|---|---|---|---|---|
| `log.filter` | met | met | T2 | `MUNARIUM_LOG` selects a tracing filter. Default `info`. Matrix also accepts `MUNARIUM_MATRIX_LOG`. |
| `log.format` | met | met | T2 | `MUNARIUM_LOG_FORMAT=json` selects JSON lines. `text` selects text. Matrix also accepts `MUNARIUM_MATRIX_LOG_FORMAT`. |
| `log.text` | met | met | T2 | Outside images, default to human-readable text with levels. Server also accepts `pretty` as text. Lens prints plain diagnostics without levels. |
| `log.image` | met | met | T2 | The published image defaults to JSON. Lens still writes plain diagnostics. |
| `log.redact` | met | met | T2 | `MUNARIUM_LOG_REDACT_TENANT=true` replaces tenant IDs with a keyed hash in logs and spans. Default `false`. |
| `log.json` | met | met | T2 | Write one JSON object per line to stdout when selected. Server and Matrix retain `fields.message` alongside the common top-level fields. Lens writes to stderr. |
| `log.timestamp` | met | met | T2 | `timestamp` is RFC 3339 UTC with exactly three fractional digits. |
| `log.level` | met | met | T2 | `level` is `ERROR`, `WARN`, `INFO`, `DEBUG` or `TRACE`. |
| `log.message` | met | met | T2 | `message` is human-readable text. Existing `fields.message` counts. |
| `log.service` | met | met | T2 | `service.name` is `munarium-server`, `munarium-matrix` or `munarium-lens`. |
| `log.version` | met | met | T2 | `service.version` identifies the release. |
| `log.instance` | met | met | T2 | `service.instance.id` identifies a pod, host or process. |
| `log.event` | met | met | T2 | `event.name` is a stable dotted code. Catalog alertable events by code, level, meaning and action. |
| `log.error` | met | met | T2 | `error.code` identifies the client problem on failures. |
| `log.tenant` | met | met | T2 | `tenant_id` identifies the tenant on tenant events unless pseudonymized. |
| `log.trace` | T4 | T4 | T4 | Include `trace_id` and `span_id` when tracing is active. |
| `http.accept` | T4 | met | T4 | Accept `x-munarium-request-id` from the upstream service. Server currently replaces caller IDs. Matrix can read the incoming header for its journal. |
| `http.return` | met | T4 | T4 | Return the standard ID on an ordinary API response. Server generates one even if the caller sends none. |
| `http.all` | T4 | T4 | T4 | Return it on every response, including early refusals and health routes. |
| `http.log` | met | T4 | T4 | Record `request_id` on request events. Server includes it on the HTTP span. |
| `http.parent` | T4 | T4 | T4 | Carry W3C `traceparent` over HTTP and, where served, gRPC. Server must create a fresh trace even when export is off. This is still missing. |
| `http.state` | T4 | T4 | T4 | Carry W3C `tracestate` alongside the parent. |
| `http.trust` | T4 | T4 | T4 | Trust outside parents only when `MUNARIUM_TRACE_TRUST_INBOUND=true`. By default start a new trace and link to the caller's trace ID. |
| `metrics.ops` | met | met | T2 | Serve Prometheus text at `GET /metrics` on a private ops listener. |
| `metrics.names` | met | T5 | met | Use `munarium_<product>_<subsystem>_<what>_<unit>` with existing unqualified `munarium_` Server names retained. Matrix execution currently uses `matrix_`. |
| `metrics.seconds` | met | T5 | met | Use seconds for durations and bytes for sizes. Matrix records execution milliseconds. |
| `metrics.counters` | met | met | met | End counters with `_total`. |
| `metrics.buckets` | T5 | T5 | T2 | Use the shared duration boundaries below. Both current sets stop at 30 seconds. |
| `metrics.labels` | met | met | met | Use bounded labels, including route templates instead of raw paths. No tenant, user, source or instance identifier, model input or parameter value. |
| `metrics.build` | T5 | T5 | T2 | Expose `munarium_<product>_build_info{version,revision}`. Server has version alone and Matrix has version and role. |
| `metrics.contract` | T5 | T5 | T2 | Count calls on both sides with the same outcome values. Matrix currently uses `result` on its execution families. |
| `trace.export` | T6 | T6 | T6 | Enable OTLP export only on explicit configuration. No exporter exists yet. |
| `trace.spans` | T6 | T6 | T6 | Emit the named spans below with content-free attributes. |
| `safety.markers` | met | met | met | Keep the tested fictional content and credentials out of diagnostics and metrics. |
| `safety.user` | met | met | met | Exclude user identifiers from logs, metrics and spans. |

### Server requests

| Rule | State | Behavior |
|---|---|---|
| console.legacy | met | Keep `x-request-id` for one minor release during the transition. |
| console.standard | T4 | Also return `x-munarium-request-id` on the audited response. |
| matrix.request | met | Send the supplied Munarium ID to Matrix. |
| lens.request | T4 | Send the same ID to Lens. |
| matrix.trace | T4 | Forward both W3C headers to Matrix. |
| lens.trace | T4 | Forward both W3C headers to Lens. |

The standard header must reach every call. The management test covers the
Matrix version request. It does not establish propagation for every route.
### Reading Server and Matrix logs

Use `MUNARIUM_LOG=info,sqlx=warn` to select levels. Set
`MUNARIUM_LOG_FORMAT=text` to read logs in a terminal or `json` to collect
them. Server accepts `pretty` and Matrix accepts `plain` for text.
Matrix keeps `MUNARIUM_MATRIX_LOG` and `MUNARIUM_MATRIX_LOG_FORMAT` for
at least one minor release. Common names take precedence. The Matrix image
sets the format alias so either spelling can override its JSON default.
An empty common name lets the Matrix alias take effect. An invalid or empty
filter or format warns and falls back to `info` or `text`. An invalid
redaction setting warns and enables hashing. An empty value leaves it off.

**Update log queries for 1.7.2.** JSON lines now carry `request_id`,
`tenant_id`, `method` and `path` at the top level instead of under `span`
when those fields apply. Each refused request writes one INFO line with
`error.code`. Set `MUNARIUM_LOG=info,munarium_refusals=warn` to silence
those lines and keep other INFO events.

Use `event.name` in alerts. The [Server catalog](../../server/docs/log-events.md)
and [Matrix catalog](../../matrix/docs/log-events.md) list levels and actions.
The profile tests regenerate each table in memory and compare it with the
published copy. Read `error.code` for the problem returned to the client.

Set `MUNARIUM_LOG_REDACT_TENANT=true` to replace a tenant ID in text and
JSON logs and request spans with a hexadecimal HMAC-SHA256 value. Each
process draws its own random key at startup and discards it at exit.
Compare values only within that process lifetime. If the key is unavailable,
the service omits the ID. Audit and journal records keep their original IDs.

### Metrics

Use duration buckets of 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1,
2.5, 5, 10, 30 and 60 seconds, followed by `+Inf`. Keep Server's legacy
names. For Matrix, add a seconds twin for `matrix_execute_duration_ms`
and publish both for a minor release before retiring milliseconds.
The current execution counter is `matrix_executions_total`. Update alerts
and dashboards in T7 before removing old names.

Keep ops off public ingress. Server and Matrix default to ports 9090
and 9190. Lens serves [stage counters](../../lens/docs/operations/serving.md#stage-metrics)
on the API listener, under the readiness bearer rule. A separate private
ops listener (proposed port 9290) remains open. T2 should
measure requests by route and outcome, request duration, stage slots,
shed requests, input tokens, stage load state and ONNX execution time.
Bound labels to route templates, gRPC methods, status classes, outcomes,
adapter or connector kinds and model stages. Build metadata is separate.

## Trace export and span names

T6 adds an optional exporter behind a Cargo feature. With no
`OTEL_EXPORTER_OTLP_ENDPOINT`, start no exporter. With a collector,
use `OTEL_EXPORTER_OTLP_PROTOCOL` (`grpc` or `http/protobuf`) and enforce
the service's outbound TLS policy. Plaintext needs an explicit opt-out.
Use `OTEL_TRACES_SAMPLER` and `OTEL_TRACES_SAMPLER_ARG` for sampling.
The default inherits the parent decision and samples 10% of roots.
Apply the content rule to `OTEL_RESOURCE_ATTRIBUTES` as well.

Use a fixed queue. Drop the oldest spans first and count drops in Server
metrics. Collector availability must never block startup or delay a
request. Keep vendor agents out of the images. Use these span names,
with stage, phase or adapter kind as bounded attributes where needed.

- **Server** uses `http.request`, `grpc.request`, `mcp.tool`, `session.turn`, `runbook.step`, `retrieval.lexical`, `retrieval.semantic`, `retrieval.rerank`, `retrieval.assembly`, `db.transaction`, `matrix.call`, `provider.call`, `index.build.phase`.
- **Matrix** uses `http.request`, `grpc.request`, `statement.execute`, `adapter.call`, `document.sync.page`, `materialization.phase`, `reconciliation.phase`, `credential.fetch`.
- **Lens** uses `http.request`, `admission.wait`, `tokenize`, `model.run`, `output.validate`.

## Running the checks

From each workspace, run `cargo test telemetry_profile`. Each workspace
uses its own `telemetry-profile.json`. The product columns follow the
`products` array. From the repository root run
`python scripts/check_telemetry_profile.py` and
`python -m unittest discover -s scripts -p test_telemetry_profile.py`.
The root check compares the copies and checks the coverage table.

Changing a met rule to a gap or closing a listed gap requires updating
the observations and all three copies together. Tests cover representative
requests, startup diagnostics and scrapes. They cannot establish that all
inputs are content-free. For Lens the checks observe the API listener,
headers and logs. They cannot detect an ID consumed without any visible
effect or discover an unadvertised second listener. The checks for image defaults and absent export
inspect build inputs. They do not run an image or a collector.
