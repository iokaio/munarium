// SPDX-License-Identifier: Apache-2.0
//! Which documents of a new index version need a new artifact.
//!
//! The artifact of the active version stays in use for every document that the
//! new version holds unchanged. The build seals the other documents and lists
//! what it keeps, so its work follows the change and not the collection.

use std::collections::{HashMap, HashSet};

use munarium_core::{KernelError, Result};
use munarium_datastore::model::{ArtifactBuildPlan, BuildSpec, Param, ShaperDecision};
use munarium_datastore::parts::{Outline, PartRef, FEATURE_BIT};
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_retrieval_pg::PgRetrieval;
use munarium_store_pg::artifacts::{ArtifactRow, ArtifactState, BindingSlot};
use munarium_store_pg::source_retention::denied_among;

use crate::mirror::{guard_blocked_publication, MirrorContext};

/// Passages that one part holds at most, unless the operator sets another size.
pub const DEFAULT_PART_PASSAGES: u64 = 500_000;

/// Read `MUNARIUM_DATASTORE_PART_PASSAGES`. Unset gives the default and `off`
/// gives every version one artifact with all its passages.
pub fn part_passages(raw: Option<&str>) -> Result<Option<u64>> {
    match raw.map(str::trim) {
        None | Some("") => Ok(Some(DEFAULT_PART_PASSAGES)),
        Some("off") => Ok(None),
        Some(value) => match value.parse::<u64>() {
            Ok(n) if n > 0 => Ok(Some(n)),
            _ => Err(KernelError::InvalidInput(format!(
                "MUNARIUM_DATASTORE_PART_PASSAGES is {value:?}. Use a positive number of \
                 passages or off"
            ))),
        },
    }
}

/// The parts that a build keeps and the documents that it seals.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Division {
    pub parts: Vec<PartRef>,
    pub kept: HashSet<String>,
    /// Passages of the whole index.
    pub passages: u64,
    /// Passages of the documents that are not kept.
    pub own_passages: u64,
    size: u64,
}

impl Division {
    /// Record the list in the plan, so that the plan's hash names this build.
    pub(crate) fn record(&self, plan: &mut ArtifactBuildPlan) -> Result<()> {
        use sha2::Digest as _;
        let list = serde_json::to_vec(&self.parts)
            .map_err(|e| KernelError::InvalidInput(format!("part list: {e}")))?;
        plan.envelope.feature_bits.push(FEATURE_BIT.into());
        plan.shaper.decisions.push(ShaperDecision {
            setting: "parts.kept_sha256".into(),
            chosen: Param::Text(hex::encode(sha2::Sha256::digest(list))),
            because: "the other parts hold every unchanged document".into(),
            threshold: Some(Param::Int(self.size as i64)),
            observed: Some(Param::Int(self.own_passages as i64)),
        });
        Ok(())
    }
}

/// An artifact of the base version.
struct Kept {
    version: String,
    artifact: String,
    passages: u64,
    /// Documents that were already excluded, or that changed.
    excluded: HashSet<String>,
    /// Every other document, with its passages.
    live: HashMap<String, u64>,
}

impl Kept {
    fn live_passages(&self) -> u64 {
        self.live.values().sum()
    }
}

/// Decide which artifacts stay. `total` is the number of passages of the new
/// version and `size` the size of a full part.
///
/// A part is built anew when almost a third of it no longer counts, when a
/// document in it was denied, or when it is small enough to read again each
/// time. Small parts join the new one until the rest is more than twice as
/// large, so a passage is written again only a few times while a collection
/// grows, and the number of parts follows the size of the collection.
fn choose(mut parts: Vec<Kept>, denied: &HashSet<String>, total: u64, size: u64) -> Vec<Kept> {
    parts.retain(|p| {
        let live = p.live_passages();
        live * 10 >= p.passages * 7 && live > size / 64 && p.excluded.is_disjoint(denied)
    });
    parts.sort_by_key(|p| std::cmp::Reverse(p.live_passages()));
    let mut own = total - parts.iter().map(Kept::live_passages).sum::<u64>();
    while let Some(smallest) = parts.last().map(Kept::live_passages) {
        let joined = own + smallest;
        // An artifact without a passage cannot be sealed.
        if own > 0 && (smallest > 2 * own || joined > size) {
            break;
        }
        parts.pop();
        own = joined;
    }
    parts
}

