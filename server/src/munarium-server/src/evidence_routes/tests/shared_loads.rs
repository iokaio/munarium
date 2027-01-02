// SPDX-License-Identifier: Apache-2.0
//! Loads of evidence tables that several readers share.
use super::*;
use crate::body_budget::Budget;
use crate::evidence_tables::{EvidenceTable, EvidenceTables};
use munarium_core::evidence::{
    EvidenceAccess, EvidenceArtifact, EvidenceGrant, EvidenceManifest, EvidenceStore, SealOutcome,
};
use munarium_core::sources::{SourceKey, SourceStore};
use munarium_core::{KernelError, Result};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use tokio::sync::Semaphore;
use tokio::time::{sleep, timeout, Duration};

const MIB: usize = 1024 * 1024;
const LIMIT: Duration = Duration::from_secs(60);

/// Holds reads of `held` paths until a permit arrives, and counts all reads.
struct Gate {
    inner: Arc<dyn SourceStore>,
    held: &'static str,
    open: Semaphore,
    reads: AtomicUsize,
    returned: AtomicBool,
    fail: AtomicBool,
}

impl Gate {
    fn new(inner: Arc<dyn SourceStore>, held: &'static str) -> Arc<Self> {
        Arc::new(Self {
            inner,
            held,
            open: Semaphore::new(0),
            reads: AtomicUsize::new(0),
            returned: AtomicBool::new(false),
            fail: AtomicBool::new(false),
        })
    }

