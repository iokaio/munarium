// SPDX-License-Identifier: Apache-2.0
//! Inference stages at the retrieval coordinator (ClearView IR-0, IR-2,
//! IR-3, I1).
//!
//! The v1.4 path is unchanged and remains the default: a [`Retrieval`] with
//! no governor, or a collection the governor reports as unenrolled, searches
//! exactly as before. For an enrolled collection the governor supplies a
//! [`CollectionPlan`] and the coordinator applies it:
//!
//! 1. **Embedding.** When the index being read is a semantic index, the query
//!    is embedded through the plan's endpoint in that index's space and the
//!    vector leg runs over the companion vectors. A hash index (the prior
//!    approved index after a rollback, or a pinned historical one) is read
//!    with its own hash embedder: an index is always read in its own space.
//! 2. **Reranking** (single-collection reads). The head of the fused list is
//!    reordered by the endpoint's relevance order. Permutation only, all or
//!    nothing, and the stage receipt records what ran.
//! 3. **Policy (I1).** A stage that cannot run is a typed refusal under
//!    `require`, the default. Only an explicit `prefer` permits the stage's
//!    disclosed fallback: lexical-only search for the embedder, the original
//!    fused order for the reranker. Authorization and evidence checks run
//!    unchanged on every path; a fallback never widens what a caller sees.
//! 4. **Shadow.** Explicitly authorized shadow comparisons run after the
//!    served result is fixed, in their own task, and can only write their own
//!    comparison record.
//!
//! Admission, budgets, attribution and transport belong to the endpoint
//! implementation the governor hands out; this module never sees a
//! credential, an address or a tenant budget.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use munarium_core::inference::{
    blend_normalized, normalize, permute_prefix, refusal, EmbedCall, FailureKind,
    InferenceEndpoint, InferenceFailure, RerankCall, Stage, StagePolicy,
};
use munarium_core::retrieval::{PreparedSearchQuery, SearchHit, SearchResult};
use munarium_core::{KernelError, Result};

use crate::build_metrics::{IndexBuildKind, IndexBuildPhase, IndexBuildTimer};
use crate::decisions::IndexDecision;
use munarium_retrieval_pg::semantic::{SemanticQuery, SemanticSpace};
use munarium_store_pg::search_deadline as limit;

/// Whether a read is one collection's own result or one member of a fan-out
/// whose results are merged afterwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadKind {
    /// The hits are the response (`POST /v1/search`, v1.2 search, answers).
    Single,
    /// The hits are merged with other collections' by raw leg scores, which a
    /// per-collection reorder cannot survive. The reranking stage is reported
    /// as not applicable for this read kind and is never charged.
    FanOut,
}

/// An endpoint, or the reason the stage cannot reach one.
pub type StageEndpoint = std::result::Result<Arc<dyn InferenceEndpoint>, InferenceFailure>;

/// A configured embedding stage.
#[derive(Clone)]
pub struct EmbeddingStage {
    pub policy: StagePolicy,
    pub endpoint: StageEndpoint,
    /// The payer and processing identity (bound configuration, its budgets
    /// and the binding's placement requirement), opaque to the coordinator.
    /// A multi-collection read shares one query embedding only between
    /// stages whose bindings, spaces and inputs are all equal.
    pub binding: String,
    pub model: String,
    /// The semantic space the binding defines. A semantic index is read only
    /// when its recorded identity equals this one.
    pub space: SemanticSpace,
    pub query_instruction: String,
    pub passage_instruction: String,
}

/// A configured reranking stage.
#[derive(Clone)]
pub struct RerankStage {
    pub policy: StagePolicy,
    pub endpoint: StageEndpoint,
    /// The payer and processing identity, as on [`EmbeddingStage::binding`].
    /// A multi-collection read reranks members in one group only when their
    /// bindings are equal.
    pub binding: String,
    pub model: String,
    /// The candidate cap: at most this many head candidates are scored.
    pub max_candidates: usize,
    /// A candidate passage longer than this is a refusal, never truncated.
    pub max_document_bytes: usize,
    /// The binding's rerank instruction (hub ADR 0029: Server applies it,
    /// the endpoint applies none). `None` sends the query unchanged.
    pub instruction: Option<String>,
}

impl RerankStage {
    /// The stage identity a receipt records: see [`rerank_identity`].
    pub fn identity(&self) -> String {
        rerank_identity(&self.model, self.instruction.as_deref())
    }
}

/// The `query` a reranking stage sends. With an instruction it is the
/// Qwen3-Reranker card's query part, `<Instruct>: {instruction}\n<Query>:
/// {query}`; the endpoint's fixed template supplies the system prompt, the
/// role markers and `\n<Document>: `. Without one the query is unchanged,
/// exactly as before the setting existed.
pub fn rerank_query(instruction: Option<&str>, query: &str) -> String {
    match instruction {
        Some(instruction) => format!("<Instruct>: {instruction}\n<Query>: {query}"),
        None => query.to_string(),
    }
}

/// The reranking stage's identity: the model name alone when no instruction
/// is configured (the Phase 6 identity, unchanged), otherwise the model name
/// with a digest of the instruction, so a receipt shows which instruction
/// shaped the order without carrying its text.
pub fn rerank_identity(model: &str, instruction: Option<&str>) -> String {
    match instruction {
        Some(instruction) => format!("{model}#instruct-{}", fingerprint(instruction)),
        None => model.to_string(),
    }
}

/// Explicitly authorized shadow work for one collection. The endpoints here
/// are metered as shadow work.
#[derive(Clone, Default)]
pub struct ShadowPlan {
    /// Rerank the served head in shadow (when reranking is not serving).
    pub rerank: Option<RerankStage>,
    /// Search this candidate semantic index in shadow (when it is not the
    /// index being served).
    pub semantic_index: Option<(String, EmbeddingStage)>,
}

/// What an enrolled read must do, from the collection's binding.
#[derive(Clone)]
pub struct CollectionPlan {
    /// The binding revision; recorded with every fallback and refusal.
    pub policy_revision: u64,
    /// One deadline for the whole read's stages: queueing, attempts and
    /// delivery.
    pub timeout: Duration,
    pub embedding: Option<EmbeddingStage>,
    pub rerank: Option<RerankStage>,
    pub shadow: ShadowPlan,
    pub recorder: Arc<dyn InferenceRecorder>,
}

/// Supplies plans. Implemented by Server from the binding table; a
/// collection with no binding is `None` and keeps the v1.4 path.
#[async_trait::async_trait]
pub trait InferenceGovernor: Send + Sync {
    async fn plan(&self, collection_id: &str, caller: &str) -> Result<Option<CollectionPlan>>;
}

/// A stage that did not apply on a governed read (I1).
#[derive(Debug, Clone)]
pub struct StageEvent {
    pub collection_id: String,
    pub stage: Stage,
    pub policy: StagePolicy,
    pub policy_revision: u64,
    /// `fallback` (prefer) or `refused` (require).
    pub outcome: &'static str,
    pub failure: InferenceFailure,
}

/// One shadow comparison. Chunk identities only; the query is a fingerprint.
#[derive(Debug, Clone)]
pub struct ShadowComparison {
    pub collection_id: String,
    /// `rerank` or `semantic_index`.
    pub kind: &'static str,
    pub query_fingerprint: String,
    pub served_index_id: String,
    pub candidate_index_id: Option<String>,
    /// `compared` or `failed`.
    pub outcome: &'static str,
    pub reason: Option<&'static str>,
    pub k: u32,
    pub overlap_at_k: Option<u32>,
    pub top1_agrees: Option<bool>,
    pub moved_positions: Option<u32>,
}

/// Durable records of governed reads. Failures to record are the
/// implementation's to log; they never change a served result.
#[async_trait::async_trait]
pub trait InferenceRecorder: Send + Sync {
    async fn stage_event(&self, event: StageEvent);
    async fn shadow(&self, comparison: ShadowComparison);
}

/// The receipt of one configured stage on one read (R1 disclosure).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StageReceipt {
    /// Only the retrieval-stage query used a prefix. Documents stay whole.
    pub query_shortened: bool,
    pub stage: Stage,
    pub policy: StagePolicy,
    pub policy_revision: u64,
    /// True only when the stage's output shaped the served result.
    pub applied: bool,
    /// `ready` when it ran; otherwise the failure's diagnostic state, or
    /// `not_applicable`.
    pub state: &'static str,
    /// A content-free reason when the stage did not apply.
    pub reason: Option<&'static str>,
    /// The disclosed fallback that served instead (`lexical_only` or
    /// `fused_order`), only under `prefer`.
    pub fallback: Option<&'static str>,
    /// The stage identity: the semantic space, or the reranking model.
    pub identity: Option<String>,
    /// Candidates the reranker scored.
    pub scored: Option<u64>,
    /// The collection the receipt is for, on a multi-collection read only.
    /// `None` on a single-collection read, whose response is that
    /// collection's.
    pub collection: Option<String>,
}

fn failed(kind: FailureKind, reason: &'static str) -> InferenceFailure {
    InferenceFailure::new(kind, reason)
}

fn check_deadline(deadline: Instant) -> std::result::Result<(), InferenceFailure> {
    if Instant::now() >= deadline {
        Err(failed(FailureKind::DeadlineExceeded, "deadline"))
    } else {
        Ok(())
    }
}

/// The limits on one semantic build batch and its endpoint call.
#[derive(Debug, Clone, Copy)]
pub struct SemanticBuildLimits {
    pub max_batch: usize,
    pub max_request_bytes: usize,
    pub batch_timeout: Duration,
}

/// One serial build request and the slot for each chunk in its pending prefix.
struct PassageBatch {
    inputs: Vec<String>,
    input_for_chunk: Vec<usize>,
}

