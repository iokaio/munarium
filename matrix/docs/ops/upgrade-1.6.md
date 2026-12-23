# Upgrade Matrix from 1.5 to 1.6

## Configure transport before upgrading

Matrix 1.6 requires TLS on its REST and gRPC listeners and HTTPS for outbound
calls to Munarium Server and the operator issuer by default. Choose a transport
path before changing the image tag.

- **Path A. HTTPS end to end (recommended).** Set
  `MUNARIUM_MATRIX_TLS_CERT_FILE` to the PEM certificate chain (leaf first)
  and `MUNARIUM_MATRIX_TLS_KEY_FILE` to its matching PEM private key. Configure
  callers and proxies to trust the issuing CA and connect over TLS. Use
  `https://` for `MUNARIUM_MATRIX_SERVER_URL` and, when configured, for
  `MUNARIUM_MATRIX_OPERATOR_ISSUER` and `MUNARIUM_MATRIX_OPERATOR_JWKS_URL`.
  Set `MUNARIUM_MATRIX_CA_BUNDLE_FILE` to a PEM bundle to add private CA
  trust for outbound calls.
- **Path B. Plain HTTP with explicit opt-outs.** Set
  `MUNARIUM_MATRIX_TLS=disabled` for plaintext REST and gRPC and unset both
  listener file settings. Set `MUNARIUM_MATRIX_OUTBOUND_TLS=optional` if any
  configured Server or operator issuer address uses `http://`. HTTPS calls
  still verify certificates when this opt-out is set.

