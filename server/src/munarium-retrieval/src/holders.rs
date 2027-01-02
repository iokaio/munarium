// SPDX-License-Identifier: Apache-2.0
//! Searches of an index that another process holds.
//!
//! [`ArtifactExecutor`](crate::executor::ArtifactExecutor) resolves the version
//! and its artifacts, checks the pins, and reads every live right again before
//! an answer leaves. Only the search itself can run elsewhere. This is the
//! question for it, and the side that answers.
//!
//! The holder decides no right and fetches nothing. It answers for exactly the
//! artifacts that the question names, if each of them was verified on its own
//! disk before.

use std::sync::Arc;
use std::time::Instant;

use munarium_core::retrieval::PreparedSearchQuery;
use munarium_datastore::documents::DocumentRestriction;
use munarium_datastore::hydrate::{L1Cache, Residency};
use munarium_datastore::lexical::Statistics;
use munarium_datastore::parts::OpenParts;
use munarium_datastore::records::ChunkRecord;
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_datastore::{ArtifactCacheKey, Error};

use crate::executor::{
    lexical_plan, open_resident, open_some_resident, search_open, selected, ArtifactExecution,
    Caller, Halt, L0Cache, Selection, TextPayload,
};
use crate::groups::{Found, Given, IndexLists, PartAnswer, Share, Step};

/// One artifact of an index, with the version that it was built for. A part
/// can be older than the index that lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedArtifact {
    pub index_version_id: String,
    pub artifact_id: String,
}

/// One search of one index, without anything that names its caller.
#[derive(Clone)]
pub struct IndexQuery {
    /// As in [`ArtifactCacheKey`]: two tenants never have the same one.
    pub isolation_domain: String,
    /// The list of groups that the one who asks uses, by its digest. `None`:
    /// every holder has every index.
    pub division: Option<String>,
    /// Every artifact of the index, the one that lists the others first.
    pub artifacts: Vec<NamedArtifact>,
    pub prepared: Arc<PreparedSearchQuery>,
    /// `None` permits every document.
    pub facts: Option<DocumentRestriction>,
}

impl IndexQuery {
    /// The question for passages of an index, without a search.
    pub fn only_read(isolation_domain: String, artifacts: Vec<NamedArtifact>) -> Self {
        Self {
            isolation_domain,
            division: None,
            artifacts,
            prepared: Arc::new(PreparedSearchQuery {
                lexical: None,
                embedding: None,
                lexical_candidates: 0,
                vector_candidates: 0,
                top_k: 0,
                rrf_k: 0.0,
            }),
            facts: None,
        }
    }

    /// The key of the first artifact.
    pub(crate) fn head(&self) -> Option<ArtifactCacheKey> {
        self.artifacts.first().map(|head| self.key(head))
    }

    fn key(&self, artifact: &NamedArtifact) -> ArtifactCacheKey {
        ArtifactCacheKey::new(
            self.isolation_domain.clone(),
            artifact.index_version_id.clone(),
            artifact.artifact_id.clone(),
        )
    }

    /// The version of the index that is searched.
    pub fn index_version_id(&self) -> &str {
        self.artifacts
            .first()
            .map_or("", |head| &head.index_version_id)
    }
}

/// Why there is no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unanswered {
    /// The holder takes no more searches now.
    Busy,
    /// Not here. Another holder can have it.
    NotHeld(String),
    /// The question itself. No holder would answer it.
    Refused(String),
}

/// The processes that hold the artifacts.
#[async_trait::async_trait]
pub trait IndexHolders: Send + Sync {
    async fn search(&self, query: IndexQuery) -> Result<ArtifactExecution, Unanswered>;

    /// Passages by id, each with the place of the artifact that it is from, as
    /// in [`ArtifactExecution::hit_parts`]. The answer has those that count in
    /// the index, with the place where they were found.
    async fn passages(
        &self,
        index: IndexQuery,
        wanted: Vec<(usize, String)>,
    ) -> Result<std::collections::HashMap<String, (usize, ChunkRecord)>, Unanswered>;
}

/// The artifacts that this process holds for others.
pub struct HeldIndexes {
    pub cache: Arc<L1Cache>,
    pub l0: Arc<L0Cache>,
    pub reader: ReaderCapabilities,
    pub limits: Limits,
    /// Which parts of each index this process holds. `None`: all.
    pub share: Option<Share>,
    pub lists: Arc<IndexLists>,
}

