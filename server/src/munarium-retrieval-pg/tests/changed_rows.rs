// SPDX-License-Identifier: Apache-2.0
//! Versions that store only the passages of changed documents.
use munarium_core::retrieval::SearchHit;
use munarium_retrieval_pg::{PgRetrieval, SearchParams};
use munarium_store_pg::PgStore;
use std::collections::BTreeSet;

async fn put(pg: &PgRetrieval, collection: &[&str], path: &str, text: &str) -> String {
    let (source, _, _) = pg
        .put_source("", "text/markdown", path, None, text.as_bytes())
        .await
        .unwrap();
    for collection in collection {
        pg.bind_source(collection, &source, None).await.unwrap();
    }
    source
}

fn text(name: &str, topic: &str) -> String {
    let line = format!("Report {name} describes the {topic} of plant {name} in detail. ");
    format!("{}\n\n{}", line.repeat(3), line.repeat(4))
}

async fn stored(pg: &PgRetrieval, version: &str) -> BTreeSet<String> {
    sqlx::query_scalar(
        "SELECT DISTINCT source_id FROM collection_chunks WHERE index_version_id = $1",
    )
    .bind(version)
    .fetch_all(pg.pool())
    .await
    .unwrap()
    .into_iter()
    .collect()
}

type Passage = (String, String, Vec<f32>, String, serde_json::Value);

async fn passages(pg: &PgRetrieval, collection: &str, version: &str) -> Vec<Passage> {
    let mut all = Vec::new();
    pg.export_collection_chunks(collection, version, |c| {
        all.push((
            c.chunk_id,
            c.text,
            c.embedding.unwrap_or_default(),
            c.source_path,
            c.metadata,
        ));
        Ok(())
    })
    .await
    .unwrap();
    all
}

async fn search(pg: &PgRetrieval, collection: &str, version: &str, query: &str) -> Vec<String> {
    let params = SearchParams {
        candidate_n: 200,
        top_k: 200,
        ..Default::default()
    };
    let found = pg
        .search_collection(collection, query, params, Some(version))
        .await
        .unwrap();
    let show = |h: &SearchHit| {
        format!(
            "{} {:.6} {} {}",
            h.chunk_id,
            h.score,
            h.source_path,
            h.metadata.is_some()
        )
    };
    found.hits.iter().map(show).collect()
}

async fn frequencies(pg: &PgRetrieval, version: &str) -> Vec<(String, i32, i32)> {
    sqlx::query_as(
        "SELECT lexeme, ndoc, nchunks FROM index_lexeme_frequency
          WHERE index_version_id = $1 ORDER BY lexeme",
    )
    .bind(version)
    .fetch_all(pg.pool())
    .await
    .unwrap()
}

/// Everything that a reader sees must be the same as from a complete version.
async fn assert_same(
    (pg, changes, version): (&PgRetrieval, &str, &str),
    (full, complete): (&str, &str),
) {
    assert_eq!(
        passages(pg, changes, version).await,
        passages(pg, full, complete).await
    );
    for query in ["steam boiler", "cooling water", "plant seven", "turbine"] {
        assert_eq!(
            search(pg, changes, version, query).await,
            search(pg, full, complete, query).await,
            "{query}"
        );
    }
    assert_eq!(
        frequencies(pg, version).await,
        frequencies(pg, complete).await
    );
    let verified = pg.verify_collection_index(version).await.unwrap();
    assert_eq!(
        verified,
        pg.verify_collection_index(complete).await.unwrap()
    );
    assert_eq!(verified["location_coverage"]["status"], "complete");
    assert_eq!(
        pg.version_facts(version).await.unwrap().chunks,
        pg.version_facts(complete).await.unwrap().chunks
    );
    let sources: Vec<String> = stored(pg, complete).await.into_iter().collect();
    assert_eq!(
        pg.pinned_source_hashes(version, Some(changes), &sources)
            .await
            .unwrap(),
        pg.pinned_source_hashes(complete, Some(full), &sources)
            .await
            .unwrap()
    );
}

