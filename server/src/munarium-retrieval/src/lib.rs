// SPDX-License-Identifier: Apache-2.0
//! The retrieval coordinator.
//!
//! This crate is the Server integration boundary for retrieval. `munarium-server`
//! depends on it and, from stage 1 onward, never on a storage backend directly
//! (the datastore design).
//!
//! # Why a facade at all
//!
//! Every collection operation that matters — searching, building, verifying,
//! activating, retiring — was an inherent method on the concrete `PgRetrieval`,
//! and `AppState::retrieval_for` returned that concrete type. So there was no
//! seam: adding a second implementation would have left PostgreSQL as the real
//! interface (§3.3). This crate is that seam. It is a concrete facade over the
//! two engines it names, not a trait that other engines can implement.
//!
//! # What this is not, yet
//!
//! In stage 1 this forwards to PostgreSQL and nothing else. `RetrievalMode`
//! parses but is pinned to `Postgres`, the query-preparation step is not here
//! yet, and there is no second backend to dispatch to. That is deliberate: the
//! plan's stage 1 exit is "PostgreSQL remains the only implementation but is
//! genuinely behind the coordinator", proven by every existing test and public
//! behaviour being unchanged. Introducing dispatch and preparation in the same
//! commit as the boundary move would make it impossible for a reviewer to tell
//! the mechanical part from the meaningful part.
//!
//! # The split that matters
//!
//! Not everything here is destined for a trait. Collections, membership, active
//! pointers and source ingress are **PostgreSQL's job in every mode** — the
//! datastore crate explicitly does not own them (§4.1). Only the *search* path
//! gets a second implementation. The methods below are grouped to make that
//! visible, so the eventual trait is obvious rather than negotiated.

// Production code returns typed errors instead of panicking; tests are exempt.
// The policy, its two exemptions and the per-site record are in
// server/docs/panic-boundaries.md (P15/R32).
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

pub mod backfill;
pub mod build_metrics;
pub use munarium_retrieval_pg::changed_rows::changed_rows_from;
/// The decisions of a request, read in one statement.
pub use munarium_retrieval_pg::decisions;
pub use munarium_retrieval_pg::in_parts::passages_in_parts_from;
pub use munarium_retrieval_pg::ListedCollection;
pub use munarium_retrieval_pg::Scope;
pub use munarium_retrieval_pg::REUSE_RECIPE_VERSION;
pub mod capabilities;
pub mod config;
pub mod damage;
pub mod direct;
pub mod executor;
pub mod groups;
pub mod holders;
pub mod inference;
pub mod merge;
pub mod mirror;
pub mod parts;
pub mod routing;
pub mod serving;
pub mod shadow;
pub mod shadow_candidate;
pub mod shadow_exec;

use munarium_core::retrieval::{
    CollectionInfo, HybridQuery, IndexVersion, PreparedSearchQuery, SearchParams, SearchResult,
    SourceInfo,
};
use munarium_core::Result;
use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::run_leases::RunLease;
use munarium_store_pg::search_servers::{Gate, Holders};

/// The cross-collection merge — the engine-neutral pooled fusion, adapted.
///
/// This closed the stage 5 gate the decision log set ("cross-engine fusion is
/// a merge hazard"): the raw-score merge in `munarium-retrieval-pg` is no
/// longer the call site, and the equivalence tests in [`merge`] prove the
/// swap changed nothing in `postgres` mode — every score bit-identical, not
/// merely every top-k.
pub use merge::{merge_hits, merge_hits_weighted};

/// Engine-neutral query-policy helpers.
///
/// Pure functions with no SQL in them, re-exported here so Server names ONE
/// retrieval crate rather than two.
pub use munarium_retrieval_pg::{
    expand_query, lexical_text, number_query_digits, pairs_tsquery, select_collection_indices,
    tsquery_lexemes, word_tokens,
};

/// Which versions a scope must be able to serve, and why. Re-exported so
/// Server reads the policy vocabulary from the coordinator rather than from the
/// PostgreSQL backend.
pub use munarium_retrieval_pg::required::{RequiredReason, RequiredVersionsPolicy};

/// Dates stated for documents: a range to search and the result of an upload.
pub use munarium_retrieval_pg::{DocumentDates, StoredSource};

/// Prepare a query with the built-in embedder. Pure: no SQL and no provider
/// call. Exposed so Server, which names only this retrieval crate, can build a
/// prepared query (for example in tests) without reaching into the PostgreSQL
/// backend.
pub fn prepare_local_query(query: &str, params: &SearchParams) -> PreparedSearchQuery {
    munarium_retrieval_pg::PgRetrieval::prepare_query(
        query,
        params,
        &munarium_retrieval_pg::LocalHashEmbedder,
    )
}

/// The embedding width the built-in embedder produces.
pub use munarium_retrieval_pg::EMBED_DIMS;

/// The candidate pool the PostgreSQL path uses when a request names none.
pub use munarium_retrieval_pg::LEGACY_CANDIDATE_N;

/// The semantic index vocabulary (ClearView IR-2), re-exported so Server
/// names one retrieval crate.
pub use munarium_retrieval_pg::semantic::{
    SemanticCoverage, SemanticSpace, SEMANTIC_DIMENSIONS, SEMANTIC_DIMS,
};

/// Which engine serves user traffic. Parsed from `MUNARIUM_RETRIEVAL_MODE`.
///
/// `Postgres` is the default and the rollback path, and it is what a missing or
/// invalid configuration resolves to — a retrieval mode that fails open onto an
/// unproven engine would be the wrong kind of convenience (§9.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RetrievalMode {
    /// Existing PostgreSQL only.
    #[default]
    Postgres,
    /// PostgreSQL serves; a verified datastore artifact is also built.
    Mirror,
    /// As `Mirror`, plus sampled datastore queries for comparison. The
    /// PostgreSQL response is still what the caller receives.
    Shadow,
    /// Datastore serves the scopes the rollout selector routes to it.
    Datastore,
}

