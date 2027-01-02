// SPDX-License-Identifier: Apache-2.0
//! Both sides over a real connection, with a sealed index on disk.
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use munarium_core::retrieval::{ContentDemotionRule, LexicalQueryPlan, PreparedSearchQuery};
use munarium_core::KernelError;
use munarium_datastore::documents::{DocumentFacts, DocumentRestriction};
use munarium_datastore::hydrate::{CacheBudget, L1Cache, Residency};
use munarium_datastore::model::{Embedder, Metric, Normalization, VectorEngine, VectorKind};
use munarium_datastore::parts::{PartRef, FEATURE_BIT};
use munarium_datastore::shard::ShardWriter;
use munarium_datastore::store::{ArtifactStore, ByteRange, LocalFileStore};
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_datastore::{ArtifactCacheKey, PreparedChunk};
use munarium_retrieval::damage::{DamageGuard, DamageMode};
use munarium_retrieval::executor::{open_places, ArtifactSource, L0Cache};
use munarium_retrieval::groups::Step;
use munarium_retrieval::holders::{
    HeldIndexes, IndexHolders, IndexQuery, NamedArtifact, Unanswered,
};
use munarium_retrieval::mirror::{ArtifactStoreFactory, LocalStoreFactory};
use munarium_store_pg::search_servers::SearchServer as LiveRow;
use sha2::Digest as _;

use super::startup::first_answers;
use super::*;
use crate::artifact_damage_tests::{plan, prepared, spec, Fleet};
use crate::datastore_serving::{DatastoreParts, DatastoreReadiness};
use crate::state::AppState;
use crate::test_support::certs::{Leaf, LeafFault, RunPki};

const VERSION: &str = "idx2-search-servers";

async fn state() -> Arc<AppState> {
    crate::providers_api::usage_tests::test_state_with_auth(None, crate::config::AuthMode::Disabled)
        .await
}

fn files(dir: &Path, name: &str, pki: &RunPki, leaf: Leaf) -> Files {
    let write = |end: &str, text: &str| {
        let path = dir.join(format!("{name}.{end}"));
        std::fs::write(&path, text).unwrap();
        path.display().to_string()
    };
    Files {
        ca: write("ca", pki.ca_pem()),
        cert: write("cert", &leaf.cert_pem),
        key: write("key", &leaf.key_pem),
    }
}

/// A search Server on a free port, and its origin.
async fn start(
    state: &Arc<AppState>,
    files: &Files,
    held: Arc<HeldIndexes>,
    places: usize,
) -> String {
    let listener = Listener {
        addr: "127.0.0.1:0".parse().unwrap(),
        client: "127.0.0.1".try_into().unwrap(),
        files: files.clone(),
        group: None,
    };
    let (addr, server) = listen(state, &listener, held, places, std::future::pending::<()>)
        .await
        .unwrap();
    tokio::spawn(server);
    format!("https://{addr}")
}

fn servers(files: &Files, origins: &[&String]) -> SearchServers {
    divided(files, origins, vec![])
}

/// `origins` in the order in which `lists` name their Servers, in place of them.
fn divided(files: &Files, origins: &[&String], lists: Vec<list::List>) -> SearchServers {
    let whole = if lists.is_empty() { origins } else { &[] };
    fleet(files, origins, lists, whole, Arc::default())
}

fn fleet(
    files: &Files,
    origins: &[&String],
    mut lists: Vec<list::List>,
    whole: &[&String],
    complete: Arc<AtomicBool>,
) -> SearchServers {
    let named = lists.iter_mut().flat_map(|list| &mut list.groups);
    let named = named.flat_map(|group| &mut group.servers);
    for (server, origin) in named.zip(origins) {
        server.origin = origin.to_string();
    }
    SearchServers::new(Calls {
        servers: origins.iter().map(|o| o.to_string()).collect(),
        lists,
        whole: whole.iter().map(|o| o.to_string()).collect(),
        complete,
        ready: Arc::default(),
        figures_bytes: 1 << 20,
        files: files.clone(),
    })
}

fn nothing_held(dir: &Path) -> Arc<HeldIndexes> {
    held_by(dir, None)
}

fn held_by(dir: &Path, share: Option<Share>) -> Arc<HeldIndexes> {
    let budget = CacheBudget::new(64 << 20, 32 << 20).unwrap();
    Arc::new(HeldIndexes {
        cache: Arc::new(L1Cache::new(dir, budget).unwrap()),
        l0: Arc::new(L0Cache::new(4)),
        reader: ReaderCapabilities::v1(),
        limits: Limits::default(),
        share,
        lists: Arc::default(),
    })
}

/// An index of four documents with vectors, verified in the cache of `held`.
/// Two documents are in a part that an earlier version was built with.
fn hold(held: &HeldIndexes, store: &Path, isolation_domain: &str) -> Vec<NamedArtifact> {
    let artifacts = publish(store);
    fetch(held, store, isolation_domain, &artifacts);
    artifacts
}

/// Bring the artifacts that `held` needs to its disk.
fn fetch(held: &HeldIndexes, root: &Path, isolation_domain: &str, artifacts: &[NamedArtifact]) {
    let sources: Vec<_> = artifacts
        .iter()
        .map(|artifact| ArtifactSource {
            index_version_id: artifact.index_version_id.clone(),
            artifact_id: artifact.artifact_id.clone(),
            key: ArtifactCacheKey::new(
                isolation_domain,
                artifact.index_version_id.clone(),
                artifact.artifact_id.clone(),
            ),
            store: Arc::new(LocalFileStore::new(root.join(&artifact.index_version_id)).unwrap()),
        })
        .collect();
    let all = || vec![(0..artifacts.len()).collect()];
    let shares = held.share.as_ref().map_or_else(all, |s| s.of(artifacts));
    for places in shares {
        let (reader, limits) = (&held.reader, &held.limits);
        let needed = Residency::ServingRequired;
        let open = open_places(
            &held.cache,
            &held.l0.probe(),
            &held.lists,
            &sources,
            &places,
            reader,
            limits,
            needed,
        );
        assert!(open.is_ok());
    }
}

/// The index, with a directory for each version.
fn publish(root: &Path) -> Vec<NamedArtifact> {
    let seal = |version: &str, numbers: Range<u32>, parts: Vec<PartRef>| {
        let store = LocalFileStore::new(root.join(version)).unwrap();
        let (sealed, passages) = sealed(&store, numbers, parts);
        PartRef {
            index_version_id: version.into(),
            artifact_id: sealed,
            passages,
            excluded: vec![],
        }
    };
    let part = seal("idx2-earlier", 0..2, vec![]);
    let head = seal(VERSION, 2..4, vec![part.clone()]);
    [head, part]
        .map(|artifact| NamedArtifact {
            index_version_id: artifact.index_version_id,
            artifact_id: artifact.artifact_id,
        })
        .into()
}

fn sealed(store: &LocalFileStore, numbers: Range<u32>, parts: Vec<PartRef>) -> (String, u64) {
    let digest = |i: u32| format!("{i:x}").repeat(64);
    let path = |i: u32| format!("{}/s{i}.md", if i < 2 { "open" } else { "denied" });
    let documents = numbers.clone().map(|i| DocumentFacts {
        source_id: format!("s{i}"),
        source_path: path(i),
        media_type: "text/markdown".into(),
        content_sha256: digest(i),
        document_date: Some(format!("2026-01-0{}", i + 1)),
    });
    let mut writer = ShardWriter::new(Some(3))
        .with_documents(documents.collect())
        .unwrap();
    let passages = numbers.len() as u64;
    for i in numbers {
        let text = format!("harbour tea record {i} from the boston archive");
        writer
            .add(PreparedChunk {
                chunk_id: format!("c{i}"),
                source_id: format!("s{i}"),
                source_path: path(i),
                node_id: None,
                ordinal: i,
                text: text.clone(),
                text_sha256: sha2::Sha256::digest(text.as_bytes()).into(),
                embedding: Some(vec![1.0, i as f32, 0.5]),
                metadata: BTreeMap::from([("source_content_hash".to_string(), digest(i))]),
            })
            .unwrap();
    }
    let mut spec = spec();
    spec.embedder = Some(Embedder {
        model: "local-hash@1".into(),
        dimensions: 3,
        normalization: Normalization::L2,
        metric: Metric::Cosine,
    });
    let mut plan = plan();
    plan.vector = Some(VectorEngine {
        engine_id: "munarium-flat".into(),
        engine_revision: "0.1.0".into(),
        kind: VectorKind::Exact,
        quantization: None,
        graph: None,
        rescore_depth: None,
    });
    if !parts.is_empty() {
        plan.envelope.feature_bits.push(FEATURE_BIT.into());
        let whole = passages + parts.iter().map(|part| part.passages).sum::<u64>();
        writer = writer.with_parts(parts, whole);
    }
    let sealed = writer.seal(&spec, &plan, store).unwrap();
    sealed.publish_manifest(store).unwrap();
    (sealed.artifact_id, passages)
}

