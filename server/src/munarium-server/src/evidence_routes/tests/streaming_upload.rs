// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::body_budget::Budget;
use axum::body::Body;
use bytes::Bytes;
use std::sync::atomic::Ordering::Relaxed;
use tokio_stream::StreamExt;

fn upload(id: &str, grant: &str, tok: &str, body: Body) -> axum::http::Request<Body> {
    let mut req = put_bytes(id, grant, tok, b"");
    *req.body_mut() = body;
    req
}

#[tokio::test]
async fn disk_is_shared_before_the_first_frame() {
    let mut st = Arc::into_inner(state().await).unwrap();
    let size = CSV.len();
    st.download_disk = Budget::disk(Some(&size.to_string())).unwrap();
    let st = Arc::new(st);
    let tok = evidence_token(5, &["fin"]);
    let (id, grant) = seal_with_grant(&st, &tok).await;
    let download = st.download_disk.reserve(1).unwrap();
    // A wire declaration inconsistent with the manifest needs no disk.
    for size in [CSV.len() - 1, CSV.len() + 1] {
        let mut req = put_bytes(&id, &grant, &tok, CSV.as_bytes());
        req.headers_mut().insert("content-length", size.into());
        let resp = crate::rest::router(st.clone()).oneshot(req).await.unwrap();
        assert_eq!(resp.status(), 409);
        assert!(body_json(resp).await["detail"]
            .as_str()
            .unwrap()
            .contains("Content-Length"));
        assert_eq!(st.download_disk.refusals.load(Relaxed), 0);
    }
    let body =
        Body::from_stream(tokio_stream::once(Ok::<_, std::io::Error>(())).map(
            |_| -> std::io::Result<Bytes> { panic!("polled the upload before reserving disk") },
        ));
    let resp = crate::rest::router(st.clone())
        .oneshot(upload(&id, &grant, &tok, body))
        .await
        .unwrap();
    assert_eq!(resp.status(), 503);
    assert_eq!(resp.headers()["retry-after"], "1");
    assert!(body_json(resp).await["detail"]
        .as_str()
        .unwrap()
        .contains("download.disk_bytes"));
    assert_eq!(st.download_disk.current.load(Relaxed), 1);
    drop(download);
    let resp = crate::rest::router(st.clone())
        .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
}

