// SPDX-License-Identifier: Apache-2.0

use super::{Display, Kind, Spec, UNSET};

macro_rules! settings {
    ($($group:literal $( [ $visible:literal ] )? => {
        $($name:ident: $kind:ident, $default:expr, $display:ident, $description:literal $(, console = $console_default:expr)?;)*
    })*) => {
        $(
            $(pub(crate) const $name: Spec = Spec {
                key: stringify!($name),
                name: concat!("MUNARIUM_", stringify!($name)),
                kind: Kind::$kind,
                default: $default,
                console_default: settings!(@console $default $(, $console_default)?),
                display: Display::$display,
                restart_required: true,
                description: $description,
            };)*
        )*
        pub(crate) const GROUPS: &[(&str, &[Spec], bool)] = &[
            $(($group, &[$($name),*], settings!(@visible $($visible)?))),*
        ];
    };
    (@visible $visible:literal) => { $visible };
    (@visible) => { true };
    (@console $default:expr, $console_default:expr) => { $console_default };
    (@console $default:expr) => { $default };
}

settings! {
    "Store" => {
        STORE: Choice, "memory", Value, "Selects the PostgreSQL or in-memory ledger store.";
        DATABASE_URL: ConnectionString, UNSET, Secret, "Connection URI for the PostgreSQL store.";
        DATABASE_DIRECT_URL: ConnectionString, UNSET, Secret, "Connection URI that reaches PostgreSQL itself. Set it if `MUNARIUM_DATABASE_URL` is a transaction pooler such as PgBouncer, or if its role does not own the database. With the same host, port and database in both addresses there is no pooler. Migrations and maintenance commands use it.";
        REPLICA_URL: ConnectionString, UNSET, Secret, "Optional physical standby URI with a read-only role for word search candidates and direct fact reads. Grant the rights in the guide to an existing read role. All reads fall back to the primary if the standby cannot serve them.";
        REPLICA_RECEIVER: Text, UNSET, Value, "Schema-qualified function exposing limited WAL receiver state on the standby.";
        REPLICA_MAX_CONNS: UnsignedInteger, UNSET, Value, "Separate standby pool limit per Server. Defaults to the primary pool limit.";
        RECOVERY_WITNESS: Text, UNSET, Secret, "Independent installation UUID and last recovery epoch, separated by a colon. Missing or mismatched values leave continuity unknown.";
        DB_MAX_CONNS: UnsignedInteger, "10. Four per processor if MUNARIUM_REPLICA_COUNT is set. Less if the database permits less", Value, "Primary connections for requests per Server. With a Code Mode worker, set at least four. Sealing uses one in eight rounded up, at least two, from this budget. Claims add one separate client and the reservations of a worker two.";
        CLAIM_PARTS: UnsignedInteger, "16", Value, "Number of parts that the table of claims is divided into, 1 to 65535. Server reads it once, when it divides the table. Claims from before have one part more. Set it before the first start, or before an upgrade from 1.6.";
        GATE_READS: Choice, "full", Value, "How the checks of an append read the lineage: full reads every claim, keyed reads only the claims of the proposed keys, compare does both and lets full decide. With compare or keyed, Server builds three indexes and checks the stored claims in the background. It reads every claim until that is done.";
        PG_INDEX_BUILD_METRICS: Boolean, "false", Value, "Enables PostgreSQL index-build phase metrics.";
    }
    "Listeners" => {
        HTTP_ADDR: Address, "0.0.0.0:8080", Value, "Bind address for REST and the console.";
        GRPC_ADDR: Address, "0.0.0.0:50051", Value, "Bind address for direct gRPC. The value disabled turns off the listener.";
        OPS_ADDR: Address, "0.0.0.0:9090", Value, "Plain HTTP bind address for the operations listener.", console = "0.0.0.0:9090 (HTTP only)";
        SHUTDOWN_DELAY_SECS: Seconds, "0", Value, "Time after a stop signal during which Server reports /readyz 503 and still accepts requests. Set it where a load balancer needs time to stop sending, as on Kubernetes. The grace period starts after it.";
        SHUTDOWN_GRACE_SECS: Seconds, "20", Value, "Maximum time to drain requests on shutdown.";
    }
    "Transport" => {
        TLS: Choice, "enabled", Value, "Enables TLS or opts in to plaintext REST and gRPC listeners.";
        TLS_CERT_FILE: File, UNSET, File, "Certificate chain for the TLS listeners.";
        TLS_KEY_FILE: File, UNSET, File, "Private key file for the TLS listeners.";
        OUTBOUND_TLS: Choice, "required", Value, "Controls whether outbound HTTP peers may use plaintext.";
        CA_BUNDLE_FILE: File, UNSET, File, "Additional trusted CA certificates for outbound TLS.";
    }
    "Authentication" => {
        AUTH_MODE: Choice, "static", Value, "Selects static credential authentication or disables authentication.";
        REQUIRE_UID: Boolean, "true", Value, "Requires an asserted user ID on authenticated data-plane requests.";
        TOKEN_TTL_SECS: Seconds, "3600", Value, "Default lifetime of a newly issued capability token, 1 to 86,400. Server 1.7 logs a warning and uses the nearest permitted value for any other number. Server 1.8 refuses it at startup.";
        TOKEN_REVOCATION_CHECK: Boolean, "true", Value, "Checks HS256 revocation in PostgreSQL. Ed25519 checks are mandatory.";
        GRANT_POLICY_FILE: File, UNSET, File, "JSON tenant grant rules, issuer bindings and service identities. See the application credential guide.";
        TOKEN_ED25519: Credential, UNSET, Secret, "JSON capability signing and verification keys. See the application credential guide.";
        TOKEN_ED25519_FILE: File, UNSET, File, "File containing the Ed25519 key bundle when the inline setting is absent.";
        STATIC_TOKENS: TokenList, UNSET, Secret, "Comma-separated static credentials in token:tenant:role form.";
        STATIC_TOKEN_FILE: File, UNSET, File, "File containing static credentials when the inline setting is absent.";
        QUOTA_OPERATORS: List, UNSET, Secret, "Comma-separated SHA-256 fingerprints of static management tokens. Select one operator per tenant that uses quotas. Requires PostgreSQL.";
        TOKEN_SECRET: Credential, UNSET, Secret, "Signing key for data-plane capability tokens.";
        TOKEN_SECRET_FILE: File, UNSET, File, "File containing the signing key when the inline setting is absent.";
    }
    "Console" => {
        CONSOLE_SESSIONS: Choice, "legacy", Value, "Selects legacy console authentication or revocable sessions.";
        CONSOLE_SESSION_IDLE_SECS: Seconds, "1800", Value, "Idle expiration for revocable console sessions.";
        CONSOLE_SESSION_MAX_SECS: Seconds, "28800", Value, "Absolute lifetime of a revocable console session.";
        CONSOLE_COOKIE_SECURE: Boolean, "false on plaintext, always secure over TLS", Value, "Marks the console cookie Secure even on a plaintext browser path.", console = "true";
        CONSOLE_PUBLIC_URL: Url, UNSET, Url, "Public browser address of the Server console.";
        CONSOLE_AUTH: Choice, "token", Value, "Selects token, proxy or direct oidc sign-in. Both identity-provider modes require revocable sessions and an enabled fleet.";
        CONSOLE_OIDC_ISSUER: Url, UNSET, Url, "Expected issuer for proxy or direct OIDC sign-in.";
        CONSOLE_OIDC_AUDIENCE: Text, UNSET, Value, "OIDC client ID and expected ID token audience for proxy or direct sign-in.";
        CONSOLE_OIDC_JWKS_URL: Url, "OIDC discovery", Url, "Overrides key discovery for the configured issuer.";
        CONSOLE_OIDC_CLIENT_SECRET_REF: CredentialReference, UNSET, Secret, "Optional environment variable name or file reference for a confidential client in oidc mode.";
        CONSOLE_PROXY_TOKEN_HEADER: Text, "authorization", Value, "Request header that carries the sign-in proxy ID token.";
        CONSOLE_PROXY_SIGN_OUT_URL: Url, UNSET, Url, "Identity-provider endpoint used to end the proxy sign-in session.";
        CONSOLE_IDENTITY_MAP_FILE: File, UNSET, File, "Mapping from verified OIDC identities to console roles and tenants.";
        CONSOLE_TOKEN_SIGN_IN: Choice, "enabled in token and proxy modes, disabled in oidc mode", Value, "Controls emergency static bearer and token sign-in access to the console in proxy or oidc mode.";
        CONSOLE_MATRIX_SHARED: Choice, "enabled", Value, "Controls shared Matrix credentials on the console.";
    }
    "Matrix connection" => {
        MATRIX_BASE_URL: Url, UNSET, Url, "Matrix query service address.";
        MATRIX_CONTROL_URL: Url, "uses the base URL", Url, "Matrix control service address when it differs from the query address.";
        MATRIX_TOKEN: Credential, UNSET, Secret, "Bearer credential for Server requests to the Matrix query service.";
        MATRIX_CONSOLE_TOKEN_REF: CredentialReference, UNSET, Secret, "Reference to the Matrix credential used by the Server console.";
    }
    "Limits" => {
        METADATA_FILTER_MAX_VALUES: UnsignedInteger, munarium_limits::Limit::FilterValues.default_text(), Value, "Maximum entries per metadata filter list.";
        METADATA_FILTER_MAX_VALUE_BYTES: Bytes, munarium_limits::Limit::FilterValueBytes.default_text(), Value, "Maximum UTF-8 bytes per metadata filter value.";
        DOWNLOAD_DISK_BYTES: Bytes, munarium_limits::Limit::DownloadDisk.default_text(), Value, "Shared temporary disk budget per process. Counts original download ranges, large documents, native REST evidence uploads and Code Mode tables from PostgreSQL until each staging file closes.";
        DOCUMENT_BYTES: Bytes, munarium_limits::Limit::DocumentBytes.default_text(), Value, "Largest document that PUT /v1/sources and the gRPC stream PutSource accept with the file store or an object store. Range 268435456 to 5368709120. The PostgreSQL store takes at most 268435456.";
        REQUEST_MEMORY_BYTES: Bytes, "half the container memory limit, minimum 1 GiB or the whole limit if that is smaller", Value, "Process pool for large requests, replies and spooled direct builds. Builds may use up to half. Defaults to 1 GiB without a container limit.";
        AUDIT_MEMORY_BYTES: Bytes, "one eighth of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 128 MiB", Value, "Memory per process for audit records from the start of their requests until they are written. A request without room for its record is refused before it starts.";
        EMBEDDING_CACHE_BYTES: Bytes, "one eighth of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 64 MiB", Value, "Memory per process for embedding responses that may be asked for again. The response unused for longest leaves first. Zero keeps none.";
        EVIDENCE_CACHE_BYTES: Bytes, "one quarter of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 288 MiB", Value, "Memory per process for verified evidence tables, so that further pages need no new read. The table unused for longest leaves first. Zero keeps none.";
        VALIDATION_CACHE_BYTES: Bytes, "one sixty-fourth of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 8 MiB", Value, "Memory per process for the results of shape validation. The result unused for longest leaves first. Zero keeps none.";
        REQUEST_IDLE_SECS: Seconds, munarium_limits::Limit::RequestIdle.default_text(), Value, "Time Server waits for the next part of a REST, gRPC, MCP or console request body. A body that stops for longer is refused. One that keeps arriving may take as long as it needs. Minimum 1.";
        MAX_CONCURRENCY: UnsignedInteger, "128 per processor within the audit memory, minimum 512", Value, "Total in-flight request slots per Server plane.";
        CONTROL_RESERVE: UnsignedInteger, munarium_limits::Limit::ControlReserve.default_text(), Value, "Request slots reserved within each plane for designated control operations.";
        HEAVY_CONCURRENCY: UnsignedInteger, "three quarters of MUNARIUM_MAX_CONCURRENCY if no setting for request slots is set, otherwise 0", Value, "Maximum in-flight heavy requests within each plane's ordinary slots. Zero turns the bound off.";
        BULK_SESSION_DOCUMENTS: UnsignedInteger, munarium_limits::Limit::BulkSessionDocuments.default_text(), Value, "Maximum documents declared at open for a multipart bulk upload. Range 1 to 1,000,000. The one-request manifest limit stays at 100,000.";
        ANSWER_MAX_SOURCES: UnsignedInteger, munarium_limits::Limit::AnswerSources.default_text(), Value, "Maximum supplied passages for a checked answer.";
        ANSWER_MAX_SOURCE_BYTES: Bytes, munarium_limits::Limit::AnswerSourceBytes.default_text(), Value, "Maximum combined UTF-8 bytes of supplied passage text.";
        ANSWER_MAX_CITATIONS: UnsignedInteger, munarium_limits::Limit::AnswerCitations.default_text(), Value, "Maximum citations requested and checked per stateless answer.";
        ANSWER_MAX_BYTES: Bytes, munarium_limits::Limit::AnswerBytes.default_text(), Value, "Maximum UTF-8 bytes of checked answer text.";
        CERTIFIED_MAX_RECORDS: UnsignedInteger, munarium_limits::Limit::CertifiedRecords.default_text(), Value, "Maximum retained answer candidates and reviews per tenant. Collection authors must also enable certification.";
        EVALUATION_MAX_QUESTIONS: UnsignedInteger, munarium_limits::Limit::EvaluationQuestions.default_text(), Value, "Maximum questions in one evaluation that the console stores. The file must also fit into one console request.";
        EVALUATION_PARALLEL: UnsignedInteger, "one per 8 database connections, minimum 1", Value, "Questions of console evaluations that one Server asks at the same time, over all runs. Zero leaves the work to other Servers.";
        CURATION_MAX_RECORDS: UnsignedInteger, munarium_limits::Limit::CurationRecords.default_text(), Value, "Maximum retained feedback and vocabulary proposals combined per tenant and author.";
        CURATION_MAX_TEXT_BYTES: Bytes, munarium_limits::Limit::CurationText.default_text(), Value, "Maximum UTF-8 bytes in one feedback note or proposal reason.";
        CURATION_MAX_RECORD_BYTES: Bytes, munarium_limits::Limit::CurationRecord.default_text(), Value, "Maximum encoded bytes per submission and per stored record, including provenance.";
        AUDIT_EXPORT_FILE: File, UNSET, File, "Versioned destination file for PostgreSQL audit export. Unset disables delivery.";
        REPORT_AUDIT_BYTES: Bytes, munarium_limits::Limit::AuditBytes.default_text(), Value, "Target JSON byte limit per audit page with bodies. A single larger row is sent whole. Follow next_cursor even on short pages.";
        INTERACTION_ARCHIVE: Text, UNSET, Value, "Separate Azure container, S3 bucket or GCS bucket for verified PostgreSQL audit exports before range expiry. Unset disables the worker.";
        INTERACTION_RETENTION_DAYS: UnsignedInteger, UNSET, Value, "Keep audit history indefinitely when unset. A positive number expires whole PostgreSQL ranges after this many days unless held or unfinished.";
        INTERACTION_BODY_STORE: Text, UNSET, Value, "Dedicated container or bucket for audit bodies. Provision and enable it by range with audit-bodies.";
        INTERACTION_BODY_UPLOADS: UnsignedInteger, UNSET, Value, "Concurrent audit uploads. By default, fit their buffers into one quarter of audit memory.";
        INTERACTION_BODY_COLLECT_MS: Milliseconds, "0", Value, "Optional delay before grouping ready audit completions for object storage.";
        INTERACTION_BODY_TIMEOUT_MS: Milliseconds, "5000", Value, "Deadline for an audit object operation or a whole page of body reads. Must be shorter than the recovery window.";
        INTERACTION_BODY_MAX: Bytes, "32768", Value, "Maximum interaction body stored verbatim before Server stores a summary.";
        IDEMPOTENCY_TTL_SECS: Seconds, "86400", Value, "Retention period for idempotency records. Zero keeps them indefinitely.";
        IDENTITY_RETENTION_DAYS: UnsignedInteger, UNSET, Value, "Days that Server keeps expired access tokens, receipts of application operations and the application audit history. Unset keeps them indefinitely.";
        REGISTRY_TTL_SECS: Seconds, "15", Value, "Refresh interval for shared registries. Zero loads them once.";
        SESSION_IDLE_TTL_SECS: Seconds, "0", Value, "Idle expiration for question sessions. Zero disables idle expiration.";
        SESSION_RETENTION_DAYS: UnsignedInteger, UNSET, Value, "Days that Server keeps the turns of a session after its last turn. It also expires sessions that are idle for this time. Turns are removed in whole ranges, when no session in the range is open, newer or on hold. Unset keeps them indefinitely.";
        SESSION_TURN_RANGE: Choice, "month", Value, "Time that one range of the table of session turns covers: day, week or month. A change applies to ranges made later. Each range makes reads of many sessions a little slower, so choose a shorter time only if a month of turns is too large.";
        EVIDENCE_PURGE_INTERVAL_SECS: Seconds, "0", Value, "Interval between expired-evidence cleanup runs. Zero disables periodic cleanup.";
    }
    "Token budgets" => {
        MAX_TOKENS_TURN_COMPLETION: UnsignedInteger, munarium_limits::Limit::TurnTokens.default_text(), Value, "Default output limit for a question session's completion.";
        MAX_TOKENS_QUERY_EXPANSION: UnsignedInteger, munarium_limits::Limit::ExpansionTokens.default_text(), Value, "Default output limit for query expansion.";
        MAX_TOKENS_COMPLETE_DEFAULT: UnsignedInteger, munarium_limits::Limit::CompleteTokens.default_text(), Value, "Default output limit for a direct provider completion request.";
        MAX_TOKENS_HEALTHAI_PROBE: UnsignedInteger, munarium_limits::Limit::HealthTokens.default_text(), Value, "Default output limit for a provider health check completion.";
        MAX_TOKENS_HIERARCHY_CLASSIFIER: UnsignedInteger, munarium_limits::Limit::ClassifierTokens.default_text(), Value, "Default output limit for evidence-hierarchy classification.";
        MAX_TOKENS_HIERARCHY_INTENT: UnsignedInteger, munarium_limits::Limit::IntentTokens.default_text(), Value, "Default output limit for evidence-hierarchy semantic intent.";
        MAX_TOKENS_RUNBOOK_ADVISORY: UnsignedInteger, munarium_limits::Limit::AdvisoryTokens.default_text(), Value, "Default output limit for runbook validation advice.";
        MAX_TOKENS_AUTHORING_ASSIST: UnsignedInteger, munarium_limits::Limit::AuthoringTokens.default_text(), Value, "Default output limit for guided runbook authoring.";
    }
    "Fleet" => {
        INSTANCE_ID: Text, "host name or generated ID", Value, "Instance identifier recorded in logs and interaction records.";
        REPLICA_COUNT: UnsignedInteger, "1", Value, "Declared number of replicas sharing a database.";
        DEPLOYMENT_PLANE: Text, "rest", Value, "Plane label for node snapshots and fleet readiness.";
        DEPLOYMENT_REVISION: Text, "local", Value, "Revision label for node snapshots and fleet readiness.";
        DEPLOYMENT_ENVIRONMENT_ID: Text, "local", Value, "Environment identifier shared by replicas in the same fleet.";
    }
    "Source store" => {
        SOURCE_STORE: Choice, "mem with the memory store, az with PostgreSQL", Value, "Selects where the Server stores source document bytes.", console = "mem on memory; az on PostgreSQL";
        AZURE_STORAGE_ACCOUNT: Text, UNSET, Value, "Storage account for Azure Blob sources.";
        AZURE_BLOB_CONTAINER: Text, "sources", Value, "Container for Azure Blob sources.";
        BLOB_AUTH: Choice, "managed_identity", Value, "Selects managed identity or a SAS reference for Azure Blob.";
        BLOB_SAS_REF: CredentialReference, UNSET, Reference, "Reference to the SAS credential for Azure Blob.";
        AZURE_CLIENT_ID: Text, UNSET, Value, "Client identifier for user-assigned Azure managed identity.";
        AZURE_BLOB_ENDPOINT: Url, UNSET, Url, "Optional Azure Blob service endpoint override.";
        S3_BUCKET: Text, UNSET, Value, "Bucket for S3-compatible sources.";
        S3_REGION: Text, "AWS environment or us-east-1 with a custom endpoint", Value, "Region used for S3 requests.";
        S3_ENDPOINT: Url, UNSET, Url, "Optional S3-compatible service endpoint.";
        S3_FORCE_PATH_STYLE: Boolean, "true with a custom endpoint", Value, "Uses bucket-in-path addressing for S3 requests.";
        S3_ACCESS_KEY_ID: Credential, UNSET, Secret, "Access key identifier for explicit S3 credentials.";
        S3_SECRET_KEY_REF: CredentialReference, UNSET, Reference, "Reference to the secret part of the S3 credential.";
        GCS_BUCKET: Text, UNSET, Value, "Bucket for Google Cloud Storage sources.";
        GCS_CREDENTIALS_REF: CredentialReference, UNSET, Reference, "Reference to Google Cloud service account credentials.";
        FILE_ROOT: Directory, UNSET, Directory, "Local root for the file source store.";
        RECOVERY_WINDOW_DAYS: UnsignedInteger, UNSET, Value, "Days that an object stays in object storage after the last row stopped naming it, 1 to 65,535. At least the age of the oldest backup that you may restore. Unset, Server keeps such objects. An erasure does not wait.";
    }
    "Document intelligence" => {
        DOCINTEL: Choice, "none", Value, "Selects the optional document intelligence provider.";
        DOCINTEL_ENDPOINT: Url, UNSET, Url, "Azure Document Intelligence endpoint.";
        DOCINTEL_AUTH: Choice, "managed_identity", Value, "Selects managed identity or a key reference for document intelligence.";
        DOCINTEL_KEY_REF: CredentialReference, UNSET, Reference, "Reference to the document intelligence credential.";
        DOCINTEL_MODEL: Text, "prebuilt-read", Value, "Azure Document Intelligence model used to read documents.";
        DOCINTEL_MAX_BYTES: Bytes, munarium_limits::Limit::DocIntel.default_text(), Value, "Maximum document size sent to document intelligence.";
        DOCINTEL_TIMEOUT_SECS: Seconds, "180", Value, "Time limit for a document intelligence request.";
    }
    "PDF extraction" => {
        PDF_EXTRACTION: Choice, "inline", Value, "Selects inline PDF extraction or a resource-limited child process.";
        PDF_EXTRACTION_MEMORY_MIB: UnsignedInteger, munarium_limits::Limit::PdfMemory.default_text(), Value, "Memory ceiling in MiB for the isolated PDF child process.";
        PDF_EXTRACTION_CPU_SECS: Seconds, munarium_limits::Limit::PdfCpu.default_text(), Value, "CPU time ceiling for the isolated PDF child process.";
        PDF_EXTRACTION_TIMEOUT_SECS: Seconds, munarium_limits::Limit::PdfWall.default_text(), Value, "Wall-clock time ceiling for isolated PDF extraction.";
        PDF_EXTRACTION_MAX_OUTPUT_MIB: UnsignedInteger, munarium_limits::Limit::PdfOutput.default_text(), Value, "Maximum size in MiB of the child process's extraction output.";
        PDF_EXTRACTION_CONCURRENCY: UnsignedInteger, munarium_limits::Limit::PdfWorkers.default_text(), Value, "Concurrent isolated PDF and workbook extractions. The default is bounded by available CPUs and the memory pool. Existing deployments keep two workers until adoption.";
        PDF_EXTRACTION_QUEUE_SECS: Seconds, "120", Value, "Maximum wait for an isolated PDF extraction slot.";
        PDF_EXTRACTION_ESCALATE_OVER_BUDGET: Boolean, "false", Value, "Allows a configured OCR provider to handle PDF extraction over the local budget.";
        PDF_EXTRACTION_DEFERRED: Choice, "skip", Value, "Action when isolated extraction defers a PDF.";
    }
    "Indexing and datastore" => {
        INDEX_CHANGED_ROWS_FROM: CountOrOff, "500000", Value, "Passages of an index from which a new version stores only its changed documents in PostgreSQL and reads the others from an older version. Off stores every version completely.";
        INDEX_PASSAGES_IN_PARTS_FROM: CountOrOff, "off", Value, "Passages of an index from which a queued build keeps them only in the parts of the index and not in PostgreSQL. Needs Datastore mode on every Server, an object store for the parts and MUNARIUM_RECOVERY_WINDOW_DAYS. Off keeps the passages of every version in PostgreSQL.";
        INDEX_RECIPE: Choice, "legacy", Value, "Selects the index recipe and explicit extraction-reuse version.";
        RETRIEVAL_MODE: Choice, "postgres", Value, "Selects PostgreSQL, mirror, shadow or Datastore retrieval.";
        SERVER_ROLE: Choice, "combined", Value, "What this process does: combined answers requests and opens the search indexes, serving leaves the indexes to search Servers, and search only holds them.";
        SERVER_ZONE: Text, UNSET, Value, "Failure domain of this Server, such as a zone or a data center. The scale report warns if all search Servers name the same one.";
        SEARCH_SERVERS: List, UNSET, Value, "HTTPS origin of each search Server for the role serving.";
        SEARCH_GROUPS: List, UNSET, Value, "Named list that divides the parts of every index over groups of search Servers. They take the place of MUNARIUM_SEARCH_SERVERS, which answers until every part is open if it is set too. The same text on serving and search Servers. See the guide to search Servers.";
        SEARCH_GROUPS_BEFORE: List, UNSET, Value, "Groups that answer until those of MUNARIUM_SEARCH_GROUPS have every part open. Set it on serving and search Servers while the groups change.";
        SEARCH_GROUP: Text, UNSET, Value, "Group of this search Server in MUNARIUM_SEARCH_GROUPS.";
        SEARCH_FIGURES_BYTES: Bytes, "67108864", Value, "Memory in which a serving Server keeps figures about the words of earlier questions, if the parts of an index are in several groups. A question with known words needs one round of calls less.";
        SEARCH_ADDR: Address, "0.0.0.0:50053", Value, "Address on which the role search accepts searches.";
        SEARCH_CLIENT_NAME: Text, UNSET, Value, "Name in the certificate of the Servers that may ask a search Server.";
        SEARCH_CA_FILE: File, UNSET, File, "CA certificate file for connections between serving and search Servers.";
        SEARCH_CERT_FILE: File, UNSET, File, "Certificate chain of this Server for connections between serving and search Servers.";
        SEARCH_KEY_FILE: File, UNSET, File, "Private key file for the certificate in MUNARIUM_SEARCH_CERT_FILE.";
        DATASTORE_DIRECT_SPOOL: Choice, "off", Value, "Enables a bounded staging spool for direct Datastore builds.";
        DATASTORE_DIRECT_SPOOL_SOURCES: UnsignedInteger, "one per processor within the preparation bytes at 128 MiB each, minimum 2 where they fit. 2 if MUNARIUM_DATASTORE_DIRECT_PREPARATION_BYTES is set", Value, "Maximum source preparations in flight in the direct build spool.";
        DATASTORE_DIRECT_PREPARATION_BYTES: Bytes, "one quarter of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 256 MiB within half of it, maximum 1 GiB", Value, "Bytes reserved per spooled direct attempt before claiming. Must fit in half the process pool.";
        DATASTORE_DIRECT_SPOOL_BYTES: Bytes, "one quarter of the staging disk that is free when the attempt starts, minimum 8 GiB where that fits, otherwise half of the free space", Value, "Spool bytes per attempt. Checked against available staging space with the seal and outstanding attempts before extraction.";
        DATASTORE_DIRECT_SEAL_BYTES: Bytes, UNSET, Value, "Optional staging disk budget for bounded direct sealing, in addition to the preparation spool.";
        DATASTORE_BUILDER: Choice, "disabled", Value, "Enables the durable Datastore build-job worker.";
        DATASTORE_BUILDER_POLL_MS: Milliseconds, "5000", Value, "Interval for polling the durable build queue.";
        DATASTORE_JOB_SCHEDULING: Choice, "fifo", Value, "Scheduling policy for Datastore build jobs.";
        DATASTORE_JOB_EVENTS_PER_TENANT: UnsignedInteger, "database retention policy", Value, "Optional per-tenant limit for retained build-job events.";
        DATASTORE_JOB_LEASE_SECS: Seconds, "600", Value, "Time before a build job claim requires renewal or can be offered again.";
        DATASTORE_ARTIFACT_STORE: Choice, "file for builds (capability detection requires an explicit setting)", Value, "Backend for sharing sealed Datastore artifacts.", console = "file";
        DATASTORE_ARTIFACT_ROOT: Directory, "l2 under the local root", Directory, "Root for artifacts written by the file backend.", console = UNSET;
        DATASTORE_ARTIFACT_CONTAINER: Text, "indexes", Value, "Cloud container or bucket for Datastore artifacts.";
        DATASTORE_ARTIFACT_PREFIX: Text, "v1", Value, "Object key prefix within the artifact container or bucket.";
        DATASTORE_LOCAL_ROOT: Directory, UNSET, Directory, "Root for locally hydrated Datastore artifacts.";
        DATASTORE_STAGING_ROOT: Directory, "staging under the local root", Directory, "Directory used to assemble an index before sealing.", console = UNSET;
        DATASTORE_QUERY_TIMEOUT_MS: Milliseconds, "5000", Value, "Deadline for a shadow Datastore query.";
        DATASTORE_PIN_HORIZON: Seconds, "derived from session and runbook lifetimes", Value, "Minimum time a retired index remains available to pinned sessions.", console = UNSET;
        DATASTORE_ALLOW_SHORT_PIN_HORIZON: Boolean, "false", Value, "Allows the configured pin horizon to be shorter than the derived requirement.";
        DATASTORE_RETIRED_RETENTION: Seconds, "twice the derived pin horizon", Value, "How long an index version that is not in use stays searchable. Afterwards its files are given up, if MUNARIUM_RECOVERY_WINDOW_DAYS is set.", console = UNSET;
        DATASTORE_REMOVALS: UnsignedInteger, "one per processor", Value, "Unused index artifacts whose files one Server removes at the same time.";
        DATASTORE_RECONCILE_INTERVAL_SECS: Seconds, "60", Value, "Interval between checks for interrupted Datastore builds and publication.";
        DATASTORE_L1_HIGH_WATERMARK: Bytes, "8589934592", Value, "Disk usage threshold that starts local artifact eviction.";
        DATASTORE_L1_LOW_WATERMARK: Bytes, "6442450944", Value, "Disk usage target for local artifact eviction.";
        DATASTORE_SHADOW_SAMPLE_RATE: UnsignedInteger, "0", Value, "Samples one in this many requests for shadow retrieval. Zero disables sampling.";
        DATASTORE_SHADOW_MAX_CONCURRENT: UnsignedInteger, "2", Value, "Maximum number of concurrent shadow queries.";
        DATASTORE_L0_OPEN_SHARDS: UnsignedInteger, "1000", Value, "Maximum number of open Datastore indexes. MUNARIUM_DATASTORE_L0_BYTES usually closes one before.";
        DATASTORE_L0_BYTES: Bytes, "one quarter of MUNARIUM_REQUEST_MEMORY_BYTES, minimum 256 MiB", Value, "Memory per process for open Datastore indexes. The index used longest ago is closed first. The last one used stays open, also if it is larger.";
        DATASTORE_ROLLOUT_REFRESH_MS: Milliseconds, "15000", Value, "Interval between checks for changed retrieval rollout selections.";
        DATASTORE_STARTUP_HYDRATE_TIMEOUT_MS: Milliseconds, "120000", Value, "Time allowed for startup artifact hydration before readiness reports a problem.";
        DATASTORE_VECTOR_APPROX_THRESHOLD: CountOrOff, "500000 when compiled with approximate vector search", Value, "Passages of a version from which a new build gets an approximate vector index. Off builds exact vectors always.", console = UNSET;
        DATASTORE_VECTOR_SEARCH_LIST: UnsignedInteger, "200", Value, "Search list that a new approximate vector index records. A longer list finds more and costs processor time.", console = UNSET;
        DATASTORE_PART_PASSAGES: CountOrOff, "500000", Value, "Largest number of passages in one part of an index. A new version keeps the parts whose documents did not change. Off gives every version one complete artifact.";
        ARTIFACT_DAMAGE_MODE: Choice, "off", Value, "Controls recording and enforcement of damaged artifact status.", console = UNSET;
        ARTIFACT_DAMAGE_REPLICAS: Choice, "multi", Value, "Selects how many verifier identities must confirm damaged artifact status.", console = UNSET;
        ARTIFACT_DAMAGE_SINGLE_INTERVAL_SECS: Seconds, "300 in single-replica mode", Value, "Minimum time between two checks by a single artifact verifier.", console = UNSET;
        ARTIFACT_VERIFIER_KEY_FILE: File, UNSET, File, "File containing this replica's artifact verification identity key.";
    }
    "Inference and providers" => {
        INFERENCE: Choice, "disabled", Value, "Allows calls to configured inference endpoints for enrolled collections.";
        STATEMENT_SUPPORT_LIMITS: Text, UNSET, Value, "JSON with model_revision, weak and supported minima for statement support. No default thresholds. Warning: With the local reranker, 9 of 20 unsupported statements were called supported. Do not use the result to release an answer or to skip a review.";
        INFERENCE_CONCURRENCY: UnsignedInteger, munarium_limits::Limit::InferenceCalls.default_text(), Value, "Maximum concurrent outbound inference requests per process.";
        MANAGED_PROVIDER_DIAGNOSTICS: Boolean, "false", Value, "Limits paid provider diagnostics to management callers and applied provider definitions.";
        SECRET_ANTHROPIC: Credential, UNSET, Secret, "Default Anthropic provider credential.";
        SECRET_OPENAI: Credential, UNSET, Secret, "Default OpenAI provider credential.";
        SECRET_OPENROUTER: Credential, UNSET, Secret, "Default OpenRouter provider credential.";
        VOCABULARY_CHANGE_PERCENT: Percent, "1", Value, "Automatic vocabulary generation starts again once the number of documents in a collection has changed by this share since the last generation, or if a sampled document has changed. 0 starts it after every change.";
    }
    "MCP" => {
        MCP: Choice, "disabled", Value, "Enables the optional MCP route.";
        MCP_TOOL_SETS: Choice, "disabled", Value, "Enables named MCP tool sets and tenant enablement settings.";
        MCP_TOOL_SETS_FILE: File, UNSET, File, "Path to the exclusive MCP tool sets configuration file.";
        COMPUTE_URL: Url, UNSET, Url, "HTTPS origin of the compute worker. Default builds include code-mode. Set all four compute settings together or leave them unset, even when MCP is off.";
        COMPUTE_CA_FILE: File, UNSET, File, "CA certificate file for verifying the compute worker in builds with code-mode.";
        COMPUTE_CERT_FILE: File, UNSET, File, "Client certificate chain for Server to present to the compute worker in builds with code-mode.";
        COMPUTE_KEY_FILE: File, UNSET, File, "Private key file for the compute client certificate in builds with code-mode.";
        COMPUTE_LARGE: Choice, "disabled", Value, "Allows Code Mode tables of up to 1,000,000 rows and 256 MiB in builds with code-mode. The worker needs COMPUTE_LARGE=enabled, at least 1600 MiB of memory and 1.25 CPUs at the default connection budget.";
        COMPUTE_QUEUE: Text, "default", Value, "Worker queue name within this deployment environment.";
        COMPUTE_POLICY_REVISION: UnsignedInteger, "1", Value, "Revision of the shared Code Mode queue policy. Raise it to change queue limits or the wait during a rolling update.";
        COMPUTE_QUEUE_LENGTH: UnsignedInteger, munarium_limits::Limit::CodeWaiting.default_text(), Value, "Maximum waiting and claimed runs. Zero uses a quarter of MCP request capacity per live Server, at least one per Server.";
        COMPUTE_QUEUE_TENANT: UnsignedInteger, munarium_limits::Limit::CodeTenant.default_text(), Value, "Maximum waiting and claimed runs per tenant. Zero uses a quarter of the queue, at least one.";
        COMPUTE_TOKEN_RUNS: UnsignedInteger, munarium_limits::Limit::CodeToken.default_text(), Value, "Maximum simultaneous runs per tenant and token, including cleanup. Zero uses a quarter of the tenant share, at least one.";
        COMPUTE_WAIT_MS: Milliseconds, munarium_limits::Limit::CodeWaitMs.default_text(), Value, "Maximum queue wait before an overloaded response.";
        COMPUTE_CONNECTIONS: UnsignedInteger, munarium_limits::Limit::CodeConnections.default_text(), Value, "Connection budget per worker including rotations. Match COMPUTE_CONNECTIONS on the worker.";
        MCP_ALLOWED_ORIGINS: List, UNSET, Value, "Browser origins permitted to send MCP requests with an Origin header.";
        MCP_MAX_CONCURRENCY: UnsignedInteger, munarium_limits::Limit::McpRequests.default_text(), Value, "Maximum concurrent MCP requests within the REST request ceiling.";
        MCP_PAID_TOOLS: Choice, "disabled", Value, "Controls whether the MCP endpoint offers new paid generation calls.";
        MCP_EXECUTION: Choice, "enabled", Value, "Selects normal execution or receipt recovery only.";
        MCP_RESULT_MAX_BYTES: Bytes, munarium_limits::Limit::McpOutput.default_text(), Value, "Maximum size of a complete MCP response.";
        MCP_INPUT_MAX_BYTES: Bytes, munarium_limits::Limit::McpInput.default_text(), Value, "Maximum size of an MCP request body.";
        MCP_AUDIT_DEADLINE_MS: Milliseconds, "2000", Value, "Deadline for recording durable MCP admission.";
        MCP_CALL_DEADLINE_SECS: Seconds, "300", Value, "Deadline for an admitted MCP tool call.";
        MCP_KEY_MAX_VALIDITY_SECS: Seconds, "86400", Value, "Maximum lifetime of an MCP operation key.";
        MCP_SET_POLICY: File, UNSET, File, "Path to the collection and lineage policy for MCP tool sets.";
        MCP_GENERATION_POLICY: File, UNSET, File, "Path to the MCP generation budget policy.";
        MCP_WHOLE_TABLE_READS_TIMEOUT_SECS: Seconds, munarium_limits::Limit::WholeTableTimeout.default_text(), Value, "Time limit of the exact whole-table read totals query on the console.";
    }
    "Platform and logging" => {
        AUTHORITY_PROFILE: Choice, "legacy", Value, "Selects the Server authority profile.";
        PLATFORM_CONFIG_FILE: File, UNSET, File, "Path to the settings for the experimental Platform profile.";
        LOG: Text, "info", Value, "Tracing filter for Server logs.";
        LOG_FORMAT: Choice, "pretty", Value, "Use json for structured logs or text (also pretty) for human-readable logs. Images default to json.";
        LOG_REDACT_TENANT: Boolean, "false", Value, "Use a per-process keyed hash for tenant IDs in logs and spans.";
        TRACE_TRUST_INBOUND: Boolean, "false", Value, "Follow an inbound W3C trace parent only behind a trusted ingress.";
    }
    "Originals command" [false] => {
        MOVE_STORE: Choice, UNSET, Value, "Destination for originals. Choose s3, az or gcs. Live moves also allow file or pg.";
        MOVE_BUCKET: Text, UNSET, Value, "Destination bucket or Azure container.";
        MOVE_ENDPOINT: Url, UNSET, Url, "Destination S3 or Azure service endpoint.";
        MOVE_REGION: Text, UNSET, Value, "Destination S3 region.";
        MOVE_ACCESS_KEY_ID: Credential, UNSET, Secret, "Destination S3 access key identifier.";
        MOVE_SECRET_KEY_REF: CredentialReference, UNSET, Reference, "Reference to the destination S3 secret.";
        MOVE_ACCOUNT: Text, UNSET, Value, "Destination Azure storage account.";
        MOVE_SAS_REF: CredentialReference, UNSET, Reference, "Reference to the destination Azure SAS credential.";
        MOVE_CLIENT_ID: Text, UNSET, Value, "Destination Azure managed identity client ID.";
        MOVE_CREDENTIALS_REF: CredentialReference, UNSET, Reference, "Reference to the destination Google Cloud service account credentials.";
    }
    "Compatibility and bootstrap" [false] => {
        MATRIX_ADMIN_URL: Url, UNSET, Url, "Legacy Matrix console address. The former link has been retired.";
        CONSOLE_BOOTSTRAP: Choice, "disabled", Value, "Enables a one-time management sign-in token for a new PostgreSQL-backed installation.";
    }
}

pub(crate) const CONSOLE_EXCLUSIONS: &[(Spec, &str)] = &[
    (
        MATRIX_ADMIN_URL,
        "Legacy Matrix console link; removed with the standalone console.",
    ),
    (CONSOLE_BOOTSTRAP, "Bootstrap sign-in is delivered by S-07."),
    (
        MOVE_STORE,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_BUCKET,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_ENDPOINT,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_REGION,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_ACCESS_KEY_ID,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_SECRET_KEY_REF,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_ACCOUNT,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_SAS_REF,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_CLIENT_ID,
        "Only the originals command reads the destination settings.",
    ),
    (
        MOVE_CREDENTIALS_REF,
        "Only the originals command reads the destination settings.",
    ),
];
