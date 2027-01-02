// SPDX-License-Identifier: Apache-2.0
//! Executing a prepared query against a bound artifact: resolve the slot's
//! binding, hydrate, open, run both legs, fuse.
//!
//! One executor serves two callers with two postures, and the differences are
//! PARAMETERS rather than copies:
//!
//! - The **shadow candidate** resolves the `shadow` slot at `Opportunistic`
//!   residency — a cache guest, first out under pressure, whose output feeds a
//!   comparison and never a user.
//! - The **serving path** resolves the `serving` slot at
//!   `ServingRequired` residency — evicting it would withdraw the replica's
//!   readiness — and its output IS the user's answer.
//!
//! What both share, and why it is structural: there is NO fallback anywhere in
//! this path. A missing binding, an unverified artifact, a quarantined key, an
//! unsupported reader — each refuses with its reason. For a shadow that keeps
//! the comparison honest; for serving it is §9.1's rule that a selected scope
//! fails with a specific error class rather than silently switching engines.
//! Everything downstream of the binding is verified before it is trusted:
//! hydration checks every component hash, and the open re-verifies the
//! manifest against the artifact id and runs the manifest's own probes.
//!
//! The query arrives PREPARED — same expansion, same query vector as the
//! reference engine, by construction. The one thing this engine derives for
//! itself is tokenization: the plan's expanded string is analyzed through the
//! artifact's own analyzer, because an index answers queries tokenized the way
//! it was built.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use munarium_core::retrieval::{LexicalQueryPlan, PreparedSearchQuery, SearchHit};
use munarium_datastore::documents::DocumentRestriction;
use munarium_datastore::fusion::{FusedHit, FusionWeights};
use munarium_datastore::hydrate::{L1Cache, Residency};
use munarium_datastore::lexical::{Demotion, LexicalPlan, PlanTerm};
use munarium_datastore::parts::{IndexList, OpenParts, PartRows};
use munarium_datastore::records::ChunkRecord;
use munarium_datastore::shard::OpenShard;
use munarium_datastore::store::{ArtifactStore, LocalFileStore};
use munarium_datastore::vector::Candidate;
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_datastore::ArtifactCacheKey;
use munarium_store_pg::artifacts::{ArtifactCatalog, ArtifactRow, ArtifactState, BindingSlot};

use crate::holders::NamedArtifact;
use crate::mirror::ArtifactStoreFactory;
use crate::shadow::PhaseLatency;

/// L0: open shards, held in memory (§10.1's top tier).
///
/// The first benchmark baseline measured WHY this exists: without it every
/// query re-read the archive, re-verified every component and re-materialized
/// the Tantivy index — 42 ms of open cost per query on a corpus PostgreSQL
/// answered in 16 ms. An open shard is immutable (its cache key names content
/// hashes), so holding it costs memory and nothing else: there is no
/// staleness to manage, only capacity.
///
/// Bounded by the number of open indexes, by the memory that they use, or by
/// both. The index that was used longest ago is closed first.
pub struct L0Cache {
    max_open: usize,
    max_bytes: u64,
    state: std::sync::Mutex<L0State>,
}

#[derive(Default)]
struct L0State {
    open: std::collections::HashMap<OpenKey, OpenIndex>,
    /// Counts every use, to tell which index was used longest ago.
    uses: u64,
    /// Artifacts that an open index still holds. Two versions of a collection
    /// have most parts in common, and each part is in memory once.
    shards: std::collections::HashMap<ArtifactCacheKey, std::sync::Weak<OpenShard>>,
}

/// The first artifact of an index. If only some artifacts are open, also those.
/// The first one counts then too, because it says what each part excludes.
type OpenKey = (ArtifactCacheKey, Option<Vec<ArtifactCacheKey>>);

struct OpenIndex {
    index: Arc<OpenParts>,
    /// Every open artifact of it, in the order of the index.
    artifacts: Vec<ArtifactCacheKey>,
    last_use: u64,
}

impl L0State {
    /// The memory of all open indexes. A part that several have counts once.
    fn bytes(&self) -> u64 {
        let listed = self.open.values().flat_map(|open| &open.artifacts);
        let distinct: std::collections::HashSet<_> = listed.collect();
        let shards = distinct.into_iter().filter_map(|key| self.shards.get(key));
        let parts: u64 = shards
            .filter_map(std::sync::Weak::upgrade)
            .map(|shard| shard.resident_bytes())
            .sum();
        let indexes = self.open.values().map(|open| open.index.resident_bytes());
        parts + indexes.sum::<u64>()
    }
}

impl L0Cache {
    pub fn new(max_open: usize) -> Self {
        Self::with_memory(max_open, u64::MAX)
    }

    /// Close indexes while all together use more than `max_bytes`. The one in
    /// use stays open, also if it is larger.
    pub fn with_memory(max_open: usize, max_bytes: u64) -> Self {
        Self {
            max_open: max_open.max(1),
            max_bytes,
            state: std::sync::Mutex::new(L0State::default()),
        }
    }

