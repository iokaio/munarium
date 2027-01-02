// SPDX-License-Identifier: Apache-2.0
//! The append of claims, events and findings in one call (migration 0150), on
//! a database that held a lineage before it.

use munarium_core::governance::GovernancePolicy;
use munarium_core::storage::{NewClaim, StorageBackend};
use munarium_core::types::{
    ClaimOrigin, ClaimStatus, ClaimType, GateFinding, Provenance, Severity,
};
use munarium_core::KernelError;
use munarium_store_pg::{claim_parts, claim_values, PgStore};
use serde_json::{json, Value};
use sqlx::{migrate::Migrator, postgres::PgConnectOptions, PgPool};
use std::time::Duration;

#[tokio::test]
async fn one_call_keeps_the_rules_of_the_ledger() {
    tokio::join!(on_own_database(false), on_own_database(true));
}

/// With `parts`, the claims are divided and only the one from before is in the
/// old part.
async fn on_own_database(parts: bool) {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("SKIPPED: MUNARIUM_TEST_DATABASE_URL is unset");
        return;
    };
    let admin = PgPool::connect(&url).await.unwrap();
    let name = format!("append_{}", uuid::Uuid::new_v4().simple());
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&admin)
        .await
        .unwrap();
    let options = url.parse::<PgConnectOptions>().unwrap().database(&name);
    let server = url.split('?').next().unwrap().rsplit_once('/').unwrap().0;
    let store_url = format!("{server}/{name}");
    let tasks = tokio::task::LocalSet::new();
    let result = tasks
        .run_until(async { tokio::task::spawn_local(check(options, store_url, parts)).await })
        .await;
    sqlx::query(&format!("DROP DATABASE {name} WITH (FORCE)"))
        .execute(&admin)
        .await
        .unwrap();
    result.unwrap();
}

async fn rows(pool: &PgPool) -> (i64, i64, i64, i64) {
    sqlx::query_as(
        "SELECT (SELECT count(*) FROM claims),(SELECT count(*) FROM ledger_events),
                (SELECT count(*) FROM gate_findings),
                (SELECT sum(current_seq)::bigint FROM lineage_heads)",
    )
    .fetch_one(pool)
    .await
    .unwrap()
}

fn finding(message: &str) -> GateFinding {
    GateFinding {
        rule_id: "test.rule".into(),
        severity: Severity::Warn,
        message: message.into(),
        scope_path: Some("a/b".into()),
        detail: Some(Value::Null),
    }
}