/// Every field has a value that is not its default.
fn query(isolation_domain: &str, artifacts: &[NamedArtifact]) -> IndexQuery {
    IndexQuery {
        isolation_domain: isolation_domain.into(),
        division: None,
        artifacts: artifacts.to_vec(),
        prepared: Arc::new(PreparedSearchQuery {
            lexical: Some(LexicalQueryPlan {
                original: "harbour tea".into(),
                expanded: "harbour tea archive".into(),
                expansion_weight: 0.4,
                lexemes: vec!["harbour".into(), "tea".into(), "archiv".into()],
                demotions: vec![ContentDemotionRule {
                    contains: "record 1".into(),
                    lexical_multiplier: 0.25,
                    vector_distance_penalty: 0.3,
                    match_mode: "contains".into(),
                }],
                minimum_should_match: 1,
                stop_term_fraction: 0.9,
                policy_version: 7,
            }),
            embedding: Some(vec![1.0, 2.0, 0.5].into()),
            lexical_candidates: 11,
            vector_candidates: 13,
            top_k: 3,
            rrf_k: 17.0,
        }),
        facts: Some(DocumentRestriction {
            path_prefixes: vec!["open/".into()],
            media_types: vec!["text/markdown".into()],
            source: None,
            date_from: Some("2026-01-01".into()),
            date_to: Some("2026-12-31".into()),
        }),
    }
}

#[test]
fn a_question_keeps_every_value() {
    let named = |version: &str, artifact: &str| NamedArtifact {
        index_version_id: version.into(),
        artifact_id: artifact.into(),
    };
    let mut asked = query("tenant", &[named("idx-2", "head"), named("idx-1", "part")]);
    asked.facts.as_mut().unwrap().source = Some(("s1".into(), "1".repeat(64)));
    asked.division = Some("digest".into());
    let received = wire::query(wire::question(&asked));
    assert_eq!(received.isolation_domain, asked.isolation_domain);
    assert_eq!(received.artifacts, asked.artifacts);
    assert_eq!(received.division, asked.division);
    assert_eq!(received.facts, asked.facts);
    assert_eq!(
        format!("{:?}", received.prepared),
        format!("{:?}", asked.prepared)
    );
    // Neither side can print the texts.
    assert!(!format!("{:?}", wire::question(&asked)).contains("harbour"));
}

#[tokio::test]
async fn search_servers_answer_as_the_index_itself() {
    let (dir, pki, state) = (
        tempfile::tempdir().unwrap(),
        RunPki::generate(),
        state().await,
    );
    let files = files(dir.path(), "node", &pki, pki.leaf(LeafFault::None));
    let held = nothing_held(&dir.path().join("full"));
    let empty = nothing_held(&dir.path().join("empty"));
    let artifacts = hold(&held, &dir.path().join("store"), "tenant-a");
    // Nothing may be fetched to answer a question.
    std::fs::remove_dir_all(dir.path().join("store")).unwrap();
    let full = start(&state, &files, held.clone(), 4).await;
    let lacking = start(&state, &files, empty.clone(), 4).await;

    let asked = query("tenant-a", &artifacts);
    for facts in [asked.facts.clone(), None] {
        let asked = IndexQuery {
            facts: facts.clone(),
            ..asked.clone()
        };
        let local = held.search(asked.clone(), ()).await.unwrap();
        assert_eq!(local.hits.len(), if facts.is_some() { 2 } else { 3 });
        assert!(local.hits.iter().any(|hit| hit.vector_rank.is_some()));
        let pair = servers(&files, &[&lacking, &full]);
        // The one that lacks the index is asked first, and then the other one.
        pair.servers[1]
            .open
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let remote = pair.search(asked).await.unwrap();
        assert_eq!(remote.hits, local.hits);
        assert_eq!(remote.hit_parts, local.hit_parts);
        assert_eq!(
            remote.latency.vector_work.map(|work| work.fetched),
            local.latency.vector_work.map(|work| work.fetched)
        );
        // A document that the filter excludes is not in the answer.
        let denied = remote
            .hits
            .iter()
            .any(|h| h.source_path.starts_with("denied"));
        assert_eq!(denied, facts.is_none());
    }
    assert_eq!(empty.cache.used_bytes(), 0);
    let wanted = vec![(1, "c0".to_string()), (0, "c3".into()), (0, "c9".into())];
    let index = IndexQuery::only_read("tenant-a".into(), artifacts.clone());
    let texts = servers(&files, &[&full])
        .passages(index, wanted)
        .await
        .unwrap();
    assert_eq!(texts.len(), 2);
    assert_eq!((texts["c0"].0, texts["c3"].0), (1, 0));
    assert!(texts["c3"].1.text.contains("record 3"));

    let nobody = servers(&files, &[&lacking]).search(asked.clone()).await;
    assert!(matches!(nobody, Err(Unanswered::NotHeld(_))), "{nobody:?}");
    // The digest of another tenant's index is no key to it.
    let other = IndexQuery {
        isolation_domain: "tenant-b".into(),
        ..asked.clone()
    };
    let other = servers(&files, &[&full]).search(other).await;
    assert!(matches!(other, Err(Unanswered::NotHeld(_))), "{other:?}");
    // No free place is not a missing index.
    let crowded = start(&state, &files, held, 0).await;
    let busy = servers(&files, &[&crowded, &lacking]).search(asked).await;
    assert!(matches!(busy, Err(Unanswered::Busy)), "{busy:?}");
}

/// A list of two groups that puts the two artifacts into `groups` of them.
fn list_for(artifacts: &[NamedArtifact], groups: usize) -> list::List {
    (0..)
        .map(|n| format!("one: a{n}=https://a:1 x, https://a:2 y; b{n}=https://b:1 x"))
        .map(|text| list::List::parse(&text).unwrap())
        .find(|list| list.division.divide(artifacts).len() == groups)
        .unwrap()
}

fn share(list: &list::List, group: usize) -> Option<Share> {
    Some(Share {
        group: list.groups[group].name.clone(),
        divisions: vec![list.division.clone()],
    })
}

