// SPDX-License-Identifier: Apache-2.0
//! Backfill: give every serving-required version an artifact.
//!
//! A scope cannot be selected for datastore serving until every version it must
//! be able to answer has a verified artifact bound to it (§9.1). Backfill is
//! what makes that true: given a scope, it enumerates those versions and
//! mirrors each one that lacks an artifact.
//!
//! The set includes retired-but-within-horizon versions, not just the active
//! one. That is the whole point — the failure this prevents is a session that
//! resolved a version mid-conversation, watched it stop being active, and then
//! could not read it back.
//!
//! ## Backfill never fails the caller for one bad version
//!
//! Each version is reported independently. A scope where four versions built
//! and one failed is not a failed backfill, it is an *incomplete* one, and the
//! difference matters: the selector CAS refuses an incomplete set, so the
//! honest report is per-version and the completeness judgement belongs to
//! whoever reads it.

use munarium_core::{KernelError, Result};
use munarium_datastore::model::{ArtifactBuildPlan, BuildSpec, Param, ShaperDecision};
use munarium_retrieval_pg::export::VersionFacts;
use munarium_retrieval_pg::required::{RequiredReason, RequiredVersionsPolicy};
use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::artifacts::ArtifactState;
use munarium_store_pg::jobs::ProgressPhase;
use munarium_store_pg::source_retention::DENIED_PREFIX;

use crate::mirror::{
    direct_plan, mirror_index, mirror_index_in, mirror_plan, reconstructed_spec, MirrorContext,
    MirrorOutcome, MirrorTarget,
};

use crate::parts::{divide, existing_plan, sealed_part, Division};

/// What one version's backfill did.
#[derive(Debug, Clone, PartialEq)]
pub struct VersionOutcome {
    pub index_version_id: String,
    pub reason: RequiredReason,
    pub result: BackfillOutcome,
}

#[derive(Debug, Clone, PartialEq)]
pub enum BackfillOutcome {
    Mirror(MirrorOutcome),
    RetentionUnavailable,
    Failed(String),
}

impl VersionOutcome {
    /// Whether this version now has a verified artifact.
    ///
    /// `AlreadyRunning` is deliberately NOT complete: another node holds the
    /// lease and may still fail, so counting it would report coverage that does
    /// not exist yet.
    pub fn is_complete(&self) -> bool {
        matches!(
            self.result,
            BackfillOutcome::Mirror(
                MirrorOutcome::Published { .. }
                    | MirrorOutcome::Converged { .. }
                    | MirrorOutcome::AlreadyBuilt { .. }
            )
        )
    }

    fn is_covered(&self) -> bool {
        self.is_complete()
            || (self.reason == RequiredReason::WithinHorizon
                && self.result == BackfillOutcome::RetentionUnavailable)
    }
}

/// The result of backfilling one scope.
#[derive(Debug, Clone, PartialEq)]
pub struct BackfillReport {
    pub scope_id: String,
    pub policy: &'static str,
    pub versions: Vec<VersionOutcome>,
}

impl BackfillReport {
    /// True when all versions have a verified artifact or are retired and
    /// retention-unavailable, and at least one version has an artifact.
    ///
    /// An empty required set is NOT complete: a collection with no active
    /// version has nothing to serve, and reporting it as ready for datastore
    /// selection would let the CAS pass on a scope that cannot answer a query.
    pub fn is_complete(&self) -> bool {
        self.versions.iter().all(VersionOutcome::is_covered)
            && self.versions.iter().any(VersionOutcome::is_complete)
    }

    pub fn complete_count(&self) -> usize {
        self.versions.iter().filter(|v| v.is_complete()).count()
    }
}