impl PassageBatch {
    /// Match the compact `{model, input}` JSON body serialized by
    /// `OpenAiCompatibleEndpoint::embed`. If that body changes, update the
    /// envelope and input accounting together.
    fn pack(
        pending: &[(String, String)],
        model: &str,
        prefix: &str,
        max_request_bytes: usize,
    ) -> std::result::Result<Self, InferenceFailure> {
        let mut inputs = Vec::new();
        let mut input_for_chunk = Vec::with_capacity(pending.len());
        // A fixed prefix within this batch makes equality of the source text
        // equivalent to equality of the exact prefixed input.
        let mut slots = HashMap::new();
        let envelope = serde_json::json!({"model": model, "input": []});
        let mut bytes = serde_json::to_vec(&envelope)
            .map_err(|_| InferenceFailure::invalid("unencodable_request"))?
            .len();
        for (_, text) in pending {
            if let Some(&slot) = slots.get(text.as_str()) {
                input_for_chunk.push(slot);
                continue;
            }
            let input = format!("{prefix}{text}");
            // Count the actual JSON escaping, plus the comma after prior inputs.
            let encoded_bytes = serde_json::to_vec(&input)
                .map_err(|_| InferenceFailure::invalid("unencodable_request"))?
                .len();
            let next_bytes = bytes + encoded_bytes + usize::from(!inputs.is_empty());
            if next_bytes > max_request_bytes {
                if inputs.is_empty() {
                    return Err(failed(FailureKind::InputTooLarge, "request_bytes"));
                }
                break;
            }
            bytes = next_bytes;
            let slot = inputs.len();
            slots.insert(text.as_str(), slot);
            input_for_chunk.push(slot);
            inputs.push(input);
        }
        Ok(Self {
            inputs,
            input_for_chunk,
        })
    }
}

/// The query texts to embed, with the stage's instruction, and the blend
/// weight: the semantic counterpart of the hash embedder's original/expanded
/// blend. One input when the expansion is off, unchanged or full.
fn query_inputs(prepared: &PreparedSearchQuery, instruction: &str) -> (Vec<String>, f32) {
    let (original, expanded, weight) = match &prepared.lexical {
        Some(plan) => (
            plan.original.as_str(),
            plan.expanded.as_str(),
            plan.expansion_weight.clamp(0.0, 1.0) as f32,
        ),
        None => ("", "", 0.0),
    };
    let with = |t: &str| format!("{instruction}{t}");
    if weight <= 0.0 || original == expanded {
        (vec![with(original)], 0.0)
    } else if weight >= 1.0 {
        (vec![with(expanded)], 0.0)
    } else {
        (vec![with(original), with(expanded)], weight)
    }
}

/// Return the largest common byte budget for all query variants. Preserve
/// UTF-8, endpoint instructions, and whole documents. If even a nonempty
/// prefix cannot fit, retain the endpoint's normal refusal.
fn fit_inputs(
    inputs: &mut [String],
    instruction_bytes: usize,
    limit: usize,
    encoded_bytes: impl Fn(&[String]) -> usize,
) -> bool {
    if encoded_bytes(inputs) <= limit {
        return false;
    }
    let mut high = inputs.iter().map(String::len).max().unwrap_or_default();
    let mut low = instruction_bytes;
    let mut best = None;
    while high.saturating_sub(low) > 1 {
        let mid = low + (high - low) / 2;
        let trial: Vec<_> = inputs
            .iter()
            .map(|text| text[..text.floor_char_boundary(mid)].to_owned())
            .collect();
        if encoded_bytes(&trial) <= limit {
            low = mid;
            best = Some(trial);
        } else {
            high = mid;
        }
    }
    if let Some(fit) = best.filter(|values| values.iter().all(|v| v.len() > instruction_bytes)) {
        inputs.clone_from_slice(&fit);
        true
    } else {
        false
    }
}

fn stage_inputs(
    stage: &EmbeddingStage,
    prepared: &PreparedSearchQuery,
) -> (Vec<String>, f32, bool) {
    let (mut inputs, weight) = query_inputs(prepared, &stage.query_instruction);
    let shortened = stage
        .endpoint
        .as_ref()
        .ok()
        .and_then(|e| e.query_request_bytes())
        .is_some_and(|limit| {
            fit_inputs(
                &mut inputs,
                stage.query_instruction.len(),
                limit,
                |values| {
                    serde_json::json!({"model":stage.model,"input":values})
                        .to_string()
                        .len()
                },
            )
        });
    (inputs, weight, shortened)
}

/// Embed a query in a stage's space, normalized.
pub async fn embed_query(
    stage: &EmbeddingStage,
    prepared: &PreparedSearchQuery,
    deadline: Instant,
) -> std::result::Result<Vec<f32>, InferenceFailure> {
    check_deadline(deadline)?;
    let endpoint = stage.endpoint.as_ref().map_err(|f| *f)?;
    let (inputs, weight, _) = stage_inputs(stage, prepared);
    embed_inputs(endpoint.as_ref(), stage, &inputs, weight, deadline).await
}

/// One query embedding call for prepared inputs, blended and normalized.
async fn embed_inputs(
    endpoint: &dyn InferenceEndpoint,
    stage: &EmbeddingStage,
    inputs: &[String],
    weight: f32,
    deadline: Instant,
) -> std::result::Result<Vec<f32>, InferenceFailure> {
    check_deadline(deadline)?;
    let reply = endpoint
        .embed(EmbedCall {
            model: &stage.model,
            inputs,
            dimensions: stage.space.dimensions,
            deadline,
        })
        .await?;
    let mut vectors = reply.vectors.into_iter();
    let first = vectors
        .next()
        .ok_or(InferenceFailure::invalid("count_mismatch"))?;
    Ok(match vectors.next() {
        Some(second) => blend_normalized(&first, &second, weight),
        None => {
            let mut v = first;
            normalize(&mut v);
            v
        }
    })
}

struct RerankOutcome {
    order: std::result::Result<Vec<usize>, InferenceFailure>,
    query_shortened: bool,
}

/// Keep the query receipt even when a preferred stage falls back.
async fn rerank_order(
    stage: &RerankStage,
    query: &str,
    hits: &[SearchHit],
    deadline: Instant,
) -> RerankOutcome {
    let mut query_shortened = false;
    let order = async {
        check_deadline(deadline)?;
        let endpoint = stage.endpoint.as_ref().map_err(|f| *f)?;
        let n = hits.len().min(stage.max_candidates);
        let documents: Vec<String> = hits[..n].iter().map(|h| h.text.clone()).collect();
        if documents.iter().any(|d| d.len() > stage.max_document_bytes) {
            return Err(failed(FailureKind::InputTooLarge, "document_bytes"));
        }
        let mut text = rerank_query(stage.instruction.as_deref(), query);
        let instruction = text.len() - query.len();
        query_shortened = endpoint.query_request_bytes().is_some_and(|limit| {
            // Documents are invariant through the prefix search. Encode them once.
            let framing = serde_json::json!({"model":stage.model,"query":"","documents":documents})
                .to_string()
                .len()
                - 2;
            fit_inputs(
                std::slice::from_mut(&mut text),
                instruction,
                limit,
                |inputs| {
                    framing
                        + serde_json::Value::String(inputs[0].clone())
                            .to_string()
                            .len()
                },
            )
        });
        let query = text;
        let reply = endpoint
            .rerank(RerankCall {
                model: &stage.model,
                query: &query,
                documents: &documents,
                deadline,
            })
            .await?;
        if reply.order.len() != n {
            return Err(InferenceFailure::invalid("count_mismatch"));
        }
        Ok(reply.order)
    }
    .await;
    RerankOutcome {
        order,
        query_shortened,
    }
}

/// Reorder a result by a validated order and keep its envelope in step.
/// Every hit, score and citation identity is preserved.
fn apply_order(result: &mut SearchResult, order: &[usize]) -> bool {
    let hits = std::mem::take(&mut result.hits);
    match permute_prefix(hits.clone(), order) {
        Some(reordered) => {
            result.envelope.chunk_ids = reordered.iter().map(|h| h.chunk_id.clone()).collect();
            result.hits = reordered;
            true
        }
        None => {
            result.hits = hits;
            false
        }
    }
}

fn not_applicable(
    stage: Stage,
    policy: StagePolicy,
    revision: u64,
    reason: &'static str,
) -> StageReceipt {
    StageReceipt {
        query_shortened: false,
        stage,
        policy,
        policy_revision: revision,
        applied: false,
        state: "not_applicable",
        reason: Some(reason),
        fallback: None,
        identity: None,
        scored: None,
        collection: None,
    }
}

fn fingerprint(query: &str) -> String {
    use sha2::Digest as _;
    hex::encode(&sha2::Sha256::digest(query.as_bytes())[..16])
}

/// A validated request restriction. Publication identity is supplied only by
/// the authorized governance snapshot, never by an untrusted source selector.
#[derive(Clone, Default, Debug)]
pub struct DocumentFilter {
    pub prefixes: Vec<String>,
    pub media_types: Vec<String>,
    pub publication: Option<(String, String)>,
    /// Stated document dates. A document without one cannot match a range.
    pub dates: Option<munarium_retrieval_pg::DocumentDates>,
}

impl crate::Retrieval {
    /// Resolve metadata once against the exact version used by every leg.
    pub async fn search_documents(
        &self,
        collection: &str,
        prepared: &PreparedSearchQuery,
        pin: Option<&str>,
        read: Option<&FanOutRead>,
        filter: Option<&DocumentFilter>,
    ) -> Result<(SearchResult, crate::SearchExecution)> {
        let kind = if read.is_some() {
            ReadKind::FanOut
        } else {
            ReadKind::Single
        };
        let Some(filter) = filter else {
            return self
                .search_governed(collection, prepared, pin, kind, read)
                .await;
        };
        if pin.is_none() {
            self.pg
                .assert_scope_readable("collection", collection)
                .await?;
        }
        let (version, _) = self.pg.resolve_index_version(collection, pin).await?;
        self.search_filtered(collection, prepared, &version, kind, read, filter, None)
            .await
    }