    /// A table for one index that is opened only to see that it opens. It uses
    /// the artifacts that are in memory already and displaces nothing.
    pub fn probe(&self) -> Self {
        let shards = self.state().shards.clone();
        Self {
            max_open: 1,
            max_bytes: u64::MAX,
            state: std::sync::Mutex::new(L0State {
                shards,
                ..L0State::default()
            }),
        }
    }

    /// The cache state. It is poisoned only if a thread panicked while
    /// holding it, and no critical section here can unwind part-way (map
    /// operations only fail by aborting on allocation), so the guard is
    /// recovered instead of turning every later query into a panic (P15/R32).
    fn state(&self) -> std::sync::MutexGuard<'_, L0State> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Without a limit nothing is added up.
    fn too_large(&self, st: &L0State) -> bool {
        self.max_bytes < u64::MAX && st.bytes() > self.max_bytes
    }

    /// About how much memory the open indexes use.
    pub fn resident_bytes(&self) -> u64 {
        self.state().bytes()
    }

    /// The open index whose first artifact is `key`.
    pub fn get(&self, key: &ArtifactCacheKey) -> Option<Arc<OpenParts>> {
        self.used(&(key.clone(), None))
    }

    /// Exactly these open artifacts of the index whose first one is `head`.
    pub(crate) fn get_some(
        &self,
        head: &ArtifactCacheKey,
        artifacts: &[ArtifactCacheKey],
    ) -> Option<Arc<OpenParts>> {
        self.used(&(head.clone(), Some(artifacts.to_vec())))
    }

    fn used(&self, key: &OpenKey) -> Option<Arc<OpenParts>> {
        let st = &mut *self.state();
        let open = st.open.get_mut(key)?;
        st.uses += 1;
        open.last_use = st.uses;
        Some(Arc::clone(&open.index))
    }

    /// The open index of exactly these artifacts, in this order.
    pub(crate) fn get_exact(&self, keys: &[ArtifactCacheKey]) -> Option<Arc<OpenParts>> {
        let head = keys.first()?;
        let exact = |open: &OpenIndex| open.artifacts == keys;
        let key = (head.clone(), None);
        if !self.state().open.get(&key).is_some_and(exact) {
            return None;
        }
        self.used(&key)
    }

    fn shard(&self, key: &ArtifactCacheKey) -> Option<Arc<OpenShard>> {
        self.state().shards.get(key)?.upgrade()
    }

    fn insert(
        &self,
        head: ArtifactCacheKey,
        index: Arc<OpenParts>,
        shards: Vec<(ArtifactCacheKey, Arc<OpenShard>)>,
    ) {
        let artifacts: Vec<_> = shards.iter().map(|(key, _)| key.clone()).collect();
        let key = (head, (!index.is_whole()).then(|| artifacts.clone()));
        // Closed after the lock is released: that removes files.
        let mut closed = Vec::new();
        let mut st = self.state();
        if st.open.contains_key(&key) {
            return;
        }
        for (key, shard) in &shards {
            st.shards.insert(key.clone(), Arc::downgrade(shard));
        }
        st.uses += 1;
        let last_use = st.uses;
        let open = OpenIndex {
            index,
            artifacts,
            last_use,
        };
        st.open.insert(key, open);
        while st.open.len() > 1 && (st.open.len() > self.max_open || self.too_large(&st)) {
            let oldest = st.open.iter().min_by_key(|(_, open)| open.last_use);
            let Some(key) = oldest.map(|(key, _)| key.clone()) else {
                break;
            };
            closed.extend(st.open.remove(&key));
        }
        st.shards.retain(|_, shard| shard.strong_count() > 0);
    }

    /// Drop every index that holds an artifact whose bytes were found bad —
    /// quarantine reaches L0 too.
    pub fn remove(&self, key: &ArtifactCacheKey) {
        let mut st = self.state();
        st.open
            .retain(|(head, _), open| head != key && !open.artifacts.contains(key));
        st.shards.remove(key);
    }

    pub fn len(&self) -> usize {
        self.state().open.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// Everything an execution needs, resolved once per process/tenant.
pub struct ArtifactExecutor {
    pub catalog: ArtifactCatalog,
    pub stores: Arc<dyn ArtifactStoreFactory>,
    pub cache: Arc<L1Cache>,
    /// The process-wide open-shard tier. SHARED like the L1 cache and for the
    /// same reason: per-request opens are the cost this exists to remove.
    pub l0: Arc<L0Cache>,
    pub reader: ReaderCapabilities,
    pub limits: Limits,
    /// Opaque, tenant-derived. Combined into the cache key so two tenants'
    /// identical content stays two residencies.
    pub isolation_domain: String,
    /// Durable damage handling (ClearView ART1/ART2). `None` keeps the v1.4
    /// path exactly: no admission read, no release fence, no findings.
    pub damage: Option<crate::damage::DamageContext>,
    /// Other processes that hold the artifacts. `None`: this one opens them.
    pub holders: Option<Arc<dyn crate::holders::IndexHolders>>,
}

impl std::fmt::Debug for ArtifactExecutor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The isolation domain is tenant-derived; it has no business in logs.
        f.debug_struct("ArtifactExecutor").finish_non_exhaustive()
    }
}

