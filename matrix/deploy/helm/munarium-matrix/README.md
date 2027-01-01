# munarium-matrix Helm chart

The structured-evidence plane as a Kubernetes release: **one Deployment per
runtime role** (`control`, `query`, `sync`, `reconcile` — or a single `all`),
a Service per role, and nothing else. Chart `0.4.0` deploys Matrix `1.6.0` and
targets Munarium Server `1.6.0` by default (`server.lockstepVersion`).

**Historical chart smoke test** (kind, 2026-08-30, with the fixture's
`matrix_owner` PostgreSQL role). Five pods
— control, query ×2, sync, reconcile — reached Ready, the store migrated into
schema `matrix`, and the properties worth having were checked rather than
assumed:

| Checked | Answer |
|---|---|
| `/healthz`, `/readyz`, `/version` on the control role | 200 · `{"ok":true}` · role `control`, `server_compatibility: unknown` |
| the registry on the **query** role | **404** — role isolation is structural, not configuration |
| `…/contracts/{name}/execute` on the **control** role | **404**; on the query role, a 422 naming the missing intent field |
| the sync and reconcile roles | `role loop starting` — the queues run where they should |
| the query role's gRPC plane | listening on 50151; `grpcurl list` returns `matrix.v1.MatrixQuery` |
| an unreachable server | a warn and a boot, not a crash: the lockstep verdict is `unknown` and the runtime fails closed later |

It also found what rendering could not: reflection listed the query service
and **not** `grpc.health.v1.Health`, so the `grpcurl … Health/Check` command
[the gRPC guide](../../../docs/api/grpc.md) prints answered "target server does not
expose service" against a server that was serving it. Fixed in `grpc.rs`, and
the conformance scenario that was supposed to cover it — and never called
reflection at all — now does.

Every measured number elsewhere in these docs comes from a managed-container
deployment (Azure Container Apps), not from this chart; the chart sets the same
`MUNARIUM_MATRIX_*` environment that deployment does, variable for variable.
**No production cluster runs it, and no ingress, TLS or autoscaling has been
exercised** — a one-node kind install proves the manifests and the role
split, not an operator's environment.

## What the chart does NOT do, on purpose

- **It does not create the database, the schema or the role.** Matrix runs as
  `matrix_owner`, which owns schema `matrix` and is denied `public`; the
  `registry.matrix_owner_cannot_write_public` scenario proves that posture on
  every run of the Postgres tier. Creating a role from a chart would put a superuser
  credential in `values.yaml`. Create both with
  `fixtures/t0/sql/01-roles-and-schema.sql`, then hand the chart a Secret
  holding the URL.
- **It carries no source credential as a value.** `credentials[]` maps a
  `credentialRef` name to a key of an existing Secret; the variable Matrix
  reads (`MUNARIUM_MATRIX_SECRET_<REF>`) is populated from that Secret at pod
  start and never appears in the rendered manifest.
- **It does not issue certificates.** From 1.6.0 the REST and gRPC ports
  serve TLS by default from a Secret you name in `transport.secretName`
  (`tls.crt` and `tls.key`, as a `kubernetes.io/tls` Secret holds them);
  `helm install` refuses without one. `transport.caBundle` mounts the CA that
  signs Server's certificate, the probes switch to `scheme: HTTPS`, and an
  ingress in front re-encrypts and verifies the certificate.
  `transport.tls: disabled` and `transport.outboundTls: optional` are the
  explicit plaintext opt-outs, and `server.url` defaults to `https://`. See
  [transport security](../../../docs/security/transport.md).

## Composition with the server chart

