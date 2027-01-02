// SPDX-License-Identifier: Apache-2.0
//! Documents that wait in a private file instead of in memory.
use super::*;
use crate::{
    body_budget::Budget,
    evidence_api::upload::{document, Received},
    quotas::Refusal,
};
use axum::{body::Body, response::IntoResponse};
use bytes::Bytes;
use munarium_store_objects::ObjectSourceStore;
use std::{sync::atomic::Ordering::Relaxed, time::Duration};

const MIB: usize = 1024 * 1024;

fn document(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i / 7 + i) as u8).collect()
}

fn frames(data: &[u8], size: usize) -> Body {
    let frames: Vec<_> = data
        .chunks(size)
        .map(|c| Ok::<_, std::io::Error>(Bytes::copy_from_slice(c)))
        .collect();
    Body::from_stream(tokio_stream::iter(frames))
}

fn local(dir: &tempfile::TempDir) -> Arc<ObjectSourceStore> {
    Arc::new(ObjectSourceStore::local(dir.path().to_str().unwrap()).unwrap())
}

fn received(result: Result<Received, Refusal>) -> Received {
    match result {
        Ok(received) => received,
        Err(_) => panic!("the document was refused"),
    }
}

async fn refused(result: Result<Received, Refusal>) -> (u16, String) {
    let Err(refusal) = result else {
        panic!("the document was accepted")
    };
    let reply = refusal.into_response();
    let status = reply.status().as_u16();
    (status, body_json(reply).await.to_string())
}

#[tokio::test]
async fn only_a_large_document_goes_to_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = Arc::into_inner(state().await).unwrap();
    // This store needs the whole document anyway.
    assert_eq!(document::threshold(&st), None);
    st.set_test_sources(local(&dir));
    assert_eq!(document::threshold(&st), Some(MIB));
    st.memory = Budget::new(None, Some("2097152")).unwrap();

    for len in [0, 1, MIB, MIB + 1, 5 * MIB + 3] {
        let data = document(len);
        for declared in [None, Some(len as u64)] {
            let got = received(document::receive(&st, frames(&data, 50_000), declared, None).await);
            let file = got.marker.take();
            assert_eq!(file.is_some(), len > MIB, "{len}");
            if let Some(file) = file {
                assert!(got.body.is_empty());
                assert_eq!(file.len(), len);
                let summary = got.summary.unwrap();
                assert_eq!(summary["bytes_len"], len);
                assert_eq!(summary["sha256"], sha(&data)[7..]);
            } else {
                assert!(got.summary.is_none() && got.body == data);
            }
        }
        assert_eq!(st.memory.current.load(Relaxed), 0);
        assert_eq!(st.download_disk.current.load(Relaxed), 0);
    }
}

#[tokio::test]
async fn a_refused_document_releases_its_memory_and_file() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = Arc::into_inner(state().await).unwrap();
    st.set_test_sources(local(&dir));
    st.request_idle = Duration::from_millis(300);
    st.download_disk = Budget::disk(Some(&(3 * MIB).to_string())).unwrap();
    let data = document(2 * MIB);
    for wrong in [data.len() - 1, data.len() + 1] {
        let body = frames(&data, 50_000);
        let (status, _) =
            refused(document::receive(&st, body, Some(wrong as u64), None).await).await;
        assert_eq!(status, 400, "{wrong}");
    }
    // The space runs out as a document of unknown length grows.
    let body = frames(&document(4 * MIB), 50_000);
    let (status, text) = refused(document::receive(&st, body, None, None).await).await;
    assert_eq!(status, 503);
    assert!(text.contains("download.disk_bytes"), "{text}");
    // The sender stops after the file exists.
    let (tx, rx) = tokio::sync::mpsc::channel::<std::io::Result<Bytes>>(1);
    tx.try_send(Ok(data.into())).unwrap();
    let body = Body::from_stream(tokio_stream::wrappers::ReceiverStream::new(rx));
    let (status, text) = refused(document::receive(&st, body, None, None).await).await;
    assert_eq!(status, 400);
    assert!(text.contains("request.idle_seconds"), "{text}");
    drop(tx);
    assert_eq!(st.memory.current.load(Relaxed), 0);
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
}

