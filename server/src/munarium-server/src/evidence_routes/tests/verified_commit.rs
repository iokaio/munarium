// SPDX-License-Identifier: Apache-2.0
//! Commit must recheck stored bytes even after a successful grant upload.
use super::{manifest, sha, state};
use crate::{
    body_budget::Budget,
    error::ApiError,
    evidence_api::{op_commit, op_put_bytes, op_seal},
    state::AppState,
};
use munarium_access::AccessCtx;
use munarium_core::{
    evidence::EvidenceState,
    sources::{SourceDigest, SourceKey, SourceStore, SOURCE_WINDOW},
    KernelError, Result,
};
use std::sync::{atomic::Ordering::Relaxed, Arc};

async fn upload(
    store: Arc<dyn SourceStore>,
    bytes: &[u8],
) -> (AppState, AccessCtx, String, SourceKey) {
    let mut state = Arc::into_inner(state().await).unwrap();
    state.set_test_sources(store);
    let access = AccessCtx::unrestricted("matrix", "tenant-default");
    let mut m = manifest(2, &["fin"]);
    m["bytes_len"] = bytes.len().into();
    m["artifact_hash"] = sha(bytes).into();
    let seal = op_seal(&state, &access, &m, None).await.unwrap();
    let id = seal.evidence_id;
    op_put_bytes(
        &state,
        &access,
        &id,
        &seal.grant.unwrap().grant_id,
        bytes::Bytes::copy_from_slice(bytes),
    )
    .await
    .unwrap();
    let artifact = state
        .evidence()
        .get(&access.tenant_id, &id)
        .await
        .unwrap()
        .unwrap();
    let key = SourceKey::new(&access.tenant_id, &artifact.blob_path, &sha(bytes)[7..]).unwrap();
    // Measure the commit separately from the upload.
    state.memory = Budget::new(None, None).unwrap();
    (state, access, id, key)
}

async fn still_pending(state: &AppState, access: &AccessCtx, id: &str) {
    assert_eq!(state.memory.current.load(Relaxed), 0);
    let row = state
        .evidence()
        .get(&access.tenant_id, id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.state, EvidenceState::Pending);
    assert!(row.committed_at.is_none());
}

async fn check_store(store: Arc<dyn SourceStore>) {
    super::staged_write::check_store(store.as_ref()).await;
    interruption_and_retry(store.clone()).await;
    for n in [0, SOURCE_WINDOW, 2 * SOURCE_WINDOW + 7] {
        let data = vec![7; n];
        let (st, access, id, key) = upload(store.clone(), &data).await;
        store.delete(&key).await.unwrap();
        let Err(ApiError::Custom(error)) = op_commit(&st, &access, &id).await else {
            panic!("missing upload must leave evidence pending");
        };
        assert_eq!(error.slug, "evidence-not-committed");
        assert_eq!(error.status, 409);
        still_pending(&st, &access, &id).await;

        for invalid in [vec![7; n + 1], vec![7; n.saturating_sub(1)], vec![8; n]] {
            if invalid == data {
                continue;
            }
            store.put(&key, "text/csv", &invalid).await.unwrap();
            let Err(ApiError::Custom(error)) = op_commit(&st, &access, &id).await else {
                panic!("changed bytes must leave evidence pending");
            };
            assert_eq!(error.slug, "evidence-hash-mismatch");
            assert_eq!(error.status, 409);
            assert!(error.detail.contains(if invalid.len() == n {
                "artifact_hash mismatch"
            } else {
                "bytes_len"
            }));
            still_pending(&st, &access, &id).await;
        }

        store.put(&key, "text/csv", &data).await.unwrap();
        assert!(op_commit(&st, &access, &id).await.unwrap().committed);
        assert!(!op_commit(&st, &access, &id).await.unwrap().committed);
        assert_eq!(st.memory.current.load(Relaxed), 0);
        assert!(st.memory.peak.load(Relaxed) <= SOURCE_WINDOW as u64);
        store.delete(&key).await.unwrap();
    }
}

#[tokio::test]
async fn memory() {
    check_store(Arc::new(munarium_store_mem::MemSourceStore::new())).await;
}

#[tokio::test]
async fn local_objects() {
    let dir = tempfile::tempdir().unwrap();
    let store =
        munarium_store_objects::ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap();
    check_store(Arc::new(store)).await;
}

#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn postgres() {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("disposable PostgreSQL");
    let pg = munarium_store_pg::PgStore::connect(&url, "tenant-default")
        .await
        .unwrap();
    check_store(Arc::new(munarium_store_pg::PgSourceStore::new(
        pg.pool().clone(),
    )))
    .await;
}

// Interrupt the second read only. The stored object remains available for retry.
#[derive(Clone, Copy)]
enum Fault {
    Short,
    Long,
    Total,
    Changed,
    Io,
    Pause,
}