impl HeldIndexes {
    /// Search on the blocking pool. The search ends before its next part when
    /// this future is dropped. `place` is free again when the search has ended.
    pub async fn search(
        self: &Arc<Self>,
        query: IndexQuery,
        place: impl Send + 'static,
    ) -> Result<ArtifactExecution, Unanswered> {
        let held = Arc::clone(self);
        blocking(place, move |stop| held.search_now(&query, stop)).await
    }

    /// As [`Self::search`], for the parts of this process alone.
    pub async fn part(
        self: &Arc<Self>,
        query: IndexQuery,
        step: Step,
        place: impl Send + 'static,
    ) -> Result<PartAnswer, Unanswered> {
        let held = Arc::clone(self);
        blocking(place, move |stop| held.part_now(&query, step, stop)).await
    }

    /// The places of the named artifacts that this process answers for.
    fn places(&self, query: &IndexQuery) -> Result<Vec<usize>, Unanswered> {
        if query.artifacts.is_empty() {
            return Err(Unanswered::Refused("the search names no artifact".into()));
        }
        let all = || (0..query.artifacts.len()).collect();
        let other = || Unanswered::NotHeld("this Server has another list of groups".into());
        match (&self.share, &query.division) {
            (None, None) => Ok(all()),
            (Some(share), Some(digest)) => {
                let division = share.division(digest).ok_or_else(other)?;
                Ok(division.share_of(&share.group, &query.artifacts))
            }
            _ => Err(other()),
        }
    }

    fn open(&self, query: &IndexQuery, places: &[usize]) -> Result<Arc<OpenParts>, Unanswered> {
        let missing = || Unanswered::NotHeld("this Server does not hold the index".into());
        let head = query.head().ok_or_else(missing)?;
        let held = places.iter().map(|at| query.key(&query.artifacts[*at]));
        let keys: Vec<_> = held.collect();
        if keys.is_empty() {
            return Err(missing());
        }
        let used: Option<Vec<_>> = keys
            .iter()
            .map(|key| self.cache.use_resident(key, Residency::ServingRequired))
            .collect();
        let whole = keys.len() == query.artifacts.len();
        let list = match whole {
            true => None,
            false => {
                let list = self.lists.get(&head).ok_or_else(missing)?;
                let named = query.artifacts.iter().map(|a| a.artifact_id.as_str());
                if !list.artifact_ids().eq(named) {
                    return Err(missing());
                }
                Some(list)
            }
        };
        let open = match whole {
            true => self.l0.get_exact(&keys),
            false => self.l0.get_some(&head, &keys),
        };
        if let Some(open) = open {
            return Ok(open);
        }
        // Open with other artifacts than the question names.
        if whole && self.l0.get(&head).is_some() {
            return Err(missing());
        }
        let local = used.ok_or_else(missing)?.into_iter().map(|r| r.path);
        let local: Vec<_> = keys.iter().cloned().zip(local).collect();
        let (l0, reader, limits) = (&self.l0, &self.reader, &self.limits);
        let opened = match list {
            None => open_resident(l0, local, reader, limits),
            Some(list) => open_some_resident(l0, &head, &list, places, local, reader, limits),
        };
        opened.map_err(|failure| {
            let key = &keys[failure.at.0.min(keys.len() - 1)];
            tracing::warn!(artifact = %key, error = %failure.error,
                "a local datastore artifact does not open");
            if matches!(failure.error, Error::Integrity(_)) {
                // The warmer fetches it again and records damage
                // at the source.
                self.l0.remove(key);
                let _ = self.cache.evict(key);
            }
            missing()
        })
    }

    fn search_now(
        &self,
        query: &IndexQuery,
        stop: &dyn Fn() -> bool,
    ) -> Result<ArtifactExecution, Unanswered> {
        let total = Instant::now();
        let places = self.places(query)?;
        if places.len() != query.artifacts.len() {
            return Err(Unanswered::NotHeld(
                "this Server holds only some parts of the index".into(),
            ));
        }
        let open = self.open(query, &places)?;
        let (payload, selection) = (TextPayload::Served, selection(query));
        let found = search_open(&open, &query.prepared, &selection, payload, total, stop);
        let mut found = found.map_err(unanswered)?;
        found.artifacts.clone_from(&query.artifacts);
        Ok(found)
    }

