// SPDX-License-Identifier: Apache-2.0
//! Bind compiled bounds to startup configuration and the caller's own settings.
//! With no collection, model or runbook in the request, report the fallback
//! and its scope. Never select an arbitrary policy on behalf of a caller.

use crate::config::{DocIntelConfig, PdfExtractionConfig};
use crate::error::ApiError;
use crate::state::AppState;
use axum::{extract::State, http::HeaderMap, Json};
use munarium_core::{KernelError, Result};
use munarium_limits::{Class, Limit, Scope};
use serde::Serialize;
use std::sync::Arc;
use utoipa::ToSchema;

#[derive(Serialize, ToSchema)]
pub(crate) struct LimitReport {
    pub limits: Vec<LimitRow>,
}

#[derive(Serialize, ToSchema)]
pub(crate) struct LimitRow {
    pub name: &'static str,
    pub description: &'static str,
    pub unit: &'static str,
    /// Null when the feature is inactive or requires explicit policy.
    pub value: Option<u64>,
    /// Issued capacity, including unspent grants on other replicas.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub used: Option<u64>,
    pub default: Option<u64>,
    pub minimum: u64,
    /// Null when no additional ceiling exists beyond the parser or platform.
    pub maximum: Option<u64>,
    /// What happens to a value outside the range: `refused`, `adjusted` to
    /// the nearest permitted value with a message, or `capped` by Server
    /// itself. `adjusted_until_1.8` and `accepted_until_1.8` still work with
    /// a notice and are refused starting with Server 1.8.
    pub out_of_range: &'static str,
    pub fixed: bool,
    pub class: &'static str,
    pub source: String,
    pub owner: &'static str,
    pub scope: &'static str,
}

