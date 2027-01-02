// SPDX-License-Identifier: Apache-2.0
//! Server limit definitions shared by runtime settings and their consumers.
//! No configuration reads or transport dependencies. A refusal increments
//! only the counter selected by its compiled identifier.

#![cfg_attr(
    not(test),
    deny(
        clippy::unwrap_used,
        clippy::expect_used,
        clippy::panic,
        clippy::unreachable,
        clippy::todo,
        clippy::unimplemented
    )
)]

use std::sync::atomic::{AtomicU64, Ordering};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Class {
    Acceptance,
    Spending,
    Identity,
    Answer,
    SharedResource,
}

impl Class {
    /// Eligibility alone never authorizes a change. A future upgrade must
    /// also check resource protections and compatibility with every replica.
    pub const fn may_adopt_default(self) -> bool {
        matches!(self, Self::Acceptance)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scope {
    Fixed,
    Deployment,
    Tenant,
    Request,
    Collection,
    Runbook,
    Provider,
}

impl Scope {
    pub const fn owner(self) -> &'static str {
        match self {
            Self::Fixed => "fixed in Server",
            Self::Deployment => "deployment operator",
            Self::Tenant => "tenant administrator",
            Self::Request => "caller",
            Self::Collection => "collection administrator",
            Self::Runbook => "runbook author",
            Self::Provider => "provider administrator",
        }
    }
}

/// The release that refuses what this one still answers with a notice.
pub const REFUSED_FROM: &str = "1.8";

/// What Server does with a value outside a row's range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OutOfRange {
    /// The operation is refused, and the refusal names the limit.
    Refused,
    /// Server uses the nearest permitted value and tells the caller. It
    /// refuses starting with `REFUSED_FROM`.
    AdjustedUntilNext,
    /// Server uses the value as sent and tells the caller. It refuses
    /// starting with `REFUSED_FROM`.
    AcceptedUntilNext,
    /// A console page shows the nearest permitted size and says so.
    Adjusted,
    /// Nothing to refuse: Server itself stops at the limit, for example by
    /// dropping an old cache entry or leaving out a repeated check.
    Capped,
}

impl OutOfRange {
    pub const fn text(self) -> &'static str {
        match self {
            Self::Refused => "refused",
            Self::AdjustedUntilNext => "adjusted_until_1.8",
            Self::AcceptedUntilNext => "accepted_until_1.8",
            Self::Adjusted => "adjusted",
            Self::Capped => "capped",
        }
    }

    /// The release that will refuse, if the caller gets a notice today.
    pub const fn refused_from(self) -> Option<&'static str> {
        match self {
            Self::AdjustedUntilNext | Self::AcceptedUntilNext => Some(REFUSED_FROM),
            Self::Refused | Self::Adjusted | Self::Capped => None,
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Definition {
    pub name: &'static str,
    pub unit: &'static str,
    pub description: &'static str,
    pub class: Class,
    pub scope: Scope,
    pub minimum: u64,
    pub default: u64,
    /// None means no additional upper bound beyond the parser or platform.
    pub maximum: Option<u64>,
}

macro_rules! limits {
    ($($id:ident, $name:literal, $unit:literal, $class:ident, $scope:ident,
        $min:expr, $default:literal $(* $scale:literal)?, $max:expr, $description:literal;)*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Limit { $($id,)* }

        impl Limit {
            pub const ALL: &'static [Self] = &[$(Self::$id,)*];

            pub const fn definition(self) -> Definition {
                match self {
                    $(Self::$id => Definition {
                        name: $name, unit: $unit, class: Class::$class, scope: Scope::$scope,
                        minimum: $min, default: $default $(* $scale)?, maximum: $max, description: $description,
                    },)*
                }
            }

            /// Settings retain their original decimal text and units. For PDF
            /// workers the multiplier converts that setting to the enforcement unit.
            pub const fn default_text(self) -> &'static str {
                match self { $(Self::$id => stringify!($default),)* }
            }

            fn counter(self) -> &'static AtomicU64 {
                match self {
                    $(Self::$id => {
                        static REFUSALS: AtomicU64 = AtomicU64::new(0);
                        &REFUSALS
                    },)*
                }
            }

            fn notice_counter(self) -> &'static AtomicU64 {
                match self {
                    $(Self::$id => {
                        static NOTICES: AtomicU64 = AtomicU64::new(0);
                        &NOTICES
                    },)*
                }
            }
        }
    };
}

