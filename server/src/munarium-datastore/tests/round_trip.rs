// SPDX-License-Identifier: Apache-2.0
//! stage 2's exit gate.
//!
//! "A prepared-chunk fixture can build, close, reopen, verify, and query
//! without Server or PostgreSQL, and a byte-identical rebuild reproduces the
//! same `artifact_id`."
//!
//! Nothing in this file touches a database, a server, a runtime or a network.
//! That is the claim being tested as much as the behaviour is.

use std::collections::BTreeMap;

use munarium_datastore::model::*;
use munarium_datastore::shard::ShardWriter;
use munarium_datastore::store::LocalFileStore;
use munarium_datastore::PreparedChunk;
// Sealing needs the lexical engine (a build without it refuses; see
// `a_build_without_the_lexical_engine_refuses_to_seal`), so the tests that
// seal, reopen and query, and what only they use, need it too.
#[cfg(feature = "lexical-tantivy")]
use munarium_datastore::{
    fusion::FusionWeights,
    shard::{OpenShard, MANIFEST, RECORDS_BODY, VECTOR_DATA},
    store::ArtifactStore,
    vector::Candidate,
    verify::{Limits, ReaderCapabilities},
};
use sha2::{Digest, Sha256};

#[cfg(all(target_os = "linux", feature = "lexical-tantivy"))]
#[path = "support/restricted_filesystem.rs"]
mod restricted_filesystem;

fn chunk(
    id: &str,
    source: &str,
    ordinal: u32,
    text: &str,
    embedding: Option<Vec<f32>>,
) -> PreparedChunk {
    PreparedChunk {
        chunk_id: id.into(),
        source_id: source.into(),
        source_path: format!("corpus/{source}.md"),
        node_id: Some(format!("{ordinal:04}")),
        ordinal,
        text: text.into(),
        text_sha256: Sha256::digest(text.as_bytes()).into(),
        embedding,
        metadata: BTreeMap::new(),
    }
}

fn fixture() -> Vec<PreparedChunk> {
    vec![
        chunk(
            "s1#0",
            "s1",
            0,
            "the continental congress met in philadelphia",
            Some(vec![1.0, 0.0, 0.0]),
        ),
        chunk(
            "s1#1",
            "s1",
            1,
            "washington wrote to congress about supply",
            Some(vec![0.9, 0.1, 0.0]),
        ),
        chunk(
            "s2#0",
            "s2",
            0,
            "colonial newspapers reported the destruction of the tea",
            Some(vec![0.0, 1.0, 0.0]),
        ),
    ]
}

#[cfg(feature = "lexical-tantivy")]
#[test]
fn bounded_seal_preserves_record_and_vector_bytes_and_rejects_substitution() {
    use munarium_datastore::shard::{ARTIFACT_PLAN, BUILD_SPEC, LEXICAL_INDEX, RECORDS_INDEX};

    let legacy_dir = tempfile::tempdir().unwrap();
    let (legacy, legacy_id) = build_into(legacy_dir.path());
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut writer = ShardWriter::bounded(Some(3), store.clone(), 1024 * 1024).unwrap();
    for c in fixture() {
        writer.add(c).unwrap();
    }
    let sealed = writer.seal(&spec(), &plan()).unwrap();
    assert!(!store.exists(MANIFEST).unwrap());
    sealed.publish_manifest(&store).unwrap();
    for path in [
        RECORDS_BODY,
        RECORDS_INDEX,
        VECTOR_DATA,
        BUILD_SPEC,
        ARTIFACT_PLAN,
    ] {
        assert_eq!(
            store.get_component(path, None).unwrap(),
            legacy.get_component(path, None).unwrap()
        );
    }
    // Tantivy chooses fresh segment UUIDs on every seal. Compare the
    // complete manifest hash with the same lexical component in both.
    let legacy_manifest: ArtifactManifest =
        serde_json::from_slice(&legacy.get_component(MANIFEST, None).unwrap()).unwrap();
    let mut manifest = sealed.manifest.clone();
    *manifest
        .components
        .iter_mut()
        .find(|c| c.path == LEXICAL_INDEX)
        .unwrap() = legacy_manifest
        .components
        .into_iter()
        .find(|c| c.path == LEXICAL_INDEX)
        .unwrap();
    assert_eq!(manifest.artifact_id().unwrap(), legacy_id);

    let reader = ReaderCapabilities::v1();
    let limits = Limits::default();
    let shard = OpenShard::open(&store, &sealed.artifact_id, &reader, &limits).unwrap();
    assert_eq!(shard.records().len(), fixture().len());
    assert!(shard.has_lexical());
    let mut substituted = store.get_component(RECORDS_BODY, None).unwrap();
    substituted[0] ^= 1;
    store.put_component(RECORDS_BODY, &substituted).unwrap();
    assert!(matches!(
        OpenShard::open(&store, &sealed.artifact_id, &reader, &limits),
        Err(munarium_datastore::Error::Integrity(_))
    ));
}

