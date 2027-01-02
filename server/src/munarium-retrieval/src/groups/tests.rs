// SPDX-License-Identifier: Apache-2.0
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

use munarium_core::retrieval::{ContentDemotionRule, LexicalQueryPlan, PreparedSearchQuery};
use munarium_datastore::documents::{DocumentFacts, DocumentRestriction};
use munarium_datastore::hydrate::{CacheBudget, L1Cache, Residency};
use munarium_datastore::model::{ArtifactBuildPlan, BuildSpec};
use munarium_datastore::parts::{PartRef, FEATURE_BIT};
use munarium_datastore::shard::ShardWriter;
use munarium_datastore::store::LocalFileStore;
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_datastore::PreparedChunk;

use super::*;
use crate::executor::L0Cache;
use crate::holders::HeldIndexes;

const DOMAIN: &str = "tenant-a";

fn names(groups: &[&str]) -> Vec<String> {
    groups.iter().map(|g| g.to_string()).collect()
}

fn artifact(id: String) -> NamedArtifact {
    NamedArtifact {
        index_version_id: "iv".into(),
        artifact_id: id,
    }
}

#[test]
fn a_new_group_takes_only_its_share() {
    let of = |groups: &[&str]| Division::new("n".into(), names(groups), "d".into());
    let (two, three) = (of(&["a", "b"]), of(&["b", "c", "a"]));
    let parts: Vec<_> = (0..3000)
        .map(|n| artifact(format!("sha256:{n:064x}")))
        .collect();
    for group in ["a", "b", "c"] {
        let share = three.share_of(group, &parts).len();
        assert!((850..1150).contains(&share), "{group}: {share}");
    }
    for part in &parts {
        let now = three.group(three.group_of(&part.artifact_id));
        assert!(now == "c" || now == two.group(two.group_of(&part.artifact_id)));
    }
    // Another release with another formula would look for the parts elsewhere.
    let places: Vec<_> = (0..12)
        .map(|n| three.group_of(&parts[n].artifact_id))
        .collect();
    assert_eq!(places, PLACES);
}
const PLACES: [usize; 12] = [2, 0, 2, 0, 1, 2, 2, 1, 0, 2, 0, 1];

fn inputs() -> (BuildSpec, ArtifactBuildPlan) {
    let spec = serde_json::json!({
        "spec_version": 1,
        "scope": {"kind": "collection", "id": "c"},
        "sources": [],
        "snapshot": {"watermark_seq": 1},
        "shape": {"ref": "para", "version": 1},
        "chunker": {"name": "para", "version": "para@1", "params": {}},
        "extractor": {"name": "x", "version": "1", "config": {}, "per_source": []},
        "embedder": {"model": "local-hash@1", "dimensions": 3, "normalization": "l2",
            "metric": "cosine"},
        "lexical_analysis": {
            "contract_version": 1, "tokenizer": "munarium-pg-compat@1",
            "stemmer": "snowball-english",
            "stop_terms_ref": {"ref": "pg16/english", "sha256": "e".repeat(64)},
            "index_options": {"positions": true, "case_folding": "lowercase",
                "accent_folding": "none"}},
        "reconstructed": false
    });
    let plan = serde_json::json!({
        "plan_version": 1,
        "envelope": {"format_version": 1, "feature_bits": ["records.v1"]},
        "lexical": {"engine_id": "tantivy", "engine_revision": "0.22.0", "positions": true,
            "segments": null, "compression": null},
        "vector": {"engine_id": "munarium-flat", "engine_revision": "0.1.0", "kind": "exact",
            "quantization": null, "graph": null, "rescore_depth": null},
        "records": {"format": "munarium-records@1", "compression": null},
        "range_map": null,
        "shaper": {"policy_version": 1, "decisions": []}
    });
    (
        serde_json::from_value(spec).unwrap(),
        serde_json::from_value(plan).unwrap(),
    )
}

