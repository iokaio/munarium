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
