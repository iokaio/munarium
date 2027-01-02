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
| `MUNARIUM_DATABASE_DIRECT_URL` | connection string | unset | yes | yes | Connection URI that reaches PostgreSQL itself. Set it if `MUNARIUM_DATABASE_URL` is a transaction pooler such as PgBouncer, or if its role does not own the database. With the same host, port and database in both addresses there is no pooler. Migrations and maintenance commands use it. |
| `MUNARIUM_REPLICA_URL` | connection string | unset | yes | yes | Optional physical standby URI with a read-only role for word search candidates and direct fact reads. Grant the rights in the guide to an existing read role. All reads fall back to the primary if the standby cannot serve them. |
| `MUNARIUM_REPLICA_RECEIVER` | text | unset | no | yes | Schema-qualified function exposing limited WAL receiver state on the standby. |
| `MUNARIUM_REPLICA_MAX_CONNS` | unsigned integer | unset | no | yes | Separate standby pool limit per Server. Defaults to the primary pool limit. |
| `MUNARIUM_RECOVERY_WITNESS` | text | unset | yes | yes | Independent installation UUID and last recovery epoch, separated by a colon. Missing or mismatched values leave continuity unknown. |
| `MUNARIUM_DB_MAX_CONNS` | unsigned integer | 10. Four per processor if MUNARIUM_REPLICA_COUNT is set. Less if the database permits less | no | yes | Primary connections for requests per Server. With a Code Mode worker, set at least four. Sealing uses one in eight rounded up, at least two, from this budget. Claims add one separate client and the reservations of a worker two. |
| `MUNARIUM_CLAIM_PARTS` | unsigned integer | 16 | no | yes | Number of parts that the table of claims is divided into, 1 to 65535. Server reads it once, when it divides the table. Claims from before have one part more. Set it before the first start, or before an upgrade from 1.6. |
| `MUNARIUM_GATE_READS` | choice | full | no | yes | How the checks of an append read the lineage: full reads every claim, keyed reads only the claims of the proposed keys, compare does both and lets full decide. With compare or keyed, Server builds three indexes and checks the stored claims in the background. It reads every claim until that is done. |
| `MUNARIUM_PG_INDEX_BUILD_METRICS` | boolean | false | no | yes | Enables PostgreSQL index-build phase metrics. |