#[tokio::test]
async fn groups_of_search_servers_answer_as_the_index_itself() {
    let (dir, pki, state) = (
        tempfile::tempdir().unwrap(),
        RunPki::generate(),
        state().await,
    );
    let files = files(dir.path(), "node", &pki, pki.leaf(LeafFault::None));
    let store = dir.path().join("store");
    let whole = nothing_held(&dir.path().join("whole"));
    let artifacts = hold(&whole, &store, "tenant-a");
    let complete = start(&state, &files, whole.clone(), 4).await;
    let asked = query("tenant-a", &artifacts);
    let local = whole.search(asked.clone(), ()).await.unwrap();

    for groups in [2, 1] {
        let list = list_for(&artifacts, groups);
        let mut origins = Vec::new();
        // The second Server of the first group holds nothing.
        for (name, group, fetched) in [("a", 0, true), ("lacks", 0, false), ("b", 1, true)] {
            let held = held_by(
                &dir.path().join(format!("{groups}-{name}")),
                share(&list, group),
            );
            if fetched {
                fetch(&held, &store, "tenant-a", &artifacts);
            }
            origins.push(start(&state, &files, held, 4).await);
        }
        let all: Vec<&String> = origins.iter().collect();
        let fleet = divided(&files, &all, vec![list.clone()]);
        fleet.servers[0]
            .open
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for facts in [asked.facts.clone(), None] {
            let asked = IndexQuery {
                facts,
                ..asked.clone()
            };
            let local = whole.search(asked.clone(), ()).await.unwrap();
            let remote = fleet.search(asked).await.unwrap();
            assert_eq!(remote.hits, local.hits);
            assert_eq!(remote.hit_parts, local.hit_parts);
        }
        let parts = local.hit_parts.iter().copied();
        let wanted = parts.zip(local.hits.iter().map(|hit| hit.chunk_id.clone()));
        let index = IndexQuery::only_read("tenant-a".into(), artifacts.clone());
        let texts = fleet.passages(index, wanted.collect()).await.unwrap();
        for hit in &local.hits {
            assert_eq!(texts[&hit.chunk_id].1.text, hit.text);
        }

        // Another list, and no list on one of the two sides.
        let text = "other: a=https://a:1, https://a:2; b=https://b:1";
        let other = vec![list::List::parse(text).unwrap()];
        let plain = [&complete, &complete, &complete];
        for (origins, lists) in [
            (&all[..], other),
            (&all[..], vec![]),
            (&plain[..], vec![list.clone()]),
        ] {
            let refused = divided(&files, origins, lists).search(asked.clone()).await;
            assert!(
                matches!(refused, Err(Unanswered::NotHeld(_))),
                "{refused:?}"
            );
        }
        // A lost group is named.
        let (lost, _) = list.division.divide(&artifacts)[0];
        let mut left = all.clone();
        let gone = [0..2, 2..3][lost].clone();
        left[gone].fill(&origins[1]);
        let fleet = divided(&files, &left, vec![list.clone()]);
        let Err(Unanswered::NotHeld(why)) = fleet.search(asked.clone()).await else {
            panic!("a group is lost");
        };
        let name = format!("search group {}", list.groups[lost].name);
        assert!(why.starts_with(&name), "{why}");
    }
}

/// Every search answers while one list replaces another, also if only one side
/// of the fleet knows the new one yet.
#[tokio::test]
async fn searches_go_on_while_the_groups_change() {
    let (dir, pki, state) = (
        tempfile::tempdir().unwrap(),
        RunPki::generate(),
        state().await,
    );
    let files = files(dir.path(), "node", &pki, pki.leaf(LeafFault::None));
    let store = dir.path().join("store");
    let whole = nothing_held(&dir.path().join("whole"));
    let artifacts = hold(&whole, &store, "tenant-a");
    let asked = query("tenant-a", &artifacts);
    let local = whole.search(asked.clone(), ()).await.unwrap();

    let before = list::List::parse("before: a=https://a:1").unwrap();
    let new = (0..)
        .map(|n| format!("new: a=https://a:1; b{n}=https://b:1"))
        .map(|text| list::List::parse(&text).unwrap())
        .find(|list| list.division.divide(&artifacts).len() == 2)
        .unwrap();
    let share = |group: &str, lists: &[&list::List]| {
        Some(Share {
            group: group.into(),
            divisions: lists.iter().map(|list| list.division.clone()).collect(),
        })
    };
    let (new_name, old) = (new.groups[1].name.clone(), dir.path().join("a"));
    let only_before = held_by(&old, share("a", &[&before]));
    fetch(&only_before, &store, "tenant-a", &artifacts);
    let only_before = start(&state, &files, only_before, 4).await;
    let both = held_by(&dir.path().join("both"), share("a", &[&new, &before]));
    fetch(&both, &store, "tenant-a", &artifacts);
    let both = start(&state, &files, both, 4).await;
    let added = held_by(&dir.path().join("b"), share(&new_name, &[&new]));
    fetch(&added, &store, "tenant-a", &artifacts);
    let added = start(&state, &files, added, 4).await;
    let empty = held_by(&dir.path().join("empty"), share(&new_name, &[&new]));
    let empty = start(&state, &files, empty, 4).await;

    // The Servers of `new` and then the one of `before`.
    for (a, b, complete) in [
        (&only_before, &empty, false),
        (&both, &empty, false),
        (&both, &added, false),
        (&both, &added, true),
        // A group of the new list is lost after the change.
        (&both, &empty, true),
    ] {
        let lists = vec![new.clone(), before.clone()];
        let complete = Arc::new(AtomicBool::new(complete));
        let fleet = fleet(&files, &[a, b, a], lists, &[], complete);
        let found = fleet.search(asked.clone()).await.unwrap();
        assert_eq!(found.hits, local.hits);
        let parts = local.hit_parts.iter().copied();
        let wanted = parts.zip(local.hits.iter().map(|hit| hit.chunk_id.clone()));
        let index = IndexQuery::only_read("tenant-a".into(), artifacts.clone());
        let texts = fleet.passages(index, wanted.collect()).await.unwrap();
        assert_eq!(texts.len(), local.hits.len());
    }
    // The first list, in place of Servers that hold every index.
    let all = start(&state, &files, whole.clone(), 4).await;
    for (b, complete) in [(&empty, false), (&added, true), (&empty, true)] {
        let (new, origins) = (vec![new.clone()], [&both, b, &all]);
        let complete = Arc::new(AtomicBool::new(complete));
        let fleet = fleet(&files, &origins, new, &[&all], complete);
        let found = fleet.search(asked.clone()).await.unwrap();
        assert_eq!(found.hits, local.hits);
    }
    // The list before is no longer on the search Servers.
    let gone = divided(&files, &[&added], vec![before]);
    let refused = gone.search(asked).await;
    assert!(matches!(refused, Err(Unanswered::NotHeld(_))));
}

/// A list takes over when each of its parts is open on two of the search Servers
/// that it names.
#[tokio::test]
async fn a_list_is_complete_when_the_servers_that_it_names_say_so() {
    let (dir, pki, state) = (
        tempfile::tempdir().unwrap(),
        RunPki::generate(),
        state().await,
    );
    let files = files(dir.path(), "node", &pki, pki.leaf(LeafFault::None));
    let list = |text: &str| list::List::parse(text).unwrap();
    let new = list("new: a=https://a:1, https://a:2, https://a:3; b=https://b:1");
    let before = list("before: a=https://a:1");
    let mut origins = Vec::new();
    for (name, group, lists) in [
        ("a1", "a", vec![&new, &before]),
        ("a2", "a", vec![&new]),
        ("old", "a", vec![&before]),
        ("b1", "b", vec![&new]),
    ] {
        let share = Some(Share {
            group: group.into(),
            divisions: lists.iter().map(|list| list.division.clone()).collect(),
        });
        let held = held_by(&dir.path().join(name), share);
        origins.push(start(&state, &files, held, 1).await);
    }
    let [a1, a2, old, b1] = &origins[..] else {
        panic!("four search Servers");
    };
    for (named, ready) in [
        ([a1, a2, old, b1], [2, 1]),
        // One does not know the list, one is of another group.
        ([a1, old, old, b1], [1, 1]),
        ([a1, b1, old, a2], [1, 0]),
    ] {
        let servers = Arc::new(divided(&files, &named, vec![new.clone()]));
        let found = servers.ready().await;
        assert_eq!(found, [ready.to_vec()]);
        assert_eq!(new.complete(&found[0]), ready == [2, 1]);
    }
    assert!(!new.complete(&[]));

    let report = |list: &list::List| list.to_report();
    let server = |name: &str, group: &str, lists: &[&list::List]| {
        munarium_store_pg::search_servers::SearchServer {
            node_id: name.into(),
            zone: Some("east".into()),
            ready: true,
            group: Some(group.into()),
            lists: lists.iter().map(|list| report(list).id()).collect(),
            bytes: 5,
            largest: Some(4),
            free: Some(if name == "a2" { 7 } else { 9 }),
        }
    };
    let live = [
        server("a1", "a", &[&new, &before]),
        server("a2", "a", &[&new]),
        server("b1", "b", &[&new]),
    ];
    let lists = [report(&new), report(&before)];
    let groups = report::groups(&lists, &[vec![1, 1], vec![1]], &live);
    assert_eq!((groups[0].listed, groups[0].ready), (3, 1));
    assert_eq!(groups[0].free_disk_bytes, Some(7));
    let replaced = Some(("before", BEFORE));
    let said = report::list_warnings(&lists, replaced, false, &live).join("\n");
    for part in ["group a are in east", "still go to before"] {
        assert!(said.contains(part), "{said}");
    }
    let changed = report(&list("new: a=https://a:1, https://a:2; b=https://b:9"));
    let said = report::list_warnings(&[changed], None, false, &live).join("\n");
    assert!(
        said.contains("another list with the name new is on a1, a2, b1"),
        "{said}"
    );
}