#[tokio::test]
async fn disconnect_and_overrun_release_the_stage_and_keep_the_grant() {
    let st = state().await;
    let tok = evidence_token(5, &["fin"]);
    let (id, grant) = seal_with_grant(&st, &tok).await;
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(1);
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    let task =
        tokio::spawn(crate::rest::router(st.clone()).oneshot(upload(&id, &grant, &tok, body)));
    tx.send(Ok("a".into())).await.unwrap();
    drop(tx.reserve().await.unwrap());
    assert_eq!(st.download_disk.current.load(Relaxed), CSV.len() as u64);
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while st.download_disk.current.load(Relaxed) != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();

    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(1);
    tx.send(Ok(vec![0; CSV.len() + 1].into())).await.unwrap();
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    let resp = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        crate::rest::router(st.clone()).oneshot(upload(&id, &grant, &tok, body)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(resp.status(), 409);
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
    drop(tx);
    let resp = crate::rest::router(st.clone())
        .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
}

#[tokio::test]
async fn silence_releases_disk_without_spending_a_grant() {
    let st = state().await;
    let tok = evidence_token(5, &["fin"]);
    let (id, grant) = seal_with_grant(&st, &tok).await;
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(1);
    tx.send(Ok("a".into())).await.unwrap();
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    let request = crate::rest::router(st.clone()).oneshot(upload(&id, &grant, &tok, body));
    let resp = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        crate::evidence_api::upload::TEST_SECOND
            .scope(std::time::Duration::from_millis(20), request),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(resp.status(), 400);
    assert!(body_json(resp).await["detail"]
        .as_str()
        .unwrap()
        .contains("evidence.upload_idle_seconds limit 60 seconds"));
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
    drop(tx);
    let resp = crate::rest::router(st.clone())
        .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
        .await
        .unwrap();
    assert_eq!(resp.status(), 204);
}

#[tokio::test]
async fn a_racing_upload_cannot_publish_after_the_other_spends_the_grant() {
    let st = state().await;
    let tok = evidence_token(5, &["fin"]);
    let (id, grant) = seal_with_grant(&st, &tok).await;
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(1);
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    let task =
        tokio::spawn(crate::rest::router(st.clone()).oneshot(upload(&id, &grant, &tok, body)));
    tx.send(Ok(Bytes::from_static(CSV.as_bytes())))
        .await
        .unwrap();
    drop(tx.reserve().await.unwrap());
    assert_eq!(st.download_disk.current.load(Relaxed), CSV.len() as u64);
    let winner = crate::rest::router(st.clone())
        .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
        .await
        .unwrap();
    assert_eq!(winner.status(), 204);
    drop(tx);
    assert_eq!(task.await.unwrap().unwrap().status(), 403);
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
}

#[tokio::test]
async fn failed_publication_releases_the_file_and_leaves_the_grant_spent() {
    let dir = tempfile::tempdir().unwrap();
    let store =
        munarium_store_objects::ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap();
    // A file in place of the tenant directory makes the final PUT fail.
    std::fs::write(dir.path().join("tenant-default"), b"occupied").unwrap();
    let mut st = Arc::into_inner(state().await).unwrap();
    st.set_test_sources(Arc::new(store));
    let st = Arc::new(st);
    let tok = evidence_token(5, &["fin"]);
    let (id, grant) = seal_with_grant(&st, &tok).await;
    let app = crate::rest::router(st.clone());
    let send = || {
        app.clone()
            .oneshot(put_bytes(&id, &grant, &tok, CSV.as_bytes()))
    };
    assert_eq!(send().await.unwrap().status(), 500);
    assert_eq!(st.download_disk.peak.load(Relaxed), CSV.len() as u64);
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
    assert_eq!(st.memory.current.load(Relaxed), 0);
    assert_eq!(send().await.unwrap().status(), 403);
}

#[tokio::test]
async fn short_and_wrong_digest_uploads_release_disk_before_a_successful_retry() {
    let st = state().await;
    let tok = evidence_token(5, &["fin"]);
    let (id, grant) = seal_with_grant(&st, &tok).await;
    let app = crate::rest::router(st.clone());
    for n in [CSV.len() - 1, CSV.len()] {
        let resp = app
            .clone()
            .oneshot(put_bytes(&id, &grant, &tok, &vec![0; n]))
            .await
            .unwrap();
        assert_eq!(resp.status(), 409);
        let detail = body_json(resp).await;
        assert!(detail["detail"]
            .as_str()
            .unwrap()
            .contains(if n < CSV.len() {
                "bytes_len"
            } else {
                "artifact_hash"
            }));
        assert_eq!(st.download_disk.current.load(Relaxed), 0);
    }
    let parts = CSV
        .as_bytes()
        .chunks(5)
        .map(|s| Ok::<_, std::io::Error>(Bytes::from_static(s)));
    let body = Body::from_stream(tokio_stream::iter(parts));
    let resp = app.oneshot(upload(&id, &grant, &tok, body)).await.unwrap();
    assert_eq!(resp.status(), 204);
    assert_eq!(st.download_disk.peak.load(Relaxed), CSV.len() as u64);
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
}

/// Larger than two pieces of the file store, and not a multiple of one.
fn large() -> Vec<u8> {
    let mut data = b"region,amount\n".to_vec();
    while data.len() < 3 * 1024 * 1024 + 7 {
        data.extend_from_slice(format!("r{},1.00\n", data.len()).as_bytes());
    }
    data
}

async fn seal_large(st: &Arc<AppState>, tok: &str, data: &[u8]) -> (String, String) {
    let mut m = manifest(2, &["fin"]);
    m["artifact_hash"] = sha(data).into();
    m["bytes_len"] = data.len().into();
    let resp = crate::rest::router(st.clone())
        .oneshot(post_seal(tok, seal_body(m, None)))
        .await
        .unwrap();
    let body = body_json(resp).await;
    assert_eq!(body["state"], "pending", "{body}");
    (
        body["evidence_id"].as_str().unwrap().into(),
        body["grant"]["grant_id"].as_str().unwrap().into(),
    )
}

fn files(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };
    let mut found = Vec::new();
    for path in entries.map(|e| e.unwrap().path()) {
        if path.is_dir() {
            found.extend(files(&path));
        } else {
            found.push(path);
        }
    }
    found
}