/// Seal the documents `numbers` in a directory with the name of the first, and
/// name the artifact as a part.
fn seal(root: &Path, numbers: &[u32], parts: Vec<PartRef>, counts: u64) -> PartRef {
    let store = &LocalFileStore::new(root.join(numbers[0].to_string())).unwrap();
    let words = ["harbour", "ledger", "granite", "orchard"];
    let path = |n: u32| {
        format!(
            "{}/s{n:02}.md",
            if n.is_multiple_of(3) {
                "denied"
            } else {
                "open"
            }
        )
    };
    let documents = numbers.iter().map(|&n| DocumentFacts {
        source_id: format!("s{n:02}"),
        source_path: path(n),
        media_type: "text/markdown".into(),
        content_sha256: "c".repeat(64),
        document_date: None,
    });
    let mut writer = ShardWriter::new(Some(3))
        .with_documents(documents.collect())
        .unwrap();
    for &n in numbers {
        // Several passages have the same words, and so the same score.
        let text = format!("{} tea {}", words[n as usize % 4], words[n as usize % 2]);
        writer
            .add(PreparedChunk {
                chunk_id: format!("c{n:02}"),
                source_id: format!("s{n:02}"),
                source_path: path(n),
                node_id: None,
                ordinal: n,
                text_sha256: Sha256::digest(&text).into(),
                text,
                embedding: Some(vec![1.0, (n % 5) as f32, 0.5]),
                metadata: BTreeMap::from([("source_content_hash".into(), "c".repeat(64))]),
            })
            .unwrap();
    }
    let (spec, mut plan) = inputs();
    if !parts.is_empty() {
        plan.envelope.feature_bits.push(FEATURE_BIT.into());
        writer = writer.with_parts(parts, counts);
    }
    let sealed = writer.seal(&spec, &plan, store).unwrap();
    sealed.publish_manifest(store).unwrap();
    PartRef {
        index_version_id: "iv".into(),
        artifact_id: sealed.artifact_id,
        passages: numbers.len() as u64,
        excluded: vec![],
    }
}

/// A process that holds the artifacts at `places`, and the list of the index.
fn holder(
    dir: &Path,
    stores: &[LocalFileStore],
    artifacts: &[NamedArtifact],
    share: Option<Share>,
) -> Arc<HeldIndexes> {
    let budget = CacheBudget::new(64 << 20, 32 << 20).unwrap();
    let held = HeldIndexes {
        cache: Arc::new(L1Cache::new(dir, budget).unwrap()),
        l0: Arc::new(L0Cache::new(8)),
        reader: ReaderCapabilities::v1(),
        limits: Limits::default(),
        share,
        lists: Arc::default(),
    };
    let key = |a: &NamedArtifact| {
        ArtifactCacheKey::new(DOMAIN, a.index_version_id.clone(), a.artifact_id.clone())
    };
    let places = match &held.share {
        None => vec![(0..artifacts.len()).collect()],
        Some(share) => share.of(artifacts),
    };
    for at in places.into_iter().flatten() {
        let (reader, limits) = (&held.reader, &held.limits);
        let serving = Residency::ServingRequired;
        let key = key(&artifacts[at]);
        held.cache
            .hydrate(&key, &stores[at], reader, limits, serving)
            .unwrap();
    }
    let head = &artifacts[0];
    let list = IndexList::read(&stores[0], &head.artifact_id, &held.reader, &held.limits).unwrap();
    held.lists.insert(key(head), list);
    Arc::new(held)
}

struct InProcess {
    held: Vec<Option<Arc<HeldIndexes>>>,
    asked: AtomicUsize,
}

#[async_trait::async_trait]
impl Groups for InProcess {
    async fn ask(
        &self,
        group: usize,
        query: &IndexQuery,
        step: &Step,
    ) -> Result<PartAnswer, Unanswered> {
        self.asked.fetch_add(1, Relaxed);
        match &self.held[group] {
            Some(held) => held.part(query.clone(), step.clone(), ()).await,
            None => Err(Unanswered::NotHeld("no process answers".into())),
        }
    }
}

fn question(artifacts: &[NamedArtifact], expanded: &str, limit: i64) -> IndexQuery {
    IndexQuery {
        isolation_domain: DOMAIN.into(),
        division: None,
        artifacts: artifacts.to_vec(),
        prepared: Arc::new(PreparedSearchQuery {
            lexical: Some(LexicalQueryPlan {
                original: "harbour".into(),
                expanded: expanded.into(),
                expansion_weight: 0.4,
                lexemes: vec![],
                demotions: vec![ContentDemotionRule {
                    contains: "granite".into(),
                    lexical_multiplier: 0.25,
                    vector_distance_penalty: 0.0,
                    match_mode: "contains".into(),
                }],
                minimum_should_match: 1,
                stop_term_fraction: 1.0,
                policy_version: 1,
            }),
            embedding: Some(vec![1.0, 2.0, 0.5].into()),
            lexical_candidates: limit,
            vector_candidates: limit,
            top_k: 6,
            rrf_k: 60.0,
        }),
        facts: None,
    }
}