struct Windows {
    inner: Arc<dyn SourceStore>,
    peak: std::sync::atomic::AtomicUsize,
    gets: std::sync::atomic::AtomicUsize,
    digests: std::sync::atomic::AtomicUsize,
    fault: std::sync::Mutex<Option<Fault>>,
    reads: std::sync::Mutex<Vec<u64>>,
    paused: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl SourceStore for Windows {
    async fn put(&self, key: &SourceKey, media_type: &str, data: &[u8]) -> Result<String> {
        self.inner.put(key, media_type, data).await
    }

    async fn get(&self, _: &SourceKey) -> Result<Vec<u8>> {
        self.gets.fetch_add(1, Relaxed);
        Err(KernelError::Storage("whole-object read refused".into()))
    }

    async fn digest(&self, key: &SourceKey) -> Result<SourceDigest> {
        if self.fault.lock().unwrap().is_some() {
            return munarium_core::sources::digest_windows(self, key).await;
        }
        self.digests.fetch_add(1, Relaxed);
        self.inner.digest(key).await
    }

    async fn read_window(&self, key: &SourceKey, offset: u64) -> Result<(u64, Vec<u8>)> {
        self.reads.lock().unwrap().push(offset);
        let (total, mut data) = self.inner.read_window(key, offset).await?;
        self.peak.fetch_max(data.len(), Relaxed);
        if offset == SOURCE_WINDOW as u64 {
            let fault = self.fault.lock().unwrap().take();
            match fault {
                Some(Fault::Short) => {
                    data.pop();
                }
                Some(Fault::Long) => data.push(0),
                Some(Fault::Total) => return Ok((total + 1, data)),
                Some(Fault::Changed) => data[0] ^= 1,
                Some(Fault::Io) => return Err(KernelError::Storage("read failed".into())),
                Some(Fault::Pause) => {
                    self.paused.notify_one();
                    std::future::pending::<()>().await;
                }
                None => {}
            }
        }
        Ok((total, data))
    }

    async fn exists(&self, key: &SourceKey) -> Result<bool> {
        self.inner.exists(key).await
    }

    async fn delete(&self, key: &SourceKey) -> Result<()> {
        self.inner.delete(key).await
    }

    fn backend_id(&self) -> &'static str {
        "mem"
    }
}

async fn interruption_and_retry(inner: Arc<dyn SourceStore>) {
    let store = Arc::new(Windows {
        inner,
        peak: Default::default(),
        gets: Default::default(),
        digests: Default::default(),
        fault: Default::default(),
        reads: Default::default(),
        paused: Default::default(),
    });
    let bytes = vec![3; SOURCE_WINDOW + 9];
    let (st, access, id, key) = upload(store.clone(), &bytes).await;
    for fault in [
        Fault::Short,
        Fault::Long,
        Fault::Total,
        Fault::Changed,
        Fault::Io,
        Fault::Pause,
    ] {
        *store.fault.lock().unwrap() = Some(fault);
        let commit = op_commit(&st, &access, &id);
        match fault {
            Fault::Pause => {
                // Keep the future alive while inspecting its reservation.
                tokio::pin!(commit);
                tokio::select! {
                    _ = store.paused.notified() => {
                        assert_eq!(st.memory.current.load(Relaxed), SOURCE_WINDOW as u64);
                    }
                    _ = &mut commit => panic!("commit completed before the last window arrived"),
                }
            }
            Fault::Io => assert!(matches!(
                commit.await,
                Err(ApiError::Mesh(KernelError::Storage(_)))
            )),
            _ => {
                let Err(ApiError::Custom(e)) = commit.await else {
                    panic!(
                        "expected a mismatch from the second window, whole reads = {}",
                        store.gets.load(Relaxed)
                    )
                };
                assert_eq!(e.slug, "evidence-hash-mismatch");
            }
        }
        assert_eq!(store.gets.load(Relaxed), 0);
        assert_eq!(
            std::mem::take(&mut *store.reads.lock().unwrap()),
            [0, SOURCE_WINDOW as u64]
        );
        still_pending(&st, &access, &id).await;
    }
    assert!(op_commit(&st, &access, &id).await.unwrap().committed);
    assert!(!op_commit(&st, &access, &id).await.unwrap().committed);
    assert_eq!(store.gets.load(Relaxed), 0);
    assert!(
        store.reads.lock().unwrap().is_empty(),
        "commit repeated window requests instead of using the store digest"
    );
    assert_eq!(store.digests.load(Relaxed), 2);
    assert_eq!(store.peak.load(Relaxed), SOURCE_WINDOW);
    store.delete(&key).await.unwrap();
    assert_eq!(st.memory.peak.load(Relaxed), SOURCE_WINDOW as u64);
    assert_eq!(st.memory.current.load(Relaxed), 0);
}
