# Server settings

Generated from the Server settings registry (`server/src/munarium-server/src/settings/catalog.rs`) and checked by `docs_coverage` (`cargo test --locked -p munarium-server docs_coverage`). Do not edit by hand.

Run this command from `server/` to regenerate the page as UTF-8.

```console
cargo run --locked -q -p munarium-server -- settings-reference docs/reference/settings.md
```

- **Default** shows the runtime default when the variable is absent.
- **Secret** identifies sensitive material. `yes` (value is never logged or displayed), `reference` (names an environment variable or `file:<path>` that resolves to a secret), `file contents` (path to a file whose contents are secret and never displayed), or `no`.
- **Restart** indicates whether changes require restarting the Server process.
- Startup recognizes `MUNARIUM_SECRET_<NAME>` as a provider credential namespace. Use a nonempty name after the prefix when referencing a custom credential from a provider configuration. An empty suffix or an unrecognized prefix still warns. A `*_REF` setting can name an environment variable or `file:<path>`.

At startup, Server logs unfamiliar `MUNARIUM_*` environment names at warning level and continues starting. The warning contains only the variable name. Known names used by the rest of the suite are recognized too.

## Store

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_STORE` | choice | memory | no | yes | Selects the PostgreSQL or in-memory ledger store. |
| `MUNARIUM_DATABASE_URL` | connection string | unset | yes | yes | Connection URI for the PostgreSQL store. |
| `MUNARIUM_RECOVERY_WITNESS` | text | unset | yes | yes | Independent installation UUID and last recovery epoch, separated by a colon. Missing or mismatched values leave continuity unknown. |
| `MUNARIUM_DB_MAX_CONNS` | unsigned integer | 10 | no | yes | Connection pool limit per Server process. |
| `MUNARIUM_PG_INDEX_BUILD_METRICS` | boolean | false | no | yes | Enables PostgreSQL index-build phase metrics. |

## Listeners

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_HTTP_ADDR` | address | 0.0.0.0:8080 | no | yes | Bind address for REST and the console. |
| `MUNARIUM_GRPC_ADDR` | address | 0.0.0.0:50051 | no | yes | Bind address for direct gRPC. The value disabled turns off the listener. |
| `MUNARIUM_OPS_ADDR` | address | 0.0.0.0:9090 | no | yes | Plain HTTP bind address for the operations listener. |
| `MUNARIUM_SHUTDOWN_GRACE_SECS` | seconds | 20 | no | yes | Maximum time to drain requests on shutdown. |

## Transport

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_TLS` | choice | enabled | no | yes | Enables TLS or opts in to plaintext REST and gRPC listeners. |
| `MUNARIUM_TLS_CERT_FILE` | file path | unset | no | yes | Certificate chain for the TLS listeners. |
| `MUNARIUM_TLS_KEY_FILE` | file path | unset | file contents | yes | Private key file for the TLS listeners. |
| `MUNARIUM_OUTBOUND_TLS` | choice | required | no | yes | Controls whether outbound HTTP peers may use plaintext. |
| `MUNARIUM_CA_BUNDLE_FILE` | file path | unset | no | yes | Additional trusted CA certificates for outbound TLS. |

## Authentication

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_AUTH_MODE` | choice | static | no | yes | Selects static credential authentication or disables authentication. |
| `MUNARIUM_REQUIRE_UID` | boolean | true | no | yes | Requires an asserted user ID on authenticated data-plane requests. |
| `MUNARIUM_TOKEN_TTL_SECS` | seconds | 3600 | no | yes | Default lifetime of a newly issued capability token. |
| `MUNARIUM_TOKEN_REVOCATION_CHECK` | boolean | true | no | yes | Checks HS256 revocation in PostgreSQL. Ed25519 checks are mandatory. |
| `MUNARIUM_GRANT_POLICY_FILE` | file path | unset | no | yes | JSON tenant grant rules, issuer bindings and service identities. See the application credential guide. |
| `MUNARIUM_TOKEN_ED25519` | credential | unset | yes | yes | JSON capability signing and verification keys. See the application credential guide. |
| `MUNARIUM_TOKEN_ED25519_FILE` | file path | unset | no | yes | File containing the Ed25519 key bundle when the inline setting is absent. |
| `MUNARIUM_STATIC_TOKENS` | token list | unset | yes | yes | Comma-separated static credentials in token:tenant:role form. |
| `MUNARIUM_STATIC_TOKEN_FILE` | file path | unset | file contents | yes | File containing static credentials when the inline setting is absent. |
| `MUNARIUM_QUOTA_OPERATORS` | list | unset | yes | yes | Comma-separated SHA-256 fingerprints of static management tokens. Select one operator per tenant that uses quotas. Requires PostgreSQL. |
| `MUNARIUM_TOKEN_SECRET` | credential | unset | yes | yes | Signing key for data-plane capability tokens. |
| `MUNARIUM_TOKEN_SECRET_FILE` | file path | unset | file contents | yes | File containing the signing key when the inline setting is absent. |