Install Server 1.6.0 first. Configure its Matrix base URL for the query
role and its Matrix control URL for management pages. Use hostnames covered
by the Matrix listener certificate, and configure Server to trust its CA.
[Server operator guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/console.md#matrix)

With an existing Matrix listener TLS secret and a Server certificate trusted
by Matrix, install the Matrix chart:

```sh
helm upgrade --install munarium-matrix deploy/helm/munarium-matrix \
  --set-string image.tag='1.6.0@sha256:6f059876fd1a4a0a3d37315babd754dc022d693e9a45c1d5fa74275360090907' \
  --set transport.secretName=munarium-matrix-tls \
  --set server.url=https://munarium-server:8080 \
  --set database.secretName=munarium-matrix-db \
  --set server.tokenSecretName=munarium-matrix-server-token
```

With the default target, Matrix reports `exact` in `/version` for Server 1.6.x.
See the [transport guide](../../../docs/security/transport.md) for CA setup.

## Values

| Key | Default | What it does |
|---|---|---|
| `image.repository` / `image.tag` | `docker.io/iokaio/munarium-matrix` / `"1.6.0"` | Matrix image repository and tag. To pin the index, append `@sha256:<digest>` to the tag. |
| `roles[]` | control 1 · query 2 (grpc) · sync 1 · reconcile 1 | one Deployment + Service each; `grpc: true` exposes 50151 on that role |
| `database.secretName` / `.key` | `munarium-matrix-db` / `url` | `MUNARIUM_MATRIX_DATABASE_URL` from an existing Secret |
| `server.url` | `https://munarium-server:8080` | `MUNARIUM_MATRIX_SERVER_URL` |
| `server.lockstepVersion` | `"1.6.0"` | `MUNARIUM_MATRIX_TARGET_SERVER_VERSION`, checked at boot |
| `server.tokenSecretName` / `.tokenKey` | `munarium-matrix-server-token` / `token` | the server token Matrix seals with |
| `staticTokens` | demo literals | `MUNARIUM_MATRIX_STATIC_TOKENS`; replace them |
| `credentials[]` | `[]` | Maps `{ref, secretName, key}` to `MUNARIUM_MATRIX_SECRET_<REF>` on each role. Matrix uppercases `ref` and replaces hyphens with underscores. |
| `egressDefaultDeny` | `true` | Sets `MUNARIUM_MATRIX_EGRESS_DEFAULT_DENY` for the runtime's DataSource egress checks. Document connectors, Cosmos DB and DynamoDB enforce their own asset allowlists. |
| `workloadIdentity.clientId` | `""` | With a client ID, the chart configures the service account and `AZURE_CLIENT_ID` for the Azure workload identity webhook. |
| `operatorIdentity.enabled` | `false` | Sets `MUNARIUM_MATRIX_OPERATOR_AUTH=oidc` so Matrix verifies operator tokens from Server's console (1.6.0). See [operator identity](../../../docs/security/operator-identity.md). |
| `operatorIdentity.issuer` / `.audience` | `""` | `MUNARIUM_MATRIX_OPERATOR_ISSUER` / `_AUDIENCE`; required when enabled |
| `operatorIdentity.jwksUrl` | `""` | `MUNARIUM_MATRIX_OPERATOR_JWKS_URL`, only for an issuer without discovery |
| `operatorIdentity.mapConfigMap` / `.mapKey` | `""` / `operators.yaml` | An existing ConfigMap holding the mapping file, mounted read-only at `/etc/munarium-matrix/operators`; required when enabled |
| `auditExport.secretName` | `""` | Existing Secret for [journal export](../../../docs/ops/audit-export.md) on control and all replicas. Empty disables delivery. |
| `metrics.scrapeAnnotations` | `true` | Prometheus annotations for `/metrics` on 9190 |
| `resources` | 100m/128Mi – 1/512Mi | per pod |

Use a dedicated Secret for journal export. Give it a `destinations.json`
key and one key per credential file. The chart sets
`MUNARIUM_MATRIX_AUDIT_EXPORT_FILE` to
`/etc/munarium-matrix/audit/destinations.json` and mounts the Secret
read-only there. For a key named `bearer`, reference
`/etc/munarium-matrix/audit/bearer` in the JSON. Restart the control or
all replicas after editing destinations. Use an image that supports
journal export. Older images ignore the setting.

For example, map the `confluence-key` credential reference to a key in an
existing Secret. Use the same mapping on every sync replica. Configure the
other connector and Server ingest references in the same way.

```yaml
credentials:
  - ref: confluence-key
    secretName: matrix-confluence
    key: encryption-key
egressDefaultDeny: true
```

Set `egress.allowHosts` on each asset using the
[adapter and connector guides](../../../docs/adapters/build-matrix.md). The
chart's setting controls application egress checks. Configure pod network
policy in the cluster. The chart uses the runtime's default pool size of 10.
If your deployment overlays `MUNARIUM_MATRIX_DB_MAX_CONNS`, use at least 2
for `sync` or 3 for `all`. See the [upgrade guide](../../../docs/ops/upgrade-1.6.md).

## Render it

```
helm template mx deploy/helm/munarium-matrix --set image.repository=munarium-matrix --set image.tag=local | kubectl apply --dry-run=client -f -
```

## Install it on a laptop cluster

What was actually run on 2026-08-30, start to finish. It needs a cluster
(`kind create cluster`), the image built locally, and nothing else — no
registry, no server, no cloud.

```powershell
docker build -t munarium-matrix:local matrix
kind load docker-image munarium-matrix:local

kubectl create namespace mx
kubectl -n mx create configmap matrix-init `
  --from-file=01-roles-and-schema.sql=fixtures/t0/sql/01-roles-and-schema.sql
# a Postgres that runs that SQL at first boot, so `matrix_owner` owns schema
# `matrix` and is denied `public` -- the posture the chart assumes and the
# Postgres tier proves on every run
kubectl -n mx apply -f deploy/helm/munarium-matrix/example-postgres.yaml

kubectl -n mx create secret generic munarium-matrix-db `
  --from-literal=url='postgres://matrix_owner:matrix-owner-dev@postgres:5432/matrix'
kubectl -n mx create secret generic munarium-matrix-server-token --from-literal=token='dev'

helm upgrade --install mx deploy/helm/munarium-matrix -n mx `
  --set image.repository=munarium-matrix --set image.tag=local `
  --set transport.tls=disabled
kubectl -n mx wait --for=condition=Ready pod --all --timeout=180s
```

Then the two probes worth running, because they are the ones that fail if the
role split is wrong:

```powershell
kubectl -n mx port-forward svc/munarium-matrix-control 8180:8180   # then:
curl -s -H "Authorization: Bearer matrix-demo-mgmt" -o /dev/null -w "%{http_code}" `
  http://127.0.0.1:8180/v1/datasources            # 200 on control
kubectl -n mx port-forward svc/munarium-matrix-query 8181:8180     # then:
curl -s -H "Authorization: Bearer matrix-demo-mgmt" -o /dev/null -w "%{http_code}" `
  http://127.0.0.1:8181/v1/datasources            # 404 on query -- structural
```

`example-postgres.yaml` is a **development** Postgres: one replica, no
persistence, a literal password. It exists so this page is reproducible, and
it is not what an operator deploys.