async fn check(options: PgConnectOptions, url: String, parts: bool) {
    let pool = PgPool::connect_with(options).await.unwrap();
    let mut before: Migrator = sqlx::migrate!("./migrations");
    before.migrations.to_mut().retain(|m| m.version < 150);
    before.run(&pool).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO tenants(id,slug) VALUES ('lake','lake');
         INSERT INTO memory_versions(tenant_id,id,lineage_root_id) VALUES ('lake','root','root');
         INSERT INTO lineage_heads(tenant_id,lineage_root_id,current_seq) VALUES ('lake','root',1);
         INSERT INTO claims(tenant_id,id,version_id,seq,claim_type,subject,key,value,status,provenance)
          VALUES ('lake','old','root',1,'fact','s','k','v','accepted','witnessed');",
    )
    .execute(&pool)
    .await
    .unwrap();
    let store = PgStore::connect(&url, "lake").await.unwrap();
    if parts {
        claim_values::prepare(&pool, None).await.unwrap();
        assert_eq!(
            claim_parts::prepare(&pool, None, 3).await.unwrap(),
            claim_parts::Parts::Ready(4)
        );
    }

    // Refused batches write nothing.
    let start = rows(&pool).await;
    let fact = |value: &str| NewClaim::fact("s", "k", value);
    let stale = store
        .append_evaluated_claims("root", vec![fact("x")], 0, &[finding("x")])
        .await;
    assert!(matches!(
        stale,
        Err(KernelError::HeadConflict {
            expected: 0,
            actual: 1
        })
    ));
    let mut missing = fact("y");
    missing.supersedes_id = Some("absent".into());
    let missing = store
        .append_claims("root", vec![fact("x"), missing], Some(1))
        .await;
    assert!(
        matches!(&missing, Err(KernelError::NotFound { kind: "claim", id }) if id == "absent"),
        "{missing:?}"
    );
    // The caller of the open transaction fails later and drops it.
    let (tx, claims) = store
        .append_claims_uncommitted("root", vec![fact("x")], None)
        .await
        .unwrap();
    assert_eq!(claims[0].seq, 2);
    drop(tx);
    assert_eq!(rows(&pool).await, start);

    same_rows_as_before(&store, &pool).await;

    // Two branches of one root at the same time: one number once in the
    // lineage, and each batch without a gap.
    let left = store.create_version(Some("root"), None).await.unwrap();
    let right = store.create_version(Some("root"), None).await.unwrap();
    let write = |version: String| {
        let store = store.with_tenant("lake");
        async move {
            let mut numbers = Vec::new();
            for _ in 0..10 {
                let pair = vec![NewClaim::fact("s", "l", "1"), NewClaim::fact("s", "l", "2")];
                let stored = store.append_claims(&version, pair, None).await.unwrap();
                assert_eq!(stored[1].seq, stored[0].seq + 1);
                assert!(numbers.last().is_none_or(|last| *last < stored[0].seq));
                numbers.extend(stored.iter().map(|c| c.seq));
            }
            numbers
        }
    };
    let (mut all, other) = tokio::join!(write(left), write(right));
    all.extend(other);
    all.sort();
    assert_eq!(all, (4..44).collect::<Vec<_>>());

    policy_changes_during_the_append(&store, &pool).await;
}

