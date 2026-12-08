<!-- SPDX-License-Identifier: Apache-2.0 -->
# Operator console

## Matrix

Open **Matrix** in Server’s `/admin` console. The Matrix group reads the
signed-in tenant’s data from the Matrix control process. Set
`MUNARIUM_MATRIX_BASE_URL`, and set `MUNARIUM_MATRIX_CONTROL_URL` if the
control process has a separate address. The console shows which operator
Matrix resolved. In token sign-in mode the configured Matrix service
credential supplies the read authorization. [Matrix management setup](evidence-hierarchy.md#matrix-management-for-the-unified-console)

Remove the retired `MUNARIUM_MATRIX_ADMIN_URL` setting from the Server
deployment. Server logs a startup warning when it finds that setting.

| Page | What to check |
|---|---|
| **Status** | Compare Matrix and Server versions, check readiness, and see queue depth and the oldest job in each state. Review 24-hour activity and refusals, the Matrix budget ledger, and Server’s data-plane breaker and evidence reports. |
| **Sources** | Check the last sync and its outcome, the age of the latest checkpoint, and the last probe. Open a source for its checkpoints, sync history, jobs, registry drift flag, and applied YAML. |
| **Document sources** | Open a source and enter a vendor item ID to see its committed item status. Page through skips and pending denials. Open a query document to see the publication status of its slices. |
| **Jobs** | Filter by queue, state, or source. Open a job for its recorded failure or refusal reason. Choose **Refresh every 10 s** to watch a job or the unfiltered jobs list without extending the console session. |

Matrix 1.5.x shows an upgrade notice. During a Server outage, use `mxctl`.
For example, enqueue a query-document slice with
`mxctl query-documents run <name> --slice <YYYY-MM-DD>`.

When a panel reports **unreachable**, check the host, the last successful
answer, and any displayed certificate reason. When Server forwards a proxy
sign-in token to a Matrix control address configured for plain HTTP, the
page shows a transport notice. [Proxy sign-on and trust](console-proxy-sign-on.md)