impl RetrievalMode {
    /// Parse, falling back to `Postgres`. An unrecognised value is a
    /// configuration error the caller should surface, but it must never
    /// silently select a non-default engine, so this returns the default and
    /// reports whether the input was recognised.
    pub fn parse(raw: &str) -> (Self, bool) {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "postgres" => (Self::Postgres, true),
            "mirror" => (Self::Mirror, true),
            "shadow" => (Self::Shadow, true),
            "datastore" => (Self::Datastore, true),
            _ => (Self::Postgres, false),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Postgres => "postgres",
            Self::Mirror => "mirror",
            Self::Shadow => "shadow",
            Self::Datastore => "datastore",
        }
    }
}

/// What actually executed for one search (R1, opt-in disclosure).
///
/// The provenance envelope says what the index was; this says how the query
/// ran. `None` is "not measured", never zero: PostgreSQL does not report what
/// each leg fetched or whether it exhausted the eligible set, so those stay
/// unknown even on an empty result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchExecution {
    /// `postgresql` or `datastore`: the engine that served the hits.
    pub engine: &'static str,
    /// The lexical score domain of that engine. Scores from different
    /// domains are not comparable.
    pub lexical_domain: &'static str,
    /// The legs the engine ran, lexical first.
    pub legs: Vec<LegExecution>,
    /// The configured inference stages of an enrolled collection and what
    /// each did (ClearView IR-0). Empty for every unenrolled read.
    pub stages: Vec<inference::StageReceipt>,
}

/// One retrieval leg's observations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LegExecution {
    /// `lexical` or `vector`.
    pub leg: &'static str,
    /// The candidate pool requested from the engine for this leg.
    pub candidate_limit: Option<u64>,
    /// Candidates the engine returned before fusion; `None` = not measured.
    pub fetched: Option<u64>,
    /// Whether the engine exhausted the eligible set; `None` = unknown.
    pub exhausted: Option<bool>,
}

impl SearchExecution {
    /// PostgreSQL collection search: the legs the prepared query asked for,
    /// at its per-leg pool sizes. Fetch counts and exhaustion are unmeasured.
    pub fn postgres(prepared: &PreparedSearchQuery) -> Self {
        let leg = |leg, limit: i64| LegExecution {
            leg,
            candidate_limit: Some(u64::try_from(limit).unwrap_or(0)),
            fetched: None,
            exhausted: None,
        };
        let mut legs = Vec::new();
        if prepared.lexical.is_some() {
            legs.push(leg("lexical", prepared.lexical_candidates));
        }
        if prepared.embedding.is_some() {
            legs.push(leg("vector", prepared.vector_candidates));
        }
        Self {
            engine: "postgresql",
            lexical_domain: merge::PG_LEXICAL_DOMAIN,
            legs,
            stages: Vec::new(),
        }
    }

    /// The PostgreSQL legacy shape-scoped search: always both legs at the
    /// fixed legacy pool size.
    pub fn postgres_legacy() -> Self {
        let leg = |leg| LegExecution {
            leg,
            candidate_limit: Some(munarium_retrieval_pg::LEGACY_CANDIDATE_N.unsigned_abs()),
            fetched: None,
            exhausted: None,
        };
        Self {
            engine: "postgresql",
            lexical_domain: merge::PG_LEXICAL_DOMAIN,
            legs: vec![leg("lexical"), leg("vector")],
            stages: Vec::new(),
        }
    }

    /// A datastore artifact execution: exactly the legs the engine recorded
    /// work for, with its own observations. A leg it did not run is absent.
    pub fn datastore(work: &shadow::PhaseLatency) -> Self {
        let leg = |leg, d: &munarium_datastore::diagnostics::CandidateDiagnostics| LegExecution {
            leg,
            candidate_limit: Some(d.candidate_limit as u64),
            fetched: Some(d.fetched as u64),
            exhausted: d.exhausted,
        };
        let mut legs = Vec::new();
        if let Some(d) = &work.lexical_work {
            legs.push(leg("lexical", d));
        }
        if let Some(d) = &work.vector_work {
            legs.push(leg("vector", d));
        }
        Self {
            engine: "datastore",
            lexical_domain: DATASTORE_LEXICAL_DOMAIN,
            legs,
            stages: Vec::new(),
        }
    }
}

/// The datastore's lexical score domain, as reported by
/// [`Retrieval::search_collection_measured`].
pub const DATASTORE_LEXICAL_DOMAIN: &str = "datastore/bm25/munarium-en@1";

/// A cloneable, tenant-scoped retrieval handle.
///
/// Cheap to clone, like the `PgRetrieval` it currently wraps — the session
/// plane fans one out per collection to search concurrently.
#[derive(Clone)]
pub struct Retrieval {
    pg: PgRetrieval,
    collection_filter: Option<std::sync::Arc<CollectionFilter>>,
    mode: RetrievalMode,
    /// Present only in `datastore` mode with the plane's prerequisites met.
    /// Absent, every search forwards to PostgreSQL — which is also what an
    /// UNSELECTED scope does in datastore mode; the difference is that a
    /// selected scope with no plane fails rather than falling back.
    serving: Option<std::sync::Arc<serving::ServingPlane>>,
    /// Supplies enrolled collections' inference plans (ClearView IR-0).
    /// Absent, every collection search is the v1.4 path.
    governor: Option<std::sync::Arc<dyn inference::InferenceGovernor>>,
    /// The initiating caller endpoint attempts are attributed to (I2).
    caller: Option<std::sync::Arc<str>>,
    /// Search Servers that need a version open before it becomes active.
    gate: Option<std::sync::Arc<Gate>>,
}

/// What an activation did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activation {
    Active,
    /// It becomes active as soon as every live search Server has it open.
    Waits,
    /// Another version is in use than the caller expected.
    Changed,
}

impl Activation {
    fn of(activated: bool) -> Self {
        if activated {
            Self::Active
        } else {
            Self::Changed
        }
    }

    fn waits(recorded: bool) -> Self {
        if recorded {
            Self::Waits
        } else {
            Self::Changed
        }
    }
}

type CollectionFilter = dyn Fn(&CollectionInfo) -> bool + Send + Sync;

impl Retrieval {
    /// Narrow this handle, including its clones. Resolve both names and ids
    /// against the same view, as if excluded collections did not exist.
    pub fn with_collection_filter(
        mut self,
        allowed: impl Fn(&CollectionInfo) -> bool + Send + Sync + 'static,
    ) -> Self {
        let previous = self.collection_filter.take();
        self.collection_filter = Some(std::sync::Arc::new(move |info| {
            previous.as_ref().is_none_or(|prior| prior(info)) && allowed(info)
        }));
        self
    }

