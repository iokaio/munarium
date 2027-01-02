// SPDX-License-Identifier: Apache-2.0
//! Stored runbooks and the steps of their runs. Needs an isolated
//! MUNARIUM_TEST_DATABASE_URL.

use munarium_store_pg::runbooks::{self, Removal};
use munarium_store_pg::{runbook_runs, PgStore};
use serde_json::{json, Value};
use uuid::Uuid;

async fn store() -> Option<(PgStore, String)> {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: stored runbooks require PostgreSQL");
        return None;
    };
    let tenant = format!("runbook-{}", Uuid::new_v4().simple());
    Some((PgStore::connect(&url, &tenant).await.unwrap(), tenant))
}

/// Reference and status of the version that `buy` means.
async fn buy(store: &PgStore, tenant: &str, removed: bool) -> Option<(String, String)> {
    let found = runbooks::find(store.pool(), tenant, "buy", removed).await;
    found.unwrap().map(|r| (r.runbook_ref, r.status))
}

fn is(runbook: &str, status: &str) -> Option<(String, String)> {
    Some((runbook.into(), status.into()))
}

#[tokio::test]
async fn a_name_means_the_highest_version_that_was_not_removed() {
    let Some((store, tenant)) = store().await else {
        return;
    };
    let pool = store.pool();
    let other = format!("{tenant}-other");
    for tenant in [&tenant, &other] {
        for runbook in ["buy@9", "buy@10"] {
            runbooks::put(pool, tenant, runbook, "text").await.unwrap();
        }
    }
    assert_eq!(buy(&store, &tenant, false).await, is("buy@10", "active"));

    let removal = Removal {
        pool,
        tenant: &tenant,
        runbook_ref: "buy@10",
    };
    removal.request("rm-1", "u").await.unwrap();
    let (status, id, at) = removal.state().await.unwrap().unwrap();
    assert_eq!(
        (status.as_str(), id.as_deref()),
        ("remove_requested", Some("rm-1"))
    );
    assert!(at.is_some());
    removal.lapse().await.unwrap();
    assert_eq!(buy(&store, &tenant, false).await, is("buy@10", "active"));

    // A new text ends the request that was meant for the earlier one.
    removal.request("rm-2", "u").await.unwrap();
    runbooks::put(pool, &tenant, "buy@10", "new").await.unwrap();
    let state = removal.state().await.unwrap();
    assert_eq!(state, Some(("active".into(), None, None)));

    removal.finish().await.unwrap();
    assert_eq!(buy(&store, &tenant, false).await, is("buy@9", "active"));
    assert_eq!(buy(&store, &tenant, true).await, is("buy@10", "removed"));
    assert_eq!(buy(&store, &other, false).await, is("buy@10", "active"));
    assert_eq!(runbooks::list(pool, &tenant, false).await.unwrap().len(), 1);
    let versions = runbooks::versions(pool, &tenant, "buy").await.unwrap();
    assert_eq!(versions, ["buy@10", "buy@9"]);
}

#[tokio::test]
async fn a_step_keeps_its_detail_and_belongs_to_the_lineage_of_its_run() {
    let Some((store, tenant)) = store().await else {
        return;
    };
    let pool = store.pool();
    let steps = ["read".to_string(), "write".to_string()];
    let lease = runbook_runs::create(pool, &tenant, "run", "buy@1", Some("v1"), &steps, "a")
        .await
        .unwrap();
    let detail: Value =
        serde_json::from_str(r#"{"amount": 1.10, "id": 12345678901234567890}"#).unwrap();
    let set = |name, version_id, state, detail| {
        let lease = &lease;
        async move {
            let mut db = pool.acquire().await.unwrap();
            let step = runbook_runs::Step {
                ordinal: 0,
                name,
                version_id,
            };
            runbook_runs::set_step(&mut db, lease, step, state, detail)
                .await
                .unwrap()
        }
    };
    assert!(set("read", Some("v1"), "running", Some(&detail)).await);
    assert!(set("read", Some("v1"), "done", None).await);
    let other = json!({});
    assert!(!set("read", Some("v2"), "failed", Some(&other)).await);
    assert!(!set("write", Some("v1"), "failed", None).await);

    let stored = runbook_runs::steps(pool, &tenant, "run").await.unwrap();
    let stored: Vec<_> = stored
        .into_iter()
        .map(|s| (s.ordinal, s.name, s.state, s.detail))
        .collect();
    let expected = [
        (0, "read".into(), "done".into(), Some(detail.clone())),
        (1, "write".into(), "pending".into(), None),
    ];
    assert_eq!(stored, expected);
    let read = runbook_runs::step_detail(pool, &tenant, "run", "read");
    assert_eq!(read.await.unwrap(), Some(detail));
    let other = runbook_runs::find(pool, "other", "run").await.unwrap();
    assert!(other.is_none());
}
