// SPDX-License-Identifier: Apache-2.0
//! Questions and answers as messages. A field that is missing here would
//! change the order of the hits, so every value is written out.
use munarium_core::retrieval::{
    ContentDemotionRule, LexicalQueryPlan, PreparedSearchQuery, SearchHit,
};
use munarium_datastore::diagnostics::CandidateDiagnostics;
use munarium_datastore::documents::DocumentRestriction;
use munarium_retrieval::executor::ArtifactExecution;
use munarium_retrieval::holders::{IndexQuery, NamedArtifact};
use munarium_retrieval::shadow::PhaseLatency;
use munarium_search_wire::{v1, PROTOCOL};

pub(super) fn question(query: &IndexQuery) -> v1::QueryRequest {
    let prepared = &query.prepared;
    v1::QueryRequest {
        protocol: PROTOCOL,
        isolation_domain: query.isolation_domain.clone(),
        artifacts: named(&query.artifacts),
        lexical: prepared.lexical.as_ref().map(|plan| v1::LexicalPlan {
            original: plan.original.clone(),
            expanded: plan.expanded.clone(),
            expansion_weight: plan.expansion_weight,
            lexemes: plan.lexemes.clone(),
            demotions: plan
                .demotions
                .iter()
                .map(|rule| v1::Demotion {
                    contains: rule.contains.clone(),
                    lexical_multiplier: rule.lexical_multiplier,
                    vector_distance_penalty: rule.vector_distance_penalty,
                    match_mode: rule.match_mode.clone(),
                })
                .collect(),
            minimum_should_match: plan.minimum_should_match as u64,
            stop_term_fraction: plan.stop_term_fraction,
            policy_version: plan.policy_version,
        }),
        vector: prepared.embedding.as_deref().map(|values| v1::Vector {
            values: values.to_vec(),
        }),
        lexical_candidates: prepared.lexical_candidates,
        vector_candidates: prepared.vector_candidates,
        top_k: prepared.top_k as u64,
        rrf_k: prepared.rrf_k,
        filter: query.facts.as_ref().map(|facts| v1::Filter {
            path_prefixes: facts.path_prefixes.clone(),
            media_types: facts.media_types.clone(),
            document: facts
                .source
                .as_ref()
                .map(|(source_id, content_sha256)| v1::Document {
                    source_id: source_id.clone(),
                    content_sha256: content_sha256.clone(),
                }),
            date_from: facts.date_from.clone(),
            date_to: facts.date_to.clone(),
        }),
    }
}

pub(super) fn query(asked: v1::QueryRequest) -> IndexQuery {
    let prepared = PreparedSearchQuery {
        lexical: asked.lexical.map(|plan| LexicalQueryPlan {
            original: plan.original,
            expanded: plan.expanded,
            expansion_weight: plan.expansion_weight,
            lexemes: plan.lexemes,
            demotions: plan
                .demotions
                .into_iter()
                .map(|rule| ContentDemotionRule {
                    contains: rule.contains,
                    lexical_multiplier: rule.lexical_multiplier,
                    vector_distance_penalty: rule.vector_distance_penalty,
                    match_mode: rule.match_mode,
                })
                .collect(),
            minimum_should_match: size(plan.minimum_should_match),
            stop_term_fraction: plan.stop_term_fraction,
            policy_version: plan.policy_version,
        }),
        embedding: asked.vector.map(|vector| vector.values.into()),
        lexical_candidates: asked.lexical_candidates,
        vector_candidates: asked.vector_candidates,
        top_k: size(asked.top_k),
        rrf_k: asked.rrf_k,
    };
    IndexQuery {
        isolation_domain: asked.isolation_domain,
        artifacts: asked
            .artifacts
            .into_iter()
            .map(|artifact| NamedArtifact {
                index_version_id: artifact.index_version_id,
                artifact_id: artifact.artifact_id,
            })
            .collect(),
        prepared: std::sync::Arc::new(prepared),
        facts: asked.filter.map(|filter| DocumentRestriction {
            path_prefixes: filter.path_prefixes,
            media_types: filter.media_types,
            source: filter
                .document
                .map(|document| (document.source_id, document.content_sha256)),
            date_from: filter.date_from,
            date_to: filter.date_to,
        }),
    }
}