/// Mirror every serving-required version of one collection that lacks an
/// artifact.
///
/// `pin_horizon_secs` comes from the coordinator's configured pin horizon, not
/// from a local default: it is the same number the retention janitor and the
/// eviction leases use, and two of them disagreeing would make a version
/// evictable while still pinned.
pub async fn backfill_collection(
    ctx: &MirrorContext,
    pg: &PgRetrieval,
    collection_id: &str,
    policy: RequiredVersionsPolicy,
    pin_horizon_secs: i64,
) -> Result<BackfillReport> {
    let required = pg
        .required_versions(collection_id, policy, pin_horizon_secs)
        .await?;

    // ClearView R6: a queued backfill retains the set it selected BEFORE it
    // starts the first version, so a cancelled backfill can report which
    // selected versions it never reached.
    if let Some(fence) = &ctx.job_fence {
        let ids: Vec<&str> = required
            .iter()
            .map(|v| v.index_version_id.as_str())
            .collect();
        if !ctx.attempts.record_job_versions(fence, &ids).await? {
            return Err(fence.stale());
        }
    }

    let total = required.len() as u64;
    let mut versions = Vec::with_capacity(required.len());
    for v in required {
        // ClearView R6: a safe boundary between versions. A stop here ends
        // the whole backfill; the per-version failures below are kept in the
        // report, but a cancelled or superseded claim is not a version
        // failure to record and move past.
        ctx.checkpoint(
            ProgressPhase::Versions,
            Some(versions.len() as u64),
            Some(total),
        )
        .await?;
        let target = MirrorTarget::Collection { collection_id };
        let result = if v.retention_unavailable {
            BackfillOutcome::RetentionUnavailable
        } else {
            match backfill_one(ctx, pg, target, &v.index_version_id).await {
                Ok(outcome) => BackfillOutcome::Mirror(outcome),
                Err(KernelError::InvalidInput(message)) if message.starts_with(DENIED_PREFIX) => {
                    BackfillOutcome::RetentionUnavailable
                }
                Err(error) => BackfillOutcome::Failed(error.to_string()),
            }
        };
        versions.push(VersionOutcome {
            index_version_id: v.index_version_id,
            reason: v.reason,
            result,
        });
    }

    let report = BackfillReport {
        scope_id: collection_id.to_string(),
        policy: policy.as_str(),
        versions,
    };
    // The boundary above runs only BEFORE each version, so a stop that landed
    // inside the last one would otherwise reach the caller as an ordinary
    // incomplete report, and a queued backfill stopped for a drain would be
    // recorded `succeeded` with that version never retried. A stopped build
    // that is not complete ends with the fence's stale error instead, like a
    // stop at any other boundary: a drained claim is then released for
    // another builder, and a cancelled or superseded one records nothing. A
    // backfill that completed every version before the stop keeps its result.
    if !report.is_complete() {
        ctx.stop_if_signalled()?;
    }
    Ok(report)
}

