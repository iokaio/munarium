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
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_datastore::{ArtifactCacheKey, Error};

use crate::executor::{
    open_resident, search_open, ArtifactExecution, Caller, Halt, L0Cache, Selection, TextPayload,
};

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
    /// Every artifact of the index, the one that lists the others first.
    pub artifacts: Vec<NamedArtifact>,
    pub prepared: Arc<PreparedSearchQuery>,
    /// `None` permits every document.
    pub facts: Option<DocumentRestriction>,
}

impl IndexQuery {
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
}

/// The artifacts that this process holds for others.
pub struct HeldIndexes {
    pub cache: Arc<L1Cache>,
    pub l0: Arc<L0Cache>,
    pub reader: ReaderCapabilities,
    pub limits: Limits,
}

impl HeldIndexes {
    /// Search on the blocking pool. The search ends before its next part when
    /// this future is dropped. `place` is free again when the search has ended.
    pub async fn search(
        self: &Arc<Self>,
        query: IndexQuery,
        place: impl Send + 'static,
    ) -> Result<ArtifactExecution, Unanswered> {
        let caller = Caller::default();
        let waiting = caller.waiting();
        let held = Arc::clone(self);
        let done = tokio::task::spawn_blocking(move || {
            let _place = place;
            let stop = || !waiting.load(std::sync::atomic::Ordering::Relaxed);
            held.search_now(&query, &stop)
        })
        .await;
        drop(caller);
        done.unwrap_or_else(|e| Err(Unanswered::NotHeld(format!("the search ended early: {e}"))))
    }

    fn search_now(
        &self,
        query: &IndexQuery,
        stop: &dyn Fn() -> bool,
    ) -> Result<ArtifactExecution, Unanswered> {
        let total = Instant::now();
        if query.artifacts.is_empty() {
            return Err(Unanswered::Refused("the search names no artifact".into()));
        }
        let keys: Vec<_> = query
            .artifacts
            .iter()
            .map(|artifact| {
                ArtifactCacheKey::new(
                    query.isolation_domain.clone(),
                    artifact.index_version_id.clone(),
                    artifact.artifact_id.clone(),
                )
            })
            .collect();
        let used: Option<Vec<_>> = keys
            .iter()
            .map(|key| self.cache.use_resident(key, Residency::ServingRequired))
            .collect();
        let missing = || Unanswered::NotHeld("this Server does not hold the index".into());
        let open = match (self.l0.get_exact(&keys), used) {
            (Some(open), _) => open,
            // Open with other artifacts than the question names.
            (None, _) if self.l0.get(&keys[0]).is_some() => return Err(missing()),
            (None, Some(local)) => {
                let local = keys.iter().cloned().zip(local.into_iter().map(|r| r.path));
                open_resident(&self.l0, local.collect(), &self.reader, &self.limits).map_err(
                    |failure| {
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
                    },
                )?
            }
            (None, None) => return Err(missing()),
        };
        let selection = Selection {
            facts: query.facts.clone(),
            ..Selection::default()
        };
        search_open(
            &open,
            &query.prepared,
            &selection,
            TextPayload::Served,
            total,
            stop,
        )
        .map_err(|halt| match halt {
            Halt::NoDocumentTable => Unanswered::Refused(
                "this index was built without a table of documents, which a filter needs here; \
                 build it again with an index build job of kind rebuild"
                    .into(),
            ),
            Halt::Engine(e @ (Error::Invalid(_) | Error::Unsupported(_) | Error::Limit(_))) => {
                Unanswered::Refused(e.to_string())
            }
            Halt::Engine(e) => Unanswered::NotHeld(e.to_string()),
            Halt::Contradiction(why) => Unanswered::NotHeld(why),
        })
    }
}