/// The object store does not answer for one index. This must not hold up another.
#[derive(Debug)]
struct OneUnanswered(LocalStoreFactory);

struct Unanswering;

impl Unanswering {
    fn fail<T>(&self) -> Result<T, munarium_datastore::Error> {
        std::thread::sleep(TURN + Duration::from_millis(500));
        Err(munarium_datastore::Error::Unsupported("no answer".into()))
    }
}

const TURN: Duration = Duration::from_secs(2);

impl ArtifactStore for Unanswering {
    fn put_component(&self, _: &str, _: &[u8]) -> Result<(), munarium_datastore::Error> {
        self.fail()
    }
    fn get_component(
        &self,
        _: &str,
        _: Option<ByteRange>,
    ) -> Result<Vec<u8>, munarium_datastore::Error> {
        self.fail()
    }
    fn head_component(&self, _: &str) -> Result<u64, munarium_datastore::Error> {
        self.fail()
    }
    fn exists(&self, _: &str) -> Result<bool, munarium_datastore::Error> {
        self.fail()
    }
}

impl ArtifactStoreFactory for OneUnanswered {
    fn store_for_prefix(&self, prefix: &str) -> Result<Arc<dyn ArtifactStore>, KernelError> {
        if prefix == "unanswered" {
            return Ok(Arc::new(Unanswering));
        }
        self.0.store_for_prefix(prefix)
    }
}

/// A version that waits comes first. When it fails, it comes last.
#[tokio::test]
async fn the_warmer_tries_what_failed_after_all_others() {
    use crate::datastore_serving::{warm_once, Warmer};
    use munarium_store_pg::artifacts::{ArtifactCatalog, BindingSlot, NewArtifact};
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fleet = Fleet::new(url, "retry-order").await;
    let (pool, tenant) = (fleet.pool(), fleet.tenant.as_str());
    let (waits, artifact) = ("idx2-waits", "e".repeat(64));
    // By name the collection of the version that waits is the last one.
    for (collection, version, active) in [
        ("first", fleet.version.as_str(), true),
        ("second", waits, false),
    ] {
        sqlx::query(
            "INSERT INTO index_versions(tenant_id,id,shape_ref,manifest,active,collection_id,activated_at)
             VALUES($1,$2,'notes@1','{}',$3,$4,CASE WHEN $3 THEN now() END)",
        )
        .bind(tenant)
        .bind(version)
        .bind(active)
        .bind(collection)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO retrieval_rollout(tenant_id,scope_kind,scope_id,serving,changed_by)
             VALUES($1,'collection',$2,'datastore','test')",
        )
        .bind(tenant)
        .bind(collection)
        .execute(&pool)
        .await
        .unwrap();
    }
    let catalog = ArtifactCatalog::new(pool.clone(), tenant);
    catalog
        .insert_sealed(&NewArtifact {
            index_version_id: waits.into(),
            artifact_id: artifact.clone(),
            engine_id: "tantivy".into(),
            format_version: 1,
            artifact_uri: "unanswered".into(),
            artifact_plan: serde_json::json!({}),
            artifact_plan_sha256: "p".repeat(64),
            artifact_manifest: serde_json::json!({}),
            bytes_len: 1,
            file_count: 1,
            built_by: None,
            attempt_id: None,
            parts: vec![],
        })
        .await
        .unwrap();
    catalog
        .mark_verified(waits, &artifact, "test")
        .await
        .unwrap();
    catalog
        .bind_new(waits, BindingSlot::Serving, &artifact, "test", None)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO index_version_waits
             (tenant_id,scope_kind,scope_id,environment_id,index_version_id,activate,listed)
         VALUES($1,'collection','second','test',$2,true,1)",
    )
    .bind(tenant)
    .bind(waits)
    .execute(&pool)
    .await
    .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let budget = CacheBudget::new(64 << 20, 32 << 20).unwrap();
    let parts = DatastoreParts::from_parts(
        Arc::new(L1Cache::new(dir.path(), budget).unwrap()),
        Arc::new(OneUnanswered(LocalStoreFactory::new(fleet.l2_root.path()))),
        L0Cache::new(4),
        Arc::new(DamageGuard::new(DamageMode::Off, "test")),
        None,
        None,
    );
    let open = ArtifactCacheKey::new(
        crate::datastore_builds::tenant_path_hash(tenant),
        fleet.version.clone(),
        fleet.artifact.clone(),
    );
    let mut warmer = Warmer::default();
    warmer.turn = TURN;
    // The time of the first pass goes to the version that waits. The second
    // pass opens the other index before it tries that version again.
    for opened in [false, true] {
        let left = warm_once(&fleet.state, &parts, &mut warmer).await.unwrap();
        assert_eq!(left, !opened);
        assert_eq!(parts.cache.resident(&open).is_some(), opened);
    }
    let readiness = fleet.state.datastore_readiness();
    assert!(readiness.admits(), "{:?}", readiness.blocking());
}

/// A new version of the collection `c`, served from the datastore beside
/// another version in use: verified and staged, never in use itself. With it,
/// the local files of the one process that warms.
async fn new_version(url: String) -> (Fleet, Arc<DatastoreParts>, tempfile::TempDir) {
    let fleet = Fleet::new(url, "new-version").await;
    for sql in [
        "INSERT INTO collections(tenant_id,id,name,shape_ref) VALUES($1,'c','c','notes@1')",
        "INSERT INTO retrieval_rollout(tenant_id,scope_kind,scope_id,serving,changed_by)
         VALUES($1,'collection','c','datastore','test')",
        "INSERT INTO index_versions(tenant_id,id,shape_ref,manifest,active,collection_id,activated_at)
         VALUES($1,'first','notes@1','{}',true,'c',now())",
        "INSERT INTO index_versions(tenant_id,id,shape_ref,manifest,active,collection_id)
         VALUES($1,$2,'notes@1','{}',false,'c')",
        "UPDATE index_artifact_bindings SET slot='staged'
          WHERE tenant_id=$1 AND index_version_id=$2",
    ] {
        let query = sqlx::query(sql).bind(&fleet.tenant);
        let query = match sql.contains("$2") {
            true => query.bind(&fleet.version),
            false => query,
        };
        query.execute(&fleet.pool()).await.unwrap();
    }
    let dir = tempfile::tempdir().unwrap();
    let budget = CacheBudget::new(64 << 20, 32 << 20).unwrap();
    let parts = DatastoreParts::from_parts(
        Arc::new(L1Cache::new(dir.path(), budget).unwrap()),
        Arc::new(LocalStoreFactory::new(fleet.l2_root.path())),
        L0Cache::new(4),
        Arc::new(DamageGuard::new(DamageMode::Off, "test")),
        None,
        None,
    );
    (fleet, parts, dir)
}

async fn waits_to_open(fleet: &Fleet) -> Vec<bool> {
    sqlx::query_scalar("SELECT activate FROM index_version_waits WHERE tenant_id=$1")
        .bind(&fleet.tenant)
        .fetch_all(&fleet.pool())
        .await
        .unwrap()
}

