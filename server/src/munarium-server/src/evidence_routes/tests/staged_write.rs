// SPDX-License-Identifier: Apache-2.0
use super::{manifest, sha, state, CSV};
use crate::{
    error::ApiError,
    evidence_api::{op_put_bytes, op_seal},
};
use bytes::Bytes;
use munarium_access::AccessCtx;
use munarium_core::{
    sources::{SourceKey, SourceStore, SourceWriteError},
    KernelError, Result,
};
use std::sync::{atomic::Ordering::Relaxed, Arc};

pub(super) async fn check_store(store: &dyn SourceStore) {
    let key = SourceKey::new(
        &uuid::Uuid::new_v4().to_string(),
        "evidence/stage",
        &sha(b"abcd")[7..],
    )
    .unwrap();
    store.put(&key, "text/plain", b"old").await.unwrap();
    let begin = || store.begin_write(&key, "text/plain", 4, 4);
    assert!(matches!(
        store.begin_write(&key, "text/plain", 5, 4).await,
        Err(SourceWriteError::Length(5))
    ));
    let mut short = begin().await.unwrap();
    let part: Arc<[u8]> = Arc::from(*b"ab");
    short
        .write_chunk(Bytes::from_owner(part.clone()))
        .await
        .unwrap();
    assert_eq!(Arc::strong_count(&part), 2);
    assert!(matches!(short.verify(), Err(SourceWriteError::Length(2))));
    assert_eq!(Arc::strong_count(&part), 1);
    let mut long = begin().await.unwrap();
    long.write_chunk("abcd".into()).await.unwrap();
    assert!(matches!(
        long.write_chunk("e".into()).await,
        Err(SourceWriteError::Length(5))
    ));
    assert!(long.verify().is_err());
    let mut corrupt = begin().await.unwrap();
    corrupt.write_chunk("abcx".into()).await.unwrap();
    assert!(matches!(corrupt.verify(), Err(SourceWriteError::Digest(_))));
    let mut aborted = begin().await.unwrap();
    aborted.write_chunk("ab".into()).await.unwrap();
    aborted.abort().await;

    // Cancel between verification and publication. Drop releases the body owner.
    let owner: Arc<[u8]> = Arc::from(*b"abcd");
    {
        let data = Bytes::from_owner(owner.clone());
        let pending = async move {
            let mut writer = begin().await.unwrap();
            writer.write_chunk(data).await.unwrap();
            let ready = writer.verify().unwrap();
            std::future::pending::<()>().await;
            ready.finish().await.unwrap();
        };
        tokio::pin!(pending);
        tokio::select! {
            biased;
            _ = &mut pending => panic!("published after cancellation"),
            _ = std::future::ready(()) => assert_eq!(Arc::strong_count(&owner), 2),
        }
    }
    assert_eq!(Arc::strong_count(&owner), 1);
    let mut stage = begin().await.unwrap();
    stage.write_chunk("a".into()).await.unwrap();
    stage.write_chunk("bcd".into()).await.unwrap();
    let ready = stage.verify().unwrap();
    assert_eq!(store.get(&key).await.unwrap(), b"old");
    ready.finish().await.unwrap();
    assert_eq!(store.get(&key).await.unwrap(), b"abcd");

    let empty = SourceKey::new(&key.tenant, &key.path, &sha(b"")[7..]).unwrap();
    store
        .begin_write(&empty, "text/plain", 0, 0)
        .await
        .unwrap()
        .verify()
        .unwrap()
        .finish()
        .await
        .unwrap();
    assert!(store.get(&key).await.unwrap().is_empty());
    store.delete(&key).await.unwrap();
}

// A store implementing only the original operations gets the default writer.
struct FailingPut(usize);

#[async_trait::async_trait]
impl SourceStore for FailingPut {
    async fn put(&self, _: &SourceKey, _: &str, data: &[u8]) -> Result<String> {
        assert_eq!(data.as_ptr() as usize, self.0, "copied the admitted body");
        Err(KernelError::Storage("publication failed".into()))
    }
    async fn get(&self, _: &SourceKey) -> Result<Vec<u8>> {
        Ok(b"old".to_vec())
    }
    async fn exists(&self, _: &SourceKey) -> Result<bool> {
        Ok(true)
    }
    async fn delete(&self, _: &SourceKey) -> Result<()> {
        panic!("deleted previous object")
    }
    fn backend_id(&self) -> &'static str {
        "mem"
    }
}

#[tokio::test]
async fn only_publication_failure_spends_the_grant() {
    let mut st = Arc::into_inner(state().await).unwrap();
    let bytes = Bytes::from(CSV.to_owned());
    st.set_test_sources(Arc::new(FailingPut(bytes.as_ptr() as usize)));
    let access = AccessCtx::unrestricted("matrix", "tenant-default");
    let m = manifest(2, &["fin"]);
    let seal = op_seal(&st, &access, &m, None).await.unwrap();
    let id = seal.evidence_id;
    let grant = seal.grant.unwrap().grant_id;
    let upload = |body| op_put_bytes(&st, &access, &id, &grant, body);
    let corrupt = vec![0u8; bytes.len()];
    for (body, detail) in [
        (
            Bytes::new(),
            format!(
                "manifest declares bytes_len {} but 0 bytes arrived",
                bytes.len()
            ),
        ),
        (
            Bytes::copy_from_slice(&corrupt),
            format!(
                "artifact_hash mismatch: manifest declares {}, the bytes hash to {}",
                sha(&bytes),
                sha(&corrupt)
            ),
        ),
    ] {
        let Err(ApiError::Custom(e)) = upload(body).await else {
            panic!("expected invalid bytes")
        };
        assert_eq!((e.slug, e.status.as_u16()), ("evidence-hash-mismatch", 409));
        assert_eq!(e.detail, detail);
    }
    assert!(
        matches!(upload(bytes.clone()).await, Err(ApiError::Mesh(KernelError::Storage(s))) if s == "publication failed")
    );
    assert_eq!(st.memory.current.load(Relaxed), 0);
    let Err(ApiError::Custom(e)) = upload(bytes).await else {
        panic!("expected spent grant")
    };
    assert_eq!(e.status, 403);
}