/// How much of each hit the execution carries out.
///
/// Two callers, two needs, and the difference is deliberate rather than a
/// default: the shadow comparison reads only identities and hashes, so its
/// hits carry NO corpus text — a comparison that cannot hold text cannot leak
/// it into a log or a metric. The serving path's whole product is the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextPayload {
    /// Identity only: `text` stays empty. The shadow posture.
    Identity,
    /// Each hit carries its record's text. The serving posture.
    Served,
}

/// What one search may return, and what its vector means.
#[derive(Debug, Clone, Default)]
pub(crate) struct Selection {
    /// `None` permits every document.
    pub facts: Option<DocumentRestriction>,
    /// The ids of the matching documents, for an artifact without a table of
    /// documents.
    pub sources: Option<std::collections::HashSet<String>>,
    /// The embedding space of the query vector. `None` for a hash vector.
    pub space: Option<String>,
}

/// What an execution produced.
#[derive(Debug)]
pub enum ExecutionOutcome {
    /// The artifact could not serve, as a matter of state rather than
    /// incident: no binding in the slot, an unverified or quarantined
    /// artifact, an incompatible reader.
    Refused(String),
    /// The execution tried and broke.
    Failed(String),
    /// Every process that holds the index has as many searches as it takes.
    Busy,
    Executed(ArtifactExecution),
}

/// The artifact's answer, in the same shape the reference engine produces —
/// which is what lets one comparison consume both, and one serving path
/// return it to a caller.
#[derive(Debug)]
pub struct ArtifactExecution {
    pub artifact_id: String,
    pub engine: String,
    /// Fused, shaped hits — what this engine WOULD have returned.
    ///
    /// `source_content_hash` on these carries the CHUNK-TEXT sha256, and
    /// [`comparison`] normalizes the reference the same way, because "one
    /// chunk id resolving to two different texts" is the corruption the
    /// text-hash check exists to catch and chunk text is what both sides can
    /// actually hash. `text` is deliberately empty — nothing in a comparison
    /// needs corpus content, so nothing here can leak it.
    pub hits: Vec<SearchHit>,
    pub latency: PhaseLatency,
    /// The artifacts of the index, the one that lists the others first.
    pub artifacts: Vec<NamedArtifact>,
    /// For each hit, the artifact that it comes from, by its place in
    /// `artifacts`.
    pub hit_parts: Vec<usize>,
    /// The pin generation of each artifact captured at admission, when damage
    /// handling is on. The serving plane passes them to the release fence
    /// before any of these hits leave the process.
    pub admission: Vec<munarium_store_pg::artifact_damage::PinAdmission>,
}

impl ArtifactExecutor {
    /// Resolve → hydrate → open → run both legs → fuse.
    ///
    /// Async at the seam only: catalog reads are async SQL, while hydration,
    /// opening and searching are synchronous CPU/IO work run on the blocking
    /// pool — an open materializes a lexical index, and doing that on the
    /// async runtime would stall unrelated requests.
    pub async fn execute(
        &self,
        index_version_id: &str,
        slot: BindingSlot,
        residency: Residency,
        payload: TextPayload,
        prepared: &Arc<PreparedSearchQuery>,
    ) -> ExecutionOutcome {
        let plain = Selection::default();
        self.execute_in(index_version_id, slot, residency, payload, prepared, plain)
            .await
            .unwrap_or_else(|| ExecutionOutcome::Failed("no document list was given".into()))
    }