/// Both writers put the documents into the artifact, and a filter selects the
/// same passages in both engines. A document list that lacks a passage's
/// document is refused, and an artifact without one says so.
#[cfg(feature = "lexical-tantivy")]
#[test]
fn a_document_filter_needs_nothing_from_outside_the_artifact() {
    use munarium_datastore::documents::{DocumentFacts, DocumentRestriction};
    use munarium_datastore::lexical::{LexicalPlan, PlanTerm};

    let facts = |id: &str, date: &str| DocumentFacts {
        source_id: id.into(),
        source_path: format!("corpus/{id}.md"),
        media_type: "text/markdown".into(),
        content_sha256: "a".repeat(64),
        document_date: Some(date.into()),
    };
    let documents = vec![facts("s2", "2024-02-02"), facts("s1", "2024-01-01")];
    let later = DocumentRestriction {
        date_from: Some("2024-02-01".into()),
        ..Default::default()
    };
    let (memory_dir, bounded_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let memory = LocalFileStore::new(memory_dir.path()).unwrap();
    let bounded = LocalFileStore::new(bounded_dir.path()).unwrap();

    let mut writer = ShardWriter::new(Some(3))
        .with_documents(documents.clone())
        .unwrap();
    for c in fixture() {
        writer.add(c).unwrap();
    }
    let first = writer.seal(&spec(), &plan(), &memory).unwrap();
    first.publish_manifest(&memory).unwrap();
    let mut writer = ShardWriter::bounded(Some(3), bounded.clone(), 1024 * 1024)
        .unwrap()
        .with_documents(documents.clone())
        .unwrap();
    for c in fixture() {
        writer.add(c).unwrap();
    }
    let second = writer.seal(&spec(), &plan()).unwrap();
    second.publish_manifest(&bounded).unwrap();

    for (store, sealed) in [(&memory, first), (&bounded, second)] {
        let shard = OpenShard::open(
            store,
            &sealed.artifact_id,
            &ReaderCapabilities::v1(),
            &Limits::default(),
        )
        .unwrap();
        let rows = std::sync::Arc::new(shard.select(&later).unwrap());
        assert_eq!(rows.iter().collect::<Vec<_>>(), [2]);
        // Without the filter the nearest passage is one of the other document.
        let near = shard
            .vector_candidates_in(&[1.0, 0.0, 0.0], 1, Some(&rows))
            .unwrap();
        assert_eq!(near.candidates[0].chunk_id, "s2#0");
        let terms = ["congress", "newspapers"].map(|t| shard.analyze(t).unwrap());
        let query = LexicalPlan {
            terms: terms.into_iter().flatten().map(PlanTerm::user).collect(),
            ..Default::default()
        };
        let found = shard.lexical_candidates_in(&query, 3, Some(&rows)).unwrap();
        let ids: Vec<_> = found
            .candidates
            .iter()
            .map(|c| c.chunk_id.as_str())
            .collect();
        assert_eq!(ids, ["s2#0"]);
    }

    let mut writer = ShardWriter::new(Some(3))
        .with_documents(documents[..1].to_vec())
        .unwrap();
    let refused = writer.add(fixture().remove(0)).unwrap_err();
    assert!(refused.to_string().contains("the list of documents lacks"));

    let older = tempfile::tempdir().unwrap();
    let (store, id) = build_into(older.path());
    let shard =
        OpenShard::open(&store, &id, &ReaderCapabilities::v1(), &Limits::default()).unwrap();
    assert!(shard.select(&later).is_none());
}

/// Twelve documents of two passages. Changed documents have other words, other
/// vectors and another date, but the same ids. Each has one word of its own.
#[cfg(feature = "lexical-tantivy")]
fn document(
    n: usize,
    changed: bool,
) -> (
    munarium_datastore::documents::DocumentFacts,
    Vec<PreparedChunk>,
) {
    let id = format!("d{n:02}");
    let words = ["harbor", "ledger", "granite", "orchard", "signal"];
    let chunks = (0..2usize).map(|ordinal| {
        let shift = n + ordinal + usize::from(changed) * 2;
        let text = (0..=shift % 4).map(|i| words[(shift * 3 + i * i) % words.len()]);
        let text = format!("{id} {} passage", text.collect::<Vec<_>>().join(" "));
        let angle = shift as f32 * 0.37;
        let vector = vec![angle.cos(), angle.sin(), 0.2];
        let name = format!("{id}#{ordinal}");
        chunk(&name, &id, ordinal as u32, &text, Some(vector))
    });
    let facts = munarium_datastore::documents::DocumentFacts {
        source_id: id.clone(),
        source_path: format!("corpus/{id}.md"),
        media_type: "text/markdown".into(),
        content_sha256: if changed { "b" } else { "a" }.repeat(64),
        document_date: Some(format!("2024-{:02}-01", n + 1)),
    };
    (facts, chunks.collect())
}

/// An index in three parts answers exactly as one artifact with the same
/// documents: the same passages, the same scores and the same filters.
#[cfg(feature = "lexical-tantivy")]
#[test]
fn an_index_in_parts_answers_as_one_artifact() {
    use munarium_datastore::documents::DocumentRestriction;
    use munarium_datastore::lexical::{Demotion, LexicalPlan, PlanTerm};
    use munarium_datastore::parts::{IndexList, OpenParts, PartRef, FEATURE_BIT};
    use std::sync::Arc;

    let dir = tempfile::tempdir().unwrap();
    let open = |name: &str, documents: &[(usize, bool)], parts: Vec<PartRef>, passages: u64| {
        let (facts, chunks): (Vec<_>, Vec<_>) =
            documents.iter().map(|&(n, c)| document(n, c)).unzip();
        let mut writer = ShardWriter::new(Some(3)).with_documents(facts).unwrap();
        for c in chunks.into_iter().flatten() {
            writer.add(c).unwrap();
        }
        let mut plan = plan();
        if !parts.is_empty() {
            plan.envelope.feature_bits.push(FEATURE_BIT.into());
            writer = writer.with_parts(parts, passages);
        }
        let store = LocalFileStore::new(dir.path().join(name)).unwrap();
        let sealed = writer.seal(&spec(), &plan, &store);
        let sealed = sealed.unwrap();
        sealed.publish_manifest(&store).unwrap();
        let (reader, limits) = (ReaderCapabilities::v1(), Limits::default());
        Arc::new(OpenShard::open(&store, &sealed.artifact_id, &reader, &limits).unwrap())
    };
    let part = |shard: &OpenShard, excluded: &[&str]| PartRef {
        index_version_id: "iv".into(),
        artifact_id: shard.artifact_id.clone(),
        passages: shard.records().len() as u64,
        excluded: excluded.iter().map(|id| id.to_string()).collect(),
    };

    // d01 and d06 were replaced, d03 was removed, and d10 and d11 are new.
    // Nothing of the third part counts.
    let first = open("first", &[0, 1, 2, 3, 4].map(|n| (n, false)), vec![], 0);
    let second = open("second", &[5, 6, 7, 8, 9].map(|n| (n, false)), vec![], 0);
    let third = open("third", &[(3, true)], vec![], 0);
    let listed_parts = vec![
        part(&first, &["d01", "d03"]),
        part(&second, &["d06"]),
        part(&third, &["d03"]),
    ];
    let newest = [(1, true), (6, true), (10, false), (11, false)];
    let head = open("head", &newest, listed_parts.clone(), 22);
    let parts = OpenParts::open(
        Arc::clone(&head),
        vec![Arc::clone(&first), Arc::clone(&second), Arc::clone(&third)],
    )
    .unwrap();
    let all: Vec<_> = (0..12)
        .filter(|n| *n != 3)
        .map(|n| (n, n == 1 || n == 6))
        .collect();
    let whole = OpenParts::open(open("whole", &all, vec![], 0), vec![]).unwrap();

    let later = DocumentRestriction {
        date_from: Some("2024-06-01".into()),
        ..Default::default()
    };
    let listed = ["d01", "d03", "d09"].map(String::from).into();
    let terms = ["harbor", "granite", "signal", "d03"]
        .map(PlanTerm::user)
        .to_vec();
    let plain = LexicalPlan {
        terms,
        ..Default::default()
    };
    let demoted = LexicalPlan {
        demotions: vec![Demotion {
            contains: "harbor".into(),
            multiplier: 0.3,
        }],
        ..plain.clone()
    };
    let phrase = LexicalPlan {
        phrases: vec![["harbor", "passage"].map(PlanTerm::user).to_vec()],
        ..plain.clone()
    };
    for filter in [None, Some(false), Some(true)] {
        let rows = |index: &OpenParts| match filter? {
            false => index.select(&later),
            true => Some(index.rows_of(&listed)),
        };
        let (in_parts, in_one) = (rows(&parts), rows(&whole));
        for plan in [&plain, &demoted, &phrase] {
            let found = parts.lexical_candidates_in(plan, 30, in_parts.as_ref(), &|| false);
            let expected = whole.lexical_candidates_in(plan, 30, in_one.as_ref(), &|| false);
            let (found, expected) = (found.unwrap().candidates, expected.unwrap().candidates);
            assert!(!expected.is_empty());
            assert_eq!(found, expected);
        }
        let near = [0.3, 0.9, 0.2];
        let found = parts.vector_candidates_in(&near, 5, in_parts.as_ref(), &|| false);
        let expected = whole.vector_candidates_in(&near, 5, in_one.as_ref(), &|| false);
        let (found, expected) = (found.unwrap().candidates, expected.unwrap().candidates);
        assert!(!expected.is_empty());
        assert_eq!(found, expected);
    }
    let store = LocalFileStore::new(dir.path().join("head")).unwrap();
    let (reader, limits) = (ReaderCapabilities::v1(), Limits::default());
    let list = IndexList::read(&store, &head.artifact_id, &reader, &limits).unwrap();
    assert_eq!(list.passages(), 22);
    places_answer_as_one(
        &parts,
        &list,
        [&head, &first, &second, &third].map(Arc::clone),
        &[None, Some(later)],
        &[&plain, &demoted, &phrase],
    );

    let text = |index: &OpenParts, id| index.record(id).unwrap().map(|r| r.text);
    assert_eq!(text(&parts, "d01#0"), text(&whole, "d01#0"));
    assert_ne!(
        text(&parts, "d01#0"),
        first.record("d01#0").unwrap().map(|r| r.text)
    );
    assert_eq!(text(&parts, "d03#0"), None);

    // A missing part, another part and a document that counts twice.
    let refused = |others: Vec<Arc<OpenShard>>| OpenParts::open(Arc::clone(&head), others);
    let [a, b, c] = [&first, &second, &third].map(Arc::clone);
    assert!(refused(vec![a.clone(), b.clone()]).is_err());
    assert!(refused(vec![b.clone(), a.clone(), c]).is_err());
    let both = vec![part(&first, &[]), listed_parts[1].clone()];
    let twice = open("twice", &newest, both, 22);
    let error = OpenParts::open(twice, vec![a, b]).unwrap_err();
    assert!(error.to_string().contains("counts in two parts"));
    // A part whose words were cut otherwise.
    let store = LocalFileStore::new(dir.path().join("other")).unwrap();
    let (facts, chunks) = document(0, false);
    let mut writer = ShardWriter::new(Some(3))
        .with_documents(vec![facts])
        .unwrap();
    for c in chunks {
        writer.add(c).unwrap();
    }
    let mut other = spec();
    other.lexical_analysis.stemmer = "another".into();
    let sealed = writer.seal(&other, &plan(), &store).unwrap();
    sealed.publish_manifest(&store).unwrap();
    let (reader, limits) = (ReaderCapabilities::v1(), Limits::default());
    let other = OpenShard::open(&store, &sealed.artifact_id, &reader, &limits).unwrap();
    let differs = open("differs", &newest, vec![part(&other, &[])], 10);
    let error = OpenParts::open(differs, vec![Arc::new(other)]).unwrap_err();
    assert!(
        error.to_string().contains("analyzed or embedded"),
        "{error}"
    );
    // A list that lacks a part, and a search of the head alone.
    let short = open("short", &newest, vec![listed_parts[0].clone()], 22);
    let error = OpenParts::open(short, vec![first]).unwrap_err();
    assert!(error.to_string().contains("its parts have 14"), "{error}");
    assert!(head.lexical_candidates(&plain, 5).is_err());
    assert!(head.vector_candidates(&[0.3, 0.9, 0.2], 5).is_err());
}

/// Divide the artifacts of `whole` over three places in every way. The figures
/// and the passages that the places find give the answer of `whole`.
#[cfg(feature = "lexical-tantivy")]
fn places_answer_as_one(
    whole: &munarium_datastore::parts::OpenParts,
    list: &munarium_datastore::parts::IndexList,
    artifacts: [std::sync::Arc<OpenShard>; 4],
    filters: &[Option<munarium_datastore::documents::DocumentRestriction>],
    plans: &[&munarium_datastore::lexical::LexicalPlan],
) {
    use munarium_datastore::fusion::{fuse, FusionWeights};
    use munarium_datastore::parts::{merge_nearest, merge_words, OpenParts};

    let never = || false;
    let near = [0.3, 0.9, 0.2];
    let mut equal_scores = false;
    for divided in 0..81usize {
        let place_of = |at: usize| divided / 3usize.pow(at as u32) % 3;
        let held = |place| {
            let own = (0..4).filter(|at| place_of(*at) == place);
            own.map(|at| (at, std::sync::Arc::clone(&artifacts[at])))
                .collect::<Vec<_>>()
        };
        let places: Vec<OpenParts> = (0..3)
            .map(held)
            .filter(|held| !held.is_empty())
            .map(|held| OpenParts::open_some(list, held).unwrap())
            .collect();
        for (filter, plan) in filters
            .iter()
            .flat_map(|f| plans.iter().map(move |p| (f, p)))
        {
            let rows = |index: &OpenParts| filter.as_ref().and_then(|f| index.select(f));
            let of_all = rows(whole);
            // The smaller one cuts between passages with the same score.
            for limit in [3, 30] {
                let mut figures = places.iter().map(|p| p.statistics(plan).unwrap());
                let mut sum = figures.next().unwrap();
                figures.for_each(|other| sum.add(&other).unwrap());
                assert_eq!(sum.passages, list.passages());
                assert!(sum.cover(plan));
                let words = merge_words(
                    plan,
                    limit,
                    filter.is_some(),
                    places.iter().map(|place| {
                        let rows = rows(place);
                        let found = place.find_words(plan, limit, rows.as_ref(), &sum, &never);
                        found.unwrap()
                    }),
                );
                let expected = whole.lexical_candidates_in(plan, limit, of_all.as_ref(), &never);
                let expected = expected.unwrap();
                assert_eq!(words.candidates, expected.candidates);
                assert_eq!(words.diagnostics, expected.diagnostics);
                let scores = expected.candidates.windows(2);
                equal_scores |= scores.into_iter().any(|two| two[0].score == two[1].score);

                let nearest = places.iter().map(|place| {
                    let rows = rows(place);
                    place.vector_candidates_in(&near, limit, rows.as_ref(), &never)
                });
                let nearest = merge_nearest(limit, nearest.collect::<Result<_, _>>().unwrap());
                let by_vector = whole.vector_candidates_in(&near, limit, of_all.as_ref(), &never);
                let by_vector = by_vector.unwrap();
                assert_eq!(nearest.candidates, by_vector.candidates);
                let weights = FusionWeights::default();
                assert_eq!(
                    fuse(&words.candidates, &nearest.candidates, &weights),
                    fuse(&expected.candidates, &by_vector.candidates, &weights)
                );
            }
        }
        if places.len() > 1 {
            assert!(places
                .iter()
                .all(|p| !p.is_whole()
                    && p.lexical_candidates_in(plans[0], 3, None, &never).is_err()));
        }
    }
    assert!(equal_scores);
}

#[cfg(feature = "lexical-tantivy")]
#[test]
fn bounded_seal_removes_its_scratch_after_duplicate_or_quota_failure() {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut writer = ShardWriter::bounded(Some(3), store.clone(), 1024 * 1024).unwrap();
    writer.add(fixture().remove(0)).unwrap();
    assert!(writer
        .add(fixture().remove(0))
        .unwrap_err()
        .to_string()
        .contains("duplicate"));
    assert!(writer.seal(&spec(), &plan()).is_err());
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let mut writer = ShardWriter::bounded(Some(3), store, 4096).unwrap();
    let text = "a".repeat(8192);
    assert!(matches!(
        writer.add(chunk("c", "s", 0, &text, Some(vec![1.0, 0.0, 0.0]))),
        Err(munarium_datastore::Error::Limit(_))
    ));
    drop(writer);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

fn spec() -> BuildSpec {
    BuildSpec {
        spec_version: 1,
        scope: Scope {
            kind: ScopeKind::Collection,
            id: "col-test".into(),
        },
        sources: vec![
            SourceRef {
                source_id: "s1".into(),
                logical_path: "corpus/s1.md".into(),
                media_type: "text/markdown".into(),
                content_sha256: "a".repeat(64),
                revision: None,
            },
            SourceRef {
                source_id: "s2".into(),
                logical_path: "corpus/s2.md".into(),
                media_type: "text/markdown".into(),
                content_sha256: "b".repeat(64),
                revision: None,
            },
        ],
        snapshot: Snapshot { watermark_seq: 42 },
        shape: ShapeRef {
            shape_ref: "para".into(),
            version: 1,
        },
        chunker: Chunker {
            name: "para".into(),
            version: "para@1".into(),
            params: BTreeMap::from([("max_chars".to_string(), Param::Int(1200))]),
        },
        extractor: Extractor {
            name: "munarium-extract".into(),
            version: "0.5.0".into(),
            config: BTreeMap::new(),
            per_source: vec![
                ExtractionOutcome {
                    source_id: "s1".into(),
                    outcome: ExtractionStatus::Extracted,
                    extracted_text_sha256: Some("c".repeat(64)),
                    method: Some("local".into()),
                },
                ExtractionOutcome {
                    source_id: "s2".into(),
                    outcome: ExtractionStatus::Extracted,
                    extracted_text_sha256: Some("d".repeat(64)),
                    method: Some("local".into()),
                },
            ],
        },
        embedder: Some(Embedder {
            model: "local-hash@1".into(),
            dimensions: 3,
            normalization: Normalization::L2,
            metric: Metric::Cosine,
        }),
        lexical_analysis: LexicalAnalysis {
            contract_version: 1,
            tokenizer: "munarium-pg-compat@1".into(),
            stemmer: "snowball-english".into(),
            stop_terms_ref: StopTerms {
                list_ref: "pg16/english".into(),
                sha256: "e".repeat(64),
            },
            index_options: IndexOptions {
                positions: true,
                case_folding: Some("lowercase".into()),
                accent_folding: Some("none".into()),
            },
        },
        reconstructed: false,
    }
}

fn plan() -> ArtifactBuildPlan {
    ArtifactBuildPlan {
        plan_version: 1,
        envelope: Envelope {
            format_version: 1,
            feature_bits: vec!["records.v1".into()],
        },
        lexical: LexicalEngine {
            engine_id: "tantivy".into(),
            engine_revision: "0.22.0".into(),
            positions: true,
            segments: Some(1),
            compression: None,
        },
        vector: Some(VectorEngine {
            engine_id: "munarium-flat".into(),
            engine_revision: "0.1.0".into(),
            kind: VectorKind::Exact,
            quantization: None,
            graph: None,
            rescore_depth: None,
        }),
        records: RecordsFormat {
            format: "munarium-records@1".into(),
            compression: None,
        },
        range_map: None,
        shaper: Shaper {
            policy_version: 1,
            decisions: vec![ShaperDecision {
                setting: "vector.kind".into(),
                chosen: Param::Text("exact".into()),
                because: "below the approximate threshold".into(),
                threshold: Some(Param::Int(100_000)),
                observed: Some(Param::Int(3)),
            }],
        },
    }
}

#[cfg(feature = "lexical-tantivy")]
fn build_into(dir: &std::path::Path) -> (LocalFileStore, String) {
    let store = LocalFileStore::new(dir).unwrap();
    let mut w = ShardWriter::new(Some(3));
    for c in fixture() {
        w.add(c).unwrap();
    }
    let sealed = w.seal(&spec(), &plan(), &store).unwrap();
    sealed.publish_manifest(&store).unwrap();
    (store, sealed.artifact_id)
}

#[cfg(feature = "lexical-tantivy")]
/// The gate itself.
#[test]
fn build_seal_reopen_verify_and_query_with_no_server() {
    let dir = tempfile::tempdir().unwrap();
    let (store, artifact_id) = build_into(dir.path());

    let shard = OpenShard::open(
        &store,
        &artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .expect("a freshly sealed artifact must reopen");

    assert_eq!(shard.manifest.counts.chunks, 3);
    assert_eq!(shard.manifest.counts.documents, 2, "two distinct sources");
    assert_eq!(shard.manifest.counts.dimensions, Some(3));

    // Records answer a citation without any source metadata.
    let r = shard.record("s1#1").unwrap().expect("record present");
    assert_eq!(r.source_path, "corpus/s1.md");
    assert!(r.text.contains("washington"));

    // The vector leg answers, nearest first.
    let near = shard.vector_candidates(&[1.0, 0.0, 0.0], 3).unwrap();
    assert_eq!(near[0].chunk_id, "s1#0");

    // Hybrid fusion over both legs.
    let lexical = vec![
        Candidate {
            chunk_id: "s2#0".into(),
            score: 9.0,
        },
        Candidate {
            chunk_id: "s1#0".into(),
            score: 4.0,
        },
    ];
    let hits = shard
        .hybrid_search(
            &lexical,
            Some(&[1.0, 0.0, 0.0]),
            &FusionWeights::default(),
            3,
        )
        .unwrap();
    assert_eq!(hits.len(), 3);
    assert_eq!(hits[0].chunk_id, "s1#0", "in both legs, so it wins");
    assert!(hits[0].lexical_rank.is_some() && hits[0].vector_rank.is_some());
}

#[cfg(feature = "lexical-tantivy")]
/// Metadata is a string map; reserved-looking keys and exact decimal strings
/// must survive the actual artifact format, not a Value-only simulation.
#[test]
fn json_feature_artifact_write() {
    let temporary = tempfile::tempdir().unwrap();
    let root = std::env::var_os("MUNARIUM_JSON_ARTIFACT_WRITE")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| temporary.path().to_path_buf());
    let store = LocalFileStore::new(&root).unwrap();
    let mut writer = ShardWriter::new(Some(3));
    for mut c in fixture() {
        c.metadata
            .insert("$serde_json::private::Number".into(), "123".into());
        c.metadata
            .insert("decimal".into(), "12345678901234567890.123456789".into());
        c.metadata.insert(
            "nested-json-text".into(),
            r#"{"$serde_json::private::Number":"text"}"#.into(),
        );
        writer.add(c).unwrap();
    }
    let mut specification = spec();
    specification.chunker.params.insert(
        "$serde_json::private::Number".into(),
        Param::Text("ordinary text".into()),
    );
    let sealed = writer.seal(&specification, &plan(), &store).unwrap();
    sealed.publish_manifest(&store).unwrap();
    std::fs::write(root.join("qualification-id.txt"), &sealed.artifact_id).unwrap();
    drop(store);
    assert_json_artifact(&root);
}

#[cfg(feature = "lexical-tantivy")]
fn assert_json_artifact(root: &std::path::Path) {
    let id = std::fs::read_to_string(root.join("qualification-id.txt")).unwrap();
    let store = LocalFileStore::new(root).unwrap();
    let shard =
        OpenShard::open(&store, &id, &ReaderCapabilities::v1(), &Limits::default()).unwrap();
    let record = shard.record("s1#1").unwrap().unwrap();
    assert_eq!(record.source_id, "s1");
    assert_eq!(record.source_path, "corpus/s1.md");
    assert!(record.text.contains("washington"));
    assert_eq!(record.metadata["$serde_json::private::Number"], "123");
    assert_eq!(record.metadata["decimal"], "12345678901234567890.123456789");
    assert_eq!(
        record.metadata["nested-json-text"],
        r#"{"$serde_json::private::Number":"text"}"#
    );
    assert_eq!(
        shard.vector_candidates(&[1.0, 0.0, 0.0], 3).unwrap()[0].chunk_id,
        "s1#0"
    );
}

#[cfg(feature = "lexical-tantivy")]
#[test]
#[ignore = "requires artifact from another feature configuration; tools/test-json-features.ps1"]
fn json_feature_artifact_read_other_configuration() {
    let root = std::env::var_os("MUNARIUM_JSON_ARTIFACT_READ")
        .expect("required artifact from the other feature configuration");
    assert_json_artifact(std::path::Path::new(&root));
}

#[test]
fn json_feature_typed_parameters_reject_unsupported_values() {
    for raw in ["0.5", "18446744073709551615", "[]", "{}"] {
        assert!(serde_json::from_str::<Param>(raw).is_err(), "{raw}");
    }
    for raw in [
        "-9223372036854775808",
        "9223372036854775807",
        "null",
        "true",
        r#""0.123456789012345678901""#,
    ] {
        let value: Param = serde_json::from_str(raw).unwrap();
        assert_eq!(
            munarium_datastore::canonical::canonical_bytes(&value).unwrap(),
            raw.as_bytes()
        );
    }
    for value in [serde_json::json!(0.5), serde_json::json!(u64::MAX)] {
        assert!(munarium_datastore::canonical::canonical_bytes(&value).is_err());
    }
}

#[cfg(feature = "lexical-tantivy")]
/// What converges, and what does not.
///
/// The content-pure manifest means two builds of the same inputs produce the
/// same `artifact_id` **when every component is byte-deterministic**. Tantivy is
/// not: it names each segment with a fresh UUID, so an artifact carrying a
/// lexical index does NOT converge.
///
/// Both halves are asserted because getting either wrong is expensive. The
/// LOGICAL id must converge -- it is what a session pin, an audit and the
/// provenance envelope depend on, and it derives from the BuildSpec alone. The
/// artifact id must be ALLOWED not to, which is precisely why section 7.1 step
/// 7's catalog rule (adopt the existing row on primary-key conflict) is the
/// mechanism that stops a rebuild duplicating an artifact rather than a nicety
/// for a rare race.
///
/// Section 5.1 anticipated this: "builds whose upstream engines emit different
/// bytes produce different IDs even under the same plan". If a future engine set
/// IS deterministic the second assertion starts failing -- check the engines
/// before "fixing" it.
#[test]
fn the_logical_id_converges_even_though_the_artifact_id_need_not() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    let (_, id_a) = build_into(a.path());
    let (_, id_b) = build_into(b.path());

    assert_eq!(
        spec().index_version_id().unwrap(),
        spec().index_version_id().unwrap(),
        "the logical id is a function of the BuildSpec and must always converge"
    );
    assert_ne!(
        id_a, id_b,
        "Tantivy segment UUIDs make the artifact id differ; if this ever passes the engine          set became deterministic and decisions.md needs updating"
    );

    // Both artifacts open and answer identically: the non-determinism is in file
    // names and layout, never in what the index knows.
    for (dir, id) in [(a.path(), &id_a), (b.path(), &id_b)] {
        let store = LocalFileStore::new(dir).unwrap();
        let shard =
            OpenShard::open(&store, id, &ReaderCapabilities::v1(), &Limits::default()).unwrap();
        assert_eq!(shard.records().len(), 3);
        assert_eq!(shard.manifest.counts.documents, 2);
    }
}

#[cfg(feature = "lexical-tantivy")]
/// The sidecars, which ARE deterministic, converge byte-for-byte. That is what
/// makes the logical id reproducible rather than merely equal by luck.
#[test]
fn the_canonical_sidecars_are_byte_identical_across_builds() {
    let a = tempfile::tempdir().unwrap();
    let b = tempfile::tempdir().unwrap();
    build_into(a.path());
    build_into(b.path());
    for name in ["build-spec.canonical.json", "artifact-plan.canonical.json"] {
        assert_eq!(
            std::fs::read(a.path().join(name)).unwrap(),
            std::fs::read(b.path().join(name)).unwrap(),
            "{name} must be a pure function of its inputs"
        );
    }
}

#[cfg(feature = "lexical-tantivy")]
/// A substituted manifest is caught by its hash BEFORE its contents are used
/// to decide what to read. This is the ordering property of `open`.
#[test]
fn a_tampered_manifest_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (store, artifact_id) = build_into(dir.path());

    // Same-length substitution inside the manifest, so nothing but the content
    // changes -- the point is that the HASH catches it, not a length check.
    let mut bytes = store.get_component(MANIFEST, None).unwrap();
    let needle = b"munarium-records";
    let pos = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("the records engine is named in the manifest");
    bytes[pos + needle.len() - 1] = b'X';
    store.put_component(MANIFEST, &bytes).unwrap();

    let err = OpenShard::open(
        &store,
        &artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("integrity"), "{err}");
}

