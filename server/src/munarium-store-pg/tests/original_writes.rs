// SPDX-License-Identifier: Apache-2.0
//! Large originals that reach PostgreSQL in pieces.
use munarium_core::sources::{
    SourceDigest, SourceHasher, SourceKey, SourceStore, SourceWrite, SourceWriteError,
    SourceWriteResult,
};
use munarium_store_pg::{original_writers, source_retention as retention, PgSourceStore, PgStore};
use std::{sync::Arc, time::Duration};
use tokio::time::timeout;

struct Fixture {
    store: PgStore,
    tenant: String,
    sources: Arc<PgSourceStore>,
    key: SourceKey,
    data: Vec<u8>,
}

async fn fixture() -> Option<Fixture> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: writing large originals requires isolated PostgreSQL");
        return None;
    };
    let tenant = format!("writes-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let data: Vec<u8> = (0..20_000_003u32).map(|i| (i / 7 + i) as u8).collect();
    let mut hash = SourceHasher::default();
    hash.update(&data);
    let SourceDigest::Complete { sha256: hash, .. } = hash.finish(data.len() as u64) else {
        unreachable!()
    };
    Some(Fixture {
        sources: Arc::new(PgSourceStore::new(store.pool().clone())),
        key: SourceKey::new(&tenant, "fictional/großes Dokument.txt", &hash).unwrap(),
        store,
        tenant,
        data,
    })
}

async fn send(write: &mut dyn SourceWrite<'_>, data: &[u8], piece: usize) -> SourceWriteResult<()> {
    for piece in data.chunks(piece) {
        write.write_chunk(piece.to_vec().into()).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_large_original_replaces_the_old_one_only_when_it_is_published() {
    let Some(f) = fixture().await else {
        return;
    };
    let size = f.data.len();
    let piece = f.sources.write_piece(size);
    assert!(piece < size);
    f.sources.put(&f.key, "text/plain", b"old").await.unwrap();
    let begin = || f.sources.begin_write(&f.key, "text/plain", size, size);

    let mut write = begin().await.unwrap();
    send(write.as_mut(), &f.data, piece).await.unwrap();
    let ready = write.verify().unwrap();
    assert_eq!(f.sources.get(&f.key).await.unwrap(), b"old");
    // A later writer of this path waits for the first one.
    let (sources, key) = (f.sources.clone(), f.key.clone());
    let later = tokio::spawn(async move { sources.put(&key, "text/plain", b"later").await });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!later.is_finished());
    let uri = ready.finish().await.unwrap();
    assert_eq!(uri, format!("pg://source_blobs/{}", f.key.blob_name()));
    later.await.unwrap().unwrap();
    assert_eq!(f.sources.get(&f.key).await.unwrap(), b"later");

    let mut write = begin().await.unwrap();
    send(write.as_mut(), &f.data, piece).await.unwrap();
    write.verify().unwrap().finish().await.unwrap();
    assert!(f.sources.get(&f.key).await.unwrap() == f.data);
}

#[tokio::test]
async fn an_unfinished_write_keeps_the_old_original_and_frees_its_connection() {
    let Some(f) = fixture().await else {
        return;
    };
    let size = f.data.len();
    let piece = f.sources.write_piece(size);
    f.sources.put(&f.key, "text/plain", b"old").await.unwrap();
    let begin = || f.sources.begin_write(&f.key, "text/plain", size, size);
    // More often than the pool has connections.
    for round in 0..3 * f.store.pool().options().get_max_connections() {
        let mut write = timeout(Duration::from_secs(20), begin())
            .await
            .expect("an unfinished write kept its connection")
            .unwrap();
        match round % 4 {
            0 => drop(write),
            1 => {
                send(write.as_mut(), &f.data[..piece], piece).await.unwrap();
                write.abort().await;
            }
            2 => {
                send(write.as_mut(), &f.data[1..], piece).await.unwrap();
                assert!(
                    matches!(write.verify(), Err(SourceWriteError::Length(n)) if n == size - 1)
                );
            }
            _ => {
                let mut wrong = f.data.clone();
                wrong[size / 2] ^= 1;
                send(write.as_mut(), &wrong, piece).await.unwrap();
                assert!(matches!(write.verify(), Err(SourceWriteError::Digest(_))));
            }
        }
    }
    assert_eq!(f.sources.get(&f.key).await.unwrap(), b"old");
    timeout(
        Duration::from_secs(20),
        f.sources.put(&f.key, "text/plain", b"new"),
    )
    .await
    .expect("an unfinished write kept its lock")
    .unwrap();
}

#[tokio::test]
async fn a_denial_waits_for_the_write_and_then_covers_it() {
    let Some(f) = fixture().await else {
        return;
    };
    let size = f.data.len();
    let pool = f.store.pool();
    let guarded = retention::GuardedSources::new(pool.clone(), f.sources.clone());
    original_writers::run::<_, munarium_core::KernelError>(Some(pool), async {
        let begin = || guarded.begin_write(&f.key, "text/plain", size, size);
        let mut write = begin().await.unwrap();
        send(write.as_mut(), &f.data, guarded.write_piece(size))
            .await
            .unwrap();
        let ready = write.verify().unwrap();
        let (other, tenant, path) = (pool.clone(), f.tenant.clone(), f.key.path.clone());
        let deny =
            tokio::spawn(async move { retention::change(&other, &tenant, &path, "deny").await });
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(!deny.is_finished());
        // The denial can be there before the last check of the write.
        let _ = ready.finish().await;
        deny.await.unwrap().unwrap();
        assert!(begin().await.is_err());
        Ok(())
    })
    .await
    .unwrap();
    assert!(guarded.get(&f.key).await.is_err());
}