#[tokio::test]
async fn the_document_limit_is_checked_before_the_body() {
    let dir = tempfile::tempdir().unwrap();
    let mut st = Arc::into_inner(state().await).unwrap();
    st.set_test_sources(local(&dir));
    assert_eq!(st.document_limit(), 1 << 30);
    st.document_bytes = 5 << 30;
    let st = Arc::new(st);
    let put = |declared: u64| {
        let request = axum::http::Request::put("/v1/sources")
            .header("authorization", "Bearer rw-token")
            .header("content-length", declared)
            .header("x-filename", "fictional/large.txt")
            .body(Body::from("short"))
            .unwrap();
        crate::rest::router(st.clone()).oneshot(request)
    };
    let refused = put((5 << 30) + 1).await.unwrap();
    assert_eq!(refused.status(), 413);
    let text = body_json(refused).await["detail"].to_string();
    for part in ["document.bytes", "5368709120", "5368709121"] {
        assert!(text.contains(part), "{text}");
    }
    // At the limit Server reads the body and finds that it is short.
    let read = put(5 << 30).await.unwrap();
    assert_eq!(read.status(), 400);
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
}

#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn a_large_document_waits_for_the_last_older_server() {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("disposable PostgreSQL");
    let dir = tempfile::tempdir().unwrap();
    let mut config = test_config();
    config.store = crate::config::StoreKind::Postgres;
    config.source_store = crate::config::SourceStoreConfig::Pg;
    config.database_url = Some(url);
    let mut st = Arc::into_inner(AppState::new(config).await.expect("state")).unwrap();
    assert_eq!(st.document_limit(), 256 * MIB as u64);
    st.set_test_sources(local(&dir));
    let environment = format!("documents-{}", uuid::Uuid::new_v4().simple());
    st.fleet.set_environment(&environment);
    let pool = st.pg_pool().unwrap().clone();
    sqlx::query(
        "INSERT INTO server_replica_heartbeats(environment_id,replica_id,instance_id,version,plane,replica_count,expires_at)
         VALUES ($1,'r-old','node-7','1.6.0','rest',2,now()+interval '1 hour')",
    )
    .bind(&environment)
    .execute(&pool)
    .await
    .unwrap();
    // The body ends early, which shows that Server began to read it.
    let declared = 256 * MIB as u64 + 1;
    let send = |len| document::receive(&st, Body::from("short"), Some(len), None);
    let (status, text) = refused(send(declared).await).await;
    assert_eq!(status, 400);
    assert!(text.contains("r-old, version 1.6.0"), "{text}");
    let (_, text) = refused(send(declared - 1).await).await;
    assert!(text.contains("Content-Length"), "{text}");
    sqlx::query("DELETE FROM server_replica_heartbeats WHERE environment_id=$1")
        .bind(&environment)
        .execute(&pool)
        .await
        .unwrap();
    let (_, text) = refused(send(declared).await).await;
    assert!(text.contains("Content-Length"), "{text}");
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
}

// Both planes store the same document with memory for one piece.
#[tokio::test]
#[cfg_attr(
    not(munarium_test_database),
    ignore = "MUNARIUM_TEST_DATABASE_URL was unset when the tests were built"
)]
async fn rest_and_grpc_store_a_large_document_without_holding_it() {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("disposable PostgreSQL");
    let dir = tempfile::tempdir().unwrap();
    // The file store takes pieces of 1 MiB and PostgreSQL pieces of 8 MiB.
    store_on_both_planes(&url, Some(local(&dir)), 4 * MIB, 2 * MIB).await;
    store_on_both_planes(&url, None, 12 * MIB, 9 * MIB).await;
}