## Console

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_CONSOLE_SESSIONS` | choice | legacy | no | yes | Selects legacy console authentication or revocable sessions. |
| `MUNARIUM_CONSOLE_SESSION_IDLE_SECS` | seconds | 1800 | no | yes | Idle expiration for revocable console sessions. |
| `MUNARIUM_CONSOLE_SESSION_MAX_SECS` | seconds | 28800 | no | yes | Absolute lifetime of a revocable console session. |
| `MUNARIUM_CONSOLE_COOKIE_SECURE` | boolean | false on plaintext, always secure over TLS | no | yes | Marks the console cookie Secure even on a plaintext browser path. |
| `MUNARIUM_CONSOLE_PUBLIC_URL` | URL | unset | no | yes | Public browser address of the Server console. |
| `MUNARIUM_CONSOLE_AUTH` | choice | token | no | yes | Selects token, proxy or direct oidc sign-in. Both identity-provider modes require revocable sessions and an enabled fleet. |
| `MUNARIUM_CONSOLE_OIDC_ISSUER` | URL | unset | no | yes | Expected issuer for proxy or direct OIDC sign-in. |
| `MUNARIUM_CONSOLE_OIDC_AUDIENCE` | text | unset | no | yes | OIDC client ID and expected ID token audience for proxy or direct sign-in. |
| `MUNARIUM_CONSOLE_OIDC_JWKS_URL` | URL | OIDC discovery | no | yes | Overrides key discovery for the configured issuer. |
| `MUNARIUM_CONSOLE_OIDC_CLIENT_SECRET_REF` | credential reference | unset | yes | yes | Optional environment variable name or file reference for a confidential client in oidc mode. |
| `MUNARIUM_CONSOLE_PROXY_TOKEN_HEADER` | text | authorization | no | yes | Request header that carries the sign-in proxy ID token. |
| `MUNARIUM_CONSOLE_PROXY_SIGN_OUT_URL` | URL | unset | no | yes | Identity-provider endpoint used to end the proxy sign-in session. |
| `MUNARIUM_CONSOLE_IDENTITY_MAP_FILE` | file path | unset | no | yes | Mapping from verified OIDC identities to console roles and tenants. |
| `MUNARIUM_CONSOLE_TOKEN_SIGN_IN` | choice | enabled in token and proxy modes, disabled in oidc mode | no | yes | Controls emergency static bearer and token sign-in access to the console in proxy or oidc mode. |
| `MUNARIUM_CONSOLE_MATRIX_SHARED` | choice | enabled | no | yes | Controls shared Matrix credentials on the console. |

## Matrix connection

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_MATRIX_BASE_URL` | URL | unset | no | yes | Matrix query service address. |
| `MUNARIUM_MATRIX_CONTROL_URL` | URL | uses the base URL | no | yes | Matrix control service address when it differs from the query address. |
| `MUNARIUM_MATRIX_TOKEN` | credential | unset | yes | yes | Bearer credential for Server requests to the Matrix query service. |
| `MUNARIUM_MATRIX_CONSOLE_TOKEN_REF` | credential reference | unset | yes | yes | Reference to the Matrix credential used by the Server console. |

