# Deployment runbook

How to put `munarium-server` into a cluster with what ships in this
repository, and how to know it worked. It covers the two shipped shapes — the
Helm chart ([../../deploy/helm/munarium/README.md](../../deploy/helm/munarium/README.md))
on any Kubernetes with the CloudNativePG operator, and the illustrative AKS
Terraform module ([../../deploy/terraform/example-aks/README.md](../../deploy/terraform/example-aks/README.md))
that consumes the chart. `docker compose up` is the evaluation path and is
not a deployment. Status, stated plainly: the chart's first install was
validated on kind; the AKS module is authored and syntax-checked, not yet
applied end to end. Expect a shakedown pass on a first cloud install.

For an upgrade to Server 1.3, follow the
[release/upgrade checklist](../guides/server-1.3.md).

## 0. Preconditions

- A cluster you can `helm install` into, with the **CNPG operator** present
  (the chart declares a `postgresql.cnpg.io/v1 Cluster`; nothing installs
  the operator for you), and **Gateway API CRDs + Envoy Gateway 1.8 or later**
  if you keep `gateway.enabled=true`
  ([tested version](../../deploy/helm/munarium/README.md#gateway)).
- A registry the cluster can pull from; publishing your own build also needs push credentials.
- Docker (BuildKit), the pinned Rust toolchain and PowerShell 7 on the build machine — or
  a released image, pinned by digest, in which case skip §2.
- Secrets decided ahead of time: `MUNARIUM_TOKEN_SECRET` (≥ 32 random
  bytes), the `MUNARIUM_SECRET_*` provider keys you intend to use, and the
  static tokens that replace the chart's demo values. `staticTokens` is a chart
  value; capability signing secrets and provider keys need the additional
  Secret/environment wiring documented in the chart README.

## 1. Gate

```powershell
cd server
.\gates.ps1
```

The identical gate list CI runs — fmt, clippy, workspace tests against a
recreated `munarium_ci` database, conformance (in-process, pg, black-box on
both planes, platform, cluster), both doc drift checks, the crate-boundary
grep, the additive-migrations grep, cargo-deny. Build images only from a
green, clean tree.

## 2. Build and push the image

```powershell
.\build.ps1 -Image -ImageTag <tag>            # docker build of the musl -> distroless image
docker tag munarium-server:<tag> <registry>/munarium-server:<tag>
docker push <registry>/munarium-server:<tag>
```

Use a tag that names exactly one commit — the short SHA of a clean tree is
the convention CI uses — so `/version` on a running pod can be matched to a
source revision. Never re-push a tag with different bytes; a tag that moves
defeats every check in §4.

Signed release images (with SBOM and provenance) are cut by Ioka outside this
repository. A build from source per the above is the reference when in doubt.

## 3. Install or upgrade

Configuration lives in Helm values (or your overlay), not in the image. A new
image may require newly declared configuration, so change values **with or
before** the image they belong to, never after.

```bash
helm install munarium deploy/helm/munarium -n munarium --create-namespace \
  --set image.repository=<registry>/munarium-server --set image.tag=<tag> \
  -f /path/to/private-values.yaml

helm upgrade munarium deploy/helm/munarium -n munarium --reuse-values --set image.tag=<new-tag>
kubectl -n munarium rollout status deployment/munarium-server
```

For production, also pass `-f deploy/helm/munarium/values-production.yaml` on
install and on every upgrade. It sets resources, a disruption budget and a
spread over nodes for the serving pods. The chart states the number of Server
processes in `MUNARIUM_REPLICA_COUNT`, and above 1 Server refuses per-process
storage. Before upgrading a release from before 1.7.0, read the
[chart's replica-count section](../../deploy/helm/munarium/README.md#replica-count-and-provider-limits).

The private values file must set `staticTokens` to your comma-separated
`token:tenant:role` registrations. Using a YAML value avoids Helm interpreting
the commas as separate `--set` assignments. For the published image, set `image.repository=iokaio/munarium` and use the
[`image.tag` default](../../deploy/helm/munarium/values.yaml). Pass that tag explicitly
with `--reuse-values` so Helm replaces the previous tag. Select a qualified candidate
explicitly when rehearsing an upgrade.

Then add what the chart does not wire — the token secret and provider keys —
as a Kubernetes Secret patched into the deployment's environment (or a
post-render patch, which survives `helm upgrade` better); the chart README
has the exact commands. Migrations are
additive-only, but this does not guarantee mixed-version policy enforcement.
Drain and upgrade every reader, writer and worker before activating 1.3 governance,
guarded commands, source denial or provider controls; consult
[clustering](clustering.md) and the [1.3 upgrade guide](../guides/server-1.3.md).

**With the AKS module:** copy `example.tfvars` to `terraform.tfvars`, edit
it, then `terraform init`, `plan` and `apply`. An upgrade is the image tag
changed in your tfvars and another `plan` → `apply`; read the plan, and treat
any proposed destroy as a stop — infrastructure deletion belongs in an
explicit teardown, never in a deploy.

### Update the database first

From 1.7.0 on, this command of the new image updates the database while the old
Servers still run:

```bash
docker run --rm -e MUNARIUM_STORE=postgres -e MUNARIUM_DATABASE_URL \
  iokaio/munarium:<new-tag> migrate
```

It needs no other setting, except `MUNARIUM_DATABASE_DIRECT_URL` behind PgBouncer
or where the role of the first address does not own the database.
The Helm chart [runs it in every upgrade](../../deploy/helm/munarium/README.md#the-database-in-an-upgrade).
A Server that finds an older database still updates it at its start, so a small
installation does not need the command. If the `interactions` heap exceeds
PostgreSQL's `effective_cache_size`, [prepare the history](clustering.md#postgresql-interaction-history)
first. Otherwise both the command and Server startup refuse before applying
any pending migration when 0142 is pending.

Back up the database before. After the first migration, a Server of the earlier
release can no longer start on it, and only the backup leads back.

| Argument | Effect |
|---|---|
| `--check` | changes nothing and prints JSON: `pending` has the missing migrations, and `tables` the tables that these read as a whole, with their size in bytes. `refusal` gives the reason the upgrade would stop for unprepared history, or `null`. `larger_than_cache` marks a table above `effective_cache_size`, which can take long. `prepared` is true if the long work on it is already done, by `--prepare` or for 0142 [by hand](clustering.md#postgresql-interaction-history) |
| `--prepare` | does the long work [before the update](#prepare-large-tables) and applies no migration |
| `--unprepared` | allow the index build and validation under an exclusive lock during a maintenance window. Only the command accepts this option. It cannot be combined with `--check` or `--prepare` |
| `--lock-wait-ms <n>` | how long a migration waits for a table in use before it is undone and starts again. The default is 2000, or the `lock_timeout` of the role, the database or the connection string. 0 waits without limit. Migration 0142 always uses 2000 |

- While a migration waits for a table, new requests for that table wait behind it.
  Therefore the wait is short, and the requests pass in a pause of 5 seconds before
  the next attempt. Attempts go on until one succeeds. A migration that has worked for
  minutes before it must wait also starts again, so end long transactions first, such
  as reports and `pg_dump`. The log names the migration, the attempt and the age of
  the oldest transaction.
- The command can run several times and beside starting Servers. One of them
  migrates, and the others wait.
- Exit status 0 means that the schema is complete, 1 that it is not and 2 that an
  argument or setting is wrong. Migrations that were finished before a failure stay.
  With `--check` or `--prepare`, 0 means that the command succeeded, also if migrations are missing.
  In the JSON from `--check`, read `refusal` before upgrading. A non-null message says why the next
  migration run would stop and how to prepare the table. The command checks
  again under the migration lock because the size or cutoff can change.
- `artifact-damage`, `console-fleet`, `platform-enroll` and `sign-in-settings` no longer
  update an older database. They stop and name `migrate`.

### Prepare large tables

A migration keeps its tables locked until it ends, and with large tables that can
take long. From 1.6.0 on, do this work before the update, while the old Servers go
on working:

```bash
docker run --rm -e MUNARIUM_STORE=postgres -e MUNARIUM_DATABASE_URL \
  iokaio/munarium:<new-tag> migrate --prepare
```

It adds the columns, checks and indexes of the migrations 0104, 0109, 0114, 0116,
0118, 0121, 0138, 0145, 0162, 0175 and 0184 to the tables that 1.6 fills. It changes rows in small
parts and builds indexes beside the writers. A table is locked only for a moment, and
if it is in use, the command tries again after a pause of 5 seconds. Then `migrate`
finds the work done.

- Back up the database before. Servers of 1.6 can run and start on a prepared
  database. The additions stay, and there is no command that removes them.
- It needs free disk space. Every row of `gate_findings` is written again, so allow
  for that table once more and for the same amount of WAL, and in addition for the new
  indexes. Replicas receive the same amount.
- An index build waits for every older transaction of the database. End long ones,
  such as reports and `pg_dump`.
- If it is interrupted, start it again. It goes on with what is missing.
- While it runs, `migrate` and a Server of the new release refuse to update the
  database. So start neither before it has ended.
- It does not prepare 0125, 0127, 0157 and 0161. `migrate --check` shows how large their
  tables are. 0142 has [its own preparation](clustering.md#postgresql-interaction-history).

### A database from a build of `main`

The migrations 0104, 0109, 0114, 0116 and 0118 changed before 1.7.0, after they had
been on the public branch `main`. The former and the present files make the same
schema. If a Server that you built from `main` has applied a former file, 1.7.0
recognizes its checksum, records the present one and goes on. It refuses every other
difference, as before. The older build can then no longer start on the database. The
release 1.6.0 has none of these migrations.

## 4. Verify the rollout, not the hostname

A stable hostname keeps serving from old healthy pods while a new pod
crash-loops, so "the site is up" proves nothing about the new image. Check
the new pods:

```bash
kubectl -n munarium get pods -l app=munarium-server \
  -o jsonpath='{range .items[*]}{.metadata.name}{"\t"}{.spec.containers[0].image}{"\t"}{.status.phase}{"\n"}{end}'

curl -fsS https://<host>/healthz
curl -fsS https://<host>/readyz                 # ok | not ready | draining
curl -fsS https://<host>/version                # the version you built
curl -fsS https://<host>/openapi.json | jq '.paths | length'
jq '.paths | length' docs/api/openapi.json      # must be the same number
```

A different path count indicates that the served API and local specification
need investigation. A matching count alone does not prove they are identical;
check the pod image digest and `/version` as well. Then exercise the planes:
a gated write with the rw token and
a read-back with the ro token on REST; `grpcurl … grpc.health.v1.Health/Check`
through the gateway (and on :50051 if `directGrpc.enabled`); and, through a
port-forward (never an ingress), `/metrics` on :9090 reporting
`munarium_build_info` for the new version. Runbooks are applied to the
database, not carried by the image, so re-check `GET /v1/runbooks` after any
database change.

## 5. Roll back

```bash
helm history munarium -n munarium
helm rollback munarium <known-good-revision> -n munarium
kubectl -n munarium rollout status deployment/munarium-server
```

or set `image.tag` back to the previous value and upgrade. Restore the prior
values and any post-render or `kubectl set env` overrides with the chart
revision: a rollback to a chart from before 1.7.0 can remove the rendered `MUNARIUM_REPLICA_COUNT`. Before 1.7.0 each pod then uses the full
provider limit. Migrations are
additive-only, but read the candidate release's compatibility and rollback
instructions before reusing its database with an older binary. Server 1.1.1
adds no migration; rollback to 1.1.0 restores the earlier query-expansion
routing behavior, and rollback to 1.0 requires removing Ollama dependencies.
A datastore
rollout is independent of the image: `PUT /v1/retrieval-rollout` with
`serving: postgres` (or `mmctl datastore rollout set … postgres`) is the
per-scope rollback and is never gated.

## 6. Backups

A deploy is not a backup. Before the first production upgrade, confirm that
point-in-time recovery exists — a CNPG cell as the chart creates it has a
replica but **no WAL archive** until you configure one; a managed PostgreSQL
brings its own — and that you have drilled the restore:
[backup-restore.md](backup-restore.md).
