// SPDX-License-Identifier: Apache-2.0
//! Run against a disposable, migrated primary and a direct physical follower.
//! An external fixture controls replay and promotion. Test code has only the
//! read login on the standby, with no statistics or administration grant.
use super::{
    decisions::{IndexDecision, SearchQuestion},
    PgRetrieval,
};
use munarium_store_pg::position::ReplicaReads;
use sqlx::PgPool;
use std::time::Duration;

async fn index(pg: &PgRetrieval) -> IndexDecision {
    pg.search_decisions(SearchQuestion {
        references: &["books"],
        pin: None,
        token: None,
    })
    .await
    .unwrap()
    .collections[0][0]
        .index
        .clone()
}

async fn control(pool: &PgPool, step: &str) {
    eprintln!("replica-test: {step}");
    tokio::time::timeout(Duration::from_secs(60), async {
        while !sqlx::query_scalar::<_, bool>(
            "SELECT EXISTS (SELECT FROM replica_test_actions WHERE action=$1)",
        )
        .bind(step)
        .fetch_one(pool)
        .await
        .unwrap()
        {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
#[ignore = "requires an isolated primary, physical standby and replay controller"]
async fn physical_standby() {
    let writer = std::env::var("MUNARIUM_TEST_DATABASE_URL").unwrap();
    let reader = std::env::var("MUNARIUM_TEST_REPLICA_URL").unwrap();
    let pool = PgPool::connect(&writer).await.unwrap();
    let prepared =
        PgRetrieval::prepare_query("planet", &Default::default(), &crate::LocalHashEmbedder);
    assert!(prepared.embedding.is_some());
    let insert_chunk = async |version: &str, chunk: &str| {
        let embedding = pgvector::Vector::from(prepared.embedding.as_ref().unwrap().to_vec());
        sqlx::query("INSERT INTO collection_chunks
            (tenant_id,collection_id,index_version_id,chunk_id,source_id,source_hash,ordinal,text,embedding)
            VALUES ('test','books',$1,$2,'s','h',0,'planet',$3)")
            .bind(version).bind(chunk).bind(embedding).execute(&pool).await.unwrap();
    };
    sqlx::raw_sql("INSERT INTO collections(tenant_id,id,name,shape_ref) VALUES ('test','books','books','paragraph');
        INSERT INTO index_versions(tenant_id,id,shape_ref,manifest,active,collection_id)
            VALUES ('test','first','paragraph','{}',true,'books');
        CREATE TABLE replica_test_chunks PARTITION OF collection_chunks FOR VALUES IN ('books');")
        .execute(&pool).await.unwrap();
    insert_chunk("first", "one").await;

    // The unconfigured decision must execute exactly once, with no extra
    // command or projected WAL column. Count only this isolated database.
    let calls = || {
        sqlx::query_as::<_,(i64,i64)>(
        "SELECT sum(calls)::bigint, COALESCE(sum(calls) FILTER (WHERE query LIKE 'SELECT asked.position,%'
            AND query NOT LIKE '%replica_position%'),0)::bigint
         FROM pg_stat_statements WHERE dbid=(SELECT oid FROM pg_database WHERE datname=current_database())
           AND query NOT LIKE '%pg_stat_statements%'").fetch_one(&pool)
    };
    let plain = PgRetrieval::new(pool.clone(), "test");
    let before = calls().await.unwrap();
    assert!(index(&plain).await.position.is_none());
    let after = calls().await.unwrap();
    assert_eq!((after.0 - before.0, after.1 - before.1), (1, 1));

    let reads = ReplicaReads::new(&reader, "replica_ops.receiver", 1);
    let primary = reads
        .primary_options()
        .max_connections(1)
        .connect(&writer)
        .await
        .unwrap();
    reads.register(&primary).await;
    let pg = PgRetrieval::new(primary.clone(), "test").with_replica_reads(reads.clone());
    let count = |event: &str| reads.counters().find(|(e, _)| *e == event).unwrap().1;
    let search = async |decision: &IndexDecision| {
        pg.search_collection_decided("books", &prepared, decision, None)
            .await
    };
    let first = index(&pg).await;
    assert!(first.position.is_some());
    control(&pool, "caught-up").await;
    let result = search(&first).await.unwrap();
    assert_eq!(result.hits.len(), 1);
    assert_eq!(result.hits[0].lexical_rank, Some(1));
    assert_eq!(result.hits[0].vector_rank, Some(1));
    assert_eq!(
        count("read"),
        1,
        "{:?}",
        reads.counters().collect::<Vec<_>>()
    );

    // Hold the only primary connection until the word rows have arrived,
    // then deny their source before the normal release check.
    let held = primary.acquire().await.unwrap();
    let denial = async {
        tokio::time::timeout(Duration::from_secs(30), async {
            while count("read") < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        sqlx::query("INSERT INTO source_retention(tenant_id,source_id,path,denied) VALUES ('test','s','example',true)")
            .execute(&pool).await.unwrap();
        drop(held);
    };
    let (answer, ()) = tokio::join!(search(&first), denial);
    assert_eq!(
        answer.unwrap_err().to_string(),
        munarium_store_pg::source_retention::denied().to_string()
    );
    sqlx::query(
        "UPDATE source_retention SET denied=false WHERE tenant_id='test' AND source_id='s'",
    )
    .execute(&pool)
    .await
    .unwrap();

    control(&pool, "pause").await;
    sqlx::raw_sql(
        "UPDATE index_versions SET active=false WHERE tenant_id='test' AND id='first';
        INSERT INTO index_versions(tenant_id,id,shape_ref,manifest,active,collection_id)
            VALUES ('test','next','paragraph','{}',true,'books');",
    )
    .execute(&pool)
    .await
    .unwrap();
    insert_chunk("next", "two").await;
    let next = index(&pg).await;
    // The paused standby still covers the previous pin. Confirm a recent
    // success after the external pause, immediately before the first miss.
    assert_eq!(search(&first).await.unwrap().hits[0].chunk_id, "one");
    assert_eq!(count("read"), 3);
    assert_eq!(search(&next).await.unwrap().hits[0].chunk_id, "two");
    assert_eq!(count("lag"), 1);
    assert_eq!(count("paused"), 0);
    tokio::time::sleep(Duration::from_millis(1050)).await;
    assert_eq!(search(&next).await.unwrap().hits[0].chunk_id, "two");
    assert_eq!(count("lag"), 2);
    assert_eq!(search(&next).await.unwrap().hits[0].chunk_id, "two");
    assert_eq!(count("paused"), 1);

    control(&pool, "resume").await;
    tokio::time::sleep(Duration::from_millis(1050)).await;
    assert_eq!(search(&next).await.unwrap().hits[0].chunk_id, "two");
    assert_eq!(count("probe"), 1);
    assert_eq!(count("read"), 4);
    // A later replay position on a different history cannot satisfy the pin.
    // Change only the marker in this isolated fixture, then put it back.
    sqlx::raw_sql(
        "CREATE TEMP TABLE saved_history AS TABLE replica_history;
                   UPDATE replica_history SET marker=gen_random_uuid()",
    )
    .execute(&primary)
    .await
    .unwrap();
    control(&pool, "different").await;
    assert_eq!(search(&next).await.unwrap().hits[0].chunk_id, "two");
    assert_eq!(count("history"), 1);
    sqlx::query("UPDATE replica_history SET marker=(SELECT marker FROM saved_history)")
        .execute(&primary)
        .await
        .unwrap();
    control(&pool, "restored").await;
    tokio::time::sleep(Duration::from_millis(1050)).await;
    assert_eq!(search(&next).await.unwrap().hits[0].chunk_id, "two");
    assert_eq!(count("read"), 5);
    control(&pool, "promote").await;
    assert_eq!(search(&next).await.unwrap().hits[0].chunk_id, "two");
    assert_eq!(count("history"), 2);
    assert_eq!(count("read"), 5);
}