/// The plan of the parted artifact that this version already has. A repeated
/// build of the version then finds it.
pub(crate) async fn existing_plan(
    ctx: &MirrorContext,
    index_version_id: &str,
) -> Result<Option<ArtifactBuildPlan>> {
    let Some(head) = usable(ctx, index_version_id, true).await? else {
        return Ok(None);
    };
    let plan = ctx
        .catalog
        .artifact_plan(index_version_id, &head.artifact_id)
        .await?;
    plan.map(|plan| {
        serde_json::from_value(plan)
            .map_err(|e| KernelError::Storage(format!("recorded artifact plan: {e}")))
    })
    .transpose()
}

/// The verified artifact that answers for a version, or that will. Every part
/// of it must be usable too. `in_parts` passes over a complete artifact.
async fn usable(
    ctx: &MirrorContext,
    index_version_id: &str,
    in_parts: bool,
) -> Result<Option<ArtifactRow>> {
    for slot in [BindingSlot::Serving, BindingSlot::Staged] {
        let Some(bound) = ctx.catalog.binding(index_version_id, slot).await? else {
            continue;
        };
        let Some(head) = ctx
            .catalog
            .artifact(index_version_id, &bound.artifact_id)
            .await?
            .filter(|head| head.in_parts || !in_parts)
        else {
            continue;
        };
        let mut all = match head.in_parts {
            true => {
                ctx.catalog
                    .parts(index_version_id, &head.artifact_id)
                    .await?
            }
            false => Vec::new(),
        };
        all.push(head);
        let mut ready = true;
        for part in &all {
            ready &= part.state == ArtifactState::Verified
                && guard_blocked_publication(ctx, &part.index_version_id, &part.artifact_id)
                    .await
                    .is_ok();
        }
        if ready {
            return Ok(all.pop());
        }
    }
    Ok(None)
}

/// Compare the version with the active one and decide what to keep. `None`
/// means that the build seals every document into one artifact.
pub(crate) async fn divide(
    ctx: &MirrorContext,
    pg: &PgRetrieval,
    collection_id: &str,
    index_version_id: &str,
    spec: &BuildSpec,
    total: u64,
) -> Result<Option<Division>> {
    let Some(size) = ctx.part_passages else {
        return Ok(None);
    };
    let Some(base) = pg.current_active_collection_index(collection_id).await? else {
        return Ok(None);
    };
    let recorded = pg.recorded_filter_sources(index_version_id).await?;
    if base == index_version_id || total <= size / 64 || recorded.is_none() {
        return Ok(None);
    }
    let Some(head) = usable(ctx, &base, false).await? else {
        return Ok(None);
    };
    let mut rows = vec![head];
    if rows[0].in_parts {
        rows.extend(ctx.catalog.parts(&base, &rows[0].artifact_id).await?);
    }
    let Some(outlines) = outlines(ctx, &rows, spec).await? else {
        return Ok(None);
    };
    let changed = pg
        .changed_documents(collection_id, &base, index_version_id)
        .await?;

    let listed = outlines[0].parts.clone();
    if listed.len() + 1 != rows.len() {
        return Ok(None);
    }
    let excluded = std::iter::once(Vec::new()).chain(listed.into_iter().map(|p| p.excluded));
    let mut parts = Vec::with_capacity(rows.len());
    for ((row, outline), excluded) in rows.into_iter().zip(outlines).zip(excluded) {
        let mut excluded: HashSet<String> = excluded.into_iter().collect();
        let mut live: HashMap<_, _> = outline.documents.unwrap_or_default().into_iter().collect();
        excluded.extend(live.keys().filter(|id| changed.contains(*id)).cloned());
        live.retain(|id, _| !excluded.contains(id));
        parts.push(Kept {
            version: row.index_version_id,
            artifact: row.artifact_id,
            passages: outline.passages,
            excluded,
            live,
        });
    }
    // Unchanged documents have the same passages in both versions.
    if parts.iter().map(Kept::live_passages).sum::<u64>() > total {
        return Ok(None);
    }
    let ids: Vec<String> = parts.iter().flat_map(|p| p.excluded.clone()).collect();
    let denied = denied_among(pg.pool(), ctx.catalog.tenant_id(), &ids).await?;
    let parts = choose(parts, &denied.into_iter().collect(), total, size);
    if parts.is_empty() {
        return Ok(None);
    }
    let own_passages = total - parts.iter().map(Kept::live_passages).sum::<u64>();
    let kept = parts.iter().flat_map(|p| p.live.keys().cloned()).collect();
    let parts = parts.into_iter().map(|p| {
        let mut excluded: Vec<String> = p.excluded.into_iter().collect();
        excluded.sort_unstable();
        PartRef {
            index_version_id: p.version,
            artifact_id: p.artifact,
            passages: p.passages,
            excluded,
        }
    });
    Ok(Some(Division {
        parts: parts.collect(),
        kept,
        passages: total,
        own_passages,
        size,
    }))
}