impl Limit {
    pub const fn default_value(self) -> u64 {
        self.definition().default
    }

    /// Preserve identity-bearing settings and the cache descriptor until
    /// the deployment operator adopts the new worker profile.
    pub const fn worker_default(self, larger: bool) -> u64 {
        match (self, larger) {
            (Self::PdfMemory, false) => 512 * 1_048_576,
            (Self::PdfCpu, false) => 30,
            (Self::PdfWall, false) => 60_000,
            (Self::PdfOutput, false) => 64 * 1_048_576,
            (Self::PdfWorkers, false) => 2,
            (Self::OcrPages, false) => 50,
            _ => self.default_value(),
        }
    }

    /// Database-wide cache adoption is independent of extractor identity.
    /// Keep the storage bounds of migration 0090 on an unapproved upgrade.
    pub const fn cache_bound(self, larger_cache: bool) -> u64 {
        match (self, larger_cache) {
            (Self::CacheText, false) => 16_777_216,
            (Self::CacheCoordinates, false) => 1_048_576,
            _ => self.default_value(),
        }
    }

    /// No policy is chosen for an explicit-only row, even when there is
    /// a maximum on the value that the caller can supply.
    pub const fn fallback(self) -> Option<u64> {
        match self {
            Self::SelectedCollections
            | Self::QueryTokens
            | Self::QuotaRequests
            | Self::QuotaDay
            | Self::QuotaStored => None,
            _ => Some(self.default_value()),
        }
    }

    /// Requests that an earlier release answered keep working for one minor
    /// release, with a notice. Everything else is refused.
    pub const fn out_of_range(self) -> OutOfRange {
        match self {
            Self::ReportRows
            | Self::EndpointRows
            | Self::EvidenceRows
            | Self::EvidenceAccess
            | Self::SearchTopK
            | Self::TokenTtl
            | Self::CompleteRequestTokens
            | Self::VerificationRetries => OutOfRange::AdjustedUntilNext,
            Self::TopK => OutOfRange::AcceptedUntilNext,
            Self::ConsoleBrowse | Self::ConsoleAudit => OutOfRange::Adjusted,
            Self::CacheText
            | Self::CacheCoordinates
            | Self::EmbeddingCache
            | Self::EvidenceCache
            | Self::ValidationCache
            | Self::IndexMemory
            | Self::VocabularyAdditions
            | Self::OcrPages
            | Self::ComparisonPairs
            | Self::ComparisonQuote
            | Self::UploadGrant
            | Self::FindingRead => OutOfRange::Capped,
            _ => OutOfRange::Refused,
        }
    }

    /// Requests outside the range that were answered with a notice.
    pub fn notices(self) -> u64 {
        self.notice_counter().load(Ordering::Relaxed)
    }

    pub fn record_notice(self) {
        self.notice_counter().fetch_add(1, Ordering::Relaxed);
    }

    /// Largest accepted unsigned value, including the representation bound
    /// where there is no additional configured maximum.
    pub const fn max(self) -> u64 {
        match self.definition().maximum {
            Some(max) => max,
            None => u64::MAX,
        }
    }

    pub const fn accepts(self, value: u64) -> bool {
        let d = self.definition();
        value >= d.minimum
            && match d.maximum {
                Some(max) => value <= max,
                None => true,
            }
    }

    pub fn check_signed(self, value: i64) -> Result<(), String> {
        match u64::try_from(value) {
            Ok(value) => self.check(value),
            Err(_) => {
                self.record();
                let d = self.definition();
                Err(format!(
                    "{} minimum {} {}, received {value} ({})",
                    d.name,
                    d.minimum,
                    d.unit,
                    d.scope.owner()
                ))
            }
        }
    }

    pub fn check(self, value: u64) -> Result<(), String> {
        if self.accepts(value) {
            return Ok(());
        }
        let bound = if value < self.definition().minimum {
            self.definition().minimum
        } else {
            self.max()
        };
        Err(self.refusal(bound, Some(value)))
    }

    pub fn refusals(self) -> u64 {
        self.counter().load(Ordering::Relaxed)
    }

    pub fn record(self) {
        self.counter().fetch_add(1, Ordering::Relaxed);
    }

