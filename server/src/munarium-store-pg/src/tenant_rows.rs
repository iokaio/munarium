// SPDX-License-Identifier: Apache-2.0
//! Ledger reads work on connections that refuse every write, and the first
//! write makes the tenant row that the reads no longer make.
use super::*;
use munarium_core::storage::{load_snapshot, FindingsQuery};

#[tokio::test]
async fn reads_write_nothing_and_the_first_write_makes_the_tenant() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("unavailable: isolated PostgreSQL not configured");
        return;
    };
    let base = PgStore::connect(&url, DEFAULT_TENANT).await.unwrap();
    let tenant = format!("reads-{}", uuid::Uuid::new_v4().simple());
    let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
    let reader = PgStore {
        pool: session::pool_options()
            .max_connections(2)
            .connect_with(options.options([("default_transaction_read_only", "on")]))
            .await
            .unwrap(),
        tenant_id: DEFAULT_TENANT.into(),
        gate_reads: Default::default(),
        replicas: None,
        claims: Default::default(),
        meter: None,
    }
    .with_tenant(&tenant);
    let rows = || async {
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tenants WHERE id = $1")
            .bind(&tenant)
            .fetch_one(base.pool())
            .await
            .unwrap()
    };

    // Another tenant has this version, so it is unknown here.
    let foreign = base.create_version(None, None).await.unwrap();
    for error in [
        reader.head(&foreign).await.unwrap_err(),
        reader
            .slice_facts(&foreign, &FactQuery::default())
            .await
            .unwrap_err(),
    ] {
        assert!(matches!(
            error,
            KernelError::NotFound {
                kind: "version",
                ..
            }
        ));
    }
    assert_eq!(rows().await, 0);

    let writer = base.with_tenant(&tenant);
    assert_eq!(rows().await, 0);
    let version = writer.create_version(None, None).await.unwrap();
    assert_eq!(rows().await, 1);
    let child = writer.create_version(Some(&version), None).await.unwrap();
    let claim = writer
        .append_claim(&child, NewClaim::fact("hero", "name", "Ada"), None)
        .await
        .unwrap();

    assert_eq!(reader.lineage(&child).await.unwrap().len(), 2);
    assert_eq!(reader.head(&child).await.unwrap(), claim.seq);
    let facts = reader
        .slice_facts(&child, &FactQuery::default())
        .await
        .unwrap();
    assert_eq!(facts.len(), 1);
    assert!(reader.get_claim(&claim.id).await.unwrap().is_some());
    assert!(reader.superseded_by(&claim.id).await.unwrap().is_none());
    reader.version_metadata(&child).await.unwrap();
    reader
        .findings(&child, &FindingsQuery::default())
        .await
        .unwrap();
    // Anchors, promises, counters and digests.
    let snapshot = load_snapshot(&reader, &child, None, None, Some(claim.seq))
        .await
        .unwrap();
    assert_eq!(snapshot.facts.len(), 1);
    assert!(reader.create_version(None, None).await.is_err());
}