    fn visible(&self, info: CollectionInfo, reference: &str) -> Result<CollectionInfo> {
        if self
            .collection_filter
            .as_ref()
            .is_some_and(|allows| !allows(&info))
        {
            return Err(munarium_core::KernelError::NotFound {
                kind: "collection",
                id: reference.to_string(),
            });
        }
        Ok(info)
    }

    /// Build a coordinator over the PostgreSQL reference backend.
    pub fn new(pg: PgRetrieval, mode: RetrievalMode) -> Self {
        Self {
            pg,
            mode,
            serving: None,
            governor: None,
            caller: None,
            gate: None,
            collection_filter: None,
        }
    }

    /// Have every live search Server open a version before it becomes active.
    pub fn with_search_gate(mut self, gate: std::sync::Arc<Gate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// Attach the datastore serving plane. Only meaningful in
    /// `datastore` mode; in any other mode the dispatch never consults it.
    pub fn with_serving(mut self, plane: std::sync::Arc<serving::ServingPlane>) -> Self {
        self.serving = Some(plane);
        self
    }

    pub fn mode(&self) -> RetrievalMode {
        self.mode
    }

    /// Escape hatch to the reference backend.
    ///
    /// It exists because stage 1 moves the boundary without moving every
    /// behaviour across it in one commit, and a half-moved boundary with no
    /// escape hatch produces worse code than an honest one. Each remaining
    /// caller is a stage 1 follow-up; when there are none, this goes.
    pub fn reference(&self) -> &PgRetrieval {
        &self.pg
    }

    /// Select the exact-span recipe for one build while keeping the facade's
    /// serving and activation policy.
    pub fn with_exact_spans(mut self, max_chars: usize) -> Self {
        self.pg = self.pg.with_exact_spans(max_chars);
        self
    }

    /// As [`munarium_retrieval_pg::PgRetrieval::with_passages_in_parts_from`].
    pub fn with_passages_in_parts_from(mut self, passages: Option<u64>) -> Self {
        self.pg = self.pg.with_passages_in_parts_from(passages);
        self
    }

    /// As [`munarium_retrieval_pg::PgRetrieval::with_changed_rows_from`].
    pub fn with_changed_rows_from(mut self, passages: Option<u64>) -> Self {
        self.pg = self.pg.with_changed_rows_from(passages);
        self
    }

    pub fn with_extraction_reuse(mut self, enabled: bool) -> Self {
        self.pg = self.pg.with_extraction_reuse(enabled);
        self
    }

    pub async fn assert_scope_readable(&self, kind: &str, id: &str) -> Result<()> {
        self.pg.assert_scope_readable(kind, id).await
    }

    pub async fn assert_sources_readable(&self, ids: &[String]) -> Result<()> {
        self.pg.assert_sources_readable(ids).await
    }

    pub async fn assert_collection_version_readable(
        &self,
        collection: &str,
        version: &str,
    ) -> Result<()> {
        self.pg
            .assert_collection_version_readable(collection, version)
            .await
    }

    /// The letter-prefixed number lexemes the permitted collections' own
    /// indexes hold for these digit runs (2026-08-30, §13.5 entry 25).
    ///
    /// Forwarded rather than reached around: the caller is the turn pipeline,
    /// and it talks to the coordinator.
    pub async fn number_form_lexemes(
        &self,
        collections: &[CollectionInfo],
        digits: &[String],
    ) -> Result<Vec<String>> {
        self.pg.number_form_lexemes(collections, digits).await
    }

    /// Scan a freshly built index for its letter-prefixed number lexemes.
    ///
    /// Called at cutover so the table is warm; a failure is a warning, not a
    /// build failure, because the lookup populates lazily.
    pub async fn record_number_lexemes(&self, collection_id: &str, index_id: &str) -> Result<()> {
        self.pg.record_number_lexemes(collection_id, index_id).await
    }

    /// The same, for the lexeme-frequency table the stop-term fraction reads.
    pub async fn record_lexeme_frequency(&self, collection_id: &str, index_id: &str) -> Result<()> {
        self.pg
            .record_lexeme_frequency(collection_id, index_id)
            .await
    }

    // -- derived-index builds --------------------------------------
    //
    // A mirror reads chunks PostgreSQL already committed, so these are
    // PostgreSQL-shaped by definition. They live on the coordinator anyway,
    // because the alternative is Server naming `munarium_retrieval_pg` to run a
    // build — which is exactly the boundary stage 1 exists to hold.

    /// Mirror every serving-required version of one collection.
    pub async fn backfill_collection(
        &self,
        ctx: &crate::mirror::MirrorContext,
        collection_id: &str,
        policy: RequiredVersionsPolicy,
        pin_horizon_secs: i64,
    ) -> Result<crate::backfill::BackfillReport> {
        crate::backfill::backfill_collection(ctx, &self.pg, collection_id, policy, pin_horizon_secs)
            .await
    }

    /// Mirror one index version, collection-scoped or legacy shape-scoped.
    ///
    /// Which one it is comes from the version's OWN row, not from the caller: a
    /// caller that had to know would be able to get it wrong, and the two read
    /// different chunk tables.
    pub async fn rebuild_version(
        &self,
        ctx: &crate::mirror::MirrorContext,
        index_version_id: &str,
    ) -> Result<crate::mirror::MirrorOutcome> {
        let facts = self.pg.version_facts(index_version_id).await?;
        let target = match &facts.collection_id {
            Some(collection_id) => crate::mirror::MirrorTarget::Collection { collection_id },
            None => crate::mirror::MirrorTarget::LegacyShape {
                shape_ref: &facts.shape_ref,
            },
        };
        crate::backfill::backfill_one(ctx, &self.pg, target, index_version_id).await
    }

    // -- search -------------------------------------------------------------
    // The only group that gets a second implementation. When the datastore
    // backend lands, these dispatch on the rollout selector; everything below
    // stays PostgreSQL in every mode.

    /// Prepare a query ONCE for a whole request.
    ///
    /// The coordinator owns this, not a backend, for two reasons. The cheap
    /// one: `search_collection` used to derive the expansion and the query
    /// vector internally, so an N-collection fan-out embedded the same query N
    /// times. The one that matters: in shadow mode PostgreSQL and Datastore
    /// answer the SAME request, and if each derived its own plan and its own
    /// vector, a difference in results could not be attributed to the engine --
    /// which is the only thing shadow mode exists to measure.
    ///
    /// "Owns" here is orchestration, not implementation: the embedder is
    /// injected, so provider credentials stay in Server and the datastore crate
    /// never depends on them.
    pub fn prepare_query(&self, query: &str, params: &SearchParams) -> PreparedSearchQuery {
        prepare_local_query(query, params)
    }

    /// Search one collection with an already prepared query.
    ///
    /// The fan-out path: prepare once, then call this per collection. In
    /// `datastore` mode this is where the dispatch happens: the rollout
    /// selector routes the scope, a selected scope is served from its
    /// `serving`-bound artifact with NO fallback (§9.1 — a failure there is
    /// `datastore-unavailable`, never a silent PostgreSQL answer), and an
    /// unselected scope continues on PostgreSQL by policy.
    pub async fn search_collection_prepared(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_version: Option<&str>,
    ) -> Result<SearchResult> {
        self.search_collection_measured(collection_id, prepared, index_version)
            .await
            .map(|(result, _)| result)
    }

    /// Return the lexical measurement domain chosen by the actual dispatch.
    /// Consumers must not compare PostgreSQL rank magnitudes to Datastore BM25.
    pub async fn search_collection_measured(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_version: Option<&str>,
    ) -> Result<(SearchResult, &'static str)> {
        self.search_governed(
            collection_id,
            prepared,
            index_version,
            inference::ReadKind::FanOut,
            None,
        )
        .await
        .map(|(result, execution)| (result, execution.lexical_domain))
    }

    /// Search one collection and report what actually executed (R1).
    ///
    /// The same dispatch as [`Self::search_collection_prepared`]: the hits are
    /// identical, and the [`SearchExecution`] records the engine that served
    /// them, the legs it ran and what each leg observed. A count or an
    /// exhaustion state the engine did not measure is `None` (unknown), never
    /// a guessed zero or `false`.
    ///
    /// This is a single-collection read: an enrolled collection's reranking
    /// stage applies here, and its stage receipts are in the execution.
    pub async fn search_collection_disclosed(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_version: Option<&str>,
    ) -> Result<(SearchResult, SearchExecution)> {
        self.search_governed(
            collection_id,
            prepared,
            index_version,
            inference::ReadKind::Single,
            None,
        )
        .await
    }

    /// The v1.4 engine dispatch for one collection, with no inference stage.
    pub(crate) async fn search_collection_dispatch(
        &self,
        collection_id: &str,
        prepared: &PreparedSearchQuery,
        index_version: Option<&str>,
        decided: Option<&decisions::IndexDecision>,
    ) -> Result<(SearchResult, SearchExecution)> {
        match (decided, index_version) {
            (Some(decided), _) => decided.assert_readable()?,
            (None, Some(version)) => {
                self.pg
                    .assert_collection_version_readable(collection_id, version)
                    .await?
            }
            (None, None) => {
                self.pg
                    .assert_scope_readable("collection", collection_id)
                    .await?
            }
        }
        if self.mode == RetrievalMode::Datastore {
            let Some(plane) = &self.serving else {
                // Fail closed, not over to PostgreSQL: without the selector
                // this handle cannot tell a selected scope from an unselected
                // one, and guessing would let a broken replica silently serve
                // a selected scope from the wrong engine (§9.1). The replica
                // is unready for the same reason; a request that reaches it
                // anyway gets the truth.
                return Err(munarium_core::KernelError::DatastoreUnavailable(
                    "this replica is in datastore mode with no datastore plane".into(),
                ));
            };
            {
                if plane
                    .routes_to_datastore("collection", collection_id)
                    .await?
                {
                    // The LOGICAL version comes from the same control-plane
                    // read the PostgreSQL path performs; only the physical
                    // artifact is the datastore's choice.
                    let (version_id, watermark) = self
                        .decided_version(collection_id, index_version, decided)
                        .await?;
                    let prepared = std::sync::Arc::new(prepared.clone());
                    return plane
                        .search_observed(
                            &self.pg,
                            ("collection", collection_id),
                            &version_id,
                            watermark as u64,
                            &prepared,
                        )
                        .await
                        .map(|(result, work)| (result, SearchExecution::datastore(&work)));
                }
            }
        }
        match decided {
            Some(decided) => {
                self.pg
                    .search_collection_decided(collection_id, prepared, decided, None)
                    .await
            }
            None => {
                self.pg
                    .search_collection_prepared(collection_id, prepared, index_version)
                    .await
            }
        }
        .map(|result| (result, SearchExecution::postgres(prepared)))
    }

    /// Search one collection, preparing inline.
    ///
    /// The single-collection path (one REST search, one legacy query). A
    /// fan-out must use `prepare_query` + `search_collection_prepared` instead,
    /// or it pays for the embedding once per collection.
    ///
    /// A thin wrapper over the prepared path so the datastore dispatch is the
    /// same one: this used to call PostgreSQL directly, which in `datastore`
    /// mode answered a selected scope from one engine over REST and from the
    /// other over the session plane — the two-engines-under-one-scope
    /// situation §9.1 forbids.
    pub async fn search_collection(
        &self,
        collection_id: &str,
        query: &str,
        params: SearchParams,
        index_version: Option<&str>,
    ) -> Result<SearchResult> {
        let prepared = self.prepare_query(query, &params);
        self.search_collection_disclosed(collection_id, &prepared, index_version)
            .await
            .map(|(result, _)| result)
    }

    /// The legacy shape-scoped hybrid search.
    ///
    /// In `datastore` mode the same dispatch as the collection path applies:
    /// the selector routes on scope kind `shape`, a selected shape is served
    /// from its `serving`-bound artifact with no fallback, and the version
    /// resolution stays PostgreSQL's (`resolve_index` — the active LEGACY
    /// version, `collection_id IS NULL`, never a collection's).
    pub async fn hybrid_search(&self, q: HybridQuery) -> Result<SearchResult> {
        self.hybrid_search_disclosed(q)
            .await
            .map(|(result, _)| result)
    }

    /// [`Self::hybrid_search`] with its [`SearchExecution`] (R1). The
    /// PostgreSQL legacy path runs both legs at
    /// [`munarium_retrieval_pg::LEGACY_CANDIDATE_N`] candidates and does not
    /// measure what each fetched.
    pub async fn hybrid_search_disclosed(
        &self,
        q: HybridQuery,
    ) -> Result<(SearchResult, SearchExecution)> {
        self.pg.assert_scope_readable("shape", &q.shape_ref).await?;
        if self.mode == RetrievalMode::Datastore {
            let Some(plane) = &self.serving else {
                return Err(munarium_core::KernelError::DatastoreUnavailable(
                    "this replica is in datastore mode with no datastore plane".into(),
                ));
            };
            if plane.routes_to_datastore("shape", &q.shape_ref).await? {
                let (version_id, watermark) = self
                    .pg
                    .resolve_index(&q.shape_ref, q.index_version.as_deref())
                    .await?;
                // The legacy path's fixed knobs, restated: candidate pools of
                // 50 per leg, RRF at 60, the caller's top_k. The query is
                // prepared through the same embedder the artifact was built
                // with; legacy searches carry no expansion rules.
                let params = SearchParams {
                    top_k: if q.top_k == 0 { 10 } else { q.top_k },
                    ..SearchParams::default()
                };
                let prepared = std::sync::Arc::new(self.prepare_query(&q.query, &params));
                return plane
                    .search_observed(
                        &self.pg,
                        ("shape", &q.shape_ref),
                        &version_id,
                        watermark,
                        &prepared,
                    )
                    .await
                    .map(|(result, work)| (result, SearchExecution::datastore(&work)));
            }
        }
        self.pg
            .hybrid_search(q)
            .await
            .map(|result| (result, SearchExecution::postgres_legacy()))
    }

    /// The active index version for a shape.
    pub async fn index_version(&self, shape_ref: &str) -> Result<IndexVersion> {
        self.pg.index_version(shape_ref).await
    }

    /// Normalized query lexemes, as `plainto_tsquery` prints them.
    ///
    /// Backend-specific today: it round-trips through PostgreSQL. stage 1's
    /// query-preparation step lifts this into a `LexicalQueryPlan` the
    /// coordinator builds once and hands to every backend, at which point this
    /// stops being a retrieval method at all.
    pub async fn query_lexemes(&self, text: &str) -> Result<Vec<String>> {
        self.pg.query_lexemes(text).await
    }

    // -- collections: PostgreSQL in every mode ------------------------------

    pub async fn ensure_collection(
        &self,
        name: &str,
        shape_ref: &str,
        access_level: i32,
        compartments: &[String],
        description: Option<&str>,
    ) -> Result<CollectionInfo> {
        self.pg
            .ensure_collection(name, shape_ref, access_level, compartments, description)
            .await
    }

    pub async fn collection_by_id(&self, id: &str) -> Result<CollectionInfo> {
        self.visible(self.pg.collection_by_id(id).await?, id)
    }

    pub async fn collection_by_name(&self, name: &str) -> Result<CollectionInfo> {
        self.visible(self.pg.collection_by_name(name).await?, name)
    }

    /// The decisions of one search, read in one statement on the primary. A
    /// collection this handle must not see counts as missing, so a reference
    /// that is the id of one can still be the name of another.
    pub async fn search_decisions(
        &self,
        ask: decisions::SearchQuestion<'_>,
    ) -> Result<decisions::SearchDecisions> {
        let mut read = self.pg.search_decisions(ask).await?;
        if let Some(allows) = &self.collection_filter {
            for named in &mut read.collections {
                named.retain(|c| allows(&c.info));
            }
        }
        Ok(read)
    }

    pub async fn list_collections(&self) -> Result<Vec<CollectionInfo>> {
        let mut rows = self.pg.list_collections().await?;
        if let Some(allows) = &self.collection_filter {
            rows.retain(|info| allows(info));
        }
        Ok(rows)
    }

    /// Every collection with what a list shows of it, in one statement.
    pub async fn listed_collections(&self) -> Result<Vec<ListedCollection>> {
        Ok(self.allowed(self.pg.listed_collections().await?))
    }

    /// The collections with one of these ids or names, in one statement. A
    /// reference can be the id of one collection and the name of another.
    pub async fn referenced_collections(
        &self,
        references: &[&str],
    ) -> Result<Vec<ListedCollection>> {
        Ok(self.allowed(self.pg.referenced_collections(references).await?))
    }

    fn allowed(&self, mut listed: Vec<ListedCollection>) -> Vec<ListedCollection> {
        if let Some(allows) = &self.collection_filter {
            listed.retain(|c| allows(&c.info));
        }
        listed
    }

    pub async fn bind_source(
        &self,
        collection_id: &str,
        source_id: &str,
        bound_by_uid: Option<&str>,
    ) -> Result<bool> {
        self.pg
            .bind_source(collection_id, source_id, bound_by_uid)
            .await
    }

    /// Bind many explicitly selected sources.
    pub async fn bind_sources(
        &self,
        collection_id: &str,
        source_ids: &[String],
        bound_by_uid: Option<&str>,
    ) -> Result<u64> {
        self.pg
            .bind_sources(collection_id, source_ids, bound_by_uid)
            .await
    }

    pub async fn bind_expanded_source(
        &self,
        collection: &str,
        source: &str,
        uid: &str,
    ) -> Result<()> {
        self.pg
            .bind_sources_with_origin(collection, &[source.to_owned()], Some(uid), false)
            .await
            .map(|_| ())
    }

    pub async fn bind_matching_sources(
        &self,
        collection: &str,
        prefix: Option<&str>,
        media_types: &[String],
    ) -> Result<()> {
        self.pg
            .bind_matching_sources(collection, prefix, media_types)
            .await
    }

    pub async fn collection_source_count(&self, collection_id: &str) -> Result<i64> {
        self.pg.collection_source_count(collection_id).await
    }

    // -- index lifecycle: PostgreSQL in every mode --------------------------
    // Activation changes the collection's logical active-version pointer, which
    // is control-plane truth. A physical binding is a separate operation that
    // does not exist yet (§7.3) and must never be conflated with this one.

    pub async fn active_collection_index(&self, collection_id: &str) -> Result<Option<String>> {
        self.pg.active_collection_index(collection_id).await
    }

    /// The active index of each of these collections that has one.
    pub async fn active_collection_indexes(
        &self,
        collection_ids: &[&str],
    ) -> Result<std::collections::HashMap<String, String>> {
        self.pg.active_collection_indexes(collection_ids).await
    }

    pub async fn build_collection_index(
        &self,
        collection_id: &str,
        max_chars: usize,
        watermark_seq: u64,
        activate: bool,
    ) -> Result<IndexVersion> {
        if activate {
            self.guard_build_and_activate("collection", collection_id)
                .await?;
        }
        self.pg
            .build_collection_index(collection_id, max_chars, watermark_seq, activate)
            .await
    }

    /// Activates at once. If a search Server does not have the version open,
    /// it opens it now and the caller tries again later.
    pub async fn activate_collection_index(
        &self,
        collection_id: &str,
        index_id: &str,
    ) -> Result<()> {
        let scope = Scope::Collection(collection_id);
        self.need_open(scope, index_id).await?;
        self.pg
            .activate_collection_index(collection_id, index_id)
            .await
    }

    async fn need_open(&self, scope: Scope<'_>, index_id: &str) -> Result<()> {
        if let Some((gate, holders)) = self.guard_activation(scope, index_id).await? {
            self.pg
                .open_on_search_servers(&gate, scope, index_id)
                .await?;
            return Err(munarium_core::KernelError::InvalidInput(format!(
                "{} of {} live search Servers have version {index_id} open. They open it now; try again in a minute",
                holders.open, holders.live
            )));
        }
        Ok(())
    }

    /// The same for a run, which has to hold its lease until the commit.
    pub async fn activate_collection_index_under(
        &self,
        lease: &RunLease,
        collection_id: &str,
        index_id: &str,
    ) -> Result<Activation> {
        let scope = Scope::Collection(collection_id);
        if let Some((gate, _)) = self.guard_activation(scope, index_id).await? {
            self.pg
                .activate_when_held_under(lease, &gate, scope, index_id)
                .await?;
            return Ok(Activation::Waits);
        }
        self.pg
            .activate_collection_index_under(lease, collection_id, index_id)
            .await?;
        Ok(Activation::Active)
    }

    /// §7.3 logical activation, as a compare-and-swap: activate `index_id`
    /// only if the CURRENT active version is still `expected_active`.
    /// `Changed` is the superseded-build outcome — the pointer moved under
    /// this build, nothing was changed, and the built version stays valid.
    pub async fn activate_collection_index_cas(
        &self,
        collection_id: &str,
        index_id: &str,
        expected_active: Option<&str>,
    ) -> Result<Activation> {
        let scope = Scope::Collection(collection_id);
        if let Some((gate, _)) = self.guard_activation(scope, index_id).await? {
            let waits = self
                .pg
                .activate_when_held(&gate, scope, index_id, expected_active)
                .await?;
            return Ok(Activation::waits(waits));
        }
        let activated = self
            .pg
            .activate_collection_index_cas(collection_id, index_id, expected_active)
            .await?;
        Ok(Activation::of(activated))
    }

    /// Serialize a reviewed activation with the version comparison.
    pub async fn lock_collection_activation(
        &self,
        tx: &mut munarium_retrieval_pg::ActivationTransaction<'_>,
        collection_id: &str,
    ) -> Result<()> {
        self.pg.lock_collection_activation(tx, collection_id).await
    }

    /// Keep the serving guard and consume the decision in the same
    /// transaction as the active pointer update.
    pub async fn activate_collection_index_cas_in(
        &self,
        tx: &mut munarium_retrieval_pg::ActivationTransaction<'_>,
        collection_id: &str,
        index_id: &str,
        expected_active: Option<&str>,
    ) -> Result<Activation> {
        let scope = Scope::Collection(collection_id);
        if let Some((gate, _)) = self.guard_activation(scope, index_id).await? {
            let waits = self
                .pg
                .activate_when_held_in(tx, &gate, scope, index_id, expected_active)
                .await?;
            return Ok(Activation::waits(waits));
        }
        let activated = self
            .pg
            .activate_collection_index_cas_in(tx, collection_id, index_id, expected_active)
            .await?;
        Ok(Activation::of(activated))
    }

    /// Whether `scope` is one the rollout selector routes to the datastore
    /// on THIS replica — `Ok(false)` in every other mode, `Err` for a
    /// datastore-mode replica with no plane (it cannot tell, and guessing is
    /// how a broken replica activates an unservable version).
    async fn scope_is_datastore_served(&self, scope_kind: &str, scope_id: &str) -> Result<bool> {
        if self.mode != RetrievalMode::Datastore {
            return Ok(false);
        }
        let Some(plane) = &self.serving else {
            return Err(munarium_core::KernelError::DatastoreUnavailable(
                "this replica is in datastore mode with no datastore plane and cannot tell which engine serves this scope"
                    .into(),
            ));
        };
        plane.routes_to_datastore(scope_kind, scope_id).await
    }

    /// §7.3 logical activation step 3: for a scope the rollout selector
    /// routes to the datastore, the candidate version must hold a `serving`
    /// binding whose artifact is verified — a verified artifact with no
    /// binding is not servable, and activating it would make the scope
    /// unservable at the moment of cutover. PostgreSQL-served scopes are
    /// untouched: "PostgreSQL mode does not consult bindings."
    ///
    /// `scope_kind` is `collection` or `shape`: the legacy shape path is
    /// routed by the same selector (`hybrid_search`) and so needs the same
    /// guard — an unguarded legacy activation on a datastore-served shape
    /// was the one way left to activate a version with no binding.
    ///
    /// `Some` if it then still has to wait for search Servers.
    async fn guard_activation(
        &self,
        scope: Scope<'_>,
        index_id: &str,
    ) -> Result<Option<(std::sync::Arc<Gate>, Holders)>> {
        let (Some(artifact), Some(gate)) = (self.servable(scope, index_id).await?, &self.gate)
        else {
            return Ok(None);
        };
        let holders = self.pg.holders(gate, index_id, &artifact).await?;
        if !gate.admits(holders) {
            return Ok(Some((gate.clone(), holders)));
        }
        if holders.live < i64::from(gate.listed) {
            tracing::warn!(
                scope_kind = scope.kind(),
                scope_id = scope.id(),
                index_id,
                live = holders.live,
                listed = gate.listed,
                "a version becomes active while search Servers are missing"
            );
        }
        Ok(None)
    }

    /// Refuses a version that could not answer if it were active. The artifact
    /// is what the search Servers need, or `None` if PostgreSQL answers.
    pub async fn servable(&self, scope: Scope<'_>, index_id: &str) -> Result<Option<String>> {
        let (scope_kind, scope_id) = (scope.kind(), scope.id());
        if scope_kind == "collection" {
            self.pg
                .assert_collection_version_readable(scope_id, index_id)
                .await?;
        } else {
            self.pg.assert_scope_readable(scope_kind, scope_id).await?;
        }
        if !self.scope_is_datastore_served(scope_kind, scope_id).await? {
            return Ok(None);
        }
        // scope_is_datastore_served answers true only with a plane; should
        // that ever change, fail closed with its own no-plane error rather
        // than panic.
        let Some(plane) = self.serving.as_ref() else {
            return Err(munarium_core::KernelError::DatastoreUnavailable(
                "this replica is in datastore mode with no datastore plane; activation cannot verify the serving binding it requires"
                    .into(),
            ));
        };
        match plane
            .executor
            .catalog
            .binding(index_id, munarium_store_pg::artifacts::BindingSlot::Serving)
            .await?
        {
            None => {
                let rebuild = "build and promote its artifact before activating";
                let how = plane
                    .executor
                    .catalog
                    .how_to_bind(index_id, rebuild)
                    .await?;
                Err(munarium_core::KernelError::InvalidInput(format!(
                    "{scope_kind} {scope_id} is datastore-served and version {index_id} has no serving binding; {how}"
                )))
            }
            Some(b) => {
                let verified = plane
                    .executor
                    .catalog
                    .artifact(index_id, &b.artifact_id)
                    .await?
                    .map(|r| r.state == munarium_store_pg::artifacts::ArtifactState::Verified)
                    .unwrap_or(false);
                let semantic = match scope_kind {
                    "collection" => self.pg.semantic_identity(index_id).await?,
                    _ => None,
                };
                let rebuild = "build its artifact again and promote it before activating";
                if let Some((space, _)) = semantic {
                    if !plane.holds_space(index_id, &space).await? {
                        let how = plane.executor.catalog.advice(index_id, rebuild).await?;
                        return Err(munarium_core::KernelError::InvalidInput(format!(
                            "{scope_kind} {scope_id} is datastore-served and version {index_id}'s serving-bound artifact holds no vectors of {space}; {how}"
                        )));
                    }
                }
                if !verified {
                    return Err(munarium_core::KernelError::InvalidInput(format!(
                        "{scope_kind} {scope_id} is datastore-served and version {index_id}'s serving-bound artifact is not verified; re-verify or re-promote first"
                    )));
                }
                let parts = plane
                    .executor
                    .catalog
                    .parts(index_id, &b.artifact_id)
                    .await?;
                if parts
                    .iter()
                    .any(|part| part.state != munarium_store_pg::artifacts::ArtifactState::Verified)
                {
                    let how = plane.executor.catalog.advice(index_id, rebuild).await?;
                    return Err(munarium_core::KernelError::InvalidInput(format!(
                        "{scope_kind} {scope_id} is datastore-served and a part of version {index_id}'s serving-bound artifact is not verified; {how}"
                    )));
                }
                if let Some(damage) = &plane.executor.damage {
                    let mut pins = vec![(index_id, b.artifact_id.as_str())];
                    pins.extend(
                        parts.iter().map(|part| {
                            (part.index_version_id.as_str(), part.artifact_id.as_str())
                        }),
                    );
                    let admitted = damage.ledger.admit_all(&pins).await?;
                    if let Some((pin, incident)) = admitted
                        .iter()
                        .find_map(|pin| Some((pin, pin.blocked_by.as_ref()?)))
                    {
                        return Err(munarium_core::KernelError::ArtifactBlocked(format!(
                            "artifact {} of version {index_id} is blocked by integrity incident {incident}",
                            pin.artifact_id
                        )));
                    }
                }
                Ok(Some(b.artifact_id))
            }
        }
    }

    /// The build-then-activate-inline paths (`build_index` /
    /// `build_collection_index` with `activate: true`) activate a version
    /// that does not exist until the build finishes, so there is no binding
    /// to inspect up front — and a PostgreSQL-only build can never produce
    /// one. On a datastore-served scope that combination is refused before
    /// any work is done; the caller builds without activating, mirrors or
    /// promotes the artifact, and activates through the guarded path.
    async fn guard_build_and_activate(&self, scope_kind: &str, scope_id: &str) -> Result<()> {
        if self.scope_is_datastore_served(scope_kind, scope_id).await? {
            return Err(munarium_core::KernelError::InvalidInput(format!(
                "{scope_kind} {scope_id} is datastore-served; a PostgreSQL build cannot activate inline because the version would have no serving binding — build with activate=false, promote its artifact, then activate"
            )));
        }
        Ok(())
    }

    /// Build a collection DIRECTLY: one extraction pass fans to the
    /// PostgreSQL chunk tables and the datastore artifact, and the version's
    /// identity is the `idx2-` hash of the real build spec.
    pub async fn build_collection_direct(
        &self,
        ctx: &crate::mirror::MirrorContext,
        collection_id: &str,
        max_chars: usize,
        watermark_seq: u64,
    ) -> Result<crate::direct::DirectBuildOutcome> {
        crate::direct::build_collection_direct(
            ctx,
            &self.pg,
            collection_id,
            max_chars,
            watermark_seq,
        )
        .await
    }

    pub async fn verify_collection_index(&self, index_id: &str) -> Result<serde_json::Value> {
        self.pg.verify_collection_index(index_id).await
    }

    pub async fn retire_old_collection(&self, collection_id: &str, keep: u32) -> Result<u64> {
        self.pg.retire_old_collection(collection_id, keep).await
    }

    pub async fn retire_old_collection_under(
        &self,
        lease: &RunLease,
        collection_id: &str,
        keep: u32,
    ) -> Result<u64> {
        self.pg
            .retire_old_collection_under(lease, collection_id, keep)
            .await
    }

    // -- legacy shape-scoped path -------------------------------------------
    // Supported until legacy retirement is separately approved (§9.1).

    pub async fn build_index(
        &self,
        shape_ref: &str,
        max_chars: usize,
        watermark_seq: u64,
        activate: bool,
    ) -> Result<IndexVersion> {
        if activate {
            self.guard_build_and_activate("shape", shape_ref).await?;
        }
        self.pg
            .build_index(shape_ref, max_chars, watermark_seq, activate)
            .await
    }

    /// Build or find a version and leave the serving version as it is.
    pub async fn build_index_version(
        &self,
        shape_ref: &str,
        max_chars: usize,
        watermark_seq: u64,
    ) -> Result<IndexVersion> {
        self.pg
            .build_index_version(shape_ref, max_chars, watermark_seq)
            .await
    }

    /// Serialize a reviewed activation with the version comparison.
    pub async fn lock_shape_activation(
        &self,
        tx: &mut munarium_retrieval_pg::ActivationTransaction<'_>,
        shape_ref: &str,
    ) -> Result<()> {
        self.pg.lock_shape_activation(tx, shape_ref).await
    }

    /// Keep the serving guard and consume the decision in the same
    /// transaction as the active pointer update.
    pub async fn activate_index_cas_in(
        &self,
        tx: &mut munarium_retrieval_pg::ActivationTransaction<'_>,
        shape_ref: &str,
        index_id: &str,
        expected_active: Option<&str>,
    ) -> Result<Activation> {
        let scope = Scope::Shape(shape_ref);
        if let Some((gate, _)) = self.guard_activation(scope, index_id).await? {
            let waits = self
                .pg
                .activate_when_held_in(tx, &gate, scope, index_id, expected_active)
                .await?;
            return Ok(Activation::waits(waits));
        }
        let activated = self
            .pg
            .activate_index_cas_in(tx, shape_ref, index_id, expected_active)
            .await?;
        Ok(Activation::of(activated))
    }

    pub async fn activate_index(&self, shape_ref: &str, index_id: &str) -> Result<()> {
        self.need_open(Scope::Shape(shape_ref), index_id).await?;
        self.pg.activate_index(shape_ref, index_id).await
    }

    pub async fn activate_index_under(
        &self,
        lease: &RunLease,
        shape_ref: &str,
        index_id: &str,
    ) -> Result<Activation> {
        let scope = Scope::Shape(shape_ref);
        if let Some((gate, _)) = self.guard_activation(scope, index_id).await? {
            self.pg
                .activate_when_held_under(lease, &gate, scope, index_id)
                .await?;
            return Ok(Activation::Waits);
        }
        self.pg
            .activate_index_under(lease, shape_ref, index_id)
            .await?;
        Ok(Activation::Active)
    }

    pub async fn verify_index(&self, index_id: &str) -> Result<serde_json::Value> {
        self.pg.verify_index(index_id).await
    }

    pub async fn retire_old(&self, shape_ref: &str, keep: u32) -> Result<u64> {
        self.pg.retire_old(shape_ref, keep).await
    }

    pub async fn retire_old_under(
        &self,
        lease: &RunLease,
        shape_ref: &str,
        keep: u32,
    ) -> Result<u64> {
        self.pg.retire_old_under(lease, shape_ref, keep).await
    }

    pub async fn source_count(&self, shape_ref: &str) -> Result<i64> {
        self.pg.source_count(shape_ref).await
    }

    pub async fn index_version_by_id(&self, index_id: &str) -> Result<IndexVersion> {
        self.pg.index_version_by_id(index_id).await
    }

    // -- source ingress: PostgreSQL in every mode ---------------------------

    pub async fn put_source(
        &self,
        declared_sha256: &str,
        media_type: &str,
        filename: &str,
        shape_ref: Option<&str>,
        bytes: &[u8],
    ) -> Result<(String, String, bool)> {
        self.pg
            .put_source(declared_sha256, media_type, filename, shape_ref, bytes)
            .await
    }

    pub async fn put_dated_source(
        &self,
        declared_sha256: &str,
        media_type: &str,
        filename: &str,
        shape_ref: Option<&str>,
        document_date: Option<&str>,
        bytes: &[u8],
    ) -> Result<StoredSource> {
        self.pg
            .put_dated_source(
                declared_sha256,
                media_type,
                filename,
                shape_ref,
                document_date,
                bytes,
            )
            .await
    }

    pub async fn put_source_content(
        &self,
        declared_sha256: &str,
        media_type: &str,
        filename: &str,
        shape_ref: Option<&str>,
        document_date: Option<&str>,
        content: munarium_core::sources::SourceContent<'_>,
    ) -> Result<StoredSource> {
        self.pg
            .put_source_content(
                declared_sha256,
                media_type,
                filename,
                shape_ref,
                document_date,
                content,
            )
            .await
    }

    pub async fn source_info(&self, source_id: &str) -> Result<SourceInfo> {
        self.pg.source_info(source_id).await
    }
    pub async fn source_sample(
        &self,
        source_id: &str,
        characters: usize,
    ) -> Result<(String, String)> {
        self.pg.source_sample(source_id, characters).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mode_parses_the_four_names() {
        for (raw, want) in [
            ("postgres", RetrievalMode::Postgres),
            ("MIRROR", RetrievalMode::Mirror),
            (" shadow ", RetrievalMode::Shadow),
            ("datastore", RetrievalMode::Datastore),
        ] {
            let (mode, known) = RetrievalMode::parse(raw);
            assert_eq!(mode, want, "{raw}");
            assert!(known, "{raw} should be recognised");
        }
    }

    #[test]
    fn an_unknown_mode_falls_back_to_postgres_and_says_so() {
        // The fallback is the point: a typo must not select an engine, and the
        // caller must be able to tell a typo from a deliberate default.
        let (mode, known) = RetrievalMode::parse("datastor");
        assert_eq!(mode, RetrievalMode::Postgres);
        assert!(!known);
    }

    #[test]
    fn missing_configuration_is_postgres_and_is_not_an_error() {
        let (mode, known) = RetrievalMode::parse("");
        assert_eq!(mode, RetrievalMode::Postgres);
        assert!(known, "an unset mode is the documented default, not a typo");
    }

    #[test]
    fn the_default_is_postgres() {
        assert_eq!(RetrievalMode::default(), RetrievalMode::Postgres);
        assert_eq!(RetrievalMode::default().as_str(), "postgres");
    }
}
