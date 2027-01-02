// SPDX-License-Identifier: Apache-2.0
//! Uploads whose manifest came in one request. Needs an isolated
//! MUNARIUM_TEST_DATABASE_URL.

use munarium_store_pg::bulk::{single_manifest::Uploads, ManifestFile};
use munarium_store_pg::PgStore;
use uuid::Uuid;

fn file(name: &str, date: Option<&str>) -> ManifestFile {
    let hash = format!("{name:0>64}");
    (
        name.into(),
        hash,
        1,
        "text/plain".into(),
        date.map(Into::into),
    )
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|n| n.to_string()).collect()
}

#[tokio::test]
async fn a_session_keeps_its_outcomes_and_its_tenant() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: bulk uploads require PostgreSQL");
        return;
    };
    let tenant = format!("bulk-{}", Uuid::new_v4().simple());
    let other = format!("{tenant}-other");
    let store = PgStore::connect(&url, &tenant).await.unwrap();
    let (uploads, others) = (
        Uploads::new(store.pool(), &tenant),
        Uploads::new(store.pool(), &other),
    );
    let files = [
        file("a", Some("2026-02-03")),
        file("b", None),
        file("c", None),
    ];
    // One ID for both tenants: nothing may reach the other session.
    for upload in [&uploads, &others] {
        upload
            .open("blk-1", "u", Some("label"), &files)
            .await
            .unwrap();
    }

    uploads.skip("blk-1", &names(&["c"])).await.unwrap();
    let mark = |name, status, error| uploads.mark("blk-1", name, status, error, None);
    mark("a", "stored", None).await.unwrap();
    // The same chunk again: the file is present, and this session stored it.
    mark("a", "skipped_existing", None).await.unwrap();
    mark("b", "failed", Some("reason")).await.unwrap();
    assert_eq!(uploads.counts("blk-1").await.unwrap(), (1, 1, 0, 1));
    assert_eq!(others.counts("blk-1").await.unwrap(), (0, 0, 3, 0));
    let failed = vec![("b".to_string(), Some("reason".to_string()))];
    assert_eq!(uploads.failures("blk-1", 10).await.unwrap(), failed);
    assert_eq!(uploads.owed("blk-1").await.unwrap(), names(&["b"]));
    let landed = uploads.landed("blk-1").await.unwrap();
    let dates: Vec<_> = landed.iter().map(|(n, _, d)| (n.as_str(), d)).collect();
    assert_eq!(dates, [("a", &Some("2026-02-03".into())), ("c", &None)]);
    let declared = uploads
        .declared("blk-1", &names(&["b", "x"]))
        .await
        .unwrap();
    assert_eq!(declared.len(), 1);
    assert_eq!(
        declared["b"],
        (files[1].1.clone(), "text/plain".into(), None)
    );

    uploads.complete("blk-1").await.unwrap();
    let session = uploads.session("blk-1").await.unwrap().unwrap();
    assert_eq!((session.status.as_str(), session.total), ("completed", 3));
    assert!(session.completed_at.is_some());

    // A session whose time is over ends when somebody asks for it.
    sqlx::query(
        "UPDATE bulk_uploads SET expires_at = now() - interval '1 hour' WHERE tenant_id = ANY($1)",
    )
    .bind([&tenant, &other].map(String::as_str))
    .execute(store.pool())
    .await
    .unwrap();
    for _ in 0..2 {
        let session = others.session("blk-1").await.unwrap().unwrap();
        assert_eq!(session.status, "expired");
    }
    others.complete("blk-1").await.unwrap();
    let session = others.session("blk-1").await.unwrap().unwrap();
    assert_eq!(session.status, "expired");
    let session = uploads.session("blk-1").await.unwrap().unwrap();
    assert_eq!(session.status, "completed");
    assert!(uploads.session("blk-2").await.unwrap().is_none());
}
