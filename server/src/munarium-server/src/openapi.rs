// SPDX-License-Identifier: Apache-2.0
//! OpenAPI document, generated from the munarium-api-types DTOs and the REST
//! handler annotations. Served at /openapi.json; `munarium-server openapi`
//! prints it for the CI drift check against docs/api/openapi.json.
//!
//! Every /v1 route plus the meta routes is annotated; bearer auth is declared
//! globally (the meta routes opt out with `security(())`).

use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};

/// Declares the legacy uid contract once: legacy /v1 paths take a required
/// X-Munarium-Uid header (the end-user id asserted by the API-management
/// layer). Meta routes and signed platform identities stay exempt.
struct UidHeaderAddon;

impl Modify for UidHeaderAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        use utoipa::openapi::path::{ParameterBuilder, ParameterIn};
        use utoipa::openapi::{ObjectBuilder, Required, Type};
        let uid_param = ParameterBuilder::new()
            .name("X-Munarium-Uid")
            .parameter_in(ParameterIn::Header)
            .required(Required::True)
            .description(Some(
                "End-user id asserted by the API-management layer. Required on legacy \
                 /v1 requests (400 uid-required without it; MUNARIUM_REQUIRE_UID=false \
                 relaxes to 'anonymous'). When the bearer is a capability JWT, this \
                 must equal the token's sub claim (403 uid-mismatch otherwise).",
            ))
            .schema(Some(ObjectBuilder::new().schema_type(Type::String)))
            .build();
        for (path, item) in openapi.paths.paths.iter_mut() {
            if (path.starts_with("/v1/") || path.starts_with("/v1.2/"))
                && !path.starts_with("/v1/platform/")
            {
                item.parameters
                    .get_or_insert_with(Vec::new)
                    .push(uid_param.clone());
            }
        }
    }
}

