// SPDX-License-Identifier: Apache-2.0
use super::*;

/// The documents have no content, so a generation that starts ends as failed,
/// without a model.
#[tokio::test]
async fn a_small_change_waits_only_while_the_sample_and_the_rules_are_the_same() {
    let Some((_database, config)) = crate::datastore_jobs::drain_tests::isolated_postgres().await
    else {
        return;
    };
    let state = AppState::new(config).await.unwrap();
    assert_eq!(state.vocabulary_change_percent, 1.0);
    let pool = state.pg_pool().unwrap();
    let id = state
        .retrieval_for("t")
        .unwrap()
        .ensure_collection("manuals", "text@1", 1, &["manuals".into()], None)
        .await
        .unwrap()
        .id;
    // Two documents are 1 percent.
    let add = async |from: i32, to: i32| {
        for statement in [
            "INSERT INTO sources (tenant_id, source_id, filename, content_hash, media_type,
                                  blob_uri, storage_backend, bytes_len)
             SELECT 't', 'src-' || n, 'src-' || n, 'h' || n, 'text/plain', 'mem', 'mem', 1
               FROM generate_series($2, $3) n WHERE $1 <> ''",
            "INSERT INTO collection_sources (tenant_id, collection_id, source_id, bound_at)
             SELECT 't', $1, 'src-' || n, now() - interval '2 minutes'
               FROM generate_series($2, $3) n",
        ] {
            sqlx::query(statement)
                .bind(&id)
                .bind(from)
                .bind(to)
                .execute(pool)
                .await
                .unwrap();
        }
    };
    add(1, 200).await;
    let config = settings(&state, "t").await.unwrap();
    let sampled = vec!["src-1".to_string(), "src-2".to_string()];
    let before = corpus(&state, "t", &id, None).await.unwrap();
    let hashes = vocabulary_corpus::hashes(pool, "t", &id, &sampled, &[])
        .await
        .unwrap();
    let basis = Basis {
        fingerprint: before.fingerprint.clone(),
        documents: before.documents,
        sampled: digest(&hashes).unwrap(),
        rules: rules(&config, &config.sampling, None).unwrap(),
    };
    let vocabulary = Vocabulary {
        groups: vec![vec!["purchase order".into(), "PO".into()]],
        origin: "generated".into(),
        status: "ready".into(),
        sampled_sources: sampled,
        corpus_fingerprint: before.fingerprint,
        ..Vocabulary::default()
    };
    // Looks at the collection as it was generated, and returns its state after.
    let look = async |generated_from: Option<&Basis>| -> String {
        sqlx::query(
            "INSERT INTO collection_vocabularies
                    (tenant_id, collection_id, vocabulary, generated_from)
             VALUES ('t', $1, $2, $3)
             ON CONFLICT (tenant_id, collection_id) DO UPDATE
                SET vocabulary = excluded.vocabulary, generated_from = excluded.generated_from,
                    attempted_at = NULL, lease_id = NULL, lease_until = NULL",
        )
        .bind(&id)
        .bind(serde_json::to_value(&vocabulary).unwrap())
        .bind(generated_from.map(|b| serde_json::to_value(b).unwrap()))
        .execute(pool)
        .await
        .unwrap();
        automatic_batch(&state, "t", None).await.unwrap();
        load(&state, "t", &id).await.unwrap().status
    };
    const STARTED: &str = "generation-failed";
    assert_eq!(look(Some(&basis)).await, "ready");
    add(201, 201).await;
    assert_eq!(look(Some(&basis)).await, "ready");
    // A vocabulary from an earlier Server has no basis, or that of another one.
    assert_eq!(look(None).await, STARTED);
    let other = Basis {
        fingerprint: "other".into(),
        ..basis.clone()
    };
    assert_eq!(look(Some(&other)).await, STARTED);
    // Changed rules let the waiting change start.
    let changed = |settings: &str| {
        sqlx::query(
            "INSERT INTO vocabulary_settings (tenant_id, settings) VALUES ('t', $1::text::jsonb)
             ON CONFLICT (tenant_id) DO UPDATE SET settings = excluded.settings",
        )
        .bind(settings.to_string())
        .execute(pool)
    };
    changed(r#"{"max_groups":3}"#).await.unwrap();
    assert_eq!(look(Some(&basis)).await, STARTED);
    changed("{}").await.unwrap();
    assert_eq!(look(Some(&basis)).await, "ready");
    // So does a sampled document with other content.
    let content = |hash: &str| {
        sqlx::query(
            "UPDATE sources SET content_hash = $1 WHERE tenant_id = 't' AND source_id = 'src-2'",
        )
        .bind(hash.to_string())
        .execute(pool)
    };
    content("new").await.unwrap();
    assert_eq!(look(Some(&basis)).await, STARTED);
    content("h2").await.unwrap();
    assert_eq!(look(Some(&basis)).await, "ready");
    // The second document reaches the share.
    add(202, 202).await;
    assert_eq!(look(Some(&basis)).await, STARTED);
}