## Limits

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_METADATA_FILTER_MAX_VALUES` | unsigned integer | 16 | no | yes | Maximum entries per metadata filter list. |
| `MUNARIUM_METADATA_FILTER_MAX_VALUE_BYTES` | bytes | 1024 | no | yes | Maximum UTF-8 bytes per metadata filter value. |
| `MUNARIUM_DOWNLOAD_DISK_BYTES` | bytes | 137438953472 | no | yes | Shared temporary disk budget per process. Counts original download ranges and native REST evidence uploads until each staging file closes. |
| `MUNARIUM_REQUEST_MEMORY_BYTES` | bytes | half the container memory limit, minimum 1 GiB | no | yes | Process pool for large requests, replies and spooled direct builds. Builds may use up to half. Defaults to 1 GiB without a container limit. |
| `MUNARIUM_MAX_CONCURRENCY` | unsigned integer | 512 | no | yes | Total in-flight request slots per Server plane. |
| `MUNARIUM_CONTROL_RESERVE` | unsigned integer | 0 | no | yes | Request slots reserved within each plane for designated control operations. |
| `MUNARIUM_HEAVY_CONCURRENCY` | unsigned integer | 0 | no | yes | Maximum in-flight heavy requests within each plane's ordinary slots. |
| `MUNARIUM_BULK_SESSION_DOCUMENTS` | unsigned integer | 1000000 | no | yes | Maximum documents declared at open for a multipart bulk upload. Range 1 to 1,000,000. The one-request manifest limit stays at 100,000. |
| `MUNARIUM_ANSWER_MAX_SOURCES` | unsigned integer | 32 | no | yes | Maximum supplied passages for a checked answer. |
| `MUNARIUM_ANSWER_MAX_SOURCE_BYTES` | bytes | 100000 | no | yes | Maximum combined UTF-8 bytes of supplied passage text. |
| `MUNARIUM_ANSWER_MAX_CITATIONS` | unsigned integer | 4 | no | yes | Maximum citations requested and checked per stateless answer. |
| `MUNARIUM_ANSWER_MAX_BYTES` | bytes | 16000 | no | yes | Maximum UTF-8 bytes of checked answer text. |
| `MUNARIUM_CERTIFIED_MAX_RECORDS` | unsigned integer | 100000 | no | yes | Maximum retained answer candidates and reviews per tenant. Collection authors must also enable certification. |
| `MUNARIUM_CURATION_MAX_RECORDS` | unsigned integer | 1000 | no | yes | Maximum retained feedback and vocabulary proposals combined per tenant and author. |
| `MUNARIUM_CURATION_MAX_TEXT_BYTES` | bytes | 2048 | no | yes | Maximum UTF-8 bytes in one feedback note or proposal reason. |
| `MUNARIUM_CURATION_MAX_RECORD_BYTES` | bytes | 32768 | no | yes | Maximum encoded bytes per submission and per stored record, including provenance. |
| `MUNARIUM_AUDIT_EXPORT_FILE` | file path | unset | no | yes | Versioned destination file for PostgreSQL audit export. Unset disables delivery. |
| `MUNARIUM_INTERACTION_BODY_MAX` | bytes | 32768 | no | yes | Maximum interaction body stored verbatim before Server stores a summary. |
| `MUNARIUM_IDEMPOTENCY_TTL_SECS` | seconds | 86400 | no | yes | Retention period for idempotency records. Zero keeps them indefinitely. |
| `MUNARIUM_REGISTRY_TTL_SECS` | seconds | 15 | no | yes | Refresh interval for shared registries. Zero loads them once. |
| `MUNARIUM_SESSION_IDLE_TTL_SECS` | seconds | 0 | no | yes | Idle expiration for question sessions. Zero disables idle expiration. |
| `MUNARIUM_EVIDENCE_PURGE_INTERVAL_SECS` | seconds | 0 | no | yes | Interval between expired-evidence cleanup runs. Zero disables periodic cleanup. |

## Token budgets

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_MAX_TOKENS_TURN_COMPLETION` | unsigned integer | 2048 | no | yes | Default output limit for a question session's completion. |
| `MUNARIUM_MAX_TOKENS_QUERY_EXPANSION` | unsigned integer | 256 | no | yes | Default output limit for query expansion. |
| `MUNARIUM_MAX_TOKENS_COMPLETE_DEFAULT` | unsigned integer | 1024 | no | yes | Default output limit for a direct provider completion request. |
| `MUNARIUM_MAX_TOKENS_HEALTHAI_PROBE` | unsigned integer | 512 | no | yes | Default output limit for a provider health check completion. |
| `MUNARIUM_MAX_TOKENS_HIERARCHY_CLASSIFIER` | unsigned integer | 32 | no | yes | Default output limit for evidence-hierarchy classification. |
| `MUNARIUM_MAX_TOKENS_HIERARCHY_INTENT` | unsigned integer | 480 | no | yes | Default output limit for evidence-hierarchy semantic intent. |
| `MUNARIUM_MAX_TOKENS_RUNBOOK_ADVISORY` | unsigned integer | 2048 | no | yes | Default output limit for runbook validation advice. |
| `MUNARIUM_MAX_TOKENS_AUTHORING_ASSIST` | unsigned integer | 8192 | no | yes | Default output limit for guided runbook authoring. |