/// Mirror one version, reconstructing its spec and plan from what it recorded.
///
/// Exposed on its own because "rebuild this one version" is a real operator
/// request — an artifact that failed verification, or one built under a plan an
/// engine upgrade has superseded.
pub async fn backfill_one(
    ctx: &MirrorContext,
    pg: &PgRetrieval,
    target: MirrorTarget<'_>,
    index_version_id: &str,
) -> Result<MirrorOutcome> {
    let facts = pg.version_facts(index_version_id).await?;
    if pg.in_parts(index_version_id).await? {
        // There are no rows to build it from.
        return match crate::parts::usable(ctx, index_version_id, false).await? {
            Some(head) => Ok(MirrorOutcome::AlreadyBuilt {
                artifact_id: head.artifact_id,
            }),
            None => Err(KernelError::InvalidInput(format!(
                "the passages of index {index_version_id} are only in the parts of its index, \
                 and these cannot be used. Build the collection again"
            ))),
        };
    }
    match target {
        MirrorTarget::Collection { collection_id } => {
            pg.assert_collection_version_readable(collection_id, index_version_id)
                .await?
        }
        MirrorTarget::LegacyShape { shape_ref } => {
            pg.assert_scope_readable("shape", shape_ref).await?
        }
    }
    let sources = match target {
        MirrorTarget::Collection { collection_id } => {
            pg.exported_sources(collection_id, index_version_id).await?
        }
        MirrorTarget::LegacyShape { .. } => pg.exported_legacy_sources(index_version_id).await?,
    };

    if let (MirrorTarget::Collection { collection_id }, Some(_)) = (target, &facts.semantic) {
        let coverage = pg
            .semantic_coverage(collection_id, index_version_id)
            .await?;
        if coverage.chunks != coverage.vectors {
            return Err(KernelError::InvalidInput(format!(
                "semantic index {index_version_id} has vectors for {} of {} chunks. Finish its \
                 build first",
                coverage.vectors, coverage.chunks
            )));
        }
    }
    let dims = facts
        .embedded
        .then_some(munarium_retrieval_pg::EMBED_DIMS as u32);
    let mut spec = reconstructed_spec(
        target,
        &facts.shape_ref,
        facts.watermark_seq,
        dims,
        &sources,
        // The version's OWN recorded extractor set. A manifest that predates
        // the field says `unknown`, which is true; substituting the current
        // extractor version would state that this version's text was produced
        // by software that may not have existed when it was built.
        facts
            .recorded_extractor_version
            .as_deref()
            .unwrap_or("unknown"),
    );
    if let (Some(embedder), Some((space, dimensions))) = (&mut spec.embedder, &facts.semantic) {
        embedder.model = space.clone();
        embedder.dimensions = *dimensions as u32;
    }
    if let MirrorTarget::Collection { collection_id } = target {
        if let Some(exclusions) = pg
            .retention_empty_exclusions(index_version_id, Some(collection_id))
            .await?
        {
            use munarium_datastore::model::RETENTION_EXCLUSIONS_SHA256;
            use sha2::Digest as _;
            spec.extractor.config.insert(
                RETENTION_EXCLUSIONS_SHA256.into(),
                Param::Text(hex::encode(sha2::Sha256::digest(exclusions.to_string()))),
            );
        }
    }
    // ClearView R6: a queued rebuild selects its one version; inside a
    // backfill the set is already recorded and this is a no-op.
    if let Some(fence) = &ctx.job_fence {
        if !ctx
            .attempts
            .record_job_versions(fence, &[index_version_id])
            .await?
        {
            return Err(fence.stale());
        }
    }
    let existing = match target {
        MirrorTarget::Collection { .. } => existing_plan(ctx, index_version_id).await?,
        MirrorTarget::LegacyShape { .. } => None,
    };
    if let Some(plan) = existing {
        return mirror_index(ctx, pg, target, index_version_id, &spec, &plan).await;
    }
    let mut division = match target {
        MirrorTarget::Collection { collection_id } => {
            divide(
                ctx,
                pg,
                collection_id,
                index_version_id,
                &spec,
                facts.chunks,
            )
            .await?
        }
        MirrorTarget::LegacyShape { .. } => None,
    };
    if let Some(whole) = &mut division {
        while let Some(part) = whole.next_part() {
            let built = seal_division(ctx, pg, target, index_version_id, &spec, &facts, &part);
            match sealed_part(built.await?) {
                Ok(artifact_id) => whole.add_part(&part, index_version_id, &artifact_id),
                Err(elsewhere) => return Ok(elsewhere),
            }
        }
        return seal_division(ctx, pg, target, index_version_id, &spec, &facts, whole).await;
    }
    let plan = copy_plan(ctx, index_version_id, &facts, facts.chunks).await?;
    mirror_index(ctx, pg, target, index_version_id, &spec, &plan).await
}