/// Adds the bearerAuth scheme and applies it to every operation by default.
struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi
            .components
            .get_or_insert_with(utoipa::openapi::Components::default);
        components.add_security_scheme(
            "platformMtls", SecurityScheme::MutualTls {
                description: Some("Platform profile requires an enrolled client certificate. Governing changes additionally require an enrolled operator signature.".into()), extensions: None,
            },
        );
        components.add_security_scheme(
            "bearerAuth",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some(
                        "Static bearer token (MUNARIUM_AUTH_MODE=static). Tenant scope and \
                         rw/ro role derive from the token. Missing/invalid token -> 401 \
                         unauthenticated; ro token on a write -> 403 forbidden.",
                    ))
                    .build(),
            ),
        );
        openapi.security = Some(vec![utoipa::openapi::security::SecurityRequirement::new(
            "bearerAuth",
            Vec::<String>::new(),
        )]);
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "munarium-server",
        description = "Munarium governed-memory service — REST plane. gRPC twins live in proto/mmp/v1 (normative).",
        version = env!("CARGO_PKG_VERSION"),
        // Stated explicitly rather than inherited. Left unset, utoipa stamps
        // CARGO_PKG_LICENSE, which is now the same value — but the document
        // also ships verbatim inside the public MMP contract bundle
        // (contract/mmp/publish.py), and a contract document should declare its
        // own license rather than depend on the crate it was generated from.
        // OpenAPI 3.1 makes `identifier` and `url` mutually exclusive, so only
        // the SPDX id is given.
        license(name = "Apache-2.0", identifier = "Apache-2.0"),
    ),
    modifiers(&SecurityAddon, &UidHeaderAddon),
    paths(
        crate::platform_api::get_platform_authority,
        crate::platform_api::transition_platform_authority,
        crate::platform_records::platform_records,
        crate::platform_activation::platform_activation,
        crate::answers_api::answer,
        crate::query_api::query_collections,
        crate::query_api::authorize_publication,
        crate::original_api::download_original,
        crate::governance_api::get_collection_governance,
        crate::governance_api::replace_collection_governance,
        crate::search_v12::search,
        crate::vocabulary_api::get_settings,
        crate::vocabulary_api::put_settings,
        crate::vocabulary_api::get,
        crate::vocabulary_api::get_revision,
        crate::vocabulary_api::put,
        crate::vocabulary_api::patch,
        crate::vocabulary_api::refresh,
        crate::rest::create_version,
        crate::rest::propose_claim,
        crate::rest::append_events,
        crate::rest::open_promise,
        crate::rest::fulfill_promise,
        crate::rest::lock_anchor,
        crate::rest::get_head,
        crate::rest::get_findings,
        crate::rest::record_findings,
        // The sealed evidence plane. REST-only in v1.
        crate::evidence_routes::seal,
        crate::evidence_routes::put_bytes,
        crate::evidence_routes::commit,
        crate::evidence_routes::get_manifest,
        crate::evidence_routes::get_rows,
        crate::evidence_routes::get_accesses,
        crate::evidence_routes::purge,
        crate::evidence_routes::legal_hold,
        crate::rest::get_claim,
        crate::rest::get_facts,
        crate::rest::get_lineage,
        crate::rest::get_anchors,
        crate::rest::get_promises,
        crate::rest::get_context,
        crate::rest::record_counts,
        crate::rest::get_counters,
        crate::rest::upsert_digest,
        crate::rest::get_digests,
        crate::rest::apply_shape,
        crate::chronology_api::apply_rules,
        crate::chronology_api::get_rules,
        crate::rest::put_source,
        crate::rest::get_source,
        crate::rest::record_ingest,
        crate::rest::build_index,
        // The derived-index tier.
        crate::datastore_builds::artifact_status,
        crate::datastore_builds::verify_artifacts,
        crate::datastore_builds::rebuild_artifact,
        crate::datastore_builds::bind_artifact,
        crate::datastore_builds::promote_artifact,
        crate::datastore_builds::activate_collection_index,
        crate::datastore_jobs::enqueue_job,
        crate::datastore_jobs::get_job,
        crate::datastore_jobs::list_jobs,
        crate::datastore_jobs::cancel_job,
        crate::datastore_jobs::list_job_versions,
        crate::datastore_jobs::get_job_progress,
        crate::datastore_jobs::list_job_events,
        crate::datastore_serving::rollout_get,
        crate::datastore_serving::rollout_set,
        crate::datastore_builds::backfill,
        crate::rest::get_index,
        crate::rest::hybrid_search,
        crate::rest::healthz,
        crate::rest::readyz,
        crate::rest::version_info,
        crate::capabilities::get_capabilities,
        crate::rest::openapi_json,
        crate::providers_api::apply_provider,
        crate::providers_api::list_providers,
        crate::providers_api::provider_health,
        crate::providers_api::provider_diagnostics,
        crate::providers_api::provider_complete,
        crate::providers_api::provider_embed,
        crate::providers_api::healthai,
        crate::command_recovery::policy,
        crate::command_recovery::enable,
        crate::command_recovery::receipt,
        crate::session_holds_api::change_session_hold,
        crate::session_holds_api::list_session_holds,
        crate::source_retention_api::change_source_retention,
        crate::source_retention_api::list_source_retention,
        crate::runbooks_api::apply_runbook,
        crate::runbooks_api::run_runbook,
        crate::runbooks_api::get_run,
        crate::runbooks_api::approve_step,
        crate::runbooks_api::list_runbooks,
        crate::runbooks_api::get_runbook_info,
        crate::runbooks_api::validate_runbook,
        crate::runbooks_api::remove_request,
        crate::runbooks_api::remove_confirm,
        crate::authoring_api::list_patterns,
        crate::authoring_api::get_pattern,
        crate::authoring_api::create_draft,
        crate::authoring_api::list_drafts,
        crate::authoring_api::get_draft,
        crate::authoring_api::delete_draft,
        crate::authoring_api::update_answers,
        crate::authoring_api::validate_draft,
        crate::authoring_api::assist_draft,
        crate::authoring_api::export_draft,
        crate::authoring_api::apply_draft,
        crate::ingest_api::ingest_file,
        crate::ingest_api::ingest_batch,
        crate::ingest_api::bulk_open,
        crate::ingest_api::manifest::bulk_manifest,
        crate::ingest_api::manifest::bulk_parts,
        crate::ingest_api::manifest::bulk_seal,
        crate::ingest_api::manifest::bulk_cancel,
        crate::ingest_api::manifest::bulk_needed,
        crate::ingest_api::bulk_chunk,
        crate::ingest_api::bulk_status,
        crate::ingest_api::bulk_complete,
        crate::applications::exchange_application_key,
        crate::applications::manage_application,
        crate::applications::management::manage_application_grants,
        crate::tokens_api::issue_access_token,
        crate::reports_api::usage,
        crate::audit::trace_answer,
        crate::reports_api::audit,
        crate::reports_api::cost,
        crate::money_api::monetary_report,
        crate::budget_api::budget_evidence,
        crate::budget_api::reconcile_budget,
        crate::budget_api::budget_adjustments,
        crate::budget_api::budget_usage_report,
        crate::money_api::monetary_prices,
        crate::money_api::add_monetary_price,
        crate::money_api::add_monetary_observation,
        crate::reports_api::budgets,
        crate::quotas::get_quotas,
        crate::quotas::set_quota,
        crate::settings::limits::get_limits,
        crate::evaluations::api::list_evaluations,
        crate::evaluations::api::get_evaluation,
        crate::max_tokens_api::get_max_tokens,
        crate::max_tokens_api::replace_max_tokens,
        crate::reports_api::timeseries,
        crate::reports_api::endpoints,
        crate::reports_api::runbook_report,
        crate::reports_api::sessions_report,
        crate::reports_api::evidence_report,
        crate::reports_api::matrix_report,
        crate::scale_diagnostics::scale_report,
        crate::reports_api::list_tokens,
        crate::reports_api::revoke_token,
        crate::certified::list_certified_answers,
        crate::certified::certify_answer,
        crate::certified::get_certified_answer,
        crate::certified::withdraw_certified_answer,
        crate::certified::set_certified_answers,
        crate::curation::review::list_reviews,
        crate::curation::review::get_review,
        crate::curation::review::change_review,
        crate::curation::create_answer_feedback,
        crate::curation::list_answer_feedback,
        crate::curation::create_vocabulary_proposal,
        crate::curation::list_vocabulary_proposals,
        crate::sessions_api::create_session,
        crate::sessions_api::turn,
        crate::sessions_api::turn_stream,
        crate::sessions_api::get_session,
        crate::sessions_api::close_session,
        crate::collections_api::create_collection,
        crate::collections_api::list_collections,
        crate::collections_api::get_collection,
        crate::inference::probe_provider,
        crate::inference::inference_status,
        crate::inference::report::inference_report,
        crate::console_audit::console_actions_report,
        crate::inference::get_inference,
        crate::inference::put_inference,
        crate::inference::enroll_inference,
        crate::inference::rollback_inference,
    ),
    components(schemas(
        crate::capabilities::CapabilityReport,
        crate::capabilities::ComponentVersions,
        crate::capabilities::CapabilityObservation,
        crate::capabilities::CapabilityStatus,
        crate::capabilities::CapabilityReason,
        crate::capabilities::Coverage,
        crate::capabilities::Continuity,
        crate::postgres_only::PostgresFeature,
        crate::postgres_only::StoreSupport,
        crate::certified::CertifiedSetting,
        crate::certified::AnswerReview,
        crate::certified::AnswerPage,
        crate::certified::CertifyAnswer,
        crate::certified::WithdrawAnswer,
        munarium_api_types::CertificationDto,
        crate::curation::review::ReviewItem,
        crate::curation::review::ReviewPage,
        crate::curation::review::ReviewDetail,
        crate::curation::review::ReviewAction,
        crate::curation::review::ReviewChange,
        crate::curation::FeedbackCategory,
        crate::curation::RecordLink,
        crate::curation::AnswerFeedback,
        crate::curation::VocabularyProposal,
        crate::curation::CitationIdentity,
        crate::curation::TurnIndex,
        crate::curation::FeedbackSnapshot,
        crate::curation::RecordContent,
        crate::curation::IdentityKind,
        crate::curation::CurationRecord,
        crate::curation::CurationPage,
        crate::answers_api::AnswerSource,
        crate::query_api::CollectionQuery,
        crate::query_api::CollectionQueryResponse,
        crate::governance_api::CollectionGovernance,
        crate::governance_api::Publication,
        crate::governance_api::DocumentRelation,
        crate::governance_api::QueryPolicy,
        crate::governance_api::AccessModelRoute,
        crate::answers_api::AnswerRequest,
        crate::answers_api::AnswerCitation,
        crate::answers_api::AnswerContent,
        crate::answers_api::AnswerResponse,
        crate::answers_api::SourceReference,
        crate::answers_api::PageRegion,
        crate::search_v12::VocabularySearchRequest,
        crate::search_v12::VocabularySearchResponse,
        crate::vocabulary_api::Sampling,
        crate::vocabulary_api::VocabularySettings,
        crate::vocabulary_api::Vocabulary,
        crate::vocabulary_api::VocabularyRevision,
        crate::vocabulary_api::VocabularyUpdate,
        crate::vocabulary_api::VocabularyPatch,
        crate::vocabulary_api::VocabularyRefresh,
        munarium_api_types::Problem,
        munarium_api_types::monetary::MonetaryRate,
        munarium_api_types::monetary::MonetaryBasis,
        munarium_api_types::monetary::MonetaryPrice,
        munarium_api_types::monetary::MonetaryUsage,
        munarium_api_types::monetary::MonetaryObservation,
        munarium_api_types::monetary::MonetaryCalculation,
        munarium_api_types::monetary::MonetaryCoverage,
        munarium_api_types::monetary::MonetaryAttempt,
        munarium_api_types::monetary::MonetaryReport,
        munarium_api_types::monetary::MonetaryPriceReceipt,
        munarium_api_types::GateFindingDto,
        munarium_api_types::StoredFindingDto,
        munarium_api_types::FindingsResponse,
        munarium_api_types::ClaimDto,
        munarium_api_types::AnchorDto,
        munarium_api_types::PromiseDto,
        munarium_api_types::ComposedContextDto,
        munarium_api_types::SectionDto,
        munarium_api_types::ClaimTypeDto,
        munarium_api_types::ClaimStatusDto,
        munarium_api_types::ProvenanceDto,
        munarium_api_types::SeverityDto,
        munarium_api_types::CreateVersionRequest,
        munarium_api_types::CreateVersionResponse,
        munarium_api_types::ProposeClaimRequest,
        munarium_api_types::ProposeClaimResponse,
        munarium_api_types::ClaimOriginDto,
        munarium_api_types::RecordFindingsRequest,
        munarium_api_types::RecordFindingsResponse,
        munarium_api_types::SealEvidenceRequest,
        munarium_api_types::SealEvidenceResponse,
        munarium_api_types::EvidenceGrantDto,
        munarium_api_types::CommitEvidenceResponse,
        munarium_api_types::EvidenceManifestResponse,
        munarium_api_types::EvidenceRowsResponse,
        munarium_api_types::EvidenceAccessDto,
        munarium_api_types::EvidenceAccessesResponse,
        munarium_api_types::LegalHoldRequest,
        munarium_api_types::PurgeEvidenceResponse,
        munarium_api_types::AppendEventsRequest,
        munarium_api_types::AppendEventsResponse,
        munarium_api_types::OpenPromiseRequest,
        munarium_api_types::FulfillPromiseResponse,
        munarium_api_types::LockAnchorRequest,
        munarium_api_types::HeadResponse,
        munarium_api_types::GetClaimResponse,
        munarium_api_types::FactsResponse,
        munarium_api_types::LineageResponse,
        munarium_api_types::AnchorsResponse,
        munarium_api_types::PromisesResponse,
        munarium_api_types::RecordCountsRequest,
        munarium_api_types::CounterDto,
        munarium_api_types::CountersResponse,
        munarium_api_types::DigestDto,
        munarium_api_types::DigestsResponse,
        munarium_api_types::OkResponse,
        munarium_api_types::ApplyShapeResponse,
        munarium_api_types::ApplyChronologyRulesResponse,
        munarium_api_types::PutSourceResponse,
        munarium_api_types::SourceInfoDto,
        munarium_api_types::RecordIngestRequest,
        munarium_api_types::RecordIngestResponse,
        munarium_api_types::IndexStatusResponse,
        munarium_api_types::SearchRequest,
        munarium_api_types::SearchHitDto,
        munarium_api_types::ProvenanceEnvelopeDto,
        munarium_api_types::SearchResponse,
        munarium_api_types::ApplyProviderConfigResponse,
        munarium_api_types::ProviderHealthResponse,
        munarium_api_types::CompleteRequest,
        munarium_api_types::CompleteResponse,
        munarium_api_types::EmbedRequest,
        munarium_api_types::EmbedResponse,
        munarium_api_types::HealthAiCheck,
        munarium_api_types::HealthAiResponse,
        munarium_api_types::ApplyRunbookResponse,
        munarium_api_types::RunbookRunResponse,
        munarium_api_types::RunbookStepDto,
        munarium_api_types::RunStatusResponse,
        crate::applications::ApplicationExchange,
        crate::applications::ApplicationCommand,
        crate::applications::Registration,
        crate::applications::WorkloadBinding,
        crate::applications::GrantKind,
        crate::applications::management::GrantCommand,
        crate::applications::management::Action,
        crate::applications::GrantRequest,
        munarium_api_types::IssueTokenRequest,
        munarium_api_types::IssueTokenResponse,
        munarium_api_types::RunbookCollectionDto,
        munarium_api_types::RunbookSummaryDto,
        munarium_api_types::RunbooksResponse,
        munarium_api_types::RunbookInfoResponse,
        munarium_api_types::ValidationFindingDto,
        munarium_api_types::SuggestionDto,
        munarium_api_types::ValidateRunbookResponse,
        munarium_api_types::ModelOverrideDto,
        munarium_api_types::PatternSummaryDto,
        munarium_api_types::PatternsResponse,
        munarium_api_types::NamedYamlDto,
        munarium_api_types::PatternDetailResponse,
        munarium_api_types::CreateDraftRequest,
        munarium_api_types::InterviewQuestionDto,
        munarium_api_types::InterviewSectionDto,
        munarium_api_types::DraftDocumentDto,
        munarium_api_types::DocumentFindingsDto,
        munarium_api_types::DraftValidationResponse,
        munarium_api_types::DraftSummaryDto,
        munarium_api_types::DraftsResponse,
        munarium_api_types::DraftResponse,
        munarium_api_types::UpdateAnswersRequest,
        munarium_api_types::DraftDeleteResponse,
        munarium_api_types::AssistDraftRequest,
        munarium_api_types::AssistDraftResponse,
        munarium_api_types::BundleToolDto,
        munarium_api_types::BundleValidationDto,
        munarium_api_types::ExportDraftResponse,
        munarium_api_types::AppliedDocDto,
        munarium_api_types::ApplyDraftResponse,
        munarium_api_types::UsageRow,
        munarium_api_types::UsageResponse,
        munarium_api_types::AuditEntryDto,
        munarium_api_types::AuditResponse,
        munarium_api_types::CostRow,
        munarium_api_types::CostResponse,
        munarium_api_types::BudgetRow,
        munarium_api_types::BudgetReportResponse,
        crate::quotas::QuotaChange,
        crate::quotas::Usage,
        crate::settings::limits::LimitReport,
        crate::evaluations::api::Evaluation,
        crate::evaluations::api::EvaluationList,
        crate::evaluations::api::EvaluationResult,
        crate::settings::limits::LimitRow,
        munarium_api_types::MaxTokensBudgets,
        munarium_api_types::MaxTokensResponse,
        munarium_api_types::TimeseriesBucket,
        munarium_api_types::TimeseriesResponse,
        munarium_api_types::EndpointRow,
        munarium_api_types::EndpointsResponse,
        munarium_api_types::RunbookRunsRow,
        munarium_api_types::RunbookStepsRow,
        munarium_api_types::RunbookReportResponse,
        munarium_api_types::SessionsBucket,
        munarium_api_types::SessionsReportResponse,
        munarium_api_types::EvidenceReportResponse,
        munarium_api_types::EvidenceLayerStatsDto,
        munarium_api_types::MatrixReportResponse,
        crate::scale_diagnostics::ScaleReport,
        crate::memory_plan::MemoryPlan,
        crate::memory_plan::CacheUse,
        crate::scale_diagnostics::DbPoolUsage,
        crate::scale_diagnostics::AdmissionPoolUsage,
        crate::scale_diagnostics::BuildQueueReport,
        crate::scale_diagnostics::BuildQueueBacklog,
        crate::scale_diagnostics::ReplicaMembership,
        crate::replica_fleet::LiveReplica,
        crate::search_servers::report::SearchServersReport,
        crate::search_servers::report::LiveSearchServer,
        crate::search_servers::report::SearchGroup,
        crate::search_servers::report::SearchGroupList,
        crate::search_servers::report::WaitingVersion,
        munarium_api_types::MatrixDataViewDto,
        munarium_api_types::EvidenceHierarchyDecisionDto,
        munarium_api_types::LayerOutcomeDto,
        munarium_api_types::TokenInfoDto,
        munarium_api_types::TokensResponse,
        munarium_api_types::RevokeTokenResponse,
        munarium_api_types::IngestFileRequest,
        munarium_api_types::IngestResultDto,
        munarium_api_types::IngestBatchRequest,
        munarium_api_types::IngestBatchResponse,
        munarium_api_types::BulkManifestEntry,
        munarium_api_types::BulkManifestRequest,
        munarium_api_types::BulkPartRequest,
        munarium_api_types::BulkManifestProgress,
        munarium_api_types::BulkNeededPage,
        munarium_api_types::BulkOpenRequest,
        munarium_api_types::BulkOpenResponse,
        munarium_api_types::BulkChunkRequest,
        munarium_api_types::BulkChunkResponse,
        munarium_api_types::BulkFileErrorDto,
        munarium_api_types::BulkStatusResponse,
        munarium_api_types::BulkCompleteResponse,
        munarium_api_types::RemovalRequestResponse,
        munarium_api_types::RemovalConfirmRequest,
        munarium_api_types::RemovalConfirmResponse,
        munarium_api_types::CreateSessionResponse,
        munarium_api_types::TurnRequest,
        munarium_api_types::TurnHitDto,
        munarium_api_types::CollectionEnvelopeDto,
        munarium_api_types::TurnCompletionDto,
        munarium_api_types::CollectionCitationDto,
        munarium_api_types::AttributedStatementDto,
        munarium_api_types::ConflictSideDto,
        munarium_api_types::CollectionConflictDto,
        munarium_api_types::MultiCollectionDto,
        munarium_api_types::StatementSupportDto,
        munarium_api_types::StatementResultDto,
        munarium_api_types::StatementLimitsDto,
        munarium_api_types::TurnVerificationDto,
        munarium_api_types::TurnResponse,
        munarium_api_types::TurnProgressEvent,
        munarium_api_types::ProviderModelsDto,
        munarium_api_types::ProviderListResponse,
        munarium_api_types::ProviderDiagnosticsResponse,
        munarium_api_types::CommandRecoveryPolicy,
        munarium_api_types::CommandRecoveryReceipt,
        munarium_api_types::SessionHoldRequest,
        munarium_api_types::SessionHoldRecord,
        munarium_api_types::SessionHoldList,
        munarium_api_types::SourceRetentionRequest,
        munarium_api_types::SourceRetentionRecord,
        munarium_api_types::SourceRetentionList,
        munarium_api_types::SessionTurnDto,
        munarium_api_types::SkippedCollectionDto,
        munarium_api_types::SessionResponse,
        munarium_api_types::CreateCollectionRequest,
        munarium_api_types::CollectionDto,
        munarium_api_types::CollectionsResponse,
    )),
    tags(
        (name = "command", description = "Writes through the deterministic gates; Idempotency-Key required"),
        (name = "query", description = "Point-in-time reads; every route accepts as_of_seq"),
        (name = "shapes", description = "Declarative shape publication (YAML); violations record disputed claims"),
        (name = "ingest", description = "Hash-verified source upload by tenant and path + ingest events"),
        (name = "retrieval", description = "Hybrid search + versioned immutable indexes; every answer carries a ProvenanceEnvelope. Postgres store only"),
        (name = "providers", description = "BYOK provider gateway; invocations recorded as ledger events when a version is named"),
        (name = "runbooks", description = "Checkpointed step machines with approval gates; every transition is a ledger event. Postgres store only"),
        (name = "authoring", description = "Guided runbook-set authoring: the §19 pattern catalog, §16-ordered interview drafts, deterministic + BYOK-assisted composition, set-level validation, and hash-manifested export bundles. Drafts require the postgres store"),
        (name = "capabilities", description = "Read-only observations for the caller's tenant"),
        (name = "meta", description = "Unauthenticated service metadata"),
        (name = "access-tokens", description = "Management plane: capability-JWT issuance for the API-management layer (mgmt role required)"),
        (name = "collections", description = "Compartmentalized data collections: one LIST partition + own HNSW/GIN per collection; access_level + compartments gate retrieval. No delete API exists — see docs/ops/index-deletion-runbook.md"),
        (name = "sessions", description = "Data plane: multiturn sessions over a runbook's access-permitted collections; capability JWT with the query scope + X-Munarium-Uid; per-collection provenance envelopes; optional RAG completion with policy-gated model overrides"),
        (name = "reports", description = "Management plane: per-uid/session/runbook/collection usage, the uid-attributed audit trail, and model-spend rollups (mgmt role required)"),
    )
)]
pub struct ApiDoc;

