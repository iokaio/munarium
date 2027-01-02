// SPDX-License-Identifier: Apache-2.0
//! Datastore serving: the `datastore` mode's dispatch, and the
//! no-fallback contract it keeps.
//!
//! The rules are §9.1's, made code:
//!
//! - The rollout selector decides WHICH scopes the datastore serves. An
//!   unselected scope — no row, or a row saying `postgres` — continues on
//!   PostgreSQL by policy. That is routing, not fallback.
//! - Once a scope IS selected, every failure past that point is an explicit
//!   [`KernelError::DatastoreUnavailable`]: a missing serving binding, an
//!   unverified artifact, a quarantined cache key, an unopenable component.
//!   **Nothing here ever retries the query against PostgreSQL.** A silent
//!   per-request fallback would make the datastore look healthy exactly when
//!   it is broken, and would serve two different engines' answers under one
//!   scope without anyone choosing that. Rollback is an operator's selector
//!   change — observable, audited, deliberate.
//! - The VERSION being served is resolved from PostgreSQL's control plane
//!   (the active pointer or the caller's pin) exactly as the PostgreSQL path
//!   resolves it; the datastore chooses only the PHYSICAL artifact, through
//!   the `serving` binding. An exact-version request either opens that exact
//!   verified artifact or fails; it never substitutes a newer version.
//!
//! New artifact records freeze source hashes and locations alongside text.
//! Pre-1.2 artifacts resolve missing hashes from their pinned PostgreSQL chunk
//! rows. The latest source catalog is never substituted for historical identity.

use std::collections::HashSet;
use std::sync::Arc;

use munarium_core::retrieval::{PreparedSearchQuery, ProvenanceEnvelope, SearchResult};
use munarium_core::{KernelError, Result};
use munarium_datastore::documents::DocumentRestriction;
use munarium_datastore::hydrate::Residency;
use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::artifact_damage::ReleaseDecision;
use munarium_store_pg::artifacts::BindingSlot;
use munarium_store_pg::rollout::RolloutSelector;

use crate::executor::{ArtifactExecutor, ExecutionOutcome, Selection, TextPayload};

/// The serving-side machinery for one tenant: the selector that routes and
/// the executor that answers.
pub struct ServingPlane {
    pub selector: RolloutSelector,
    pub executor: Arc<ArtifactExecutor>,
}

impl std::fmt::Debug for ServingPlane {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServingPlane").finish_non_exhaustive()
    }
}

impl ServingPlane {
    /// Whether the selector routes this scope to the datastore.
    ///
    /// A selector read per search rather than a cached snapshot: immediate
    /// consistency for the operator's rollback lever, at the cost of one
    /// indexed primary-key read. The plan's `ROLLOUT_REFRESH_MS` cache is the
    /// optimization to take when this read shows up in a profile — with the
    /// note that it trades rollback latency for it.
    pub async fn routes_to_datastore(&self, scope_kind: &str, scope_id: &str) -> Result<bool> {
        Ok(self
            .selector
            .get(scope_kind, scope_id)
            .await?
            .map(|entry| entry.serving == "datastore")
            .unwrap_or(false))
    }

    /// Serve one prepared query for a datastore-selected scope.
    ///
    /// `scope` is the selector scope this request was routed under — it names
    /// the failure, so an operator reading a `datastore-unavailable` problem
    /// knows which selector row to roll back.
    pub async fn search(
        &self,
        pg: &PgRetrieval,
        scope: (&str, &str),
        index_version_id: &str,
        watermark: u64,
        prepared: &Arc<PreparedSearchQuery>,
    ) -> Result<SearchResult> {
        self.search_observed(pg, scope, index_version_id, watermark, prepared)
            .await
            .map(|(result, _)| result)
    }

    /// [`Self::search`], also returning the engine's own per-leg work record
    /// (R1 search-execution disclosure). The hits are identical; only the
    /// observations that `search` discards are kept.
    pub async fn search_observed(
        &self,
        pg: &PgRetrieval,
        scope: (&str, &str),
        index_version_id: &str,
        watermark: u64,
        prepared: &Arc<PreparedSearchQuery>,
    ) -> Result<(SearchResult, crate::shadow::PhaseLatency)> {
        self.search_in(pg, scope, index_version_id, watermark, prepared, None, None)
            .await
    }

    /// Whether the serving artifact of this version holds learned vectors of
    /// `space`.
    pub(crate) async fn holds_space(&self, index_version_id: &str, space: &str) -> Result<bool> {
        let catalog = &self.executor.catalog;
        let Some(bound) = catalog
            .binding(index_version_id, BindingSlot::Serving)
            .await?
        else {
            return Ok(false);
        };
        let row = catalog
            .artifact(index_version_id, &bound.artifact_id)
            .await?;
        Ok(row.is_some_and(|a| a.vector_space.as_deref() == Some(space)))
    }

