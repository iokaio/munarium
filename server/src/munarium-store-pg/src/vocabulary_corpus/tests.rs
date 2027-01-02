// SPDX-License-Identifier: Apache-2.0
use super::*;
use crate::PgStore;

const COLLECTION: &str = "col-many";
/// The forms change above four documents.
const SMALL: Limits = Limits {
    documents_in_old_form: 4,
    old_form_bytes: 1_073_741_819,
    few_documents: 10,
};

async fn fixture() -> Option<(PgStore, String)> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("unavailable: isolated PostgreSQL not configured");
        return None;
    };
    let tenant = format!("corpus-{}", uuid::Uuid::new_v4().simple());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    sqlx::query(
        "INSERT INTO collections (tenant_id, id, name, shape_ref) VALUES ($1, $2, $2, 'text@1')",
    )
    .bind(&tenant)
    .bind(COLLECTION)
    .execute(store.pool())
    .await
    .unwrap();
    Some((store, tenant))
}

async fn add(pool: &PgPool, tenant: &str, id: &str, hash: &str, media_type: &str) {
    sqlx::query(
        "INSERT INTO sources (tenant_id, source_id, filename, content_hash, media_type,
                              blob_uri, storage_backend, bytes_len)
         VALUES ($1, $2, $2, $3, $4, 'mem', 'mem', 1)",
    )
    .bind(tenant)
    .bind(id)
    .bind(hash)
    .bind(media_type)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO collection_sources (tenant_id, collection_id, source_id) VALUES ($1, $2, $3)",
    )
    .bind(tenant)
    .bind(COLLECTION)
    .bind(id)
    .execute(pool)
    .await
    .unwrap();
}

async fn deny(pool: &PgPool, tenant: &str, id: &str, denied: bool) {
    sqlx::query(
        "INSERT INTO source_retention (tenant_id, source_id, path, denied) VALUES ($1, $2, $2, $3)
         ON CONFLICT (tenant_id, source_id) DO UPDATE SET denied = excluded.denied",
    )
    .bind(tenant)
    .bind(id)
    .bind(denied)
    .execute(pool)
    .await
    .unwrap();
}

#[tokio::test]
async fn the_form_of_a_fingerprint_changes_only_where_no_server_pays_for_it() {
    let Some((store, tenant)) = fixture().await else {
        return;
    };
    let pool = store.pool();
    let read = async |stored: Option<&str>, new_form: bool, limits: Limits| {
        read_within(pool, &tenant, COLLECTION, stored, new_form, limits)
            .await
            .unwrap()
    };
    assert_eq!(read(None, true, SMALL).await.fingerprint, "");
    for (id, hash) in [("a", "1"), ("b", "2"), ("c", "3"), ("d", "4"), ("e", "4")] {
        add(pool, &tenant, id, hash, "text/plain").await;
    }
    // The value that earlier Servers compute and store.
    let old: String = sqlx::query_scalar("SELECT md5('a:1,b:2,c:3,d:4,e:4')")
        .fetch_one(pool)
        .await
        .unwrap();
    let larger = Limits {
        documents_in_old_form: 5,
        ..SMALL
    };
    assert_eq!(read(None, true, larger).await.fingerprint, old);
    assert_eq!(read(None, false, SMALL).await.fingerprint, old);
    let new = read(None, true, SMALL).await.fingerprint;
    assert!(new.starts_with("2:5:"), "{new}");
    // The text of the old form has 19 bytes, one comma less than documents.
    let exact = Limits {
        old_form_bytes: 19,
        ..SMALL
    };
    let too_long = Limits {
        old_form_bytes: 18,
        ..SMALL
    };
    assert_eq!(read(None, false, exact).await.fingerprint, old);
    assert_eq!(read(None, false, too_long).await.fingerprint, new);

    // A stored value is compared in its own form, and then follows the rule.
    for (stored, new_form, limits, unchanged, next) in [
        (&old, true, SMALL, true, &new),
        (&old, false, SMALL, true, &old),
        (&new, true, SMALL, true, &new),
        (&new, false, SMALL, true, &old),
        (&new, false, too_long, true, &new),
        (&old, false, too_long, false, &new),
    ] {
        let seen = read(Some(stored), new_form, limits).await;
        assert_eq!((seen.unchanged, &seen.fingerprint), (unchanged, next));
    }

    sqlx::query(
        "INSERT INTO collection_vocabularies
                (tenant_id, collection_id, vocabulary, revision, generated_from)
         VALUES ($1, $2, jsonb_build_object('corpus_fingerprint', $3::text, 'status', 'ready'), 7,
                 jsonb_build_object('fingerprint', $3::text, 'documents', 5,
                                    'sampled', 's', 'rules', 'r'))",
    )
    .bind(&tenant)
    .bind(COLLECTION)
    .bind(&old)
    .execute(pool)
    .await
    .unwrap();
    for (revision, expected) in [(6, &old), (7, &new)] {
        rewrite(pool, &tenant, COLLECTION, revision, &old, &new)
            .await
            .unwrap();
        let stored: (String, String, i64) = sqlx::query_as(
            "SELECT vocabulary->>'corpus_fingerprint', vocabulary->>'status', revision
               FROM collection_vocabularies WHERE tenant_id = $1 AND collection_id = $2",
        )
        .bind(&tenant)
        .bind(COLLECTION)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(stored, (expected.clone(), "ready".into(), 7));
        let found = basis(pool, &tenant, COLLECTION, expected).await.unwrap();
        assert_eq!(found.unwrap().documents, 5);
    }
    // It belongs to the vocabulary with its fingerprint only.
    let found = basis(pool, &tenant, COLLECTION, &old).await.unwrap();
    assert_eq!(found, None);

    // Each change is seen in both forms, and undoing it is seen as well.
    for (change, undo) in [
        // Two documents exchange their content.
        (
            "UPDATE sources SET content_hash = CASE source_id WHEN 'a' THEN '2' ELSE '1' END
              WHERE tenant_id = $1 AND source_id IN ('a', 'b')",
            "UPDATE sources SET content_hash = CASE source_id WHEN 'a' THEN '1' ELSE '2' END
              WHERE tenant_id = $1 AND source_id IN ('a', 'b')",
        ),
        // One of two documents with the same content leaves.
        (
            "DELETE FROM collection_sources WHERE tenant_id = $1 AND source_id = 'e'",
            "INSERT INTO collection_sources (tenant_id, collection_id, source_id)
             VALUES ($1, 'col-many', 'e')",
        ),
    ] {
        for (statement, unchanged) in [(change, false), (undo, true)] {
            sqlx::query(statement)
                .bind(&tenant)
                .execute(pool)
                .await
                .unwrap();
            for stored in [&old, &new] {
                let seen = read(Some(stored), true, SMALL).await;
                assert_eq!(seen.unchanged, unchanged, "{statement}");
            }
        }
    }
    for denied in [true, false] {
        deny(pool, &tenant, "c", denied).await;
        for stored in [&old, &new] {
            assert_eq!(read(Some(stored), true, SMALL).await.unchanged, !denied);
        }
    }
}