## Listeners

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_HTTP_ADDR` | address | 0.0.0.0:8080 | no | yes | Bind address for REST and the console. |
| `MUNARIUM_GRPC_ADDR` | address | 0.0.0.0:50051 | no | yes | Bind address for direct gRPC. The value disabled turns off the listener. |
| `MUNARIUM_OPS_ADDR` | address | 0.0.0.0:9090 | no | yes | Plain HTTP bind address for the operations listener. |
| `MUNARIUM_SHUTDOWN_DELAY_SECS` | seconds | 0 | no | yes | Time after a stop signal during which Server reports /readyz 503 and still accepts requests. Set it where a load balancer needs time to stop sending, as on Kubernetes. The grace period starts after it. |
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
| `MUNARIUM_TOKEN_TTL_SECS` | seconds | 3600 | no | yes | Default lifetime of a newly issued capability token, 1 to 86,400. Server 1.7 logs a warning and uses the nearest permitted value for any other number. Server 1.8 refuses it at startup. |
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
| `MUNARIUM_DOWNLOAD_DISK_BYTES` | bytes | 137438953472 | no | yes | Shared temporary disk budget per process. Counts original download ranges, large documents, native REST evidence uploads and Code Mode tables from PostgreSQL until each staging file closes. |
| `MUNARIUM_DOCUMENT_BYTES` | bytes | 1073741824 | no | yes | Largest document that PUT /v1/sources and the gRPC stream PutSource accept with the file store or an object store. Range 268435456 to 5368709120. The PostgreSQL store takes at most 268435456. |
| `MUNARIUM_REQUEST_MEMORY_BYTES` | bytes | half the container memory limit, minimum 1 GiB or the whole limit if that is smaller | no | yes | Process pool for large requests, replies and spooled direct builds. Builds may use up to half. Defaults to 1 GiB without a container limit. |
| `MUNARIUM_AUDIT_MEMORY_BYTES` | bytes | one eighth of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 128 MiB | no | yes | Memory per process for audit records from the start of their requests until they are written. A request without room for its record is refused before it starts. |
| `MUNARIUM_EMBEDDING_CACHE_BYTES` | bytes | one eighth of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 64 MiB | no | yes | Memory per process for embedding responses that may be asked for again. The response unused for longest leaves first. Zero keeps none. |
| `MUNARIUM_EVIDENCE_CACHE_BYTES` | bytes | one quarter of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 288 MiB | no | yes | Memory per process for verified evidence tables, so that further pages need no new read. The table unused for longest leaves first. Zero keeps none. |
| `MUNARIUM_VALIDATION_CACHE_BYTES` | bytes | one sixty-fourth of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 8 MiB | no | yes | Memory per process for the results of shape validation. The result unused for longest leaves first. Zero keeps none. |
| `MUNARIUM_REQUEST_IDLE_SECS` | seconds | 60 | no | yes | Time Server waits for the next part of a REST, gRPC, MCP or console request body. A body that stops for longer is refused. One that keeps arriving may take as long as it needs. Minimum 1. |
| `MUNARIUM_MAX_CONCURRENCY` | unsigned integer | 128 per processor within the audit memory, minimum 512 | no | yes | Total in-flight request slots per Server plane. |
| `MUNARIUM_CONTROL_RESERVE` | unsigned integer | 0 | no | yes | Request slots reserved within each plane for designated control operations. |
| `MUNARIUM_HEAVY_CONCURRENCY` | unsigned integer | three quarters of MUNARIUM_MAX_CONCURRENCY if no setting for request slots is set, otherwise 0 | no | yes | Maximum in-flight heavy requests within each plane's ordinary slots. Zero turns the bound off. |
| `MUNARIUM_BULK_SESSION_DOCUMENTS` | unsigned integer | 1000000 | no | yes | Maximum documents declared at open for a multipart bulk upload. Range 1 to 1,000,000. The one-request manifest limit stays at 100,000. |
| `MUNARIUM_ANSWER_MAX_SOURCES` | unsigned integer | 32 | no | yes | Maximum supplied passages for a checked answer. |
| `MUNARIUM_ANSWER_MAX_SOURCE_BYTES` | bytes | 100000 | no | yes | Maximum combined UTF-8 bytes of supplied passage text. |
| `MUNARIUM_ANSWER_MAX_CITATIONS` | unsigned integer | 4 | no | yes | Maximum citations requested and checked per stateless answer. |
| `MUNARIUM_ANSWER_MAX_BYTES` | bytes | 16000 | no | yes | Maximum UTF-8 bytes of checked answer text. |
| `MUNARIUM_CERTIFIED_MAX_RECORDS` | unsigned integer | 100000 | no | yes | Maximum retained answer candidates and reviews per tenant. Collection authors must also enable certification. |
| `MUNARIUM_EVALUATION_MAX_QUESTIONS` | unsigned integer | 512 | no | yes | Maximum questions in one evaluation that the console stores. The file must also fit into one console request. |
| `MUNARIUM_EVALUATION_PARALLEL` | unsigned integer | one per 8 database connections, minimum 1 | no | yes | Questions of console evaluations that one Server asks at the same time, over all runs. Zero leaves the work to other Servers. |
| `MUNARIUM_CURATION_MAX_RECORDS` | unsigned integer | 1000 | no | yes | Maximum retained feedback and vocabulary proposals combined per tenant and author. |
| `MUNARIUM_CURATION_MAX_TEXT_BYTES` | bytes | 2048 | no | yes | Maximum UTF-8 bytes in one feedback note or proposal reason. |
| `MUNARIUM_CURATION_MAX_RECORD_BYTES` | bytes | 32768 | no | yes | Maximum encoded bytes per submission and per stored record, including provenance. |
| `MUNARIUM_AUDIT_EXPORT_FILE` | file path | unset | no | yes | Versioned destination file for PostgreSQL audit export. Unset disables delivery. |
| `MUNARIUM_REPORT_AUDIT_BYTES` | bytes | 8388608 | no | yes | Target JSON byte limit per audit page with bodies. A single larger row is sent whole. Follow next_cursor even on short pages. |
| `MUNARIUM_INTERACTION_ARCHIVE` | text | unset | no | yes | Separate Azure container, S3 bucket or GCS bucket for verified PostgreSQL audit exports before range expiry. Unset disables the worker. |
| `MUNARIUM_INTERACTION_RETENTION_DAYS` | unsigned integer | unset | no | yes | Keep audit history indefinitely when unset. A positive number expires whole PostgreSQL ranges after this many days unless held or unfinished. |
| `MUNARIUM_INTERACTION_BODY_STORE` | text | unset | no | yes | Dedicated container or bucket for audit bodies. Provision and enable it by range with audit-bodies. |
| `MUNARIUM_INTERACTION_BODY_UPLOADS` | unsigned integer | unset | no | yes | Concurrent audit uploads. By default, fit their buffers into one quarter of audit memory. |
| `MUNARIUM_INTERACTION_BODY_COLLECT_MS` | milliseconds | 0 | no | yes | Optional delay before grouping ready audit completions for object storage. |
| `MUNARIUM_INTERACTION_BODY_TIMEOUT_MS` | milliseconds | 5000 | no | yes | Deadline for an audit object operation or a whole page of body reads. Must be shorter than the recovery window. |
| `MUNARIUM_INTERACTION_BODY_MAX` | bytes | 32768 | no | yes | Maximum interaction body stored verbatim before Server stores a summary. |
| `MUNARIUM_IDEMPOTENCY_TTL_SECS` | seconds | 86400 | no | yes | Retention period for idempotency records. Zero keeps them indefinitely. |
| `MUNARIUM_IDENTITY_RETENTION_DAYS` | unsigned integer | unset | no | yes | Days that Server keeps expired access tokens, receipts of application operations and the application audit history. Unset keeps them indefinitely. |
| `MUNARIUM_REGISTRY_TTL_SECS` | seconds | 15 | no | yes | Refresh interval for shared registries. Zero loads them once. |
| `MUNARIUM_SESSION_IDLE_TTL_SECS` | seconds | 0 | no | yes | Idle expiration for question sessions. Zero disables idle expiration. |
| `MUNARIUM_SESSION_RETENTION_DAYS` | unsigned integer | unset | no | yes | Days that Server keeps the turns of a session after its last turn. It also expires sessions that are idle for this time. Turns are removed in whole ranges, when no session in the range is open, newer or on hold. Unset keeps them indefinitely. |
| `MUNARIUM_SESSION_TURN_RANGE` | choice | month | no | yes | Time that one range of the table of session turns covers: day, week or month. A change applies to ranges made later. Each range makes reads of many sessions a little slower, so choose a shorter time only if a month of turns is too large. |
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
| `MUNARIUM_RECOVERY_WINDOW_DAYS` | unsigned integer | unset | no | yes | Days that an object stays in object storage after the last row stopped naming it, 1 to 65,535. At least the age of the oldest backup that you may restore. Unset, Server keeps such objects. An erasure does not wait. |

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
| `MUNARIUM_INDEX_CHANGED_ROWS_FROM` | count or off | 500000 | no | yes | Passages of an index from which a new version stores only its changed documents in PostgreSQL and reads the others from an older version. Off stores every version completely. |
| `MUNARIUM_INDEX_PASSAGES_IN_PARTS_FROM` | count or off | off | no | yes | Passages of an index from which a queued build keeps them only in the parts of the index and not in PostgreSQL. Needs Datastore mode on every Server, an object store for the parts and MUNARIUM_RECOVERY_WINDOW_DAYS. Off keeps the passages of every version in PostgreSQL. |
| `MUNARIUM_INDEX_RECIPE` | choice | legacy | no | yes | Selects the index recipe and explicit extraction-reuse version. |
| `MUNARIUM_RETRIEVAL_MODE` | choice | postgres | no | yes | Selects PostgreSQL, mirror, shadow or Datastore retrieval. |
| `MUNARIUM_SERVER_ROLE` | choice | combined | no | yes | What this process does: combined answers requests and opens the search indexes, serving leaves the indexes to search Servers, and search only holds them. |
| `MUNARIUM_SERVER_ZONE` | text | unset | no | yes | Failure domain of this Server, such as a zone or a data center. The scale report warns if all search Servers name the same one. |
| `MUNARIUM_SEARCH_SERVERS` | list | unset | no | yes | HTTPS origin of each search Server for the role serving. |
| `MUNARIUM_SEARCH_GROUPS` | list | unset | no | yes | Named list that divides the parts of every index over groups of search Servers. They take the place of MUNARIUM_SEARCH_SERVERS, which answers until every part is open if it is set too. The same text on serving and search Servers. See the guide to search Servers. |
| `MUNARIUM_SEARCH_GROUPS_BEFORE` | list | unset | no | yes | Groups that answer until those of MUNARIUM_SEARCH_GROUPS have every part open. Set it on serving and search Servers while the groups change. |
| `MUNARIUM_SEARCH_GROUP` | text | unset | no | yes | Group of this search Server in MUNARIUM_SEARCH_GROUPS. |
| `MUNARIUM_SEARCH_FIGURES_BYTES` | bytes | 67108864 | no | yes | Memory in which a serving Server keeps figures about the words of earlier questions, if the parts of an index are in several groups. A question with known words needs one round of calls less. |
| `MUNARIUM_SEARCH_ADDR` | address | 0.0.0.0:50053 | no | yes | Address on which the role search accepts searches. |
| `MUNARIUM_SEARCH_CLIENT_NAME` | text | unset | no | yes | Name in the certificate of the Servers that may ask a search Server. |
| `MUNARIUM_SEARCH_CA_FILE` | file path | unset | no | yes | CA certificate file for connections between serving and search Servers. |
| `MUNARIUM_SEARCH_CERT_FILE` | file path | unset | no | yes | Certificate chain of this Server for connections between serving and search Servers. |
| `MUNARIUM_SEARCH_KEY_FILE` | file path | unset | no | yes | Private key file for the certificate in MUNARIUM_SEARCH_CERT_FILE. |
| `MUNARIUM_DATASTORE_DIRECT_SPOOL` | choice | off | no | yes | Enables a bounded staging spool for direct Datastore builds. |
| `MUNARIUM_DATASTORE_DIRECT_SPOOL_SOURCES` | unsigned integer | one per processor within the preparation bytes at 128 MiB each, minimum 2 where they fit. 2 if MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES is set | no | yes | Maximum source preparations in flight in the direct build spool. |
| `MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES` | bytes | one quarter of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 256 MiB within half of it, maximum 1 GiB | no | yes | Bytes reserved per spooled direct attempt before claiming. Must fit in half the process pool. |
| `MUNARIUM_DATASTORE_DIRECT_SPOOL_BYTES` | bytes | one quarter of the staging disk that is free when the attempt starts, minimum 8 GiB where that fits, otherwise half of the free space | no | yes | Spool bytes per attempt. Checked against available staging space with the seal and outstanding attempts before extraction. |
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
| `MUNARIUM_DATASTORE_RETIRED_RETENTION` | seconds | twice the derived pin horizon | no | yes | How long an index version that is not in use stays searchable. Afterwards its files are given up, if MUNARIUM_RECOVERY_WINDOW_DAYS is set. |
| `MUNARIUM_DATASTORE_REMOVALS` | unsigned integer | one per processor | no | yes | Unused index artifacts whose files one Server removes at the same time. |
| `MUNARIUM_DATASTORE_RECONCILE_INTERVAL_SECS` | seconds | 60 | no | yes | Interval between checks for interrupted Datastore builds and publication. |
| `MUNARIUM_DATASTORE_L1_HIGH_WATERMARK` | bytes | 8589934592 | no | yes | Disk usage threshold that starts local artifact eviction. |
| `MUNARIUM_DATASTORE_L1_LOW_WATERMARK` | bytes | 6442450944 | no | yes | Disk usage target for local artifact eviction. |
| `MUNARIUM_DATASTORE_SHADOW_SAMPLE_RATE` | unsigned integer | 0 | no | yes | Samples one in this many requests for shadow retrieval. Zero disables sampling. |
| `MUNARIUM_DATASTORE_SHADOW_MAX_CONCURRENT` | unsigned integer | 2 | no | yes | Maximum number of concurrent shadow queries. |
| `MUNARIUM_DATASTORE_L0_OPEN_SHARDS` | unsigned integer | 1000 | no | yes | Maximum number of open Datastore indexes. MUNARIUM_DATASTORE_L0_BYTES usually closes one before. |
| `MUNARIUM_DATASTORE_L0_BYTES` | bytes | one quarter of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 256 MiB | no | yes | Memory per process for open Datastore indexes. The index used longest ago is closed first. The last one used stays open, also if it is larger. |
| `MUNARIUM_DATASTORE_ROLLOUT_REFRESH_MS` | milliseconds | 15000 | no | yes | Interval between checks for changed retrieval rollout selections. |
| `MUNARIUM_DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS` | milliseconds | 120000 | no | yes | Time allowed for startup artifact hydration before readiness reports a problem. |
| `MUNARIUM_DATASTORE_VECTOR_APPROX_THRESHOLD` | count or off | 500000 when compiled with approximate vector search | no | yes | Passages of a version from which a new build gets an approximate vector index. Off builds exact vectors always. |
| `MUNARIUM_DATASTORE_VECTOR_SEARCH_LIST` | unsigned integer | 200 | no | yes | Search list that a new approximate vector index records. A longer list finds more and costs processor time. |
| `MUNARIUM_DATASTORE_PART_PASSAGES` | count or off | 500000 | no | yes | Largest number of passages in one part of an index. A new version keeps the parts whose documents did not change. Off gives every version one complete artifact. |
| `MUNARIUM_ARTIFACT_DAMAGE_MODE` | choice | off | no | yes | Controls recording and enforcement of damaged artifact status. |
| `MUNARIUM_ARTIFACT_DAMAGE_REPLICAS` | choice | multi | no | yes | Selects how many verifier identities must confirm damaged artifact status. |
| `MUNARIUM_ARTIFACT_DAMAGE_SINGLE_INTERVAL_SECS` | seconds | 300 in single-replica mode | no | yes | Minimum time between two checks by a single artifact verifier. |
| `MUNARIUM_ARTIFACT_VERIFIER_KEY_FILE` | file path | unset | file contents | yes | File containing this replica's artifact verification identity key. |

## Inference and providers

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_INFERENCE` | choice | disabled | no | yes | Allows calls to configured inference endpoints for enrolled collections. |
| `MUNARIUM_STATEMENT_SUPPORT_LIMITS` | text | unset | no | yes | JSON with model_revision, weak and supported minima for statement support. No default thresholds. Warning: With the local reranker, 9 of 20 unsupported statements were called supported. Do not use the result to release an answer or to skip a review. |
| `MUNARIUM_INFERENCE_CONCURRENCY` | unsigned integer | 8 | no | yes | Maximum concurrent outbound inference requests per process. |
| `MUNARIUM_MANAGED_PROVIDER_DIAGNOSTICS` | boolean | false | no | yes | Limits paid provider diagnostics to management callers and applied provider definitions. |
| `MUNARIUM_SECRET_ANTHROPIC` | credential | unset | yes | yes | Default Anthropic provider credential. |
| `MUNARIUM_SECRET_OPENAI` | credential | unset | yes | yes | Default OpenAI provider credential. |
| `MUNARIUM_SECRET_OPENROUTER` | credential | unset | yes | yes | Default OpenRouter provider credential. |
| `MUNARIUM_VOCABULARY_CHANGE_PERCENT` | percentage | 1 | no | yes | Automatic vocabulary generation starts again once the number of documents in a collection has changed by this share since the last generation, or if a sampled document has changed. 0 starts it after every change. |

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
| `MUNARIUM_COMPUTE_LARGE` | choice | disabled | no | yes | Allows Code Mode tables of up to 1,000,000 rows and 256 MiB in builds with code-mode. The worker needs COMPUTE_LARGE=enabled, at least 1600 MiB of memory and 1.25 CPUs at the default connection budget. |
| `MUNARIUM_COMPUTE_QUEUE` | text | default | no | yes | Worker queue name within this deployment environment. |
| `MUNARIUM_COMPUTE_POLICY_REVISION` | unsigned integer | 1 | no | yes | Revision of the shared Code Mode queue policy. Raise it to change queue limits or the wait during a rolling update. |
| `MUNARIUM_COMPUTE_QUEUE_LENGTH` | unsigned integer | 0 | no | yes | Maximum waiting and claimed runs. Zero uses a quarter of MCP request capacity per live Server, at least one per Server. |
| `MUNARIUM_COMPUTE_QUEUE_TENANT` | unsigned integer | 0 | no | yes | Maximum waiting and claimed runs per tenant. Zero uses a quarter of the queue, at least one. |
| `MUNARIUM_COMPUTE_TOKEN_RUNS` | unsigned integer | 0 | no | yes | Maximum simultaneous runs per tenant and token, including cleanup. Zero uses a quarter of the tenant share, at least one. |
| `MUNARIUM_COMPUTE_WAIT_MS` | milliseconds | 30000 | no | yes | Maximum queue wait before an overloaded response. |
| `MUNARIUM_COMPUTE_CONNECTIONS` | unsigned integer | 16 | no | yes | Connection budget per worker including rotations. Match COMPUTE_CONNECTIONS on the worker. |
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