fn named(artifacts: &[NamedArtifact]) -> Vec<v1::Artifact> {
    artifacts
        .iter()
        .map(|artifact| v1::Artifact {
            index_version_id: artifact.index_version_id.clone(),
            artifact_id: artifact.artifact_id.clone(),
        })
        .collect()
}

pub(super) fn answer(artifacts: &[NamedArtifact], found: ArtifactExecution) -> v1::QueryReply {
    v1::QueryReply {
        artifacts: named(artifacts),
        hits: found
            .hits
            .into_iter()
            .map(|hit| v1::Hit {
                chunk_id: hit.chunk_id,
                source_id: hit.source_id,
                source_path: hit.source_path,
                source_content_hash: hit.source_content_hash,
                text: hit.text,
                score: hit.score,
                lexical_rank: hit.lexical_rank,
                vector_rank: hit.vector_rank,
                lexical_score: hit.lexical_score,
                vector_distance: hit.vector_distance,
                metadata: hit.metadata.map(|value| value.to_string()),
            })
            .collect(),
        lexical: found.latency.lexical_work.as_deref().map(work),
        vector: found.latency.vector_work.as_deref().map(work),
        lexical_ms: found.latency.lexical_ms,
        vector_ms: found.latency.vector_ms,
        fusion_ms: found.latency.fusion_ms,
    }
}

/// `None` if the answer is not for these artifacts or cannot be read.
pub(super) fn execution(
    asked: &[NamedArtifact],
    given: v1::QueryReply,
) -> Option<ArtifactExecution> {
    if given.artifacts != named(asked) {
        return None;
    }
    let mut hits = Vec::with_capacity(given.hits.len());
    for hit in given.hits {
        let metadata = match hit.metadata {
            Some(text) => Some(serde_json::from_str(&text).ok()?),
            None => None,
        };
        hits.push(SearchHit {
            chunk_id: hit.chunk_id,
            source_id: hit.source_id,
            source_path: hit.source_path,
            source_content_hash: hit.source_content_hash,
            text: hit.text,
            score: hit.score,
            lexical_rank: hit.lexical_rank,
            vector_rank: hit.vector_rank,
            lexical_score: hit.lexical_score,
            vector_distance: hit.vector_distance,
            metadata,
        });
    }
    Some(ArtifactExecution {
        artifact_id: asked.first()?.artifact_id.clone(),
        engine: String::new(),
        hits,
        latency: PhaseLatency {
            lexical_work: given.lexical.map(diagnostics).map(Box::new),
            vector_work: given.vector.map(diagnostics).map(Box::new),
            lexical_ms: given.lexical_ms,
            vector_ms: given.vector_ms,
            fusion_ms: given.fusion_ms,
            total_ms: 0.0,
        },
        admission: Vec::new(),
    })
}

fn work(done: &CandidateDiagnostics) -> v1::Work {
    let count = |n: Option<usize>| n.map(|n| n as u64);
    v1::Work {
        requested: done.requested as u64,
        candidate_limit: done.candidate_limit as u64,
        fetched: done.fetched as u64,
        accepted: done.accepted as u64,
        rejected: done.rejected as u64,
        distance_computations: count(done.distance_computations),
        visited: count(done.visited),
        refill_count: done.refill_count as u64,
        work_limit: count(done.work_limit),
        search_list: count(done.search_list),
        exhausted: done.exhausted,
    }
}

fn diagnostics(done: v1::Work) -> CandidateDiagnostics {
    CandidateDiagnostics {
        candidate_limit: size(done.candidate_limit),
        rejected: size(done.rejected),
        distance_computations: done.distance_computations.map(size),
        visited: done.visited.map(size),
        refill_count: size(done.refill_count),
        work_limit: done.work_limit.map(size),
        search_list: done.search_list.map(size),
        exhausted: done.exhausted,
        ..CandidateDiagnostics::returned(
            size(done.requested),
            size(done.fetched),
            size(done.accepted),
        )
    }
}

fn size(n: u64) -> usize {
    usize::try_from(n).unwrap_or(usize::MAX)
}