## Fleet

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_INSTANCE_ID` | text | host name or generated ID | no | yes | Instance identifier recorded in logs and interaction records. |
| `MUNARIUM_REPLICA_COUNT` | unsigned integer | 1 | no | yes | Declared number of replicas sharing a database. |
| `MUNARIUM_DEPLOYMENT_PLANE` | text | rest | no | yes | Plane label for node snapshots and fleet readiness. |
| `MUNARIUM_DEPLOYMENT_REVISION` | text | local | no | yes | Revision label for node snapshots and fleet readiness. |
| `MUNARIUM_DEPLOYMENT_ENVIRONMENT_ID` | text | local | no | yes | Environment identifier shared by replicas in the same fleet. |

## Source store

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_SOURCE_STORE` | choice | mem with the memory store, az with PostgreSQL | no | yes | Selects where the Server stores source document bytes. |
| `MUNARIUM_AZURE_STORAGE_ACCOUNT` | text | unset | no | yes | Storage account for Azure Blob sources. |
| `MUNARIUM_AZURE_BLOB_CONTAINER` | text | sources | no | yes | Container for Azure Blob sources. |
| `MUNARIUM_BLOB_AUTH` | choice | managed_identity | no | yes | Selects managed identity or a SAS reference for Azure Blob. |
| `MUNARIUM_BLOB_SAS_REF` | credential reference | unset | reference | yes | Reference to the SAS credential for Azure Blob. |
| `MUNARIUM_AZURE_CLIENT_ID` | text | unset | no | yes | Client identifier for user-assigned Azure managed identity. |
| `MUNARIUM_AZURE_BLOB_ENDPOINT` | URL | unset | no | yes | Optional Azure Blob service endpoint override. |
| `MUNARIUM_S3_BUCKET` | text | unset | no | yes | Bucket for S3-compatible sources. |
| `MUNARIUM_S3_REGION` | text | AWS environment or us-east-1 with a custom endpoint | no | yes | Region used for S3 requests. |
| `MUNARIUM_S3_ENDPOINT` | URL | unset | no | yes | Optional S3-compatible service endpoint. |
| `MUNARIUM_S3_FORCE_PATH_STYLE` | boolean | true with a custom endpoint | no | yes | Uses bucket-in-path addressing for S3 requests. |
| `MUNARIUM_S3_ACCESS_KEY_ID` | credential | unset | yes | yes | Access key identifier for explicit S3 credentials. |
| `MUNARIUM_S3_SECRET_KEY_REF` | credential reference | unset | reference | yes | Reference to the secret part of the S3 credential. |
| `MUNARIUM_GCS_BUCKET` | text | unset | no | yes | Bucket for Google Cloud Storage sources. |
| `MUNARIUM_GCS_CREDENTIALS_REF` | credential reference | unset | reference | yes | Reference to Google Cloud service account credentials. |
| `MUNARIUM_FILE_ROOT` | directory path | unset | no | yes | Local root for the file source store. |