/// No search Server opens a new version by itself, so the promotion that is
/// refused for it has them open it. A caller without generations and one with
/// old ones change nothing.
#[tokio::test]
async fn a_refused_promotion_has_the_search_servers_open_a_new_version() {
    use crate::datastore_builds::{check_promotion, op_promote_artifact};
    use crate::datastore_serving::{warm_once, Warmer};
    use munarium_retrieval::{Activation, Retrieval, RetrievalMode};
    use munarium_store_pg::{search_servers as store, warmer};
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let (fleet, parts, _dir) = new_version(url).await;
    let (pool, tenant, version) = (fleet.pool(), &fleet.tenant, &fleet.version);
    let environment = fleet.state.deployment_environment_id();
    let report = |observations: Vec<warmer::Observation>| {
        let (pool, environment) = (pool.clone(), environment.clone());
        async move {
            warmer::Heartbeat {
                environment: &environment,
                node: "search",
                role: "search",
                zone: None,
                plane: "search".into(),
                revision: "test".into(),
                mode: "datastore",
                engines: vec!["tantivy".into()],
                admission: "ready",
                blocking: vec![],
                used: 1,
                largest: Some(1),
                free: Some(9),
                group: None,
                lists: vec![],
                boot: uuid::Uuid::new_v4(),
                stale_after: 60.0,
            }
            .publish(&pool, Some(&observations))
            .await
            .unwrap();
        }
    };
    report(vec![]).await;
    let state = &fleet.state;
    let refused = |open_for| async move {
        let checked = check_promotion(state, tenant, version, open_for).await;
        checked.unwrap_err().to_string()
    };
    assert!(refused(None).await.contains("0 of 1 live search Servers"));
    assert!(refused(Some((7, 0))).await.contains("re-read"));
    assert_eq!(waits_to_open(&fleet).await, Vec::<bool>::new());
    assert!(refused(Some((1, 0)))
        .await
        .contains("try again in a minute"));
    assert_eq!(waits_to_open(&fleet).await, [false]);

    // A search Server takes it up with its warmer and reports it.
    let key = ArtifactCacheKey::new(
        crate::datastore_builds::tenant_path_hash(tenant),
        version.clone(),
        fleet.artifact.clone(),
    );
    warm_once(&fleet.state, &parts, &mut Warmer::default())
        .await
        .unwrap();
    assert!(parts.cache.resident(&key).is_some());
    report(vec![warmer::Observation {
        tenant: tenant.clone(),
        version: version.clone(),
        artifact: fleet.artifact.clone(),
        engine: "tantivy".into(),
        state: "open",
        bytes: Some(1),
    }])
    .await;
    let request = munarium_api_types::IndexArtifactPromoteRequest {
        expected_staged_generation: 1,
        expected_serving_generation: 0,
        reason: None,
    };
    op_promote_artifact(&fleet.state, tenant, version, &request, "test")
        .await
        .unwrap();
    let gate = store::Gate {
        environment: environment.clone(),
        stale_after: 60.0,
        listed: 1,
        whole: false,
        lists: vec![],
    };
    let pg = fleet.state.retrieval_for(tenant).unwrap();
    let retrieval = Retrieval::new(pg.reference().clone(), RetrievalMode::Datastore)
        .with_serving(parts.serving_plane(&pool, tenant))
        .with_search_gate(Arc::new(gate));
    let activated = retrieval
        .activate_collection_index_cas("c", version, Some("first"))
        .await
        .unwrap();
    assert_eq!(activated, Activation::Active);
    assert_eq!(waits_to_open(&fleet).await, Vec::<bool>::new());
}

/// The same without search Servers, where an expectation wants the artifact
/// open before its promotion: the warmer of a combined Server takes it up.
#[tokio::test]
async fn a_promotion_that_expects_an_open_artifact_has_it_opened() {
    use crate::datastore_builds::check_promotion;
    use crate::datastore_serving::{warm_once, Warmer};
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let (fleet, parts, _dir) = new_version(url).await;
    let (pool, tenant, version) = (fleet.pool(), &fleet.tenant, &fleet.version);
    let mut warmer = Warmer::default();
    warm_once(&fleet.state, &parts, &mut warmer).await.unwrap();
    // The expectation is about the plane that this process reports. The fresh
    // ready node that it also asks for is another one of that plane.
    let (environment, plane, revision, mode): (String, String, String, String) = sqlx::query_as(
        "SELECT environment_id,plane,deployment_revision,retrieval_mode
           FROM retrieval_node_snapshots",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    munarium_store_pg::warmer::Heartbeat {
        environment: &environment,
        node: "other",
        role: "combined",
        zone: None,
        plane: plane.clone(),
        revision: revision.clone(),
        mode: &mode,
        engines: vec!["tantivy".into()],
        admission: "ready",
        blocking: vec![],
        used: 1,
        largest: None,
        free: None,
        group: None,
        lists: vec![],
        boot: uuid::Uuid::new_v4(),
        stale_after: 60.0,
    }
    .publish(&pool, Some(&[]))
    .await
    .unwrap();
    let expected = sqlx::query(
        "INSERT INTO retrieval_plane_expectations(environment_id,plane,deployment_revision,
             minimum_fresh_nodes,minimum_open_nodes,required_mode,actor)
         VALUES($1,$2,$3,1,1,$4,'test')",
    )
    .bind(&environment)
    .bind(&plane)
    .bind(&revision)
    .bind(&mode)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(expected.rows_affected(), 1);
    let promote = || check_promotion(&fleet.state, tenant, version, Some((1, 0)));
    let refused = promote().await.unwrap_err().to_string();
    assert!(refused.contains("staged candidate open"), "{refused}");
    assert!(refused.contains("try again in a minute"), "{refused}");
    assert_eq!(waits_to_open(&fleet).await, [false]);
    warm_once(&fleet.state, &parts, &mut warmer).await.unwrap();
    promote().await.unwrap();
}