    /// [`Self::search_documents`] with the decisions that
    /// [`Self::search_decisions`] read for this request. A read that waits for
    /// an inference endpoint reads the retention of its version again.
    pub async fn search_decided(
        &self,
        collection: &str,
        prepared: &PreparedSearchQuery,
        pin: Option<&str>,
        read: Option<&FanOutRead>,
        decided: &IndexDecision,
        filter: Option<&DocumentFilter>,
    ) -> Result<(SearchResult, crate::SearchExecution)> {
        let kind = match read {
            Some(_) => ReadKind::FanOut,
            None => ReadKind::Single,
        };
        let Some(filter) = filter else {
            return self
                .search_scoped(
                    collection,
                    prepared,
                    pin,
                    kind,
                    read,
                    None,
                    Some(decided),
                    None,
                )
                .await;
        };
        let (version, _, _) = decided.resolve()?;
        self.search_filtered(
            collection,
            prepared,
            version,
            kind,
            read,
            filter,
            Some(decided),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_filtered(
        &self,
        collection: &str,
        prepared: &PreparedSearchQuery,
        version: &str,
        kind: ReadKind,
        read: Option<&FanOutRead>,
        filter: &DocumentFilter,
        decided: Option<&IndexDecision>,
    ) -> Result<(SearchResult, crate::SearchExecution)> {
        let (plan, deadline) = self.planned(collection, read).await?;
        let sources = self.pg.source_filter(
            collection,
            version,
            &filter.prefixes,
            &filter.media_types,
            filter
                .publication
                .as_ref()
                .map(|(id, hash)| (id.as_str(), hash.as_str())),
            filter.dates.as_ref(),
        );
        let sources = match &plan {
            Some(plan) => match limit::within(deadline, sources).await {
                Ok(sources) => sources,
                Err(error) => return Err(self.out_of_time(plan, collection, error).await),
            },
            None => sources.await?,
        };
        self.search_scoped(
            collection,
            prepared,
            Some(version),
            kind,
            read,
            Some(&sources),
            decided,
            Some((plan, deadline)),
        )
        .await
    }

    async fn dispatch_documents(
        &self,
        collection: &str,
        prepared: &PreparedSearchQuery,
        pin: Option<&str>,
        sources: Option<&munarium_retrieval_pg::SourceFilter>,
        decided: Option<&IndexDecision>,
    ) -> Result<(SearchResult, crate::SearchExecution)> {
        let (Some(version), Some(sources)) = (pin, sources) else {
            return self
                .search_collection_dispatch(collection, prepared, pin, decided)
                .await;
        };
        if self.mode == crate::RetrievalMode::Datastore {
            let plane = self.serving.as_ref().ok_or_else(|| {
                munarium_core::KernelError::DatastoreUnavailable(
                    "no datastore serving plane".into(),
                )
            })?;
            if plane.routes_to_datastore("collection", collection).await? {
                let (_, watermark) = self
                    .decided_version(collection, Some(version), decided)
                    .await?;
                let prepared = Arc::new(prepared.clone());
                return plane
                    .search_in(
                        &self.pg,
                        ("collection", collection),
                        version,
                        watermark as u64,
                        &prepared,
                        Some(sources),
                        None,
                    )
                    .await
                    .map(|(result, work)| (result, crate::SearchExecution::datastore(&work)));
            }
        }
        let result = match decided {
            Some(decided) => {
                self.pg
                    .search_collection_decided(collection, prepared, decided, Some(sources))
                    .await?
            }
            None => {
                self.pg
                    .search_restricted(collection, prepared, version, None, Some(sources))
                    .await?
            }
        };
        Ok((result, crate::SearchExecution::postgres(prepared)))
    }

    /// Attach the governor that supplies enrolled collections' plans.
    pub fn with_inference(mut self, governor: Arc<dyn InferenceGovernor>) -> Self {
        self.governor = Some(governor);
        self
    }

    /// Name the initiating caller every endpoint attempt is attributed to.
    pub fn with_caller(mut self, caller: &str) -> Self {
        self.caller = Some(Arc::from(caller));
        self
    }

    /// The governed collection search: the v1.4 dispatch for an unenrolled
    /// collection, the plan otherwise.
    pub(crate) async fn search_governed(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_version: Option<&str>,
        kind: ReadKind,
        read: Option<&FanOutRead>,
    ) -> Result<(SearchResult, crate::SearchExecution)> {
        self.search_scoped(
            collection_id,
            prepared,
            index_version,
            kind,
            read,
            None,
            None,
            None,
        )
        .await
    }

    /// The version of a search: as decided for this request, else read now.
    pub(crate) async fn decided_version(
        &self,
        collection_id: &str,
        index_version: Option<&str>,
        decided: Option<&IndexDecision>,
    ) -> Result<(String, i64)> {
        match decided {
            Some(decided) => decided
                .resolve()
                .map(|(id, watermark, _)| (id.to_owned(), watermark)),
            None => {
                self.pg
                    .resolve_index_version(collection_id, index_version)
                    .await
            }
        }
    }

    /// The plan of a collection and the deadline of its read. A fan-out member
    /// keeps what its read prepared, so the post-merge stage uses the same
    /// binding revision.
    async fn planned(
        &self,
        collection_id: &str,
        read: Option<&FanOutRead>,
    ) -> Result<(Option<CollectionPlan>, Instant)> {
        if let Some(member) = read.and_then(|r| r.member(collection_id)) {
            return Ok((member.plan, member.deadline));
        }
        let caller = self.caller.as_deref().unwrap_or("unattributed");
        let plan = match &self.governor {
            Some(governor) => governor.plan(collection_id, caller).await?,
            None => None,
        };
        let deadline = Instant::now() + plan.as_ref().map(|p| p.timeout).unwrap_or_default();
        if let Some(read) = read {
            read.remember(collection_id, plan.clone(), deadline);
        }
        Ok((plan, deadline))
    }

    /// A search statement that met the plan's deadline is recorded against the
    /// collection's stage. The refusal stays the one of the statement, under
    /// `prefer` too: there is nothing to answer with. A read of several
    /// collections with an availability policy reports the collection as a gap
    /// while the caller's own deadline is not over.
    async fn out_of_time(
        &self,
        plan: &CollectionPlan,
        collection_id: &str,
        error: KernelError,
    ) -> KernelError {
        if !limit::is_refused(&error) {
            return error;
        }
        let (stage, policy) = match (&plan.embedding, &plan.rerank) {
            (Some(stage), _) => (Stage::Embedding, stage.policy),
            (None, Some(stage)) => (Stage::Reranking, stage.policy),
            (None, None) => return error,
        };
        let failure = failed(FailureKind::DeadlineExceeded, "deadline");
        plan.recorder
            .stage_event(StageEvent {
                collection_id: collection_id.to_string(),
                stage,
                policy,
                policy_revision: plan.policy_revision,
                outcome: "refused",
                failure,
            })
            .await;
        error
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_scoped(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_version: Option<&str>,
        kind: ReadKind,
        read: Option<&FanOutRead>,
        sources: Option<&munarium_retrieval_pg::SourceFilter>,
        decided: Option<&IndexDecision>,
        planned: Option<(Option<CollectionPlan>, Instant)>,
    ) -> Result<(SearchResult, crate::SearchExecution)> {
        let (plan, deadline) = match planned {
            Some(planned) => planned,
            None => self.planned(collection_id, read).await?,
        };
        let Some(plan) = plan else {
            return self
                .dispatch_documents(collection_id, prepared, index_version, sources, decided)
                .await;
        };
        let searched = Box::pin(self.search_planned(
            collection_id,
            prepared,
            index_version,
            kind,
            read,
            sources,
            decided,
            &plan,
            deadline,
        ))
        .await;
        match searched {
            Err(error) => Err(self.out_of_time(&plan, collection_id, error).await),
            searched => searched,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn search_planned(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_version: Option<&str>,
        kind: ReadKind,
        read: Option<&FanOutRead>,
        sources: Option<&munarium_retrieval_pg::SourceFilter>,
        decided: Option<&IndexDecision>,
        plan: &CollectionPlan,
        deadline: Instant,
    ) -> Result<(SearchResult, crate::SearchExecution)> {
        let revision = plan.policy_revision;
        let (index_id, watermark) = limit::within(
            deadline,
            self.decided_version(collection_id, index_version, decided),
        )
        .await?;
        let semantic = limit::within(deadline, self.pg.semantic_identity(&index_id)).await?;
        let mut stages = Vec::new();

        let (mut result, mut execution) = match semantic {
            None => {
                if let Some(stage) = &plan.embedding {
                    // A hash index is read in its own space: after a rollback
                    // the prior approved index serves with no endpoint at all.
                    stages.push(not_applicable(
                        Stage::Embedding,
                        stage.policy,
                        revision,
                        "hash_index",
                    ));
                }
                limit::within(
                    deadline,
                    self.dispatch_documents(
                        collection_id,
                        prepared,
                        Some(&index_id),
                        sources,
                        None,
                    ),
                )
                .await?
            }
            Some((identity, dims)) => {
                let policy = plan
                    .embedding
                    .as_ref()
                    .map(|s| s.policy)
                    .unwrap_or_default();
                let mut query_shortened = false;
                // The selector decides which engine answers. An artifact that
                // an earlier release built holds no semantic vectors, and
                // nothing is sent to the endpoint for it.
                let plane = match self
                    .scope_is_datastore_served("collection", collection_id)
                    .await?
                {
                    true => self.serving.as_ref(),
                    false => None,
                };
                let searchable = match plane {
                    Some(plane) => plane.holds_space(&index_id, &identity).await?,
                    None => true,
                };
                let embedded = match &plan.embedding {
                    _ if !searchable => {
                        Err(failed(FailureKind::Unconfigured, "engine_unsupported"))
                    }
                    None => Err(failed(FailureKind::Unconfigured, "stage_not_bound")),
                    Some(EmbeddingStage {
                        endpoint: Err(f), ..
                    }) => Err(*f),
                    Some(stage)
                        if stage.space.identity != identity || stage.space.dimensions != dims =>
                    {
                        Err(failed(FailureKind::Unconfigured, "identity_mismatch"))
                    }
                    Some(stage) => {
                        // A vector one shared call already produced for this
                        // member, this index and these exact inputs.
                        let (inputs, weight, shortened) = stage_inputs(stage, prepared);
                        query_shortened = shortened;
                        match read.and_then(|r| {
                            r.vector(collection_id, &index_id, &inputs_digest(&inputs, weight))
                        }) {
                            Some(shared) => shared,
                            None => match &stage.endpoint {
                                Ok(endpoint) => {
                                    embed_inputs(
                                        endpoint.as_ref(),
                                        stage,
                                        &inputs,
                                        weight,
                                        deadline,
                                    )
                                    .await
                                }
                                Err(failure) => Err(*failure),
                            },
                        }
                    }
                };
                match embedded {
                    Ok(vector) => {
                        let query = SemanticQuery {
                            vector,
                            fingerprint: format!("endpoint/{identity}/{dims}"),
                        };
                        let (result, execution) = match plane {
                            Some(plane) => {
                                let mut learned = prepared.clone();
                                learned.embedding = Some(query.vector.into());
                                let (result, work) = limit::within(
                                    deadline,
                                    plane.search_in(
                                        &self.pg,
                                        ("collection", collection_id),
                                        &index_id,
                                        watermark as u64,
                                        &Arc::new(learned),
                                        sources,
                                        Some((&identity, dims)),
                                    ),
                                )
                                .await?;
                                (result, crate::SearchExecution::datastore(&work))
                            }
                            None => {
                                let result = limit::within(
                                    deadline,
                                    self.pg.search_restricted(
                                        collection_id,
                                        prepared,
                                        &index_id,
                                        Some(&query),
                                        sources,
                                    ),
                                )
                                .await?;
                                (result, crate::SearchExecution::postgres(prepared))
                            }
                        };
                        stages.push(StageReceipt {
                            query_shortened,
                            stage: Stage::Embedding,
                            policy,
                            policy_revision: revision,
                            applied: true,
                            state: "ready",
                            reason: None,
                            fallback: None,
                            identity: Some(identity),
                            scored: None,
                            collection: None,
                        });
                        (result, execution)
                    }
                    Err(failure) => {
                        self.stage_not_applied(
                            plan,
                            collection_id,
                            Stage::Embedding,
                            policy,
                            failure,
                        )
                        .await?;
                        // `prefer`: the disclosed lexical-only search of the
                        // same index. The vector leg is absent, not faked.
                        let mut lexical = prepared.clone();
                        lexical.embedding = None;
                        // The endpoint may have used the whole deadline. This
                        // search has the binding's timeout once more; a shorter
                        // deadline of the request itself still applies.
                        let until = Instant::now() + plan.timeout;
                        let (result, execution) = match plane {
                            Some(plane) => {
                                let (result, work) = limit::within(
                                    until,
                                    plane.search_in(
                                        &self.pg,
                                        ("collection", collection_id),
                                        &index_id,
                                        watermark as u64,
                                        &Arc::new(lexical),
                                        sources,
                                        None,
                                    ),
                                )
                                .await?;
                                (result, crate::SearchExecution::datastore(&work))
                            }
                            None => {
                                let result = limit::within(
                                    until,
                                    self.pg.search_restricted(
                                        collection_id,
                                        &lexical,
                                        &index_id,
                                        None,
                                        sources,
                                    ),
                                )
                                .await?;
                                (result, crate::SearchExecution::postgres(&lexical))
                            }
                        };
                        stages.push(StageReceipt {
                            query_shortened,
                            stage: Stage::Embedding,
                            policy,
                            policy_revision: revision,
                            applied: false,
                            state: failure.kind.state(),
                            reason: Some(failure.reason),
                            fallback: Some("lexical_only"),
                            identity: Some(identity),
                            scored: None,
                            collection: None,
                        });
                        (result, execution)
                    }
                }
            }
        };

        let mut reranked = false;
        if let Some(stage) = &plan.rerank {
            let query = prepared
                .lexical
                .as_ref()
                .map(|p| p.original.as_str())
                .unwrap_or_default();
            if kind == ReadKind::FanOut && read.is_some() {
                // Reranked after the merge, in its group's fused positions
                // (`rerank_merged`); the receipt is written there.
            } else if kind == ReadKind::FanOut {
                stages.push(not_applicable(
                    Stage::Reranking,
                    stage.policy,
                    revision,
                    "merged_read",
                ));
            } else if query.trim().is_empty() {
                // An endpoint refuses an empty query; nothing is ranked.
                stages.push(not_applicable(
                    Stage::Reranking,
                    stage.policy,
                    revision,
                    "empty_query",
                ));
            } else if result.hits.len().min(stage.max_candidates) < 2 {
                stages.push(not_applicable(
                    Stage::Reranking,
                    stage.policy,
                    revision,
                    "too_few_candidates",
                ));
            } else {
                let RerankOutcome {
                    order,
                    query_shortened,
                } = rerank_order(stage, query, &result.hits, deadline).await;
                let outcome = match order {
                    Ok(order) if apply_order(&mut result, &order) => Ok(order.len()),
                    Ok(_) => Err(InferenceFailure::invalid("not_a_permutation")),
                    Err(f) => Err(f),
                };
                match outcome {
                    Ok(scored) => {
                        reranked = true;
                        stages.push(StageReceipt {
                            query_shortened,
                            stage: Stage::Reranking,
                            policy: stage.policy,
                            policy_revision: revision,
                            applied: true,
                            state: "ready",
                            reason: None,
                            fallback: None,
                            identity: Some(stage.identity()),
                            scored: Some(scored as u64),
                            collection: None,
                        });
                    }
                    Err(failure) => {
                        self.stage_not_applied(
                            plan,
                            collection_id,
                            Stage::Reranking,
                            stage.policy,
                            failure,
                        )
                        .await?;
                        stages.push(StageReceipt {
                            query_shortened,
                            stage: Stage::Reranking,
                            policy: stage.policy,
                            policy_revision: revision,
                            applied: false,
                            state: failure.kind.state(),
                            reason: Some(failure.reason),
                            fallback: Some("fused_order"),
                            identity: Some(stage.identity()),
                            scored: None,
                            collection: None,
                        });
                    }
                }
            }
        }

        // Shadow requests cannot represent a source restriction.
        if sources.is_none() {
            self.spawn_shadow(plan, collection_id, prepared, &result, kind, reranked);
        }
        if let Some(read) = read {
            read.served(collection_id, &result.envelope.index_version);
            for receipt in &stages {
                read.record(StageReceipt {
                    collection: Some(collection_id.to_string()),
                    ..receipt.clone()
                });
            }
        }
        execution.stages = stages;
        Ok((result, execution))
    }

    /// Record a stage that did not apply, and refuse the read under
    /// `require`. Returns `Ok` only when the policy permits the fallback.
    async fn stage_not_applied(
        &self,
        plan: &CollectionPlan,
        collection_id: &str,
        stage: Stage,
        policy: StagePolicy,
        failure: InferenceFailure,
    ) -> Result<()> {
        let outcome = match policy {
            StagePolicy::Require => "refused",
            StagePolicy::Prefer => "fallback",
        };
        plan.recorder
            .stage_event(StageEvent {
                collection_id: collection_id.to_string(),
                stage,
                policy,
                policy_revision: plan.policy_revision,
                outcome,
                failure,
            })
            .await;
        match policy {
            StagePolicy::Require => Err(refusal(stage, failure, plan.policy_revision)),
            StagePolicy::Prefer => Ok(()),
        }
    }

    /// Start the plan's shadow comparisons over the fixed served result.
    fn spawn_shadow(
        &self,
        plan: &CollectionPlan,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        served: &SearchResult,
        kind: ReadKind,
        reranked: bool,
    ) {
        let rerank = plan.shadow.rerank.clone().filter(|_| {
            !reranked
                && kind == ReadKind::Single
                && served.hits.len() >= 2
                && prepared
                    .lexical
                    .as_ref()
                    .is_some_and(|p| !p.original.trim().is_empty())
        });
        let semantic = plan
            .shadow
            .semantic_index
            .clone()
            .filter(|(index, _)| *index != served.envelope.index_version);
        if rerank.is_none() && semantic.is_none() {
            return;
        }
        let pg = self.pg.clone();
        let recorder = plan.recorder.clone();
        let timeout = plan.timeout;
        let collection_id = collection_id.to_string();
        let prepared = prepared.clone();
        let served = served.clone();
        tokio::spawn(async move {
            let query = prepared
                .lexical
                .as_ref()
                .map(|p| p.original.clone())
                .unwrap_or_default();
            let query_fingerprint = fingerprint(&query);
            let base = |kind, candidate: Option<String>, k: usize| ShadowComparison {
                collection_id: collection_id.clone(),
                kind,
                query_fingerprint: query_fingerprint.clone(),
                served_index_id: served.envelope.index_version.clone(),
                candidate_index_id: candidate,
                outcome: "failed",
                reason: None,
                k: k as u32,
                overlap_at_k: None,
                top1_agrees: None,
                moved_positions: None,
            };
            if let Some(stage) = rerank {
                let deadline = Instant::now() + timeout;
                let k = served.hits.len().min(stage.max_candidates);
                let mut record = base("rerank", None, k);
                match rerank_order(&stage, &query, &served.hits, deadline)
                    .await
                    .order
                {
                    Ok(order) => {
                        record.outcome = "compared";
                        record.top1_agrees = Some(order.first() == Some(&0));
                        record.moved_positions =
                            Some(order.iter().enumerate().filter(|(i, o)| i != *o).count() as u32);
                    }
                    Err(f) => record.reason = Some(f.reason),
                }
                recorder.shadow(record).await;
            }
            if let Some((index_id, stage)) = semantic {
                let deadline = Instant::now() + timeout;
                let k = served.hits.len();
                let mut record = base("semantic_index", Some(index_id.clone()), k);
                let candidate = match embed_query(&stage, &prepared, deadline).await {
                    Ok(vector) => pg
                        .search_collection_semantic(
                            &collection_id,
                            &prepared,
                            &index_id,
                            &SemanticQuery {
                                vector,
                                fingerprint: stage.space.fingerprint(),
                            },
                        )
                        .await
                        .map_err(|_| "search_failed"),
                    Err(f) => Err(f.reason),
                };
                match candidate {
                    Ok(candidate) => {
                        let served_ids: Vec<&str> =
                            served.hits.iter().map(|h| h.chunk_id.as_str()).collect();
                        let candidate_ids: Vec<&str> = candidate
                            .hits
                            .iter()
                            .take(k)
                            .map(|h| h.chunk_id.as_str())
                            .collect();
                        record.outcome = "compared";
                        record.overlap_at_k = Some(
                            candidate_ids
                                .iter()
                                .filter(|c| served_ids.contains(c))
                                .count() as u32,
                        );
                        record.top1_agrees = Some(served_ids.first() == candidate_ids.first());
                    }
                    Err(reason) => record.reason = Some(reason),
                }
                recorder.shadow(record).await;
            }
        });
    }

    /// Build (or find) a collection's semantic index for `space`, never
    /// activated (IR-2). Its vectors are filled by
    /// [`Self::fill_semantic_index`].
    pub async fn build_semantic_index(
        &self,
        collection_id: &str,
        max_chars: usize,
        watermark_seq: u64,
        space: &SemanticSpace,
    ) -> Result<munarium_core::retrieval::IndexVersion> {
        self.pg
            .build_semantic_index(collection_id, max_chars, watermark_seq, space)
            .await
    }

    /// Start the observation shared by semantic chunk creation and vector filling.
    pub fn semantic_build_timer(&self) -> IndexBuildTimer<'_> {
        self.pg.index_build_timer(IndexBuildKind::Semantic)
    }

    /// Build or find the logical chunks within a coordinated build.
    pub async fn build_semantic_index_measured(
        &self,
        collection_id: &str,
        max_chars: usize,
        watermark_seq: u64,
        space: &SemanticSpace,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<munarium_core::retrieval::IndexVersion> {
        self.pg
            .build_semantic_index_measured(collection_id, max_chars, watermark_seq, space, timer)
            .await
    }

    /// The semantic identity an index version records, `None` for a hash
    /// index.
    pub async fn semantic_identity(&self, index_id: &str) -> Result<Option<(String, usize)>> {
        self.pg.semantic_identity(index_id).await
    }

    /// A semantic index's chunk and vector counts.
    pub async fn semantic_coverage(
        &self,
        collection_id: &str,
        index_id: &str,
    ) -> Result<munarium_retrieval_pg::semantic::SemanticCoverage> {
        self.pg.semantic_coverage(collection_id, index_id).await
    }

    /// Fill a semantic index's companion vectors through an embedding stage
    /// (IR-2): batch by batch, resumable, each batch under the build-job
    /// fence and stop signal when queued. Returns the final coverage.
    pub async fn fill_semantic_index(
        &self,
        collection_id: &str,
        index_id: &str,
        stage: &EmbeddingStage,
        limits: SemanticBuildLimits,
        fence: Option<&munarium_store_pg::jobs::JobFence>,
        signal: Option<&munarium_store_pg::jobs::JobSignal>,
    ) -> Result<munarium_retrieval_pg::semantic::SemanticCoverage> {
        self.fill_semantic_index_measured(
            collection_id,
            index_id,
            stage,
            limits,
            fence,
            signal,
            &mut IndexBuildTimer::default(),
        )
        .await
    }

    /// Fill vectors within a coordinated build observation.
    #[allow(clippy::too_many_arguments)]
    pub async fn fill_semantic_index_measured(
        &self,
        collection_id: &str,
        index_id: &str,
        stage: &EmbeddingStage,
        limits: SemanticBuildLimits,
        fence: Option<&munarium_store_pg::jobs::JobFence>,
        signal: Option<&munarium_store_pg::jobs::JobSignal>,
        timer: &mut IndexBuildTimer<'_>,
    ) -> Result<munarium_retrieval_pg::semantic::SemanticCoverage> {
        let stopped = || stop_if_signalled(fence, signal);
        timer.phase(IndexBuildPhase::Write);
        let carried = self
            .pg
            .carry_semantic_vectors(collection_id, index_id, fence, signal)
            .await?;
        if carried > 0 {
            tracing::info!(
                collection = collection_id,
                index = index_id,
                carried,
                "kept the vectors of unchanged chunks from an earlier index version"
            );
        }
        loop {
            stopped()?;
            timer.phase(IndexBuildPhase::Prepare);
            let pending = self
                .pg
                .semantic_chunks_pending(collection_id, index_id, limits.max_batch.max(1) as i64)
                .await?;
            if pending.is_empty() {
                break;
            }
            let rows = embed_batch(stage, limits, pending, &stopped, timer).await?;
            timer.phase(IndexBuildPhase::Write);
            self.pg
                .write_semantic_vectors(collection_id, index_id, &rows, fence)
                .await?;
        }
        timer.phase(IndexBuildPhase::Finish);
        self.pg.semantic_coverage(collection_id, index_id).await
    }
}

fn stop_if_signalled(
    fence: Option<&munarium_store_pg::jobs::JobFence>,
    signal: Option<&munarium_store_pg::jobs::JobSignal>,
) -> Result<()> {
    match (fence, signal) {
        (Some(fence), Some(signal)) if signal.stopped().is_some() => Err(fence.stale()),
        _ => Ok(()),
    }
}

/// Embed as many of the first `pending` passages (ID and text) as fit into one
/// request, and return their vectors. There is at least one.
async fn embed_batch(
    stage: &EmbeddingStage,
    limits: SemanticBuildLimits,
    pending: Vec<(String, String)>,
    stopped: &impl Fn() -> Result<()>,
    timer: &mut IndexBuildTimer<'_>,
) -> Result<Vec<(String, Vec<f32>)>> {
    let endpoint = stage.endpoint.as_ref().map_err(|f| build_failure(*f))?;
    let packed = PassageBatch::pack(
        &pending,
        &stage.model,
        &stage.passage_instruction,
        limits.max_request_bytes,
    )
    .map_err(build_failure)?;
    timer.phase(IndexBuildPhase::Embed);
    let mut reply = endpoint
        .embed(EmbedCall {
            model: &stage.model,
            inputs: &packed.inputs,
            dimensions: stage.space.dimensions,
            deadline: Instant::now() + limits.batch_timeout,
        })
        .await
        .map_err(build_failure)?;
    timer.phase(IndexBuildPhase::Prepare);
    stopped()?;
    // The endpoint validates reply indices and returns vectors in input
    // order. Check cardinality before using the chunk-to-input mapping.
    if reply.vectors.len() != packed.inputs.len() {
        return Err(build_failure(InferenceFailure::invalid("count_mismatch")));
    }
    for vector in &mut reply.vectors {
        normalize(vector);
    }
    Ok(pending
        .into_iter()
        .zip(packed.input_for_chunk)
        .map(|((id, _), slot)| (id, reply.vectors[slot].clone()))
        .collect())
}

/// Gives the passages of a version in parts their learned vectors while a part
/// of it is built. PostgreSQL keeps the vectors of that part until it is
/// published, so that an interrupted build does not pay for them again.
pub(crate) struct LearnedVectors<'a> {
    pub pg: &'a munarium_retrieval_pg::PgRetrieval,
    pub tenant: &'a str,
    pub collection: &'a str,
    pub version: &'a str,
    pub build: &'a LearnedBuild<'a>,
    pub fence: Option<&'a munarium_store_pg::jobs::JobFence>,
    pub signal: Option<&'a munarium_store_pg::jobs::JobSignal>,
}

/// What a build of a semantic index needs besides the documents.
pub struct LearnedBuild<'a> {
    pub stage: &'a EmbeddingStage,
    pub limits: SemanticBuildLimits,
    /// An earlier semantic index of the same embedding space. Its parts and
    /// vectors are used again for unchanged passages.
    pub base: Option<&'a str>,
}

impl LearnedVectors<'_> {
    /// The number of passages to give at a time.
    pub(crate) fn batch(&self) -> usize {
        self.build.limits.max_batch.max(1)
    }

    /// Replace the hash vectors of `chunks` by learned ones.
    pub(crate) async fn give(
        &self,
        chunks: &mut [munarium_retrieval_pg::direct::BuiltChunk],
    ) -> Result<()> {
        use sha2::Digest as _;
        if chunks.is_empty() {
            return Ok(());
        }
        let LearnedBuild {
            stage,
            limits,
            base,
        } = self.build;
        let passages: Vec<(&str, [u8; 32])> = chunks
            .iter()
            .map(|c| {
                let sha256 = sha2::Sha256::digest(c.text.as_bytes());
                (c.chunk_id.as_str(), sha256.into())
            })
            .collect();
        let mut vectors = self
            .pg
            .known_semantic_vectors(self.collection, self.version, *base, &passages)
            .await?;
        let stopped = || stop_if_signalled(self.fence, self.signal);
        loop {
            stopped()?;
            let missing: Vec<_> = chunks
                .iter()
                .filter(|c| !vectors.contains_key(&c.chunk_id))
                .collect();
            if missing.is_empty() {
                break;
            }
            // The text of a denied document goes to no provider. The next
            // build leaves the document out.
            let sources: Vec<String> = missing.iter().map(|c| c.source_id.clone()).collect();
            let denied = munarium_store_pg::source_retention::denied_among(
                self.pg.pool(),
                self.tenant,
                &sources,
            )
            .await?;
            if !denied.is_empty() {
                return Err(munarium_core::KernelError::InvalidInput(
                    "a document was denied while its semantic index was built. Start the build \
                     again; it leaves the document out"
                        .into(),
                ));
            }
            let pending = missing
                .into_iter()
                .map(|c| (c.chunk_id.clone(), c.text.clone()))
                .collect();
            let timer = &mut IndexBuildTimer::default();
            let rows = embed_batch(stage, *limits, pending, &stopped, timer).await?;
            self.pg
                .write_semantic_vectors(self.collection, self.version, &rows, self.fence)
                .await?;
            vectors.extend(rows);
        }
        for chunk in chunks {
            // No hash vector may stay in a part with learned vectors.
            chunk.embedding = vectors
                .remove(&chunk.chunk_id)
                .filter(|vector| vector.len() == stage.space.dimensions)
                .ok_or_else(|| {
                    munarium_core::KernelError::Storage(format!(
                        "the passage {} has no vector of the semantic index {}",
                        chunk.chunk_id, self.version
                    ))
                })?;
        }
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// multi-collection reads (IR-3, design 8.6 "Multi-collection recommendation")
// ---------------------------------------------------------------------------

/// One multi-collection read's inference state: each member's plan and
/// deadline, the query vectors shared calls produced, and the stage receipts
/// to disclose. Cheap to clone; every clone is the same read.
///
/// The read is prepared ([`crate::Retrieval::prepare_fan_out`]), searched
/// member by member ([`crate::Retrieval::search_fan_out`]), merged by the
/// caller, then reranked in groups ([`crate::Retrieval::rerank_merged`]).
/// A read in which no member is enrolled holds no plan and no receipt, and
/// every step is the v1.4 path.
#[derive(Clone, Default)]
pub struct FanOutRead {
    inner: Arc<FanOutState>,
}

type SharedVectors = std::collections::HashMap<
    (String, String, String),
    std::result::Result<Vec<f32>, InferenceFailure>,
>;

#[derive(Default)]
struct FanOutState {
    members: std::sync::Mutex<std::collections::HashMap<String, Member>>,
    /// (collection, index, inputs digest) -> the vector of the shared call.
    vectors: std::sync::Mutex<SharedVectors>,
    /// One receipt per (collection, stage); a later search of the same
    /// member (a turn's deep search after its probe) replaces the earlier.
    receipts: std::sync::Mutex<Vec<StageReceipt>>,
}

#[derive(Clone)]
struct Member {
    plan: Option<CollectionPlan>,
    deadline: Instant,
    served_index: Option<String>,
}

fn locked<T>(m: &std::sync::Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl FanOutRead {
    fn member(&self, collection_id: &str) -> Option<Member> {
        locked(&self.inner.members).get(collection_id).cloned()
    }

    fn remember(&self, collection_id: &str, plan: Option<CollectionPlan>, deadline: Instant) {
        locked(&self.inner.members)
            .entry(collection_id.to_string())
            .or_insert(Member {
                plan,
                deadline,
                served_index: None,
            });
    }

    fn served(&self, collection_id: &str, index_id: &str) {
        if let Some(m) = locked(&self.inner.members).get_mut(collection_id) {
            m.served_index = Some(index_id.to_string());
        }
    }

    fn vector(
        &self,
        collection_id: &str,
        index_id: &str,
        digest: &str,
    ) -> Option<std::result::Result<Vec<f32>, InferenceFailure>> {
        locked(&self.inner.vectors)
            .get(&(
                collection_id.to_string(),
                index_id.to_string(),
                digest.to_string(),
            ))
            .cloned()
    }

    fn record(&self, receipt: StageReceipt) {
        let mut receipts = locked(&self.inner.receipts);
        match receipts
            .iter_mut()
            .find(|r| r.collection == receipt.collection && r.stage == receipt.stage)
        {
            Some(slot) => *slot = receipt,
            None => receipts.push(receipt),
        }
    }

    /// The read's stage receipts, each naming its collection: embedding
    /// receipts in the order members were searched, then reranking receipts
    /// group by group. Empty when no member is enrolled.
    pub fn receipts(&self) -> Vec<StageReceipt> {
        locked(&self.inner.receipts).clone()
    }
}

/// A `require` group whose reranking stage could not run: the typed
/// refusal, and the collections it covers. The caller refuses the read, or
/// (under an explicit availability policy) withdraws those members.
#[derive(Debug)]
pub struct GroupRefusal {
    pub collections: Vec<String>,
    pub error: munarium_core::KernelError,
}

fn inputs_digest(inputs: &[String], weight: f32) -> String {
    let mut joined = String::new();
    for input in inputs {
        joined.push_str(input);
        joined.push('\u{0}');
    }
    joined.push_str(&weight.to_bits().to_string());
    fingerprint(&joined)
}

/// Reorder the items at `head` (ascending fused positions one group held)
/// by a validated rerank `order` over those items. Only those positions
/// change; every other position, including other groups' and unenrolled
/// members', keeps its item. `false` (and nothing changed) when `order` is
/// not a permutation of the head.
fn reorder_within<T: Clone>(items: &mut [T], head: &[usize], order: &[usize]) -> bool {
    if order.len() != head.len() {
        return false;
    }
    let picked: Vec<T> = head.iter().map(|&p| items[p].clone()).collect();
    match permute_prefix(picked, order) {
        Some(reordered) => {
            for (&p, item) in head.iter().zip(reordered) {
                items[p] = item;
            }
            true
        }
        None => false,
    }
}

/// The grouping key of a member's reranking stage: one compatible reranker
/// (model and instruction identity), one payer and processing binding, one
/// outage policy and the same caps. A member whose endpoint cannot be used
/// is a group of its own, so its failure is its own.
fn rerank_group_key(collection_id: &str, stage: &RerankStage) -> String {
    match &stage.endpoint {
        Ok(_) => format!(
            "ok\u{0}{}\u{0}{}\u{0}{}\u{0}{}\u{0}{}",
            stage.binding,
            stage.identity(),
            stage.policy.as_str(),
            stage.max_candidates,
            stage.max_document_bytes
        ),
        Err(_) => format!("solo\u{0}{collection_id}"),
    }
}

struct RerankGroup {
    stage: RerankStage,
    /// (collection, plan), in fused order of first appearance.
    members: Vec<(String, CollectionPlan)>,
    deadline: Instant,
}

/// Group members by the `select`ed stage, in fused order of first
/// appearance (members with no fused candidate last, by id).
fn rerank_groups(
    members: &[(String, Member)],
    owners: &[Option<String>],
    select: fn(&CollectionPlan) -> Option<&RerankStage>,
) -> Vec<RerankGroup> {
    let first = |cid: &str| {
        owners
            .iter()
            .position(|o| o.as_deref() == Some(cid))
            .unwrap_or(usize::MAX)
    };
    let mut ranked: Vec<(usize, &String, &CollectionPlan, Instant)> = members
        .iter()
        .filter_map(|(cid, m)| {
            let plan = m.plan.as_ref()?;
            select(plan)?;
            Some((first(cid), cid, plan, m.deadline))
        })
        .collect();
    ranked.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
    let mut groups: Vec<(String, RerankGroup)> = Vec::new();
    for (_, cid, plan, deadline) in ranked {
        let Some(stage) = select(plan) else { continue };
        let key = rerank_group_key(cid, stage);
        match groups.iter_mut().find(|(k, _)| *k == key) {
            Some((_, g)) => {
                g.members.push((cid.clone(), plan.clone()));
                g.deadline = g.deadline.min(deadline);
            }
            None => groups.push((
                key,
                RerankGroup {
                    stage: stage.clone(),
                    members: vec![(cid.clone(), plan.clone())],
                    deadline,
                },
            )),
        }
    }
    groups.into_iter().map(|(_, g)| g).collect()
}

/// The group's scored head: the first `max_candidates` fused positions its
/// members hold.
fn group_head(group: &RerankGroup, owners: &[Option<String>]) -> Vec<usize> {
    owners
        .iter()
        .enumerate()
        .filter(|(_, o)| {
            o.as_deref()
                .is_some_and(|o| group.members.iter().any(|(c, _)| c == o))
        })
        .map(|(i, _)| i)
        .take(group.stage.max_candidates)
        .collect()
}

/// The group's stage with its endpoint attributed to every member: one
/// physical call, charged once to the group's shared binding.
fn shared_stage(group: &RerankGroup) -> RerankStage {
    let mut collections: Vec<String> = group.members.iter().map(|(c, _)| c.clone()).collect();
    collections.sort();
    let mut stage = group.stage.clone();
    if let Ok(endpoint) = &group.stage.endpoint {
        if let Some(shared) = endpoint.shared_by(&collections) {
            stage.endpoint = Ok(shared);
        }
    }
    stage
}

impl crate::Retrieval {
    /// Prepare a multi-collection read (IR-3): resolve each enrolled
    /// member's plan, then embed the query once per compatible group:
    /// members whose embedding stages share the payer and processing
    /// binding, the semantic space (configuration, endpoint fingerprint,
    /// model, dimensions, instructions, normalization) and the exact query
    /// inputs. The call is attributed to every member it served and charged
    /// once. Members with different bindings get their own call.
    ///
    /// Nothing here fails the read: a member whose preparation cannot
    /// complete is searched (and refused, or falls back) exactly as an
    /// unprepared member is. Unenrolled members are untouched.
    ///
    /// True when it waited for an endpoint. Decisions of this request about
    /// the members are then read again before their search.
    pub async fn prepare_fan_out(
        &self,
        read: &FanOutRead,
        members: &[(&str, Option<&str>, &PreparedSearchQuery)],
    ) -> bool {
        let Some(governor) = &self.governor else {
            return false;
        };
        let caller = self.caller.as_deref().unwrap_or("unattributed");
        struct Group {
            key: String,
            stage: EmbeddingStage,
            endpoint: Arc<dyn InferenceEndpoint>,
            inputs: Vec<String>,
            weight: f32,
            digest: String,
            deadline: Instant,
            members: Vec<(String, String)>,
        }
        let mut groups: Vec<Group> = Vec::new();
        for &(collection_id, pin, prepared) in members {
            let member = match read.member(collection_id) {
                Some(m) => m,
                None => {
                    let Ok(plan) = governor.plan(collection_id, caller).await else {
                        continue;
                    };
                    let deadline =
                        Instant::now() + plan.as_ref().map(|p| p.timeout).unwrap_or_default();
                    read.remember(collection_id, plan.clone(), deadline);
                    Member {
                        plan,
                        deadline,
                        served_index: None,
                    }
                }
            };
            let Some(stage) = member.plan.as_ref().and_then(|p| p.embedding.as_ref()) else {
                continue;
            };
            let Ok(endpoint) = &stage.endpoint else {
                continue;
            };
            let resolved = self.pg.resolve_index_version(collection_id, pin);
            let Ok((index_id, _)) = limit::within(member.deadline, resolved).await else {
                continue;
            };
            let identified = self.pg.semantic_identity(&index_id);
            let Ok(Some((identity, dims))) = limit::within(member.deadline, identified).await
            else {
                continue;
            };
            // Nothing is sent for a collection whose search will refuse it.
            let searchable = match self
                .scope_is_datastore_served("collection", collection_id)
                .await
            {
                Ok(false) => true,
                Ok(true) => match self.serving.as_ref() {
                    Some(plane) => {
                        matches!(plane.holds_space(&index_id, &identity).await, Ok(true))
                    }
                    None => false,
                },
                Err(_) => false,
            };
            if !searchable {
                continue;
            }
            if stage.space.identity != identity || stage.space.dimensions != dims {
                continue;
            }
            let (inputs, weight, _) = stage_inputs(stage, prepared);
            let digest = inputs_digest(&inputs, weight);
            let key = format!(
                "{}\u{0}{identity}\u{0}{dims}\u{0}{}\u{0}{digest}",
                stage.binding, stage.model
            );
            let entry = (collection_id.to_string(), index_id);
            match groups.iter_mut().find(|g| g.key == key) {
                Some(g) => {
                    g.deadline = g.deadline.min(member.deadline);
                    g.members.push(entry);
                }
                None => groups.push(Group {
                    key,
                    stage: stage.clone(),
                    endpoint: endpoint.clone(),
                    inputs,
                    weight,
                    digest,
                    deadline: member.deadline,
                    members: vec![entry],
                }),
            }
        }
        let waited = !groups.is_empty();
        let mut calls = tokio::task::JoinSet::new();
        for (i, g) in groups.iter().enumerate() {
            let mut collections: Vec<String> = g.members.iter().map(|(c, _)| c.clone()).collect();
            collections.sort();
            collections.dedup();
            let endpoint = g
                .endpoint
                .shared_by(&collections)
                .unwrap_or_else(|| g.endpoint.clone());
            let (stage, inputs, weight, deadline) =
                (g.stage.clone(), g.inputs.clone(), g.weight, g.deadline);
            calls.spawn(async move {
                let vector =
                    embed_inputs(endpoint.as_ref(), &stage, &inputs, weight, deadline).await;
                (i, vector)
            });
        }
        while let Some(joined) = calls.join_next().await {
            // A lost task leaves its members unprepared: they embed on their
            // own when searched.
            let Ok((i, vector)) = joined else { continue };
            let Some(g) = groups.get(i) else { continue };
            let mut vectors = locked(&read.inner.vectors);
            for (collection_id, index_id) in &g.members {
                vectors.insert(
                    (collection_id.clone(), index_id.clone(), g.digest.clone()),
                    vector.clone(),
                );
            }
        }
        waited
    }

    /// Search one member of a prepared multi-collection read. The hits are
    /// the member's own fused result; its reranking waits for the merge.
    pub async fn search_fan_out(
        &self,
        read: &FanOutRead,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_version: Option<&str>,
    ) -> Result<(SearchResult, &'static str)> {
        self.search_governed(
            collection_id,
            prepared,
            index_version,
            ReadKind::FanOut,
            Some(read),
        )
        .await
        .map(|(result, execution)| (result, execution.lexical_domain))
    }

    /// Rerank a merged multi-collection result in groups (design 8.6).
    /// Members whose reranking stages share the reranker identity, the
    /// payer and processing binding, the outage policy and the caps form
    /// one group. Each group's first `max_candidates` candidates are scored
    /// by one call and reordered only within the fused positions that group
    /// held, so `A1, B1, A2, C1` with a reranker preferring `A2` becomes
    /// `A2, B1, A1, C1` whatever B's reranker says. Unenrolled members keep
    /// their positions, and scores are never compared across groups.
    ///
    /// Per group, I1 applies: under `prefer` a failed stage keeps the fused
    /// order with the disclosed `fused_order` fallback; under `require` it
    /// is returned as a [`GroupRefusal`] for the caller to refuse the read
    /// (or to withdraw those members under an explicit availability policy).
    /// Other groups are unaffected. Receipts are recorded in `read`.
    pub async fn rerank_merged<K: Clone + Send + Sync>(
        &self,
        read: &FanOutRead,
        prepared: &PreparedSearchQuery,
        merged: &mut [(K, SearchHit)],
        collection_of: &(dyn Fn(&K) -> Option<String> + Send + Sync),
    ) -> Vec<GroupRefusal> {
        let query = prepared
            .lexical
            .as_ref()
            .map(|p| p.original.clone())
            .unwrap_or_default();
        let owners: Vec<Option<String>> = merged.iter().map(|(k, _)| collection_of(k)).collect();
        let mut members: Vec<(String, Member)> = locked(&read.inner.members)
            .iter()
            .map(|(c, m)| (c.clone(), m.clone()))
            .collect();
        members.sort_by(|a, b| a.0.cmp(&b.0));
        let groups = rerank_groups(&members, &owners, |p| p.rerank.as_ref());

        let mut calls = tokio::task::JoinSet::new();
        let mut heads = Vec::with_capacity(groups.len());
        for (i, group) in groups.iter().enumerate() {
            let head = group_head(group, &owners);
            let reason = if query.trim().is_empty() {
                // An endpoint refuses an empty query; nothing is ranked.
                Some("empty_query")
            } else if head.len() < 2 {
                Some("too_few_candidates")
            } else {
                None
            };
            if reason.is_none() {
                let stage = shared_stage(group);
                let hits: Vec<SearchHit> = head.iter().map(|&p| merged[p].1.clone()).collect();
                let (query, deadline) = (query.clone(), group.deadline);
                calls
                    .spawn(async move { (i, rerank_order(&stage, &query, &hits, deadline).await) });
            }
            heads.push((head, reason));
        }
        let mut outcomes: Vec<Option<RerankOutcome>> = (0..groups.len()).map(|_| None).collect();
        while let Some(joined) = calls.join_next().await {
            if let Ok((i, outcome)) = joined {
                if let Some(slot) = outcomes.get_mut(i) {
                    *slot = Some(outcome);
                }
            }
        }

        let mut refused = Vec::new();
        for (i, group) in groups.iter().enumerate() {
            let (head, reason) = &heads[i];
            let stage = &group.stage;
            let scored_of = |cid: &str| {
                head.iter()
                    .filter(|&&p| owners[p].as_deref() == Some(cid))
                    .count() as u64
            };
            if let Some(reason) = reason {
                for (cid, plan) in &group.members {
                    let mut receipt = not_applicable(
                        Stage::Reranking,
                        stage.policy,
                        plan.policy_revision,
                        reason,
                    );
                    receipt.collection = Some(cid.clone());
                    read.record(receipt);
                }
                continue;
            }
            let RerankOutcome {
                order,
                query_shortened,
            } = outcomes[i].take().unwrap_or_else(|| RerankOutcome {
                order: Err(failed(FailureKind::Unavailable, "task_failed")),
                query_shortened: false,
            });
            let outcome = match order {
                Ok(order) if reorder_within(merged, head, &order) => Ok(()),
                Ok(_) => Err(InferenceFailure::invalid("not_a_permutation")),
                Err(f) => Err(f),
            };
            match outcome {
                Ok(()) => {
                    for (cid, plan) in &group.members {
                        read.record(StageReceipt {
                            query_shortened,
                            stage: Stage::Reranking,
                            policy: stage.policy,
                            policy_revision: plan.policy_revision,
                            applied: true,
                            state: "ready",
                            reason: None,
                            fallback: None,
                            identity: Some(stage.identity()),
                            scored: Some(scored_of(cid)),
                            collection: Some(cid.clone()),
                        });
                    }
                }
                Err(failure) => {
                    let outcome = match stage.policy {
                        StagePolicy::Require => "refused",
                        StagePolicy::Prefer => "fallback",
                    };
                    for (cid, plan) in &group.members {
                        plan.recorder
                            .stage_event(StageEvent {
                                collection_id: cid.clone(),
                                stage: Stage::Reranking,
                                policy: stage.policy,
                                policy_revision: plan.policy_revision,
                                outcome,
                                failure,
                            })
                            .await;
                        read.record(StageReceipt {
                            query_shortened,
                            stage: Stage::Reranking,
                            policy: stage.policy,
                            policy_revision: plan.policy_revision,
                            applied: false,
                            state: failure.kind.state(),
                            reason: Some(failure.reason),
                            fallback: (stage.policy == StagePolicy::Prefer)
                                .then_some("fused_order"),
                            identity: Some(stage.identity()),
                            scored: None,
                            collection: Some(cid.clone()),
                        });
                    }
                    if stage.policy == StagePolicy::Require {
                        let revision = group
                            .members
                            .first()
                            .map(|(_, p)| p.policy_revision)
                            .unwrap_or_default();
                        refused.push(GroupRefusal {
                            collections: group.members.iter().map(|(c, _)| c.clone()).collect(),
                            error: refusal(Stage::Reranking, failure, revision),
                        });
                    }
                }
            }
        }
        self.spawn_group_shadow(&members, &owners, merged, &query);
        refused
    }

    /// Shadow reranking of a merged read: members whose reranking is not
    /// serving but whose shadow comparison is authorized are grouped as for
    /// serving, and each records how its group's head would have moved.
    /// Metered as shadow work; it can never change the served order.
    fn spawn_group_shadow<K>(
        &self,
        members: &[(String, Member)],
        owners: &[Option<String>],
        merged: &[(K, SearchHit)],
        query: &str,
    ) {
        if query.trim().is_empty() {
            return;
        }
        let shadow_only: Vec<(String, Member)> = members
            .iter()
            .filter(|(_, m)| m.plan.as_ref().is_some_and(|p| p.rerank.is_none()))
            .cloned()
            .collect();
        for group in rerank_groups(&shadow_only, owners, |p| p.shadow.rerank.as_ref()) {
            let head = group_head(&group, owners);
            if head.len() < 2 {
                continue;
            }
            let Some(recorder) = group.members.first().map(|(_, p)| p.recorder.clone()) else {
                continue;
            };
            let stage = shared_stage(&group);
            let hits: Vec<SearchHit> = head.iter().map(|&p| merged[p].1.clone()).collect();
            let served: Vec<(String, String)> = group
                .members
                .iter()
                .map(|(c, _)| {
                    let index = shadow_only
                        .iter()
                        .find(|(m, _)| m == c)
                        .and_then(|(_, m)| m.served_index.clone())
                        .unwrap_or_default();
                    (c.clone(), index)
                })
                .collect();
            let timeout = group
                .members
                .iter()
                .map(|(_, p)| p.timeout)
                .min()
                .unwrap_or_default();
            let query = query.to_string();
            tokio::spawn(async move {
                let outcome = rerank_order(&stage, &query, &hits, Instant::now() + timeout).await;
                for (collection_id, served_index_id) in served {
                    let mut record = ShadowComparison {
                        collection_id,
                        kind: "rerank",
                        query_fingerprint: fingerprint(&query),
                        served_index_id,
                        candidate_index_id: None,
                        outcome: "failed",
                        reason: None,
                        k: hits.len() as u32,
                        overlap_at_k: None,
                        top1_agrees: None,
                        moved_positions: None,
                    };
                    match &outcome.order {
                        Ok(order) => {
                            record.outcome = "compared";
                            record.top1_agrees = Some(order.first() == Some(&0));
                            record.moved_positions =
                                Some(order.iter().enumerate().filter(|(i, o)| i != *o).count()
                                    as u32);
                        }
                        Err(f) => record.reason = Some(f.reason),
                    }
                    recorder.shadow(record).await;
                }
            });
        }
    }
}

/// A build's endpoint failure as a kernel error: budget exhaustion is the
/// daily-cap refusal it is, everything else a content-free provider error.
fn build_failure(f: InferenceFailure) -> munarium_core::KernelError {
    match f.kind {
        FailureKind::BudgetExhausted => munarium_core::KernelError::RateLimited(format!(
            "semantic index build stopped: embedding budget exhausted ({})",
            f.reason
        )),
        _ => munarium_core::KernelError::Provider(format!(
            "semantic index build stopped: embedding stage {} ({})",
            f.kind.state(),
            f.reason
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use munarium_core::retrieval::{LexicalQueryPlan, QUERY_POLICY_VERSION};

    #[test]
    fn passage_batch_preserves_exact_inputs_and_chunk_slots() {
        let pending = ["é\n", "rose", "é\n", "e\u{301}\n", "rose "]
            .into_iter()
            .enumerate()
            .map(|(index, text)| (index.to_string(), text.to_owned()))
            .collect::<Vec<_>>();
        let batch = PassageBatch::pack(&pending, "model", "P: ", 1024).unwrap();
        assert_eq!(
            batch.inputs,
            ["P: é\n", "P: rose", "P: e\u{301}\n", "P: rose "]
        );
        assert_eq!(batch.input_for_chunk, [0, 1, 0, 2, 3]);
    }

    #[test]
    fn passage_batch_bounds_the_full_escaped_body_without_truncating() {
        let model = "model\"β";
        let prefix = "P:\n";
        let pending = [("a".into(), "é\t\\".into()), ("b".into(), "rose".into())];
        let one = serde_json::json!({"model": model, "input": ["P:\né\t\\"]})
            .to_string()
            .len();
        let two = serde_json::json!({"model": model, "input": ["P:\né\t\\", "P:\nrose"]})
            .to_string()
            .len();
        let exact = PassageBatch::pack(&pending, model, prefix, two).unwrap();
        assert_eq!(exact.inputs, ["P:\né\t\\", "P:\nrose"]);
        let split = PassageBatch::pack(&pending, model, prefix, two - 1).unwrap();
        assert_eq!(split.inputs, ["P:\né\t\\"]);
        assert_eq!(split.input_for_chunk, [0]);
        assert!(matches!(
            PassageBatch::pack(&pending, model, prefix, one - 1),
            Err(failure) if failure.kind == FailureKind::InputTooLarge && failure.reason == "request_bytes"
        ));
    }

    fn prepared(original: &str, expanded: &str, weight: f64) -> PreparedSearchQuery {
        PreparedSearchQuery {
            lexical: Some(LexicalQueryPlan {
                original: original.into(),
                expanded: expanded.into(),
                expansion_weight: weight,
                lexemes: vec![],
                demotions: vec![],
                minimum_should_match: 1,
                stop_term_fraction: 0.0,
                policy_version: QUERY_POLICY_VERSION,
            }),
            embedding: None,
            lexical_candidates: 50,
            vector_candidates: 50,
            top_k: 10,
            rrf_k: 60.0,
        }
    }

    #[test]
    fn long_query_variants_share_a_utf8_budget_including_json_framing() {
        let bytes = |inputs: &[String]| {
            serde_json::json!({"model":"fixture","input":inputs})
                .to_string()
                .len()
        };
        let mut regular = vec!["é".repeat(16_000); 2];
        assert!(!fit_inputs(&mut regular, 0, 65536, bytes));
        let mut quoted = vec![
            format!("Q: {}", "\"".repeat(32_000)),
            format!("Q: {}", "é".repeat(16_000)),
        ];
        assert!(bytes(&quoted) > 65536);
        assert!(fit_inputs(&mut quoted, 3, 65536, bytes));
        assert!(bytes(&quoted) <= 65536);
        assert!(quoted.iter().all(|q| q.starts_with("Q: ")));
        assert!(quoted[0].len().abs_diff(quoted[1].len()) <= 1);
        let mut mixed = vec!["small".to_string(), "é".repeat(16_000)];
        assert!(fit_inputs(&mut mixed, 0, 8192, bytes));
        assert_eq!(mixed[0], "small");
        assert!(bytes(&mixed) <= 8192);
    }

    #[test]
    fn query_inputs_follow_the_expansion_weight() {
        let (one, _) = query_inputs(&prepared("a", "a", 0.5), "Q: ");
        assert_eq!(one, vec!["Q: a"]);
        let (orig, _) = query_inputs(&prepared("a", "a b", 0.0), "");
        assert_eq!(orig, vec!["a"]);
        let (exp, _) = query_inputs(&prepared("a", "a b", 1.0), "");
        assert_eq!(exp, vec!["a b"]);
        let (both, w) = query_inputs(&prepared("a", "a b", 0.25), "I:");
        assert_eq!(both, vec!["I:a", "I:a b"]);
        assert!((w - 0.25).abs() < 1e-6);
    }

    #[test]
    fn the_rerank_query_is_the_qwen3_card_format_or_unchanged() {
        let task = "Given a web search query, retrieve relevant passages that answer the query";
        assert_eq!(
            rerank_query(Some(task), "What is the capital of China?").as_bytes(),
            b"<Instruct>: Given a web search query, retrieve relevant passages that answer the query\n<Query>: What is the capital of China?"
        );
        // Unset: the query is sent byte for byte as before.
        assert_eq!(rerank_query(None, "orchid  nebula\n"), "orchid  nebula\n");
    }

    #[test]
    fn the_rerank_identity_records_the_instruction() {
        // Unset keeps the Phase 6 identity: the model name.
        assert_eq!(rerank_identity("m", None), "m");
        let a = rerank_identity("m", Some("find the passage"));
        let b = rerank_identity("m", Some("find the passages"));
        assert!(a.starts_with("m#instruct-"), "{a}");
        assert_eq!(a.len(), "m#instruct-".len() + 32);
        assert_ne!(a, b, "a changed instruction is a changed identity");
        assert_ne!(a, rerank_identity("n", Some("find the passage")));
        assert_eq!(a, rerank_identity("m", Some("find the passage")));
        // The identity carries a digest, never the instruction text.
        assert!(!a.contains("find"));
    }

    #[test]
    fn a_group_reorders_only_within_the_positions_it_held() {
        // Design 8.6: A1, B1, A2, C1 with a reranker preferring A2 to A1.
        let mut fused = vec!["A1", "B1", "A2", "C1"];
        assert!(reorder_within(&mut fused, &[0, 2], &[1, 0]));
        assert_eq!(fused, vec!["A2", "B1", "A1", "C1"]);
        // B's own group cannot move B1 out of B's position.
        assert!(reorder_within(&mut fused, &[1], &[0]));
        assert_eq!(fused, vec!["A2", "B1", "A1", "C1"]);
        // Not a permutation of the head: nothing changes.
        let mut fused = vec!["A1", "B1", "A2", "C1"];
        assert!(!reorder_within(&mut fused, &[0, 2], &[0, 0]));
        assert!(!reorder_within(&mut fused, &[0, 2], &[0]));
        assert_eq!(fused, vec!["A1", "B1", "A2", "C1"]);
    }

    #[test]
    fn shared_inputs_digest_separates_inputs_and_weights() {
        let a = inputs_digest(&["Q: a".into()], 0.0);
        assert_eq!(a, inputs_digest(&["Q: a".into()], 0.0));
        assert_ne!(a, inputs_digest(&["Q:a".into()], 0.0));
        assert_ne!(
            inputs_digest(&["a".into(), "a b".into()], 0.25),
            inputs_digest(&["a".into(), "a b".into()], 0.5)
        );
        assert_ne!(
            inputs_digest(&["ab".into()], 0.0),
            inputs_digest(&["a".into(), "b".into()], 0.0)
        );
    }

    #[test]
    fn a_build_budget_failure_is_the_daily_cap_class() {
        let e = build_failure(failed(FailureKind::BudgetExhausted, "daily_cap"));
        assert!(matches!(e, munarium_core::KernelError::RateLimited(_)));
        let e = build_failure(failed(FailureKind::Unavailable, "transport"));
        assert!(matches!(e, munarium_core::KernelError::Provider(_)));
    }
}
