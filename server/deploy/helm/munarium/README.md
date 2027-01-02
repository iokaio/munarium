# Munarium Helm chart

One release = one CNPG Postgres cell + the munarium-server deployment + all three
API planes (REST, gateway, direct gRPC). Chart version `1.6.0`, app version `1.6.0`.

The chart defaults to the published 1.6.0 image. For a 1.5 to 1.6 upgrade, follow
the [1.6 upgrade guide](../../../docs/guides/server-1.6.md). Create the listener TLS
Secret in the release namespace before installing or upgrading. See `tls.secretName` below.

**Status: first install validated on kind; gateway routes tested on k3s;
identity exchange still unexercised.** The chart's first `helm install` ran against a
kind v1.33.4 cluster with the CNPG 1.25.1 operator and a locally built
image (`gateway.enabled=false`, `directGrpc.enabled=false` —
no Gateway API CRDs and no LB on kind): the CNPG cell came up 2/2 with
pgvector, both server replicas passed the real-Postgres readiness probe,
and the release was verified end-to-end — a gated write with the default rw
token was accepted (`install.status=verified`, seq 1), read back with the
ro token, and `/metrics` on the ops plane reported
`munarium_build_info` for the built version. Being the chart's integration test,
it surfaced two real defects, both fixed in the same change: the pinned
tensorchord cell image tag (`pg16-v0.2.1`) was REJECTED by the CNPG
admission webhook as an invalid version tag (the default is now
`ghcr.io/cloudnative-pg/postgresql:16`, whose official operand image ships
pgvector — verified 0.8.6), and `runAsNonRoot: true` failed against the
distroless image's non-numeric `nonroot` user ("cannot verify user is
non-root"; the pod securityContext now pins `runAsUser/runAsGroup: 65532`).

