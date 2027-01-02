// SPDX-License-Identifier: Apache-2.0
//! Both sides over a real connection, with a sealed index on disk.
use std::collections::BTreeMap;
use std::ops::Range;
use std::path::Path;
use std::sync::Arc;

use munarium_core::retrieval::{ContentDemotionRule, LexicalQueryPlan, PreparedSearchQuery};
use munarium_core::KernelError;
use munarium_datastore::documents::{DocumentFacts, DocumentRestriction};
use munarium_datastore::hydrate::{CacheBudget, L1Cache, Residency};
use munarium_datastore::model::{Embedder, Metric, Normalization, VectorEngine, VectorKind};
use munarium_datastore::parts::{PartRef, FEATURE_BIT};
use munarium_datastore::shard::ShardWriter;
use munarium_datastore::store::LocalFileStore;
use munarium_datastore::verify::{Limits, ReaderCapabilities};
use munarium_datastore::{ArtifactCacheKey, PreparedChunk};
use munarium_retrieval::damage::{DamageGuard, DamageMode};
use munarium_retrieval::executor::L0Cache;
use munarium_retrieval::holders::{
    HeldIndexes, IndexHolders, IndexQuery, NamedArtifact, Unanswered,
};
use munarium_retrieval::mirror::LocalStoreFactory;
use sha2::Digest as _;

use super::*;
use crate::artifact_damage_tests::{plan, prepared, spec, Fleet};
use crate::datastore_serving::DatastoreParts;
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
    };
    let (addr, server) = listen(state, &listener, held, places, std::future::pending::<()>)
        .await
        .unwrap();
    tokio::spawn(server);
    format!("https://{addr}")
}

fn servers(files: &Files, origins: &[&String]) -> SearchServers {
    SearchServers::new(Calls {
        servers: origins.iter().map(|o| o.to_string()).collect(),
        files: files.clone(),
    })
}

fn nothing_held(dir: &Path) -> Arc<HeldIndexes> {
    let budget = CacheBudget::new(64 << 20, 32 << 20).unwrap();
    Arc::new(HeldIndexes {
        cache: Arc::new(L1Cache::new(dir, budget).unwrap()),
        l0: Arc::new(L0Cache::new(4)),
        reader: ReaderCapabilities::v1(),
        limits: Limits::default(),
    })
}

/// An index of four documents with vectors, verified in the cache of `held`.
/// Two documents are in a part that an earlier version was built with.
fn hold(held: &HeldIndexes, store: &Path, isolation_domain: &str) -> Vec<NamedArtifact> {
    let store = LocalFileStore::new(store).unwrap();
    let seal = |version: &str, numbers: Range<u32>, parts: Vec<PartRef>| {
        let (sealed, passages) = sealed(&store, numbers, parts);
        let key = ArtifactCacheKey::new(isolation_domain, version, sealed.clone());
        held.cache
            .hydrate(
                &key,
                &store,
                &held.reader,
                &held.limits,
                Residency::ServingRequired,
            )
            .unwrap();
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
    let received = wire::query(wire::question(&asked));
    assert_eq!(received.isolation_domain, asked.isolation_domain);
    assert_eq!(received.artifacts, asked.artifacts);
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
    let now = retrieval(2)
        .activate_collection_index_cas(&collection, &fleet.version, None)
        .await;
    assert_eq!(now.unwrap(), Activation::Active);
}