    /// `None`: this artifact has no table of documents, and `selection` names
    /// no sources. Call again with them.
    pub(crate) async fn execute_in(
        &self,
        index_version_id: &str,
        slot: BindingSlot,
        residency: Residency,
        payload: TextPayload,
        prepared: &Arc<PreparedSearchQuery>,
        selection: Selection,
    ) -> Option<ExecutionOutcome> {
        let total = Instant::now();

        let binding = match self.catalog.binding(index_version_id, slot).await {
            Ok(Some(b)) => b,
            Ok(None) => {
                return Some(ExecutionOutcome::Refused(format!(
                    "no {} binding for {index_version_id}",
                    slot.as_str()
                )))
            }
            Err(e) => return Some(ExecutionOutcome::Failed(format!("binding read: {e}"))),
        };

        let row = match self
            .catalog
            .artifact(index_version_id, &binding.artifact_id)
            .await
        {
            Ok(Some(r)) => r,
            Ok(None) => {
                return Some(ExecutionOutcome::Refused(format!(
                    "{} binding names artifact {} which the catalog does not hold",
                    slot.as_str(),
                    binding.artifact_id
                )))
            }
            Err(e) => return Some(ExecutionOutcome::Failed(format!("artifact read: {e}"))),
        };
        let sources = match self.sources(&row).await {
            Ok(sources) => sources,
            Err(reason) => return Some(ExecutionOutcome::Refused(reason)),
        };

        // Vectors of two spaces can have the same length. Comparing them gives
        // a ranking without meaning, so the plan decides, not the length.
        if prepared.embedding.is_some() && row.vector_space != selection.space {
            let name = |space: &Option<String>| match space {
                Some(id) => format!("vectors of {id}"),
                None => "hash vectors".to_string(),
            };
            return Some(ExecutionOutcome::Refused(format!(
                "artifact {} holds {}, and the question has {}",
                row.artifact_id,
                name(&row.vector_space),
                name(&selection.space)
            )));
        }

        // ART1 admission: a blocked pin refuses before any local byte is
        // used, on warm and restarted replicas alike; an unavailable check
        // refuses too, because serving on hope is the failure being fenced.
        let admission = match &self.damage {
            None => Vec::new(),
            Some(damage) => match damage.admit(&sources, &self.cache, &self.l0).await {
                Ok(pins) => {
                    if let Some((pin, incident)) = pins
                        .iter()
                        .find_map(|pin| Some((pin, pin.blocked_by.as_ref()?)))
                    {
                        return Some(ExecutionOutcome::Refused(format!(
                            "artifact {} is blocked by integrity incident {incident}",
                            pin.artifact_id
                        )));
                    }
                    pins
                }
                Err(e) => {
                    return Some(ExecutionOutcome::Failed(format!(
                        "integrity admission check unavailable: {e}"
                    )))
                }
            },
        };
        if let Some(holders) = &self.holders {
            let query = crate::holders::IndexQuery {
                isolation_domain: self.isolation_domain.clone(),
                division: None,
                artifacts: sources.iter().map(ArtifactSource::named).collect(),
                prepared: Arc::clone(prepared),
                facts: selection.facts,
            };
            return Some(match holders.search(query).await {
                Ok(mut execution) => {
                    execution.engine = row.engine_id;
                    execution.latency.total_ms = total.elapsed().as_secs_f64() * 1000.0;
                    execution.admission = admission;
                    ExecutionOutcome::Executed(execution)
                }
                Err(crate::holders::Unanswered::Busy) => ExecutionOutcome::Busy,
                Err(crate::holders::Unanswered::Refused(why)) => ExecutionOutcome::Refused(why),
                Err(crate::holders::Unanswered::NotHeld(why)) => ExecutionOutcome::Failed(why),
            });
        }
        let sources = Arc::new(sources);
        let quarantined: Vec<bool> = sources
            .iter()
            .map(|source| self.cache.is_quarantined(&source.key))
            .collect();
        let opened_from = Arc::clone(&sources);

        let cache = Arc::clone(&self.cache);
        let l0 = Arc::clone(&self.l0);
        let reader = self.reader.clone();
        let limits = self.limits;
        let engine = row.engine_id.clone();
        let artifact_id = row.artifact_id.clone();
        let prepared = Arc::clone(prepared);
        let caller = Caller::default();
        let waiting = caller.waiting();
        let joined = tokio::task::spawn_blocking(move || {
            let mut site = None;
            let mut needs_sources = false;
            let outcome = run_blocking(
                &cache,
                &l0,
                &opened_from,
                &reader,
                &limits,
                &prepared,
                &selection,
                engine,
                artifact_id,
                residency,
                payload,
                total,
                &mut site,
                &mut needs_sources,
                &|| !waiting.load(Ordering::Relaxed),
            );
            (outcome, site, needs_sources)
        })
        .await;
        drop(caller);

        let (mut outcome, site, needs_sources) = match joined {
            Ok(done) => done,
            Err(e) => return Some(ExecutionOutcome::Failed(format!("execution task: {e}"))),
        };
        if needs_sources {
            return None;
        }
        if let (Some(damage), Some((at, site))) = (&self.damage, site) {
            // A refusal of a key quarantined before this call is not a new
            // observation: the replica already isolated it and verified once.
            if site != crate::damage::FailureSite::Hydrate || !quarantined[at] {
                let source = &sources[at];
                let detail = match &outcome {
                    ExecutionOutcome::Refused(r) | ExecutionOutcome::Failed(r) => r.clone(),
                    ExecutionOutcome::Executed(_) | ExecutionOutcome::Busy => String::new(),
                };
                damage
                    .on_integrity_failure(
                        &source.index_version_id,
                        &source.artifact_id,
                        &source.key,
                        site,
                        &detail,
                        &self.cache,
                        &self.l0,
                        Arc::clone(&source.store),
                        &self.reader,
                        &self.limits,
                    )
                    .await;
            }
        }
        if let ExecutionOutcome::Executed(execution) = &mut outcome {
            execution.admission = admission;
        }
        Some(outcome)
    }