## Originals command

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_MOVE_STORE` | choice | unset | no | yes | Destination for originals. Choose s3, az or gcs. Live moves also allow file or pg. |
| `MUNARIUM_MOVE_BUCKET` | text | unset | no | yes | Destination bucket or Azure container. |
| `MUNARIUM_MOVE_ENDPOINT` | URL | unset | no | yes | Destination S3 or Azure service endpoint. |
| `MUNARIUM_MOVE_REGION` | text | unset | no | yes | Destination S3 region. |
| `MUNARIUM_MOVE_ACCESS_KEY_ID` | credential | unset | yes | yes | Destination S3 access key identifier. |
| `MUNARIUM_MOVE_SECRET_KEY_REF` | credential reference | unset | reference | yes | Reference to the destination S3 secret. |
| `MUNARIUM_MOVE_ACCOUNT` | text | unset | no | yes | Destination Azure storage account. |
| `MUNARIUM_MOVE_SAS_REF` | credential reference | unset | reference | yes | Reference to the destination Azure SAS credential. |
| `MUNARIUM_MOVE_CLIENT_ID` | text | unset | no | yes | Destination Azure managed identity client ID. |
| `MUNARIUM_MOVE_CREDENTIALS_REF` | credential reference | unset | reference | yes | Reference to the destination Google Cloud service account credentials. |

## Compatibility and bootstrap

| Setting | Type | Default | Secret | Restart | Description |
|---|---|---|---|---|---|
| `MUNARIUM_MATRIX_ADMIN_URL` | URL | unset | no | yes | Legacy Matrix console address. The former link has been retired. |
| `MUNARIUM_CONSOLE_BOOTSTRAP` | choice | disabled | no | yes | Enables a one-time management sign-in token for a new PostgreSQL-backed installation. |

## Limits

`GET /v1/limits` and the **Limits** page of the console show the values in use. The [REST guide](../api/rest.md#server-limits) explains them. **Outside the range** says what happens to another value. A limit marked `until 1.8` still answers in this release, and [Server 1.8 refuses it](../api/rest.md#requests-that-server-18-refuses).

| Limit | Unit | Minimum | Default | Maximum | Outside the range | Set by | Description |
|---|---|---|---|---|---|---|---|
| `download.disk_bytes` | bytes | 1 | 137438953472 | none | refused | deployment operator | Temporary files for original downloads, large documents, native REST evidence uploads and Code Mode staging |
| `quota.ingested_bytes_per_day` | bytes | 0 | none | 9223372036854775807 | refused | tenant administrator | Content ingested during the current UTC day |
| `quota.stored_bytes` | bytes | 0 | none | 9223372036854775807 | refused | tenant administrator | Current source and evidence content |
| `quota.requests_per_minute` | requests | 0 | none | 9223372036854775807 | refused | tenant administrator | Requests granted across all replicas in the current UTC minute |
| `request.memory_bytes` | bytes | 1 | 1073741824 | none | refused | deployment operator | Process-wide large request and response buffer pool |
| `request.small_bytes` | bytes | 0 | 65536 | 65536 | refused | fixed in Server | Public sign-in form and public RPC byte ceiling |
| `upload.bytes` | bytes | 0 | 268435456 | 268435456 | refused | fixed in Server | Upload request including multipart framing |
| `document.bytes` | bytes | 268435456 | 1073741824 | 5368709120 | refused | deployment operator | One document sent to PUT /v1/sources or the gRPC stream PutSource. The PostgreSQL store takes at most the minimum |
| `audit.memory_bytes` | bytes | 16777216 | 134217728 | none | refused | deployment operator | Audit records of requests in progress and waiting to be written, per process. By default one eighth of request memory |
| `request.working_bytes` | bytes | 0 | 2097152 | 2097152 | refused | fixed in Server | Per-request working allowance outside the shared memory pool |
| `request.idle_seconds` | seconds | 1 | 60 | none | refused | deployment operator | Time waiting for the next nonempty part of a REST, gRPC, MCP or console request body |
| `request.bytes` | bytes | 0 | 8388608 | 8388608 | refused | fixed in Server | Ordinary JSON request body |
| `upload.batch_files` | files | 1 | 5000 | 5000 | refused | fixed in Server | Files per batch or bulk chunk |
| `upload.bulk_documents` | documents | 1 | 100000 | 100000 | refused | fixed in Server | Entries in one bulk manifest |
| `upload.bulk_session_documents` | documents | 1 | 1000000 | 1000000 | refused | deployment operator | Documents declared for a multipart bulk upload session |
| `pdf.memory_bytes` | bytes | 16777216 | 2147483648 | none | refused | deployment operator | Isolated PDF worker address space |
| `pdf.cpu_seconds` | seconds | 1 | 300 | none | refused | deployment operator | Isolated PDF worker CPU time |
| `pdf.wall_ms` | milliseconds | 10 | 600000 | none | refused | deployment operator | Isolated PDF worker elapsed time |
| `pdf.output_bytes` | bytes | 1 | 268435456 | none | refused | deployment operator | Isolated worker output |
| `pdf.workers` | requests | 1 | 16 | 64 | refused | deployment operator | Isolated extractions in parallel |
| `ocr.pages` | pages | 1 | 1000 | 1000 | capped | deployment operator | Pages per document in the OCR library only. Server does not run local OCR. |
| `workbook.cells` | cells | 0 | 10000000 | 10000000 | refused | fixed in Server | Combined worksheet used area and nonempty cells |
| `workbook.text_bytes` | bytes | 0 | 67108864 | 67108864 | refused | fixed in Server | Flattened table text including separators |
| `workbook.xls_bytes` | bytes | 0 | 134217728 | 134217728 | refused | fixed in Server | Legacy XLS file |
| `workbook.archive_bytes` | bytes | 0 | 1073741824 | 1073741824 | refused | fixed in Server | Unpacked workbook archive |
| `docx.xml_bytes` | bytes | 0 | 536870912 | 536870912 | refused | fixed in Server | Unpacked Word document XML |
| `extraction.text_bytes` | bytes | 0 | 134217728 | 134217728 | capped | deployment operator | Text per extraction cache entry |
| `extraction.coordinate_bytes` | bytes | 0 | 16777216 | 16777216 | capped | deployment operator | Coordinates per extraction cache entry |
| `document_intelligence.bytes` | bytes | 0 | 104857600 | none | refused | deployment operator | Document sent for paid extraction |
| `build.preparation_bytes` | bytes | 4096 | 268435456 | 1073741824 | refused | deployment operator | Direct preparation bytes per attempt. Builds share half the process memory pool and wait before claiming when full |
| `build.parallel_sources` | documents | 1 | 2 | 32 | refused | deployment operator | Direct build sources prepared at once |
| `build.spool_bytes` | bytes | 1 | 8589934592 | none | refused | deployment operator | Direct spool bytes per attempt. Insufficient staging space for spool, seal and running attempts stops the build before extraction |
| `vocabulary.groups` | groups | 0 | 5000 | 5000 | refused | fixed in Server | Groups per collection |
| `vocabulary.phrases` | phrases | 2 | 50 | 50 | refused | fixed in Server | Equivalent phrases per group |
| `vocabulary.bytes` | bytes | 0 | 16777216 | 16777216 | refused | fixed in Server | UTF-8 phrase text per collection |
| `vocabulary.additions` | phrases | 0 | 2400 | 2400 | capped | fixed in Server | Phrases added per question in stored order |
| `vocabulary.generated_groups` | groups | 1 | 40 | 200 | refused | tenant administrator | Groups requested for vocabulary generation |
| `vocabulary.sample_documents` | documents | 1 | 12 | 100 | refused | tenant administrator | Documents per generation sample |
| `vocabulary.document_chars` | characters | 256 | 4000 | 20000 | refused | tenant administrator | Characters per sampled document |
| `vocabulary.sample_chars` | characters | 0 | 200000 | 200000 | refused | fixed in Server | Combined character budget per sample |
| `embedding.cache_bytes` | bytes | 0 | 67108864 | none | capped | deployment operator | Embedding responses kept per process. By default one eighth of request memory |
| `evidence.cache_bytes` | bytes | 0 | 301989888 | none | capped | deployment operator | Verified evidence tables kept per process. By default one quarter of request memory |
| `validation.cache_bytes` | bytes | 0 | 8388608 | none | capped | deployment operator | Shape validation results kept per process. By default one sixty-fourth of request memory |
| `datastore.open_index_bytes` | bytes | 0 | 268435456 | none | capped | deployment operator | Open Datastore indexes kept per process. By default one quarter of request memory |
| `question.bytes` | bytes | 0 | 32000 | 32000 | refused | fixed in Server | Question or search text |
| `session.comparison_bytes` | bytes | 0 | 262144 | 262144 | refused | fixed in Server | Model reply for an attributed answer |
| `session.comparison_pairs` | pairs | 0 | 32 | 32 | capped | fixed in Server | Visible proposed conflicts examined per answer |
| `session.comparison_quote_bytes` | bytes | 1 | 2048 | 2048 | capped | fixed in Server | One exact quotation in a proposed conflict |
| `session.context_chars` | characters | 4000 | 16000 | 400000 | refused | runbook author | Retrieved context per session turn |
| `session.top_k` | passages | 1 | 10 | 100 | accepted until 1.8 | runbook author | Final passages per session turn. A runbook above the maximum is refused now, a request starting with Server 1.8. Each search ranks at most 1,000 passages by words and 1,000 by meaning in a collection, so a turn never returns more than 2,000 for each collection of the runbook |
| `session.verification_retries` | attempts | 0 | 1 | 2 | adjusted until 1.8 | runbook author | Corrective completions when a session answer fails verification |
| `search.top_k` | hits | 1 | 10 | 100 | adjusted until 1.8 | caller | Hits per search, which ranks 50 candidates by words and 50 by meaning |
| `session.candidate_n` | candidates | 1 | 50 | 1000 | refused | runbook author | Candidates per collection |
| `session.probe_candidates` | candidates | 1 | 50 | 1000 | refused | runbook author | Probe candidates for collection selection |
| `session.candidate_pool` | candidates | 1 | 100 | 1000 | refused | runbook author | Candidates per selected collection |
| `session.parallel_collections` | collections | 1 | 4 | 16 | refused | runbook author | Collections searched concurrently |
| `session.layer_deadline_ms` | milliseconds | 0 | 10000 | 600000 | refused | runbook author | Longest wait for Matrix in one evidence layer |
| `session.collections` | collections | 1 | none | 64 | refused | runbook author | Upper bound for explicit collection selection |
| `query.collections` | collections | 1 | 64 | 64 | refused | fixed in Server | Collections per query |
| `query.passages` | passages | 1 | 24 | 50 | refused | collection administrator | Passages per query |
| `query.context_chars` | characters | 2000 | 60000 | 200000 | refused | collection administrator | Query model context |
| `query.candidates` | candidates | 1 | 12 | 100 | refused | collection administrator | Candidates per index |
| `query.parallel_indexes` | requests | 1 | 20 | 64 | refused | collection administrator | Concurrent query searches |
| `query.output_tokens` | tokens | 1 | none | 100000 | refused | collection administrator | Cap on an explicit model route output budget |
| `answer.sources` | documents | 1 | 32 | 200 | refused | deployment operator | Supplied sources per answer |
| `answer.source_bytes` | bytes | 1 | 100000 | 1048576 | refused | deployment operator | Combined supplied source text |
| `answer.citations` | citations | 1 | 4 | 50 | refused | deployment operator | Citations in one checked answer |
| `answer.bytes` | bytes | 1 | 16000 | 64000 | refused | deployment operator | Checked answer text |
| `tokens.turn_completion` | tokens | 256 | 2048 | 16384 | refused | tenant administrator | Session completion |
| `tokens.query_expansion` | tokens | 32 | 256 | 512 | refused | tenant administrator | Query expansion |
| `tokens.complete_default` | tokens | 1 | 1024 | 65536 | refused | tenant administrator | Direct completion |
| `tokens.complete_request` | tokens | 1 | 1024 | none | adjusted until 1.8 | caller | Output tokens requested for one direct completion |
| `tokens.healthai_probe` | tokens | 1 | 512 | 65536 | refused | tenant administrator | Provider health check |
| `tokens.hierarchy_classifier` | tokens | 1 | 32 | 65536 | refused | tenant administrator | Hierarchy classification |
| `tokens.hierarchy_intent` | tokens | 1 | 480 | 65536 | refused | tenant administrator | Hierarchy intent |
| `tokens.runbook_advisory` | tokens | 1 | 2048 | 65536 | refused | tenant administrator | Runbook validation advice |
| `tokens.authoring_assist` | tokens | 1 | 8192 | 65536 | refused | tenant administrator | Authoring assistance |
| `inference.rerank_candidates` | candidates | 2 | 20 | 100 | refused | provider administrator | Reranked candidates |
| `inference.rerank_document_bytes` | bytes | 256 | 8192 | 1048576 | refused | provider administrator | Document size sent for reranking |
| `inference.calls` | requests | 1 | 8 | 1024 | refused | deployment operator | Concurrent inference calls |
| `evidence.request_bytes` | bytes | 0 | 13281964 | 13281964 | refused | fixed in Server | Inline seal JSON including base64 and manifest |
| `evidence.seal_bytes` | bytes | 0 | 8388608 | 8388608 | refused | fixed in Server | Evidence sealed inline |
| `evidence.artifact_bytes` | bytes | 0 | 268435456 | 268435456 | refused | fixed in Server | One sealed artifact |
| `evidence.grant_seconds` | seconds | 0 | 900 | 900 | capped | fixed in Server | Upload grant lifetime |
| `evidence.upload_idle_seconds` | seconds | 1 | 60 | 60 | refused | fixed in Server | Time waiting for the next nonempty native REST upload frame |
| `evidence.upload_seconds` | seconds | 1 | 540 | 540 | refused | fixed in Server | Total receive time for a native REST evidence upload |
| `evidence.accesses` | entries | 1 | 100 | 1000 | adjusted until 1.8 | caller | Evidence access records per page |
| `evidence.rows` | rows | 1 | 100 | 10000 | adjusted until 1.8 | caller | Evidence rows per REST page |
| `token.ttl_seconds` | seconds | 1 | 3600 | 86400 | adjusted until 1.8 | caller | Lifetime of an issued access token |
| `mcp.output_bytes` | bytes | 4096 | 262144 | 16777216 | refused | deployment operator | MCP result envelope |
| `mcp.input_bytes` | bytes | 1024 | 4194304 | 4194304 | refused | deployment operator | MCP request |
| `mcp.collections` | collections | 1 | 64 | 64 | refused | fixed in Server | Collections per MCP ask |
| `mcp.list` | entries | 1 | 25 | 100 | refused | caller | Items per MCP list page |
| `mcp.evidence_rows` | rows | 1 | 100 | 10000 | refused | caller | Evidence rows per MCP page |
| `code_mode.program_bytes` | bytes | 1 | 8192 | 8192 | refused | fixed in Server | Program for one Code Mode run |
| `code_mode.table_rows` | rows | 0 | 100000 | 1000000 | refused | deployment operator | Rows in a Code Mode table. MUNARIUM_COMPUTE_LARGE permits the maximum |
| `code_mode.table_bytes` | bytes | 0 | 33554432 | 268435456 | refused | deployment operator | Size of a Code Mode table. MUNARIUM_COMPUTE_LARGE permits the maximum |
| `code_mode.output_bytes` | bytes | 0 | 32768 | 32768 | refused | fixed in Server | Result of one Code Mode run |
| `code_mode.queue_length` | runs | 0 | 0 | 2147483647 | refused | deployment operator | Waiting and claimed runs per queue. Zero derives the length from live Servers and MCP request capacity |
| `code_mode.queue_tenant` | runs | 0 | 0 | 2147483647 | refused | deployment operator | Waiting and claimed runs per tenant. Zero selects a quarter of the queue, at least one |
| `code_mode.token_runs` | runs | 0 | 0 | 2147483647 | refused | deployment operator | Runs per tenant and token, including execution and cleanup. Zero selects a quarter of the tenant share, at least one |
| `code_mode.wait_ms` | milliseconds | 1 | 30000 | 2147483647 | refused | deployment operator | Longest queue wait before refusing a run |
| `code_mode.connections` | connections | 1 | 16 | 238609292 | refused | deployment operator | Worker connection budget used to bound a membership message including its envelope |
| `mcp.turns` | turns | 1 | 5 | 10 | refused | caller | Turns per MCP session page |
| `report.usage_rows` | rows | 1 | 500 | 500 | refused | caller | Usage groups per page |
| `report.audit_bytes` | bytes | 1 | 8388608 | none | refused | deployment operator | Audit JSON page with bodies, allowing one larger entry |
| `report.rows` | rows | 1 | 100 | 1000 | adjusted until 1.8 | caller | Audit report rows |
| `report.endpoints` | rows | 1 | 20 | 1000 | adjusted until 1.8 | caller | Endpoints report rows |
| `console.audit_rows` | rows | 1 | 100 | 500 | adjusted | caller | Request audit rows on a console page |
| `console.list` | rows | 1 | 50 | 200 | adjusted | caller | Console inventory rows |
| `report.console_rows` | rows | 1 | 50 | 1000 | refused | caller | Console action report rows |
| `report.list` | rows | 1 | 20 | 1000 | refused | caller | Report list rows |
| `requests.ordinary` | requests | 1 | 512 | none | refused | deployment operator | Requests outside the reserved control slots |
| `requests.reserve` | requests | 0 | 0 | none | refused | deployment operator | Reserved control slots per plane |
| `requests.heavy` | requests | 0 | 0 | none | refused | deployment operator | Additional heavy request bound, zero disables this bound |
| `requests.plane` | requests | 1 | 512 | none | refused | deployment operator | Concurrent requests per plane |
| `mcp.requests` | requests | 0 | 0 | 100000 | refused | deployment operator | MCP concurrent requests, by default half of ordinary slots |
| `mcp.whole_table_reads_timeout_secs` | seconds | 1 | 15 | 300 | refused | deployment operator | Time limit for an exact whole-table total |
| `mcp.whole_table_totals` | queries | 0 | 1 | 1 | refused | fixed in Server | Concurrent exact totals queries per Server process |
| `metadata_filter.values` | values | 1 | 16 | none | refused | deployment operator | Entries per path, media type or publication ID filter list |
| `metadata_filter.value_bytes` | bytes | 1 | 1024 | none | refused | deployment operator | UTF-8 bytes per path, media type or publication ID filter value |
| `curation.records` | records | 1 | 1000 | none | refused | deployment operator | Retained feedback and vocabulary proposals per tenant and author |
| `curation.text_bytes` | bytes | 1 | 2048 | 2097152 | refused | deployment operator | Feedback note or proposal reason in UTF-8 |
| `curation.record_bytes` | bytes | 1 | 32768 | 2097152 | refused | deployment operator | Encoded submission or stored record including provenance |
| `certified.answer_bytes` | bytes | 1 | 2097152 | 2097152 | refused | fixed in Server | Stored certified answer with evidence |
| `certified.records` | records | 1 | 100000 | 1000000 | refused | deployment operator | Stored answer candidates and reviews per tenant |
| `review.page` | rows | 1 | 25 | 100 | refused | caller | Review items per page |
| `evaluation.questions` | questions | 1 | 512 | none | refused | deployment operator | Questions in one evaluation that the console stores |
| `evaluation.page` | rows | 1 | 25 | 100 | refused | caller | Evaluations or questions of an evaluation per page |
| `review.reason_bytes` | bytes | 0 | 2048 | 2048 | refused | fixed in Server | Review reason in UTF-8 |
| `database.connections` | connections | 2 | 10 | none | refused | deployment operator | PostgreSQL connections per process |
| `findings.dedup` | entries | 0 | 50000 | 50000 | capped | fixed in Server | Findings read for duplicate detection |
| `ledger.attempts` | attempts | 1 | 3 | 3 | refused | fixed in Server | Attempts after simultaneous writes including the first attempt |