## Document intelligence

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_DOCINTEL` | choice | none | no | yes | Selects the optional document intelligence provider. |
| `MUNARIUM_DOCINTEL_ENDPOINT` | URL | unset | no | yes | Azure Document Intelligence endpoint. |
| `MUNARIUM_DOCINTEL_AUTH` | choice | managed_identity | no | yes | Selects managed identity or a key reference for document intelligence. |
| `MUNARIUM_DOCINTEL_KEY_REF` | credential reference | unset | reference | yes | Reference to the document intelligence credential. |
| `MUNARIUM_DOCINTEL_MODEL` | text | prebuilt-read | no | yes | Azure Document Intelligence model used to read documents. |
| `MUNARIUM_DOCINTEL_MAX_BYTES` | bytes | 104857600 | no | yes | Maximum document size sent to document intelligence. |
| `MUNARIUM_DOCINTEL_TIMEOUT_SECS` | seconds | 180 | no | yes | Time limit for a document intelligence request. |

## PDF extraction

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_PDF_EXTRACTION` | choice | inline | no | yes | Selects inline PDF extraction or a resource-limited child process. |
| `MUNARIUM_PDF_EXTRACTION_MEMORY_MIB` | unsigned integer | 2048 | no | yes | Memory ceiling in MiB for the isolated PDF child process. |
| `MUNARIUM_PDF_EXTRACTION_CPU_SECS` | seconds | 300 | no | yes | CPU time ceiling for the isolated PDF child process. |
| `MUNARIUM_PDF_EXTRACTION_TIMEOUT_SECS` | seconds | 600 | no | yes | Wall-clock time ceiling for isolated PDF extraction. |
| `MUNARIUM_PDF_EXTRACTION_MAX_OUTPUT_MIB` | unsigned integer | 256 | no | yes | Maximum size in MiB of the child process's extraction output. |
| `MUNARIUM_PDF_EXTRACTION_CONCURRENCY` | unsigned integer | 16 | no | yes | Concurrent isolated PDF and workbook extractions. The default is bounded by available CPUs and the memory pool. Existing deployments keep two workers until adoption. |
| `MUNARIUM_PDF_EXTRACTION_QUEUE_SECS` | seconds | 120 | no | yes | Maximum wait for an isolated PDF extraction slot. |
| `MUNARIUM_PDF_EXTRACTION_ESCALATE_OVER_BUDGET` | boolean | false | no | yes | Allows a configured OCR provider to handle PDF extraction over the local budget. |
| `MUNARIUM_PDF_EXTRACTION_DEFERRED` | choice | skip | no | yes | Action when isolated extraction defers a PDF. |