    fn part_now(
        &self,
        query: &IndexQuery,
        step: Step,
        stop: &dyn Fn() -> bool,
    ) -> Result<PartAnswer, Unanswered> {
        let places = self.places(query)?;
        let open = self.open(query, &places)?;
        let given = match step {
            Step::Read(ids) => {
                let found = ids.iter().map(|id| open.find(id));
                let found: Result<Vec<_>, _> = found.collect();
                Given::Passages(found.map_err(|e| unanswered(e.into()))?)
            }
            Step::Figures => given(&open, query, None, stop).map_err(unanswered)?,
            Step::Find(figures) => given(&open, query, Some(figures), stop).map_err(unanswered)?,
        };
        Ok(PartAnswer {
            places,
            reading: open.reading().unwrap_or_default().to_owned(),
            passages: open.index_passages(),
            given,
        })
    }
}

/// `figures`: none to give those of these parts, else those of the whole index.
fn given(
    open: &OpenParts,
    query: &IndexQuery,
    figures: Option<Option<Statistics>>,
    stop: &dyn Fn() -> bool,
) -> Result<Given, Halt> {
    let prepared = &query.prepared;
    let plan = match &prepared.lexical {
        None => None,
        Some(plan) => Some(lexical_plan(plan, |text| open.analyze(text))?),
    };
    let Some(figures) = figures else {
        let plan = plan.unwrap_or_default();
        return Ok(Given::Figures(open.statistics(&plan)?));
    };
    let allowed = selected(open, &selection(query))?;
    let size = |n: i64| usize::try_from(n).unwrap_or(0);
    let mut found = Found::default();
    if let Some(plan) = plan {
        let started = Instant::now();
        let Some(figures) = figures.filter(|figures| figures.cover(&plan)) else {
            return Ok(Given::OtherWords);
        };
        let limit = size(prepared.lexical_candidates);
        let words = open.find_words(&plan, limit, allowed.as_ref(), &figures, stop)?;
        found.words = Some(words);
        found.lexical_ms = started.elapsed().as_secs_f64() * 1000.0;
    }
    if let Some(embedding) = prepared.embedding.as_deref() {
        let started = Instant::now();
        let limit = size(prepared.vector_candidates);
        let near = open.vector_candidates_in(embedding, limit, allowed.as_ref(), stop)?;
        found.nearest = Some(near);
        found.vector_ms = started.elapsed().as_secs_f64() * 1000.0;
    }
    Ok(Given::Found(found))
}

fn selection(query: &IndexQuery) -> Selection {
    Selection {
        facts: query.facts.clone(),
        ..Selection::default()
    }
}

/// Run `work` on the blocking pool. Its argument tells whether nobody waits for
/// the result any more.
async fn blocking<T: Send + 'static>(
    place: impl Send + 'static,
    work: impl FnOnce(&dyn Fn() -> bool) -> Result<T, Unanswered> + Send + 'static,
) -> Result<T, Unanswered> {
    let caller = Caller::default();
    let waiting = caller.waiting();
    let done = tokio::task::spawn_blocking(move || {
        let _place = place;
        work(&|| !waiting.load(std::sync::atomic::Ordering::Relaxed))
    })
    .await;
    drop(caller);
    done.unwrap_or_else(|e| Err(Unanswered::NotHeld(format!("the search ended early: {e}"))))
}

fn unanswered(halt: Halt) -> Unanswered {
    match halt {
        Halt::NoDocumentTable => Unanswered::Refused(
            "this index was built without a table of documents, which a filter needs here; \
             build it again with an index build job of kind rebuild. If PostgreSQL no longer has \
             its passages, for example after retireOld, build a new version from the originals and \
             activate that one"
                .into(),
        ),
        Halt::Engine(e @ (Error::Invalid(_) | Error::Unsupported(_) | Error::Limit(_))) => {
            Unanswered::Refused(e.to_string())
        }
        Halt::Engine(e) => Unanswered::NotHeld(e.to_string()),
        Halt::Contradiction(why) => Unanswered::NotHeld(why),
    }
}