**Still unexercised, stated plainly:** the workload-identity token
exchange (needs a real Azure cluster; the
[example AKS module](../../terraform/example-aks/README.md) that wires it is
authored and syntax-checked, not yet applied end to end) and the gateway
behind a cloud load balancer. The gateway's routes, its TLS and its time
limits ran on k3s in front of a test service ([Gateway](#gateway)). The install / upgrade / verify / rollback
procedure is
[../../../docs/ops/deployment-runbook.md](../../../docs/ops/deployment-runbook.md);
the server is N-replica-correct
([../../../docs/ops/clustering.md](../../../docs/ops/clustering.md)), and
the kind install ran `replicas: 2` against one cell for real.

## Prerequisites

- The **CNPG operator** (the chart declares a `postgresql.cnpg.io/v1
  Cluster`; nothing installs the operator for you).
- **Gateway API CRDs + Envoy Gateway 1.8 or later**, if `gateway.enabled`
  (default true). See [Gateway](#gateway) for the tested version.
- A cluster that can pull `iokaio/munarium` or your own Server image.
  `image.repository` is empty by default and must be supplied explicitly.

The Server, builder and compute worker pods meet the Pod Security Standard
`restricted`. Their operators create the PostgreSQL and gateway pods; check those
separately before a namespace enforces it.

## Install / upgrade

```bash
# Run from server/. Supply private production values in your own values file.
helm install munarium deploy/helm/munarium -n munarium --create-namespace \
  --set image.repository=iokaio/munarium --set image.tag=1.6.0
helm upgrade munarium deploy/helm/munarium -n munarium --reuse-values \
  --set image.tag=1.6.0
```

For production, add the [production profile](#replica-count-and-provider-limits)
with `-f deploy/helm/munarium/values-production.yaml` on install and on every
upgrade. The bare chart keeps the v1.4 replica-count behavior.

### The database in an upgrade

`helm upgrade` first runs the job `munarium-migrate`, which brings the database to
the schema of the new image with [`munarium-server migrate`](../../../docs/ops/deployment-runbook.md#update-the-database-first).
Only then does it replace pods. If the job fails, the pods of the old image stay.
Read why with `kubectl -n munarium logs job/munarium-migrate`, remove the cause and
upgrade again.

If migration 0142 is pending and `interactions` exceeds `effective_cache_size`,
[prepare the history](../../../docs/ops/clustering.md#postgresql-interaction-history)
before upgrading. The job refuses a large unprepared history. To allow
the blocking work during a maintenance window, set `migrateJob.unprepared=true`
for that upgrade only. This passes `--unprepared` and can block requests
for a long time. The default is `false`.

- Helm waits for the job no longer than its `--timeout`, by default 5 minutes. Set a
  longer one for a large database. After a timeout the job goes on, so let it finish
  before you upgrade again: the next upgrade deletes it and starts a new one.
- The job needs an image of 1.7.0 or later. To install an older one with this chart,
  set `migrateJob.enabled=false`.
- Argo CD also runs the job for the first installation, when there is no database yet.
  Turn it off for that one.

Without the job, the first new pod updates the database itself. Other probes wait
until a pod has started, for at most 10 minutes (`startupProbe`). Kubernetes then
starts it again, and a migration that had not finished begins again.

The default `image.tag` is `"1.6.0"`, the published server version — set the
tag you mean. The current chart constructs `repository:tag` and has no separate
digest value; use a Helm post-renderer to replace the image with
`repository@sha256:...` when pinning by digest.

## Values

| Key | Default | What it does |
|---|---|---|
| `image.repository` | _(required)_ | server image; `helm install` refuses without it |
| `image.tag` | `"1.6.0"` | image tag — the update lever |
| `replicas` | `2` | server pods |
| `zones.enabled` | `false` | [Spread replicas and require synchronous database writes](#losing-a-zone) |
| `providerReplicaCount` | _(omitted)_ | `MUNARIUM_REPLICA_COUNT`: the most Server processes that may share the database. Omitted or `auto`: `replicas`, or `autoscaling.maxReplicas` with the autoscaler, plus `builder.replicas` when the builder group is enabled. A positive integer: that number. Anything else fails the render. See [replica count](#replica-count-and-provider-limits) |
| `database.poolerSecretName` / `database.poolerSecretKey` | _(empty)_ / `uri` | Secret and key with the connection URI of PgBouncer. Empty: Server connects to PostgreSQL itself. See [PgBouncer](#connect-through-pgbouncer) |
| `database.replicaSecretName` / `database.replicaSecretKey` | _(empty)_ / `uri` | Secret and key for a physical standby or its pooler. Empty disables standby reads |
| `database.replicaReceiver` / `database.replicaMaxConns` | `replica_ops.receiver` / _(empty)_ | Receiver function and standby connections per Server. Empty limit inherits the primary pool limit |
| `resources` | `{}` | container resources of the serving pods, rendered verbatim. Without a memory limit Server uses 1 GiB for large requests, with one half of the limit, but at least 1 GiB. The program and its caches come on top, so set a limit of `2Gi` or more |
| `autoscaling.*` | disabled | autoscaler of the serving pods. See [more serving pods](#more-serving-pods) |
| `migrateJob.enabled` | `true` | 1.7.0: a job that [updates the database](#the-database-in-an-upgrade) before `helm upgrade` replaces a pod |
| `migrateJob.unprepared` | `false` | Allow 0142 without preparing a large interaction history. This can block requests for a long time. |
| `migrateJob.resources` / `migrateJob.nodeSelector` | `{}` | container resources and nodes of that job. Without resources of its own it has those of the serving pods |
| `startupProbe.periodSeconds` / `startupProbe.failureThreshold` | `5` / `120` | 1.7.0: how long a pod may start before Kubernetes starts it again: the product of both, in seconds. A new serving or builder pod can take 60 seconds to be ready while a search pod is down ([order of the start](../../../docs/ops/search-servers.md#order-of-the-start)); this probe asks `/healthz`, which that wait does not hold |
| `podDisruptionBudget.*` | disabled | zone mode always enables this budget. Set one limit for voluntary disruptions, `maxUnavailable` (`1`) or `minAvailable` |
| `topologySpreadConstraints` | `[]` | spread of serving pods over nodes or zones. Zone mode adds a required zone rule and refuses conflicting entries. An entry without a `labelSelector` gets the one of the serving pods |
| `strategy` | `{}` | Deployment update strategy, rendered verbatim when set. Empty allows one surge pod and zero unavailable with the queue, otherwise the Kubernetes default (25% surge) |
| `shutdownDelaySecs` | `10` | `MUNARIUM_SHUTDOWN_DELAY_SECS` of the serving and search pods: the seconds after the stop signal during which `/readyz` reports 503 and the pod still accepts requests, so that none is sent to a closed pod during a restart or an update. The termination grace of these pods grows by the same time. `0` closes at once. Builders have no delay |
| `downloadDiskBytes` | `17179869184` | `MUNARIUM_DOWNLOAD_DISK_BYTES` of each Server pod: the node disk, in bytes, that simultaneous raw uploads and original downloads may take. Only this budget limits them. The pod's `/tmp` is a disk-backed `emptyDir` whose own limit, 1 GiB higher, normally does not count these files. See [temporary disk](#temporary-disk) |
| `mcp.setPolicy` | `null` | Optional [MCP collection policy](../../../docs/ops/mcp.md#collection-policy). The chart mounts the same read-only file on serving and builder pods and rolls both groups on changes. |
| `mcp.generationPolicy` | `null` | Trusted v1.5 MCP generation policy object. Set `version: 1` and the collection rules documented in the [MCP guide](../../../docs/ops/mcp.md). One ConfigMap is mounted read-only on both pod groups, and policy edits roll both deployments. Set MCP and paid-tool opt-ins separately on serving pods. |
| `builder.enabled` | `false` | Renders the optional [builder group](#builder-group): a separate `munarium-builder` Deployment that runs the build-job worker and serves no traffic. Off renders exactly the v1.4 objects |
| `builder.replicas` | `1` | builder pods, independent of `replicas`; a non-negative integer |
| `builder.resources` / `builder.strategy` | `{}` / `{}` | the builder container's resources and the builder Deployment's update strategy, rendered verbatim when set |
| `builder.shutdownGraceSecs` / `builder.terminationGracePeriodSeconds` | `20` / `30` | the builders' `MUNARIUM_SHUTDOWN_GRACE_SECS` (drain bound) and the pod termination grace. The render fails unless `1 <= shutdownGraceSecs < terminationGracePeriodSeconds` |
| `builder.staging.sizeLimit` | `""` | a size such as `64Gi` mounts a disk-backed `emptyDir` of that size for the build workspace (`MUNARIUM_DATASTORE_STAGING_ROOT=/var/munarium/staging`) and adds the same size to the builder's [`/tmp`](#temporary-disk) for scratch. Empty mounts no build workspace. Required with `searchServers.enabled` |
| `compute.enabled` | `false` | 1.7.0: renders the optional [compute worker](#compute-worker) for Code Mode and gives the serving pods the connection and queue settings. Off renders nothing for it |
| `compute.image.repository` / `compute.image.tag` / `compute.image.digest` | _(required)_ / `""` / `""` | the worker image, built from `server/compute/Dockerfile`. An empty tag means the chart's app version, because the worker must match Server and a release gives both one version. The chart names no repository while no worker image is published. If you build the worker yourself, set the tag or the digest of your build. A digest (`sha256:...`) replaces the tag |
| `compute.replicas` | `1` | worker pods. Queue mode derives concurrency from available resources |
| `compute.tls.secretName` / `compute.tls.clientSecretName` | `munarium-compute-tls` / `munarium-compute-client-tls` | Secrets with `ca.crt`, `tls.crt` and `tls.key`: the worker's own pair, and the pair with which Server identifies itself to the worker |
| `compute.tls.serverName` | `munarium-server` | `COMPUTE_SERVER_NAME`: the exact DNS name in Server's client certificate. The worker refuses every other caller, also one with a certificate of the same CA |
| `compute.resources` | 1 CPU and `1Gi` requested, 2 CPU and `1Gi` at most | the worker container's resources. The render fails below 1 CPU (request, and limit if set) or `768Mi` of memory. Write memory in `Mi` or `Gi` |
| `compute.terminationGracePeriodSeconds` | automatic | 60 seconds by default and at minimum |
| `compute.queue.name` | `default` | [Shared queue](#shared-compute-queue) on Server and worker |
| `compute.nodeSelector` | Linux on AMD64 | the tested platform. ARM64 is not offered yet |
| `searchServers.enabled` | `false` | 1.7.0: renders the optional [search Servers](#search-servers), which hold the search indexes for the other pods. Needs the builder group with a build workspace. Off renders nothing for them |
| `searchServers.replicas` | `2` | search Servers. Each one holds all indexes. With groups, the number in each group |
| `searchServers.groups` | `null` | `{ name, members: [{ name, replicas }] }` divides the parts of every index over [groups](#groups-of-search-servers), one StatefulSet `munarium-search-<name>` each. `replicas` is optional |
| `searchServers.groupsBefore` | `null` | the groups that the release runs now, while `groups` has others, or `{ all: true }` if it has none |
| `searchServers.artifactStore` | _(required)_ | `MUNARIUM_DATASTORE_ARTIFACT_CONTAINER`: the container or bucket that keeps the indexes, in the store of `sourceStore.account` or `sourceStore.s3` |
| `searchServers.disk.size` / `searchServers.disk.storageClassName` | _(required)_ / `""` | disk of each search Server. It stays when the pod is replaced |
| `searchServers.resources` / `searchServers.concurrency` | `{}` / `null` | resources of each one, rendered verbatim, and its `MUNARIUM_MAX_CONCURRENCY` |
| `searchServers.tls.secretName` / `searchServers.tls.clientSecretName` | `munarium-search-tls` / `munarium-search-client-tls` | Secrets with `ca.crt`, `tls.crt` and `tls.key`: the pair of the search Servers, and the pair with which the other pods identify themselves |
| `searchServers.tls.clientName` | `munarium-serving` | `MUNARIUM_SEARCH_CLIENT_NAME`: the DNS name in the second certificate. A search Server refuses every other caller |
| `searchServers.topologySpreadConstraints` / `searchServers.nodeSelector` | `null` / `{}` | `null` puts them on different machines, and in different zones where possible. A list replaces that. Zone mode requires two zones for each group and refuses a list |
| `tls.enabled` | `true` | 1.6.0: HTTPS on Server's REST and direct gRPC listeners. Mounts the Secret below read-only at `/etc/munarium/tls` (mode `0440`, the pod's `fsGroup` 65532), sets `MUNARIUM_TLS_CERT_FILE` and `MUNARIUM_TLS_KEY_FILE`, and switches the probes to `scheme: HTTPS`, on both pod groups. Values without a `tls` key (as reused from a 1.5 release) render TLS too. `false` renders the explicit plaintext opt-out `MUNARIUM_TLS=disabled` and nothing else |
| `tls.secretName` | `munarium-server-tls` | a `kubernetes.io/tls` Secret: `tls.crt` holds the leaf and then any intermediates, `tls.key` its key. The certificate must list the names callers use, such as `munarium-server`. `munarium-server tls-init --out <dir> --name munarium-server` generates a set; `kubectl create secret tls munarium-server-tls --cert <dir>/munarium-server.crt --key <dir>/munarium-server.key` installs it. Rotate by replacing the Secret and restarting |
| `tls.publicUrl` | `""` | `MUNARIUM_CONSOLE_PUBLIC_URL`. With `tls.enabled=false` behind a load balancer that serves HTTPS, set its `https://` origin so the console keeps `Secure` cookies. An `http://` origin with `tls.enabled` fails the render |
| `console.sessions` / `console.auth` | `legacy` / `token` | Allow revocable sessions with `enabled` on all replicas, complete the fleet cutover, then select `proxy` or `oidc` for the serving pods. |
| `console.oidc.issuer` / `console.oidc.audience` / `console.oidc.mappingConfigMap` | `""` | [Direct sign-in](../../../docs/guides/console-oidc.md) requires these three values and `tls.publicUrl`. The mapping ConfigMap contains `operators.yaml`. |
| `console.oidc.clientSecretName` / `console.oidc.tokenSignIn` | `""` / `disabled` | Optional Secret with a `client-secret` key and the emergency token switch. Leave the name empty for a public client. |
| `console.oidc.jwksUrl` / `console.oidc.caConfigMap` | `""` | Optional signing key endpoint and extra CA ConfigMap with a `ca.crt` key. |
| `console.proxy.issuer` / `console.proxy.audience` / `console.proxy.jwksUrl` | `""` | Exact OIDC issuer and proxy client ID are required in proxy mode. Leave `jwksUrl` empty to use discovery. |
| `console.proxy.mappingConfigMap` / `console.proxy.caConfigMap` | `""` | Name the ConfigMap with an `operators.yaml` key. Optionally mount a private outbound CA using a ConfigMap with a `ca.crt` key. |
| `console.proxy.tokenHeader` / `console.proxy.tokenSignIn` | `Authorization` / `enabled` | ID token header and the Server's break-glass switch. |
| `tls.backend.caConfigMap` / `tls.backend.hostname` | `munarium-server-ca` / `munarium-server` | with the gateway and TLS enabled, a Gateway API `BackendTLSPolicy` makes the gateway re-encrypt to Server and verify its certificate: the ConfigMap's `ca.crt` is the CA that signed it, and the host name is one the certificate lists. Empty fails the render; there is no skip-verification value |
| `staticTokens` | `demo-rw-token:demo:rw,demo-ro-token:demo:ro` | `MUNARIUM_STATIC_TOKENS` — demo literals; replace them |
| `workloadIdentity.clientId` | `""` | Azure workload-identity UAMI client id. Set: pods get the `azure.workload.identity/use` label + a `munarium` ServiceAccount annotated for federation. Empty: no annotation, so the chart still installs on a non-Azure cluster |
| `sourceStore.account` | `""` | Azure storage account for document bytes. Set: `MUNARIUM_SOURCE_STORE=az` via workload identity. Empty, and no `sourceStore.s3.bucket`: `MUNARIUM_SOURCE_STORE=pg` (bytes in Postgres), which is what keeps a plain `helm install` working with no Azure at all |
| `sourceStore.container` | `"sources"` | blob container |
| `sourceStore.s3.bucket` | `""` | bucket for document bytes in S3 or a compatible store. Set: `MUNARIUM_SOURCE_STORE=s3`. Not together with `sourceStore.account` |
| `sourceStore.s3.region` / `sourceStore.s3.endpoint` | `""` / `""` | `MUNARIUM_S3_REGION` and `MUNARIUM_S3_ENDPOINT`. One of them is required |
| `sourceStore.s3.secretName` | `""` | Secret with the keys `access-key-id` and `secret-access-key`. Empty: the AWS credential chain of the pod |
| `docIntel.provider` / `docIntel.endpoint` | `""` / `""` | document-intelligence escalation; empty = OFF, the product default — it is paid and egresses ([guide](../../../docs/guides/document-intelligence.md)) |
| `matrix.baseUrl` | `""` | Sets `MUNARIUM_MATRIX_BASE_URL` to the Matrix query Service. Install Matrix as a separate release. [Matrix chart](../../../../matrix/deploy/helm/munarium-matrix/README.md) |
| `cell.instances` | `2` | CNPG cluster size (1 primary + 1 replica) |
| `cell.storage` | `10Gi` | per-instance volume |
| `cell.imageName` | `ghcr.io/cloudnative-pg/postgresql:16` | CNPG operand image; the official image ships pgvector (the old tensorchord pin was webhook-rejected — see Status) |
| `gateway.enabled` | `true` | Envoy Gateway resources |
| `gateway.tls.enabled` | `true` | 1.6.0: the Gateway's listener serves HTTPS on 443, terminating TLS with the Secret below. Values without `gateway.tls` (as reused from a 1.5 release) render HTTPS too. `false` is the explicit plaintext opt-out, the same rule as `tls.enabled`: an HTTP listener on 80, only for TLS that ends at a load balancer in front of the gateway |
| `gateway.tls.secretName` | `munarium-gateway-tls` | a `kubernetes.io/tls` Secret in the release namespace holding the Gateway's certificate and key, for the names clients use. **Create it before installing** (`kubectl create secret tls munarium-gateway-tls --cert <cert> --key <key>`); the install notes repeat this. Empty fails the render |
| `gateway.requestTimeout` | `0s` | the longest time for one request or stream through the gateway; `0s` is no limit. [Time limits](#time-limits) |
| `gateway.streamIdleTimeout` | `3600s` | how long a request or stream may stay open while no byte moves; `0s` is no limit. [Time limits](#time-limits) |
| `directGrpc.enabled` / `directGrpc.port` | `true` / `50051` | plane 3: LoadBalancer straight to the gRPC port |

For a split-role Matrix deployment, set `MUNARIUM_MATRIX_CONTROL_URL` to the
Matrix control Service. Set `MUNARIUM_MATRIX_CONSOLE_TOKEN_REF` to the name of an
environment variable holding the console service bearer or to `file:<path>`
for a mounted secret. Add these environment variables to the Server
Deployment with a Helm post-renderer.

The database URL is not a value: it comes from the CNPG-generated app secret
(`munarium-cell-a-app`, key `uri`), wired by the deployment template.

### Connect through PgBouncer

Many Servers can share fewer database sessions through PgBouncer in
transaction mode. The chart does not install it.

1. Set up PgBouncer and the role as in
   [Connect through PgBouncer](../../../docs/ops/connection-pooler.md). The role
   is `app`.
2. Create a Secret with the connection URI of PgBouncer in the key `uri`.
3. Set `database.poolerSecretName` to its name, and `database.poolerSecretKey`
   if the key has another name.

Requests then go through PgBouncer. Migrations still use the URI of the
CNPG secret.

To [read from a physical standby](../../../docs/guides/replica-reads.md),
set `database.replicaSecretName` to a separate Secret with the read-only URI.
`database.replicaSecretKey` defaults to `uri` and `database.replicaReceiver`
defaults to `replica_ops.receiver`. Set `database.replicaMaxConns` to limit
connections per serving pod. Only the API Deployment receives these settings.
Builder and search pods receive no read Secret. An empty value inherits
the primary request pool limit. This works with or without PgBouncer on
the primary. The read URI may point to its own transaction pooler.

Since 1.6.0 the direct gRPC LoadBalancer reaches Server's TLS listener; clients
trust the CA that signed `tls.secretName`. With `tls.enabled=false` it exposes a
plaintext listener: terminate TLS at a configured ingress/proxy and disable the
direct LoadBalancer with `directGrpc.enabled=false` if it is not needed.

## Gateway

With `gateway.enabled`, one `HTTPRoute` takes REST and gRPC on the same port.
Requests whose content type starts with `application/grpc` go to Server's port
50051, all others to 8080. TLS on both sides is the default. gRPC also works
with either plaintext choice, `tls.enabled: false` or
`gateway.tls.enabled: false`.

The chart was tested with Envoy Gateway 1.10.1 on k3s. It needs 1.8 or later,
because the resource definitions of 1.7 lack the limit for silent streams.
Those of 1.8.0, 1.8.6 and 1.9.5 have every field the chart uses, but the chart
has not run on these versions.

Before you upgrade an existing release to this chart, check the version of
Envoy Gateway and upgrade it first if it is older than 1.8. `helm upgrade` of
Envoy Gateway does not update its resource definitions. Apply those as its own
upgrade notes describe. Then upgrade this chart as usual. Helm changes the route
`munarium-rest` in place and removes the earlier `munarium-grpc` route.

### Time limits

Without a limit in the route, Envoy ends a request 15 seconds after it has
arrived. The chart sets none for the whole request, because Server has no
overall limit for index builds, runbook steps, batches of files and session
turns. Server ends other work itself:

| Work | Server's limit |
|---|---|
| Raw evidence upload | 60 seconds without data, 540 seconds in all |
| One model request | 300 seconds, and more for retries; a turn can make several |
| Extraction of one PDF | 120 seconds of waiting and 600 seconds of work, adjustable; a batch can hold 5,000 files |
| MCP tool call | `MUNARIUM_MCP_CALL_DEADLINE_SECS`, 300 seconds by default and at most 3,600 |
| Code Mode | 15 seconds, or 45 seconds for large tables |

`gateway.streamIdleTimeout` ends a call on which no byte has moved for an hour.
That covers clients that disappeared without closing their connection. A
request that waits for its answer counts as silent, so the value must be
longer than your longest index build, or model answer that is not streamed.
For builds of several hours, raise it or use
[build jobs](../../../docs/guides/datastore.md). Server sends a
comment every 15 seconds on a REST turn stream, so those are never silent.

Set `gateway.requestTimeout` only if no caller may wait longer, for example
`45m`. It also ends streams and downloads that are still moving. A proxy or load
balancer in front of the gateway has its own limits.

## Proxy sign-on

For 1.6, provision the Gateway certificate and upstream CA before
switching the image. Verify the backend hostname against Server's
certificate and use HTTPS probes on the TLS application ports.
[Transport security](../../../docs/guides/transport-security.md#proxy-ingress-and-probes)
· [Upgrade from 1.5](../../../docs/guides/server-1.6.md)

Deploy oauth2-proxy separately and route the public console host through
it. Keep HTTPS on the upstream and trust Server's issuing CA from the
proxy. The explicit plaintext-upstream exception uses `tls.enabled: false`
with an HTTPS `tls.publicUrl`. For oauth2-proxy 7.12.0, mount an alpha
configuration that injects `Authorization: Bearer <ID token>` and allows
the console's nonce on `/oauth2/start`. Explicitly set
`oidcConfig.insecureSkipNonce: true` on the provider. It defaults to false
in alpha YAML, which adds a second nonce at sign-in and rejects refreshed
tokens without a nonce. With `--alpha-config`, legacy provider and
upstream flags cause startup errors. Move them and the settings from
`OAUTH2_PROXY_CLIENT_ID`, `OAUTH2_PROXY_CLIENT_SECRET` and
`OAUTH2_PROXY_OIDC_ISSUER_URL` into the YAML or expand those variables in
the YAML. Request `offline_access` and
configure `OAUTH2_PROXY_COOKIE_REFRESH` below the ID-token lifetime
(`30m` for one-hour tokens). If a browser-facing ingress fronts the proxy,
configure it to remove the proxy's `Gap-Auth` response header. Follow the
[proxy sign-on guide](../../../docs/guides/console-proxy-sign-on.md)
for values, mapping and recovery steps.

## Replica count and provider limits

All Server pods count the RPM and TPM limits of a provider configuration
together in PostgreSQL
([provider limits](../../../docs/ops/clustering.md#provider-limits)), however
many pods there are. Before 1.7.0 each pod divided them by
`MUNARIUM_REPLICA_COUNT`.

`MUNARIUM_REPLICA_COUNT` states the most Server processes that may share the
database, without the extra pods of an update. Above 1 Server refuses to start
with a memory ledger or memory source store. The binary default is 1.
`providerReplicaCount` controls it
([design](../../../docs/design/scale-out.md#helm-installation-upgrade-and-rollback)):

| Setting | Rendered on every pod |
|---|---|
| omitted or `auto` | `replicas`, or `autoscaling.maxReplicas` with the autoscaler, plus `builder.replicas` when `builder.enabled` (at least 1). A serving pod that also builds through an override is one process, and each separate builder is one more. With [search Servers](#search-servers) an override does not replace the builder group |
| a positive integer | that integer, even when it differs from `replicas` |

**Upgrade from an earlier release.** Charts before 1.7.0 rendered no count when
the value was omitted, so two pods each ran with count 1. Now they run with 2.
`--reuse-values` gives the same result. If a post-render or `kubectl set env`
override supplies the count, remove it and set `providerReplicaCount` in the
same change. First confirm shared stores (PostgreSQL ledger and a shared source
store) and pool capacity for the peak live pod count. Check that
`munarium_replica_count` on every pod's `/metrics` reports the expected count,
and that the console Health page shows it. A storage refusal at startup means
the storage configuration must be fixed first. One serving pod and one builder
count as 2, and then `MUNARIUM_ARTIFACT_DAMAGE_REPLICAS=single` is refused at
startup too.

**Surge.** The default RollingUpdate adds one pod above `replicas` during a
rollout. It needs its own PostgreSQL connections, but it does not add to the
provider limits. Set `strategy.rollingUpdate.maxSurge: 0` (with
`maxUnavailable: 1`) to keep live processes at `replicas`, at the cost of
serving capacity during the rollout.

**platform-v1.** The platform authority profile requires one Server process
and a count of 1; startup refuses any other count, even with shared storage.
Set `replicas: 1`, `providerReplicaCount: 1` and
`strategy: {type: Recreate}`, so Kubernetes stops the old pod before starting
its replacement. A count of 1 on a multi-pod deployment hides the extra
processes from the startup guard, so never raise `replicas` on this profile.
The render fails when the autoscaler is enabled together with this strategy or
this count.

**Roll back.** Restore the prior values, post-render overrides and chart
revision together (`helm rollback` restores all three for a Helm-managed
release). Charts before 1.7.0 render no count unless the value is set,
so their pods return to count 1 and each uses the full provider limit. If a
count of 2 is still required, carry it through a deployment override.
Drain or limit provider work during the transition and check the effective
count on each pod before resuming traffic.

What is not yet qualified on a cluster: startup guards, effective shares and
aggregate admissions at steady state and during surge, two upgrades and a
rollback ([SCALE-1-T1](../../../docs/design/scale-out.md#scale-1-t1)). The
rendering cases are checked by `scripts/test_helm_chart.py` from the
repository root.

## More serving pods

Everything here is optional. The [production profile](values-production.yaml)
sets resources, the autoscaler, a disruption budget and a spread over nodes.

**Resources.** The profile asks for one processor and 2 GiB of memory for each
serving pod, with a memory limit of 4 GiB and no processor limit. If your nodes
have less room, the pods stay pending: lower the requests. Kubernetes schedules
by the requests, and the autoscaler measures the load against them.

**Autoscaler.** `autoscaling.enabled: true` creates a HorizontalPodAutoscaler
from `minReplicas` (2) to `maxReplicas` (6). The cluster needs a metrics server.
The production profile turns it on; `autoscaling.enabled: false` with `replicas`
returns to a fixed number.
The chart then no longer writes a fixed number of pods: an upgrade repeats the
number that runs at that moment. `helm template` and tools that render without
the cluster write no number, and Kubernetes may then go to one pod until the
autoscaler acts. Let such a tool ignore `spec.replicas` of the Deployment.

- `targetCPUUtilizationPercentage` (70) compares the used processor time with
  `resources.requests.cpu`. A Server that waits for the database, a model
  provider or storage uses little processor time, so this target does not see
  that it is busy. In that case add your own metric in `autoscaling.metrics`,
  for example `munarium_admission_slots_in_use` against
  `munarium_admission_slots` through a metrics adapter. More pods do not help a database at its limit.
- `targetMemoryUtilizationPercentage` (off) is rarely useful. Server keeps
  memory for reuse, so the use does not fall with the load.
- `behavior` and `metrics` are rendered verbatim (`autoscaling/v2`).

**Database connections.** Each Server process has its own pool, one
connection for its heartbeat and up to two for its own work on tables. One more connection renews all its runbook leases
and opens only while a run executes. Server chooses the size of the pool from its
processors and from what PostgreSQL permits, unless `MUNARIUM_DB_MAX_CONNS` is set
([pool math](../../../docs/ops/clustering.md#pool-math)). Allow at least
14 primary connections per process for a pool of 10, or 17 on each serving
pod that joins the Code Mode queue: one for claim lookups and two for the
reservations of the worker are its own. Of the 10, eight serve requests and two
serve seals on a queue participant. Set at least four connections in that
budget with a worker. With `compute.enabled`, the notes budget
the three extra clients on all serving pods, including surge. Builders and search
pods use the base allowance. Add audit export separately. Behind a transaction
pooler these are [client counts](../../../docs/ops/connection-pooler.md#choose-the-sizes).

**Disruption budget.** It applies to planned disruptions such as a node drain,
not to updates, which follow `strategy`. With one serving pod,
`maxUnavailable: 1` allows the only pod to stop.

## Losing a zone

Enable `zones.enabled` only after preparing **three independent zones**.
Before relying on the result, check placement, perform a loss and return
drill in a disposable installation and reconcile every acknowledged write.
A successful render only checks configuration.

Use Kubernetes 1.32 or later and CloudNativePG 1.28 or later. Choose a
[currently supported pair](https://cloudnative-pg.io/docs/devel/supported_releases/).
The chart needs [topology spread](https://kubernetes.io/docs/concepts/scheduling-eviction/topology-spread-constraints/)
with `minDomains` (stable in 1.30), `nodeTaintsPolicy` (enabled by default
from 1.26, stable in 1.33) and `matchLabelKeys` (enabled by default from
1.27). Check these features and update the operator CRDs before upgrading.
Use [Envoy Gateway 1.4 or later](https://gateway.envoyproxy.io/news/releases/notes/v1.4.0/)
for `envoyPDB.maxUnavailable`. Check the Gateway's [EnvoyProxy parameters](https://gateway.envoyproxy.io/latest/tasks/operations/customize-envoyproxy/),
including pod spread and the proxy disruption budget.

### Before enabling zones

1. In each zone verify eligible nodes, disk capacity and network access
   for each workload. The two remaining zones must already have enough
   ready capacity for peak traffic. Replacement pods can take minutes.
   List each database and search disk, its zone and its pod's zone.
   Use a storage class with `WaitForFirstConsumer` for new zonal disks.
   If two database disks or both copies of an index are tied to the same
   zone, add a replica elsewhere first. Wait for replication or index warmup,
   verify the copy, then use the operator's replacement procedure to retire
   the redundant replica and its disk. A stricter rule cannot move an
   existing disk. Applying it too early can prevent a restart.
2. For an upgrade from 1.6, take and verify a backup, follow the normal
   database migrations and [move originals](../../../docs/guides/source-stores.md)
   off private files. Use PostgreSQL or a store whose provider guarantees
   durable writes across three zones, including evidence and published
   index artifacts. Verify the storage class, redundancy and recovery
   settings with the provider. Helm cannot establish those guarantees.
   Zone placement changes no data format.
3. Start with these values alongside the usual image and installation
   settings. For each enabled builder or worker group set at least two
   replicas. Keep builders on rolling updates so a rollout can leave one
   available. Each search group, or the search Servers without groups, needs
   at least two replicas, and the render fails with fewer. The chart puts
   them in two zones. A disk stays in its zone, so move a copy first if both
   are in the same one. Each group has its own disruption budget, which
   stops no second copy while one is missing.

   For serving and compute autoscaling, set the minimum above the most
   pods that can occupy one zone at peak. Spread rules place new pods
   but do not control which pods disappear on scale-down. With a maximum
   of six evenly spread across three zones, two pods can share a zone.
   Raise `autoscaling.minReplicas` to at least three in that production
   profile. Apply the same calculation to `compute.autoscaling.minReplicas`.
   Recheck the distribution after rollouts and after a zone returns.
   During the outage, six pods may have spread across just two zones.
   Rebalance them before relying on the original minimum again.

   ```yaml
   zones:
     enabled: true
   cell:
     instances: 3
   replicas: 2
   builder:
     replicas: 2
   compute:
     replicas: 2
   ```

4. Verify the ready pods and their node zones after rollout, scale-down
   and repair. A Deployment spreads each revision separately. Existing
   host spread rules still apply. Remove a conflicting custom zone entry.
   If a search Server reports an empty zone, check its node directly.
   Kubernetes enables `PodTopologyLabels` by default from 1.35. Earlier
   versions can leave the pod without its node's zone label.
   Mark failed nodes unschedulable with a taint the pods do not tolerate.
   A disruption budget protects the last ready member of a pair during
   voluntary eviction. It cannot prevent an outage or an unsafe rollout.
   Verify that the gateway controller actually placed the two proxy pods,
   that the external load balancer and direct gRPC endpoint can route around
   a lost zone, and that control-plane quorum survives. The chart runs no
   database pooler. If using one, provide redundant instances in separate
   zones behind a surviving address, with the same failover and drain checks.

### During loss and return

The cell places three instances in distinct zones. It requires a durable
acknowledgment from one standby for every synchronous commit. Use
[required durability](https://cloudnative-pg.io/docs/1.28/replication/)
and the [stable failover quorum field](https://cloudnative-pg.io/docs/1.28/release_notes/v1.28/).
Remove any older annotation that overrides the field. Check the actual
synchronous standby and commit setting before admitting traffic.

- Fence the failed zone, including old database connections and read
  endpoints. A partitioned Server could otherwise miss a denial. If the
  primary is lost, both replicas must be reachable for safe promotion in
  this three-instance configuration. If one is being replaced, keep the
  endpoint closed, restore the missing replica or its connectivity and
  let the operator recheck quorum. Never promote an arbitrary survivor.
- With no confirming standby, commits wait, and with them every request,
  reads included, because each reply commits an audit record. The three
  instances leave two standbys, so the loss of one does not cause this
  ([standbys](../../../docs/ops/clustering.md#standbys-and-the-loss-of-a-database-machine)).
  **Do not cancel a waiting
  commit or weaken synchronous replication.** Cancellation can end the
  wait with a local commit and a warning before another zone has the
  write. Restore the synchronous peer. If disconnecting is unavoidable,
  treat the outcome as unknown and reconcile it before retrying.
  Close the endpoint and stop writers if protection is uncertain.
  The originals pause covers only uploads. A failover can undercount
  provider calls in the current minute because that temporary counter
  commits asynchronously.
- Route requests to healthy serving pods. Until Kubernetes marks a lost node
  not ready, which took 40 to 46 seconds in a trial, the Service goes on sending
  requests to the Server on it. Use the other warm search copy
  while a zonal disk is unavailable. Rebuild from a published version
  where necessary. Builders and workers recover eligible work through
  their leases. Check interrupted jobs and uncertain client results before
  replay. Avoid publishing incomplete work.
- Bring the failed zone back as a follower. Verify WAL catch-up, current
  permissions, coverage of every index and the actual spread. Compare
  every acknowledged fact, key, sequence, original digest and audit record
  with receipts collected before and during the outage. Record recovery
  time and reconcile all receipts before the next fault. Report the size
  tested and distinguish a scaled-down rehearsal from a full-size drill.

### Without Kubernetes

Use the same placement on separate machines. Keep one PostgreSQL instance
per zone with synchronous remote flush, a quorum-aware failover manager
and fencing. Require the same object durability, redundant routing and
poolers. Set `MUNARIUM_SERVER_ROLE` and `MUNARIUM_SERVER_ZONE` for the
search fleet and verify the zones of live warmers. An empty zone means
unknown. Use the host inventory for processes without warmers. Prove
capacity and failover with the same drill.

## Temporary disk

Raw evidence uploads (`PUT /v1/evidence/{id}/bytes`) and downloads of
originals pass through a file in `/tmp`. The root filesystem of the pods is
read-only, so the chart always mounts a disk-backed `emptyDir` there. No value
turns it off.

`downloadDiskBytes` is the budget of one Server pod for all such files at the
same time. A transfer that does not fit gets 503 `overloaded`, and the client
can repeat it later.

**Only this budget protects the node from uploads and downloads.** The volume
has a limit as well, 1 GiB above the budget, but Kubernetes normally counts only
files that have a name. The files of uploads and downloads have none. The limit
does count an unpacked text index, described below, and Kubernetes evicts a pod
that exceeds it. A cluster that measures volumes with project quotas may count
all files.

- **The disk belongs to the node.** Pods on one node share it with images, logs
  and other workloads. The chart requests no ephemeral storage for it, and the
  budget does not reserve any. Keep the sum of the budgets on a node below its
  free disk.
- **The default is 16 GiB**, room for 64 evidence transfers of the largest size,
  256 MiB, or for 16 documents of 1 GiB. Server's own default of 128 GiB is more than an ordinary node has
  free.
- **Raise it** when `munarium_download_disk_refusals_total` grows or clients get
  `overloaded` for `download.disk_bytes`, and the nodes have the space. Below
  268435456 bytes the largest files never fit. [How the budget is
  counted](../../../docs/ops/admission.md#temporary-disk-for-original-downloads).

Set the budget only here. If you already set the variable yourself, one value
wins: with `kubectl set env`, the chart's value replaces yours at the next
upgrade with Helm 3. A post-renderer changes the chart's output, so its value
wins, but the volume keeps the limit from the chart. Remove the variable there,
and remove a `/tmp` mount of your own, because a container cannot have two.

An index opened from Datastore artifacts also unpacks its text index into
`/tmp`. The budget does not count that, but the volume's limit does. The chart
does not turn this mode on; if you do, give `/tmp` enough space for the open
indexes as well.

Builders get the same budget and the same `/tmp`, although no Service leads to
them. `builder.staging.sizeLimit` is added to the limit there, because a build
also unpacks its text index into `/tmp`. So a builder can take up to twice that
size and 17 GiB from its node.

## Search Servers

`searchServers.enabled: true` adds the StatefulSet `munarium-search` and lets
the serving and builder pods ask it for every search. Read
[Search Servers](../../../docs/ops/search-servers.md) first. It names what each
kind of Server does, its certificates and what happens if one stops.

The chart then also sets `MUNARIUM_RETRIEVAL_MODE=datastore` on all pods. A
collection is still searched in PostgreSQL until its
[rollout](../../../docs/guides/datastore.md) selects the Datastore.

Only a [builder](#builder-group) with a build workspace makes the indexes: set
`builder.enabled=true` and `builder.staging.sizeLimit`, also if an override
lets serving pods build. Without both the render fails. `builder.replicas` may
be 0 for a time.

1. Create the two Secrets. The certificate in `munarium-search-tls` lists
   `munarium-search-0.munarium-search`, `munarium-search-1.munarium-search` and
   so on, one name for each replica. The one in `munarium-search-client-tls`
   lists `munarium-serving`.
2. Set the artifact container and the disk size, then upgrade the release. The
   search Servers start together and fetch the indexes. A serving pod does not
   need to wait for them, but its searches get 503 until one is ready.

A new serving or builder pod is ready once every listed search Server of each
live group has answered it, or
[after 60 seconds](../../../docs/ops/search-servers.md#order-of-the-start).
The startup and liveness probes ask `/healthz`, so no pod restarts while it
waits, and a rollout has 10 minutes for each step before Kubernetes reports it
as stuck.
3. Check `search_servers` in `GET /v1/reports/scale`, or the Health page of the
   console.

To search a collection there for the first time, wait until a builder has built
its index, and then:

1. Activate it: `POST /v1/collections/{id}/activate-index` with
   `index_version_id` and `"expected_active": null`. The collection is still
   searched in PostgreSQL.
2. Prewarm it: `PUT /v1/retrieval-rollout` with `"scope_kind": "collection"`,
   `scope_id`, `"serving": "postgres"` and `"prewarm_staged": true`. The search
   Servers fetch the index.
3. Promote it: `POST /v1/index-artifacts/{index_version_id}/promote` with
   `expected_staged_generation`, the generation of the `staged` binding in
   `GET /v1/index-artifacts/{index_version_id}`. Server refuses until every live
   search Server has the index open, so try again after a minute.
4. Route it: `PUT /v1/retrieval-rollout` with `"serving": "datastore"` and
   `expected_generation`, the generation that step 2 returned.

An update replaces one search Server at a time and waits until it is ready. Its
disk stays, so it does not fetch the indexes again. A node drain also stops
only one at a time. To add a replica, first add its name to the certificate.

The zone of each search Server comes from the label
`topology.kubernetes.io/zone`, which newer Kubernetes versions copy from the
node to the pod. Without it the report shows no zone and cannot warn if all are
in the same one.

These search Servers have not yet run on a cluster. Only the rendered chart was
tested.

### Groups of search Servers

If one machine cannot hold all indexes, give each group a part of them. Read
[Groups of search Servers](../../../docs/ops/search-servers.md#groups-of-search-servers)
first.

```yaml
searchServers:
  groups:
    name: 2027-02
    members:
      - { name: a }
      - { name: b }
  groupsBefore: { all: true }
```

1. Add a name for each pod to the certificate in `munarium-search-tls`:
   `munarium-search-a-0.munarium-search-group`,
   `munarium-search-a-1.munarium-search-group` and so on.
2. Set `groups` with a new name. Put what the release runs now into
   `groupsBefore`: its list, or `{ all: true }` if it has no groups. Upgrade the
   release. Each pod that runs already restarts, one at a time. Searches go on.
3. Wait until `search_servers` in `GET /v1/reports/scale` says that the new
   groups have every part open. Then set `groupsBefore` to `null` and upgrade
   again. This removes the pods of groups that are in no list.
4. Kubernetes keeps the disks of removed pods. Delete the persistent volume
   claims `indexes-munarium-search-...` of those groups yourself.

Do the same for another number of replicas in a group: it is another list, so it
needs another name. Every group has the same disk size and resources.

## Builder group

`builder.enabled: true` adds a second Server group for the durable build-job
worker ([design](../../../docs/design/scale-out.md#scale-2-t1)). Builds and
queries then scale independently. The builder runs the same image with the
same shared environment as the serving pods, plus four role settings:

| Setting | Effect |
|---|---|
| `MUNARIUM_DATASTORE_BUILDER=enabled` | Runs the build-job worker ([datastore guide](../../../docs/guides/datastore.md)) |
| `MUNARIUM_DEPLOYMENT_PLANE=builder` | Reports the pod as plane `builder` in the fleet table, so it never counts as a ready serving node for promotion gates |
| `MUNARIUM_GRPC_ADDR=disabled` | Starts no direct gRPC listener. REST stays up for the liveness and readiness probes |
| `MUNARIUM_SHUTDOWN_GRACE_SECS` | `builder.shutdownGraceSecs`, the drain bound described below |

Its pods are labelled `app: munarium-builder`. The `munarium-server` and
`munarium-grpc-direct` Services and the gateway routes select
`app: munarium-server`, so no client traffic reaches a builder, whatever its
readiness. The builder's readiness probe only gates its own rollout. Add a
NetworkPolicy if pod-to-pod access to its REST port must also be refused.

The serving group is unchanged by enabling the builder group; the chart never
sets `MUNARIUM_DATASTORE_BUILDER` on it. A serving pod builds only if an
override enables the worker there. With [search Servers](#search-servers) the
chart requires the builder group and `builder.staging.sizeLimit` all the same.
With `providerReplicaCount: auto`, every
pod in both groups sees `replicas + builder.replicas`, so two serving pods
and one builder each see 3. Size PostgreSQL connections for both groups: each
builder pod has its own `MUNARIUM_DB_MAX_CONNS` pool
([pool math](../../../docs/ops/clustering.md#pool-math)).

**Staging.** The root filesystem is read-only. A build that writes artifacts
needs `builder.staging.sizeLimit` and a matching ephemeral-storage request in
`builder.resources`; see the
[datastore guide](../../../docs/guides/datastore.md) for the artifact store
and the remaining `MUNARIUM_DATASTORE_*` settings, which go through the same
override mechanism as the other unexposed settings below.

**Add a builder.** Enable the group (or raise `builder.replicas`) on upgrade.
With `auto`, the serving pods roll as well, because their count changes.
Check that `kubectl get endpoints munarium-server` lists only serving pods,
that each builder's log shows `build-job builder starting`, and that the
queue gauges on its ops port (`munarium_index_build_jobs`) move.

**Drain a builder.** Lower `builder.replicas`, or delete a builder pod. On
SIGTERM the builder claims no further jobs. A build in flight stops at its
next safe boundary (between sources, between versions, before seal and before
upload) and its claim is released: the job stays `running` with its lease
expired, and the next poll of any remaining builder reclaims it under a new
generation, so the drained holder can no longer write. A build that finishes
before its next boundary records its result as usual. A release counts as one
of the job's three claims, as a crash does; a released final claim is failed
with `attempts_exhausted` by the next cleanup and must be enqueued again. A
build still running when `builder.shutdownGraceSecs` expires (for example
inside a long uninterruptible parse) is abandoned and reclaimed once the job
lease (`MUNARIUM_DATASTORE_JOB_LEASE_SECS`) lapses. With zero builders left,
released jobs wait in the queue until a builder returns.

**Not supported with platform-v1**, which requires exactly one Server process.

What is not yet qualified on a cluster: adding and draining a builder with
work in flight, fencing and reclaim across pods, continued foreground service
and staging capacity ([SCALE-2-T1](../../../docs/design/scale-out.md#scale-2-t1),
[plan](../../../docs/design/cluster-qualification-plan.md#plan-scale-2-t1)).
`scripts/test_helm_chart.py` checks the rendering; PostgreSQL tests check the
drain and release.

## Compute worker

`compute.enabled: true` adds the worker that runs Code Mode programs, a
Deployment, a Service and a NetworkPolicy named `munarium-compute`. The default Server 1.7
image includes `compute_evidence`. Check custom builds for the `code-mode`
feature. Every tenant starts with the tool off.

**The NetworkPolicy only has an effect where the cluster's network plugin
enforces network policies.** Kubernetes accepts the object without an error
when nothing enforces it. Where it is enforced, only the serving pods reach the
worker, and the worker reaches nothing, not even DNS. Check this on your
cluster before you turn Code Mode on for a tenant: a pod without the label
`app: munarium-server` must not be able to open `munarium-compute:50052`.

Some network plugins apply a policy only shortly after a new pod has started. A
check on a running pod does not show this. On one k3s v1.34.3 node, another pod
could connect to a new worker for up to 2.2 seconds although the policy already
existed. A test pod with the worker's label could open connections to
other addresses for about one second, and a connection opened in that time
stayed open. Mutual TLS protects the worker's port meanwhile: it refuses every
caller without Server's certificate. The worker itself opens no connection. If
you need the policy from the first moment, use a network plugin that guarantees
it. The same delay can refuse the first connection of a new serving pod.

**Certificates.** Create both Secrets before you enable the worker, because the
worker pods and the Server pods wait for them. Generate a set for these two
alone, or issue the pairs from a corporate CA. The worker's certificate lists
`munarium-compute`, and Server's is a client certificate that lists
`compute.tls.serverName`:

```bash
munarium-server tls-init --out compute-tls --name munarium-compute --client munarium-server
kubectl -n munarium create secret generic munarium-compute-tls \
  --from-file=ca.crt=compute-tls/ca.crt \
  --from-file=tls.crt=compute-tls/munarium-compute.crt \
  --from-file=tls.key=compute-tls/munarium-compute.key
kubectl -n munarium create secret generic munarium-compute-client-tls \
  --from-file=ca.crt=compute-tls/ca.crt \
  --from-file=tls.crt=compute-tls/munarium-server.crt \
  --from-file=tls.key=compute-tls/munarium-server.key
```

Both sides read replaced files for new connections without a restart.

**What the pod gets.** Its own certificate and key, and nothing else: no
service account token, no service environment variables, no writable volume, no
capabilities, user 65532, a read-only root file system and the seccomp profile
`RuntimeDefault`. The metrics of the worker listen on loopback in the pod, so
the chart adds no scrape annotation. The probes run `/worker live` and
`/worker ready` in the container.

### Shared compute queue

Use matching Server and worker images. Enabling compute configures
the queue on both sides. For example, add this to the
image and TLS settings above.

```yaml
compute:
  enabled: true
  replicas: 2
  queue:
    environment: lab
    name: default
    connections: 16
```

1. Before a change, stop new Code Mode admissions and drain work and cleanup
   holds. Upgrade both images and the database before admitting work.
2. Give every serving replica and worker in the pool the same persistent
   installation ID and queue name. The chart maps `environment` (default
   `local`) to `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID` and `COMPUTE_ENVIRONMENT`,
   and `name` to `MUNARIUM_COMPUTE_QUEUE` and `COMPUTE_QUEUE`. Use trimmed
   names of at most 1,024 UTF-8 bytes without control characters. Keep
   tenants routed to their assigned queue across all serving replicas.
   Keep the existing installation ID, including any value previously set
   outside Helm. This ID scopes both serving and builder heartbeats, node
   snapshots and console fleet mode. Changing it creates a different fleet
   scope and requires enabling console sessions again. Keep the same ID
   on both groups if you remove the queue configuration.
3. The headless Service returns each ready worker address for the existing
   certificate name. When converting an existing ClusterIP Service, plan a
   maintenance window and recreate only the drained worker Service before
   the Helm upgrade. Kubernetes cannot change its cluster IP in place.
   Check that Server discovers every ready worker over mutual TLS.
4. Enable the matching database queue policy only after both sides have
   switched. Then enable Code Mode for the intended tenants. A chart change
   alone grants no access. Drain again before a rollback or reassignment.

**Sharing work.** In `compute.queue`, zero selects automatic limits.
Server derives `length` from live Server count and MCP concurrency. The
automatic `tenant` share is a quarter of that length, and `tokenRuns` a
quarter of the effective tenant share, each at least one. Positive overrides
must satisfy `tokenRuns <= tenant <= length` after resolution. All replicas
must agree. For PostgreSQL originals, half the download disk budget must
fit the largest table. Allow at least 64 MiB total for standard tables or
512 MiB for large ones.

**Changing the queue policy.** Set `compute.queue.policyRevision` in Helm
or `MUNARIUM_COMPUTE_POLICY_REVISION` in Compose. The first revision is 1.
Increase it when changing the length, tenant share, token limit or wait.
With automatic length, also increase it when changing the MCP request pool
size per Server. Roll out the revision and settings together. To restore
older limits, use a new higher revision. The maximum is 9223372036854775807.
Quote the decimal value in YAML or use `--set-string` for large revisions
so Helm preserves every digit.

**Sizing connections.** The chart sets `MUNARIUM_COMPUTE_CONNECTIONS` and
`COMPUTE_CONNECTIONS` to the larger of `compute.queue.connections` (default
16) and twice the maximum number of serving pods including rollout surge.
The maximum comes from `autoscaling.maxReplicas` when enabled and `replicas`
otherwise. An empty strategy adds one pod. An explicit rolling update uses
`maxSurge` (default 25%, rounded up). Recreate adds none. Builders do not
connect. Leave more than 60 seconds between planned credential changes.
Raise the floor if terminating pods can overlap further rollouts or if
another change can occur while the previous connection is still draining.
In that case one Server can need a third connection.

Calculated per worker with the default queue strategy and connection floor,
including room for one replacement connection per serving pod, the budgets are

| Installation | Maximum serving pods | With surge | Connections | Extra parent memory |
|---|---:|---:|---:|---:|
| Large | 12 | 13 | 26 | 20 MiB |
| Extra large | 50 | 51 | 102 | 172 MiB |

A worker advertises a connection lifetime of 600 seconds. Server starts
replacement after 540 seconds. A changed certificate chain or trust bundle
stops new work on old connections and allows up to 60 seconds for existing
calls to finish.

Allow 96 file descriptors plus one
per connection above 16 and eight per run. Leave process and CPU headroom
for the worker runtime.

The parent reserves 256 MiB and 250 millicores. Above 16 connections add
2 MiB per extra connection. The Control reply limit in bytes is
`max(4096, 32 + 18 × connections)`. For every byte above 4,096 add four
bytes for each of 32 queued replies on every connection. This part grows
quadratically. The calculated extra memory over the default is about
1.24 GiB at 500 connections and 3.6 GiB at 1,000. Another option is to
partition tenants across separate named queues with disjoint Server and
worker pools. Each queue orders and scales independently.

**Worker limits.** Use finite CPU and memory limits. Each standard run
reserves 320 MiB and 500 millicores. Each large run reserves 1,344 MiB.
With a large run present, budget 1,000 millicores for every run. Large
tables therefore require at least 1,600 MiB and 1,250 millicores at the
default connection budget. The default CPU request of one core covers
one standard run under contention. Request at least 1,250 millicores for
two standard runs or one large run.
Raise `standardMillicores` or `largeMillicores` on slower hosts, or set
`parallelism` to a lower count. The worker checks actual cgroup, process
and descriptor limits before offering room. If an internal panic leaves
cleanup unconfirmed, the worker can stay live but unready. After checking
for that condition, replace the affected pod to recover its capacity. `excludeTickets` (8) and
`excludeMs` (3,000) bound how long it avoids a silent owner.

**Shutdown and routing.** Server allows the configured `waitMs` (30,000)
rounded up to seconds, plus 55 seconds for preflight, execution and cleanup.
The default grace is 85 seconds and the pod gets 15 seconds more. Allow
at least 60 seconds for worker termination. Keep a ready replica during
rollout and account separately for any additional hooks. The Gateway
uses `callDeadlineSecs` (300) plus ten seconds for both request timeouts
on `/mcp` and `/mcp/{set}`. Keep upstream idle limits at least that long,
disable retries, and verify effective policy on the installed controller.
Other paths retain the general timeouts.

**Compose.** From `server/`, with the token secret supplied as described in
the Code Mode overlay, run the following after both images are ready.

```sh
docker compose -f docker-compose.yml -f docker-compose.code-mode.yml up --build
```

Set `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID`, `MUNARIUM_COMPUTE_QUEUE` and
`MUNARIUM_COMPUTE_CONNECTIONS` once. The overlay uses those same values
for the worker. Add `-f docker-compose.code-mode-large.yml` before `up` for
large tables. Compose uses the service name `compute` for all worker
addresses. Its default wait and grace match the chart. Retain the same
admission and drain sequence.

### Optional worker autoscaling

Start with fixed replicas. Use autoscaling only with a homogeneous worker
pool and a working external metrics adapter. Every worker in the pool must
offer the same profiles and usable resources. Each Server reports a view of
the same queue on its operations endpoint. The worker listener remains on
loopback. Scrape Server at intervals well below 15 seconds, for example
every five seconds. Use a cluster-local data source.

Add the namespace, deployment (`munarium-server`) and queue as scrape
target labels. Keep the instance label so each Server's gauges can be
matched before aggregation. The chart sets the serving pod label
`munarium.io/compute-queue` when autoscaling is enabled. For the initial
manual check, set the queue target label explicitly to the same value.
For Prometheus pod discovery, restrict the job to the Server operations
port and use these relabeling rules when the pod label is present.

```yaml
relabel_configs:
  - source_labels: [__meta_kubernetes_namespace]
    target_label: namespace
  - source_labels: [__meta_kubernetes_pod_label_app]
    target_label: deployment
  - source_labels: [__meta_kubernetes_pod_label_munarium_io_compute_queue]
    target_label: queue
```

The [Prometheus Adapter external rule](https://github.com/kubernetes-sigs/prometheus-adapter/blob/master/docs/externalmetrics.md)
below belongs in the adapter configuration. Server supplies the requested
number of workers, taking into account queued work and reservations. Use
the maximum across complete, current views. Summing across replicas would
count the same work repeatedly. Keep all three input gauges on the same
target with identical labels, apart from the metric name.

```yaml
externalRules:
  - seriesQuery: 'munarium_compute_desired_workers{namespace!="",deployment="munarium-server",queue!=""}'
    resources:
      overrides:
        namespace: {resource: namespace}
    metricsQuery: |
      max by (namespace, deployment, queue) (
        <<.Series>>{<<.LabelMatchers>>}
        and (munarium_compute_coverage_complete{<<.LabelMatchers>>} == 1)
        and (time() - munarium_compute_sample_timestamp_seconds{<<.LabelMatchers>>} < 15)
        and (time() >= munarium_compute_sample_timestamp_seconds{<<.LabelMatchers>>})
      )
```

Verify that the external metrics API returns a single value for the
namespace, deployment and queue. If every view is stale or incomplete,
the adapter must return no value. Alert on missing data and incomplete
coverage. Never replace missing demand with zero. Check clock agreement
and restore visibility before relying on downscaling.

**Hand over a fixed pool.** Once metrics are verified, pause admissions
and drain existing work. Removing `spec.replicas` during the upgrade can
[temporarily reduce the pool to one worker](https://kubernetes.io/docs/concepts/workloads/autoscaling/horizontal-pod-autoscale/#migrating-deployments-and-statefulsets-to-horizontal-autoscaling).
The new scrape label also rolls the serving pods. Set `minReplicas` to
the current worker count for the handover. Check the HPA, the number of
ready workers and Server coverage before resuming admissions. Lower the
minimum later if appropriate. Use a queue name that fits a Kubernetes label
and a maximum within the cluster and connection budgets.

For example, to hand over a two-worker pool, add these values.

```yaml
compute:
  autoscaling:
    enabled: true
    minReplicas: 2
    maxReplicas: 8
```

The chart omits worker `spec.replicas` under HPA control. The external
target is one unit of aggregate demand per worker (`AverageValue: 1`).
The minimum must be at least one. The default HPA tolerance is 10 percent,
so a small change in demand may leave the replica count unchanged.
Downscaling stabilizes for 300 seconds and removes
at most one pod per minute. New capacity may arrive after the caller's
deadline. To revert, first set both autoscaler bounds to the desired fixed
count and allow the pool to converge. Then set `compute.replicas` to that
count and disable autoscaling in the same upgrade. Verify fixed ownership
before removing the adapter rule.

### Large tables

`compute.large: true` allows tables of up to 1,000,000 rows and 256 MiB.
It sets the worker and the serving pods together. One large run takes up
to 45 seconds. With the default connection budget these limits cover it.

```yaml
compute:
  enabled: true
  large: true
  resources:
    requests: { cpu: "1250m", memory: 1600Mi }
    limits: { cpu: "2", memory: 1600Mi }
  terminationGracePeriodSeconds: 60
```

The setting is off by default. Read
[Large tables](../../../docs/ops/code-mode.md#large-tables) before you turn it on.

The MCP settings that publish the tool are not chart values. Set
`MUNARIUM_MCP`, `MUNARIUM_MCP_TOOL_SETS` and the token secret as described
below. The chart gives the builder group no compute setting, because it serves
no MCP request.

To remove the worker, turn Code Mode off for all tenants and set
`compute.enabled: false`.

An earlier build was checked on 1 January 2027 on one k3s 1.33.4 node on AMD64, whose network plugin
enforces policies: the rendered worker started, a pod with the label of the
serving pods ran the worked example and two tables of the largest size at once,
pods with other labels were refused, and a pod under the worker's policy reached
neither the Kubernetes API nor DNS. Not checked yet: other clusters, ARM64,
several nodes, and the serving pods themselves against the worker.

## What the chart does NOT wire (and the workaround)

The chart carries **no `MUNARIUM_TOKEN_SECRET`** — so capability-token issuance
and JWT auth are unavailable — and **no `MUNARIUM_SECRET_ANTHROPIC` /
`MUNARIUM_SECRET_OPENAI` / `MUNARIUM_SECRET_OPENROUTER`**, so BYOK provider calls
are too. A chart installed as-is therefore has neither until you add them.
There is also no `extraEnv` values hook yet, so the workaround is genuinely a
workaround until one lands: create the secret yourself and patch the env in —

```bash
kubectl -n munarium create secret generic munarium-secrets \
  --from-literal=MUNARIUM_TOKEN_SECRET=$(openssl rand -hex 32)
kubectl -n munarium set env deployment/munarium-server \
  --from=secret/munarium-secrets
# The Secret key is already the exact environment-variable name.
# Add provider keys using their full MUNARIUM_SECRET_* names when needed.
```

(or a kustomize/post-render patch, which survives `helm upgrade` better).

## Source-store selection

`sourceStore.account` selects **az** (workload identity against Blob) and
`sourceStore.s3.bucket` selects **s3**. With neither, the chart uses the **pg**
fallback. [Search Servers](#search-servers) need **az** or **s3**.

With **s3** the pods read their keys from the Secret `sourceStore.s3.secretName`.
Without it they use the AWS credential chain, for example the role of the node.
The chart creates no service account for IAM roles for service accounts.

The `gcs` and `file` backends exist in the server (`munarium-store-objects`) but
have no chart values yet — set `MUNARIUM_SOURCE_STORE` and the matching
`MUNARIUM_GCS_*` / `MUNARIUM_FILE_ROOT` vars via the same raw-env override as
above. Per-backend semantics and credentials:
[../../../docs/guides/source-stores.md](../../../docs/guides/source-stores.md).

## See also

- [../../terraform/example-aks/README.md](../../terraform/example-aks/README.md) — an
  illustrative AKS module that consumes this chart.
- [../../../docs/security-posture.md](../../../docs/security-posture.md) —
  why `staticTokens` demo literals must not survive contact with production.
