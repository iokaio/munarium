// SPDX-License-Identifier: Apache-2.0
use super::*;
use object_store::{memory::InMemory, ObjectStoreExt as _};

fn settings() -> Settings {
    Settings::new(
        1024,
        6144,
        2,
        Duration::from_secs(4),
        Duration::from_secs(2),
        Duration::from_secs(60),
    )
    .unwrap()
}

fn fixture() -> AuditBodies {
    let backend = ObjectSourceStore::from_parts(Arc::new(InMemory::new()), "s3", "test".into());
    AuditBodies::new(&backend, Uuid::new_v4(), settings()).unwrap()
}

#[test]
fn resource_limits_and_recovery_are_checked_before_use() {
    let mut s = settings();
    assert_eq!(s.collect, Duration::ZERO);
    s.memory_bytes -= 1;
    assert_eq!(s.validate(), Err(Error::Configuration));
    s = settings();
    s.recovery_window = s.read_timeout;
    assert_eq!(s.validate(), Err(Error::Configuration));
    s = settings();
    s.concurrent_uploads = usize::MAX;
    assert_eq!(s.validate(), Err(Error::Configuration));
    s = settings();
    s.collect = s.upload_timeout;
    assert_eq!(s.validate(), Err(Error::Configuration));
}

#[tokio::test]
async fn verified_group_is_immutable_and_reads_only_the_selected_body() {
    let store = fixture();
    let range = Uuid::new_v4();
    let tenant = "one/二";
    let parts = store
        .write(range, tenant, &[b"before", b"reply", b"after"])
        .await
        .unwrap();
    let reply = &parts[1];
    assert_eq!(parts[0].object, reply.object);
    assert_eq!((reply.offset, reply.len, reply.object_bytes), (6, 5, 16));
    let key = store.key(range, tenant, reply.object).unwrap();
    assert_eq!(key.as_ref().split('/').count(), 4);
    assert_eq!(
        store.verify(&key, b"beforewrongafter").await,
        Err(Error::Mismatch)
    );
    assert!(store
        .upload(range, tenant, &[b"replacement"], reply.object)
        .await
        .is_err());
    assert_eq!(store.read(range, tenant, reply, 5).await.unwrap(), b"reply");
    assert!(store.read(range, "other", reply, 5).await.is_err());
    assert!(store.read(Uuid::new_v4(), tenant, reply, 5).await.is_err());
    assert_eq!(
        store.read(range, tenant, reply, 4).await,
        Err(Error::Mismatch)
    );
    let mut bad = reply.clone();
    bad.offset = u64::MAX;
    assert_eq!(
        store.read(range, tenant, &bad, 5).await,
        Err(Error::Mismatch)
    );
    store
        .store
        .put(&key, Bytes::from_static(b"beforewrongafter").into())
        .await
        .unwrap();
    assert_eq!(
        store.read(range, tenant, reply, 5).await,
        Err(Error::Mismatch)
    );
    assert_eq!(
        store.write(range, tenant, &[&[0; 1025]]).await,
        Err(Error::InvalidGroup)
    );
}

#[tokio::test]
async fn sweep_fences_stale_counters_and_drains_only_one_range_in_pages() {
    let store = fixture();
    let old = Uuid::new_v4();
    let live = Uuid::new_v4();
    assert!(store.begin_sweep(0).await.is_err());
    store.initialize_counter().await.unwrap();
    assert!(store.initialize_counter().await.is_err());
    for tenant in ["a", "b"] {
        store.write(old, tenant, &[b"one"]).await.unwrap();
    }
    let kept = store.write(live, "a", &[b"two"]).await.unwrap();

    let mut found = Vec::new();
    store
        .visit_range(old, |id, bytes| {
            found.push((id, bytes));
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(found.len(), 2);
    assert_ne!(found[0].0, found[1].0);
    assert_eq!(found[0].1 + found[1].1, 6);
    let first = store.begin_sweep(0).await.unwrap();
    assert_eq!(first.number(), 1);
    assert_eq!(first.delete_page(0, old, 1).await, Err(Error::SweepStopped));
    assert!(store.begin_sweep(0).await.is_err());
    let current = store.begin_sweep(1).await.unwrap();
    assert_eq!(first.delete_page(1, old, 1).await, Err(Error::SweepStopped));
    for _ in 0..2 {
        assert_eq!(
            current.delete_page(2, old, 1).await.unwrap(),
            Page {
                deleted: 1,
                bytes: 3
            }
        );
    }
    assert_eq!(current.delete_page(2, old, 1).await.unwrap().deleted, 0);
    store.write(old, "late", &[b"upload"]).await.unwrap();
    assert_eq!(current.delete_page(2, old, 1).await.unwrap().bytes, 6);
    assert_eq!(store.read(live, "a", &kept[0], 3).await.unwrap(), b"two");
}

#[tokio::test]
async fn filesystem_without_conditional_update_cannot_sweep() {
    let dir = tempfile::tempdir().unwrap();
    let backend = ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap();
    let store = AuditBodies::new(&backend, Uuid::new_v4(), settings()).unwrap();
    let range = Uuid::new_v4();
    let kept = store
        .write(range, "a", &[b"first", b"second"])
        .await
        .unwrap();
    store.initialize_counter().await.unwrap();
    assert!(store.begin_sweep(0).await.is_err());
    assert_eq!(
        store.read(range, "a", &kept[1], 6).await.unwrap(),
        b"second"
    );
}
