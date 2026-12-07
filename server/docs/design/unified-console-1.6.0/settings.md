<!-- SPDX-License-Identifier: Apache-2.0 -->
# Unified console 1.6.0: settings and configuration

Part of the [unified console plan](README.md). Path conventions are in its
[sources](README.md#sources) section. `config.rs` here means
`server/src/munarium-server/src/config.rs`, and other Server paths omit
`server/src/munarium-server/src/`.

## The model

A setting is in one of these classes.

| Class | Meaning | Shown on the settings page |
|---|---|---|
| **View** | Effective value is displayed | Value, default, source |
| **View (secret)** | Only presence is displayed | `present` or `absent`, and the kind of source. Never the value, a prefix, a length or a hash. |
| **Edit** | Changed at runtime through the console | A form with review |
| **Deploy** | Changed by redeploying; shown as View | Marked "restart to change" |

**Decision: 1.6.0 makes no environment-backed setting editable.** The code
settles this:

- Server reads its configuration once at startup, in `Config::from_env`
  (called from `main.rs:166`) and the per-module readers. The only values
  re-read later are secrets resolved at call time.
- Matrix reads its configuration once at startup
  (`matrix:src/munarium-matrix-server/src/config.rs:159-298`).
- Lens reads its configuration once at startup and refuses any argument
  (`lens:src/config.rs:261-390`, `lens:src/main.rs:6-8`).

So every environment-backed setting is restart-bound. Making one editable
would need a second source of truth, precedence rules between it and the
environment, propagation to replicas and a rollback story, for each
product. That is a larger change than the console itself and most of the
settings are security-sensitive. The console instead shows the effective
value, where it came from, and that a restart is needed.

**Stored records** are different. Server already holds runtime-editable
records in the database, each with its own `/v1` route, role check,
validation and history. The console shows them and, for a short list,
offers the same operation as an action. It adds no new write path.

### Requirements for any future editable setting

A later release that wants a console-editable setting must meet all of
these. They are recorded now so the 1.6.0 pages do not block them.

1. **Storage.** A tenant-scoped or deployment-scoped table with a revision
   number, added by an additive migration.
2. **Validation.** The same validator the environment reader uses, run
   before the write.
3. **Authority.** A `/v1` route with a role check and a gRPC twin. The
   console form calls the same operation.
4. **Audit.** A history row with operator, old and new value, and a
   console action row.
5. **Propagation.** Replicas re-read on the registry interval
   (`MUNARIUM_REGISTRY_TTL_SECS`, 15 s, `config.rs:405`), and the settings
   page shows which replicas have picked up a revision.
6. **Rollback.** Reverting to a previous revision is one reviewed action,
   and the environment value remains the fallback when the row is absent.
7. **Precedence** is documented: which wins, environment or stored.

Nothing security-sensitive qualifies: authentication mode, tokens, token
secret, revocation check, listener addresses, transport security,
certificate and bundle files, console sign-in mode, the identity mapping
and credential references stay deploy-time.

## Transport security

These settings are new in 1.6.0. The design is in
[transport security](integration.md#transport-security). All are class
**Deploy**: read once at startup and changed by restarting.

| Setting | Product | Default | Required | Secret |
|---|---|---|---|---|
| `MUNARIUM_TLS` | Server | `enabled` | No. `disabled` is the explicit plaintext opt-out for the REST listener (API, MCP, console) and the direct gRPC listener. | No |
| `MUNARIUM_TLS_CERT_FILE` | Server | none | Yes, when `MUNARIUM_TLS` is `enabled` and the platform profile is off | No: a path. The file is a public certificate chain. |
| `MUNARIUM_TLS_KEY_FILE` | Server | none | Yes, with the certificate file | The path is not. The file's contents are, and are never read for display. |
| `MUNARIUM_CONSOLE_PUBLIC_URL` | Server | none | No. Set it when a load balancer, ingress or proxy terminates TLS in front of a plaintext Server: an `https://` origin makes the console issue `Secure` cookies, HSTS and `https://` links. | No |
| `MUNARIUM_OUTBOUND_TLS` | Server | `required` | No. `optional` is the explicit opt-out that accepts `http://` Matrix, inference and issuer addresses. | No |
| `MUNARIUM_CA_BUNDLE_FILE` | Server | none: the built-in public roots only | No. Needed for a generated or corporate CA. | No: a path to public certificates |
| `MUNARIUM_MATRIX_TLS` | Matrix | `enabled` | No. `disabled` is the explicit plaintext opt-out for the REST and gRPC listeners. | No |
| `MUNARIUM_MATRIX_TLS_CERT_FILE` | Matrix | none | Yes, when `MUNARIUM_MATRIX_TLS` is `enabled` | No: a path |
| `MUNARIUM_MATRIX_TLS_KEY_FILE` | Matrix | none | Yes, with the certificate file | The path is not; the contents are |
| `MUNARIUM_MATRIX_OUTBOUND_TLS` | Matrix | `required` | No. `optional` accepts an `http://` `MUNARIUM_MATRIX_SERVER_URL` or issuer address. | No |
| `MUNARIUM_MATRIX_CA_BUNDLE_FILE` | Matrix, and `mxctl` | none | No | No: a path |
| `LENS_TLS` | Lens | `enabled` | No. `disabled` is the explicit plaintext opt-out. | No |
| `LENS_TLS_CERT_FILE` | Lens | none | Yes, when `LENS_TLS` is `enabled` | No: a path |
| `LENS_TLS_KEY_FILE` | Lens | none | Yes, with the certificate file | The path is not; the contents are |
| `MUNARIUMCTL_CA_BUNDLE_FILE` | `mmctl` | none | No | No: a path |

One existing setting changes meaning: `MUNARIUM_CONSOLE_COOKIE_SECURE`
(`console_sessions.rs:161-177`) applies only when Server's listener is
plaintext and no `https://` public URL is set. Otherwise the cookie is
always `Secure`. Server had no public-address setting to reuse, so
`MUNARIUM_CONSOLE_PUBLIC_URL` is new.

**How the settings pages show them.**

- A setting that holds a file path shows the path and `present` or
  `absent`, meaning whether the file existed and was readable at startup.
  It never shows the file's contents, size, hash, subject or expiry. This
  applies to the certificate, key and bundle settings here, and to the
  file settings the console already lists.
- `MUNARIUM_TLS=disabled`, `MUNARIUM_OUTBOUND_TLS=optional` and their
  Matrix counterparts are shown with a warning mark and the words "plain
  HTTP, by explicit setting", and each is a "needs attention" item. With
  an `https://` `MUNARIUM_CONSOLE_PUBLIC_URL`, Server's listener row reads
  "plain HTTP, TLS terminated upstream" and shows the public URL.
- Each inference endpoint row shows the scheme of its address. An
  `http://` endpoint is marked the same way. Lens's own settings are not
  visible to Server, so the scheme of the address is what the console
  knows.
- With the platform profile on, the Server rows read "set by the platform
  profile" and show that profile's file paths as paths.

## Server

### Environment-backed settings

All are class **Deploy** (displayed, restart to change) unless marked
secret. `MUNARIUM_` is omitted from names.

| Group | Settings | Class | Read at |
|---|---|---|---|
| Store | `STORE`, `DB_MAX_CONNS` | Deploy | `config.rs:265,816` |
| Store | `DATABASE_URL` | View (secret) | `config.rs:274` |
| Listeners | `HTTP_ADDR`, `GRPC_ADDR`, `OPS_ADDR`, `SHUTDOWN_GRACE_SECS` | Deploy | `config.rs:278,368-385` |
| Transport (new) | `TLS`, `OUTBOUND_TLS` | Deploy; an opt-out is marked | new, [above](#transport-security) |
| Transport (new) | `TLS_CERT_FILE`, `TLS_KEY_FILE`, `CA_BUNDLE_FILE` | Deploy; the path and present or absent, never contents | new |
| Authentication | `AUTH_MODE`, `REQUIRE_UID`, `TOKEN_TTL_SECS`, `TOKEN_REVOCATION_CHECK` | Deploy | `config.rs:282,340,355,389` |
| Authentication | `STATIC_TOKENS`, `STATIC_TOKEN_FILE`, `TOKEN_SECRET`, `TOKEN_SECRET_FILE` | View (secret); for static tokens also the count per tenant and role | `config.rs:285-339` |
| Console | `CONSOLE_SESSIONS`, `CONSOLE_SESSION_IDLE_SECS`, `CONSOLE_SESSION_MAX_SECS`, `CONSOLE_COOKIE_SECURE` (shown as "always on" when the listener serves TLS); the fleet mode and epoch from the store | Deploy (fleet mode by `munarium-server console-fleet` only) | `console_sessions.rs:120-161` |
| Console (new) | `CONSOLE_PUBLIC_URL`, `CONSOLE_AUTH`, `CONSOLE_OIDC_ISSUER`, `CONSOLE_OIDC_AUDIENCE`, `CONSOLE_OIDC_JWKS_URL`, `CONSOLE_PROXY_TOKEN_HEADER`, `CONSOLE_IDENTITY_MAP_FILE`, `CONSOLE_TOKEN_SIGN_IN`, `CONSOLE_BOOTSTRAP`, `CONSOLE_MATRIX_SHARED` | Deploy | new |
| Matrix | `MATRIX_BASE_URL`, `MATRIX_CONTROL_URL` (new); each must be `https://` unless `OUTBOUND_TLS=optional` | Deploy | `config.rs:349` |
| Matrix | `MATRIX_TOKEN`, `MATRIX_CONSOLE_TOKEN_REF` (new) | View (secret) | `evidence_hierarchy.rs:235` |
| Matrix | `MATRIX_ADMIN_URL` | Removed from use; a startup warning if set | `config.rs:352` |
| Limits | `MAX_CONCURRENCY`, `CONTROL_RESERVE`, `HEAVY_CONCURRENCY`, `INTERACTION_BODY_MAX`, `IDEMPOTENCY_TTL_SECS`, `REGISTRY_TTL_SECS`, `SESSION_IDLE_TTL_SECS`, `EVIDENCE_PURGE_INTERVAL_SECS` | Deploy | `config.rs:393-411,864`; `admission.rs:295-296` |
| Token budgets | `MAX_TOKENS_*` (eight) | Deploy; the stored overrides are a stored record | `max_tokens_api.rs:53-88` |
| Fleet | `INSTANCE_ID`, `REPLICA_COUNT`, `DEPLOYMENT_PLANE`, `DEPLOYMENT_REVISION`, `DEPLOYMENT_ENVIRONMENT_ID` | Deploy | `config.rs:833,846`; `replica_fleet.rs:72` |
| Source store | `SOURCE_STORE` and the Azure, S3, GCS and file settings | Deploy | `config.rs:497-622` |
| Source store | `BLOB_SAS_REF`, `S3_SECRET_KEY_REF`, `GCS_CREDENTIALS_REF` | View (secret): the reference name and whether it resolves | `config.rs:518,579,610` |
| Document intelligence | `DOCINTEL` and its endpoint, auth, model, size and timeout settings | Deploy | `config.rs:642-677` |
| Document intelligence | `DOCINTEL_KEY_REF` | View (secret) | `config.rs:655` |
| PDF extraction | `PDF_EXTRACTION` and its eight related settings | Deploy | `config.rs:723-778` |
| Indexing | `INDEX_RECIPE`, `RETRIEVAL_MODE`, `DATASTORE_DIRECT_SPOOL` and related | Deploy | `config.rs:17-54,455`; `state.rs:758` |
| Datastore | `DATASTORE_*`, `ARTIFACT_*` | Deploy; `ARTIFACT_VERIFIER_KEY_FILE` shows the path only | `datastore_jobs.rs:207-241` and neighbours |
| Inference | `INFERENCE`, `INFERENCE_CONCURRENCY` | Deploy | `inference.rs:114-131` |
| Providers | `MANAGED_PROVIDER_DIAGNOSTICS` | Deploy | `config.rs:375` |
| Providers | `SECRET_ANTHROPIC`, `SECRET_OPENAI`, `SECRET_OPENROUTER`, and any `SECRET_<NAME>` a credential reference names | View (secret) | `server/src/munarium-providers/src/lib.rs:235-237` |
| MCP | `MCP` and its ten related settings | Deploy | `mcp.rs:166-232` |
| Platform | `AUTHORITY_PROFILE`, `PLATFORM_CONFIG_FILE` | Deploy; the file path, not its content | `platform_api.rs:60-66` |
| Logging | `LOG`, `LOG_FORMAT` | Deploy | `main.rs:157-160` |

The 1.5.3 health page already renders an effective configuration block with
secrets as present or absent (`dashboard/monitoring.rs:673-775`). The
settings page takes that block over and extends it to every row above. A
test walks the list of names the config readers consume and fails if one is
neither displayed nor explicitly excluded with a reason.

### Stored records

| Record | Table | Existing write | Console in 1.6.0 |
|---|---|---|---|
| Provider configurations, inference endpoints included | `provider_configs` | `POST /v1/providers` (rw) | View, with the API call |
| Collection inference bindings | `collection_inference_bindings` | `PUT`, `/enroll`, `/rollback` (mgmt) | View; enroll and rollback as actions; bind by API |
| Active index version | index version history | `POST /v1/collections/{id}/activate-index` | Activation as an action |
| Token budgets | `max_tokens_budgets` | `POST /v1/max-tokens` (rw) | View beside the environment ceilings, with the API call |
| Vocabulary settings | `vocabulary_settings` | `/v1.2` vocabulary routes | View |
| Collection governance | `collection_governance` | its `/v1` route | View |
| Monetary prices | `monetary_prices` | `/v1/monetary/*` (mgmt) | View |
| Command recovery policies | `command_recovery_policies` | `/v1/command-recovery*` (mgmt) | View |
| Source retention | `source_retention` | `/v1/source-retention` (mgmt) | View |
| Console fleet mode | `console_fleet_mode` | `munarium-server console-fleet` | View. Deliberately not a console action: the mode applies to every tenant ([console sessions](../console-sessions.md#cutover)). |
| Capability tokens | `access_tokens` | `/v1/access-tokens` (mgmt) | Issue and revoke, as today |

Each "View" row shows the current record, when it changed, and the API
request and `mmctl` command that changes it. Records whose write needs `rw`
are not offered as console actions, because a console operator holds `mgmt`
and the console does not convert one authority into another.

### Files

- The identity mapping file (new) is displayed on the
  [operators page](pages.md#console-sessions-and-operators): its rules, not
  secrets, and its modification time. It is edited on disk and reloaded
  when it changes. A file that fails to parse keeps the last good mapping
  and raises a "needs attention" item.
- `MUNARIUM_PLATFORM_CONFIG_FILE` is shown as a path.
- The certificate, key and CA bundle files are shown as a path and present
  or absent ([transport security](#transport-security)). They are read at
  startup only.
- There is no runtime TOML configuration.

## Matrix

Matrix has no configuration API today. Unit
[M-04](integration.md#matrix-m-04-management-reads-discovery-and-effective-configuration)
adds `GET /v1/config/effective` (mgmt), and the settings page renders it.
`MUNARIUM_MATRIX_` is omitted from names; all locations are in
`matrix:src/munarium-matrix-server/src/config.rs` unless stated.

| Setting | Class | Read at |
|---|---|---|
| `ROLE` | Deploy | `:181` |
| `AUTH_MODE` | Deploy | `:183` |
| `STATIC_TOKENS`, `STATIC_TOKEN_FILE` | View (secret); count per tenant and role | `:186-191` |
| `OPERATOR_AUTH`, `OPERATOR_ISSUER`, `OPERATOR_AUDIENCE`, `OPERATOR_JWKS_URL`, `OPERATOR_MAP_FILE` (new) | Deploy | new |
| `DATABASE_URL` | View (secret) | `:234-242` |
| `DB_MAX_CONNS`, `MAX_CONCURRENCY` | Deploy | `:244,273` |
| `HTTP_ADDR`, `OPS_ADDR`, `GRPC_ADDR` | Deploy | `:249-254` |
| `TLS`, `OUTBOUND_TLS` (new) | Deploy; an opt-out is marked | new, [above](#transport-security) |
| `TLS_CERT_FILE`, `TLS_KEY_FILE`, `CA_BUNDLE_FILE` (new) | Deploy; the path and present or absent, never contents | new |
| `SERVER_URL`, `TARGET_SERVER_VERSION` | Deploy; the URL must be `https://` unless `OUTBOUND_TLS=optional` | `:258,260` |
| `SERVER_TOKEN_REF` | View (secret): the reference and whether it resolves | `:259` |
| `PROMOTION_MIN_IDENTITY_PRECISION`, `PROMOTION_MIN_VALUE_CONFORMANCE` | Deploy. Also shown on the mapping page beside the gates. | `:261-262` |
| `ADMIN` | **Removed** with the console. If set, a startup warning says the console was removed in 1.6.0. | `:263-271` |
| `EGRESS_DEFAULT_DENY` | Deploy | `:274` |
| `LOG`, `LOG_FORMAT`, `INSTANCE_ID` | Deploy | `:275-279` |
| `FILE_ROOT`, `FOLDER_ROOT` | Deploy | `:280`; `document_sources.rs:71` |
| `JOB_LEASE_SECS` | Deploy | `roles.rs:686-694` |
| `SECRET_<NAME>` | View (secret): names referenced by applied assets and whether each resolves | `:315-319` |
| `DYNAMODB_LOCAL`, `TEST_PAUSE_MS` | Not shown as settings; if set, a warning line, because both are test hooks | adapter and `roles.rs:479` |

**Stored records in Matrix** are its assets (data sources, document
sources, contracts, query documents, metric views, data views, mappings)
and mapping promotion state. Assets are edited through the
[author page](pages.md#matrix-author) or, preferably, applied from git.
Promotion state changes through the mapping actions. Both are journaled.
Tokens and tenants are deploy-time.

The effective-configuration route reports ambient cloud credentials
(`AZURE_*`, `AWS_*`) only as present or absent per adapter. It reports each
file setting as its path and whether the file was present at startup.

## Lens

Lens has no configuration API and gets none. The console shows:

- what Server's stored endpoint configuration says: base URL host and
  scheme (an `http://` endpoint is marked as plain HTTP), models,
  declared dimension, batch and size limits, attempts, placement, budgets
  (`server/src/munarium-providers/src/openai_compatible.rs:47-130`);
- what the live check's `/readyz` discloses per stage: model, backend,
  retrieval model, dimensions, manifest digest, and the four limits
  (`lens:src/lib.rs:283-339`), plus the version from 1.6.0.

Everything else is deploy-time and is listed in the console's inference
guide link, not read from the service:

| Setting | Class | Read at (`lens:src/config.rs`) |
|---|---|---|
| `LENS_HOST`, `LENS_PORT`, `LENS_ALLOW_UNAUTHENTICATED_NON_LOOPBACK` | Deploy; not visible to Server | `:267-275` |
| `LENS_TLS`, `LENS_TLS_CERT_FILE`, `LENS_TLS_KEY_FILE` (new) | Deploy; Server sees only the scheme of the endpoint address and whether the handshake succeeded | new, [above](#transport-security) |
| `LENS_SERVICE_BEARER_FILE` | Secret; Server knows only whether its own credential was accepted | `:313` |
| `LENS_DEVICE` | Deploy; not disclosed | `:293` |
| `LENS_EMBEDDING_BACKEND`, `LENS_RERANKING_BACKEND` | Deploy; disclosed by `/readyz` as `backend` | `:304-308` |
| `LENS_*_ARTIFACTS`, `LENS_*_MANIFEST_SHA256` | Deploy; the digest is disclosed | `:317-328` |
| `LENS_REFERENCE_DIMENSIONS` | Deploy; disclosed as `dimensions` | `:330` |
| `LENS_MAX_BODY_BYTES`, `LENS_MAX_ITEMS`, `LENS_MAX_INPUT_TOKENS`, `LENS_MAX_BATCH_TOKENS` | Deploy; disclosed as `limits` | `:339-363` |
| `LENS_MAX_IN_FLIGHT`, `LENS_MAX_QUEUE`, `LENS_QUEUE_TIMEOUT_MS` | Deploy; not disclosed | `:285,371,379` |

The page compares the disclosed limits with Server's configured
`maxBatch` and `maxRequestBytes` and flags a Server limit that exceeds the
endpoint's.

## Rotation and rollback of what the console can change

The console changes only stored records through existing operations, so
rollback is each operation's own:

| Change | Rollback |
|---|---|
| Index activation | Activate the prior version; it stays listed |
| Enroll | `inference.rollback`, which restores `prior_index_id` |
| Mapping promote | Demote or rollback, each with a decision id |
| Apply in place | Apply the previous version from git; the registry keeps every version |
| Token issue | Revoke |
| Session revoke, token revoke, denial acknowledge, reset-pass | Not reversible; all are tier C with a typed target |