## Indexing and datastore

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_INDEX_RECIPE` | choice | legacy | no | yes | Selects the index recipe and explicit extraction-reuse version. |
| `MUNARIUM_RETRIEVAL_MODE` | choice | postgres | no | yes | Selects PostgreSQL, mirror, shadow or Datastore retrieval. |
| `MUNARIUM_DATASTORE_DIRECT_SPOOL` | choice | off | no | yes | Enables a bounded staging spool for direct Datastore builds. |
| `MUNARIUM_DATASTORE_DIRECT_SPOOL_SOURCES` | unsigned integer | 2 | no | yes | Maximum source preparations in flight in the direct build spool. |
| `MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES` | bytes | 268435456 | no | yes | Bytes reserved per spooled direct attempt before claiming. Must fit in half the process pool. |
| `MUNARIUM_DATASTORE_DIRECT_SPOOL_BYTES` | bytes | 8589934592 | no | yes | Spool bytes per attempt. Checked against available staging space with the seal and outstanding attempts before extraction. |
| `MUNARIUM_DATASTORE_DIRECT_SEAL_BYTES` | bytes | unset | no | yes | Optional staging disk budget for bounded direct sealing, in addition to the preparation spool. |
| `MUNARIUM_DATASTORE_BUILDER` | choice | disabled | no | yes | Enables the durable Datastore build-job worker. |
| `MUNARIUM_DATASTORE_BUILDER_POLL_MS` | milliseconds | 5000 | no | yes | Interval for polling the durable build queue. |
| `MUNARIUM_DATASTORE_JOB_SCHEDULING` | choice | fifo | no | yes | Scheduling policy for Datastore build jobs. |
| `MUNARIUM_DATASTORE_JOB_EVENTS_PER_TENANT` | unsigned integer | database retention policy | no | yes | Optional per-tenant limit for retained build-job events. |
| `MUNARIUM_DATASTORE_JOB_LEASE_SECS` | seconds | 600 | no | yes | Time before a build job claim requires renewal or can be offered again. |
| `MUNARIUM_DATASTORE_ARTIFACT_STORE` | choice | file for builds (capability detection requires an explicit setting) | no | yes | Backend for sharing sealed Datastore artifacts. |
| `MUNARIUM_DATASTORE_ARTIFACT_ROOT` | directory path | l2 under the local root | no | yes | Root for artifacts written by the file backend. |
| `MUNARIUM_DATASTORE_ARTIFACT_CONTAINER` | text | indexes | no | yes | Cloud container or bucket for Datastore artifacts. |
| `MUNARIUM_DATASTORE_ARTIFACT_PREFIX` | text | v1 | no | yes | Object key prefix within the artifact container or bucket. |
| `MUNARIUM_DATASTORE_LOCAL_ROOT` | directory path | unset | no | yes | Root for locally hydrated Datastore artifacts. |
| `MUNARIUM_DATASTORE_STAGING_ROOT` | directory path | staging under the local root | no | yes | Directory used to assemble an index before sealing. |
| `MUNARIUM_DATASTORE_QUERY_TIMEOUT_MS` | milliseconds | 5000 | no | yes | Deadline for a shadow Datastore query. |
| `MUNARIUM_DATASTORE_PIN_HORIZON` | seconds | derived from session and runbook lifetimes | no | yes | Minimum time a retired index remains available to pinned sessions. |
| `MUNARIUM_DATASTORE_ALLOW_SHORT_PIN_HORIZON` | boolean | false | no | yes | Allows the configured pin horizon to be shorter than the derived requirement. |
| `MUNARIUM_DATASTORE_RETIRED_RETENTION` | seconds | twice the derived pin horizon | no | yes | Retention period for retired artifacts. |
| `MUNARIUM_DATASTORE_RECONCILE_INTERVAL_SECS` | seconds | 60 | no | yes | Interval between checks for interrupted Datastore builds and publication. |
| `MUNARIUM_DATASTORE_L1_HIGH_WATERMARK` | bytes | 8589934592 | no | yes | Disk usage threshold that starts local artifact eviction. |
| `MUNARIUM_DATASTORE_L1_LOW_WATERMARK` | bytes | 6442450944 | no | yes | Disk usage target for local artifact eviction. |
| `MUNARIUM_DATASTORE_SHADOW_SAMPLE_RATE` | unsigned integer | 0 | no | yes | Samples one in this many requests for shadow retrieval. Zero disables sampling. |
| `MUNARIUM_DATASTORE_SHADOW_MAX_CONCURRENT` | unsigned integer | 2 | no | yes | Maximum number of concurrent shadow queries. |
| `MUNARIUM_DATASTORE_L0_OPEN_SHARDS` | unsigned integer | 8 | no | yes | Maximum number of open artifact shards held in memory. |
| `MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS` | milliseconds | 15000 | no | yes | Interval between checks for changed retrieval rollout selections. |
| `MUNARIUM_DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS` | milliseconds | 120000 | no | yes | Time allowed for startup artifact hydration before readiness reports a problem. |
| `MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD` | count or off | 4096 when compiled with approximate vector search | no | yes | Chunk threshold for approximate vector search in direct builds when compiled in. |
| `MUNARIUM_ARTIFACT_DAMAGE_MODE` | choice | off | no | yes | Controls recording and enforcement of damaged artifact status. |
| `MUNARIUM_ARTIFACT_DAMAGE_REPLICAS` | choice | multi | no | yes | Selects how many verifier identities must confirm damaged artifact status. |
| `MUNARIUM_ARTIFACT_DAMAGE_SINGLE_INTERVAL_SECS` | seconds | 300 in single-replica mode | no | yes | Minimum time between two checks by a single artifact verifier. |
| `MUNARIUM_ARTIFACT_VERIFIER_KEY_FILE` | file path | unset | file contents | yes | File containing this replica's artifact verification identity key. |

## Inference and providers

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_INFERENCE` | choice | disabled | no | yes | Allows calls to configured inference endpoints for enrolled collections. |
| `MUNARIUM_STATEMENT_SUPPORT_LIMITS` | text | unset | no | yes | JSON with model_revision, weak and supported minima for statement support. No default thresholds. |
| `MUNARIUM_INFERENCE_CONCURRENCY` | unsigned integer | 8 | no | yes | Maximum concurrent outbound inference requests per process. |
| `MUNARIUM_MANAGED_PROVIDER_DIAGNOSTICS` | boolean | false | no | yes | Limits paid provider diagnostics to management callers and applied provider definitions. |
| `MUNARIUM_SECRET_ANTHROPIC` | credential | unset | yes | yes | Default Anthropic provider credential. |
| `MUNARIUM_SECRET_OPENAI` | credential | unset | yes | yes | Default OpenAI provider credential. |
| `MUNARIUM_SECRET_OPENROUTER` | credential | unset | yes | yes | Default OpenRouter provider credential. |