#[cfg(feature = "lexical-tantivy")]
/// A corrupt component is caught by its own checksum, even though the manifest
/// is intact — the two checks are independent for a reason.
#[test]
fn a_corrupt_component_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let (store, artifact_id) = build_into(dir.path());

    let mut body = store.get_component(RECORDS_BODY, None).unwrap();
    body[0] ^= 0xff;
    store.put_component(RECORDS_BODY, &body).unwrap();

    let err = OpenShard::open(
        &store,
        &artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("integrity"), "{err}");
}

#[cfg(feature = "lexical-tantivy")]
/// A REQUIRED component that is gone is fatal; an OPTIONAL one that is gone is
/// not. Both decided from the manifest, not from what is on disk.
#[test]
fn a_missing_required_component_is_fatal_and_an_optional_one_is_not() {
    let dir = tempfile::tempdir().unwrap();
    let (store, artifact_id) = build_into(dir.path());

    // The vector data is optional: without it the artifact still serves
    // lexically, and the vector leg simply contributes nothing.
    std::fs::remove_file(dir.path().join(VECTOR_DATA)).unwrap();
    let shard = OpenShard::open(
        &store,
        &artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .expect("an artifact without its optional vector component still opens");
    assert!(shard
        .vector_candidates(&[1.0, 0.0, 0.0], 3)
        .unwrap()
        .is_empty());

    // The records body is required.
    std::fs::remove_file(dir.path().join(RECORDS_BODY)).unwrap();
    let err = OpenShard::open(
        &store,
        &artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("required component"), "{err}");
}

#[cfg(feature = "lexical-tantivy")]
/// An artifact that declares a newer envelope than this reader supports is
/// refused BEFORE anything is opened, rather than being opened and misread.
#[test]
fn an_unsupported_envelope_is_refused_before_opening_anything() {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut w = ShardWriter::new(Some(3));
    for c in fixture() {
        w.add(c).unwrap();
    }
    let mut future = plan();
    future.envelope.format_version = 99;
    let sealed = w.seal(&spec(), &future, &store).unwrap();
    sealed.publish_manifest(&store).unwrap();

    let err = OpenShard::open(
        &store,
        &sealed.artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .unwrap_err();
    assert!(err.to_string().contains("unsupported"), "{err}");
}

/// The writer refuses inputs that would make an artifact quietly wrong.
#[test]
fn the_writer_refuses_ambiguous_or_partial_input() {
    let mut w = ShardWriter::new(Some(3));
    w.add(chunk("dup", "s1", 0, "one", Some(vec![1.0, 0.0, 0.0])))
        .unwrap();
    let err = w
        .add(chunk("dup", "s1", 1, "two", Some(vec![0.0, 1.0, 0.0])))
        .unwrap_err();
    assert!(err.to_string().contains("duplicate chunk id"), "{err}");

    // A shard declaring vectors must get one for every chunk: a partial vector
    // leg ranks some chunks and silently excludes others.
    let mut w = ShardWriter::new(Some(3));
    let err = w.add(chunk("a", "s1", 0, "no vector", None)).unwrap_err();
    assert!(err.to_string().contains("no embedding"), "{err}");

    // And the converse.
    let mut w = ShardWriter::new(None);
    let err = w
        .add(chunk("a", "s1", 0, "has one", Some(vec![1.0])))
        .unwrap_err();
    assert!(err.to_string().contains("declares none"), "{err}");

    // An empty artifact answers every query with nothing and looks exactly
    // like a broken one, so it cannot be sealed.
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let err = ShardWriter::new(None)
        .seal(&spec(), &plan(), &store)
        .unwrap_err();
    assert!(err.to_string().contains("no chunks"), "{err}");
}

#[cfg(feature = "lexical-tantivy")]
/// A lexical-only corpus is a first-class shape, not a degraded one.
#[test]
fn a_lexical_only_artifact_builds_and_opens() {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut w = ShardWriter::new(None);
    for c in fixture() {
        w.add(PreparedChunk {
            embedding: None,
            ..c
        })
        .unwrap();
    }
    let mut lexical_spec = spec();
    lexical_spec.embedder = None;
    let mut lexical_plan = plan();
    lexical_plan.vector = None;

    let sealed = w.seal(&lexical_spec, &lexical_plan, &store).unwrap();
    sealed.publish_manifest(&store).unwrap();
    let shard = OpenShard::open(
        &store,
        &sealed.artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(shard.manifest.counts.vectors, None);
    assert_eq!(shard.manifest.counts.dimensions, None);
    assert!(shard
        .vector_candidates(&[1.0, 0.0, 0.0], 3)
        .unwrap()
        .is_empty());
    assert_eq!(shard.records().len(), 3);
}

#[cfg(feature = "lexical-tantivy")]
/// The manifest carries no attempt-specific metadata, which is what makes the
/// convergence above possible. Asserted on the SERIALIZED bytes, because that
/// is what gets hashed.
#[test]
fn the_sealed_manifest_carries_no_build_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let (store, _) = build_into(dir.path());
    let bytes = store.get_component(MANIFEST, None).unwrap();
    let text = String::from_utf8(bytes).unwrap();
    for forbidden in [
        "built_at",
        "builder",
        "attempt_id",
        "hostname",
        "node_id",
        "tenant_id",
        "index_version_id",
    ] {
        assert!(
            !text.contains(forbidden),
            "manifest must not carry {forbidden:?}: it is either non-content metadata or \
             authority, and both break content purity"
        );
    }
}

// ---------------------------------------------------------------------------
// stage 8: the approximate vector engine
// ---------------------------------------------------------------------------

/// A plan naming the diskann engine: same corpus, different physical engine.
#[cfg(feature = "lexical-tantivy")]
fn diskann_plan() -> ArtifactBuildPlan {
    #[cfg(feature = "vector-diskann")]
    let graph = Some(munarium_datastore::vector_diskann::GraphParams::default().to_plan_map());
    #[cfg(not(feature = "vector-diskann"))]
    let graph = Some(BTreeMap::from([
        ("max_degree".to_string(), Param::Int(32)),
        ("l_build".to_string(), Param::Int(100)),
        ("alpha".to_string(), Param::Text("1.2".into())),
        ("l_search".to_string(), Param::Int(100)),
    ]));
    let mut p = plan();
    p.envelope.feature_bits.push("vector.diskann.v1".into());
    p.vector = Some(VectorEngine {
        engine_id: "diskann".into(),
        engine_revision: "0.56.0".into(),
        kind: VectorKind::Approximate,
        quantization: None,
        graph,
        rescore_depth: None,
    });
    p.shaper.decisions = vec![ShaperDecision {
        setting: "vector.kind".into(),
        chosen: Param::Text("approximate".into()),
        because: "at or above the approximate threshold".into(),
        threshold: Some(Param::Int(2)),
        observed: Some(Param::Int(3)),
    }];
    p
}

/// Text and full vectors stay in the files, and every answer is the one that
/// the same artifact gives from memory. The approximate engine may visit other
/// passages. What it returns has the exact distance.
#[cfg(feature = "lexical-tantivy")]
#[test]
fn an_artifact_in_mapped_files_answers_as_one_in_memory() {
    use munarium_datastore::lexical::{Demotion, LexicalPlan, PlanTerm};
    use std::collections::HashMap;

    const COUNT: usize = 1_200;
    let vector = |n: usize| {
        let (a, b) = (n as f32 * 2.399, (n % 97) as f32 / 97.0);
        vec![a.cos() * (1.0 + b), a.sin(), b - 0.5]
    };
    let plans = [
        plan(),
        #[cfg(feature = "vector-diskann")]
        diskann_plan(),
    ];
    for plan in plans {
        let exact = plan.vector.as_ref().unwrap().kind == VectorKind::Exact;
        let dir = tempfile::tempdir().unwrap();
        let store = LocalFileStore::new(dir.path().join("a")).unwrap();
        let mut writer = ShardWriter::new(Some(3));
        for n in 0..COUNT {
            let source = format!("d{:03}", n / 4);
            let place = ["harbor", "granite", "signal"][n % 3];
            let text = format!("passage {n} names the {place} of {}", n % 41);
            let id = format!("{source}#{}", n % 4);
            writer
                .add(chunk(&id, &source, (n % 4) as u32, &text, Some(vector(n))))
                .unwrap();
        }
        let sealed = writer.seal(&spec(), &plan, &store).unwrap();
        sealed.publish_manifest(&store).unwrap();
        let open = |store: &LocalFileStore| {
            let (reader, limits) = (ReaderCapabilities::v1(), Limits::default());
            OpenShard::open(store, &sealed.artifact_id, &reader, &limits).unwrap()
        };
        let held = open(&store);
        let mapped = open(&LocalFileStore::mapped(store.root()).unwrap());
        if cfg!(unix) {
            // The cache may remove the files of an artifact that is open.
            std::fs::remove_dir_all(store.root()).unwrap();
            assert!(mapped.resident_bytes() < held.resident_bytes() * 2 / 3);
        }

        let few = held.rows_of(&["d010", "d150", "d299"].map(String::from).into());
        let (mut same, mut all) = (0, 0);
        for n in (0..COUNT).step_by(61) {
            let mut query = vector(n);
            query[2] += 0.05;
            let of = |shard: &OpenShard, rows| {
                let batch = shard.vector_candidates_in(&query, 10, rows);
                batch.unwrap().candidates
            };
            assert_eq!(of(&mapped, Some(&few)), of(&held, Some(&few)));
            let (found, expected) = (of(&mapped, None), of(&held, None));
            assert_eq!(found.len(), 10);
            if exact {
                assert_eq!(found, expected);
            }
            let expected: HashMap<_, _> = expected
                .into_iter()
                .map(|c| (c.chunk_id, c.score))
                .collect();
            for c in found {
                all += 1;
                same += usize::from(expected.get(&c.chunk_id) == Some(&c.score));
            }
        }
        assert!(same * 100 >= all * 95, "{same} of {all}");

        let plan = LexicalPlan {
            terms: ["harbor", "17"].map(PlanTerm::user).to_vec(),
            demotions: vec![Demotion {
                contains: "of 17".into(),
                multiplier: 0.2,
            }],
            ..Default::default()
        };
        let words = |shard: &OpenShard| shard.lexical_candidates(&plan, 20).unwrap();
        assert_eq!(words(&mapped), words(&held));
        assert_eq!(
            mapped.record("d150#2").unwrap(),
            held.record("d150#2").unwrap()
        );
        assert!(mapped.record("d300#0").unwrap().is_none());
        let read = mapped.records().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(read.len(), COUNT);
    }
}

#[cfg(feature = "lexical-tantivy")]
#[cfg(feature = "vector-diskann")]
#[test]
fn a_diskann_artifact_seals_opens_and_answers_like_the_exact_one() {
    use munarium_datastore::shard::VECTOR_DISKANN_DATA;

    let flat_dir = tempfile::tempdir().unwrap();
    let (flat_store, flat_id) = build_into(flat_dir.path());
    let flat = OpenShard::open(
        &flat_store,
        &flat_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut w = ShardWriter::new(Some(3));
    for c in fixture() {
        w.add(c).unwrap();
    }
    let sealed = w.seal(&spec(), &diskann_plan(), &store).unwrap();
    sealed.publish_manifest(&store).unwrap();

    // Same spec, different engine: both artifacts hang off ONE logical id
    // (both seals were handed the same `spec()`, and the engine is outside
    // it), while the PHYSICAL ids differ.
    assert_ne!(sealed.artifact_id, flat_id);

    let shard = OpenShard::open(
        &store,
        &sealed.artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .expect("a freshly sealed approximate artifact must reopen");

    // The manifest names the diskann component and requires the feature bit;
    // the flat component is absent.
    assert!(shard
        .manifest
        .components
        .iter()
        .any(|c| c.path == VECTOR_DISKANN_DATA));
    assert!(!shard
        .manifest
        .components
        .iter()
        .any(|c| c.path == VECTOR_DATA));
    assert!(shard
        .manifest
        .reader
        .required_features
        .contains(&"vector.diskann.v1".to_string()));

    // With l_search wider than the corpus the beam covers the whole graph, so
    // the approximate leg answers EXACTLY what the oracle answers — same
    // chunks, same scores, same order.
    let query = [0.95f32, 0.05, 0.0];
    let approx: Vec<Candidate> = shard.vector_candidates(&query, 3).unwrap();
    let exact: Vec<Candidate> = flat.vector_candidates(&query, 3).unwrap();
    assert_eq!(approx, exact);
}

#[cfg(feature = "lexical-tantivy")]
#[cfg(feature = "vector-diskann")]
#[test]
fn a_reader_without_the_feature_bit_refuses_the_approximate_artifact() {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut w = ShardWriter::new(Some(3));
    for c in fixture() {
        w.add(c).unwrap();
    }
    let sealed = w.seal(&spec(), &diskann_plan(), &store).unwrap();
    sealed.publish_manifest(&store).unwrap();

    // Yesterday's reader: no vector.diskann.v1 in its capability set. The
    // refusal happens at verification — BEFORE any component is fetched or
    // opened — which is what lets a binding change be gated fleet-wide.
    let stale = ReaderCapabilities {
        format_min: 1,
        format_max: 1,
        features: ["records.v1"].into_iter().map(String::from).collect(),
    };
    match OpenShard::open(&store, &sealed.artifact_id, &stale, &Limits::default()) {
        Err(munarium_datastore::Error::Unsupported(msg)) => {
            assert!(msg.contains("vector.diskann.v1"), "{msg}");
        }
        other => panic!("expected an Unsupported refusal, got {other:?}"),
    }
}

#[cfg(feature = "lexical-tantivy")]
#[cfg(not(feature = "vector-diskann"))]
#[test]
fn a_diskann_plan_refuses_to_seal_without_the_engine() {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut w = ShardWriter::new(Some(3));
    for c in fixture() {
        w.add(c).unwrap();
    }
    match w.seal(&spec(), &diskann_plan(), &store) {
        Err(munarium_datastore::Error::Unsupported(msg)) => {
            assert!(msg.contains("diskann"), "{msg}");
        }
        other => panic!("expected an Unsupported refusal, got {other:?}"),
    }
}

#[cfg(feature = "lexical-tantivy")]
#[test]
fn an_unknown_vector_engine_is_refused_at_seal() {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut w = ShardWriter::new(Some(3));
    for c in fixture() {
        w.add(c).unwrap();
    }
    let mut bogus = plan();
    bogus.vector.as_mut().unwrap().engine_id = "faiss".into();
    match w.seal(&spec(), &bogus, &store) {
        Err(munarium_datastore::Error::Invalid(msg)) => {
            assert!(msg.contains("faiss"), "{msg}");
        }
        other => panic!("expected an Invalid refusal, got {other:?}"),
    }
}

#[cfg(feature = "lexical-tantivy")]
#[test]
fn demotion_reports_bounded_pool_and_keeps_the_late_candidate() {
    use munarium_datastore::lexical::{Demotion, LexicalPlan, PlanTerm};
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut writer = ShardWriter::new(Some(3));
    for i in 0..20 {
        writer
            .add(chunk(
                &format!("c{i:02}"),
                "s1",
                i,
                if i == 19 {
                    "vacation handbook guidance employees managers scheduling annual leave requests"
                } else {
                    "vacation catalog"
                },
                Some(vec![1.0, 0.0, 0.0]),
            ))
            .unwrap();
    }
    let sealed = writer.seal(&spec(), &plan(), &store).unwrap();
    sealed.publish_manifest(&store).unwrap();
    let shard = OpenShard::open(
        &store,
        &sealed.artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .unwrap();
    let query = LexicalPlan {
        terms: shard
            .analyze("vacation")
            .unwrap()
            .into_iter()
            .map(PlanTerm::user)
            .collect(),
        minimum_should_match: 1,
        demotions: vec![Demotion {
            contains: "catalog".into(),
            multiplier: 0.01,
        }],
        ..Default::default()
    };
    // The longer handbook has a strictly lower raw BM25 score than every
    // catalog row. This puts it outside a ten-row pool regardless of how
    // Tantivy chooses between equal-score catalog rows at the cutoff.
    let raw_query = LexicalPlan {
        demotions: Vec::new(),
        ..query.clone()
    };
    let raw = shard.lexical_candidates(&raw_query, 20).unwrap();
    assert_eq!(raw.len(), 20);
    assert_eq!(raw[19].chunk_id, "c19");
    assert!(raw[..19].iter().all(|c| c.score > raw[19].score));
    // At k=5 the 4x pool reaches c19, which rises above every catalog row.
    // The entire pool is present, so ties then break on chunk id.
    let batch = shard.lexical_candidates_diagnosed(&query, 5).unwrap();
    assert_eq!(
        batch
            .candidates
            .iter()
            .map(|c| c.chunk_id.as_str())
            .collect::<Vec<_>>(),
        vec!["c19", "c00", "c01", "c02", "c03"]
    );
    assert_eq!(batch.diagnostics.candidate_limit, 20);
    assert_eq!(batch.diagnostics.fetched, 20);
    assert_eq!(batch.diagnostics.accepted, 5);
    assert_eq!(batch.diagnostics.rejected, 15);
    assert_eq!(batch.diagnostics.rejection_reason, Some("rank_cutoff"));
    assert_eq!(batch.diagnostics.visited, None);
    assert_eq!(batch.diagnostics.work_limit, None);
    assert_eq!(batch.diagnostics.exhausted, None);
    assert_eq!(batch.diagnostics.refill_count, 0);
    // Characterize the boundary honestly: k=1 overfetches only ten rows;
    // the late candidate is outside that pool. No unbounded refill is added.
    let narrow = shard.lexical_candidates_diagnosed(&query, 1).unwrap();
    assert_eq!(narrow.diagnostics.candidate_limit, 10);
    assert_eq!(narrow.diagnostics.fetched, 10);
    assert_eq!(narrow.diagnostics.accepted, 1);
    assert_eq!(narrow.diagnostics.rejected, 9);
    assert_eq!(narrow.candidates.len(), 1);
    assert_ne!(narrow.candidates[0].chunk_id, "c19");
    assert!(narrow.candidates[0].score < batch.candidates[0].score);
    let zero = shard.lexical_candidates_diagnosed(&query, 0).unwrap();
    assert!(zero.candidates.is_empty());
    assert_eq!(zero.diagnostics.fetched, 10);
}

#[cfg(feature = "lexical-tantivy")]
#[test]
fn concurrent_generation_build_does_not_change_an_open_pin() {
    let old_dir = tempfile::tempdir().unwrap();
    let (old_store, old_id) = build_into(old_dir.path());
    let old = std::sync::Arc::new(
        OpenShard::open(
            &old_store,
            &old_id,
            &ReaderCapabilities::v1(),
            &Limits::default(),
        )
        .unwrap(),
    );
    let reader = old.clone();
    let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
    let reader_barrier = barrier.clone();
    let thread = std::thread::spawn(move || {
        reader_barrier.wait();
        for _ in 0..32 {
            let batch = reader
                .vector_candidates_diagnosed(&[1.0, 0.0, 0.0], 1)
                .unwrap();
            assert_eq!(batch.candidates[0].chunk_id, "s1#0");
            assert_eq!(batch.diagnostics.visited, Some(3));
        }
    });
    barrier.wait();
    let new_dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(new_dir.path()).unwrap();
    let mut writer = ShardWriter::new(Some(3));
    // The replacement snapshot omits s1#0. An old pin still reads it.
    for c in fixture().into_iter().skip(1) {
        writer.add(c).unwrap();
    }
    let mut new_spec = spec();
    new_spec.snapshot.watermark_seq += 1;
    let sealed = writer.seal(&new_spec, &plan(), &store).unwrap();
    sealed.publish_manifest(&store).unwrap();
    let new = OpenShard::open(
        &store,
        &sealed.artifact_id,
        &ReaderCapabilities::v1(),
        &Limits::default(),
    )
    .unwrap();
    assert_ne!(old.artifact_id, new.artifact_id);
    assert!(new.record("s1#0").unwrap().is_none());
    assert!(old.record("s1#0").unwrap().is_some());
    thread.join().unwrap();
}

#[cfg(feature = "vector-diskann")]
#[test]
fn diskann_build_rejects_invalid_dimensions_before_allocating() {
    use munarium_datastore::vector::VectorIndex;
    use munarium_datastore::vector_diskann::{DiskAnnVectorIndex, GraphParams};

    let entries = vec![("one".into(), vec![1.0]), ("two".into(), vec![2.0])];
    // One row used to panic on capacity overflow; two also overflowed the
    // count * dims multiplication. Neither requires a large input allocation.
    for count in [1, 2] {
        for dims in [usize::MAX, usize::MAX / 2, 2, 0] {
            let result = DiskAnnVectorIndex::build(dims, &entries[..count], GraphParams::default());
            assert!(matches!(result, Err(munarium_datastore::Error::Invalid(_))));
        }
    }
    let index = DiskAnnVectorIndex::build(1, &entries, GraphParams::default()).unwrap();
    assert_eq!(index.len(), 2);
}

/// A build without the lexical engine cannot seal: every plan names a lexical
/// engine, and the seal refuses rather than publish an artifact that claims an
/// engine it does not carry (shard.rs `lexical_component`). Such a build is a
/// model, verification, flat-vector and fusion configuration; see
/// docs/embedded-support.md.
#[cfg(not(feature = "lexical-tantivy"))]
#[test]
fn a_build_without_the_lexical_engine_refuses_to_seal() {
    let dir = tempfile::tempdir().unwrap();
    let store = LocalFileStore::new(dir.path()).unwrap();
    let mut w = ShardWriter::new(Some(3));
    for c in fixture() {
        w.add(c).unwrap();
    }
    let err = w
        .seal(&spec(), &plan(), &store)
        .expect_err("sealing must refuse without the lexical engine");
    assert!(
        matches!(&err, munarium_datastore::Error::Unsupported(m) if m.contains("no lexical engine")),
        "{err}"
    );
}