/// A search Server fetches its own parts, and reports an index as open when it
/// has them.
#[tokio::test]
async fn the_warmer_fetches_only_the_share_of_its_group() {
    use crate::datastore_serving::{warm_once, Warmer};
    use munarium_store_pg::artifacts::{ArtifactCatalog, BindingSlot, NewArtifact};
    let Some((_guard, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fleet = Fleet::new(url, "search-groups").await;
    let (pool, tenant) = (fleet.pool(), fleet.tenant.as_str());
    let artifacts = publish(fleet.l2_root.path());
    let catalog = ArtifactCatalog::new(pool.clone(), tenant);
    let part = &artifacts[1];
    for artifact in artifacts.iter().rev() {
        let head = artifact != part;
        sqlx::query(
            "INSERT INTO index_versions(tenant_id,id,shape_ref,manifest,active,collection_id,activated_at)
             VALUES($1,$2,'para','{}',$3,'divided',CASE WHEN $3 THEN now() END)",
        )
        .bind(tenant)
        .bind(&artifact.index_version_id)
        .bind(head)
        .execute(&pool)
        .await
        .unwrap();
        let features = if head { vec![FEATURE_BIT] } else { vec![] };
        catalog
            .insert_sealed(&NewArtifact {
                index_version_id: artifact.index_version_id.clone(),
                artifact_id: artifact.artifact_id.clone(),
                engine_id: "tantivy".into(),
                format_version: 1,
                artifact_uri: artifact.index_version_id.clone(),
                artifact_plan: serde_json::json!({"envelope": {"feature_bits": features}}),
                artifact_plan_sha256: "p".repeat(64),
                artifact_manifest: serde_json::json!({}),
                bytes_len: 1,
                file_count: 1,
                built_by: None,
                attempt_id: None,
                parts: head
                    .then(|| (part.index_version_id.clone(), part.artifact_id.clone()))
                    .into_iter()
                    .collect(),
            })
            .await
            .unwrap();
        catalog
            .mark_verified(&artifact.index_version_id, &artifact.artifact_id, "test")
            .await
            .unwrap();
    }
    catalog
        .bind_new(
            VERSION,
            BindingSlot::Serving,
            &artifacts[0].artifact_id,
            "test",
            None,
        )
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO retrieval_rollout(tenant_id,scope_kind,scope_id,serving,changed_by)
         VALUES($1,'collection','divided','datastore','test')",
    )
    .bind(tenant)
    .execute(&pool)
    .await
    .unwrap();

    let domain = crate::datastore_builds::tenant_path_hash(tenant);
    let key = |at: usize| {
        let NamedArtifact {
            index_version_id,
            artifact_id,
        } = artifacts[at].clone();
        ArtifactCacheKey::new(domain.clone(), index_version_id, artifact_id)
    };
    // In one list both groups have a part, in the other one has both.
    for groups in [2, 1] {
        let list = list_for(&artifacts, groups);
        for group in [0, 1] {
            let dir = tempfile::tempdir().unwrap();
            let budget = CacheBudget::new(64 << 20, 32 << 20).unwrap();
            let parts = DatastoreParts::from_parts(
                Arc::new(L1Cache::new(dir.path(), budget).unwrap()),
                Arc::new(LocalStoreFactory::new(fleet.l2_root.path())),
                L0Cache::new(4),
                Arc::new(DamageGuard::new(DamageMode::Off, "test")),
                None,
                share(&list, group),
            );
            let mut warmer = Warmer::default();
            for _ in 0..2 {
                warm_once(&fleet.state, &parts, &mut warmer).await.unwrap();
                let readiness = fleet.state.datastore_readiness();
                assert!(readiness.admits(), "{:?}", readiness.blocking());
            }
            let shares = list.division.divide(&artifacts);
            let own = shares.iter().find(|(of, _)| *of == group);
            let own = own.map(|(_, places)| places.clone()).unwrap_or_default();
            for at in [0, 1] {
                let here = parts.cache.resident(&key(at)).is_some();
                assert_eq!(here, own.contains(&at));
            }
            let (state, bytes): (String, i64) = sqlx::query_as(
                "SELECT residency_state, local_bytes FROM index_artifact_residency_snapshots
                  WHERE tenant_id=$1 AND index_version_id=$2",
            )
            .bind(tenant)
            .bind(VERSION)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!((state.as_str(), bytes > 0), ("open", !own.is_empty()));
            let asked = IndexQuery {
                division: Some(list.division.digest().into()),
                ..query(&domain, &artifacts)
            };
            let answer = parts.held().part(asked, Step::Figures, ()).await;
            assert_eq!(answer.is_ok(), !own.is_empty(), "{answer:?}");

            // One part is lost and cannot be fetched. Searches with the list
            // before can still use the other one, so it stays.
            if own.len() == 2 {
                let stored = fleet.l2_root.path().join(&part.index_version_id);
                let away = stored.with_extension("away");
                std::fs::rename(&stored, &away).unwrap();
                parts.cache.evict(&key(1)).unwrap();
                warm_once(&fleet.state, &parts, &mut warmer).await.unwrap();
                assert!(parts.cache.resident(&key(1)).is_none());
                let kept = parts.cache.resident(&key(0)).unwrap();
                assert_eq!(kept.residency, Residency::ServingRequired);
                std::fs::rename(&away, &stored).unwrap();
            }
        }
    }
}

#[test]
fn a_list_is_the_same_in_any_order() {
    let read = |text: &str| list::List::parse(text);
    let digest = |text: &str| read(text).unwrap().division.digest().to_owned();
    let one = digest("n: a=https://a1:1 x, https://a2:1 y; b=https://b1:1 x, https://b2:1 y");
    let same = "n:b = https://b2:1 y,https://b1:1  x ;\n a=https://a1:1 x,https://a2:1 y;";
    assert_eq!(digest(same), one);
    for other in [
        "m: a=https://a1:1 x, https://a2:1 y; b=https://b1:1 x, https://b2:1 y",
        "n: a=https://a1:1 x, https://a2:1 y; b=https://b1:1 x, https://b2:1 z",
        "n: a=https://a1:1 x, https://b2:1 y; b=https://b1:1 x, https://a2:1 y",
    ] {
        assert_ne!(digest(other), one);
    }
    assert!(read(same).unwrap().warnings().is_empty());
    let unsafe_list = read("n: a=https://a1:1 x, https://a2:1 x; b=https://b1:1").unwrap();
    let warnings = unsafe_list.warnings();
    assert!(
        warnings[0].contains("group a names no two zones"),
        "{warnings:?}"
    );
    assert!(warnings[1].contains("group b has only"), "{warnings:?}");
    for (wrong, names) in [
        ("a=https://a:1", "no name"),
        ("n:", "no group"),
        ("n: a=", "no search Server"),
        ("n: a", "'a' is not"),
        ("n: a=https://a:1; a=https://b:1", "group a is there twice"),
        (
            "n: a=https://a:1; b=https://a:1",
            "https://a:1 is there twice",
        ),
        ("n: a=https://a:1 x y", "more than"),
        ("n: a b=https://a:1", "not a name"),
    ] {
        let why = read(wrong).unwrap_err();
        assert!(why.contains(names), "{wrong}: {why}");
    }
}

#[tokio::test]
async fn a_search_server_answers_only_the_named_certificate() {
    let (dir, pki, state) = (
        tempfile::tempdir().unwrap(),
        RunPki::generate(),
        state().await,
    );
    let good = files(dir.path(), "good", &pki, pki.leaf(LeafFault::None));
    let held = nothing_held(&dir.path().join("l1"));
    let artifacts = hold(&held, &dir.path().join("store"), "tenant-a");
    let origin = start(&state, &good, held, 4).await;
    for fault in [
        LeafFault::WrongName,
        LeafFault::Untrusted,
        LeafFault::Expired,
    ] {
        let bad = files(dir.path(), "bad", &pki, pki.leaf(fault));
        let refused = servers(&bad, &[&origin])
            .search(query("tenant-a", &artifacts))
            .await;
        assert!(
            matches!(refused, Err(Unanswered::NotHeld(_))),
            "{fault:?}: {refused:?}"
        );
    }
    // Files that are replaced in place count for the next connection.
    let replaced = files(dir.path(), "bad", &pki, pki.leaf(LeafFault::WrongName));
    let calls = servers(&replaced, &[&origin]);
    let refused = calls.search(query("tenant-a", &artifacts)).await;
    assert!(
        matches!(refused, Err(Unanswered::NotHeld(_))),
        "{refused:?}"
    );
    files(dir.path(), "bad", &pki, pki.leaf(LeafFault::None));
    calls.search(query("tenant-a", &artifacts)).await.unwrap();
}

#[test]
fn a_role_needs_its_settings() {
    let (dir, pki) = (tempfile::tempdir().unwrap(), RunPki::generate());
    let files = files(dir.path(), "node", &pki, pki.leaf(LeafFault::None));
    let read = |set: &[(&str, &str)]| {
        let set: BTreeMap<String, String> = set
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Role::from_lookup(|key| set.get(key).cloned())
    };
    assert!(matches!(read(&[]), Ok(Role::Combined)));
    let tls = [
        (FILES[0], files.ca.as_str()),
        (FILES[1], files.cert.as_str()),
        (FILES[2], files.key.as_str()),
    ];
    let with = |more: &[(&str, &str)]| read(&[&tls[..], more].concat());
    let serving = with(&[(ROLE, "serving"), (SERVERS, "https://a:1, https://b:1")]);
    assert!(serving.unwrap().searches_elsewhere());
    let search = with(&[(ROLE, "search"), (CLIENT, "munarium-serving")]).unwrap();
    assert!(matches!(&search, Role::Search(l) if l.addr.port() == 50053));
    assert!(search.share().is_none());
    let list = (GROUPS, "n: a=https://a:1, https://b:1; b=https://c:1");
    let search = with(&[(ROLE, "search"), (CLIENT, "serving"), list, (GROUP, "b")]).unwrap();
    assert_eq!(search.share().unwrap().group, "b");
    assert_eq!(search.list_warnings().len(), 1);
    let serving = with(&[(ROLE, "serving"), list]).unwrap();
    assert_eq!(serving.gate("e".into()).listed, 3);
    let first = with(&[(ROLE, "serving"), list, (SERVERS, "https://d:1")]).unwrap();
    assert!(first.replaced().is_some() && serving.replaced().is_none());
    // A group can be in one of the two lists only.
    let before = (BEFORE, "m: old=https://a:1, https://d:1");
    let serving = with(&[(ROLE, "serving"), list, before]).unwrap();
    assert!(serving.replaced().is_some());
    assert_eq!(serving.gate("e".into()).listed, 4);
    for (group, lists) in [("old", 1), ("b", 1)] {
        let set = [
            (ROLE, "search"),
            (CLIENT, "serving"),
            list,
            before,
            (GROUP, group),
        ];
        let search = with(&set).unwrap();
        let (name, known) = search.membership().unwrap();
        assert_eq!((name, known.len()), (group, lists));
        assert_eq!(search.share().unwrap().divisions.len(), 2);
    }
    for (wrong, names) in [
        (with(&[(ROLE, "serving")]), SERVERS),
        (with(&[(ROLE, "serving"), (SERVERS, "http://a:1")]), "HTTPS"),
        (
            with(&[(ROLE, "serving"), (SERVERS, "https://a,https://a")]),
            "twice",
        ),
        (
            read(&[(ROLE, "serving"), (SERVERS, "https://a:1")]),
            FILES[0],
        ),
        (with(&[(ROLE, "search")]), CLIENT),
        (with(&[(SERVERS, "https://a:1")]), ROLE),
        (with(&[(ROLE, "other")]), ROLE),
        (with(&[list]), ROLE),
        (
            with(&[(ROLE, "serving"), list, (SERVERS, "https://a:1")]),
            "every index or the parts",
        ),
        (
            with(&[
                (ROLE, "serving"),
                list,
                (SERVERS, "https://d:1"),
                (BEFORE, "m: a=https://a:1"),
            ]),
            "not both",
        ),
        (
            with(&[(ROLE, "serving"), (GROUPS, "n: a=http://a:1")]),
            GROUPS,
        ),
        (with(&[(ROLE, "search"), (CLIENT, "serving"), list]), GROUP),
        (
            with(&[(ROLE, "search"), (CLIENT, "serving"), (GROUP, "a")]),
            GROUPS,
        ),
        (
            with(&[(ROLE, "search"), (CLIENT, "serving"), list, (GROUP, "c")]),
            "no group 'c'",
        ),
        (with(&[(ROLE, "serving"), list, (FIGURES, "many")]), FIGURES),
        (
            with(&[(ROLE, "serving"), list, (BEFORE, "n: a=https://a:1")]),
            "both have the name n",
        ),
        (
            with(&[
                (ROLE, "serving"),
                (SERVERS, "https://a:1"),
                (BEFORE, "m: a=https://a:1"),
            ]),
            GROUPS,
        ),
    ] {
        let why = wrong.unwrap_err();
        assert!(why.contains(names), "{why}");
    }
}

/// The whole path of a request: rights, bindings and release stay with the
/// Server that asks.
#[tokio::test]
async fn a_serving_server_answers_through_a_search_server() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let fleet = Fleet::new(url, "search-servers").await;
    let off = || DamageGuard::new(DamageMode::Off, "search-servers");
    let holder = fleet.replica_with(off());
    let local = holder.search(&fleet, &fleet.state).await.unwrap();
    assert!(!local.hits.is_empty());

    let (dir, pki) = (tempfile::tempdir().unwrap(), RunPki::generate());
    let files = files(dir.path(), "node", &pki, pki.leaf(LeafFault::None));
    let serving = |origin: &String| {
        DatastoreParts::from_parts(
            Arc::new(L1Cache::elsewhere()),
            Arc::new(LocalStoreFactory::new(fleet.l2_root.path())),
            L0Cache::new(1),
            Arc::new(off()),
            Some(Arc::new(servers(&files, &[origin]))),
            None,
        )
    };
    let ask = |parts: Arc<DatastoreParts>| {
        let pg = fleet.state.retrieval_for(&fleet.tenant).unwrap();
        let plane = parts.serving_plane(&fleet.pool(), &fleet.tenant);
        let version = fleet.version.clone();
        async move {
            let scope = ("collection", "damage");
            plane
                .search(pg.reference(), scope, &version, 1, &prepared())
                .await
        }
    };
    let full = start(&fleet.state, &files, holder.parts.held(), 4).await;
    let remote = ask(serving(&full)).await.unwrap();
    assert_eq!(remote.hits, local.hits);

    let crowded = start(&fleet.state, &files, holder.parts.held(), 0).await;
    let busy = ask(serving(&crowded)).await.unwrap_err();
    assert!(matches!(busy, KernelError::Overloaded(_)), "{busy}");
    let empty = nothing_held(&dir.path().join("empty"));
    let lacking = start(&fleet.state, &files, empty, 4).await;
    let missing = ask(serving(&lacking)).await.unwrap_err();
    assert!(
        matches!(missing, KernelError::DatastoreUnavailable(_)),
        "{missing}"
    );
}