#[tokio::test]
async fn a_large_artifact_reaches_the_file_store_in_pieces() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("originals");
    let store = munarium_store_objects::ObjectSourceStore::local(root.to_str().unwrap()).unwrap();
    let data = large();
    let mut st = Arc::into_inner(state().await).unwrap();
    st.set_test_sources(Arc::new(store));
    // The whole artifact does not fit into the memory for requests.
    st.memory = Budget::new(None, Some("2097152")).unwrap();
    let st = Arc::new(st);
    let tok = evidence_token(5, &["fin"]);
    let (id, grant) = seal_large(&st, &tok, &data).await;
    let send =
        |bytes: &[u8]| crate::rest::router(st.clone()).oneshot(put_bytes(&id, &grant, &tok, bytes));

    // A store that cannot begin has not used the grant.
    std::fs::write(root.join("tenant-default"), b"occupied").unwrap();
    assert_eq!(send(&data).await.unwrap().status(), 500);
    std::fs::remove_file(root.join("tenant-default")).unwrap();
    let mut wrong = data.clone();
    wrong[2_000_000] ^= 1;
    assert_eq!(send(&wrong).await.unwrap().status(), 409);
    assert_eq!(files(&root), Vec::<std::path::PathBuf>::new());

    assert_eq!(send(&data).await.unwrap().status(), 204);
    let peak = st.memory.peak.load(Relaxed);
    assert!((1..1024 * 1024 + 4096).contains(&peak), "{peak}");
    assert_eq!(st.memory.current.load(Relaxed), 0);
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
    let stored = files(&root);
    assert_eq!(stored.len(), 1);
    assert!(std::fs::read(&stored[0]).unwrap() == data);
    // The grant works once. The refused write leaves no second file.
    assert_eq!(send(&data).await.unwrap().status(), 403);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while files(&root).len() != 1 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    let resp = crate::rest::router(st.clone())
        .oneshot(post_commit(&id, &tok))
        .await
        .unwrap();
    assert_eq!(body_json(resp).await["committed"], true);
}

#[tokio::test]
async fn the_audit_summary_of_a_file_equals_that_of_a_body() {
    let dir = tempfile::tempdir().unwrap();
    let data = large();
    let mut m = manifest(2, &["fin"]);
    m["artifact_hash"] = sha(&data).into();
    m["bytes_len"] = data.len().into();
    let m = serde_json::from_value(m).unwrap();
    let mut st = Arc::into_inner(state().await).unwrap();
    let receive = async |st: &AppState| {
        let body = Body::from(data.clone());
        match crate::evidence_api::upload::receive(st, body, None, &m).await {
            Ok(received) => received,
            Err(_) => panic!("expected a verified upload"),
        }
    };
    let body = receive(&st).await;
    assert!(body.marker.take().is_none() && body.summary.is_none());
    st.set_test_sources(Arc::new(
        munarium_store_objects::ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap(),
    ));
    let file = receive(&st).await;
    assert!(file.body.is_empty());
    assert_eq!(file.marker.take().unwrap().len(), data.len());
    assert_eq!(
        file.summary,
        crate::interactions::body_json(&body.body, 32768)
    );
}

// A document in the file store goes through the retention check, also when it
// arrives in pieces.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn pieces_of_a_denied_original_are_never_published() {
    use munarium_core::{
        sources::{SourceKey, SourceStore},
        KernelError,
    };
    use munarium_store_pg::{original_writers, source_retention as retention};
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("disposable PostgreSQL");
    let tenant = format!("pieces-{}", uuid::Uuid::new_v4().simple());
    let pg = munarium_store_pg::PgStore::connect(&url, &tenant)
        .await
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let raw = Arc::new(
        munarium_store_objects::ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap(),
    );
    let guarded = retention::GuardedSources::new(pg.pool().clone(), raw.clone());
    let data = large();
    let key = SourceKey::new(&tenant, "fictional/original.csv", &sha(&data)[7..]).unwrap();
    raw.put(&key, "text/csv", b"earlier").await.unwrap();
    let begin = || guarded.begin_write(&key, "text/csv", data.len(), data.len());
    assert!(begin().await.is_err(), "began without a writer lease");

    let refused = |error: KernelError| {
        assert!(
            matches!(&error, KernelError::InvalidInput(s) if s.starts_with(retention::DENIED_PREFIX)),
            "{error}"
        )
    };
    original_writers::run::<_, KernelError>(Some(pg.pool()), async {
        let mut write = begin().await.unwrap();
        for piece in data.chunks(guarded.write_piece(data.len())) {
            write.write_chunk(piece.to_vec().into()).await.unwrap();
        }
        let ready = write.verify().unwrap();
        retention::change(pg.pool(), &tenant, &key.path, "deny").await?;
        refused(ready.finish().await.unwrap_err());
        let Err(munarium_core::sources::SourceWriteError::Store(error)) = begin().await else {
            panic!("began to write a denied original")
        };
        refused(error);
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(raw.get(&key).await.unwrap(), b"earlier");
}