    async fn reading(&self, count: usize) {
        timeout(LIMIT, async {
            while self.reads.load(SeqCst) < count {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the store is read");
    }
}

#[async_trait::async_trait]
impl SourceStore for Gate {
    async fn put(&self, key: &SourceKey, media_type: &str, bytes: &[u8]) -> Result<String> {
        self.inner.put(key, media_type, bytes).await
    }
    async fn get(&self, key: &SourceKey) -> Result<Vec<u8>> {
        self.reads.fetch_add(1, SeqCst);
        if key.path.ends_with(self.held) {
            self.open.acquire().await.unwrap().forget();
        }
        if self.fail.load(SeqCst) {
            return Err(KernelError::Storage("the disk is away".into()));
        }
        let bytes = self.inner.get(key).await;
        self.returned.store(true, SeqCst);
        bytes
    }
    async fn delete(&self, key: &SourceKey) -> Result<()> {
        self.inner.delete(key).await
    }
    async fn exists(&self, key: &SourceKey) -> Result<bool> {
        self.inner.exists(key).await
    }
    fn backend_id(&self) -> &'static str {
        self.inner.backend_id()
    }
}

struct Fixture {
    gate: Arc<Gate>,
    store: Arc<dyn SourceStore>,
    memory: Arc<Budget>,
    tables: Arc<EvidenceTables>,
}

impl Fixture {
    fn new(cache: usize, memory: usize) -> Self {
        let gate = Gate::new(
            Arc::new(munarium_store_mem::MemSourceStore::default()),
            "held",
        );
        Self {
            store: gate.clone(),
            gate,
            memory: Budget::new(None, Some(&memory.to_string())).unwrap(),
            tables: EvidenceTables::new(cache),
        }
    }

    async fn stored(&self, name: &str, bytes: &[u8]) -> (SourceKey, EvidenceManifest) {
        let mut value = manifest(0, &[]);
        value["artifact_hash"] = sha(bytes).into();
        value["bytes_len"] = bytes.len().into();
        let manifest: EvidenceManifest = serde_json::from_value(value).unwrap();
        let hash = manifest.artifact_hash.trim_start_matches("sha256:");
        let key = SourceKey::new("tenant-default", &format!("evidence/{name}"), hash).unwrap();
        self.store.put(&key, "text/csv", bytes).await.unwrap();
        (key, manifest)
    }

    fn read(
        &self,
        (key, manifest): &(SourceKey, EvidenceManifest),
    ) -> tokio::task::JoinHandle<std::result::Result<Arc<EvidenceTable>, crate::error::ApiError>>
    {
        let read = self
            .tables
            .enter(
                &self.store,
                &self.memory,
                key.clone(),
                manifest,
                false,
                None,
            )
            .map_err(crate::error::ApiError::Custom);
        tokio::spawn(async move { read?.table().await })
    }

    fn held_memory(&self) -> u64 {
        self.memory.current.load(SeqCst)
    }

    async fn settled(&self) {
        timeout(LIMIT, async {
            while self.held_memory() != 0 {
                sleep(Duration::from_millis(1)).await;
            }
        })
        .await
        .expect("the load returns its memory");
    }
}

fn csv(bytes: usize) -> Vec<u8> {
    let mut text = b"region,amount\n".to_vec();
    while text.len() < bytes {
        text.extend_from_slice(b"EMEA,2770001.00\n");
    }
    text
}

async fn done<T>(task: tokio::task::JoinHandle<T>) -> T {
    timeout(LIMIT, task).await.expect("finishes").unwrap()
}

#[tokio::test]
async fn another_table_is_served_while_one_load_waits() {
    let f = Fixture::new(64 * MIB, 64 * MIB);
    let slow = f.stored("held", b"region,amount\na,1\n").await;
    let other = f.stored("other", CSV.as_bytes()).await;
    let waiting = f.read(&slow);
    f.gate.reading(1).await;
    assert_eq!(done(f.read(&other)).await.unwrap().total(), 2);
    assert!(!waiting.is_finished());
    f.gate.open.add_permits(1);
    assert_eq!(done(waiting).await.unwrap().total(), 1);
    assert_eq!(f.tables.occupancy().0, 2);
}

#[tokio::test]
async fn readers_of_one_table_share_its_read_and_its_memory() {
    let f = Fixture::new(64 * MIB, 20 * MIB);
    let table = f.stored("held", &csv(8 * MIB)).await;
    let mut readers: Vec<_> = (0..20).map(|_| f.read(&table)).collect();
    f.gate.reading(1).await;
    assert_eq!(f.held_memory(), 2 * table.1.bytes_len as u64);
    // The reader who started the load leaves. The others keep it.
    let first = readers.remove(0);
    first.abort();
    assert!(first.await.err().unwrap().is_cancelled());
    f.gate.open.add_permits(1);
    for reader in readers {
        assert!(done(reader).await.unwrap().total() > 500_000);
    }
    assert_eq!(f.gate.reads.load(SeqCst), 1);
    f.settled().await;
    assert_eq!(f.tables.occupancy().0, 1);
    done(f.read(&table)).await.unwrap();
    assert_eq!(f.gate.reads.load(SeqCst), 1, "kept");
}

#[tokio::test]
async fn a_load_ends_when_its_last_reader_leaves() {
    let f = Fixture::new(64 * MIB, 20 * MIB);
    let table = f.stored("held", &csv(8 * MIB)).await;
    for reads in 1..=2 {
        let readers = [f.read(&table), f.read(&table)];
        f.gate.reading(reads).await;
        for reader in readers {
            reader.abort();
        }
        f.settled().await;
    }
    f.gate.open.add_permits(1);
    done(f.read(&table)).await.unwrap();
}

#[tokio::test]
async fn full_memory_refuses_a_load_but_not_a_reader_who_joins() {
    let f = Fixture::new(0, 20 * MIB);
    let held = f.stored("held", &csv(8 * MIB)).await;
    let other = f.stored("other", &csv(8 * MIB)).await;
    let readers = [f.read(&held), f.read(&held)];
    f.gate.reading(1).await;
    let refused = done(f.read(&other)).await.err().unwrap();
    assert!(format!("{refused:?}").contains("overloaded"), "{refused:?}");
    f.gate.open.add_permits(1);
    let mut tables = Vec::new();
    for reader in readers {
        tables.push(done(reader).await.unwrap());
    }
    // Nothing is kept, so the memory stays charged while a reader has it.
    assert_eq!(f.tables.occupancy(), (0, 0));
    assert_eq!(f.held_memory(), 2 * held.1.bytes_len as u64);
    drop(tables);
    assert_eq!(f.held_memory(), 0);
    done(f.read(&other)).await.unwrap();
}

#[tokio::test]
async fn a_purge_during_the_load_keeps_the_table_out() {
    let f = Fixture::new(64 * MIB, 64 * MIB);
    let table = f.stored("held", CSV.as_bytes()).await;
    let before = f.read(&table);
    f.gate.reading(1).await;
    f.tables.discard(&table.0);
    // A later reader does not meet the load that began before the purge.
    let after = f.read(&table);
    f.gate.reading(2).await;
    f.gate.open.add_permits(1);
    assert_eq!(done(before).await.unwrap().total(), 2);
    assert_eq!(f.tables.occupancy().0, 0);
    f.gate.open.add_permits(1);
    done(after).await.unwrap();
    assert_eq!(f.tables.occupancy().0, 1);
}

#[tokio::test]
async fn a_failed_load_answers_its_readers_and_is_not_remembered() {
    let f = Fixture::new(64 * MIB, 64 * MIB);
    let table = f.stored("held", CSV.as_bytes()).await;
    f.gate.fail.store(true, SeqCst);
    let readers = [f.read(&table), f.read(&table)];
    f.gate.reading(1).await;
    f.gate.open.add_permits(1);
    for reader in readers {
        let error = done(reader).await.err().unwrap();
        assert!(format!("{error:?}").contains("the disk is away"));
    }
    f.gate.fail.store(false, SeqCst);
    f.gate.open.add_permits(1);
    assert_eq!(done(f.read(&table)).await.unwrap().total(), 2);
    assert_eq!(f.gate.reads.load(SeqCst), 2);
    // Bytes that are not the sealed ones reach nobody.
    let mut altered = f.stored("altered", CSV.as_bytes()).await;
    altered.1.artifact_hash = sha(b"something else");
    let error = done(f.read(&altered)).await.err().unwrap();
    assert!(format!("{error:?}").contains("evidence-hash-mismatch"));
}

#[tokio::test]
async fn the_evidence_cache_keeps_tables_within_its_bytes() {
    let f = Fixture::new(10 * MIB, 64 * MIB);
    // Twenty small tables stay, where sixteen were the most before.
    for n in 0..20 {
        let small = f.stored(&format!("small-{n}"), CSV.as_bytes()).await;
        done(f.read(&small)).await.unwrap();
    }
    assert_eq!(f.tables.occupancy().0, 20);
    for name in ["a", "b", "c"] {
        let large = f.stored(name, &csv(4 * MIB)).await;
        done(f.read(&large)).await.unwrap();
        assert!(f.tables.occupancy().1 <= 10 * MIB);
    }
    assert_eq!(f.tables.occupancy().0, 2, "the two latest large tables");
}

/// The test runs on one thread, so other work proceeds only if verification
/// and parsing happen elsewhere.
#[tokio::test]
async fn other_requests_proceed_while_a_table_is_parsed() {
    let f = Fixture::new(64 * MIB, 64 * MIB);
    let table = f.stored("large", &csv(16 * MIB)).await;
    let reader = f.read(&table);
    let mut turns = 0;
    while !reader.is_finished() {
        if f.gate.returned.load(SeqCst) {
            turns += 1;
        }
        tokio::task::yield_now().await;
    }
    done(reader).await.unwrap();
    assert!(turns > 100, "{turns} turns while the table was verified");
}

/// Each reader is authorized and recorded for itself before it joins.
#[tokio::test]
async fn a_reader_without_the_right_learns_nothing_from_a_running_load() {
    let mut st = Arc::into_inner(AppState::new(test_config()).await.unwrap()).unwrap();
    let gate = Gate::new(st.source_store().clone(), "");
    gate.open.add_permits(1_000);
    st.set_test_sources(gate.clone());
    let st = Arc::new(st);
    let id = seal_inline(&st, 2, &["fin"]).await;
    let uri = format!("/v1/evidence/{id}/rows");
    let held = gate.open.forget_permits(1_000);
    assert!(held > 0);
    let reads = gate.reads.load(SeqCst);
    let ask = |level, compartment: &'static str| {
        let app = crate::rest::router(st.clone());
        let request = get(&uri, &evidence_token(level, &[compartment]));
        tokio::spawn(async move { app.oneshot(request).await.unwrap() })
    };
    let first = ask(5, "fin");
    gate.reading(reads + 1).await;
    let refused = done(ask(1, "hr")).await;
    assert_eq!(refused.status(), axum::http::StatusCode::FORBIDDEN);
    assert!(body_json(refused).await.get("rows").is_none());
    let second = ask(5, "fin");
    let outcomes = || async {
        let accesses = st.evidence().accesses("tenant-default", &id, 100);
        let all = accesses.await.unwrap();
        let count = |outcome: &str| all.iter().filter(|a| a.outcome == outcome).count();
        (count("ok"), count("denied"))
    };
    timeout(LIMIT, async {
        while outcomes().await != (2, 1) {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("every reader has its own record while the load still waits");
    assert!(!first.is_finished() && !second.is_finished());
    gate.open.add_permits(1);
    for reader in [first, second] {
        let response = done(reader).await;
        assert_eq!(response.status(), axum::http::StatusCode::OK);
        assert_eq!(body_json(response).await["total"], 2);
    }
    assert_eq!(gate.reads.load(SeqCst), reads + 1);
}

/// An evidence store that cannot write access records.
struct Unrecorded(Arc<dyn EvidenceStore>);

#[async_trait::async_trait]
impl EvidenceStore for Unrecorded {
    async fn register(
        &self,
        artifact: &EvidenceArtifact,
        grant: Option<&EvidenceGrant>,
    ) -> Result<SealOutcome> {
        self.0.register(artifact, grant).await
    }
    async fn get(&self, tenant: &str, id: &str) -> Result<Option<EvidenceArtifact>> {
        self.0.get(tenant, id).await
    }
    async fn find_by_domain_key(
        &self,
        tenant: &str,
        key: &str,
    ) -> Result<Option<EvidenceArtifact>> {
        self.0.find_by_domain_key(tenant, key).await
    }
    async fn commit(&self, tenant: &str, id: &str, at: &str) -> Result<bool> {
        self.0.commit(tenant, id, at).await
    }
    async fn consume_grant(
        &self,
        _: &str,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<Option<EvidenceGrant>> {
        unreachable!()
    }
    async fn record_access(&self, _: &EvidenceAccess) -> Result<()> {
        Err(KernelError::Storage("the disk is away".into()))
    }
    async fn accesses(&self, _: &str, _: &str, _: usize) -> Result<Vec<EvidenceAccess>> {
        unreachable!()
    }
    async fn purge_due(&self, _: &str, _: usize) -> Result<Vec<EvidenceArtifact>> {
        unreachable!()
    }
    async fn mark_purged(&self, _: &str, _: &str, _: &str) -> Result<bool> {
        unreachable!()
    }
    async fn set_legal_hold(&self, _: &str, _: &str, _: bool) -> Result<bool> {
        unreachable!()
    }
}

/// Nothing is read for a reader whose access cannot be recorded.
#[tokio::test]
async fn a_read_without_its_record_starts_no_load() {
    let mut st = Arc::into_inner(AppState::new(test_config()).await.unwrap()).unwrap();
    let gate = Gate::new(st.source_store().clone(), "nothing");
    st.set_test_sources(gate.clone());
    st.set_test_evidence(Arc::new(Unrecorded(st.evidence().clone())));
    let st = Arc::new(st);
    let id = seal_inline(&st, 2, &["fin"]).await;
    let reads = gate.reads.load(SeqCst);
    let request = get(
        &format!("/v1/evidence/{id}/rows"),
        &evidence_token(5, &["fin"]),
    );
    let response = crate::rest::router(st.clone())
        .oneshot(request)
        .await
        .unwrap();
    assert_eq!(response.status(), 500);
    sleep(Duration::from_millis(50)).await;
    assert_eq!(gate.reads.load(SeqCst), reads);
}

/// A page reserves its largest size. A full pool refuses it before the access
/// is recorded, or after the load if the table was not at hand.
#[tokio::test]
async fn a_full_pool_refuses_a_page_and_gives_everything_back() {
    let st = AppState::new(test_config()).await.unwrap();
    let text = format!(
        "region,amount\n{}",
        format!("{},1\n", "E".repeat(250)).repeat(10_000)
    );
    let mut value = manifest(2, &["fin"]);
    value["artifact_hash"] = sha(text.as_bytes()).into();
    value["bytes_len"] = text.len().into();
    let request = post_seal(
        &evidence_token(9, &["fin", "hr"]),
        seal_body(value, Some(text.as_bytes())),
    );
    let app = crate::rest::router(st.clone());
    let sealed = body_json(app.clone().oneshot(request).await.unwrap()).await;
    let id = sealed["evidence_id"].as_str().expect("sealed").to_owned();
    let held = || st.memory.current.load(SeqCst);
    let fill = |left: u64| {
        let bytes = st.memory.limit - held() - left;
        st.memory.reserve(bytes as usize).unwrap()
    };
    let page = || {
        let request = get(
            &format!("/v1/evidence/{id}/rows?limit=10000"),
            &evidence_token(5, &["fin"]),
        );
        let app = app.clone();
        async move { app.oneshot(request).await.unwrap() }
    };
    let recorded = || async {
        let accesses = st.evidence().accesses("tenant-default", &id, 100);
        accesses.await.unwrap().len()
    };
    timeout(LIMIT, async {
        while held() != 0 {
            sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the seal returns its memory");

    // Room for the load of the table, but not for the page.
    let busy = fill(2 * text.len() as u64);
    assert_eq!(page().await.status(), 503);
    assert_eq!(recorded().await, 1);
    drop(busy);
    let busy = fill(0);
    let refused = page().await;
    assert_eq!(refused.status(), 503);
    assert_eq!(refused.headers()["retry-after"], "1");
    assert_eq!(recorded().await, 1, "refused before the record");
    drop(busy);
    assert_eq!(held(), 0);

    let reply = page().await;
    assert_eq!(reply.status(), 200);
    let bytes = axum::body::to_bytes(reply.into_body(), usize::MAX)
        .await
        .unwrap();
    assert_eq!(held(), bytes.len() as u64, "one reply is counted once");
    assert_eq!(st.memory.above.load(SeqCst), 0);
    drop(bytes);
    assert_eq!(held(), 0);
}