The separate ops listener on port 9190 serves `/healthz`, `/readyz` and
`/metrics` over plain HTTP by design. Keep its probes and scrapes on HTTP.
See [Matrix transport security](../security/transport.md) for certificate and
client setup. Follow the [combined Server, Matrix and Lens upgrade guide](https://github.com/iokaio/munarium/blob/1a367596977d1bc71dabbc4a9f5d716da84479d7/server/docs/guides/server-1.6.md)
for the rollout order on either path. For staged version upgrades, upgrade
Server before Matrix. Use the [Matrix and Server 1.6.0 image pins](../../CONTAINER.md#published-image-160)
and the [Lens 1.6.0 image pins](../../CONTAINER.md#pair-it-with-lens).

Matrix always verifies certificates on HTTPS connections to Server and the
operator issuer. There is no setting to skip verification. Operators supply
source connection strings, and Matrix passes certificate options such as
`TrustServerCertificate=true` for SQL Server or a warehouse driver's
skip-verification setting through to the driver unchanged. On 8 December 2026,
the maintainer decided to keep these overrides available in 1.6.0. Use a trusted
certificate or a private CA for the source. Any override is the operator's
responsibility.

## Back up the database and apply migrations

Record the 1.5 image digests and deployment configuration and back up the
Matrix PostgreSQL database before starting 1.6. Use the schema-owning Matrix
connection at startup. Matrix applies these additive migrations on upgrade
from 1.5.3.

| Migration | Change |
|---|---|
| [`0017_journal_actor_display.sql`](../../src/munarium-matrix-store/migrations/0017_journal_actor_display.sql) | Adds a journal column for operator display names. |
| [`0018_job_errors.sql`](../../src/munarium-matrix-store/migrations/0018_job_errors.sql) | Adds job error codes and messages and moves legacy failure messages out of run IDs. |
| [`0019_journal_asset_index.sql`](../../src/munarium-matrix-store/migrations/0019_journal_asset_index.sql) | Indexes journal entries by asset reference within a tenant. |
| [`0020_journal_asset_kind.sql`](../../src/munarium-matrix-store/migrations/0020_journal_asset_kind.sql) | Adds a journal column for asset kind and an index over successful applies. |
| [`0021_journal_decisions.sql`](../../src/munarium-matrix-store/migrations/0021_journal_decisions.sql) | Adds decision ID and reason columns to the journal. |
| [`0022_rollback_decisions.sql`](../../src/munarium-matrix-store/migrations/0022_rollback_decisions.sql) | Adds a table for reviewed rollbacks, including proposal keys, leases and completed results. |

To roll back the Matrix binary after it has migrated the database, stop all
Matrix roles, restore the pre-upgrade database backup, then start the matching
older binaries and configuration. Use the 1.6 binary to resume a pending
reviewed rollback before restoring if it has already sent corrections to
Server. A database restore does not undo claims accepted by Server.

## Verify Server compatibility before minting evidence IDs

Set `MUNARIUM_MATRIX_TARGET_SERVER_VERSION=1.6.0` or remove the setting to
use the 1.6.0 default. Matrix checks Server's version at startup. After Server
is ready, check Matrix's `GET /version` on its REST listener. Confirm
`server_compatibility` is `exact` before minting evidence IDs. With Server
on 1.6.x, a retained 1.5.x target reports `minor_drift`. If Server was
unavailable at the startup check, restart Matrix after Server is ready and
check again.

## Move management to Server's console

Matrix 1.6 removes its built-in console. Matrix returns HTTP 404 for
`/admin` on every role. Remove `MUNARIUM_MATRIX_ADMIN` from the deployment
and `admin` from Helm overrides. Matrix logs one startup warning for a
nonblank `MUNARIUM_MATRIX_ADMIN` value. Configure Server's Matrix management
connection using the combined guide, then verify Matrix status in the
**Matrix** group of Server's console. Use `mxctl` for direct operation.

Operator identity is off by default. For Server's proxy sign-on, set
`MUNARIUM_MATRIX_OPERATOR_AUTH=oidc` and configure the issuer, audience and
mapping file. Matrix verifies the operator's ID token alongside the static
service bearer, requires both credentials to resolve to the same tenant and
authorizes the request using the mapped operator roles. Use `GET /v1/whoami`
to confirm the resolved identity. See [operator identity](../security/operator-identity.md).

The `capabilities` list on `GET /version` describes what that Matrix role
serves. Every role advertises `operator-identity` and `expected-tenant`.
Control and query roles advertise `decision-id-correlation` where they
serve those APIs. Control roles also advertise management features such as
`reports`, `jobs`, `journal-filters`, `conditional-decisions` and
`query-document-runs`. The `operator-identity` capability advertises
support for the feature regardless of whether OIDC is configured.

## Operate Matrix while Server is unavailable

Point `mxctl` at the Matrix control listener with `MUNARIUM_MATRIX_URL` and
use a Matrix bearer token with the role shown below. For requests that need
the query listener, credential setup, and read commands, see the
[operator runbook](runbooks.md#operate-matrix-when-server-is-unavailable).

| Action | Direct fallback | Matrix role |
|---|---|---|
| Probe source | `mxctl probe <source>` | `rw` |
| Introspect source | `mxctl introspect <source>` | `rw` |
| Seed a contract draft | `mxctl introspect <source> --draft` prints editable YAML. | `rw` |
| Sync source | `mxctl sync <source>` | `rw` |
| Run a query-document slice (`matrix.querydoc.run`) | `mxctl query-documents run <name> --slice <YYYY-MM-DD>` | `rw` |
| Sync document source | `mxctl sync-documents <source>` | `rw` |
| Reset document enumeration | `mxctl reset-document-pass <source>` | `mgmt` |
| Acknowledge a document denial | `mxctl document-denials acknowledge <id>` | `mgmt` |
| Verify a contract | `mxctl verify <contract>` | `rw` |
| Verify a metric view | `mxctl verify-view <view> --kind metricviews` | `rw` |
| Verify a data view | `mxctl verify-view <view> --kind dataviews` | `rw` |
| Run a mapping | `mxctl reconcile <mapping>` | `rw` |
| Promote a mapping | `mxctl mappings promote <mapping> --decision <id> [--reason <text>]` | `rw` |
| Demote a mapping | `mxctl mappings demote <mapping> --decision <id>` | `rw` |
| Roll back a mapping | `mxctl mappings rollback <mapping> --decision <id>` | `rw` |
| Validate a draft | `mxctl validate -f <file> --remote`. Omit `--remote` to validate locally. | Any authenticated role for remote validation |
| Export a draft | `mxctl export -f <file>` prints the manifest line. Commit the local YAML and the manifest together. | Local |
| Apply a draft | `mxctl apply -f <file> [--request-id <id>]` makes an API apply. A successful API apply clears an existing flag for the asset. | `rw` |