pub fn doc() -> utoipa::openapi::OpenApi {
    ApiDoc::openapi()
}

#[cfg(test)]
mod tests {
    use crate::test_support::rust_sources::{is_cfg_test, production_files};
    use std::{collections::BTreeMap, fs, path::Path};
    use syn::visit::Visit;

    /// The types of one file that derive a schema.
    struct Schemas(Vec<String>);

    impl Schemas {
        fn add(&mut self, attrs: &[syn::Attribute], ident: &syn::Ident) {
            let mut derived = false;
            let mut name = ident.to_string();
            for attr in attrs {
                if attr.path().is_ident("derive") {
                    let _ = attr.parse_nested_meta(|meta| {
                        derived |= meta.path.segments.last().unwrap().ident == "ToSchema";
                        Ok(())
                    });
                } else if attr.path().is_ident("schema") {
                    // `as = Name` replaces the name of the type. No type uses
                    // another setting yet. Read it here when one does, so
                    // that it cannot hide an `as`.
                    attr.parse_nested_meta(|meta| {
                        if !meta.path.is_ident("as") {
                            return Err(meta.error("unknown setting of a schema type"));
                        }
                        let other: syn::Path = meta.value()?.parse()?;
                        name = other.segments.last().unwrap().ident.to_string();
                        Ok(())
                    })
                    .unwrap();
                }
            }
            if derived && !is_cfg_test(attrs) {
                // utoipa joins a generic type and its arguments with `_`, so
                // only such a use may have a name of this form.
                assert!(!name.contains('_'), "{name}: no _ in a schema name");
                self.0.push(name);
            }
        }
    }