/// `None` if one of the artifacts was analyzed or embedded otherwise than
/// `spec` states, or cannot say which documents it holds.
async fn outlines(
    ctx: &MirrorContext,
    rows: &[ArtifactRow],
    spec: &BuildSpec,
) -> Result<Option<Vec<Outline>>> {
    let mut stores = Vec::with_capacity(rows.len());
    for row in rows {
        let store = ctx.stores.store_for_prefix(&row.artifact_uri)?;
        stores.push((store, row.artifact_id.clone()));
    }
    let read = tokio::task::spawn_blocking(move || {
        let (reader, limits) = (ReaderCapabilities::v1(), Limits::default());
        stores
            .iter()
            .map(|(store, id)| Outline::read(store.as_ref(), id, &reader, &limits))
            .collect::<std::result::Result<Vec<_>, _>>()
    })
    .await
    .map_err(|e| KernelError::Storage(format!("reading the parts: {e}")))?;
    let outlines = match read {
        Ok(outlines) => outlines,
        // The build does not depend on the older artifact.
        Err(error) => {
            tracing::warn!(%error, "an artifact cannot be kept as a part; building all documents");
            return Ok(None);
        }
    };
    let same = |o: &Outline| {
        o.documents.is_some()
            && o.spec.lexical_analysis == spec.lexical_analysis
            && o.spec.embedder == spec.embedder
    };
    Ok(outlines.iter().all(same).then_some(outlines))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part(name: &str, live: u64, excluded: u64) -> Kept {
        Kept {
            version: "v".into(),
            artifact: name.into(),
            passages: live + excluded,
            excluded: HashSet::from([format!("{name}-gone")]),
            live: HashMap::from([(format!("{name}-doc"), live)]),
        }
    }

    fn chosen(parts: Vec<Kept>, denied: &[&str], new: u64) -> Vec<String> {
        let total = parts.iter().map(Kept::live_passages).sum::<u64>() + new;
        let denied = denied.iter().map(|id| id.to_string()).collect();
        let kept = choose(parts, &denied, total, 64_000);
        kept.into_iter().map(|p| p.artifact).collect()
    }

    #[test]
    fn large_unchanged_parts_stay_and_small_ones_join() {
        let usual = || vec![part("large", 60_000, 0), part("middle", 9_000, 100)];
        assert_eq!(chosen(usual(), &[], 10), ["large", "middle"]);
        assert_eq!(chosen(usual(), &[], 5_000), ["large"]);
        // Together they exceed the size of a part.
        assert_eq!(chosen(usual(), &[], 40_000), ["large", "middle"][..1]);
        // At or below a 64th of the size a part is always written again.
        assert_eq!(chosen(vec![part("small", 1_000, 0)], &[], 10), [""; 0]);
        // Too much of it no longer counts.
        let worn = vec![part("large", 60_000, 0), part("worn", 20_000, 9_000)];
        assert_eq!(chosen(worn, &[], 10), ["large"]);
        // A denied document does not stay in a part.
        assert_eq!(chosen(usual(), &["large-gone"], 10), ["middle"]);
        // Only a removal: the smallest part gives the new one its passages.
        assert_eq!(chosen(usual(), &[], 0), ["large"]);
    }

    #[test]
    fn the_setting_refuses_what_it_cannot_read() {
        assert_eq!(part_passages(None).unwrap(), Some(DEFAULT_PART_PASSAGES));
        assert_eq!(part_passages(Some("off")).unwrap(), None);
        assert_eq!(part_passages(Some("1000")).unwrap(), Some(1_000));
        for wrong in ["0", "many", "-1"] {
            assert!(part_passages(Some(wrong)).is_err(), "{wrong}");
        }
    }
}
