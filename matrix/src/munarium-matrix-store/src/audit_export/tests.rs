// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::{journal::JournalRecord, MatrixStore};
use uuid::Uuid;

#[tokio::test]
#[ignore = "needs MUNARIUM_MATRIX_TEST_DATABASE_URL for a disposable PostgreSQL database"]
async fn registration_captures_new_metadata_and_preserves_pending_bytes() {
    let url = std::env::var("MUNARIUM_MATRIX_TEST_DATABASE_URL").unwrap();
    let store = MatrixStore::connect(&url, 6).await.unwrap();
    store.migrate().await.unwrap();
    let pool = store.pool();
    let tenant = Uuid::new_v4().to_string();
    let event = JournalRecord::new("sync", "ok");
    store.journal(&tenant, event.clone()).await.unwrap();
    let stream = Stream {
        form: Form::Https,
        name: tenant.clone(),
        definition: "original".into(),
        tenants: Some(vec![tenant.clone()]),
    };
    let (status, _) = stream.prepare(pool).await.unwrap().unwrap();
    assert!(!status.pending);
    let mut rec = JournalRecord::new("reveal", "refused")
        .via("api")
        .refused_as("denied", "private-code")
        .actor(Some("private-user".into()))
        .decision("private-id", Some("private-reason"))
        .rows(13)
        .bytes(81)
        .timings(1, 2);
    rec.payload = Some(json!({"private":"contents"}));
    rec.asset_kind = Some("private-kind".into());
    let id = store.journal(&tenant, rec).await.unwrap();
    store.journal("other", event.clone()).await.unwrap();
    store
        .journal(
            &tenant,
            JournalRecord::new("private-kind", "ok")
                .via("private-via")
                .refused_as("private-class", "private-code"),
        )
        .await
        .unwrap();
    let retained = store.journal(&tenant, event.clone()).await.unwrap();
    sqlx::query("DELETE FROM matrix.journal WHERE tenant_id=$1 AND id=$2")
        .bind(&tenant)
        .bind(&retained)
        .execute(pool)
        .await
        .unwrap();
    let (status, ready) = stream.prepare(pool).await.unwrap().unwrap();
    assert!(status.pending && ready);
    let attempt = stream.claim(pool).await.unwrap().unwrap();
    assert!(stream.claim(pool).await.unwrap().is_none());
    let bytes = attempt.bytes.clone();
    let text = std::str::from_utf8(&bytes).unwrap();
    assert!(!text.contains("private") && !text.contains(&id) && !text.contains(&retained));
    let mut doc: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(doc["number"], 1);
    assert_eq!(doc["previous"], "0".repeat(64));
    let hash = doc["hash"].take();
    doc["hash"] = json!("0".repeat(64));
    assert_eq!(hash, hex::encode(Sha256::digest(doc.to_string())));
    let records = doc["records"].as_array().unwrap();
    assert_eq!(records.len(), 3);
    assert_eq!(records[0]["kind"], "reveal");
    assert_eq!(records[0]["class"], "denied");
    assert_eq!(records[0]["redacted"], false);
    assert_eq!(records[0]["rows_out"], 13);
    assert_eq!(records[1]["kind"], "unlisted");
    assert_eq!(records[1]["via"], "unlisted");
    assert!(records[1].get("class").is_none());
    assert_eq!(records[2]["gap"], "retention");
    // Both writes and retention must complete while the sender owns its lock.
    let missed = store.journal(&tenant, event.clone()).await.unwrap();
    sqlx::query("DELETE FROM matrix.journal WHERE tenant_id=$1 AND id=$2")
        .bind(&tenant)
        .bind(&id)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE matrix.audit_export_events SET indexed_at=now()-interval '31 days' WHERE tenant_id=$1 AND journal_id=$2")
        .bind(&tenant).bind(&missed).execute(pool).await.unwrap();
    assert!(sweep(pool).await.unwrap() >= 1);
    drop(attempt);
    let changed = Stream {
        form: Form::Https,
        name: tenant.clone(),
        definition: "different".into(),
        tenants: stream.tenants.clone(),
    };
    assert_eq!(
        changed
            .prepare(pool)
            .await
            .unwrap()
            .unwrap()
            .0
            .failure
            .as_deref(),
        Some("configuration")
    );
    assert!(changed.claim(pool).await.unwrap().is_none());
    let replay = stream.claim(pool).await.unwrap().unwrap();
    assert_eq!(bytes, replay.bytes);
    replay.complete().await.unwrap();
    stream.prepare(pool).await.unwrap();
    let next = stream.claim(pool).await.unwrap().unwrap();
    let doc: Value = serde_json::from_slice(&next.bytes).unwrap();
    assert_eq!(doc["number"], 2);
    assert_eq!(doc["previous"], hash);
    assert_eq!(doc["records"][0]["gap"], "retention");
    assert_eq!(doc["records"][0]["count"], 1);
    next.complete().await.unwrap();

    // A transaction that commits late must be read before a newer writer.
    let mut tx = pool.begin().await.unwrap();
    MatrixStore::write_journal(&mut *tx, &tenant, event.clone().rows(1))
        .await
        .unwrap();
    store.journal(&tenant, event.rows(2)).await.unwrap();
    assert!(!stream.prepare(pool).await.unwrap().unwrap().0.pending);
    tx.commit().await.unwrap();
    stream.prepare(pool).await.unwrap();
    let next = stream.claim(pool).await.unwrap().unwrap();
    let doc: Value = serde_json::from_slice(&next.bytes).unwrap();
    assert_eq!(doc["records"][0]["rows_out"], 1);
    assert_eq!(doc["records"][1]["rows_out"], 2);
    next.complete().await.unwrap();

    // A refused role check records the operation the caller attempted.
    let kinds = [
        "query_document_run",
        "read_journal",
        "read_document_pass",
        "read_document_status",
        "read_document_skips",
        "read_document_denials",
        "read_effective_config",
        "read_job",
        "read_jobs",
        "read_report_activity",
        "read_report_budgets",
        "read_report_checkpoints",
        "read_report_drift",
        "read_report_queues",
        "read_report_refusals",
        "read_report_sync_runs",
        "read_report_verifications",
    ];
    for kind in kinds {
        store
            .journal(
                &tenant,
                JournalRecord::new(kind, "refused").via("server-console-shared"),
            )
            .await
            .unwrap();
    }
    stream.prepare(pool).await.unwrap();
    let sent = stream.claim(pool).await.unwrap().unwrap();
    let doc: Value = serde_json::from_slice(&sent.bytes).unwrap();
    let rows = doc["records"].as_array().unwrap();
    assert_eq!(rows.len(), kinds.len());
    for (row, kind) in rows.iter().zip(kinds) {
        assert_eq!(row["kind"], kind);
        assert_eq!(row["via"], "server-console-shared");
    }
    sent.complete().await.unwrap();
}
