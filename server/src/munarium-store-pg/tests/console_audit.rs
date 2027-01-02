// SPDX-License-Identifier: Apache-2.0
//! One set of checks for both stores of console actions. The PostgreSQL part
//! needs an isolated MUNARIUM_TEST_DATABASE_URL.

use chrono::{DateTime, Duration, Utc};
use munarium_core::console_audit::*;
use munarium_core::Result;
use munarium_store_mem::console_audit::MemConsoleAudit;
use munarium_store_pg::{console_audit::PgConsoleAudit, PgStore};
use uuid::Uuid;

fn attempt(tenant: &str, at: DateTime<Utc>, auth_kind: &str) -> ConsoleAction {
    ConsoleAction {
        tenant_id: tenant.into(),
        id: Uuid::now_v7(),
        at,
        instance_id: "fixture".into(),
        session_id: Some("cs-fixture".into()),
        auth_kind: auth_kind.into(),
        issuer: Some("https://idp.example".into()),
        subject: Some(format!("{auth_kind}-operator")),
        display_name: Some("Operator".into()),
        product: "server".into(),
        action: "token.issue".into(),
        target: None,
        decision_id: Some("decision-1".into()),
        reason: Some("fixture".into()),
        outcome: UNKNOWN.into(),
        refusal_code: None,
        detail: None,
        duration_ms: None,
    }
}

fn finish(outcome: &str, code: Option<&str>, target: Option<&str>) -> Finish {
    Finish {
        outcome: outcome.into(),
        refusal_code: code.map(String::from),
        duration_ms: 7,
        target: target.map(String::from),
    }
}

fn message<T: std::fmt::Debug>(result: Result<T>) -> String {
    result.unwrap_err().to_string()
}

async fn check(store: &dyn ConsoleAuditStore) {
    let tenant = format!("audit-{}", Uuid::new_v4().simple());
    let other = format!("{tenant}-other");
    let start = DateTime::from_timestamp(1_800_000_000, 123_456_000).unwrap();
    // Two records of one moment are in the order of their IDs.
    let kinds = ["token", "break-glass", "bootstrap", "proxy", "oidc"];
    let mut rows: Vec<_> = kinds
        .iter()
        .enumerate()
        .map(|(n, kind)| attempt(&tenant, start + Duration::seconds(n as i64 / 2), kind))
        .collect();
    for row in &rows {
        store.begin(row.clone()).await.unwrap();
    }
    let foreign = attempt(&other, start, "token");
    store.begin(foreign.clone()).await.unwrap();
    rows.sort_by_key(|row| std::cmp::Reverse(row.position()));

    let all = Filter::default();
    assert_eq!(store.list(&tenant, all, 10).await.unwrap(), rows);
    assert_eq!(store.list(&other, all, 10).await.unwrap(), [foreign]);
    assert!(store.list("nobody", all, 10).await.unwrap().is_empty());

    // Pages meet without a gap or a repeated record.
    let first = store.list(&tenant, all, 2).await.unwrap();
    assert_eq!(first, rows[..2]);
    let before = Filter {
        before: Some(first[1].position()),
        ..all
    };
    assert_eq!(store.list(&tenant, before, 10).await.unwrap(), rows[2..]);

    // Only the open attempt of the same tenant can be finished, and once.
    let id = rows[0].id;
    let wrong = store.finish(&other, id, finish("ok", None, None));
    assert_eq!(message(wrong.await), missing().to_string());
    store
        .finish(&tenant, id, finish("ok", None, Some("tok-1")))
        .await
        .unwrap();
    let again = store.finish(&tenant, id, finish("failed", None, None));
    assert_eq!(message(again.await), missing().to_string());
    rows[0].outcome = "ok".into();
    rows[0].duration_ms = Some(7);
    rows[0].target = Some("tok-1".into());

    // A finish without a target keeps the recorded one.
    let mut with_target = attempt(&tenant, start + Duration::hours(1), "token");
    with_target.action = "token.revoke".into();
    with_target.target = Some("tok-2".into());
    store.begin(with_target.clone()).await.unwrap();
    store
        .finish(
            &tenant,
            with_target.id,
            finish("refused", Some("not-found"), None),
        )
        .await
        .unwrap();
    with_target.outcome = "refused".into();
    with_target.refusal_code = Some("not-found".into());
    with_target.duration_ms = Some(7);
    rows.insert(0, with_target);
    assert_eq!(store.list(&tenant, all, 10).await.unwrap(), rows);

    let second = start + Duration::seconds(1);
    for (filter, expected) in [
        (
            Filter {
                operator: Some("oidc-operator"),
                ..all
            },
            vec!["oidc"],
        ),
        (
            Filter {
                action: Some("token.revoke"),
                ..all
            },
            vec!["token"],
        ),
        (
            Filter {
                outcome: Some("refused"),
                ..all
            },
            vec!["token"],
        ),
        (
            Filter {
                product: Some("matrix"),
                ..all
            },
            vec![],
        ),
        (
            Filter {
                id: Some(rows[1].id),
                ..all
            },
            vec!["oidc"],
        ),
        // `from` is inclusive, `to` is not.
        (
            Filter {
                from: Some(second),
                to: Some(second + Duration::seconds(1)),
                ..all
            },
            vec!["bootstrap", "proxy"],
        ),
        (
            Filter {
                to: Some(second),
                ..all
            },
            vec!["break-glass", "token"],
        ),
    ] {
        let mut found: Vec<_> = store
            .list(&tenant, filter, 10)
            .await
            .unwrap()
            .into_iter()
            .map(|row| row.auth_kind)
            .collect();
        found.sort();
        assert_eq!(found, expected, "{filter:?}");
    }
}

#[tokio::test]
async fn memory() {
    check(&MemConsoleAudit::default()).await;
}

#[tokio::test]
async fn postgres() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("UNAVAILABLE: requires a disposable MUNARIUM_TEST_DATABASE_URL");
        return;
    };
    let store = PgStore::connect(&url, "audit-fixture").await.unwrap();
    check(&PgConsoleAudit::new(store.pool().clone())).await;
}
