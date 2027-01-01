// SPDX-License-Identifier: Apache-2.0
//! The same appends with each value of `MUNARIUM_GATE_READS`.
use crate::service::{append_events, GATE_READS};
use munarium_core::{chrono_gate::ChronologyRules, storage::StorageBackend};
use munarium_store_pg::{claim_values, gate_reads, gate_reads::GateReads, PgStore};
use serde_json::json;
use std::sync::atomic::Ordering;

/// What the appends gave, with the order of a claim in place of its random ID.
async fn appends(store: &dyn StorageBackend) -> Vec<String> {
    let mut state = 11u64;
    let mut pick = |n: usize| {
        state = state
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        (state >> 33) as usize % n
    };
    let parent = store.create_version(None, None).await.unwrap();
    let child = store.create_version(Some(&parent), None).await.unwrap();
    let shapes = crate::validation_cache::shape_registry(1 << 20);
    let (mut ids, mut results) = (Vec::<String>::new(), Vec::new());
    for turn in 0..150 {
        let version = [&parent, &child][usize::from(pick(3) > 0)];
        if pick(10) == 0 {
            let (subject, key) = (["a", "a.b"][pick(2)], ["c", "b.c"][pick(2)]);
            let anchor = store.lock_anchor(version, subject, key, ["1", "2"][pick(2)], None, None);
            ids.push(anchor.await.unwrap().id);
        }
        let requests: Vec<munarium_api_types::ProposeClaimRequest> = (0..=pick(3))
            .map(|_| {
                let replaced =
                    (pick(4) == 0 && !ids.is_empty()).then(|| ids[pick(ids.len())].clone());
                serde_json::from_value(json!({
                    "claim_type": (["fact", "fact", "correction"][pick(3)]),
                    "subject": (["a", "a.b", "A", "d"][pick(4)]),
                    "key": (["c", "b.c", "C"][pick(3)]),
                    "value": (["1", "2"][pick(2)]),
                    "supersedes_id": replaced,
                }))
                .unwrap()
            })
            .collect();
        let text = (pick(5) == 0).then_some("lorem ipsum");
        let result = append_events(store, &shapes, "t", version, &requests, text, None, None).await;
        let mut result = match result {
            Ok(done) => {
                ids.extend(done.claims.iter().map(|claim| claim.id.clone()));
                let rows: Vec<_> = done
                    .claims
                    .iter()
                    .map(|c| (&c.id, c.seq, c.status))
                    .collect();
                format!("{turn} {rows:?} {:?} {}", done.findings, done.head_seq)
            }
            Err(error) => format!("{turn} {error:?}"),
        };
        for (at, id) in ids.iter().enumerate() {
            result = result.replace(id, &format!("#{at}"));
        }
        for (name, version) in [("parent", &parent), ("child", &child)] {
            result = result.replace(version, name);
        }
        results.push(result);
    }
    results
}

/// A version with chronology rules reads all claims: the rule needs a fact with
/// another key than the proposed one.
async fn findings_with_chronology(store: &dyn StorageBackend) -> usize {
    let rules: ChronologyRules =
        serde_json::from_value(json!({"order": [{"before": "start_date", "after": "end_date"}]}))
            .unwrap();
    let version = store.create_version(None, None).await.unwrap();
    let shapes = crate::validation_cache::shape_registry(1 << 20);
    let mut found = 0;
    for (key, value) in [("start_date", "2020-05-01"), ("end_date", "2020-01-01")] {
        let request = serde_json::from_value(
            json!({"claim_type": "fact", "subject": "a", "key": key, "value": value}),
        )
        .unwrap();
        found = append_events(
            store,
            &shapes,
            "t",
            &version,
            &[request],
            None,
            None,
            Some(&rules),
        )
        .await
        .unwrap()
        .findings
        .iter()
        .filter(|finding| finding.rule_id.starts_with("gate.chronology"))
        .count();
    }
    found
}

#[tokio::test]
async fn appends_that_read_by_key_give_the_results_of_a_full_read() {
    use sqlx::Connection as _;
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("unavailable: isolated PostgreSQL not configured");
        return;
    };
    // The constraint would refuse claims that other tests write.
    let name = format!("gate_reads_{}", uuid::Uuid::new_v4().simple());
    let mut admin = sqlx::PgConnection::connect(&url).await.unwrap();
    sqlx::query(&format!("CREATE DATABASE {name}"))
        .execute(&mut admin)
        .await
        .unwrap();
    let own = format!("{}/{name}", url.rsplit_once('/').unwrap().0);
    let store = PgStore::connect(&own, "t").await.unwrap();
    claim_values::prepare(store.pool(), None).await.unwrap();
    assert!(gate_reads::prepare(store.pool(), None).await.unwrap());

    // No other test of this process reads by key.
    let count = |read: usize| GATE_READS[read].1.load(Ordering::Relaxed);
    let full = appends(&store).await;
    assert!(full.iter().any(|r| r.contains("gate.anchor-consistency")));
    assert!(full.iter().any(|r| r.contains("gate.ledger-conflict")));
    assert!(full.iter().any(|r| r.contains("gate.orphaned-reference")));
    assert_eq!(findings_with_chronology(&store).await, 1);
    assert_eq!((count(0), count(2)), (0, 0));

    let keyed = store.clone().with_gate_reads(GateReads::Keyed);
    assert_eq!(appends(&keyed).await, full);
    let by_key = count(0);
    assert!(by_key > 75, "{by_key}");
    assert_eq!(findings_with_chronology(&keyed).await, 1);
    assert_eq!(count(0), by_key);

    let compare = store.clone().with_gate_reads(GateReads::Compare);
    assert_eq!(appends(&compare).await, full);
    assert_eq!((count(0), count(2), count(3)), (by_key, by_key, 0));

    store.pool().close().await;
    sqlx::query(&format!("DROP DATABASE {name}"))
        .execute(&mut admin)
        .await
        .unwrap();
}