    /// Call once where enforcement refuses an operation. A clamp, cache
    /// eviction or attempt that succeeds on retry is not a refusal.
    pub fn refusal(self, bound: u64, received: Option<u64>) -> String {
        self.record();
        let d = self.definition();
        let side = if received.is_some_and(|n| n < bound) {
            "minimum"
        } else {
            "limit"
        };
        let size = received
            .map(|n| format!(", received {n}"))
            .unwrap_or_default();
        format!(
            "{} {side} {bound} {}{size} ({})",
            d.name,
            d.unit,
            d.scope.owner()
        )
    }
}

limits! {
    DownloadDisk, "download.disk_bytes", "bytes", SharedResource, Deployment, 1, 137438953472, None, "Temporary files for original downloads, large documents, native REST evidence uploads and Code Mode staging";
    QuotaDay, "quota.ingested_bytes_per_day", "bytes", SharedResource, Tenant, 0, 0, Some(i64::MAX as u64), "Content ingested during the current UTC day";
    QuotaStored, "quota.stored_bytes", "bytes", SharedResource, Tenant, 0, 0, Some(i64::MAX as u64), "Current source and evidence content";
    QuotaRequests, "quota.requests_per_minute", "requests", SharedResource, Tenant, 0, 0, Some(i64::MAX as u64), "Requests granted across all replicas in the current UTC minute";
    RequestMemory, "request.memory_bytes", "bytes", SharedResource, Deployment, 1, 1073741824, None, "Process-wide large request and response buffer pool";
    SmallBody, "request.small_bytes", "bytes", SharedResource, Fixed, 0, 65536, Some(65536), "Public sign-in form and public RPC byte ceiling";
    UploadBytes, "upload.bytes", "bytes", Acceptance, Fixed, 0, 268_435_456, Some(268_435_456), "Upload request including multipart framing";
    DocumentBytes, "document.bytes", "bytes", Acceptance, Deployment, 268_435_456, 1073741824, Some(5_368_709_120), "One document sent to PUT /v1/sources or the gRPC stream PutSource. The PostgreSQL store takes at most the minimum";
    AuditMemory, "audit.memory_bytes", "bytes", SharedResource, Deployment, 16_777_216, 134_217_728, None, "Audit records of requests in progress and waiting to be written, per process. By default one eighth of request memory";
    WorkingBytes, "request.working_bytes", "bytes", SharedResource, Fixed, 0, 2_097_152, Some(2_097_152), "Per-request working allowance outside the shared memory pool";
    RequestIdle, "request.idle_seconds", "seconds", SharedResource, Deployment, 1, 60, None, "Time waiting for the next nonempty part of a REST, gRPC, MCP or console request body";
    RequestBytes, "request.bytes", "bytes", Acceptance, Fixed, 0, 8_388_608, Some(8_388_608), "Ordinary JSON request body";
    BatchFiles, "upload.batch_files", "files", Acceptance, Fixed, 1, 5_000, Some(5_000), "Files per batch or bulk chunk";
    BulkDocuments, "upload.bulk_documents", "documents", Acceptance, Fixed, 1, 100_000, Some(100_000), "Entries in one bulk manifest";
    BulkSessionDocuments, "upload.bulk_session_documents", "documents", Acceptance, Deployment, 1, 1000000, Some(1_000_000), "Documents declared for a multipart bulk upload session";
    PdfMemory, "pdf.memory_bytes", "bytes", Identity, Deployment, 16_777_216, 2048 * 1_048_576, None, "Isolated PDF worker address space";
    PdfCpu, "pdf.cpu_seconds", "seconds", Identity, Deployment, 1, 300, None, "Isolated PDF worker CPU time";
    PdfWall, "pdf.wall_ms", "milliseconds", Identity, Deployment, 10, 600 * 1_000, None, "Isolated PDF worker elapsed time";
    PdfOutput, "pdf.output_bytes", "bytes", Identity, Deployment, 1, 256 * 1_048_576, None, "Isolated worker output";
    PdfWorkers, "pdf.workers", "requests", SharedResource, Deployment, 1, 16, Some(64), "Isolated extractions in parallel";
    OcrPages, "ocr.pages", "pages", Identity, Deployment, 1, 1000, Some(1000), "Pages per document in the OCR library only. Server does not run local OCR.";
    WorkbookCells, "workbook.cells", "cells", Acceptance, Fixed, 0, 10_000_000, Some(10_000_000), "Combined worksheet used area and nonempty cells";
    WorkbookText, "workbook.text_bytes", "bytes", Acceptance, Fixed, 0, 67_108_864, Some(67_108_864), "Flattened table text including separators";
    XlsBytes, "workbook.xls_bytes", "bytes", Acceptance, Fixed, 0, 134_217_728, Some(134_217_728), "Legacy XLS file";
    WorkbookArchive, "workbook.archive_bytes", "bytes", Acceptance, Fixed, 0, 1_073_741_824, Some(1_073_741_824), "Unpacked workbook archive";
    DocxXml, "docx.xml_bytes", "bytes", Acceptance, Fixed, 0, 536_870_912, Some(536_870_912), "Unpacked Word document XML";
    CacheText, "extraction.text_bytes", "bytes", SharedResource, Deployment, 0, 134_217_728, Some(134_217_728), "Text per extraction cache entry";
    CacheCoordinates, "extraction.coordinate_bytes", "bytes", SharedResource, Deployment, 0, 16_777_216, Some(16_777_216), "Coordinates per extraction cache entry";
    DocIntel, "document_intelligence.bytes", "bytes", Spending, Deployment, 0, 104857600, None, "Document sent for paid extraction";
    BuildMemory, "build.preparation_bytes", "bytes", SharedResource, Deployment, 4_096, 268435456, Some(1_073_741_824), "Direct preparation bytes per attempt. Builds share half the process memory pool and wait before claiming when full";
    BuildSources, "build.parallel_sources", "documents", SharedResource, Deployment, 1, 2, Some(32), "Direct build sources prepared at once";
    BuildDisk, "build.spool_bytes", "bytes", SharedResource, Deployment, 1, 8589934592, None, "Direct spool bytes per attempt. Insufficient staging space for spool, seal and running attempts stops the build before extraction";
    VocabularyGroups, "vocabulary.groups", "groups", Acceptance, Fixed, 0, 5_000, Some(5_000), "Groups per collection";
    VocabularyPhrases, "vocabulary.phrases", "phrases", Acceptance, Fixed, 2, 50, Some(50), "Equivalent phrases per group";
    VocabularyBytes, "vocabulary.bytes", "bytes", Acceptance, Fixed, 0, 16_777_216, Some(16_777_216), "UTF-8 phrase text per collection";
    VocabularyAdditions, "vocabulary.additions", "phrases", Answer, Fixed, 0, 2_400, Some(2_400), "Phrases added per question in stored order";
    GeneratedGroups, "vocabulary.generated_groups", "groups", Spending, Tenant, 1, 40, Some(200), "Groups requested for vocabulary generation";
    SampleDocuments, "vocabulary.sample_documents", "documents", Spending, Tenant, 1, 12, Some(100), "Documents per generation sample";
    SampleDocumentChars, "vocabulary.document_chars", "characters", Spending, Tenant, 256, 4000, Some(20_000), "Characters per sampled document";
    SampleCharacters, "vocabulary.sample_chars", "characters", Spending, Fixed, 0, 200_000, Some(200_000), "Combined character budget per sample";
    EmbeddingCache, "embedding.cache_bytes", "bytes", SharedResource, Deployment, 0, 67_108_864, None, "Embedding responses kept per process. By default one eighth of request memory";
    EvidenceCache, "evidence.cache_bytes", "bytes", SharedResource, Deployment, 0, 301_989_888, None, "Verified evidence tables kept per process. By default one quarter of request memory";
    ValidationCache, "validation.cache_bytes", "bytes", SharedResource, Deployment, 0, 8_388_608, None, "Shape validation results kept per process. By default one sixty-fourth of request memory";
    IndexMemory, "datastore.open_index_bytes", "bytes", SharedResource, Deployment, 0, 268_435_456, None, "Open Datastore indexes kept per process. By default one quarter of request memory";
    QuestionBytes, "question.bytes", "bytes", Acceptance, Fixed, 0, 32_000, Some(32_000), "Question or search text";
    ComparisonBytes, "session.comparison_bytes", "bytes", Answer, Fixed, 0, 262_144, Some(262_144), "Model reply for an attributed answer";
    ComparisonPairs, "session.comparison_pairs", "pairs", Answer, Fixed, 0, 32, Some(32), "Visible proposed conflicts examined per answer";
    ComparisonQuote, "session.comparison_quote_bytes", "bytes", Answer, Fixed, 1, 2_048, Some(2_048), "One exact quotation in a proposed conflict";
    ContextChars, "session.context_chars", "characters", Spending, Runbook, 4_000, 16_000, Some(400_000), "Retrieved context per session turn";
    TopK, "session.top_k", "passages", Answer, Runbook, 1, 10, Some(100), "Final passages per session turn. A runbook above the maximum is refused now, a request starting with Server 1.8. Each search ranks at most 1,000 passages by words and 1,000 by meaning in a collection, so a turn never returns more than 2,000 for each collection of the runbook";
    VerificationRetries, "session.verification_retries", "attempts", Spending, Runbook, 0, 1, Some(2), "Corrective completions when a session answer fails verification";
    SearchTopK, "search.top_k", "hits", Answer, Request, 1, 10, Some(100), "Hits per search, which ranks 50 candidates by words and 50 by meaning";
    CandidateN, "session.candidate_n", "candidates", Answer, Runbook, 1, 50, Some(1_000), "Candidates per collection";
    ProbeCandidates, "session.probe_candidates", "candidates", Answer, Runbook, 1, 50, Some(1_000), "Probe candidates for collection selection";
    CandidatePool, "session.candidate_pool", "candidates", Answer, Runbook, 1, 100, Some(1_000), "Candidates per selected collection";
    SearchConcurrency, "session.parallel_collections", "collections", SharedResource, Runbook, 1, 4, Some(16), "Collections searched concurrently";
    LayerDeadline, "session.layer_deadline_ms", "milliseconds", SharedResource, Runbook, 0, 10_000, Some(600_000), "Longest wait for Matrix in one evidence layer";
    SelectedCollections, "session.collections", "collections", Answer, Runbook, 1, 64, Some(64), "Upper bound for explicit collection selection";
    QueryCollections, "query.collections", "collections", Acceptance, Fixed, 1, 64, Some(64), "Collections per query";
    QueryPassages, "query.passages", "passages", Spending, Collection, 1, 24, Some(50), "Passages per query";
    QueryChars, "query.context_chars", "characters", Spending, Collection, 2_000, 60_000, Some(200_000), "Query model context";
    QueryCandidates, "query.candidates", "candidates", Answer, Collection, 1, 12, Some(100), "Candidates per index";
    QueryParallel, "query.parallel_indexes", "requests", SharedResource, Collection, 1, 20, Some(64), "Concurrent query searches";
    QueryTokens, "query.output_tokens", "tokens", Spending, Collection, 1, 100_000, Some(100_000), "Cap on an explicit model route output budget";
    AnswerSources, "answer.sources", "documents", Spending, Deployment, 1, 32, Some(200), "Supplied sources per answer";
    AnswerSourceBytes, "answer.source_bytes", "bytes", Spending, Deployment, 1, 100000, Some(1_048_576), "Combined supplied source text";
    AnswerCitations, "answer.citations", "citations", Answer, Deployment, 1, 4, Some(50), "Citations in one checked answer";
    AnswerBytes, "answer.bytes", "bytes", Answer, Deployment, 1, 16000, Some(64_000), "Checked answer text";
    TurnTokens, "tokens.turn_completion", "tokens", Spending, Tenant, 256, 2048, Some(16_384), "Session completion";
    ExpansionTokens, "tokens.query_expansion", "tokens", Spending, Tenant, 32, 256, Some(512), "Query expansion";
    CompleteTokens, "tokens.complete_default", "tokens", Spending, Tenant, 1, 1024, Some(65_536), "Direct completion";
    CompleteRequestTokens, "tokens.complete_request", "tokens", Spending, Request, 1, 1024, None, "Output tokens requested for one direct completion";
    HealthTokens, "tokens.healthai_probe", "tokens", Spending, Tenant, 1, 512, Some(65_536), "Provider health check";
    ClassifierTokens, "tokens.hierarchy_classifier", "tokens", Spending, Tenant, 1, 32, Some(65_536), "Hierarchy classification";
    IntentTokens, "tokens.hierarchy_intent", "tokens", Spending, Tenant, 1, 480, Some(65_536), "Hierarchy intent";
    AdvisoryTokens, "tokens.runbook_advisory", "tokens", Spending, Tenant, 1, 2048, Some(65_536), "Runbook validation advice";
    AuthoringTokens, "tokens.authoring_assist", "tokens", Spending, Tenant, 1, 8192, Some(65_536), "Authoring assistance";
    RerankCandidates, "inference.rerank_candidates", "candidates", Spending, Provider, 2, 20, Some(100), "Reranked candidates";
    RerankBytes, "inference.rerank_document_bytes", "bytes", Spending, Provider, 256, 8_192, Some(1_048_576), "Document size sent for reranking";
    InferenceCalls, "inference.calls", "requests", SharedResource, Deployment, 1, 8, Some(1_024), "Concurrent inference calls";
    SealRequest, "evidence.request_bytes", "bytes", Acceptance, Fixed, 0, 13_281_964, Some(13_281_964), "Inline seal JSON including base64 and manifest";
    SealBytes, "evidence.seal_bytes", "bytes", Acceptance, Fixed, 0, 8_388_608, Some(8_388_608), "Evidence sealed inline";
    ArtifactBytes, "evidence.artifact_bytes", "bytes", Acceptance, Fixed, 0, 268_435_456, Some(268_435_456), "One sealed artifact";
    UploadGrant, "evidence.grant_seconds", "seconds", SharedResource, Fixed, 0, 900, Some(900), "Upload grant lifetime";
    UploadIdle, "evidence.upload_idle_seconds", "seconds", SharedResource, Fixed, 1, 60, Some(60), "Time waiting for the next nonempty native REST upload frame";
    UploadTime, "evidence.upload_seconds", "seconds", SharedResource, Fixed, 1, 540, Some(540), "Total receive time for a native REST evidence upload";
    EvidenceAccess, "evidence.accesses", "entries", Acceptance, Request, 1, 100, Some(1_000), "Evidence access records per page";
    EvidenceRows, "evidence.rows", "rows", Acceptance, Request, 1, 100, Some(10_000), "Evidence rows per REST page";
    TokenTtl, "token.ttl_seconds", "seconds", SharedResource, Request, 1, 3600, Some(86_400), "Lifetime of an issued access token";
    McpOutput, "mcp.output_bytes", "bytes", SharedResource, Deployment, 4_096, 262144, Some(16_777_216), "MCP result envelope";
    McpInput, "mcp.input_bytes", "bytes", Acceptance, Deployment, 1_024, 4194304, Some(4_194_304), "MCP request";
    McpCollections, "mcp.collections", "collections", Acceptance, Fixed, 1, 64, Some(64), "Collections per MCP ask";
    McpList, "mcp.list", "entries", Acceptance, Request, 1, 25, Some(100), "Items per MCP list page";
    EvidenceToolRows, "mcp.evidence_rows", "rows", Acceptance, Request, 1, 100, Some(10_000), "Evidence rows per MCP page";
    CodeProgram, "code_mode.program_bytes", "bytes", Acceptance, Fixed, 1, 8_192, Some(8_192), "Program for one Code Mode run";
    CodeRows, "code_mode.table_rows", "rows", Acceptance, Deployment, 0, 100_000, Some(1_000_000), "Rows in a Code Mode table. MUNARIUM_COMPUTE_LARGE permits the maximum";
    CodeBytes, "code_mode.table_bytes", "bytes", Acceptance, Deployment, 0, 33_554_432, Some(268_435_456), "Size of a Code Mode table. MUNARIUM_COMPUTE_LARGE permits the maximum";
    CodeOutput, "code_mode.output_bytes", "bytes", SharedResource, Fixed, 0, 32_768, Some(32_768), "Result of one Code Mode run";
    CodeWaiting, "code_mode.queue_length", "runs", SharedResource, Deployment, 0, 0, Some(2_147_483_647), "Waiting and claimed runs per queue. Zero derives the length from live Servers and MCP request capacity";
    CodeTenant, "code_mode.queue_tenant", "runs", SharedResource, Deployment, 0, 0, Some(2_147_483_647), "Waiting and claimed runs per tenant. Zero selects a quarter of the queue, at least one";
    CodeToken, "code_mode.token_runs", "runs", SharedResource, Deployment, 0, 0, Some(2_147_483_647), "Runs per tenant and token, including execution and cleanup. Zero selects a quarter of the tenant share, at least one";
    CodeWaitMs, "code_mode.wait_ms", "milliseconds", SharedResource, Deployment, 1, 30000, Some(2_147_483_647), "Longest queue wait before refusing a run";
    CodeConnections, "code_mode.connections", "connections", SharedResource, Deployment, 1, 16, Some(238_609_292), "Worker connection budget used to bound a membership message including its envelope";
    McpTurns, "mcp.turns", "turns", Acceptance, Request, 1, 5, Some(10), "Turns per MCP session page";
    UsageRows, "report.usage_rows", "rows", Acceptance, Request, 1, 500, Some(500), "Usage groups per page";
    AuditBytes, "report.audit_bytes", "bytes", SharedResource, Deployment, 1, 8388608, None, "Audit JSON page with bodies, allowing one larger entry";
    ReportRows, "report.rows", "rows", Acceptance, Request, 1, 100, Some(1_000), "Audit report rows";
    EndpointRows, "report.endpoints", "rows", Acceptance, Request, 1, 20, Some(1_000), "Endpoints report rows";
    ConsoleAudit, "console.audit_rows", "rows", Acceptance, Request, 1, 100, Some(500), "Request audit rows on a console page";
    ConsoleBrowse, "console.list", "rows", Acceptance, Request, 1, 50, Some(200), "Console inventory rows";
    ConsoleList, "report.console_rows", "rows", Acceptance, Request, 1, 50, Some(1_000), "Console action report rows";
    ReportList, "report.list", "rows", Acceptance, Request, 1, 20, Some(1_000), "Report list rows";
    OrdinaryRequests, "requests.ordinary", "requests", SharedResource, Deployment, 1, 512, None, "Requests outside the reserved control slots";
    ControlReserve, "requests.reserve", "requests", SharedResource, Deployment, 0, 0, None, "Reserved control slots per plane";
    HeavyRequests, "requests.heavy", "requests", SharedResource, Deployment, 0, 0, None, "Additional heavy request bound, zero disables this bound";
    PlaneRequests, "requests.plane", "requests", SharedResource, Deployment, 1, 512, None, "Concurrent requests per plane";
    McpRequests, "mcp.requests", "requests", SharedResource, Deployment, 0, 0, Some(100_000), "MCP concurrent requests, by default half of ordinary slots";
    WholeTableTimeout, "mcp.whole_table_reads_timeout_secs", "seconds", SharedResource, Deployment, 1, 15, Some(300), "Time limit for an exact whole-table total";
    WholeTableQueries, "mcp.whole_table_totals", "queries", SharedResource, Fixed, 0, 1, Some(1), "Concurrent exact totals queries per Server process";
    FilterValues, "metadata_filter.values", "values", Acceptance, Deployment, 1, 16, None, "Entries per path, media type or publication ID filter list";
    FilterValueBytes, "metadata_filter.value_bytes", "bytes", Acceptance, Deployment, 1, 1024, None, "UTF-8 bytes per path, media type or publication ID filter value";
    CurationRecords, "curation.records", "records", SharedResource, Deployment, 1, 1000, None, "Retained feedback and vocabulary proposals per tenant and author";
    CurationText, "curation.text_bytes", "bytes", Acceptance, Deployment, 1, 2048, Some(Self::WorkingBytes.max()), "Feedback note or proposal reason in UTF-8";
    CurationRecord, "curation.record_bytes", "bytes", Acceptance, Deployment, 1, 32768, Some(Self::WorkingBytes.max()), "Encoded submission or stored record including provenance";
    CertifiedBytes, "certified.answer_bytes", "bytes", Acceptance, Fixed, 1, 2097152, Some(2097152), "Stored certified answer with evidence";
    CertifiedRecords, "certified.records", "records", SharedResource, Deployment, 1, 100000, Some(1000000), "Stored answer candidates and reviews per tenant";
    ReviewPage, "review.page", "rows", Acceptance, Request, 1, 25, Some(100), "Review items per page";
    EvaluationQuestions, "evaluation.questions", "questions", Acceptance, Deployment, 1, 512, None, "Questions in one evaluation that the console stores";
    EvaluationPage, "evaluation.page", "rows", Acceptance, Request, 1, 25, Some(100), "Evaluations or questions of an evaluation per page";
    ReviewReason, "review.reason_bytes", "bytes", Acceptance, Fixed, 0, 2048, Some(2048), "Review reason in UTF-8";
    DatabaseConnections, "database.connections", "connections", SharedResource, Deployment, 2, 10, None, "PostgreSQL connections per process";
    FindingRead, "findings.dedup", "entries", SharedResource, Fixed, 0, 50_000, Some(50_000), "Findings read for duplicate detection";
    RegateAttempts, "ledger.attempts", "attempts", SharedResource, Fixed, 1, 3, Some(3), "Attempts after simultaneous writes including the first attempt";
}
