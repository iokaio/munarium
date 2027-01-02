// SPDX-License-Identifier: Apache-2.0
//! Archiving is a prerequisite for retention only when explicitly registered.
//! This worker never waits for network I/O inside a database transaction.
use crate::table_work::Tables;
use munarium_core::{
    sources::{SourceKey, SourceStore},
    KernelError, Result,
};
use munarium_store_pg::interaction_archive::{claim, Lease};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use std::{sync::Arc, time::Duration};

pub(crate) fn start(
    workers: &crate::lifecycle::Workers,
    pool: PgPool,
    direct: Option<String>,
    days: u32,
    store: Arc<dyn SourceStore>,
    bodies: Option<super::bodies::Storage>,
) {
    workers.start(async move {
        loop {
            let (direct, bodies) = (direct.as_deref(), bodies.as_deref());
            let wait = match look(&pool, direct, days, store.as_ref(), bodies).await {
                Ok(true) => continue,
                Ok(false) => 300,
                Err(_) => {
                    // The error from a storage provider may contain a private URI.
                    tracing::warn!(
                        "Audit archive was not confirmed. Keeping the range and retrying later."
                    );
                    60
                }
            };
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    });
}

async fn verify(store: &dyn SourceStore, key: &SourceKey, bytes: &[u8]) -> Result<()> {
    if store.get_bounded(key, bytes.len()).await? != bytes {
        return Err(KernelError::Storage(
            "audit archive read-back differs".into(),
        ));
    }
    Ok(())
}

async fn put(store: &dyn SourceStore, path: &str, media_type: &str, bytes: &[u8]) -> Result<()> {
    let key = SourceKey::new("interactions", path, &crate::state::request_hash(bytes))?;
    tokio::time::timeout(Duration::from_secs(120), async {
        store.put(&key, media_type, bytes).await?;
        verify(store, &key, bytes).await
    })
    .await
    .map_err(|_| KernelError::Storage("audit archive timed out".into()))?
}

/// One look for a range to export. Claiming a range puts a trigger on it,
/// retiring it changes tables, and a new range is the owner's: see `table_work`.
async fn look(
    requests: &PgPool,
    direct: Option<&str>,
    days: u32,
    store: &dyn SourceStore,
    bodies: Option<&munarium_store_objects::audit_bodies::AuditBodies>,
) -> Result<bool> {
    let tables = Tables::open(requests, direct)
        .await
        .map_err(|_| KernelError::Storage("no connection for the owner".into()))?;
    let next = export_next(tables.pool(), days, store, bodies).await;
    tables.close().await;
    next
}

async fn export_next(
    pool: &PgPool,
    days: u32,
    store: &dyn SourceStore,
    bodies: Option<&munarium_store_objects::audit_bodies::AuditBodies>,
) -> Result<bool> {
    // Resume an earlier retirement before starting another upload.
    // Every cleanup call commits a bounded page or drops one cleared child.
    while munarium_store_pg::partitions::cleanup_audit(pool).await? {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let Some(lease) = claim(pool, days).await? else {
        return Ok(false);
    };
    export(pool, store, &lease, bodies).await?;
    munarium_store_pg::partitions::expire_audit(pool, days).await?;
    Ok(true)
}

async fn export(
    pool: &PgPool,
    store: &dyn SourceStore,
    lease: &Lease,
    bodies: Option<&munarium_store_objects::audit_bodies::AuditBodies>,
) -> Result<()> {
    let prefix = format!("{}/{}", lease.name, lease.ticket);
    let mut digest = Sha256::new();
    let mut after = None;
    let mut rows = 0_u64;
    let mut parts = 0_u64;
    loop {
        let page = lease.page(pool, after.as_ref(), 1024 * 1024).await?;
        if page.is_empty() {
            break;
        }
        let mut bytes = Vec::new();
        for (tenant, id, at, row) in page {
            let payload = archive_row(bodies, &tenant, &id, row).await?;
            bytes.extend_from_slice(payload.as_bytes());
            bytes.push(b'\n');
            after = Some((tenant, id, at));
            rows += 1;
        }
        digest.update(&bytes);
        put(
            store,
            &format!("{prefix}/{parts:012}.ndjson"),
            "application/x-ndjson",
            &bytes,
        )
        .await?;
        lease.renew(pool, None).await?;
        parts += 1;
    }
    let path = format!("{prefix}/manifest.json");
    let manifest = serde_json::json!({
        "version":1, "range":lease.name, "rows":rows, "parts":parts,
        "sha256":hex::encode(digest.finalize())
    })
    .to_string();
    put(store, &path, "application/json", manifest.as_bytes()).await?;
    lease
        .renew(pool, Some(&format!("interactions/{path}")))
        .await
}

// The archived copy is self-contained. The manifest authenticates the
// hydrated records, including the descriptors and both body digests.
pub(super) async fn archive_row(
    store: Option<&munarium_store_objects::audit_bodies::AuditBodies>,
    tenant: &str,
    id: &str,
    text: String,
) -> Result<String> {
    let missing = || KernelError::Storage("audit archive body unavailable".into());
    let mut row: serde_json::Value = serde_json::from_str(&text).map_err(|_| missing())?;
    if row["body_links"].is_null() {
        return Ok(text);
    }
    let links =
        super::bodies::Links::decode(row["body_links"].clone(), id).map_err(|_| missing())?;
    let mut request = Some(row["request"].take());
    let mut response = Some(row["response"].take());
    links
        .hydrate(
            store.ok_or_else(missing)?,
            tenant,
            &mut request,
            &mut response,
        )
        .await
        .map_err(|_| missing())?;
    row["request"] = request.unwrap_or_default();
    row["response"] = response.unwrap_or_default();
    Ok(row.to_string())
}

#[cfg(test)]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_archive_retires_for_a_role_that_does_not_own_the_tables() {
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let url = cfg.database_url.unwrap();
    let pg = munarium_store_pg::PgStore::connect(&url, "example")
        .await
        .unwrap();
    let owner = pg.pool();
    let role = format!("archive_{}", uuid::Uuid::new_v4().simple());
    sqlx::raw_sql(&format!(
        "CREATE ROLE {role} LOGIN PASSWORD 'throwaway';
         GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO {role};
         GRANT ALL ON ALL SEQUENCES IN SCHEMA public TO {role};
         -- As for a range that the owner makes later: the role may not read it.
         REVOKE SELECT ON interactions_prior FROM {role}"
    ))
    .execute(owner)
    .await
    .unwrap();
    let mut address = reqwest::Url::parse(&url).unwrap();
    address.set_username(&role).unwrap();
    address.set_password(Some("throwaway")).unwrap();
    let requests = PgPool::connect(address.as_str()).await.unwrap();
    let store = munarium_store_mem::MemSourceStore::new();
    munarium_store_pg::interaction_archive::register(&requests, "test")
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO interactions(tenant_id,id,created_at,uid,method,plane)
        VALUES('example','first',now()-interval '10 days','sample','GET','rest')",
    )
    .execute(&requests)
    .await
    .unwrap();

    // The range is detached, and dropped at the next look.
    assert!(look(&requests, Some(&url), 0, &store, None).await.unwrap());
    assert!(!look(&requests, Some(&url), 365, &store, None)
        .await
        .unwrap());
    let removed: bool = sqlx::query_scalar(
        "SELECT count(*) = 1 AND bool_and(to_regclass(relation_name::text) IS NULL)
           FROM interaction_archives",
    )
    .fetch_one(owner)
    .await
    .unwrap();
    assert!(removed);
    requests.close().await;
    sqlx::raw_sql(&format!("DROP OWNED BY {role}; DROP ROLE {role}"))
        .execute(owner)
        .await
        .unwrap();
}