/// Seal the documents that `division` leaves to this artifact.
async fn seal_division(
    ctx: &MirrorContext,
    pg: &PgRetrieval,
    target: MirrorTarget<'_>,
    index_version_id: &str,
    spec: &BuildSpec,
    facts: &VersionFacts,
    division: &Division,
) -> Result<MirrorOutcome> {
    let mut plan = copy_plan(ctx, index_version_id, facts, division.own_passages).await?;
    division.record(&mut plan)?;
    let division = Some(division);
    mirror_index_in(ctx, pg, target, index_version_id, spec, &plan, division).await
}

/// The plan for a copy of a version that PostgreSQL holds.
///
/// Above the threshold the copy gets the approximate vector index, like a
/// direct build. A version that already has an exact copy keeps it: a second
/// one would be built and never be bound.
async fn copy_plan(
    ctx: &MirrorContext,
    index_version_id: &str,
    facts: &VersionFacts,
    passages: u64,
) -> Result<ArtifactBuildPlan> {
    let has_vectors = facts.embedded;
    let named = |mut plan: ArtifactBuildPlan| {
        if let Some((space, _)) = facts.semantic.as_ref().filter(|_| has_vectors) {
            plan.shaper.decisions.push(ShaperDecision {
                setting: "vector.space".into(),
                chosen: Param::Text(space.clone()),
                because: "the version is searched by these learned vectors".into(),
                threshold: None,
                observed: None,
            });
        }
        plan
    };
    let exact = named(mirror_plan(has_vectors));
    if !has_vectors || !ctx.vector_policy.wants_approximate(passages) {
        return Ok(exact);
    }
    let exact_hash = exact
        .plan_sha256()
        .map_err(|e| KernelError::InvalidInput(format!("canonical plan: {e}")))?;
    let existing = ctx.catalog.artifacts_for_version(index_version_id).await?;
    let kept = existing
        .iter()
        .any(|a| a.artifact_plan_sha256 == exact_hash && a.state == ArtifactState::Verified);
    Ok(match kept {
        true => exact,
        false => named(direct_plan(true, passages, &ctx.vector_policy)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn outcome(result: BackfillOutcome) -> VersionOutcome {
        VersionOutcome {
            index_version_id: "idx-a".into(),
            reason: RequiredReason::Active,
            result,
        }
    }

    /// Converged and already-built are successes. Counting them as failures
    /// would make a healthy re-run of a backfill look like an outage.
    #[test]
    fn convergence_counts_as_coverage_and_a_held_lease_does_not() {
        assert!(outcome(BackfillOutcome::Mirror(MirrorOutcome::Converged {
            artifact_id: "a".into()
        }))
        .is_complete());
        assert!(
            outcome(BackfillOutcome::Mirror(MirrorOutcome::AlreadyBuilt {
                artifact_id: "a".into()
            }))
            .is_complete()
        );
        assert!(
            !outcome(BackfillOutcome::Mirror(MirrorOutcome::AlreadyRunning {
                owner_node_id: "n".into()
            }))
            .is_complete()
        );
        assert!(!outcome(BackfillOutcome::Failed("boom".into())).is_complete());
    }

    /// A scope with no required versions is not a covered scope. Reporting it
    /// complete would let the selector CAS pass on something that cannot answer
    /// a query at all.
    #[test]
    fn an_empty_required_set_is_not_complete() {
        let report = BackfillReport {
            scope_id: "col".into(),
            policy: "active_pinned_and_horizon",
            versions: vec![],
        };
        assert!(!report.is_complete());
        assert_eq!(report.complete_count(), 0);
    }

    #[test]
    fn one_failed_version_makes_the_scope_incomplete() {
        let report = BackfillReport {
            scope_id: "col".into(),
            policy: "active",
            versions: vec![
                outcome(BackfillOutcome::Mirror(MirrorOutcome::Published {
                    artifact_id: "a".into(),
                    chunks: 3,
                    bound_staged: true,
                })),
                outcome(BackfillOutcome::Failed("export failed".into())),
            ],
        };
        assert!(!report.is_complete());
        assert_eq!(report.complete_count(), 1);
    }
}
