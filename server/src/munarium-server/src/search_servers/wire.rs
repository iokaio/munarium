// SPDX-License-Identifier: Apache-2.0
//! Questions and answers as messages. A field that is missing here would
//! change the order of the hits, so every value is written out.
use munarium_core::retrieval::{
    ContentDemotionRule, LexicalQueryPlan, PreparedSearchQuery, SearchHit,
};
use munarium_datastore::diagnostics::{CandidateBatch, CandidateDiagnostics};
use munarium_datastore::documents::DocumentRestriction;
use munarium_datastore::lexical::Statistics;
use munarium_datastore::parts::{FoundWords, Scored};
use munarium_datastore::records::ChunkRecord;
use munarium_datastore::vector::Candidate;
use munarium_retrieval::executor::ArtifactExecution;
use munarium_retrieval::groups::{Found, Given, PartAnswer, Step};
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
        division: query.division.clone(),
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
        division: asked.division,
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
            .zip(found.hit_parts)
            .map(|(hit, part)| v1::Hit {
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
                part: part as u32,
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
    let mut hit_parts = Vec::with_capacity(given.hits.len());
    for hit in given.hits {
        hit_parts.push(Some(hit.part as usize).filter(|at| *at < asked.len())?);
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
        artifacts: asked.to_vec(),
        hit_parts,
        admission: Vec::new(),
    })
}

/// A step, with the values of the question that it needs.
pub(super) fn part_question(query: &IndexQuery, step: &Step) -> v1::PartRequest {
    use v1::part_request::Step as Wire;
    let mut question = question(query);
    let step = match step {
        Step::Figures => {
            (question.vector, question.filter) = (None, None);
            Wire::Figures(v1::Nothing {})
        }
        Step::Find(known) => Wire::Find(v1::Find {
            figures: known.clone().map(figures),
        }),
        Step::Read(ids) => {
            (question.lexical, question.vector, question.filter) = (None, None, None);
            Wire::Read(v1::Read {
                chunk_ids: ids.clone(),
            })
        }
    };
    v1::PartRequest {
        question: Some(question),
        step: Some(step),
    }
}

pub(super) fn step(asked: v1::part_request::Step) -> Step {
    use v1::part_request::Step as Wire;
    match asked {
        Wire::Figures(_) => Step::Figures,
        Wire::Find(find) => Step::Find(find.figures.map(statistics)),
        Wire::Read(read) => Step::Read(read.chunk_ids),
    }
}

pub(super) fn part_answer(answer: PartAnswer) -> v1::PartReply {
    use v1::part_reply::Given as Wire;
    let given = match answer.given {
        Given::Figures(given) => Wire::Figures(figures(given)),
        Given::OtherWords => Wire::OtherWords(v1::Nothing {}),
        Given::Found(found) => Wire::Found(v1::Found {
            words: found.words.map(|words| v1::FoundWords {
                passages: words
                    .passages
                    .into_iter()
                    .map(|one| v1::Scored {
                        chunk_id: one.chunk_id,
                        score: one.score,
                        factor: one.factor,
                    })
                    .collect(),
                asked: words.asked as u64,
                found: words.found as u64,
            }),
            nearest: found.nearest.map(|near| v1::Nearest {
                work: Some(work(&near.diagnostics)),
                passages: near
                    .candidates
                    .into_iter()
                    .map(|one| v1::Near {
                        chunk_id: one.chunk_id,
                        distance: one.score,
                    })
                    .collect(),
            }),
            lexical_ms: found.lexical_ms,
            vector_ms: found.vector_ms,
        }),
        Given::Passages(passages) => Wire::Read(v1::Passages {
            passages: passages
                .into_iter()
                .map(|found| match found {
                    None => v1::Passage::default(),
                    Some((place, record)) => v1::Passage {
                        place: place as u32,
                        record: Some(v1::Record {
                            chunk_id: record.chunk_id,
                            source_id: record.source_id,
                            source_path: record.source_path,
                            node_id: record.node_id,
                            ordinal: record.ordinal,
                            text: record.text,
                            text_sha256: record.text_sha256,
                            metadata: record.metadata.into_iter().collect(),
                        }),
                    },
                })
                .collect(),
        }),
    };
    v1::PartReply {
        places: answer.places.into_iter().map(|at| at as u32).collect(),
        reading: answer.reading,
        passages: answer.passages,
        given: Some(given),
    }
}

/// `None` if the answer cannot be read.
pub(super) fn part(asked: &[NamedArtifact], given: v1::PartReply) -> Option<PartAnswer> {
    use v1::part_reply::Given as Wire;
    let place = |at: u32| Some(at as usize).filter(|at| *at < asked.len());
    let places = given.places.into_iter().map(place).collect::<Option<_>>()?;
    let answer = match given.given? {
        Wire::Figures(given) => Given::Figures(statistics(given)),
        Wire::OtherWords(_) => Given::OtherWords,
        Wire::Found(found) => Given::Found(Found {
            words: found.words.map(|words| FoundWords {
                passages: words
                    .passages
                    .into_iter()
                    .map(|one| Scored {
                        chunk_id: one.chunk_id,
                        score: one.score,
                        factor: one.factor,
                    })
                    .collect(),
                asked: size(words.asked),
                found: size(words.found),
            }),
            nearest: match found.nearest {
                None => None,
                Some(near) => Some(CandidateBatch {
                    diagnostics: diagnostics(near.work?),
                    candidates: near
                        .passages
                        .into_iter()
                        .map(|one| Candidate {
                            chunk_id: one.chunk_id,
                            score: one.distance,
                        })
                        .collect(),
                }),
            },
            lexical_ms: found.lexical_ms,
            vector_ms: found.vector_ms,
        }),
        Wire::Read(read) => {
            let mut passages = Vec::with_capacity(read.passages.len());
            for passage in read.passages {
                let at = place(passage.place)?;
                passages.push(passage.record.map(|record| {
                    let record = ChunkRecord {
                        chunk_id: record.chunk_id,
                        source_id: record.source_id,
                        source_path: record.source_path,
                        node_id: record.node_id,
                        ordinal: record.ordinal,
                        text: record.text,
                        text_sha256: record.text_sha256,
                        metadata: record.metadata.into_iter().collect(),
                    };
                    (at, record)
                }));
            }
            Given::Passages(passages)
        }
    };
    Some(PartAnswer {
        places,
        reading: given.reading,
        passages: given.passages,
        given: answer,
    })
}

fn figures(of: Statistics) -> v1::Figures {
    v1::Figures {
        passages: of.passages,
        tokens: of.tokens,
        doc_freq: of.doc_freq,
    }
}

fn statistics(of: v1::Figures) -> Statistics {
    Statistics {
        passages: of.passages,
        tokens: of.tokens,
        doc_freq: of.doc_freq,
    }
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
