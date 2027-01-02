// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::{body_budget::Budget, config::AuthMode, state::AppState};
use sha2::{Digest, Sha256};
use std::{
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
    time::Duration,
};

struct Store {
    backend: &'static str,
    data: Vec<u8>,
    reads: AtomicUsize,
    gate: Semaphore,
}

#[async_trait::async_trait]
impl SourceStore for Store {
    async fn read_to(
        &self,
        key: &SourceKey,
        _: u64,
        sink: &mut dyn SourceReceiver,
    ) -> SourceReadResult {
        assert_eq!(key.tenant, "sample");
        self.reads.fetch_add(1, Relaxed);
        self.gate.acquire().await.unwrap().forget();
        for (i, bytes) in self.data.chunks(SOURCE_WINDOW).enumerate() {
            sink.receive((i * SOURCE_WINDOW) as u64, bytes.to_vec())
                .await?;
        }
        Ok(())
    }
    async fn put(&self, _: &SourceKey, _: &str, _: &[u8]) -> munarium_core::Result<String> {
        unreachable!()
    }
    async fn get(&self, _: &SourceKey) -> munarium_core::Result<Vec<u8>> {
        unreachable!()
    }
    async fn exists(&self, _: &SourceKey) -> munarium_core::Result<bool> {
        unreachable!()
    }
    async fn delete(&self, _: &SourceKey) -> munarium_core::Result<()> {
        unreachable!()
    }
    fn backend_id(&self) -> &'static str {
        self.backend
    }
}

async fn fixture(
    backend: &'static str,
    data: Vec<u8>,
    permits: usize,
    disk: usize,
) -> (AppState, Arc<Store>) {
    let config = crate::providers_api::usage_tests::test_config(None, AuthMode::Disabled, false);
    let mut state = Arc::into_inner(AppState::new(config).await.unwrap()).unwrap();
    let store = Arc::new(Store {
        backend,
        data,
        reads: 0.into(),
        gate: Semaphore::new(permits),
    });
    state.set_test_sources(store.clone());
    state.download_disk = Budget::disk(Some(&disk.to_string())).unwrap();
    (state, store)
}

fn input<'a>(state: &'a AppState, data: &[u8]) -> StageInput<'a> {
    StageInput {
        state,
        key: SourceKey::new(
            "sample",
            "evidence/table",
            &hex::encode(Sha256::digest(data)),
        )
        .unwrap(),
        bytes: data.len() as u64,
        deadline: Instant::now() + Duration::from_secs(30),
    }
}

fn charged(state: &AppState, bytes: u64) {
    assert_eq!(state.download_disk.current.load(Relaxed), bytes);
    assert_eq!(state.download_disk.build_bytes.load(Relaxed), bytes);
}

#[derive(Default)]
struct Output(Vec<u8>);
#[async_trait::async_trait]
impl SourceReceiver for Output {
    async fn receive(&mut self, offset: u64, bytes: Vec<u8>) -> munarium_core::Result<()> {
        assert_eq!(offset, self.0.len() as u64);
        assert!(bytes.len() <= SOURCE_WINDOW);
        self.0.extend(bytes);
        Ok(())
    }
}

#[tokio::test]
async fn postgres_is_verified_once_before_readiness_then_replayed_from_disk() {
    let (state, store) =
        fixture("pg", vec![3; SOURCE_WINDOW + 1], 1, 2 * (SOURCE_WINDOW + 1)).await;
    let prepared = prepare(input(&state, &store.data)).await.unwrap();
    assert_eq!(store.reads.load(Relaxed), 1);
    charged(&state, store.data.len() as u64);
    assert!(matches!(
        prepare(input(&state, b"x")).await,
        Err(SourceReadError::Busy)
    ));
    drop(state.download_disk.reserve(store.data.len()).unwrap());
    let mut out = Output::default();
    prepared.read_to(&mut out).await.unwrap();
    assert_eq!(out.0, store.data);
    assert_eq!(store.reads.load(Relaxed), 1);
    charged(&state, 0);
}

#[tokio::test]
async fn both_paths_reject_short_or_changed_sources_before_releasing_the_tail() {
    for backend in ["pg", "s3"] {
        let (state, store) =
            fixture(backend, vec![3; SOURCE_WINDOW + 1], 2, 4 * SOURCE_WINDOW).await;
        for (count, len) in [SOURCE_WINDOW + 1, SOURCE_WINDOW + 2]
            .into_iter()
            .enumerate()
        {
            let mut request = input(&state, &store.data);
            if count == 0 {
                request.key.content_hash = hex::encode(Sha256::digest(b"wrong"));
            }
            request.bytes = len as u64;
            let result = prepare(request).await;
            if backend == "pg" {
                assert!(matches!(result, Err(SourceReadError::Integrity)));
            } else {
                charged(&state, 0);
                assert_eq!(store.reads.load(Relaxed), count);
                let mut out = Output::default();
                assert!(matches!(
                    result.unwrap().read_to(&mut out).await,
                    Err(SourceReadError::Integrity)
                ));
                assert_eq!(out.0.len(), SOURCE_WINDOW);
            }
            charged(&state, 0);
        }
    }
}

