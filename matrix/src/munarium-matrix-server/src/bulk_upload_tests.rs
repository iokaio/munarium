// SPDX-License-Identifier: Apache-2.0

use axum::{extract::State, routing::post, Json, Router};
use munarium_matrix_server_client::{
    HttpServerClient, ServerClient, ServerError, UploadDocument, UploadOutcome,
};
use serde_json::{json, Value};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;

#[tokio::test]
async fn bulk_upload_reports_session_totals_across_chunks() {
    assert_eq!(
        upload_across_two_chunks(0).await.unwrap(),
        UploadOutcome {
            stored: 501,
            skipped_existing: 1,
            failed: 0,
        }
    );
    assert_eq!(
        upload_across_two_chunks(1).await.unwrap_err(),
        ServerError::Malformed("bulk session did not complete".into())
    );
}

async fn upload_across_two_chunks(failed: u64) -> Result<UploadOutcome, ServerError> {
    let chunks_seen = Arc::new(AtomicUsize::new(0));
    let app =
        Router::new()
            .route(
                "/v1/ingest/bulk",
                post(|Json(request): Json<Value>| async move {
                    let files = request["files"].as_array().unwrap();
                    assert_eq!(files.len(), 502);
                    assert_eq!(files[0]["filename"], "row-0.md");
                    // The manifest diff already found row-0.md.
                    let needed: Vec<_> = (1..=501).map(|id| format!("row-{id}.md")).collect();
                    Json(json!({ "bulk_id": "fixture", "needed": needed }))
                }),
            )
            .route(
                "/v1/ingest/bulk/fixture/chunk",
                post(
                    move |State(chunks_seen): State<Arc<AtomicUsize>>,
                          Json(request): Json<Value>| async move {
                        // Both responses include the manifest skip and any failure
                        // from the first chunk.
                        let (expected_files, first_id, processed) =
                            match chunks_seen.fetch_add(1, Ordering::Relaxed) {
                                0 => (500, 1, 500),
                                1 => (1, 501, 501),
                                index => panic!("unexpected upload chunk {index}"),
                            };
                        let files = request["files"].as_array().unwrap();
                        assert_eq!(files.len(), expected_files);
                        assert_eq!(files[0]["filename"], format!("row-{first_id}.md"));
                        Json(json!({
                            "stored": processed - failed,
                            "skipped_existing": 1,
                            "failed": failed,
                        }))
                    },
                ),
            )
            .route(
                "/v1/ingest/bulk/fixture/complete",
                post(move || async move {
                    if failed == 0 {
                        Json(json!({
                            "status": "completed",
                            "total": 502,
                            "stored": 501,
                            "skipped_existing": 1,
                        }))
                    } else {
                        Json(json!({ "status": "incomplete", "mismatched_count": failed }))
                    }
                }),
            )
            .with_state(Arc::clone(&chunks_seen));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let client = HttpServerClient::new_http1(
        &url,
        "fixture",
        Duration::from_secs(10),
        // The stub is plain HTTP, so the test opts out explicitly.
        &munarium_matrix_server_client::OutboundTls::optional(),
    )
    .unwrap();
    let documents: Vec<_> = (0..502)
        .map(|id| UploadDocument {
            path: format!("row-{id}.md"),
            bytes: b"fixture\n".to_vec(),
            media_type: "text/markdown".into(),
            metadata: vec![],
        })
        .collect();

    let outcome = client.bulk_upload("fixture", &documents).await;
    server.abort();
    assert_eq!(
        chunks_seen.load(Ordering::Relaxed),
        2,
        "bulk upload returned {outcome:?}"
    );
    outcome
}
