# Limits, known gaps and common mistakes

Part of the [agent documentation](README.md). Describes published Server 1.6.0. Each item names
its source. The running record of limitations is the
[Server changelog](../../server/CHANGELOG.md) and the capability table in
[server/README.md](../../server/README.md#what-is-built-and-what-is-not).

## Version status

- Server 1.6.0 was published on 9 December 2026. See the
  [client registry status](../../clients/README.md#installation-and-publication) for 1.6.0 packages.
- Matrix 1.6.0 and Lens 1.6.0 were published from their original repositories, and their release
  workflows [have not moved here](../monorepo.md#what-has-not-moved-yet). Lens production
  qualification is pending.
- Behavior that is new in 1.5.2 (semantic dimensions other than 1,024) is refused by Server
  1.5.1 and 1.5.0. Check `GET /version` before relying on it.

## What the Server does not do

| Limit | Consequence for your code | Source |
|---|---|---|
| Application callers supply end-user identity | Authenticate users in your own gateway and pass the user ID as `X-Munarium-Uid`. The operator console supports separate proxy sign-on | [security posture](../../server/docs/security-posture.md) |
| Direct gRPC serves TLS by default | Configure the caller to trust the listener CA. Direct mTLS is available through the experimental `platform-v1` profile | [server/README.md](../../server/README.md#api-planes) |
| No API deletes a collection | Removal is a two-step soft removal through the API, or a database administrator's procedure for physical deletion | [index deletion](../../server/docs/ops/index-deletion-runbook.md) |
| The image has no shell and no `HEALTHCHECK` | Probe `/readyz` over HTTPS from outside the container | [docker.md](docker.md) |
| No downgrade by changing the image tag | A database migrated by a newer version cannot be opened by an older one. Back up before upgrading | [the 1.6 guide](../../server/docs/guides/server-1.6.md) |
| The memory store is temporary and partial | `MUNARIUM_STORE=memory` loses data on exit and does not support the full retrieval and runbook workflow or the reporting routes | [README.md](../../README.md#run-with-docker), [platform features](../../server/docs/guides/platform-features.md) |
| The source store keeps only the current bytes for each path | Uploading changed bytes to the same path replaces the source. Earlier text survives only in retained index versions, until retirement reclaims them. Keep your own copies or backups of anything you must reproduce | [developer guide](../../server/docs/guides/dev-guide.md), [retention inventory](../../server/docs/ops/retention-inventory.md) |
| Changing the source store does not move documents | Choose `MUNARIUM_SOURCE_STORE` before loading a corpus | [source stores](../../server/docs/guides/source-stores.md) |
| No native OpenTelemetry export | Scrape Prometheus metrics from port 9090 and collect structured logs | [observability](../../server/docs/observability.md) |
| Local extraction does not read every PDF | Server reads PDF text layers. Scans without one are empty unless the optional paid provider returns text | [changelog, 1.0.0 accepted limitations](../../server/CHANGELOG.md#accepted-limitations), [document intelligence](../../server/docs/guides/document-intelligence.md) |
| Only `munarium-datastore` is a supported Rust library | Do not depend on other Server crates from application code. Use the client libraries | [embedded support](../../server/docs/embedded-support.md) |

## Qualification limits of the 1.6.0 image

- Image certification covers the default configuration. Inference, MCP and scale-out build jobs
  are covered by source tests, not by image qualification.
- Cluster and Azure qualification is deferred.
- The upgrade and restore rehearsals are synthetic and do not certify a production restore.
- Do not send gRPC through the chart's gateway in 1.6.0: every call fails. REST requests there end
  after 15 seconds. Use the direct gRPC port and call the REST Service, or route to both ports through
  an ingress of your own. Later charts correct both faults
  ([changelog](../../server/CHANGELOG.md#173-unreleased)).
- The Helm chart installs and probes on kind. The example AKS Terraform module validates and
  has not been applied end to end.

Source: [the publication record](../../server/CONTAINER.md#last-published-image-160),
[server/README.md](../../server/README.md#what-is-built-and-what-is-not).

## Experimental features

The `platform-v1` authority profile and the Stage 2 action records are experimental. Their
contracts are candidates, and they grant no execution. Do not build on them without the
maintainer's direction. Source:
[platform Stage 1](../../server/docs/reference/platform-stage1.md),
[platform Stage 2](../../server/docs/reference/platform-stage2.md).

## Limits of the optional integrations

- Interactive Matrix Mode B returns `class_selection_ambiguous` when permitted classes tie
  at the highest access level. See the
  [Matrix 1.5.3 changelog](../../matrix/CHANGELOG.md#153--released-2026-12-07).
- Inference accepts semantic dimensions from 64 through 4,096, one per index version, and
  serves semantic indexes from PostgreSQL only. The vector search is an exact scan, so its cost
  grows with the dimension and the number of chunks. Lens is the only endpoint tested. Source:
  [inference endpoints, limitations](../../server/docs/guides/inference-endpoints.md#limitations).
- MCP has no streaming, no ingestion and no ledger tools. Source:
  [MCP](../../server/docs/ops/mcp.md).
- The evidence hierarchy's conflict detection is narrow, and derivation arithmetic is not
  verified. Source:
  [evidence hierarchy, known gaps](../../server/docs/guides/evidence-hierarchy.md#known-gaps).
- Some typed client facade calls are unavailable over gRPC. Source:
  [clients/README.md](../../clients/README.md#existing-typed-facade-transport-limitations).

## Mistakes to avoid

1. **Treating HTTP success as acceptance.** A claim can be stored as `disputed`. Read its status.
2. **Omitting `X-Munarium-Uid`.** Every `/v1` call needs it unless the bearer is a capability
   token.
3. **Reusing an idempotency key for a different write,** or omitting it on a core ledger write.
4. **Leaving `MUNARIUM_SOURCE_STORE` unset with PostgreSQL.** The default is Azure Blob, and the
   Server stops at startup without an Azure storage account. Set `pg` for a self-contained
   deployment.
5. **Expecting search results before approval.** An index is not active until its run's cutover
   step is approved.
6. **Hard-coding a run step ordinal.** Read it from the run status.
7. **Uploading a file whose name does not match the runbook's prefix.** It binds to no
   collection and is never indexed for it.
8. **Changing a document's bytes and expecting new results.** Rebuild and approve the index.
9. **Replacing a published shape or runbook version in place.** Publish a new version.
10. **Using `latest` in generated configuration.** Pin `1.6.0` or the digest.
11. **Putting a `curl` health check inside the Server container.** The image has no `curl`.
12. **Running `docker compose down -v`.** It deletes the database volume.
13. **Copying retrieval settings from an example.** The getting-started values are teaching
    values. See [retrieval sizing](../../server/docs/guides/retrieval-sizing.md).
14. **Exposing port 9090 or an explicitly plaintext gRPC port to the Internet.**
15. **Assuming a model is configured.** With no provider key, turns must use
    `"complete": false`.

## When you are unsure

Check the code or the reference before writing an integration against a guess. The
[source-of-truth table](architecture.md#where-the-source-of-truth-lives) says which file decides
each behavior. If the documentation and the code disagree, the code is right, and the
disagreement is worth reporting as an issue.