#[tokio::test]
async fn file_changes_after_preparation_never_complete_an_upload() {
    let (state, store) = fixture("pg", vec![1; SOURCE_WINDOW + 1], 2, 4 * SOURCE_WINDOW).await;
    for grow in [true, false] {
        let mut prepared = prepare(input(&state, &store.data)).await.unwrap();
        let Source::Disk(file) = &mut prepared.source else {
            panic!()
        };
        if grow {
            file.file.set_len(store.data.len() as u64 + 1).unwrap();
        } else {
            file.file.rewind().unwrap();
            file.file.write_all(&[2]).unwrap();
        }
        let mut out = Output::default();
        assert!(matches!(
            prepared.read_to(&mut out).await,
            Err(SourceReadError::Integrity)
        ));
        assert!(out.0.len() < store.data.len());
        charged(&state, 0);
    }
}

#[tokio::test]
async fn waiting_and_cancelled_reads_release_space_and_only_two_enter_the_store() {
    let (state, store) = fixture("pg", vec![1], 0, 8).await;
    let reads = Semaphore::new(READS);
    let start = || prepare_with(input(&state, &[1]), &reads);
    let mut first = Box::pin(start());
    let mut second = Box::pin(start());
    let mut third = Box::pin(start());
    tokio::select! {
        _ = &mut first => panic!(),
        _ = &mut second => panic!(),
        _ = async {while store.reads.load(Relaxed) < 2 {tokio::task::yield_now().await}} => {}
    }
    tokio::select! { biased; _ = &mut third => panic!(), _ = std::future::ready(()) => {} }
    charged(&state, 3);
    let mut soon = input(&state, &[1]);
    soon.deadline = Instant::now() + Duration::from_millis(10);
    assert!(matches!(
        prepare_with(soon, &reads).await,
        Err(SourceReadError::StageTimeout)
    ));
    assert_eq!(store.reads.load(Relaxed), 2);
    charged(&state, 3);
    store.gate.add_permits(3);
    let staged = first.await.unwrap();
    let another = third.await.unwrap();
    assert_eq!(store.reads.load(Relaxed), 3);
    drop((staged, another, second));
    charged(&state, 0);
    assert_eq!(reads.available_permits(), 2);
    let mut late = input(&state, &[1]);
    late.deadline = Instant::now();
    assert!(matches!(
        prepare_with(late, &reads).await,
        Err(SourceReadError::StageTimeout)
    ));
    assert_eq!(store.reads.load(Relaxed), 3);
}

#[tokio::test]
async fn cancelled_blocking_work_keeps_both_charges_until_the_file_closes() {
    let (state, store) = fixture("pg", vec![1], 1, 2).await;
    let prepared = prepare(input(&state, &store.data)).await.unwrap();
    let Source::Disk(file) = prepared.source else {
        panic!()
    };
    let (started, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let job = tokio::spawn(file.update(move |_| {
        started.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(30)).unwrap();
        Ok(())
    }));
    ready.await.unwrap();
    job.abort();
    assert!(matches!(job.await, Err(e) if e.is_cancelled()));
    charged(&state, 1);
    release.send(()).unwrap();
    tokio::time::timeout(Duration::from_secs(30), async {
        while state.download_disk.current.load(Relaxed) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    charged(&state, 0);
}

#[tokio::test]
async fn a_refusing_sender_closes_the_file_and_an_object_is_deferred() {
    struct Closed;
    #[async_trait::async_trait]
    impl SourceReceiver for Closed {
        async fn receive(&mut self, _: u64, _: Vec<u8>) -> munarium_core::Result<()> {
            Err(KernelError::Storage("closed".into()))
        }
    }
    for backend in ["pg", "s3"] {
        let (state, store) = fixture(backend, vec![1], 1, 2).await;
        let prepared = prepare(input(&state, &store.data)).await.unwrap();
        assert_eq!(store.reads.load(Relaxed), usize::from(backend == "pg"));
        assert!(matches!(
            prepared.read_to(&mut Closed).await,
            Err(SourceReadError::Store(_))
        ));
        assert_eq!(store.reads.load(Relaxed), 1);
        charged(&state, 0);
    }
}