#[utoipa::path(get, path = "/v1/limits", responses(
    (status = 200, body = LimitReport),
    (status = 401, description = "Authentication required"),
    (status = 403, description = "Static role required")
), tag = "settings")]
pub(crate) async fn get_limits(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> std::result::Result<Json<LimitReport>, ApiError> {
    let caller = crate::rest::auth_ctx(&state, &headers)?;
    if caller.disabled_mode {
        return Err(KernelError::Unauthenticated("limits require authentication".into()).into());
    }
    Ok(Json(report(&state, &caller.tenant_id).await?))
}

fn cache_size(state: &AppState, id: Limit) -> crate::memory_plan::CacheSize {
    match id {
        Limit::EvidenceCache => state.cache_sizes.evidence,
        Limit::ValidationCache => state.cache_sizes.validations,
        Limit::IndexMemory => state.cache_sizes.indexes,
        _ => state.cache_sizes.embeddings,
    }
}

pub(crate) async fn report(state: &AppState, tenant: &str) -> Result<LimitReport> {
    use Limit::*;
    let minute = state
        .quotas
        .usage(tenant, None, crate::quotas::MINUTE)
        .await?;
    let day = state.quotas.usage(tenant, None, crate::quotas::DAY).await?;
    let stored = state
        .quotas
        .usage(tenant, None, crate::quotas::STORED)
        .await?;
    let tokens = state.max_tokens.view(tenant).await?;
    let b = tokens.budgets;
    let vocabulary = if state.pg_pool().is_some() {
        Some(crate::vocabulary_api::settings(state, tenant).await?)
    } else {
        None
    };
    let legacy_vocabulary = match state.pg_pool() {
        Some(pool) => crate::replica_fleet::vocabulary_obstacle(&state.fleet, pool)
            .await?
            .is_some(),
        None => false,
    };
    let pdf = match state.extraction.pdf_extraction {
        PdfExtractionConfig::Inline => None,
        PdfExtractionConfig::Isolated(profile, _) => Some(profile),
    };
    let spool = state.spool_limits();
    let disk_share = state.spool_disk_share().await;
    let builder = crate::sizing::Builder::new(&state.memory);
    let set = |setting: crate::settings::Spec| std::env::var_os(setting.name).is_some();
    let memory_set = set(crate::settings::DATASTORE_DIRECT_PREPARATION_BYTES);
    let mcp = &state.mcp;
    let cfg = &state.config;
    let sizing = state.sizing.get();
    let (filter_values, filter_bytes) =
        crate::metadata_filter::limits().map_err(KernelError::InvalidInput)?;
    let evaluation_questions =
        crate::evaluations::most_questions().map_err(KernelError::InvalidInput)?;
    let limits = Limit::ALL
        .iter()
        .map(|&id| {
            let d = id.definition();
            let scope = match d.scope {
                Scope::Fixed => "fixed",
                Scope::Deployment => "deployment",
                Scope::Tenant => "tenant",
                Scope::Request => "request",
                Scope::Collection => "collection",
                Scope::Runbook => "runbook",
                Scope::Provider => "provider",
            };
            let mut source = match d.scope {
                Scope::Fixed => "fixed",
                Scope::Deployment => "environment",
                _ => "default",
            };
            let quota = match id {
                QuotaDay => Some(&day),
                QuotaStored => Some(&stored),
                QuotaRequests => Some(&minute),
                _ => None,
            };
            let value = match id {
                DownloadDisk => {
                    source = state.download_disk.source;
                    Some(state.download_disk.limit)
                }
                QuotaRequests | QuotaDay | QuotaStored => {
                    source = "tenant";
                    quota.and_then(|q| q.value).map(|v| v as u64)
                }
                RequestMemory => {
                    source = state.memory.source;
                    Some(state.memory.limit)
                }
                AuditMemory => {
                    source = state.audit_memory.source;
                    Some(state.audit_memory.limit)
                }
                IndexMemory if state.datastore_parts().is_none() => None,
                EmbeddingCache | EvidenceCache | ValidationCache | IndexMemory => {
                    let size = cache_size(state, id);
                    source = size.source;
                    Some(size.limit)
                }
                CacheText | CacheCoordinates => {
                    source = if state.extraction.larger_cache {
                        "deployment"
                    } else {
                        "upgrade"
                    };
                    Some(id.cache_bound(state.extraction.larger_cache))
                }
                VocabularyGroups | VocabularyPhrases if legacy_vocabulary => {
                    source = "replica_fleet";
                    Some(if id == VocabularyGroups {
                        crate::vocabulary_api::LEGACY_GROUPS
                    } else {
                        crate::vocabulary_api::LEGACY_PHRASES
                    })
                }
                OcrPages => {
                    source = if state.extraction.larger_workers {
                        "default"
                    } else {
                        "upgrade"
                    };
                    Some(id.worker_default(state.extraction.larger_workers))
                }
                PdfMemory => pdf.map(|p| p.memory_bytes),
                PdfCpu => pdf.map(|p| p.cpu_seconds),
                PdfWall => pdf.map(|p| u64::try_from(p.wall_clock.as_millis()).unwrap_or(u64::MAX)),
                PdfOutput => pdf.map(|p| p.max_output_bytes as u64),
                PdfWorkers => pdf.map(|p| p.max_concurrent as u64),
                DocIntel => match &cfg.doc_intel {
                    DocIntelConfig::None => None,
                    DocIntelConfig::Azure { max_bytes, .. } => Some(*max_bytes as u64),
                },
                BuildSources => {
                    if !set(crate::settings::DATASTORE_DIRECT_SPOOL_SOURCES) {
                        source = builder.sources(memory_set).1;
                    }
                    spool.map(|p| p.0 as u64)
                }
                BuildMemory => {
                    if !memory_set {
                        source = builder.memory().1;
                    }
                    spool.map(|p| p.1 as u64)
                }
                BuildDisk => {
                    let share = match set(crate::settings::DATASTORE_DIRECT_SPOOL_BYTES) {
                        true => None,
                        false => {
                            source = disk_share.map_or("default", |_| "free_disk");
                            disk_share
                        }
                    };
                    share.or(spool.map(|p| p.2))
                }
                GeneratedGroups | SampleDocuments | SampleDocumentChars => {
                    vocabulary.as_ref().map(|v| {
                        if v.revision > 0 {
                            source = "tenant";
                        }
                        (match id {
                            GeneratedGroups => v.max_groups,
                            SampleDocuments => v.sampling.document_count,
                            _ => v.sampling.characters_per_document,
                        }) as u64
                    })
                }
                TurnTokens => Some(b.turn_completion.into()),
                ExpansionTokens => Some(b.query_expansion.into()),
                CompleteTokens => Some(b.complete_default.into()),
                HealthTokens => Some(b.healthai_probe.into()),
                ClassifierTokens => Some(b.hierarchy_classifier.into()),
                IntentTokens => Some(b.hierarchy_intent.into()),
                AdvisoryTokens => Some(b.runbook_advisory.into()),
                AuthoringTokens => Some(b.authoring_assist.into()),
                InferenceCalls => Some(state.inference_concurrency as u64),
                McpOutput => Some(mcp.settings.result_max_bytes as u64),
                McpInput => Some(mcp.settings.input_max_bytes as u64),
                CodeWaiting | CodeTenant | CodeToken | CodeWaitMs | CodeConnections => {
                    #[cfg(feature = "code-mode")]
                    let configured = mcp.settings.compute.as_ref().map(|c| match id {
                        CodeWaiting => {
                            c.queue.current.borrow().map_or(c.queue.waiting, |v| v.0) as u64
                        }
                        CodeTenant => {
                            c.queue.current.borrow().map_or(c.queue.tenant, |v| v.1) as u64
                        }
                        CodeToken => c.queue.current.borrow().map_or(c.queue.token, |v| v.2) as u64,
                        CodeConnections => u64::from(c.queue.connections),
                        _ => c.queue.current.borrow().map_or(c.queue.wait_ms, |v| v.3) as u64,
                    });
                    #[cfg(not(feature = "code-mode"))]
                    let configured = None;
                    configured
                }
                CodeRows | CodeBytes => {
                    #[cfg(feature = "code-mode")]
                    let large = mcp.settings.compute.as_ref().map(|c| c.large);
                    #[cfg(not(feature = "code-mode"))]
                    let large = None;
                    large.map(|large| if large { id.max() } else { d.default })
                }
                WholeTableTimeout => Some(mcp.settings.whole_table_reads_timeout_secs),
                FilterValues => Some(filter_values as u64),
                FilterValueBytes => Some(filter_bytes as u64),
                AuditBytes => Some(state.audit_bytes as u64),
                RequestIdle => Some(state.request_idle.as_secs()),
                DocumentBytes => Some(state.document_limit()),
                BulkSessionDocuments => Some(state.bulk_session_documents),
                AnswerSources => Some(state.answer_limits.sources),
                AnswerSourceBytes => Some(state.answer_limits.source_bytes),
                AnswerCitations => Some(state.answer_limits.citations),
                AnswerBytes => Some(state.answer_limits.bytes),
                EvaluationQuestions => Some(evaluation_questions),
                CertifiedRecords => Some(state.curation.certified_max_records as u64),
                CurationRecords => Some(state.curation.max_records as u64),
                CurationText => Some(state.curation.text_bytes as u64),
                CurationRecord => Some(state.curation.record_bytes as u64),
                McpRequests => {
                    if mcp.settings.max_concurrency == 0 {
                        source = "ordinary_slots";
                    }
                    Some(mcp.slot_capacity as u64)
                }
                OrdinaryRequests => {
                    source = "plane_minus_reserve";
                    Some(state.admission.rest.config.ordinary() as u64)
                }
                ControlReserve => Some(state.admission.rest.config.control_reserve as u64),
                HeavyRequests => Some(state.admission.rest.config.heavy_limit as u64),
                PlaneRequests => {
                    source = sizing.map_or(source, |s| s.requests_source);
                    Some(state.admission.rest.config.ceiling as u64)
                }
                TokenTtl => Some(cfg.token_ttl_secs),
                DatabaseConnections => {
                    let plan = sizing.and_then(|s| s.database.as_ref());
                    source = plan.map_or(source, |plan| plan.pool_source);
                    // The deployment limit covers requests and seals together.
                    let seals = plan
                        .and_then(|p| {
                            p.other_connections
                                .iter()
                                .find(|c| c.part == "compute_seals")
                        })
                        .map_or(0, |c| c.connections);
                    state.pg_pool().map(|_| u64::from(cfg.db_max_conns + seals))
                }
                QueryTokens | SelectedCollections => {
                    source = "explicit_policy";
                    None
                }
                _ => id.fallback(),
            };
            if d.name.starts_with("tokens.") {
                source = &tokens.source;
            }
            if value.is_none() && source != "explicit_policy" {
                source = "inactive";
            }
            LimitRow {
                name: d.name,
                unit: d.unit,
                description: d.description,
                value,
                used: quota.filter(|_| value.is_some()).map(|q| q.used as u64),
                default: if id == Limit::RequestMemory {
                    Some(state.memory.default)
                } else if id == Limit::AuditMemory {
                    Some(state.audit_memory.default)
                } else if matches!(
                    id,
                    EmbeddingCache | EvidenceCache | ValidationCache | IndexMemory
                ) {
                    Some(cache_size(state, id).default)
                } else if id == Limit::PdfWorkers {
                    Some(state.extraction.worker_default as u64)
                } else if id == Limit::BuildMemory {
                    Some(builder.memory().0 as u64)
                } else if id == Limit::BuildSources {
                    Some(builder.sources(memory_set).0 as u64)
                } else if id == Limit::BuildDisk {
                    disk_share.or(id.fallback())
                } else {
                    id.fallback()
                },
                minimum: match id {
                    BuildMemory => d.minimum * spool.map_or(1, |s| s.0 as u64),
                    _ => d.minimum,
                },
                maximum: match id {
                    CacheText | CacheCoordinates | OcrPages => value,
                    VocabularyGroups | VocabularyPhrases if legacy_vocabulary => value,
                    BuildMemory if spool.is_some() => {
                        Some(id.max().min(state.memory.build_limit()))
                    }
                    CurationText => Some(state.curation.record_bytes as u64),
                    ControlReserve => Some((state.admission.rest.config.ceiling - 1) as u64),
                    HeavyRequests => Some(state.admission.rest.config.ordinary() as u64),
                    _ => d.maximum,
                },
                out_of_range: id.out_of_range().text(),
                fixed: d.scope == Scope::Fixed,
                source: source.into(),
                scope,
                owner: if quota.is_some() {
                    "deployment operator"
                } else {
                    d.scope.owner()
                },
                class: match d.class {
                    Class::Acceptance => "request_acceptance",
                    Class::Spending => "spending",
                    Class::Identity => "identity",
                    Class::Answer => "answer",
                    Class::SharedResource => "shared_resource",
                },
            }
        })
        .collect();
    Ok(LimitReport { limits })
}