async fn store_on_both_planes(
    url: &str,
    store: Option<Arc<ObjectSourceStore>>,
    memory: usize,
    most: usize,
) {
    use crate::pb::{self, ingest_service_server::IngestService as _};
    use munarium_core::sources::SourceKey;
    use prost::Message;
    use tonic::codec::Codec;
    let mut config = test_config();
    config.store = crate::config::StoreKind::Postgres;
    config.source_store = crate::config::SourceStoreConfig::Pg;
    config.database_url = Some(url.into());
    let mut st = Arc::into_inner(AppState::new(config).await.expect("state")).unwrap();
    if let Some(store) = store {
        st.set_test_sources(store);
    }
    st.memory = Budget::new(None, Some(&memory.to_string())).unwrap();
    let st = Arc::new(st);
    let store = st.source_store();
    let data = document(9 * MIB + 5);
    let hash = sha(&data)[7..].to_owned();
    let run = uuid::Uuid::new_v4().simple().to_string();
    let paths = ["rest", "grpc"].map(|plane| format!("fictional/{run}/{plane}.txt"));

    let put = |declared: &str| {
        let request = axum::http::Request::put("/v1/sources")
            .header("authorization", "Bearer rw-token")
            .header("x-munarium-uid", "tester")
            .header("content-type", "text/plain")
            .header("x-filename", &paths[0])
            .header("x-content-sha256", declared)
            .body(frames(&data, 50_000))
            .unwrap();
        crate::rest::router(st.clone()).oneshot(request)
    };
    let wrong = put(&"0".repeat(64)).await.unwrap();
    assert_eq!(wrong.status(), 400);
    let reply = body_json(put(&hash).await.unwrap()).await;
    assert_eq!(reply["content_hash"], hash, "{reply}");
    assert_eq!(reply["bytes_len"], data.len());
    assert_eq!(reply["already_existed"], false);
    let again = body_json(put("").await.unwrap()).await;
    assert_eq!(again["already_existed"], true, "{again}");

    let mut messages = vec![pb::put_source_request::Msg::Header(pb::SourceHeader {
        declared_sha256: hash.clone(),
        media_type: "text/plain".into(),
        filename: paths[1].clone(),
        ..Default::default()
    })];
    messages.extend(
        data.chunks(300_000)
            .map(|c| pb::put_source_request::Msg::Chunk(c.to_vec())),
    );
    let messages: Vec<_> = messages
        .into_iter()
        .map(|msg| {
            let msg = pb::PutSourceRequest { msg: Some(msg) };
            let mut frame = vec![0];
            frame.extend_from_slice(&(msg.encoded_len() as u32).to_be_bytes());
            msg.encode(&mut frame).unwrap();
            Ok::<_, std::io::Error>(Bytes::from(frame))
        })
        .collect();
    let mut codec =
        tonic::codec::ProstCodec::<pb::PutSourceResponse, pb::PutSourceRequest>::default();
    let stream = tonic::Streaming::new_request(
        codec.decoder(),
        Body::from_stream(tokio_stream::iter(messages)),
        None,
        None,
    );
    let mut request = tonic::Request::new(stream);
    let meta = request.metadata_mut();
    meta.insert("authorization", "Bearer rw-token".parse().unwrap());
    meta.insert("munarium-uid", "tester".parse().unwrap());
    let ingest = crate::grpc_data::IngestSvc { state: st.clone() };
    let reply = ingest.put_source(request).await.unwrap().into_inner();
    assert_eq!(reply.content_hash, hash);
    assert_eq!(reply.bytes_len, data.len() as u64);

    for path in &paths {
        let key = SourceKey::new("tenant-default", path, &hash).unwrap();
        assert!(store.get(&key).await.unwrap() == data, "{path}");
    }
    let peak = st.memory.peak.load(Relaxed);
    assert!((1..most as u64).contains(&peak), "{peak}");
    assert_eq!(st.download_disk.current.load(Relaxed), 0);
}