## MCP

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_MCP` | choice | disabled | no | yes | Enables the optional MCP route. |
| `MUNARIUM_MCP_TOOL_SETS` | choice | disabled | no | yes | Enables named MCP tool sets and tenant enablement settings. |
| `MUNARIUM_MCP_TOOL_SETS_FILE` | file path | unset | no | yes | Path to the exclusive MCP tool sets configuration file. |
| `MUNARIUM_COMPUTE_URL` | URL | unset | no | yes | HTTPS origin of the compute worker. Default builds include code-mode. Set all four compute settings together or leave them unset, even when MCP is off. |
| `MUNARIUM_COMPUTE_CA_FILE` | file path | unset | no | yes | CA certificate file for verifying the compute worker in builds with code-mode. |
| `MUNARIUM_COMPUTE_CERT_FILE` | file path | unset | no | yes | Client certificate chain for Server to present to the compute worker in builds with code-mode. |
| `MUNARIUM_COMPUTE_KEY_FILE` | file path | unset | file contents | yes | Private key file for the compute client certificate in builds with code-mode. |
| `MUNARIUM_COMPUTE_LARGE` | choice | disabled | no | yes | Allows Code Mode tables of up to 1,000,000 rows and 256 MiB in builds with code-mode. The compute worker needs COMPUTE_LARGE=enabled as well. |
| `MUNARIUM_MCP_ALLOWED_ORIGINS` | list | unset | no | yes | Browser origins permitted to send MCP requests with an Origin header. |
| `MUNARIUM_MCP_MAX_CONCURRENCY` | unsigned integer | 0 | no | yes | Maximum concurrent MCP requests within the REST request ceiling. |
| `MUNARIUM_MCP_PAID_TOOLS` | choice | disabled | no | yes | Controls whether the MCP endpoint offers new paid generation calls. |
| `MUNARIUM_MCP_EXECUTION` | choice | enabled | no | yes | Selects normal execution or receipt recovery only. |
| `MUNARIUM_MCP_RESULT_MAX_BYTES` | bytes | 262144 | no | yes | Maximum size of a complete MCP response. |
| `MUNARIUM_MCP_INPUT_MAX_BYTES` | bytes | 4194304 | no | yes | Maximum size of an MCP request body. |
| `MUNARIUM_MCP_AUDIT_DEADLINE_MS` | milliseconds | 2000 | no | yes | Deadline for recording durable MCP admission. |
| `MUNARIUM_MCP_CALL_DEADLINE_SECS` | seconds | 300 | no | yes | Deadline for an admitted MCP tool call. |
| `MUNARIUM_MCP_KEY_MAX_VALIDITY_SECS` | seconds | 86400 | no | yes | Maximum lifetime of an MCP operation key. |
| `MUNARIUM_MCP_SET_POLICY` | file path | unset | no | yes | Path to the collection and lineage policy for MCP tool sets. |
| `MUNARIUM_MCP_GENERATION_POLICY` | file path | unset | no | yes | Path to the MCP generation budget policy. |
| `MUNARIUM_MCP_WHOLE_TABLE_READS_TIMEOUT_SECS` | seconds | 15 | no | yes | Time limit of the exact whole-table read totals query on the console. |

## Platform and logging

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_AUTHORITY_PROFILE` | choice | legacy | no | yes | Selects the Server authority profile. |
| `MUNARIUM_PLATFORM_CONFIG_FILE` | file path | unset | no | yes | Path to the settings for the experimental Platform profile. |
| `MUNARIUM_LOG` | text | info | no | yes | Tracing filter for Server logs. |
| `MUNARIUM_LOG_FORMAT` | choice | pretty | no | yes | Use json for structured logs or text (also pretty) for human-readable logs. Images default to json. |
| `MUNARIUM_LOG_REDACT_TENANT` | boolean | false | no | yes | Use a per-process keyed hash for tenant IDs in logs and spans. |
| `MUNARIUM_TRACE_TRUST_INBOUND` | boolean | false | no | yes | Follow an inbound W3C trace parent only behind a trusted ingress. |

## Compatibility and bootstrap

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_MATRIX_ADMIN_URL` | URL | unset | no | yes | Legacy Matrix console address. The former link has been retired. |
| `MUNARIUM_CONSOLE_BOOTSTRAP` | choice | disabled | no | yes | Enables a one-time management sign-in token for a new PostgreSQL-backed installation. |