#[tokio::test]
async fn a_version_with_changed_rows_reads_as_a_complete_one() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let tenant = format!("changed-{}", uuid::Uuid::new_v4());
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let full_pg = PgRetrieval::new(store.pool().clone(), &tenant).with_exact_spans(200);
    let pg = full_pg.clone().with_changed_rows_from(Some(10));
    let mut ids = Vec::new();
    for name in ["changes", "full"] {
        let made = pg.ensure_collection(name, "shape@1", 0, &[], None).await;
        ids.push(made.unwrap().id);
    }
    let (changes, full) = (ids[0].as_str(), ids[1].as_str());
    let both = [changes, full];
    let mut sources = Vec::new();
    for n in 0..20 {
        let topic = ["steam boiler", "cooling water", "turbine"][n % 3];
        let path = format!("reports/{n:02}.md");
        sources.push(put(&pg, &both, &path, &text(&format!("{n:02}"), topic)).await);
    }
    let build = async |seq: u64| {
        let new = pg.build_collection_index(changes, 200, seq, true).await;
        let complete = full_pg.build_collection_index(full, 200, seq, true).await;
        (new.unwrap().id, complete.unwrap().id)
    };
    let (base, base_full) = build(1).await;
    assert_eq!(stored(&pg, &base).await.len(), 20);
    let before = passages(&pg, changes, &base).await;

    // One document changes and gets shorter, one is removed, one is new.
    put(
        &pg,
        &both,
        "reports/03.md",
        "Plant seven has no boiler now.",
    )
    .await;
    for collection in both {
        sqlx::query(
            "DELETE FROM collection_sources
              WHERE tenant_id = $1 AND collection_id = $2 AND source_id = $3",
        )
        .bind(&tenant)
        .bind(collection)
        .bind(&sources[7])
        .execute(pg.pool())
        .await
        .unwrap();
    }
    let added = put(&pg, &both, "reports/20.md", &text("20", "cooling water")).await;
    let (second, second_full) = build(2).await;
    let own: BTreeSet<String> = [sources[3].clone(), added.clone()].into();
    assert_eq!(stored(&pg, &second).await, own);
    assert_same((&pg, changes, &second), (full, &second_full)).await;

    // The base keeps its own answer, also for the documents that changed.
    assert_eq!(passages(&pg, changes, &base).await, before);
    assert_eq!(
        search(&pg, changes, &base, "steam boiler").await,
        search(&pg, full, &base_full, "steam boiler").await
    );
    let mut replaced = own.clone();
    replaced.insert(sources[7].clone());
    let differs = pg.changed_documents(changes, &base, &second).await.unwrap();
    assert_eq!(differs.into_iter().collect::<BTreeSet<_>>(), replaced);

    // The next version has the same base.
    put(&pg, &both, "reports/04.md", &text("04", "new turbine")).await;
    let (third, third_full) = build(3).await;
    assert_eq!(stored(&pg, &third).await.len(), 3);
    assert_same((&pg, changes, &third), (full, &third_full)).await;
    let differs = pg.changed_documents(changes, &second, &third).await;
    assert_eq!(
        differs.unwrap().into_iter().collect::<Vec<_>>(),
        [sources[4].clone()]
    );

    // A certified answer that cites an unchanged passage of the third version
    // rests on a row of the base.
    let passage = format!("{}#0", sources[5]);
    let cited = before.iter().find(|p| p.0 == passage).unwrap();
    let hashes = pg
        .pinned_source_hashes(&third, Some(changes), &sources[5..6])
        .await
        .unwrap();
    let cited = serde_json::json!([{
        "collection_id": changes, "index_version": third, "source_id": sources[5],
        "source_path": cited.3, "source_hash": hashes[&sources[5]],
        "chunk_id": passage, "body": cited.1}]);
    let valid: Vec<serde_json::Value> = sqlx::query_scalar(include_str!(
        "../../munarium-store-pg/src/certified_answers/passages.sql"
    ))
    .bind(&tenant)
    .bind(cited)
    .bind(vec![changes])
    .fetch_all(pg.pool())
    .await
    .unwrap();
    assert_eq!(valid.len(), 1);
    let pins = serde_json::json!({"pins": {"passages": [{
        "collection_id": changes, "index_version": third, "chunk_id": passage}]}});
    sqlx::query(
        "INSERT INTO certified_answers
            (tenant_id, author, collections, source_ids, claim_ids, rule, match_key, contents)
         VALUES ($1, 'u', $2, $3, '{}', 'r', 'k', $4)",
    )
    .bind(&tenant)
    .bind(vec![changes])
    .bind(vec![&sources[5]])
    .bind(pins)
    .execute(pg.pool())
    .await
    .unwrap();
    sqlx::query(
        "UPDATE collection_chunks SET text = text || ' '
          WHERE tenant_id = $1 AND collection_id = $2 AND index_version_id = $3 AND chunk_id = $4",
    )
    .bind(&tenant)
    .bind(changes)
    .bind(&base)
    .bind(&passage)
    .execute(pg.pool())
    .await
    .unwrap();
    let state: String =
        sqlx::query_scalar("SELECT state FROM certified_answers WHERE tenant_id = $1")
            .bind(&tenant)
            .fetch_one(pg.pool())
            .await
            .unwrap();
    assert_eq!(state, "invalid");

    // The base stays while the active version reads it. An older release, or
    // anyone else, cannot delete its rows either.
    pg.retire_old_collection(changes, 0).await.unwrap();
    assert!(stored(&pg, &second).await.is_empty());
    assert_eq!(stored(&pg, &base).await.len(), 20);
    let refused =
        sqlx::query("DELETE FROM collection_chunks WHERE tenant_id = $1 AND index_version_id = $2")
            .bind(&tenant)
            .bind(&base)
            .execute(pg.pool())
            .await
            .unwrap_err();
    assert!(refused.to_string().contains(&third), "{refused}");

    // Before a return to an older release, a repeated build completes the
    // version in place.
    let again = pg.clone().with_changed_rows_from(None);
    let again = again.build_collection_index(changes, 200, 3, true).await;
    assert_eq!(again.unwrap().id, third);
    assert_eq!(stored(&pg, &third).await.len(), 20);
    let complete = passages(&pg, full, &third_full).await;
    let shown = |all: Vec<Passage>| all.into_iter().map(|p| (p.0, p.3, p.4)).collect::<Vec<_>>();
    assert_eq!(shown(passages(&pg, changes, &third).await), shown(complete));

    // Many changes give a complete version, and the old ones can go.
    for n in 8..16 {
        let path = format!("reports/{n:02}.md");
        put(&pg, &both, &path, &text(&format!("{n:02}"), "new pump")).await;
    }
    let (fourth, fourth_full) = build(4).await;
    assert_eq!(stored(&pg, &fourth).await.len(), 20);
    assert_same((&pg, changes, &fourth), (full, &fourth_full)).await;
    pg.retire_old_collection(changes, 0).await.unwrap();
    assert!(stored(&pg, &base).await.is_empty());
    assert!(stored(&pg, &third).await.is_empty());

    // A base that holds a denied document is not used again.
    sqlx::query(
        "INSERT INTO source_retention (tenant_id, source_id, path, denied)
         VALUES ($1, $2, 'reports/20.md', true)",
    )
    .bind(&tenant)
    .bind(&added)
    .execute(pg.pool())
    .await
    .unwrap();
    for collection in both {
        sqlx::query(
            "DELETE FROM collection_sources
              WHERE tenant_id = $1 AND collection_id = $2 AND source_id = $3",
        )
        .bind(&tenant)
        .bind(collection)
        .bind(&added)
        .execute(pg.pool())
        .await
        .unwrap();
    }
    let (fifth, _) = build(5).await;
    assert_eq!(stored(&pg, &fifth).await.len(), 19);
}