#[tokio::test]
async fn groups_answer_as_one_process() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("store");
    let mut first = seal(&root, &[0, 1, 2, 3, 4, 5, 6], vec![], 0);
    first.excluded = vec!["s01".into(), "s02".into()];
    let second = seal(&root, &[7, 8, 9, 10, 11, 12], vec![], 0);
    let third = seal(&root, &[13, 14, 15], vec![], 0);
    let parts = vec![first, second, third];
    let ids = parts.iter().map(|p| p.artifact_id.clone());
    let ids: Vec<_> = ids.collect();
    let head = seal(&root, &[1, 16, 17, 18], parts, 7 - 2 + 6 + 3 + 4);
    let artifacts: Vec<_> = std::iter::once(head.artifact_id)
        .chain(ids)
        .map(artifact)
        .collect();
    let stores = [1, 0, 7, 13].map(|n| LocalFileStore::new(root.join(n.to_string())).unwrap());
    let whole = holder(&dir.path().join("whole"), &stores, &artifacts, None);
    let open = DocumentRestriction {
        path_prefixes: vec!["open/".into()],
        ..Default::default()
    };

    let mut sizes = std::collections::HashSet::new();
    for (round, groups) in [
        &["a", "b"][..],
        &["c", "d"],
        &["a", "b", "c"],
        &["x", "y", "z"],
    ]
    .into_iter()
    .enumerate()
    {
        let division = Division::new("one".into(), names(groups), format!("digest-{round}"));
        let held = groups.iter().map(|group| {
            let share = Share {
                group: group.to_string(),
                divisions: vec![division.clone()],
            };
            let dir = dir.path().join(format!("{round}-{group}"));
            Some(holder(&dir, &stores, &artifacts, Some(share)))
        });
        let mut processes = InProcess {
            held: held.collect(),
            asked: AtomicUsize::new(0),
        };
        let used = division.divide(&artifacts).len();
        sizes.insert(used);
        let known = KnownFigures::new(1 << 20);
        for (words, limit) in [("harbour tea", 4), ("granite harbour tea", 2), ("tea", 30)] {
            for facts in [None, Some(open.clone())] {
                let asked = IndexQuery {
                    facts,
                    ..question(&artifacts, words, limit)
                };
                let expected = whole.search(asked.clone(), ()).await.unwrap();
                assert!(!expected.hits.is_empty());
                let asked = IndexQuery {
                    division: Some(division.digest().into()),
                    ..asked
                };
                let found = search(&processes, &division, &asked, &known).await.unwrap();
                assert_eq!(found.hits, expected.hits);
                assert_eq!(found.hit_parts, expected.hit_parts);
                assert_eq!(found.artifacts, expected.artifacts);
                assert_eq!(found.latency.lexical_work, expected.latency.lexical_work);

                // The figures of these words are known now.
                processes.asked.store(0, Relaxed);
                let again = search(&processes, &division, &asked, &known).await.unwrap();
                assert_eq!(again.hits, expected.hits);
                assert!(processes.asked.load(Relaxed) <= 2 * used);

                let wanted = expected.hit_parts.iter().copied();
                let wanted = wanted.zip(expected.hits.iter().map(|hit| hit.chunk_id.clone()));
                let mut wanted: Vec<_> = wanted.collect();
                // The head excludes this one from the second artifact.
                wanted.push((1, "c02".into()));
                let texts = read(&processes, &division, &asked, &wanted).await.unwrap();
                assert_eq!(texts.len(), expected.hits.len());
                for hit in &expected.hits {
                    assert_eq!(texts[&hit.chunk_id].1.text, hit.text);
                }
            }
        }
        // No memory for figures changes no answer.
        let (asked, nothing) = (question(&artifacts, "tea", 30), KnownFigures::new(0));
        let asked = IndexQuery {
            division: Some(division.digest().into()),
            ..asked
        };
        search(&processes, &division, &asked, &nothing)
            .await
            .unwrap();
        assert_eq!(nothing.bytes(), 0);
        // Another list under the same name.
        let other = IndexQuery {
            division: Some("another".into()),
            ..asked.clone()
        };
        let refused = search(&processes, &division, &other, &known).await;
        assert!(
            matches!(refused, Err(Unanswered::NotHeld(_))),
            "{refused:?}"
        );
        // A group without an answer ends the whole search.
        let lost = division.divide(&artifacts)[0].0;
        processes.held[lost] = None;
        let refused = search(&processes, &division, &asked, &known)
            .await
            .unwrap_err();
        let Unanswered::NotHeld(why) = refused else {
            panic!("{refused:?}");
        };
        assert!(
            why.contains(&format!("search group {}", groups[lost])),
            "{why}"
        );
    }
    // One of the lists puts the index into several groups.
    assert!(sizes.iter().any(|n| *n > 1), "{sizes:?}");
}