    /// Every artifact of the index that `head` stands for, `head` first.
    /// An error says why the index cannot be searched.
    pub async fn sources(
        &self,
        head: &ArtifactRow,
    ) -> std::result::Result<Vec<ArtifactSource>, String> {
        let parts = match head.in_parts {
            true => self
                .catalog
                .parts(&head.index_version_id, &head.artifact_id)
                .await
                .map_err(|e| format!("artifact parts read: {e}"))?,
            false => Vec::new(),
        };
        let mut sources = Vec::with_capacity(parts.len() + 1);
        for row in std::iter::once(head).chain(&parts) {
            if row.state != ArtifactState::Verified {
                // A binding normally asserts verification, but retirement and
                // failure can arrive after the bind; re-checking here is what
                // keeps a stale binding from serving a withdrawn artifact.
                return Err(format!(
                    "artifact {} is {}, not verified",
                    row.artifact_id,
                    row.state.as_str()
                ));
            }
            let source = ArtifactSource::new(row, self.stores.as_ref(), &self.isolation_domain)
                .map_err(|e| format!("store: {e}"))?;
            sources.push(source);
        }
        Ok(sources)
    }
}

/// Where one artifact of an index is, and its name in the local caches.
pub struct ArtifactSource {
    pub index_version_id: String,
    pub artifact_id: String,
    pub key: ArtifactCacheKey,
    pub store: Arc<dyn ArtifactStore>,
}

impl ArtifactSource {
    pub fn new(
        row: &ArtifactRow,
        stores: &dyn ArtifactStoreFactory,
        isolation_domain: &str,
    ) -> munarium_core::Result<Self> {
        Ok(Self {
            index_version_id: row.index_version_id.clone(),
            artifact_id: row.artifact_id.clone(),
            key: ArtifactCacheKey::new(
                isolation_domain,
                row.index_version_id.clone(),
                row.artifact_id.clone(),
            ),
            store: stores.store_for_prefix(&row.artifact_uri)?,
        })
    }

    pub fn named(&self) -> NamedArtifact {
        NamedArtifact {
            index_version_id: self.index_version_id.clone(),
            artifact_id: self.artifact_id.clone(),
        }
    }
}

/// The future that waits for a search. When it is dropped, the search on the
/// blocking pool ends before its next part.
pub(crate) struct Caller(Arc<AtomicBool>);

impl Default for Caller {
    fn default() -> Self {
        Self(Arc::new(AtomicBool::new(true)))
    }
}

impl Caller {
    pub(crate) fn waiting(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.0)
    }
}