/// The event and the row of a claim with every field, and of one with none.
async fn same_rows_as_before(store: &PgStore, pool: &PgPool) {
    let origin = ClaimOrigin {
        kind: "connector".into(),
        source_id: "src".into(),
        mapping_version: "map@1".into(),
        row_key: "r1".into(),
        event_position: Some("12".into()),
        observed_at: None,
        evidence_id: None,
    };
    let full = NewClaim {
        claim_type: ClaimType::Correction,
        subject: " s ".into(),
        key: "k".into(),
        value: "ü=\"1\"".into(),
        scope_path: Some("a/b".into()),
        status: ClaimStatus::Disputed,
        provenance: Provenance::CoverageRepair,
        supersedes_id: Some("old".into()),
        entity_id: Some("e".into()),
        evidence: Some(Value::Null),
        confidence: Some(0.1),
        shape_ref: Some("shape@1".into()),
        origin: Some(origin),
    };
    let stored = store
        .append_evaluated_claims(
            "root",
            vec![full, NewClaim::fact("s", "k", "")],
            1,
            &[finding("one"), finding("two")],
        )
        .await
        .unwrap();
    let policy = GovernancePolicy::default();
    let event = json!({
        "claim_id": stored[0].id, "claim_type": "correction", "normalized": "s.k=ü=\"1\"",
        "event_schema_version": 2, "subject": " s ", "key": "k", "value": "ü=\"1\"",
        "governance_revision": policy.revision().unwrap(), "governance_policy": policy,
        "observed_head": 1, "scope_path": "a/b", "provenance": "coverage_repair",
        "entity_id": "e", "evidence": null, "confidence": 0.1, "shape_ref": "shape@1",
        "status": "disputed", "supersedes_id": "old",
        "origin": {"kind": "connector", "source_id": "src", "mapping_version": "map@1",
                   "row_key": "r1", "event_position": "12"},
    });
    let bodies: Vec<(i64, Value)> = sqlx::query_as(
        "SELECT seq,body FROM ledger_events WHERE event_type='claim.appended' ORDER BY tenant_seq",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(bodies[0], (2, event.clone()));
    let mut empty = event;
    for (key, value) in [
        ("claim_id", json!(stored[1].id)),
        ("claim_type", json!("fact")),
        ("normalized", json!("s.k=")),
        ("subject", json!("s")),
        ("value", json!("")),
        ("provenance", json!("witnessed")),
        ("status", json!("accepted")),
        ("scope_path", Value::Null),
        ("entity_id", Value::Null),
        ("confidence", Value::Null),
        ("shape_ref", Value::Null),
        ("supersedes_id", Value::Null),
        ("origin", Value::Null),
    ] {
        empty[key] = value;
    }
    assert_eq!(bodies[1], (3, empty));
    // SQL NULL and JSON null stay different in the columns.
    type Columns = (bool, bool, Option<f64>, Option<String>, Option<Value>);
    let columns: Vec<Columns> = sqlx::query_as(
        "SELECT evidence IS NULL, origin IS NULL, confidence, supersedes_id, origin
           FROM claims WHERE seq > 1 ORDER BY seq",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    assert_eq!(
        columns[0],
        (
            false,
            false,
            Some(0.1),
            Some("old".into()),
            Some(bodies[0].1["origin"].clone())
        )
    );
    assert_eq!(columns[1], (true, true, None, None, None));
    for claim in &stored {
        let read = store.get_claim(&claim.id).await.unwrap().unwrap();
        assert_eq!(json!(read), json!(claim));
    }
    let findings: Vec<(i64, String, String, String, bool)> = sqlx::query_as(
        "SELECT seq,message,severity,scope_path,detail IS NULL FROM gate_findings ORDER BY finding_id",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let row = |message: &str| (3, message.into(), "warn".into(), "a/b".into(), false);
    assert_eq!(findings, [row("one"), row("two")]);
}

/// A guard makes a stored policy immutable. Without it, findings made under
/// the old policy are refused and a plain append reads the new one.
async fn policy_changes_during_the_append(store: &PgStore, pool: &PgPool) {
    sqlx::query("ALTER TABLE memory_versions DISABLE TRIGGER governance_version_guard")
        .execute(pool)
        .await
        .unwrap();
    let head = store.head("root").await.unwrap();
    for (key, findings) in [("one", Some([finding("late")])), ("two", None)] {
        let policy: GovernancePolicy = serde_json::from_value(json!({"schema_version": 1,
            "values": [{"subject": "s", "key": key, "comparison": "exact-string-v1"}]}))
        .unwrap();
        let revision = policy.revision().unwrap();
        let before = rows(pool).await;
        let mut change = pool.begin().await.unwrap();
        sqlx::query("SELECT FROM lineage_heads WHERE lineage_root_id='root' FOR UPDATE")
            .execute(&mut *change)
            .await
            .unwrap();
        let writer = store.with_tenant("lake");
        let evaluated = findings.is_some();
        let append = tokio::spawn(async move {
            let claim = vec![NewClaim::fact("s", "k", "late")];
            match findings {
                Some(f) => {
                    writer
                        .append_evaluated_claims("root", claim, head, &f)
                        .await
                }
                None => writer.append_claims("root", claim, Some(head)).await,
            }
        });
        tokio::time::timeout(Duration::from_secs(10), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT EXISTS (SELECT FROM pg_stat_activity
                  WHERE datname=current_database() AND wait_event_type='Lock')",
            )
            .fetch_one(pool)
            .await
            .unwrap()
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the append waits for the lineage");
        sqlx::query("UPDATE memory_versions SET metadata=$1 WHERE id='root'")
            .bind(json!({"governance_policy": policy, "governance_revision": revision}))
            .execute(&mut *change)
            .await
            .unwrap();
        change.commit().await.unwrap();
        let result = append.await.unwrap();
        if evaluated {
            assert!(
                matches!(result, Err(KernelError::HeadConflict { .. })),
                "{result:?}"
            );
            assert_eq!(rows(pool).await, before);
        } else {
            let id = &result.unwrap()[0].id;
            let stamped: (String, Value) = sqlx::query_as(
                "SELECT c.governance_revision,e.body FROM claims c
                   JOIN ledger_events e ON e.body->>'claim_id'=c.id WHERE c.id=$1",
            )
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap();
            assert_eq!(stamped.0, revision);
            assert_eq!(stamped.1["governance_revision"], json!(revision));
            assert_eq!(stamped.1["governance_policy"], json!(policy));
        }
    }
}