/// Two search Servers as the table of live Servers shows them.
#[tokio::test]
async fn a_version_waits_until_every_live_search_server_has_it_open() {
    use munarium_retrieval::{Activation, Retrieval, RetrievalMode};
    use munarium_store_pg::{search_servers as store, warmer};
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let fleet = Fleet::new(url, "search-waits").await;
    let (pool, collection) = (fleet.pool(), format!("c-{}", fleet.tenant));
    for (sql, active) in [
        (
            "INSERT INTO collections(tenant_id,id,name,shape_ref) VALUES($1,$2,$2,$3)",
            None,
        ),
        (
            "INSERT INTO retrieval_rollout(tenant_id,scope_kind,scope_id,serving,changed_by)
          VALUES($1,'collection',$2,'datastore',$3)",
            None,
        ),
        (
            "INSERT INTO index_versions(tenant_id,id,shape_ref,manifest,active,collection_id)
          VALUES($1,$3,'notes@1','{}',true,$2)",
            Some("first"),
        ),
        (
            "INSERT INTO index_versions(tenant_id,id,shape_ref,manifest,active,collection_id)
          VALUES($1,$3,'notes@1','{}',false,$2)",
            Some(fleet.version.as_str()),
        ),
    ] {
        sqlx::query(sql)
            .bind(&fleet.tenant)
            .bind(&collection)
            .bind(active.unwrap_or("notes@1"))
            .execute(&pool)
            .await
            .unwrap();
    }
    let gate = |listed| store::Gate {
        environment: fleet.tenant.clone(),
        stale_after: 60.0,
        listed,
        whole: false,
        lists: vec![],
    };
    let holder = fleet.replica_with(DamageGuard::new(DamageMode::Off, "search-waits"));
    let retrieval = |listed| {
        let pg = fleet.state.retrieval_for(&fleet.tenant).unwrap();
        Retrieval::new(pg.reference().clone(), RetrievalMode::Datastore)
            .with_serving(holder.parts.serving_plane(&pool, &fleet.tenant))
            .with_search_gate(Arc::new(gate(listed)))
    };
    let activate = || async {
        retrieval(2)
            .activate_collection_index_cas(&collection, &fleet.version, Some("first"))
            .await
            .unwrap()
    };
    let active = || async {
        retrieval(2)
            .active_collection_index(&collection)
            .await
            .unwrap()
    };
    let complete = || async {
        crate::datastore_serving::activate_waiting(&pool, &gate(0), |_| Ok(retrieval(0)))
            .await
            .unwrap();
    };
    let report = |node: &'static str, state: &'static str| {
        let (pool, environment) = (pool.clone(), fleet.tenant.clone());
        let observation = warmer::Observation {
            tenant: fleet.tenant.clone(),
            version: fleet.version.clone(),
            artifact: fleet.artifact.clone(),
            engine: "tantivy".into(),
            state,
            bytes: None,
        };
        async move {
            warmer::Heartbeat {
                environment: &environment,
                node,
                role: "search",
                zone: Some("a"),
                plane: "search".into(),
                revision: "test".into(),
                mode: "datastore",
                engines: vec!["tantivy".into()],
                admission: "ready",
                blocking: vec![],
                used: 1,
                largest: Some(1),
                free: Some(9),
                group: None,
                lists: vec![],
                boot: uuid::Uuid::new_v4(),
                stale_after: 60.0,
            }
            .publish(&pool, Some(&[observation]))
            .await
            .unwrap();
        }
    };

    // No search Server lives: nothing could answer.
    assert_eq!(activate().await, Activation::Waits);
    complete().await;
    assert_eq!(active().await.as_deref(), Some("first"));
    // The search Servers read from the wait what they have to open, and it
    // makes none of them unready.
    let scopes = warmer::scopes(&pool, 0).await.unwrap();
    let mine = scopes.iter().find(|s| s.id == collection).unwrap();
    let target = |v: &str| mine.targets.iter().find(|t| t.serving && t.version == v);
    assert!(target(&fleet.version).unwrap().waiting);
    assert!(!target("first").unwrap().waiting);

    report("one", "open").await;
    report("two", "hydrating").await;
    complete().await;
    assert_eq!(active().await.as_deref(), Some("first"));
    report("two", "open").await;
    complete().await;
    assert_eq!(active().await.as_deref(), Some(fleet.version.as_str()));
    assert!(store::waiting(&pool, &fleet.tenant)
        .await
        .unwrap()
        .is_empty());
    // Search Servers with every index are enough while a first list replaces
    // them.
    let new = list::List::parse("new: a=https://a:1").unwrap();
    for whole in [true, false] {
        let replaced = store::Gate {
            whole,
            lists: vec![new.to_report()],
            ..gate(2)
        };
        let holders = replaced.holders(&pool, &fleet.tenant, &fleet.version, &fleet.artifact);
        assert_eq!(holders.await.unwrap().covered, whole);
    }
    let live = gate(2).live(&pool).await.unwrap();
    let warnings = report::warnings(Some(3), &live);
    assert!(
        warnings[0].starts_with("2 of 3 search Servers report"),
        "{warnings:?}"
    );
    assert!(warnings[1].contains("are in a,"), "{warnings:?}");

    // A lost search Server stops nothing. Another version in use ends a wait.
    for sql in [
        "UPDATE index_versions SET active=false WHERE tenant_id=$1",
        "UPDATE index_versions SET active=true WHERE tenant_id=$1 AND id='first'",
    ] {
        let done = sqlx::query(sql).bind(&fleet.tenant).execute(&pool).await;
        assert!(done.unwrap().rows_affected() > 0);
    }
    report("one", "hydrating").await;
    assert_eq!(activate().await, Activation::Waits);
    sqlx::query("UPDATE retrieval_node_snapshots SET residency_confirmed_at=now()-interval '1 hour' WHERE environment_id=$1 AND node_id='one'")
        .bind(&fleet.tenant)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE index_versions SET active=false WHERE tenant_id=$1 AND id='first'")
        .bind(&fleet.tenant)
        .execute(&pool)
        .await
        .unwrap();
    complete().await;
    assert_eq!(active().await, None);
    assert!(store::waiting(&pool, &fleet.tenant)
        .await
        .unwrap()
        .is_empty());
    // A version that can no longer become active stops waiting and says why.
    let wait = || async {
        let asked = retrieval(2)
            .activate_collection_index_cas(&collection, &fleet.version, None)
            .await;
        asked.unwrap()
    };
    report("two", "hydrating").await;
    assert_eq!(wait().await, Activation::Waits);
    let verified = |yes: bool| {
        let (pool, tenant) = (pool.clone(), fleet.tenant.clone());
        async move {
            let sql = "UPDATE index_artifacts SET state=$2 WHERE tenant_id=$1";
            let state = if yes { "verified" } else { "failed" };
            sqlx::query(sql)
                .bind(tenant)
                .bind(state)
                .execute(&pool)
                .await
                .unwrap();
        }
    };
    verified(false).await;
    complete().await;
    report("two", "open").await;
    complete().await;
    let ended = store::waiting(&pool, &fleet.tenant).await.unwrap();
    let why = ended[0].ended_because.as_deref().unwrap();
    assert!(why.contains("not verified"), "{why}");
    assert!(gate(0).waits(&pool).await.unwrap().is_empty());
    assert_eq!(active().await, None);
    let scopes = warmer::scopes(&pool, 0).await.unwrap();
    let mine = scopes.iter().find(|s| s.id == collection).unwrap();
    assert!(mine.targets.iter().all(|t| !t.waiting));

    // The next request for it starts again.
    verified(true).await;
    report("two", "hydrating").await;
    assert_eq!(wait().await, Activation::Waits);
    let again = store::waiting(&pool, &fleet.tenant).await.unwrap();
    assert!(again[0].ended_because.is_none());
    report("two", "open").await;
    assert_eq!(wait().await, Activation::Active);
}

