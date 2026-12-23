# Upgrade Matrix from 1.0 to 1.5

This page describes the 1.0 to 1.5 upgrade. For the current release, see the
[1.6 upgrade guide](upgrade-1.6.md). For an upgrade within this guide, use Matrix
1.5.3: replace `1.5.0` with `1.5.3` in the steps below. Matrix 1.5.3 targets
Server 1.5.2 by default and reports `exact` for any Server 1.5.x. Pull
`docker.io/iokaio/munarium-matrix:1.5.3` and
[verify its signature](../../CONTAINER.md#verify-the-signature), or build the
Matrix service and `mxctl` from this checkout. The 1.5.3 Helm chart is `0.3.3`
with app version `1.5.3`. The 1.5.3 Python, .NET and Java clients support the
operations they expose on Matrix 1.0 and 1.5. Matrix 1.5.1 and 1.5.0 are
superseded.

When upgrading to 1.5.2 from 1.5.0 or 1.5.1, drain queued sync jobs first. Jobs
created before class selection was recorded are refused after the upgrade and
must be submitted again. Matrix 1.5.2 adds the additive
[migrations](../../src/munarium-matrix-store/migrations/) 0011 through 0016 at
startup; see the [release notes](../../CHANGELOG.md).

Matrix 1.5.3 adds no migration. Before moving to it from 1.5.2 or earlier, check
each `per_class_principals` DataSource for classes that share its highest access
level. Verification of that source's contracts and views is refused with
`class_selection_ambiguous` after the upgrade, and so is an interactive query
from a session that dominates more than one of those classes. Give the classes
distinct access levels, or declare them on separate DataSources; see
[how a class is chosen](../guides/mode-b-query.md#how-a-class-is-chosen).

## Before restarting Matrix

1. Back up the Matrix PostgreSQL database and use the schema-owning Matrix
   connection for startup. The service applies these additive migrations to
   a 1.0 database before it serves requests.

   | Migration | Database change |
   |---|---|
   | [0008](../../src/munarium-matrix-store/migrations/0008_document_sources.sql) | Adds the document-job flag, per-asset cursors and item state, and pending operator denials. |
   | [0009](../../src/munarium-matrix-store/migrations/0009_document_enumeration.sql) | Adds scope and enumeration epochs, retained item presence and ACL digests, provenance and the present-path index. |
   | [0010](../../src/munarium-matrix-store/migrations/0010_confluence_oauth.sql) | Adds encrypted Confluence OAuth token state keyed by tenant and asset. |

   A disposable development database that applied a prerelease revision of
   0009 has a different checksum. Recreate that disposable database before
   starting the final build.
2. Set `MUNARIUM_MATRIX_DB_MAX_CONNS` to at least 2 for `sync` or 3 for `all`.
   The default is 10 per process. Sync page publication and Confluence OAuth
   refresh can hold separate connections. Allow capacity for both per
   concurrent document sync and for other work in the process.
3. Set the Server lockstep target to `1.5.0`. For Helm upgrades with
   `--reuse-values`, pass `--set-string server.lockstepVersion=1.5.0`
   explicitly. Reusing the old chart values can retain its `1.0.0` target.
   To pick up the new chart default, omit `--reuse-values` and supply your
   deployment values without an old `server.lockstepVersion` override.
   Outside Helm, update any existing `MUNARIUM_MATRIX_TARGET_SERVER_VERSION`
   override to `1.5.0`.

   After restarting, verify the peer and target in `/version`. Server 1.5.x
   reports `exact` with target `1.5.0` and `minor_drift` with target `1.0.0`.
   With target `1.5.0`, an older 1.x peer reports `minor_behind`. A known
   major mismatch prevents startup.
4. For newly enabled sources, configure the credential references and exact
   egress hosts on the relevant [adapter or connector page](../adapters/build-matrix.md).
   For Kubernetes, use the [Helm credential and egress settings](../../deploy/helm/munarium-matrix/README.md#values).

## Rotate a Confluence OAuth encryption key

Pause sync for the affected asset and let in-flight pages finish. Revoke the
old grant in Atlassian and authorize a fresh grant. Provision the new grant's
bootstrap secret and a new 32-byte hexadecimal key under a new Matrix secret
name on every sync replica. Apply a higher asset version with a new
`connection.settings.identity` and the new `initialRefreshToken` and
`encryptionKey` references. Applying the version removes the old grant row.
Resume sync and confirm the new grant bootstraps and stores its rotated
refresh token. A retained grant rejects a changed key name, so keep its
existing key available until cutover. See [OAuth bootstrap and recovery](../adapters/confluence.md#oauth-bootstrap-and-recovery).

Treat the asset change as a document cutover. Inventory earlier Server paths
and apply the required denials through the
[operator workflow](../adapters/document-sources.md#sync-and-apply-pending-denials).

## Behaviour and validation changes

- SQL Server now offers TLS 1.2 and 1.3 through rustls with `ring`. The
  server and TDS negotiation determine the selected version. The release
  dependency check rejects AWS-LC on both musl architectures.
- The container still builds static `munarium-matrix` and `mxctl` binaries
  for `linux/amd64` and `linux/arm64`. The release profile uses Cargo's
  default `opt-level = 3`, fat LTO, one codegen unit and stripping. CI no
  longer enforces a 30 MB image limit.
- The Server bulk client validates the completed session and uses its
  cumulative counts, including entries recognized when the session opened.
  Retrying a partial upload counts each entry once.
- The unregistered Microsoft Graph library retries transient Azure VM IMDS
  failures, including 404, 410 and timeouts, with bounded attempts and
  backoff. See [Graph retry behaviour](../adapters/msgraph.md#change-content-and-access-coverage).
- CI runs PostgreSQL document-sync and Confluence OAuth store tests. The
  local `./test.ps1 -Postgres` tier runs both on disposable PostgreSQL and
  runs the OAuth tests serially. For direct runs, point
  `MUNARIUM_MATRIX_DOCSOURCE_TEST_DATABASE_URL` at an owned disposable Matrix
  database. Neither tier establishes vendor-service coverage.

See the [1.5.0 release notes](../../CHANGELOG.md#150--the-standalone-repository)
for REST changes, landing qualification and open validations.
