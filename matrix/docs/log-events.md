<!-- SPDX-License-Identifier: Apache-2.0 -->
# Matrix log events

Generated from the event definitions in the Matrix logging module. Match alerts on `event.name`. The runtime codes group other diagnostics by level.

| Code | Level | Meaning | Action |
|---|---|---|---|
| `matrix.logging.dropped` | WARN | Log output resumed after lines were dropped. | Check the log reader and munarium_matrix_log_dropped_lines_total on the ops listener. |
| `matrix.configuration.log_fallback` | WARN | A log setting is invalid. | Check the named setting and its accepted values. Invalid tenant redaction enables hashing. |
| `matrix.request.refused` | INFO | A request returned a problem code. | Use the request ID and error.code to find the relevant API guidance. |
| `matrix.configuration.alias_ignored` | WARN | Both names for a log setting are present. | The common name wins. Remove the alias when possible. |
| `matrix.configuration.retired` | WARN | A retired admin setting was supplied. | Remove MUNARIUM_MATRIX_ADMIN and use the Server console. |
| `matrix.journal.write_failed` | WARN | An operation could not be journaled. | Check database availability and reconcile the operation history. |
| `matrix.configuration.invalid` | ERROR | Matrix refused the startup configuration. | Check the named settings before restarting. |
| `matrix.database.unavailable` | ERROR | Matrix could not open its database. | Check database connectivity and configuration before restarting. |
| `matrix.runtime.error` | ERROR | A component reported a failure. | Check the target and message for the affected component. |
| `matrix.runtime.warn` | WARN | A component reported a warning. | Check the target and message for the affected component. |
| `matrix.runtime.info` | INFO | A component reported its status. | Use for diagnosis only. |
| `matrix.runtime.debug` | DEBUG | A component reported diagnostic detail. | Use for diagnosis only. |
| `matrix.runtime.trace` | TRACE | A component reported a trace event. | Use for diagnosis only. |