impl Drop for Caller {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

/// A failure to open an index, with the artifact it came from.
pub struct OpenFailure {
    pub error: munarium_datastore::Error,
    /// The position in the list of artifacts and the step that failed.
    pub at: (usize, crate::damage::FailureSite),
}

/// Bring every artifact of an index to local disk and open them together. The
/// first artifact lists the others.
pub fn open_index(
    cache: &L1Cache,
    l0: &L0Cache,
    sources: &[ArtifactSource],
    reader: &ReaderCapabilities,
    limits: &Limits,
    residency: Residency,
) -> std::result::Result<Arc<OpenParts>, OpenFailure> {
    use crate::damage::FailureSite;
    let mut resident = Vec::with_capacity(sources.len());
    for (at, source) in sources.iter().enumerate() {
        resident.push(
            hydrated(cache, source, reader, limits, residency).map_err(|error| OpenFailure {
                error,
                at: (at, FailureSite::Hydrate),
            })?,
        );
    }
    open_resident(l0, resident, reader, limits)
}

/// As [`open_index`], for the artifacts at `places` alone. What the index says
/// about them is read from the store of the first one, unless `lists` has it.
#[allow(clippy::too_many_arguments)]
pub fn open_places(
    cache: &L1Cache,
    l0: &L0Cache,
    lists: &crate::groups::IndexLists,
    sources: &[ArtifactSource],
    places: &[usize],
    reader: &ReaderCapabilities,
    limits: &Limits,
    residency: Residency,
) -> std::result::Result<Arc<OpenParts>, OpenFailure> {
    use crate::damage::FailureSite;
    if places.len() == sources.len() {
        return open_index(cache, l0, sources, reader, limits, residency);
    }
    let failed = |at, site| {
        move |error| OpenFailure {
            error,
            at: (at, site),
        }
    };
    let none = || munarium_datastore::Error::Invalid("an index without an artifact".into());
    let head = sources
        .first()
        .ok_or_else(none)
        .map_err(failed(0, FailureSite::Open))?;
    let list = match lists.get(&head.key) {
        Some(list) => list,
        None => {
            let read = IndexList::read(head.store.as_ref(), &head.artifact_id, reader, limits);
            let list = read.map_err(failed(0, FailureSite::Hydrate))?;
            lists.insert(head.key.clone(), list)
        }
    };
    let mut resident = Vec::with_capacity(places.len());
    for &at in places {
        let source = &sources[at];
        let local = hydrated(cache, source, reader, limits, residency);
        resident.push(local.map_err(failed(at, FailureSite::Hydrate))?);
    }
    let opened = open_some_resident(l0, &head.key, &list, places, resident, reader, limits);
    opened.map_err(|failure| OpenFailure {
        at: (places[failure.at.0], failure.at.1),
        ..failure
    })
}

fn hydrated(
    cache: &L1Cache,
    source: &ArtifactSource,
    reader: &ReaderCapabilities,
    limits: &Limits,
    residency: Residency,
) -> Result<(ArtifactCacheKey, PathBuf), munarium_datastore::Error> {
    let store = source.store.as_ref();
    let local = cache.hydrate(&source.key, store, reader, limits, residency)?;
    Ok((source.key.clone(), local.path))
}

/// Open verified local artifacts together as one index. The first one lists
/// the others.
pub(crate) fn open_resident(
    l0: &L0Cache,
    artifacts: Vec<(ArtifactCacheKey, PathBuf)>,
    reader: &ReaderCapabilities,
    limits: &Limits,
) -> std::result::Result<Arc<OpenParts>, OpenFailure> {
    let failed = |at| {
        move |error| OpenFailure {
            error,
            at: (at, crate::damage::FailureSite::Open),
        }
    };
    let Some((head, _)) = artifacts.first() else {
        let error = munarium_datastore::Error::Invalid("an index without an artifact".into());
        return Err(failed(0)(error));
    };
    // L0 first: an open index for this key is immutable and reusable. The
    // miss path opens from the hydrated bytes and shares the result.
    if let Some(open) = l0.get(head) {
        return Ok(open);
    }
    let head = head.clone();
    let shards = open_shards(l0, artifacts, reader, limits)?;
    let others = shards[1..].iter().map(|(_, shard)| Arc::clone(shard));
    let open = OpenParts::open(Arc::clone(&shards[0].1), others.collect()).map_err(failed(0))?;
    let open = Arc::new(open);
    l0.insert(head, Arc::clone(&open), shards);
    Ok(open)
}

/// As [`open_resident`], for some artifacts of an index, each with its place in
/// `list`. `head` is the first artifact of that index.
pub(crate) fn open_some_resident(
    l0: &L0Cache,
    head: &ArtifactCacheKey,
    list: &IndexList,
    places: &[usize],
    artifacts: Vec<(ArtifactCacheKey, PathBuf)>,
    reader: &ReaderCapabilities,
    limits: &Limits,
) -> std::result::Result<Arc<OpenParts>, OpenFailure> {
    let shards = open_shards(l0, artifacts, reader, limits)?;
    let held = places.iter().copied();
    let held = held.zip(shards.iter().map(|(_, shard)| Arc::clone(shard)));
    let open = OpenParts::open_some(list, held.collect()).map_err(|error| OpenFailure {
        error,
        at: (0, crate::damage::FailureSite::Open),
    })?;
    let open = Arc::new(open);
    l0.insert(head.clone(), Arc::clone(&open), shards);
    Ok(open)
}

type Shards = Vec<(ArtifactCacheKey, Arc<OpenShard>)>;

fn open_shards(
    l0: &L0Cache,
    artifacts: Vec<(ArtifactCacheKey, PathBuf)>,
    reader: &ReaderCapabilities,
    limits: &Limits,
) -> std::result::Result<Shards, OpenFailure> {
    let mut shards = Vec::with_capacity(artifacts.len());
    for (at, (key, path)) in artifacts.into_iter().enumerate() {
        let shard = match l0.shard(&key) {
            Some(shard) => shard,
            None => {
                let opened = LocalFileStore::mapped(path)
                    .and_then(|local| OpenShard::open(&local, &key.artifact_id, reader, limits));
                Arc::new(opened.map_err(|error| OpenFailure {
                    error,
                    at: (at, crate::damage::FailureSite::Open),
                })?)
            }
        };
        shards.push((key, shard));
    }
    Ok(shards)
}

#[allow(clippy::too_many_arguments)]
fn run_blocking(
    cache: &L1Cache,
    l0: &L0Cache,
    sources: &[ArtifactSource],
    reader: &ReaderCapabilities,
    limits: &Limits,
    prepared: &PreparedSearchQuery,
    selection: &Selection,
    engine: String,
    artifact_id: String,
    residency: Residency,
    payload: TextPayload,
    total: Instant,
    integrity_site: &mut Option<(usize, crate::damage::FailureSite)>,
    needs_sources: &mut bool,
    stop: &dyn Fn() -> bool,
) -> ExecutionOutcome {
    use munarium_datastore::Error as DsError;

    let refuse_or_fail = |e: DsError| match e {
        // States, not incidents: this reader cannot serve it, the key is
        // quarantined, a limit refused it before allocation.
        DsError::Unsupported(_) | DsError::Limit(_) => ExecutionOutcome::Refused(e.to_string()),
        DsError::Integrity(m) => ExecutionOutcome::Refused(format!("integrity (quarantined): {m}")),
        other => ExecutionOutcome::Failed(other.to_string()),
    };

    // The caller's residency is the posture: Opportunistic for a shadow (a
    // cache guest, never able to displace the serving-required set),
    // ServingRequired for the serving path (evicting it withdraws readiness).
    let shard = match open_index(cache, l0, sources, reader, limits, residency) {
        Ok(open) => open,
        Err(OpenFailure { error, at }) => {
            if matches!(error, DsError::Integrity(_)) {
                // An integrity failure poisons any cached copy too.
                if at.1 == crate::damage::FailureSite::Open {
                    l0.remove(&sources[at.0].key);
                }
                *integrity_site = Some(at);
            }
            return refuse_or_fail(error);
        }
    };
    match search_open(&shard, prepared, selection, payload, total, stop) {
        Ok(execution) => ExecutionOutcome::Executed(ArtifactExecution {
            artifact_id,
            engine,
            artifacts: sources.iter().map(ArtifactSource::named).collect(),
            ..execution
        }),
        Err(Halt::NoDocumentTable) => {
            *needs_sources = true;
            ExecutionOutcome::Refused("no document list was given".into())
        }
        Err(Halt::Contradiction(why)) => ExecutionOutcome::Failed(why),
        Err(Halt::Engine(e)) => refuse_or_fail(e),
    }
}

/// Why an open index gave no answer.
pub(crate) enum Halt {
    /// A filter needs the ids of its documents, because the index has no table
    /// of documents.
    NoDocumentTable,
    Engine(munarium_datastore::Error),
    Contradiction(String),
}

impl From<munarium_datastore::Error> for Halt {
    fn from(error: munarium_datastore::Error) -> Self {
        Self::Engine(error)
    }
}

/// Both legs, fusion and texts. The caller names the artifact and the engine.
pub(crate) fn search_open(
    shard: &OpenParts,
    prepared: &PreparedSearchQuery,
    selection: &Selection,
    payload: TextPayload,
    total: Instant,
    stop: &dyn Fn() -> bool,
) -> std::result::Result<ArtifactExecution, Halt> {
    let allowed = selected(shard, selection)?;
    // The lexical leg: plan terms come from analyzing the prepared EXPANDED
    // query through this artifact's own analyzer (module header). Selection
    // always uses the expanded formulation, mirroring the reference.
    let lex_started = Instant::now();
    let mut lexical_work = None;
    let lexical = match &prepared.lexical {
        None => Vec::new(),
        Some(plan) => {
            let ds_plan = lexical_plan(plan, |text| shard.analyze(text))?;
            let batch = shard.lexical_candidates_in(
                &ds_plan,
                prepared.lexical_candidates.max(0) as usize,
                allowed.as_ref(),
                stop,
            )?;
            lexical_work = Some(batch.diagnostics);
            batch.candidates
        }
    };
    let lexical_ms = lex_started.elapsed().as_secs_f64() * 1000.0;

    let vec_started = Instant::now();
    let mut vector_work = None;
    let vector = match prepared.embedding.as_deref() {
        None => Vec::new(),
        Some(embedding) => {
            // A lexical-only artifact answering a hybrid query serves the
            // leg it has; a dimension mismatch is a refusal.
            let batch = shard.vector_candidates_in(
                embedding,
                prepared.vector_candidates.max(0) as usize,
                allowed.as_ref(),
                stop,
            )?;
            vector_work = Some(batch.diagnostics);
            batch.candidates
        }
    };
    let vector_ms = vec_started.elapsed().as_secs_f64() * 1000.0;

    let legs = Legs {
        lexical,
        vector,
        latency: PhaseLatency {
            lexical_work: lexical_work.map(Box::new),
            vector_work: vector_work.map(Box::new),
            lexical_ms,
            vector_ms,
            ..PhaseLatency::default()
        },
    };
    let (fused, mut latency) = legs.fuse(prepared);
    let mut hits = Vec::new();
    let mut hit_parts = Vec::new();
    for f in fused {
        let Some((at, record)) = shard.find(&f.chunk_id)? else {
            // A fused id the records do not hold is an artifact contradicting
            // itself — §6.4 says reject the hit, and a shadow rejects the run.
            return Err(Halt::Contradiction(format!(
                "fused chunk {} has no record; the artifact contradicts itself",
                f.chunk_id
            )));
        };
        let mut hit = passage(record, payload);
        rank(&mut hit, &f);
        hits.push(hit);
        hit_parts.push(at);
    }
    latency.total_ms = total.elapsed().as_secs_f64() * 1000.0;
    Ok(ArtifactExecution {
        artifact_id: String::new(),
        engine: String::new(),
        hits,
        latency,
        artifacts: Vec::new(),
        hit_parts,
        admission: Vec::new(),
    })
}

/// The permitted rows. `None` if every document is.
pub(crate) fn selected(
    shard: &OpenParts,
    selection: &Selection,
) -> std::result::Result<Option<PartRows>, Halt> {
    let Some(facts) = &selection.facts else {
        return Ok(None);
    };
    match (shard.select(facts), &selection.sources) {
        (Some(rows), _) => Ok(Some(rows)),
        (None, Some(ids)) => Ok(Some(shard.rows_of(ids))),
        (None, None) => Err(Halt::NoDocumentTable),
    }
}

/// The plan for this engine, with the words that `analyze` makes of the texts.
pub(crate) fn lexical_plan(
    plan: &LexicalQueryPlan,
    analyze: impl Fn(&str) -> std::result::Result<Vec<String>, munarium_datastore::Error>,
) -> std::result::Result<LexicalPlan, munarium_datastore::Error> {
    let expanded_tokens = analyze(&plan.expanded)?;
    let original_tokens: std::collections::HashSet<String> =
        analyze(&plan.original)?.into_iter().collect();
    let mut seen = std::collections::HashSet::new();
    let terms: Vec<PlanTerm> = expanded_tokens
        .into_iter()
        .filter(|t| seen.insert(t.clone()))
        .map(|t| {
            if original_tokens.contains(&t) {
                PlanTerm::user(t)
            } else {
                PlanTerm::expanded(t)
            }
        })
        .collect();
    Ok(LexicalPlan {
        terms,
        // No phrase groups: the reference's tsquery is OR (or the
        // pairs prefilter), never a phrase query, and an extra clause
        // on one side would measure the clause rather than the engine.
        phrases: Vec::new(),
        demotions: plan
            .demotions
            .iter()
            .map(|d| Demotion {
                contains: d.contains.clone(),
                multiplier: d.lexical_multiplier as f32,
            })
            .collect(),
        minimum_should_match: plan.minimum_should_match,
    })
}

/// What both kinds of search found, each in its own order.
pub(crate) struct Legs {
    pub lexical: Vec<Candidate>,
    pub vector: Vec<Candidate>,
    pub latency: PhaseLatency,
}

impl Legs {
    /// The passages of the answer, the best first.
    pub(crate) fn fuse(self, prepared: &PreparedSearchQuery) -> (Vec<FusedHit>, PhaseLatency) {
        let mut latency = self.latency;
        tracing::debug!(target: "munarium_retrieval::work", engine = "datastore",
            lexical = ?latency.lexical_work, vector = ?latency.vector_work,
            lexical_ms = latency.lexical_ms, vector_ms = latency.vector_ms,
            "retrieval candidate work");
        let started = Instant::now();
        let mut fused = munarium_datastore::fusion::fuse(
            &self.lexical,
            &self.vector,
            &FusionWeights {
                lexical: 1.0,
                vector: 1.0,
                rrf_k: prepared.rrf_k,
            },
        );
        latency.fusion_ms = started.elapsed().as_secs_f64() * 1000.0;
        // `top_k == 0` means "the default of 10" on the PostgreSQL path
        // (`search_collection_prepared`, `hybrid_search`); the same prepared query
        // must mean the same answer size here, or a shadow comparison of such a
        // query reports a spurious fused difference between the engines.
        fused.truncate(match prepared.top_k {
            0 => 10,
            most => most,
        });
        (fused, latency)
    }
}

/// A passage as a hit, without its place in an answer.
pub(crate) fn passage(record: ChunkRecord, payload: TextPayload) -> SearchHit {
    let metadata = record.metadata;
    SearchHit {
        chunk_id: record.chunk_id,
        source_id: record.source_id,
        source_path: record.source_path,
        source_content_hash: match payload {
            TextPayload::Identity => record.text_sha256,
            TextPayload::Served => metadata
                .get("source_content_hash")
                .cloned()
                .unwrap_or_default(),
        },
        text: match payload {
            TextPayload::Identity => String::new(),
            TextPayload::Served => record.text,
        },
        score: 0.0,
        lexical_rank: None,
        vector_rank: None,
        lexical_score: None,
        vector_distance: None,
        metadata: metadata
            .get("provenance")
            .and_then(|raw| serde_json::from_str(raw).ok()),
    }
}

pub(crate) fn rank(hit: &mut SearchHit, found: &FusedHit) {
    hit.score = found.score;
    hit.lexical_rank = found.lexical_rank;
    hit.vector_rank = found.vector_rank;
    hit.lexical_score = found.lexical_score.map(f64::from);
    hit.vector_distance = found.vector_score.map(f64::from);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_poisoned_l0_cache_keeps_answering() {
        // P15/R32: `.lock().unwrap()` turned one panic while the L0 lock was
        // held into a panic on every later query that consulted the cache.
        let cache = Arc::new(L0Cache::new(2));
        let held = cache.clone();
        let _ = std::thread::spawn(move || {
            let _guard = held.state.lock().unwrap();
            panic!("poison the L0 cache");
        })
        .join();
        assert!(cache.state.is_poisoned());
        let key = ArtifactCacheKey::new("domain", "version", "artifact");
        assert!(cache.get(&key).is_none());
        cache.remove(&key);
        assert_eq!(cache.len(), 0);
        assert!(cache.is_empty());
    }
}