#[tokio::test]
async fn the_first_documents_of_each_type_are_those_of_the_whole_list() {
    let Some((store, tenant)) = fixture().await else {
        return;
    };
    let pool = store.pool();
    // The IDs come in an order that has nothing to do with the types.
    let mut all = Vec::new();
    for n in 0..120_u32 {
        let id = format!("src-{:04}", n * 7919 % 9973);
        let media_type = match n {
            n if n % 31 == 0 => "application/rare",
            n if n % 3 == 0 => "application/pdf",
            n if n % 20 == 1 => "application/json",
            _ => "text/plain",
        };
        add(pool, &tenant, &id, "1", media_type).await;
        if n % 13 == 5 {
            deny(pool, &tenant, &id, true).await;
        } else {
            all.push((id, media_type.to_string()));
        }
    }
    all.sort();
    let none: &[&str] = &[];
    for media_types in [
        none,
        &["application/rare", "text/plain", "image/absent"],
        &["image/absent"],
    ] {
        let media_types: Vec<String> = media_types.iter().map(|t| t.to_string()).collect();
        let permitted: Vec<_> = all
            .iter()
            .filter(|(_, t)| media_types.is_empty() || media_types.contains(t))
            .cloned()
            .collect();
        for few_documents in [0, 10, 1000] {
            let limits = Limits {
                few_documents,
                ..SMALL
            };
            let corpus = read_within(pool, &tenant, COLLECTION, None, true, limits)
                .await
                .unwrap();
            for limit in [1, 5, 200] {
                let first = async |each_type| {
                    corpus
                        .first(pool, &tenant, COLLECTION, &media_types, limit, each_type)
                        .await
                        .unwrap()
                };
                let expected: Vec<_> = permitted.iter().take(limit).cloned().collect();
                assert_eq!(first(false).await, expected);
                let mut names: Vec<_> = permitted.iter().map(|(_, t)| t).collect();
                names.sort();
                names.dedup();
                let mut expected = Vec::new();
                for name in names.into_iter().take(limit) {
                    expected.extend(
                        permitted
                            .iter()
                            .filter(|(_, t)| t == name)
                            .take(limit)
                            .cloned(),
                    );
                }
                expected.sort();
                let mut found = first(true).await;
                found.sort();
                assert_eq!(found, expected, "{few_documents} {limit} {media_types:?}");
            }
        }
    }
    let (denied, readable) = ("src-9676".to_string(), all[0].0.clone());
    assert!(!all.iter().any(|(id, _)| *id == denied));
    let ids = [denied, readable.clone(), "absent".into()];
    let found = hashes(pool, &tenant, COLLECTION, &ids, &[]).await.unwrap();
    assert_eq!(found, BTreeMap::from([(readable, "1".to_string())]));
    let other = ["image/absent".to_string()];
    let found = hashes(pool, &tenant, COLLECTION, &ids, &other)
        .await
        .unwrap();
    assert!(found.is_empty());
}