/// A live search Server as the table shows it.
fn live_server(group: Option<&str>, list: Option<&list::List>) -> LiveRow {
    LiveRow {
        node_id: "node".into(),
        zone: None,
        ready: true,
        group: group.map(str::to_owned),
        lists: list.iter().map(|list| list.to_report().id()).collect(),
        bytes: 0,
        largest: None,
        free: None,
    }
}

/// A new Server can be refused for a while, by each search Server separately.
/// It is not ready until every one of them has answered, one answer in a group
/// is not enough, and a later loss does not make it unready.
#[tokio::test]
async fn a_new_server_is_ready_once_the_search_servers_have_answered() {
    let (dir, pki, state) = (
        tempfile::tempdir().unwrap(),
        RunPki::generate(),
        state().await,
    );
    let files = files(dir.path(), "node", &pki, pki.leaf(LeafFault::None));
    // Two ports on which nothing listens yet.
    let ports: Vec<_> = (0..2)
        .map(|_| std::net::TcpListener::bind("127.0.0.1:0").unwrap())
        .collect();
    let addrs: Vec<_> = ports.iter().map(|p| p.local_addr().unwrap()).collect();
    drop(ports);
    let origins: Vec<_> = addrs.iter().map(|addr| format!("https://{addr}")).collect();
    let listen_on = |addr, disk: &str| {
        let listener = Listener {
            addr,
            client: "127.0.0.1".try_into().unwrap(),
            files: files.clone(),
            group: None,
        };
        let (state, held) = (&state, nothing_held(&dir.path().join(disk)));
        async move {
            let (_, server) = listen(state, &listener, held, 4, std::future::pending::<()>)
                .await
                .unwrap();
            (addr, tokio::spawn(server))
        }
    };
    let first = listen_on(addrs[0], "l1").await;
    let readiness = Arc::new(DatastoreReadiness::default());
    let asking = Arc::new(servers(&files, &[&origins[0], &origins[1]]));
    let wait = {
        let readiness = Arc::clone(&readiness);
        tokio::spawn(async move {
            let live = || std::future::ready(Ok(vec![live_server(None, None)]));
            first_answers(asking, live, &readiness, Duration::from_secs(30)).await
        })
    };
    let named = "the search Servers that hold every index";
    while !wait.is_finished()
        && !readiness
            .search_wait()
            .is_some_and(|why| why.contains(named))
    {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!readiness.admits(), "one of two has answered");

    let second = listen_on(addrs[1], "l2").await;
    assert!(wait.await.unwrap().is_empty());
    assert!(readiness.admits());
    assert_eq!(readiness.search_wait(), None);

    for (_, server) in [first, second] {
        server.abort();
        assert!(server.await.unwrap_err().is_cancelled());
    }
    assert!(readiness.admits());
}

/// A group that never answers holds a Server back only for the given time, and
/// a group without a live search Server does not hold it back at all.
#[tokio::test]
async fn a_silent_group_holds_a_new_server_back_only_for_the_given_time() {
    let (dir, pki) = (tempfile::tempdir().unwrap(), RunPki::generate());
    let files = files(dir.path(), "node", &pki, pki.leaf(LeafFault::None));
    let list = list::List::parse("l: a=https://a:1; b=https://b:1").unwrap();
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap();
    let origin = format!("https://{closed}");
    let asking = Arc::new(divided(&files, &[&origin, &origin], vec![list.clone()]));
    let readiness = DatastoreReadiness::default();
    let live = || std::future::ready(Ok(vec![live_server(Some("b"), Some(&list))]));
    // Longer than the client's connection timeout of 2 s: Windows reports a
    // refused connection only after about that long.
    let wait = Duration::from_secs(5);
    let started = std::time::Instant::now();
    let silent = first_answers(Arc::clone(&asking), live, &readiness, wait).await;
    assert!(started.elapsed() >= wait);
    assert!(readiness.admits());
    let [one] = silent.as_slice() else {
        panic!("{silent:?}");
    };
    assert_eq!(
        (&one.group, &one.server),
        (&"search group b".to_owned(), &origin)
    );
    assert!(one.why.starts_with("Unavailable"), "{}", one.why);

    let none = || std::future::ready(Ok(Vec::new()));
    let started = std::time::Instant::now();
    let silent = first_answers(asking, none, &readiness, Duration::from_secs(30)).await;
    assert!(silent.is_empty() && readiness.admits());
    assert!(started.elapsed() < Duration::from_secs(5));
}