    /// `space` is the embedding space and the number of dimensions of a
    /// learned query vector. Without it the vector is a hash vector.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn search_in(
        &self,
        pg: &PgRetrieval,
        scope: (&str, &str),
        index_version_id: &str,
        watermark: u64,
        prepared: &Arc<PreparedSearchQuery>,
        filter: Option<&munarium_retrieval_pg::SourceFilter>,
        space: Option<(&str, usize)>,
    ) -> Result<(SearchResult, crate::shadow::PhaseLatency)> {
        let unavailable = |reason: &str| {
            KernelError::DatastoreUnavailable(format!(
                "{} {} (version {index_version_id}): {reason}",
                scope.0, scope.1
            ))
        };

        let restriction = filter.map(|f| DocumentRestriction {
            path_prefixes: f.list("prefixes"),
            media_types: f.list("media"),
            source: f
                .value("source")
                .map(|id| (id, f.value("digest").unwrap_or_default())),
            date_from: f.value("date_from"),
            date_to: f.value("date_to"),
        });
        let execute = |sources: Option<HashSet<String>>| {
            self.executor.execute_in(
                index_version_id,
                BindingSlot::Serving,
                Residency::ServingRequired,
                TextPayload::Served,
                prepared,
                Selection {
                    facts: restriction.clone(),
                    sources,
                    space: space.map(|(id, _)| id.to_string()),
                },
            )
        };
        let mut outcome = execute(None).await;
        if let (None, Some(filter)) = (&outcome, filter) {
            // An older artifact has no table of documents.
            let sources = pg
                .matching_sources(scope.1, index_version_id, filter)
                .await?;
            outcome = execute(Some(sources.into_iter().collect())).await;
        }
        let mut execution = match outcome {
            Some(ExecutionOutcome::Executed(e)) => e,
            Some(ExecutionOutcome::Refused(reason) | ExecutionOutcome::Failed(reason)) => {
                let given_up = self.executor.catalog.is_given_up(index_version_id).await;
                if given_up.unwrap_or(false) {
                    // A longer way is better advice than one that is impossible.
                    let kept = self.executor.catalog.passages_in_postgres(index_version_id);
                    let advice = match kept.await.unwrap_or(false) {
                        true => ", or build the artifact of this version again".to_owned(),
                        false => format!(
                            "; {}",
                            munarium_store_pg::index_removals::BUILD_A_NEW_VERSION
                        ),
                    };
                    return Err(KernelError::InvalidInput(format!(
                        "version {index_version_id} of {} {} is no longer kept, because it was not in use for longer than MUNARIUM_DATASTORE_RETIRED_RETENTION; search the active version{advice}",
                        scope.0, scope.1
                    )));
                }
                return Err(unavailable(&reason));
            }
            Some(ExecutionOutcome::Busy) => {
                return Err(KernelError::Overloaded(
                    "the search Servers have as many searches as they take".into(),
                ))
            }
            None => return Err(unavailable("the artifact cannot apply this filter")),
        };

        let admission = std::mem::take(&mut execution.admission);

        // New artifacts carry immutable source hashes. Older artifacts resolve
        // them only from the pinned index's chunk rows, never the latest catalog.
        let mut hits = execution.hits;
        let mut source_ids: Vec<String> = hits.iter().map(|h| h.source_id.clone()).collect();
        source_ids.sort();
        source_ids.dedup();
        // This indexed live read is outside L0/L1 artifact caches. Historical
        // pins cannot bypass a denial even after their PG chunks are retired.
        pg.assert_sources_readable(&source_ids).await?;
        let missing: Vec<String> = hits
            .iter()
            .filter(|h| h.source_content_hash.is_empty())
            .map(|h| h.source_id.clone())
            .collect();
        let provenance = if missing.is_empty() {
            Default::default()
        } else {
            pg.pinned_source_hashes(
                index_version_id,
                (scope.0 == "collection").then_some(scope.1),
                &missing,
            )
            .await?
        };
        for hit in hits.iter_mut() {
            if hit.source_content_hash.is_empty() {
                hit.source_content_hash = provenance
                    .get(&hit.source_id)
                    .cloned()
                    .ok_or_else(|| unavailable("pinned source provenance is unavailable"))?;
            }
        }

        let mut hashes: Vec<String> = hits
            .iter()
            .map(|h| h.source_content_hash.clone())
            .filter(|h| !h.is_empty())
            .collect();
        hashes.sort();
        hashes.dedup();
        let mut source_paths: Vec<String> = hits.iter().map(|h| h.source_path.clone()).collect();
        source_paths.sort();
        source_paths.dedup();

        // The release fence (ART1): the result leaves only if the pin is
        // still at the generation it was admitted at and unblocked. A block
        // that committed first refuses it, even if a clearance followed; an
        // unavailable check suppresses it. Done last, after every other step
        // that could still refuse, so nothing is authorized and then dropped.
        if let Some(damage) = &self.executor.damage {
            match damage.ledger.release(&admission).await {
                Ok(ReleaseDecision::Authorized) => {}
                Ok(ReleaseDecision::Refused(reason)) => return Err(unavailable(&reason)),
                Err(e) => {
                    return Err(unavailable(&format!(
                        "integrity release check unavailable: {e}"
                    )))
                }
            }
        }

        Ok((
            SearchResult {
                envelope: ProvenanceEnvelope {
                    chunk_ids: hits.iter().map(|h| h.chunk_id.clone()).collect(),
                    source_ids,
                    source_paths,
                    source_content_hashes: hashes,
                    index_version: index_version_id.to_string(),
                    event_watermark: watermark,
                    // The embedder that produced the artifact's vectors — the
                    // same one the prepared query's vector came from.
                    provider_fingerprint: Some(match space {
                        Some((id, dims)) => format!("endpoint/{id}/{dims}"),
                        None => format!(
                            "local/{}/{}",
                            munarium_retrieval_pg::LOCAL_EMBEDDER,
                            munarium_retrieval_pg::EMBED_DIMS
                        ),
                    }),
                },
                hits,
            },
            execution.latency,
        ))
    }
}