#[cfg(test)]
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_archive_requires_verified_readback_before_retirement() {
    use munarium_store_pg::interaction_archive::register;
    let (_db, cfg) = crate::datastore_jobs::drain_tests::isolated_postgres()
        .await
        .unwrap();
    let pg = munarium_store_pg::PgStore::connect(cfg.database_url.as_deref().unwrap(), "example")
        .await
        .unwrap();
    let pool = pg.pool();
    let store = munarium_store_mem::MemSourceStore::new();
    register(pool, "test").await.unwrap();
    sqlx::query(
        "INSERT INTO interactions(tenant_id,id,created_at,uid,method,plane)
        VALUES('example','first',now()-interval '10 days','sample','GET','rest')",
    )
    .execute(pool)
    .await
    .unwrap();
    let lease = claim(pool, 0).await.unwrap().unwrap();
    let key = SourceKey::new(
        "interactions",
        "test.ndjson",
        &crate::state::request_hash(b"good"),
    )
    .unwrap();
    store
        .put(&key, "application/x-ndjson", b"oops")
        .await
        .unwrap();
    assert!(verify(&store, &key, b"good").await.is_err());
    let retire = || {
        sqlx::query_scalar::<_, i64>(
            "SELECT retire_interaction_ranges(clock_timestamp()-interval '1 millisecond')",
        )
        .fetch_one(pool)
    };
    assert_eq!(retire().await.unwrap(), 0);
    export(pool, &store, &lease, None).await.unwrap();
    let manifest: String = sqlx::query_scalar(
        "SELECT manifest FROM interaction_archives WHERE ticket=$1 AND verified_at IS NOT NULL",
    )
    .bind(lease.ticket)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(manifest.ends_with("/manifest.json"));
    assert_eq!(retire().await.unwrap(), 1);
    // Detach checkpoints the verified archive and leaves cleanup resumable.
    let detached = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM interaction_retirements r JOIN interaction_archives a
          USING (relation_name) WHERE a.ticket=$1 AND a.retired_at IS NOT NULL)",
    )
    .bind(lease.ticket)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(detached);
    assert!(!export_next(pool, 365, &store, None).await.unwrap());
    let removed = sqlx::query_scalar::<_, bool>(
        "SELECT to_regclass(relation_name::text) IS NULL FROM interaction_archives WHERE ticket=$1",
    )
    .bind(lease.ticket)
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(removed);
}
