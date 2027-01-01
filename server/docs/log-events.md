<!-- SPDX-License-Identifier: Apache-2.0 -->
# Server log events

Generated from the event definitions in the Server logging module. Match alerts on `event.name`. The runtime codes group other diagnostics by level.

| Code | Level | Meaning | Action |
|---|---|---|---|
| `server.logging.dropped` | WARN | Log output resumed after lines were dropped. | Check the log reader and munarium_log_dropped_lines_total on the ops listener. |
| `server.configuration.log_fallback` | WARN | A log setting is invalid. | Check the named setting and its accepted values. Invalid tenant redaction enables hashing. |
| `server.request.refused` | INFO | A request returned a problem code. | Use the request ID and error.code to find the relevant API guidance. |
| `server.configuration.unknown` | WARN | Server ignored an unknown setting. | Check the spelling against the settings reference and restart. |
| `server.interaction.dropped` | WARN | The interaction writer could not queue a record. | Check the writer and database and review the dropped interaction counter. |
| `server.interaction.write_failed` | WARN | PostgreSQL did not confirm an interaction write. | Check database health and audit continuity. |
| `server.interaction.unconfirmed` | WARN | Interaction writes were unconfirmed at shutdown. | Check the shutdown grace period and database availability. |
| `server.query.expansion_unavailable` | WARN | Optional query expansion failed. | Check the provider and its budget using error.code. The original query was used. |
| `server.certification.skipped` | WARN | A certification candidate exceeded the answer size limit or the tenant reached its record limit. | Check the named limit and the tenant's retained records. The caller received the ordinary answer. |
| `server.runtime.error` | ERROR | A component reported a failure. | Check the target and message for the affected component. |
| `server.runtime.warn` | WARN | A component reported a warning. | Check the target and message for the affected component. |
| `server.runtime.info` | INFO | A component reported its status. | Use for diagnosis only. |
| `server.runtime.debug` | DEBUG | A component reported diagnostic detail. | Use for diagnosis only. |
| `server.runtime.trace` | TRACE | A component reported a trace event. | Use for diagnosis only. |