    impl<'ast> Visit<'ast> for Schemas {
        fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
            if !is_cfg_test(&item.attrs) {
                syn::visit::visit_item_mod(self, item);
            }
        }
        fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
            self.add(&item.attrs, &item.ident);
        }
        fn visit_item_enum(&mut self, item: &'ast syn::ItemEnum) {
            self.add(&item.attrs, &item.ident);
        }
    }

    fn schemas(source: &str) -> Vec<String> {
        let mut found = Schemas(Vec::new());
        found.visit_file(&syn::parse_file(source).unwrap());
        found.0
    }

    /// Names that more than one type has, with their files.
    fn shared(types: &[(String, String)]) -> Vec<String> {
        let mut names: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
        for (file, name) in types {
            names.entry(name).or_default().push(file);
        }
        names
            .into_iter()
            .filter(|(_, files)| files.len() > 1)
            .map(|(name, files)| format!("{name}: {}", files.join(", ")))
            .collect()
    }

    /// The document has one place for each name, so the schema of one type
    /// would silently stand for the other.
    #[test]
    fn no_two_types_share_a_schema_name() {
        let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
        let mut types = Vec::new();
        for entry in fs::read_dir(crates).unwrap() {
            let root = entry.unwrap().path().join("src/lib.rs");
            if !root.is_file() {
                continue;
            }
            for file in production_files(&root) {
                let source = fs::read_to_string(&file).unwrap();
                let shown = file.strip_prefix(crates).unwrap().display().to_string();
                types.extend(schemas(&source).into_iter().map(|n| (shown.clone(), n)));
            }
        }
        // The reading finds the types: most schemas of the document are here.
        let document = serde_json::to_value(super::doc()).unwrap();
        let listed = document["components"]["schemas"].as_object().unwrap();
        let missing: Vec<_> = listed
            .keys()
            // `StatusCheck_Readiness` is a use of `StatusCheck`, and `Value`
            // is the type of serde_json.
            .filter(|name| *name != "Value")
            .filter(|name| !types.iter().any(|(_, t)| name.split('_').next() == Some(t)))
            .collect();
        assert!(missing.is_empty(), "schemas without a type: {missing:?}");
        let shared = shared(&types);
        assert!(shared.is_empty(), "{}", shared.join("\n"));
    }

    #[test]
    fn the_control_sees_a_shared_name() {
        let found = |source: &str| {
            let types = schemas(source).into_iter().map(|n| ("f".into(), n));
            shared(&types.collect::<Vec<_>>()).len()
        };
        let pair = |a: &str, b: &str| {
            format!("mod x {{ #[derive(ToSchema)] {a} }} mod y {{ #[derive(Debug, utoipa::ToSchema)] {b} }}")
        };
        assert_eq!(found(&pair("struct A;", "enum A {}")), 1);
        assert_eq!(found(&pair("struct A;", "#[schema(as = A)] struct B;")), 1);
        assert_eq!(found(&pair("struct A;", "#[schema(as = B)] struct A;")), 0);
        assert_eq!(found(&pair("struct A;", "struct B;")), 0);
        assert_eq!(
            found("struct A; mod x { #[derive(ToSchema)] struct A; } #[cfg(test)] mod t { #[derive(ToSchema)] struct A; }"),
            0
        );
    }
}
