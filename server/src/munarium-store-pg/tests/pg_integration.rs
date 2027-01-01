// SPDX-License-Identifier: Apache-2.0
//! Postgres integration tests. Skip (pass vacuously) when
//! MUNARIUM_TEST_DATABASE_URL is unset, so plain `cargo test --workspace` stays
//! green without a database; CI and local runs set it to the compose
//! postgres (postgres://munarium:munarium-dev@localhost:5433/munarium).

use munarium_core::storage::{NewClaim, StorageBackend};
use munarium_core::KernelError;
use munarium_store_pg::PgStore;
use std::sync::Arc;

fn test_url() -> Option<String> {
    std::env::var("MUNARIUM_TEST_DATABASE_URL").ok()
}

fn fresh_tenant(prefix: &str) -> String {
    format!(
        "{prefix}-{:x}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    )
}

/// The lineage_heads FOR UPDATE design validated under real concurrency:
/// two writers race the same expected_head; exactly one wins, the loser gets
/// a clean retryable HeadConflict, and the ledger stays gap-free.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_appends_serialize_on_lineage_head() {
    let Some(url) = test_url() else { return };
    let store = Arc::new(
        PgStore::connect(&url, &fresh_tenant("conc"))
            .await
            .expect("connect"),
    );
    let v = store.create_version(None, None).await.expect("version");

    for _round in 0..5 {
        let head = store.head(&v).await.expect("head");
        let (a, b) = tokio::join!(
            {
                let s = store.clone();
                let v = v.clone();
                async move {
                    s.append_claim(
                        &v,
                        NewClaim::fact("s", "k", &format!("a{head}")),
                        Some(head),
                    )
                    .await
                }
            },
            {
                let s = store.clone();
                let v = v.clone();
                async move {
                    s.append_claim(
                        &v,
                        NewClaim::fact("s", "k2", &format!("b{head}")),
                        Some(head),
                    )
                    .await
                }
            }
        );
        let winners = [&a, &b].iter().filter(|r| r.is_ok()).count();
        let conflicts = [&a, &b]
            .iter()
            .filter(|r| matches!(r, Err(KernelError::HeadConflict { .. })))
            .count();
        assert_eq!(
            (winners, conflicts),
            (1, 1),
            "exactly one writer must win per race: {a:?} / {b:?}"
        );
    }

    // seq is dense and monotonic: 5 winners => head 5, seqs 1..=5
    let head = store.head(&v).await.expect("head");
    assert_eq!(head, 5);
    let facts = store
        .slice_facts(&v, &munarium_core::ledger::FactQuery::default())
        .await
        .expect("slice");
    let mut seqs: Vec<u64> = facts.iter().map(|f| f.seq).collect();
    seqs.sort();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5]);
}

/// Cross-backend agreement: an identical command script produces identical
/// semantic views (facts, anchors, promises — head AND pinned) on MemStore
/// and PgStore. Ids differ; the comparison is over normalized content + seq.
#[tokio::test]
async fn pg_agrees_with_mem_reference() {
    let Some(url) = test_url() else { return };
    let pg = PgStore::connect(&url, &fresh_tenant("agree"))
        .await
        .expect("connect");
    let mem = munarium_store_mem::MemStore::new();

    async fn run_script(store: &dyn StorageBackend) -> String {
        let v1 = store.create_version(None, None).await.unwrap();
        let c1 = store
            .append_claim(&v1, NewClaim::fact("hero", "eyes", "green"), None)
            .await
            .unwrap();
        store
            .register_promise(&v1, "reveal", "setup", "open the letter", None, Some("ch3"))
            .await
            .unwrap();
        store
            .lock_anchor(&v1, "hero", "name", "Ansel", None, None)
            .await
            .unwrap();
        let v2 = store.create_version(Some(&v1), None).await.unwrap();
        let mut fix = NewClaim::fact("hero", "eyes", "blue");
        fix.claim_type = munarium_core::types::ClaimType::Correction;
        fix.supersedes_id = Some(c1.id);
        store.append_claim(&v2, fix, None).await.unwrap();
        store.fulfill_promise(&v2, "reveal").await.unwrap();
        v2
    }

    async fn view(store: &dyn StorageBackend, version: &str, pin: Option<u64>) -> Vec<String> {
        let facts = store
            .slice_facts(
                version,
                &munarium_core::ledger::FactQuery {
                    as_of_seq: pin,
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let mut out: Vec<String> = facts
            .iter()
            .map(|f| format!("F:{}@{}", f.normalized_text(), f.seq))
            .collect();
        for (k, a) in store.anchors(version, pin).await.unwrap() {
            out.push(format!("A:{k}={}@{}", a.locked_value, a.seq));
        }
        for p in store.promises(version, pin).await.unwrap() {
            out.push(format!("P:{}:{:?}@{}", p.key, p.status, p.seq));
        }
        out.sort();
        out
    }

    let pg_leaf = run_script(&pg).await;
    let mem_leaf = run_script(&mem).await;

    for pin in [None, Some(1), Some(2), Some(3)] {
        let pg_view = view(&pg, &pg_leaf, pin).await;
        let mem_view = view(&mem, &mem_leaf, pin).await;
        assert_eq!(pg_view, mem_view, "views must agree at pin {pin:?}");
    }
}

/// Findings persistence (2026-08-17): the pg store round-trips
/// record_findings/findings identically to the mem reference — same rows,
/// same pin behavior — so the two backends cannot drift on the new store.
#[tokio::test]
async fn findings_round_trip_agrees_with_the_mem_reference() {
    let Some(url) = test_url() else { return };
    let pg = PgStore::connect(&url, &fresh_tenant("find"))
        .await
        .expect("connect");
    let mem = munarium_store_mem::MemStore::new();

    let finding = munarium_core::types::GateFinding {
        rule_id: "gate.ledger-conflict".into(),
        severity: munarium_core::types::Severity::Block,
        message: "hero.eyes: 'blue' conflicts with established 'green'".into(),
        scope_path: Some("ch01".into()),
        detail: Some(serde_json::json!({ "existing": "green", "candidate": "blue" })),
    };
    let mut results = Vec::new();
    for store in [&pg as &dyn StorageBackend, &mem as &dyn StorageBackend] {
        let v = store.create_version(None, None).await.expect("version");
        store
            .record_findings(&v, 2, std::slice::from_ref(&finding))
            .await
            .expect("record");
        let all = store
            .findings(&v, &munarium_core::storage::FindingsQuery::default())
            .await
            .expect("read");
        let pinned_out = store
            .findings(
                &v,
                &munarium_core::storage::FindingsQuery {
                    as_of_seq: Some(1),
                    ..Default::default()
                },
            )
            .await
            .expect("pinned read");
        let by_rule = store
            .findings(
                &v,
                &munarium_core::storage::FindingsQuery {
                    rule_id: Some("gate.ledger-conflict".into()),
                    ..Default::default()
                },
            )
            .await
            .expect("rule read");
        results.push((all, pinned_out.len(), by_rule.len()));
    }
    let (pg_all, pg_pinned, pg_rule) = &results[0];
    let (mem_all, mem_pinned, mem_rule) = &results[1];
    assert_eq!(pg_all.len(), 1);
    assert_eq!(pg_all[0].seq, 2);
    assert_eq!(pg_all[0].finding, finding);
    assert_eq!(pg_all, mem_all, "backends must agree byte-for-byte");
    assert_eq!((pg_pinned, pg_rule), (mem_pinned, mem_rule));
    assert_eq!(*pg_pinned, 0, "a pin before the write bounds the store");
}

// ---------------------------------------------------------------------------
// The evidence plane, run against BOTH stores
// ---------------------------------------------------------------------------
//
// This tree uses runtime-checked SQL rather than `query!` macros, so the drift
// net is that the memory and Postgres stores answer the same scenarios
// identically. Each test below builds both backends and asserts the same
// property against each, which is why the assertions carry the backend name:
// a failure has to say WHICH store disagreed.
//
// The Postgres half skips when MUNARIUM_TEST_DATABASE_URL is unset, exactly
// like the rest of this file. The memory half always runs — so a semantic
// mistake in the shared logic fails on every developer's machine, and only a
// genuinely SQL-shaped mistake waits for CI.

mod evidence {
    use super::{fresh_tenant, test_url};
    use munarium_core::evidence::*;
    use munarium_store_mem::MemEvidenceStore;
    use munarium_store_pg::{PgEvidenceStore, PgStore};

    fn manifest(
        tenant: &str,
        logical: &str,
        level: i32,
        compartments: &[&str],
    ) -> EvidenceManifest {
        EvidenceManifest {
            contract_version: CONTRACT_VERSION.trim().to_string(),
            canon: "canon@1".into(),
            evidence_id: None,
            tenant: tenant.to_string(),
            kind: EvidenceKind::Table,
            logical_result_hash: format!("sha256:{logical}"),
            artifact_hash: format!("sha256:{}", "b".repeat(64)),
            bytes_len: 12,
            media_type: MEDIA_TYPE_CSV.into(),
            source: SourceRef {
                source_id: "crm".into(),
                source_version: 1,
                adapter: "postgres".into(),
                adapter_version: None,
                engine: None,
                driver: None,
            },
            versions: Versions {
                policy: Some("policy@3".into()),
                ..Default::default()
            },
            plan: None,
            schema: EvidenceSchema {
                columns: vec![EvidenceColumn {
                    id: "c1".into(),
                    name: "region".into(),
                    ty: ColumnType::String,
                    nullable: false,
                    scale: None,
                    unit: None,
                    additivity: None,
                    key: true,
                    element_type: None,
                }],
            },
            identity: EvidenceIdentity {
                row_id_rule: RowIdRule::Keys,
                order_by: vec![],
                rows: Some(1),
            },
            completeness: Completeness {
                truncated: false,
                declared_max_rows: None,
                rows_covered: None,
                rows_excluded: None,
                exclusion_reason: None,
            },
            redaction: None,
            snapshot_vector: vec![SnapshotMarker {
                source_id: "crm".into(),
                marker: None,
                isolation: None,
                started_at: None,
                ended_at: None,
                replay_level: "sealed_result".into(),
                replay_expires_at: None,
            }],
            freshness: None,
            execution: Execution {
                started_at: "2026-08-28T10:00:00Z".into(),
                ended_at: "2026-08-28T10:00:01Z".into(),
                effective_principal: None,
                statement_id: None,
            },
            authorization_class: AuthorizationClass {
                name: None,
                access_level: level,
                compartments: compartments.iter().map(|c| c.to_string()).collect(),
            },
            retention: None,
        }
    }

    fn artifact(m: EvidenceManifest, id: &str, state: EvidenceState) -> EvidenceArtifact {
        EvidenceArtifact {
            evidence_id: id.to_string(),
            tenant: m.tenant.clone(),
            state,
            manifest: m,
            blob_path: format!("evidence/{id}"),
            created_at: "2026-08-28T10:00:00.000Z".into(),
            committed_at: None,
        }
    }

    /// Both backends, as trait objects, so one body tests both. The Postgres
    /// entry is absent when no database is configured.
    ///
    /// **The skip is loud, and deliberately so.** Munarium Matrix's own
    /// Postgres conformance tier was vacuously green for a while because its
    /// setup turned any connection failure into a "no database" skip that
    /// reported as a pass — the tests said `ok` and had tested nothing. Two
    /// defenses against repeating that here:
    ///
    /// 1. The memory backend ALWAYS runs, so every one of these tests asserts
    ///    something real on every machine.
    /// 2. When `MUNARIUM_TEST_DATABASE_URL` **is** set, a connection failure
    ///    panics rather than skipping. Configuring a database and silently
    ///    getting the memory-only run is the exact failure mode that made the
    ///    Matrix tier lie.
    async fn backends() -> Vec<(&'static str, Box<dyn EvidenceStore>)> {
        let mut out: Vec<(&'static str, Box<dyn EvidenceStore>)> =
            vec![("mem", Box::new(MemEvidenceStore::new()))];
        match test_url() {
            Some(url) => {
                let base = PgStore::connect(&url, &fresh_tenant("ev")).await.expect(
                    "MUNARIUM_TEST_DATABASE_URL is set but the connection failed. This is a                      FAILURE, not a skip: a configured database that quietly falls back to                      memory is how a store tier reports green while testing nothing.",
                );
                out.push(("pg", Box::new(PgEvidenceStore::new(base.pool().clone()))));
            }
            None => eprintln!(
                "NOTE: MUNARIUM_TEST_DATABASE_URL is unset — this assertion ran against the                  MEMORY store only. The Postgres half is UNTESTED in this run."
            ),
        }
        out
    }

    #[tokio::test]
    async fn a_replayed_seal_is_one_artifact_on_every_backend() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let m = manifest(&tenant, &"1".repeat(64), 2, &["fin"]);

            let first = store
                .register(&artifact(m.clone(), "ev-a", EvidenceState::Committed), None)
                .await
                .expect("register");
            assert!(first.created, "[{name}] the first seal creates");

            // A DIFFERENT id, the SAME logical result: the domain key decides.
            let second = store
                .register(&artifact(m, "ev-b", EvidenceState::Committed), None)
                .await
                .expect("register");
            assert!(!second.created, "[{name}] a replay must not create");
            assert_eq!(
                first.evidence_id, second.evidence_id,
                "[{name}] a replay must resolve to the FIRST artifact"
            );
        }
    }

    #[tokio::test]
    async fn re_serializing_one_result_does_not_mint_a_second_artifact() {
        // The reason the two hashes are distinct: a CSV and a Parquet encoding
        // of one logical result are one artifact, not two.
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let a = manifest(&tenant, &"1".repeat(64), 2, &["fin"]);
            let mut b = a.clone();
            b.artifact_hash = format!("sha256:{}", "c".repeat(64));
            b.media_type = MEDIA_TYPE_PARQUET.into();

            let first = store
                .register(&artifact(a, "ev-a", EvidenceState::Committed), None)
                .await
                .expect("register");
            let second = store
                .register(&artifact(b, "ev-b", EvidenceState::Committed), None)
                .await
                .expect("register");
            assert_eq!(
                first.evidence_id, second.evidence_id,
                "[{name}] two serializations of one result are one artifact"
            );
        }
    }

    #[tokio::test]
    async fn a_different_authorization_class_is_a_different_artifact() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let low = manifest(&tenant, &"1".repeat(64), 2, &["fin"]);
            let high = manifest(&tenant, &"1".repeat(64), 9, &["fin"]);

            let a = store
                .register(&artifact(low, "ev-a", EvidenceState::Committed), None)
                .await
                .expect("register");
            let b = store
                .register(&artifact(high, "ev-b", EvidenceState::Committed), None)
                .await
                .expect("register");
            assert_ne!(
                a.evidence_id, b.evidence_id,
                "[{name}] the same rows under a different clearance are a different artifact"
            );
        }
    }

    #[tokio::test]
    async fn tenants_never_see_each_others_artifacts() {
        for (name, store) in backends().await {
            let mine = fresh_tenant("mine");
            let theirs = fresh_tenant("theirs");
            let m = manifest(&mine, &"1".repeat(64), 2, &["fin"]);
            store
                .register(&artifact(m, "ev-x", EvidenceState::Committed), None)
                .await
                .expect("register");

            assert!(
                store.get(&mine, "ev-x").await.expect("get").is_some(),
                "[{name}] the owning tenant sees it"
            );
            assert!(
                store.get(&theirs, "ev-x").await.expect("get").is_none(),
                "[{name}] another tenant must not, even with the exact id"
            );
        }
    }

    #[tokio::test]
    async fn a_grant_is_single_use_on_every_backend() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let m = manifest(&tenant, &"1".repeat(64), 2, &["fin"]);
            let grant = EvidenceGrant {
                grant_id: "gr-1".into(),
                evidence_id: "ev-a".into(),
                tenant: tenant.clone(),
                expires_at: "2099-01-01T00:00:00.000Z".into(),
                used_at: None,
            };
            store
                .register(&artifact(m, "ev-a", EvidenceState::Pending), Some(&grant))
                .await
                .expect("register");

            let now = "2026-08-28T10:00:00.000Z";
            for _ in 0..2 {
                assert!(
                    store
                        .grant_available(&tenant, "ev-a", "gr-1", now)
                        .await
                        .unwrap(),
                    "{name}"
                );
            }
            assert!(!store
                .grant_available(&tenant, "ev-other", "gr-1", now)
                .await
                .unwrap());
            assert!(!store
                .grant_available("other", "ev-a", "gr-1", now)
                .await
                .unwrap());
            assert!(
                store
                    .consume_grant(&tenant, "ev-a", "gr-1", now)
                    .await
                    .expect("consume")
                    .is_some(),
                "[{name}] the first spend succeeds"
            );
            assert!(!store
                .grant_available(&tenant, "ev-a", "gr-1", now)
                .await
                .unwrap());
            assert!(
                store
                    .consume_grant(&tenant, "ev-a", "gr-1", now)
                    .await
                    .expect("consume")
                    .is_none(),
                "[{name}] the second spend must fail — a grant is SINGLE use"
            );
        }
    }

    #[tokio::test]
    async fn an_expired_grant_is_refused() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let m = manifest(&tenant, &"1".repeat(64), 2, &["fin"]);
            let grant = EvidenceGrant {
                grant_id: "gr-old".into(),
                evidence_id: "ev-a".into(),
                tenant: tenant.clone(),
                expires_at: "2020-01-01T00:00:00.000Z".into(),
                used_at: None,
            };
            store
                .register(&artifact(m, "ev-a", EvidenceState::Pending), Some(&grant))
                .await
                .expect("register");
            assert!(!store
                .grant_available(&tenant, "ev-a", "gr-old", "2026-08-28T10:00:00.000Z")
                .await
                .unwrap());
            assert!(
                store
                    .consume_grant(&tenant, "ev-a", "gr-old", "2026-08-28T10:00:00.000Z")
                    .await
                    .expect("consume")
                    .is_none(),
                "[{name}] an expired grant must not spend"
            );
        }
    }

    #[tokio::test]
    async fn a_grant_bound_to_another_artifact_is_refused() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let m = manifest(&tenant, &"1".repeat(64), 2, &["fin"]);
            let grant = EvidenceGrant {
                grant_id: "gr-1".into(),
                evidence_id: "ev-a".into(),
                tenant: tenant.clone(),
                expires_at: "2099-01-01T00:00:00.000Z".into(),
                used_at: None,
            };
            store
                .register(&artifact(m, "ev-a", EvidenceState::Pending), Some(&grant))
                .await
                .expect("register");
            assert!(
                store
                    .consume_grant(&tenant, "ev-OTHER", "gr-1", "2026-08-28T10:00:00.000Z")
                    .await
                    .expect("consume")
                    .is_none(),
                "[{name}] a grant is bound to ONE artifact"
            );
        }
    }

    #[tokio::test]
    async fn a_replayed_commit_reports_false() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let m = manifest(&tenant, &"1".repeat(64), 2, &["fin"]);
            store
                .register(&artifact(m, "ev-a", EvidenceState::Pending), None)
                .await
                .expect("register");

            let at = "2026-08-28T11:00:00.000Z";
            assert!(
                store.commit(&tenant, "ev-a", at).await.expect("commit"),
                "[{name}] the first commit changes state"
            );
            assert!(
                !store.commit(&tenant, "ev-a", at).await.expect("commit"),
                "[{name}] a replayed commit must report false, not restamp the \
                 retention clock"
            );
            let stored = store.get(&tenant, "ev-a").await.expect("get").expect("row");
            assert_eq!(stored.state, EvidenceState::Committed, "[{name}]");
        }
    }

    #[tokio::test]
    async fn committing_an_unknown_artifact_is_not_found() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let err = store
                .commit(&tenant, "ev-nope", "2026-08-28T11:00:00.000Z")
                .await
                .expect_err("must fail");
            assert!(
                matches!(err, munarium_core::KernelError::NotFound { .. }),
                "[{name}] expected NotFound, got {err}"
            );
        }
    }

    #[tokio::test]
    async fn the_manifest_survives_the_round_trip_intact() {
        // The manifest IS the record; a store that silently reshaped it would
        // make every later citation argue with the one that sealed it.
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let m = manifest(&tenant, &"1".repeat(64), 2, &["fin", "hr"]);
            store
                .register(&artifact(m.clone(), "ev-a", EvidenceState::Committed), None)
                .await
                .expect("register");
            let back = store.get(&tenant, "ev-a").await.expect("get").expect("row");
            assert_eq!(back.manifest, m, "[{name}] the manifest must round-trip");
            assert_eq!(back.blob_path, "evidence/ev-a", "[{name}]");
        }
    }

    // -- retention (package 2) --------------------------------------------

    fn with_retention(
        mut m: EvidenceManifest,
        expires_at: Option<&str>,
        legal_hold: bool,
    ) -> EvidenceManifest {
        m.retention = Some(Retention {
            expires_at: expires_at.map(str::to_string),
            legal_hold,
            purged_at: None,
        });
        m
    }

    #[tokio::test]
    async fn only_expired_unheld_artifacts_are_due() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            // Expired and unheld — due.
            store
                .register(
                    &artifact(
                        with_retention(
                            manifest(&tenant, &"1".repeat(64), 2, &["fin"]),
                            Some("2020-01-01T00:00:00Z"),
                            false,
                        ),
                        "ev-due",
                        EvidenceState::Committed,
                    ),
                    None,
                )
                .await
                .expect("register");
            // Expired but HELD — not due, which is the point of a hold.
            store
                .register(
                    &artifact(
                        with_retention(
                            manifest(&tenant, &"2".repeat(64), 2, &["fin"]),
                            Some("2020-01-01T00:00:00Z"),
                            true,
                        ),
                        "ev-held",
                        EvidenceState::Committed,
                    ),
                    None,
                )
                .await
                .expect("register");
            // Not yet expired — not due.
            store
                .register(
                    &artifact(
                        with_retention(
                            manifest(&tenant, &"3".repeat(64), 2, &["fin"]),
                            Some("2099-01-01T00:00:00Z"),
                            false,
                        ),
                        "ev-fresh",
                        EvidenceState::Committed,
                    ),
                    None,
                )
                .await
                .expect("register");
            // NO retention block at all — never due. An artifact nobody gave a
            // lifetime to is kept, not guessed at.
            store
                .register(
                    &artifact(
                        manifest(&tenant, &"4".repeat(64), 2, &["fin"]),
                        "ev-forever",
                        EvidenceState::Committed,
                    ),
                    None,
                )
                .await
                .expect("register");

            let due = store
                .purge_due("2026-08-28T12:00:00Z", 100)
                .await
                .expect("purge_due");
            let ids: Vec<&str> = due
                .iter()
                .filter(|a| a.tenant == tenant)
                .map(|a| a.evidence_id.as_str())
                .collect();
            assert_eq!(
                ids,
                vec!["ev-due"],
                "[{name}] only the expired, unheld artifact is due"
            );
        }
    }

    #[tokio::test]
    async fn a_purge_is_claimed_once() {
        // N-replica safety: the mark is conditional, so two sweepers cannot
        // both claim the same row.
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            store
                .register(
                    &artifact(
                        with_retention(
                            manifest(&tenant, &"1".repeat(64), 2, &["fin"]),
                            Some("2020-01-01T00:00:00Z"),
                            false,
                        ),
                        "ev-a",
                        EvidenceState::Committed,
                    ),
                    None,
                )
                .await
                .expect("register");
            let at = "2026-08-28T12:00:00.000Z";
            assert!(
                store.mark_purged(&tenant, "ev-a", at).await.expect("mark"),
                "[{name}] the first claim wins"
            );
            assert!(
                !store.mark_purged(&tenant, "ev-a", at).await.expect("mark"),
                "[{name}] the second claim must lose"
            );
            let back = store.get(&tenant, "ev-a").await.expect("get").expect("row");
            assert_eq!(back.state, EvidenceState::Purged, "[{name}]");
            assert!(
                back.manifest.retention.as_ref().unwrap().purged_at.is_some(),
                "[{name}] the row survives a purge WITH purged_at, so citations                  resolve evidence-expired rather than not-found"
            );
        }
    }

    #[tokio::test]
    async fn a_hold_can_be_placed_and_lifted_after_sealing() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            store
                .register(
                    &artifact(
                        with_retention(
                            manifest(&tenant, &"1".repeat(64), 2, &["fin"]),
                            Some("2020-01-01T00:00:00Z"),
                            false,
                        ),
                        "ev-a",
                        EvidenceState::Committed,
                    ),
                    None,
                )
                .await
                .expect("register");

            assert!(store
                .set_legal_hold(&tenant, "ev-a", true)
                .await
                .expect("hold"));
            let due = store
                .purge_due("2026-08-28T12:00:00Z", 100)
                .await
                .expect("due");
            assert!(
                !due.iter().any(|a| a.tenant == tenant),
                "[{name}] a hold placed after sealing must stop the janitor"
            );
            let back = store.get(&tenant, "ev-a").await.expect("get").expect("row");
            assert!(
                back.manifest.retention.as_ref().unwrap().legal_hold,
                "[{name}] the read must reflect the hold"
            );

            assert!(store
                .set_legal_hold(&tenant, "ev-a", false)
                .await
                .expect("hold"));
            let due = store
                .purge_due("2026-08-28T12:00:00Z", 100)
                .await
                .expect("due");
            assert!(
                due.iter().any(|a| a.tenant == tenant),
                "[{name}] lifting the hold makes it due again"
            );

            assert!(
                !store
                    .set_legal_hold(&tenant, "ev-nope", true)
                    .await
                    .expect("hold"),
                "[{name}] an unknown artifact reports false"
            );
        }
    }

    #[tokio::test]
    async fn accesses_come_back_newest_first_and_capped() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("t");
            let m = manifest(&tenant, &"1".repeat(64), 2, &["fin"]);
            store
                .register(&artifact(m, "ev-a", EvidenceState::Committed), None)
                .await
                .expect("register");

            for (i, outcome) in ["ok", "denied", "ok"].iter().enumerate() {
                store
                    .record_access(&EvidenceAccess {
                        evidence_id: "ev-a".into(),
                        tenant: tenant.clone(),
                        uid: format!("u{i}"),
                        kind: "manifest".into(),
                        row_from: None,
                        row_limit: None,
                        outcome: (*outcome).to_string(),
                        at: format!("2026-08-28T1{i}:00:00.000Z"),
                        mcp_invocation_id: (i == 2).then(|| "mci-pg-parity".into()),
                    })
                    .await
                    .expect("record");
            }
            let rows = store.accesses(&tenant, "ev-a", 2).await.expect("accesses");
            assert_eq!(rows.len(), 2, "[{name}] the limit is honored");
            assert_eq!(rows[0].uid, "u2", "[{name}] newest first");
            assert_eq!(
                rows[0].mcp_invocation_id.as_deref(),
                Some("mci-pg-parity"),
                "[{name}] linked MCP invocation id round-trips"
            );
            assert_eq!(
                rows[1].mcp_invocation_id, None,
                "[{name}] unlinked access stays None"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Daily token budget parity (spending caps, migration 0029)
//
// Same discipline as the evidence parity block above: the memory backend
// always runs, the Postgres half panics rather than skips when a database is
// configured and unreachable, and every scenario runs against both so a
// failure says which store disagreed.
// ---------------------------------------------------------------------------

mod budget {
    use super::{fresh_tenant, test_url};
    use munarium_core::budget::{BudgetOutcome, BudgetStore};
    use munarium_store_mem::MemBudgetStore;
    use munarium_store_pg::{PgBudgetStore, PgStore};

    #[tokio::test]
    async fn late_corrections_preserve_history_enforce_debt_and_replay_exact_results() {
        use munarium_core::budget::BudgetCorrection;
        use munarium_core::provider::{UsageEvidence, UsageSource};
        for (backend, store) in backends().await {
            let tenant = fresh_tenant("correction");
            let BudgetOutcome::Granted(r) = store
                .reserve(&tenant, "cfg", "fast", 100, Some(150))
                .await
                .unwrap()
            else {
                panic!("grant")
            };
            let mut correction = BudgetCorrection {
                id: "late-1".into(),
                expected_revision: 0,
                accounted_units: 180,
                usage: UsageEvidence {
                    input_tokens: Some(160),
                    output_tokens: Some(20),
                    source: UsageSource::ProviderReported,
                },
                evidence_ref: "fictional-receipt-1".into(),
            };
            // A late observer must not race a live first settlement or resurrect released work.
            assert!(
                store.reconcile(&tenant, &r.id, &correction).await.is_err(),
                "{backend}"
            );
            store.settle(&r, None).await.unwrap();
            assert!(
                store
                    .reconcile("other-tenant", &r.id, &correction)
                    .await
                    .is_err(),
                "{backend}"
            );
            let first = store.reconcile(&tenant, &r.id, &correction).await.unwrap();
            assert_eq!(
                (first.revision, first.original_units, first.accounted_units),
                (1, Some(100), 180)
            );
            assert_eq!(first.day, r.day);
            assert!(matches!(
                store
                    .reserve(&tenant, "cfg", "fast", 1, Some(150))
                    .await
                    .unwrap(),
                BudgetOutcome::Exhausted { remaining: 0, .. }
            ));
            let second = BudgetCorrection {
                id: "late-2".into(),
                expected_revision: 1,
                accounted_units: 120,
                usage: UsageEvidence {
                    input_tokens: Some(100),
                    output_tokens: Some(20),
                    source: UsageSource::ProviderReported,
                },
                ..correction.clone()
            };
            let next = store.reconcile(&tenant, &r.id, &second).await.unwrap();
            assert_eq!(next.revision, 2);
            assert_eq!(
                store.reconcile(&tenant, &r.id, &correction).await.unwrap(),
                first,
                "replay returns the original revision, not the latest"
            );
            correction.accounted_units = 181;
            assert!(matches!(
                store.reconcile(&tenant, &r.id, &correction).await,
                Err(munarium_core::KernelError::IdempotencyMismatch)
            ));
            let stale = BudgetCorrection {
                id: "late-stale".into(),
                ..correction.clone()
            };
            assert!(matches!(
                store.reconcile(&tenant, &r.id, &stale).await,
                Err(munarium_core::KernelError::HeadConflict { .. })
            ));
            let partial = BudgetCorrection {
                id: "underestimate".into(),
                expected_revision: 2,
                accounted_units: 110,
                usage: UsageEvidence {
                    input_tokens: Some(1),
                    output_tokens: None,
                    source: UsageSource::Missing,
                },
                ..correction
            };
            assert!(store.reconcile(&tenant, &r.id, &partial).await.is_err());
            let history = store.adjustments(&tenant, &r.id).await.unwrap();
            assert_eq!(history.len(), 2);
            assert_eq!(history[0].previous.accounted_units, 100);
            assert_eq!(history[0].previous.usage, None);
            assert_eq!(history[1].previous, first);
            assert_eq!(history[1].result, next);
            assert!(store.adjustments("other-tenant", &r.id).await.is_err());
            let BudgetOutcome::Granted(released) = store
                .reserve(&tenant, "cfg", "fast", 1, Some(150))
                .await
                .unwrap()
            else {
                panic!("grant")
            };
            store.release(&released).await.unwrap();
            let correction = BudgetCorrection {
                expected_revision: 0,
                ..second
            };
            assert!(store
                .reconcile(&tenant, &released.id, &correction)
                .await
                .is_err());
            assert_eq!(
                store
                    .evidence(&tenant, &released.id)
                    .await
                    .unwrap()
                    .unwrap()
                    .state,
                "released"
            );
        }
    }

    #[tokio::test]
    async fn concurrent_late_evidence_has_one_winner() {
        use munarium_core::budget::BudgetCorrection;
        use munarium_core::provider::{UsageEvidence, UsageSource};
        for (_, store) in backends().await {
            let tenant = fresh_tenant("correction-race");
            let BudgetOutcome::Granted(r) = store
                .reserve(&tenant, "cfg", "fast", 10, Some(100))
                .await
                .unwrap()
            else {
                panic!("grant")
            };
            store.settle(&r, None).await.unwrap();
            let a = BudgetCorrection {
                id: "a".into(),
                expected_revision: 0,
                accounted_units: 20,
                usage: UsageEvidence {
                    input_tokens: Some(10),
                    output_tokens: Some(10),
                    source: UsageSource::ProviderReported,
                },
                evidence_ref: "fixture".into(),
            };
            let b = BudgetCorrection {
                id: "b".into(),
                ..a.clone()
            };
            let (a, b) = tokio::join!(
                store.reconcile(&tenant, &r.id, &a),
                store.reconcile(&tenant, &r.id, &b)
            );
            assert_eq!(usize::from(a.is_ok()) + usize::from(b.is_ok()), 1);
            assert_eq!(store.adjustments(&tenant, &r.id).await.unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn reconciliation_migration_preserves_prior_schema_rows() {
        let Some(url) = test_url() else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return;
        };
        let pool = sqlx::PgPool::connect(&url).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        let schema = format!("budget_upgrade_{}", uuid::Uuid::new_v4().simple());
        // Transaction-owned namespace: the existing migrated database and its
        // checksum history remain untouched. Rollback cleans all fixture DDL.
        sqlx::raw_sql(&format!(
            "CREATE SCHEMA {schema}; SET LOCAL search_path TO {schema};"
        ))
        .execute(&mut *tx)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0029_token_budgets.sql"))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0035_budget_usage_evidence.sql"))
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("INSERT INTO token_budget_reservations (id,tenant_id,config_name,tier,day,units,state) VALUES ('legacy','t','cfg','fast','2020-01-02',123,'settled')")
            .execute(&mut *tx).await.unwrap();
        sqlx::raw_sql(include_str!("../migrations/0038_budget_reconciliation.sql"))
            .execute(&mut *tx)
            .await
            .unwrap();
        let before: (i64, String, Option<i64>, Option<serde_json::Value>, i64, Option<String>) =
            sqlx::query_as("SELECT units,day::text,original_units,usage_evidence,evidence_revision,estimator_revision FROM token_budget_reservations WHERE id='legacy'")
                .fetch_one(&mut *tx).await.unwrap();
        assert_eq!(before, (123, "2020-01-02".into(), None, None, 0, None));
        // An old writer still inserts without either new column.
        sqlx::query("INSERT INTO token_budget_reservations (id,tenant_id,config_name,tier,day,units,state) VALUES ('old-writer','t','cfg','fast','2020-01-03',100,'held')")
            .execute(&mut *tx).await.unwrap();
        let revision: i64 = sqlx::query_scalar(
            "SELECT evidence_revision FROM token_budget_reservations WHERE id='old-writer'",
        )
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        assert_eq!(revision, 0);
        tx.rollback().await.unwrap();
    }

    /// The reservation of Server 1.6.0: it adds up the day under the lock.
    async fn older_server_reserves(
        pool: &sqlx::PgPool,
        tenant: &str,
        units: i64,
        limit: i64,
    ) -> Option<String> {
        let mut tx = pool.begin().await.unwrap();
        sqlx::query(
            "SELECT pg_advisory_xact_lock(hashtextextended($1 || '/' || $2 || '/' || $3, 0))",
        )
        .bind(tenant)
        .bind("cfg")
        .bind("fast")
        .execute(&mut *tx)
        .await
        .unwrap();
        let active: String = sqlx::query_scalar(
            "SELECT COALESCE(SUM(units), 0)::text FROM token_budget_reservations
              WHERE tenant_id = $1 AND config_name = 'cfg' AND tier = 'fast'
                AND day = (now() AT TIME ZONE 'utc')::date AND state <> 'released'",
        )
        .bind(tenant)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        if active.parse::<i64>().unwrap() + units > limit {
            return None;
        }
        let id = uuid::Uuid::new_v4().simple().to_string();
        sqlx::query(
            "INSERT INTO token_budget_reservations
                (id, tenant_id, config_name, tier, day, units, state, original_units, estimator_revision)
             VALUES ($1, $2, 'cfg', 'fast', (now() AT TIME ZONE 'utc')::date, $3, 'held', $3, NULL)",
        )
        .bind(&id)
        .bind(tenant)
        .bind(units)
        .execute(&mut *tx)
        .await
        .unwrap();
        tx.commit().await.unwrap();
        Some(id)
    }

    /// The counted tokens of today, which must equal the sum of the rows.
    async fn counted_today(pool: &sqlx::PgPool, tenant: &str) -> i64 {
        let (counted, sum): (i64, i64) = sqlx::query_as(
            "SELECT (SELECT units::bigint FROM token_budget_days
                      WHERE tenant_id = $1 AND config_name = 'cfg' AND tier = 'fast'
                        AND day = (now() AT TIME ZONE 'utc')::date),
                    (SELECT COALESCE(SUM(units), 0)::bigint FROM token_budget_reservations
                      WHERE tenant_id = $1 AND config_name = 'cfg' AND tier = 'fast'
                        AND day = (now() AT TIME ZONE 'utc')::date AND state <> 'released')",
        )
        .bind(tenant)
        .fetch_one(pool)
        .await
        .unwrap();
        assert_eq!(counted, sum);
        counted
    }

    /// An upgrade in the middle of a day, with a settlement in progress, and an
    /// older Server that goes on writing. Only the counter decides.
    #[tokio::test]
    async fn the_counted_day_survives_an_upgrade_and_an_older_server() {
        use munarium_core::budget::{BudgetCorrection, BudgetReservation};
        use munarium_core::provider::{UsageEvidence, UsageSource};
        let Some(url) = test_url() else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return;
        };
        // A filled database that has just got the migration.
        let schema = format!("budget_days_{}", uuid::Uuid::new_v4().simple());
        let options: sqlx::postgres::PgConnectOptions = url.parse().unwrap();
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(6)
            .connect_with(options.options([("search_path", schema.as_str())]))
            .await
            .unwrap();
        let t = "t";
        sqlx::raw_sql(&format!("CREATE SCHEMA {schema}"))
            .execute(&pool)
            .await
            .unwrap();
        for migration in [
            include_str!("../migrations/0029_token_budgets.sql"),
            include_str!("../migrations/0035_budget_usage_evidence.sql"),
            include_str!("../migrations/0038_budget_reconciliation.sql"),
        ] {
            sqlx::raw_sql(migration).execute(&pool).await.unwrap();
        }
        sqlx::query(
            "INSERT INTO token_budget_reservations (id, tenant_id, config_name, tier, day, units, state)
             SELECT v.id, 't', 'cfg', v.tier, (now() AT TIME ZONE 'utc')::date - v.age, v.units, v.state
               FROM (VALUES ('settled', 'fast', 0, 30, 'settled'), ('held', 'fast', 0, 10, 'held'),
                            ('released', 'fast', 0, 50, 'released'), ('before', 'fast', 1, 70, 'settled'),
                            ('other', 'capable', 0, 90, 'settled')) v(id, tier, age, units, state)",
        )
        .execute(&pool)
        .await
        .unwrap();
        sqlx::raw_sql(include_str!("../migrations/0148_token_budget_days.sql"))
            .execute(&pool)
            .await
            .unwrap();

        let store = PgBudgetStore::new(pool.clone());
        let mut settlement = pool.begin().await.unwrap();
        sqlx::query(
            "UPDATE token_budget_reservations SET state = 'settled', units = COALESCE($2, units),
                    settled_at = now()
              WHERE id = $1 AND state = 'held' AND tenant_id = 't'",
        )
        .bind("held")
        .bind(25_i64)
        .execute(&mut *settlement)
        .await
        .unwrap();
        let first = tokio::spawn({
            let store = store.clone();
            async move { store.reserve("t", "cfg", "fast", 5, Some(60)).await }
        });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        assert!(!first.is_finished(), "the settlement is not counted yet");
        settlement.commit().await.unwrap();
        let BudgetOutcome::Granted(first) = first.await.unwrap().unwrap() else {
            panic!("30 settled, 25 settled late and 5 new are 60");
        };
        assert_eq!(
            store.reserve(t, "cfg", "fast", 1, Some(60)).await.unwrap(),
            BudgetOutcome::Exhausted {
                requested: 1,
                remaining: 0,
                limit: 60
            }
        );
        assert_eq!(counted_today(&pool, t).await, 60);

        // Each change of either version is in the counter.
        let older = older_server_reserves(&pool, t, 15, 80).await.unwrap();
        assert!(older_server_reserves(&pool, t, 6, 80).await.is_none());
        assert_eq!(counted_today(&pool, t).await, 75);
        store.settle(&first, Some(2)).await.unwrap();
        store.settle(&first, Some(99)).await.unwrap();
        assert_eq!(counted_today(&pool, t).await, 72);
        store
            .release(&BudgetReservation {
                id: older,
                ..first.clone()
            })
            .await
            .unwrap();
        assert_eq!(counted_today(&pool, t).await, 57);
        let correction = |id: &str| BudgetCorrection {
            id: id.into(),
            expected_revision: 0,
            accounted_units: 120,
            usage: UsageEvidence {
                input_tokens: Some(100),
                output_tokens: Some(20),
                source: UsageSource::ProviderReported,
            },
            evidence_ref: "fixture".into(),
        };
        store
            .reconcile(t, "settled", &correction("a"))
            .await
            .unwrap();
        // A day that was never counted stays so, and today does not change.
        store
            .reconcile(t, "before", &correction("b"))
            .await
            .unwrap();
        assert_eq!(counted_today(&pool, t).await, 147);

        // No sum: with a changed counter the same rows give another answer.
        sqlx::query("UPDATE token_budget_days SET units = 1000 WHERE tier = 'fast'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(matches!(
            store
                .reserve(t, "cfg", "fast", 1, Some(1000))
                .await
                .unwrap(),
            BudgetOutcome::Exhausted { remaining: 0, .. }
        ));
        sqlx::raw_sql(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn an_older_and_a_newer_server_together_stay_within_the_ceiling() {
        let Some(url) = test_url() else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return;
        };
        let tenant = fresh_tenant("bud-mixed");
        let base = PgStore::connect(&url, &tenant).await.unwrap();
        let store = PgBudgetStore::new(base.pool().clone());
        let calls: Vec<_> = (0..40)
            .map(|n| {
                let (store, pool, tenant) = (store.clone(), base.pool().clone(), tenant.clone());
                tokio::spawn(async move {
                    if n % 2 == 0 {
                        older_server_reserves(&pool, &tenant, 2, 21).await.is_some()
                    } else {
                        let outcome = store.reserve(&tenant, "cfg", "fast", 2, Some(21)).await;
                        matches!(outcome.unwrap(), BudgetOutcome::Granted(_))
                    }
                })
            })
            .collect();
        let mut granted = 0;
        for call in calls {
            granted += i64::from(call.await.unwrap());
        }
        assert_eq!(granted, 10);
        assert_eq!(counted_today(base.pool(), &tenant).await, 20);
    }

    #[tokio::test]
    async fn correction_survives_reopen_and_preserves_unknown_legacy_originals() {
        use munarium_core::budget::BudgetCorrection;
        use munarium_core::provider::{UsageEvidence, UsageSource};
        let Some(url) = test_url() else {
            eprintln!("unavailable: isolated PostgreSQL not configured");
            return;
        };
        let tenant = fresh_tenant("legacy-correction");
        let pg = PgStore::connect(&url, &tenant).await.unwrap();
        let store = PgBudgetStore::new(pg.pool().clone());
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO token_budget_reservations (id,tenant_id,config_name,tier,day,units,state) VALUES ($1,$2,'cfg','fast',CURRENT_DATE - 1,100,'settled')")
            .bind(&id).bind(&tenant).execute(pg.pool()).await.unwrap();
        let original = store.evidence(&tenant, &id).await.unwrap().unwrap();
        assert_eq!(original.original_units, None);
        assert_eq!(original.estimator_revision, None);
        let corrected = store
            .reconcile(
                &tenant,
                &id,
                &BudgetCorrection {
                    id: "receipt-1".into(),
                    expected_revision: 0,
                    accounted_units: 200,
                    usage: UsageEvidence {
                        input_tokens: Some(180),
                        output_tokens: Some(20),
                        source: UsageSource::ProviderReported,
                    },
                    evidence_ref: "fixture".into(),
                },
            )
            .await
            .unwrap();
        assert_eq!(corrected.day, original.day);
        assert!(store.ledger(&tenant).await.unwrap().is_empty());
        let reopened = PgStore::connect(&url, &tenant).await.unwrap();
        let fresh = PgBudgetStore::new(reopened.pool().clone());
        assert_eq!(
            fresh.evidence(&tenant, &id).await.unwrap().unwrap(),
            corrected
        );
        assert_eq!(
            fresh.adjustments(&tenant, &id).await.unwrap()[0].previous,
            original
        );
        assert!(sqlx::query("UPDATE token_budget_adjustments SET id = 'tampered' WHERE tenant_id = $1 AND reservation_id = $2")
            .bind(&tenant).bind(&id).execute(pg.pool()).await.is_err());
        assert_eq!(
            fresh.adjustments(&tenant, &id).await.unwrap()[0]
                .correction
                .id,
            "receipt-1"
        );
    }

    async fn backends() -> Vec<(&'static str, Box<dyn BudgetStore>)> {
        budget_backends(false).await
    }

    async fn budget_backends(isolate_sweep: bool) -> Vec<(&'static str, Box<dyn BudgetStore>)> {
        let mut out: Vec<(&'static str, Box<dyn BudgetStore>)> =
            vec![("mem", Box::new(MemBudgetStore::new()))];
        match test_url() {
            Some(url) => {
                let base = PgStore::connect_with_pool_size(
                    &url,
                    &fresh_tenant("bud"),
                    if isolate_sweep { 1 } else { 10 },
                )
                .await
                .expect(
                    "MUNARIUM_TEST_DATABASE_URL is set but the connection failed. This is a \
                     FAILURE, not a skip: a configured database that quietly falls back to \
                     memory is how a store tier reports green while testing nothing.",
                );
                if isolate_sweep {
                    // Sweeping is global, not tenant-scoped. Shadow the migrated
                    // table on one dedicated connection so a zero-age sweep
                    // cannot settle other tests' held rows. PostgreSQL removes
                    // this temporary table when the connection closes. Other
                    // fixtures keep multi-connection pools for real races.
                    sqlx::raw_sql(
                        "CREATE TEMP TABLE token_budget_reservations \
                         (LIKE token_budget_reservations INCLUDING ALL); \
                         CREATE TRIGGER token_budget_counted \
                         AFTER INSERT OR DELETE OR UPDATE OF units, state \
                         ON token_budget_reservations \
                         FOR EACH ROW EXECUTE FUNCTION token_budget_count()",
                    )
                    .execute(base.pool())
                    .await
                    .expect("isolated budget sweep table");
                }
                out.push(("pg", Box::new(PgBudgetStore::new(base.pool().clone()))));
            }
            None => eprintln!(
                "NOTE: MUNARIUM_TEST_DATABASE_URL is unset — this assertion ran against the \
                 MEMORY store only. The Postgres half is UNTESTED in this run."
            ),
        }
        out
    }

    #[tokio::test]
    async fn durable_usage_evidence_parity() {
        use munarium_core::provider::{UsageEvidence, UsageSource};
        for (name, store) in budget_backends(true).await {
            for usage in [
                None,
                Some(UsageEvidence {
                    input_tokens: Some(0),
                    output_tokens: Some(0),
                    source: UsageSource::ProviderReported,
                }),
                Some(UsageEvidence {
                    input_tokens: None,
                    output_tokens: Some(15),
                    source: UsageSource::ProviderReported,
                }),
                Some(UsageEvidence {
                    input_tokens: None,
                    output_tokens: None,
                    source: UsageSource::Missing,
                }),
                Some(UsageEvidence {
                    input_tokens: None,
                    output_tokens: Some(3),
                    source: UsageSource::Malformed,
                }),
                Some(UsageEvidence {
                    input_tokens: Some(0),
                    output_tokens: Some(0),
                    source: UsageSource::LegacyUnverified,
                }),
            ] {
                let tenant = fresh_tenant("evidence");
                let BudgetOutcome::Granted(r) = store
                    .reserve(&tenant, "cfg", "fast", 10, Some(10))
                    .await
                    .unwrap()
                else {
                    panic!("grant")
                };
                let before = store.evidence(&tenant, &r.id).await.unwrap().unwrap();
                assert_eq!(before.original_units, Some(10), "{name}");
                assert_eq!(before.usage, None);
                assert!(store
                    .evidence("other-tenant", &r.id)
                    .await
                    .unwrap()
                    .is_none());
                let amount = usage.map(|u| u.accounted_units(10).unwrap());
                store.settle_with_evidence(&r, amount, usage).await.unwrap();
                let after = store.evidence(&tenant, &r.id).await.unwrap().unwrap();
                assert_eq!(after.original_units, Some(10));
                assert_eq!(after.accounted_units, amount.unwrap_or(10));
                assert_eq!(after.usage, usage);
                assert_eq!(after.state, "settled");
                store
                    .settle_with_evidence(&r, Some(999), None)
                    .await
                    .unwrap();
                store.release(&r).await.unwrap();
                assert_eq!(
                    store.evidence(&tenant, &r.id).await.unwrap().unwrap(),
                    after
                );
            }
            for release in [true, false] {
                let tenant = fresh_tenant("unresolved");
                let BudgetOutcome::Granted(r) = store
                    .reserve(&tenant, "cfg", "fast", 10, Some(10))
                    .await
                    .unwrap()
                else {
                    panic!("grant")
                };
                if release {
                    store.release(&r).await.unwrap();
                } else {
                    store.sweep_stale(0).await.unwrap();
                }
                store.settle_with_evidence(&r, Some(0), None).await.unwrap();
                let row = store.evidence(&tenant, &r.id).await.unwrap().unwrap();
                assert_eq!(row.original_units, Some(10));
                assert_eq!(row.accounted_units, 10);
                assert_eq!(row.usage, None);
                assert_eq!(row.state, if release { "released" } else { "settled" });
            }
        }
    }

    #[tokio::test]
    async fn usage_evidence_upgrade_preserves_legacy_unknowns() {
        let Some(url) = test_url() else {
            eprintln!("PostgreSQL upgrade NOT RUN: no MUNARIUM_TEST_DATABASE_URL");
            return;
        };
        // Temporary pre-upgrade table, isolated on one connection. Apply the
        // actual additive migration over a historical settled zero.
        let pool = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .connect(&url)
            .await
            .unwrap();
        sqlx::query("CREATE TEMP TABLE token_budget_reservations (id TEXT PRIMARY KEY, tenant_id TEXT, config_name TEXT, tier TEXT, day DATE, units BIGINT, state TEXT, settled_at TIMESTAMPTZ)").execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO token_budget_reservations (id, tenant_id, units, state) VALUES ('historical', 'legacy', 0, 'settled')").execute(&pool).await.unwrap();
        sqlx::raw_sql(include_str!("../migrations/0035_budget_usage_evidence.sql"))
            .execute(&pool)
            .await
            .unwrap();
        // This fixture stops at migration 0035. Read that schema directly;
        // the current adapter requires the subsequent reconciliation migration.
        let row: (Option<i64>, Option<serde_json::Value>, i64) = sqlx::query_as(
            "SELECT original_units, usage_evidence, units FROM token_budget_reservations WHERE id = 'historical'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row, (None, None, 0));
        // Old writers can still insert and settle with their original SQL.
        sqlx::query("INSERT INTO token_budget_reservations (id, tenant_id, units, state) VALUES ('old-writer', 'legacy', 10, 'held')").execute(&pool).await.unwrap();
        sqlx::query("UPDATE token_budget_reservations SET units = 0, state = 'settled' WHERE id = 'old-writer'").execute(&pool).await.unwrap();
        let row: (Option<i64>, Option<serde_json::Value>, i64) = sqlx::query_as(
            "SELECT original_units, usage_evidence, units FROM token_budget_reservations WHERE id = 'old-writer'",
        )
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(row, (None, None, 0));
        pool.close().await;
    }

    #[tokio::test]
    async fn conservative_settlement_is_idempotent_and_sweeps_stay_spent() {
        // Model another concurrently running test's live reservation. A sweep
        // fixture must not settle rows in the shared integration-test table.
        let neighbor = if let Some(url) = test_url() {
            let tenant = fresh_tenant("bud-neighbor");
            let base = PgStore::connect(&url, &tenant).await.unwrap();
            let store = PgBudgetStore::new(base.pool().clone());
            assert!(matches!(
                store
                    .reserve(&tenant, "cfg", "fast", 7, Some(10))
                    .await
                    .unwrap(),
                BudgetOutcome::Granted(_)
            ));
            Some((store, tenant))
        } else {
            None
        };
        for (name, store) in budget_backends(true).await {
            let tenant = fresh_tenant("bud-partial");
            let BudgetOutcome::Granted(r) = store
                .reserve(&tenant, "cfg", "fast", 10, Some(10))
                .await
                .unwrap()
            else {
                panic!("[{name}] grant");
            };
            store.settle(&r, Some(15)).await.unwrap();
            store.settle(&r, Some(0)).await.unwrap();
            let stale_tenant = fresh_tenant("bud-stale");
            assert!(matches!(
                store
                    .reserve(&stale_tenant, "cfg", "fast", 4, Some(10))
                    .await
                    .unwrap(),
                BudgetOutcome::Granted(_)
            ));
            assert_eq!(store.sweep_stale(3600).await.unwrap(), 0, "[{name}]");
            assert_eq!(store.sweep_stale(0).await.unwrap(), 1, "[{name}]");
            let swept = &store.ledger(&stale_tenant).await.unwrap()[0];
            assert_eq!((swept.held_units, swept.settled_units), (0, 4), "[{name}]");
            if let Some((neighbor, tenant)) = &neighbor {
                let row = &neighbor.ledger(tenant).await.unwrap()[0];
                assert_eq!(
                    (row.held_units, row.settled_units),
                    (7, 0),
                    "[{name}] sweep fixture changed another test's reservation"
                );
            }
            assert_eq!(
                store.ledger(&tenant).await.unwrap()[0].settled_units,
                15,
                "[{name}]"
            );
            assert!(matches!(
                store
                    .reserve(&tenant, "cfg", "fast", 1, Some(10))
                    .await
                    .unwrap(),
                BudgetOutcome::Exhausted { remaining: 0, .. }
            ));

            let tenant = fresh_tenant("bud-unknown");
            let BudgetOutcome::Granted(r) = store
                .reserve(&tenant, "cfg", "fast", 10, Some(10))
                .await
                .unwrap()
            else {
                panic!("[{name}] grant");
            };
            store.settle(&r, None).await.unwrap();
            store.settle(&r, Some(0)).await.unwrap();
            assert_eq!(
                store.ledger(&tenant).await.unwrap()[0].settled_units,
                10,
                "[{name}]"
            );
        }
    }

    #[tokio::test]
    async fn postgres_budget_integer_bounds_leave_failed_settlement_held() {
        let Some(url) = test_url() else {
            eprintln!("PostgreSQL integer bounds NOT RUN: no MUNARIUM_TEST_DATABASE_URL");
            return;
        };
        let tenant = fresh_tenant("bud-range");
        let base = PgStore::connect(&url, &tenant)
            .await
            .expect("configured test database must connect");
        let store = PgBudgetStore::new(base.pool().clone());
        let maximum = i64::MAX as u64;
        assert!(store
            .reserve(&tenant, "cfg", "fast", maximum + 1, Some(u64::MAX))
            .await
            .is_err());
        assert!(store.ledger(&tenant).await.unwrap().is_empty());
        let BudgetOutcome::Granted(r) = store
            .reserve(&tenant, "cfg", "fast", 10, Some(10))
            .await
            .unwrap()
        else {
            panic!("grant");
        };
        assert!(store.settle(&r, Some(maximum + 1)).await.is_err());
        let row = &store.ledger(&tenant).await.unwrap()[0];
        assert_eq!((row.held_units, row.settled_units), (10, 0));
        store.settle(&r, Some(maximum)).await.unwrap();
        assert_eq!(
            store.ledger(&tenant).await.unwrap()[0].settled_units,
            u128::from(maximum)
        );
        assert!(matches!(
            store
                .reserve(&tenant, "cfg", "fast", 1, Some(10))
                .await
                .unwrap(),
            BudgetOutcome::Exhausted { remaining: 0, .. }
        ));
    }

    #[tokio::test]
    async fn grants_until_the_ceiling_then_refuses_with_remaining() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("bud-ceiling");
            let first = store
                .reserve(&tenant, "demo-anthropic", "frontier", 600, Some(1000))
                .await
                .unwrap();
            assert!(matches!(first, BudgetOutcome::Granted(_)), "[{name}]");
            match store
                .reserve(&tenant, "demo-anthropic", "frontier", 600, Some(1000))
                .await
                .unwrap()
            {
                BudgetOutcome::Exhausted {
                    requested,
                    remaining,
                    limit,
                } => {
                    assert_eq!(requested, 600, "[{name}]");
                    assert_eq!(remaining, 400, "[{name}]");
                    assert_eq!(limit, 1000, "[{name}]");
                }
                other => panic!("[{name}] expected Exhausted, got {other:?}"),
            }
            // A different tier of the same config is its own scope.
            assert!(
                matches!(
                    store
                        .reserve(&tenant, "demo-anthropic", "fast", 600, Some(1000))
                        .await
                        .unwrap(),
                    BudgetOutcome::Granted(_)
                ),
                "[{name}]"
            );
        }
    }

    #[tokio::test]
    async fn settle_corrects_to_actuals_and_release_refunds() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("bud-settle");
            let BudgetOutcome::Granted(r) = store
                .reserve(&tenant, "cfg", "capable", 900, Some(1000))
                .await
                .unwrap()
            else {
                panic!("[{name}] expected grant");
            };
            store.settle(&r, Some(100)).await.unwrap();
            assert!(
                matches!(
                    store
                        .reserve(&tenant, "cfg", "capable", 800, Some(1000))
                        .await
                        .unwrap(),
                    BudgetOutcome::Granted(_)
                ),
                "[{name}] settling to actuals must free the estimate's headroom"
            );
            let BudgetOutcome::Granted(r2) = store
                .reserve(&tenant, "cfg", "fast", 1000, Some(1000))
                .await
                .unwrap()
            else {
                panic!("[{name}] expected grant");
            };
            store.release(&r2).await.unwrap();
            assert!(
                matches!(
                    store
                        .reserve(&tenant, "cfg", "fast", 1000, Some(1000))
                        .await
                        .unwrap(),
                    BudgetOutcome::Granted(_)
                ),
                "[{name}] release must refund the whole reservation"
            );
        }
    }

    #[tokio::test]
    async fn unlimited_writes_nothing_and_ledger_groups() {
        for (name, store) in backends().await {
            let tenant = fresh_tenant("bud-ledger");
            assert_eq!(
                store
                    .reserve(&tenant, "cfg", "frontier", 100, None)
                    .await
                    .unwrap(),
                BudgetOutcome::Unlimited,
                "[{name}]"
            );
            assert!(store.ledger(&tenant).await.unwrap().is_empty(), "[{name}]");
            let BudgetOutcome::Granted(r) = store
                .reserve(&tenant, "cfg", "frontier", 70, Some(1000))
                .await
                .unwrap()
            else {
                panic!("[{name}] expected grant");
            };
            store.settle(&r, Some(50)).await.unwrap();
            let BudgetOutcome::Granted(_) = store
                .reserve(&tenant, "cfg", "frontier", 30, Some(1000))
                .await
                .unwrap()
            else {
                panic!("[{name}] expected grant");
            };
            let rows = store.ledger(&tenant).await.unwrap();
            assert_eq!(rows.len(), 1, "[{name}]");
            assert_eq!(rows[0].settled_units, 50, "[{name}]");
            assert_eq!(rows[0].held_units, 30, "[{name}]");
            assert_eq!(rows[0].reservations, 2, "[{name}]");
        }
    }

    /// The Matrix race, re-run against OUR ledger: ten concurrent requests
    /// for 2 units against a ceiling of 10 must grant exactly five. Matrix
    /// measured SIX grants (12 units) before its advisory lock landed; the
    /// memory store passes by construction (one mutex), the Postgres store
    /// passes because of `pg_advisory_xact_lock` — remove the lock and this
    /// test is the one that fails.
    #[tokio::test]
    async fn concurrent_reserves_never_oversubscribe_the_ceiling() {
        for (name, store) in backends().await {
            let store: std::sync::Arc<dyn BudgetStore> = std::sync::Arc::from(store);
            let tenant = fresh_tenant("bud-race");
            let mut handles = Vec::new();
            for _ in 0..10 {
                let store = store.clone();
                let tenant = tenant.clone();
                handles.push(tokio::spawn(async move {
                    store
                        .reserve(&tenant, "cfg", "frontier", 2, Some(10))
                        .await
                        .unwrap()
                }));
            }
            let mut granted = 0;
            for h in handles {
                if matches!(h.await.unwrap(), BudgetOutcome::Granted(_)) {
                    granted += 1;
                }
            }
            assert_eq!(
                granted, 5,
                "[{name}] ceiling 10 / requests of 2: exactly five grants"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Per-call output-token budgets (max-tokens, migration 0031) — Postgres only:
// the memory store keeps its replacements in the server's registry, so there
// is no second backend to hold to parity here. Skips (silently, like the
// other pg-only tests) when no database is configured.
// ---------------------------------------------------------------------------

mod max_tokens {
    use super::{fresh_tenant, test_url};
    use munarium_store_pg::{PgMaxTokensStore, PgStore};

    #[tokio::test]
    async fn replace_is_a_whole_object_round_trip_never_a_merge() {
        let Some(url) = test_url() else { return };
        let base = PgStore::connect(&url, &fresh_tenant("mxt"))
            .await
            .expect("MUNARIUM_TEST_DATABASE_URL is set but the connection failed");
        let store = PgMaxTokensStore::new(base.pool().clone());
        let tenant = fresh_tenant("mxt-row");
        assert!(store.get(&tenant).await.unwrap().is_none());

        let first = serde_json::json!({
            "turn_completion": 4096, "query_expansion": 256, "complete_default": 1024,
            "healthai_probe": 512, "hierarchy_classifier": 32, "hierarchy_intent": 480,
            "runbook_advisory": 2048, "authoring_assist": 8192
        });
        let at1 = store.replace(&tenant, &first).await.unwrap();
        let (got, at) = store
            .get(&tenant)
            .await
            .unwrap()
            .expect("row after replace");
        assert_eq!(got, first);
        assert_eq!(at, at1);
        assert!(at1.ends_with('Z') && at1.contains('T'), "rfc3339: {at1}");

        // A second replace overwrites the WHOLE object: a field absent from
        // the new value is gone, not carried over.
        let second = serde_json::json!({ "turn_completion": 512 });
        let at2 = store.replace(&tenant, &second).await.unwrap();
        let (got, at) = store
            .get(&tenant)
            .await
            .unwrap()
            .expect("row after overwrite");
        assert_eq!(got, second);
        assert_eq!(at, at2);
        assert!(at2 >= at1, "updated_at moves forward: {at1} -> {at2}");

        // Another tenant is untouched.
        assert!(store
            .get(&fresh_tenant("mxt-other"))
            .await
            .unwrap()
            .is_none());
    }
}

/// Fixed workloads over independent pools qualify lineage serialization for
/// the transaction boundary also used by runbook checkpoints.
#[tokio::test]
async fn recovery_two_pools_seeded_batches() {
    let Some(url) = test_url() else { return };
    tokio::time::timeout(std::time::Duration::from_secs(60), async {
        for seed in [0x08_u64, 0x5eed_u64] {
            let tenant = fresh_tenant(&format!("p08-seed-{seed}"));
            let a = PgStore::connect(&url, &tenant).await.unwrap();
            let b = PgStore::connect(&url, &tenant).await.unwrap();
            let version = a.create_version(None, None).await.unwrap();
            let mut random = seed;
            let mut acknowledged = Vec::new();
            for round in 0..8 {
                random = random.wrapping_mul(6364136223846793005).wrapping_add(1);
                let batch = |side: &str, count: usize| (0..count).map(|i|
                    NewClaim::fact("recovery", &format!("{round}-{side}-{i}"), "observed")
                ).collect::<Vec<_>>();
                let left = batch("a", (random % 3 + 1) as usize);
                let right = batch("b", ((random >> 8) % 3 + 1) as usize);
                let head = a.head(&version).await.unwrap();
                let (ra, rb) = tokio::join!(
                    a.append_claims(&version, left.clone(), Some(head)),
                    b.append_claims(&version, right.clone(), Some(head))
                );
                let (winner, loser, retry) = match (ra, rb) {
                    (Ok(rows), Err(e)) => (rows, e, right),
                    (Err(e), Ok(rows)) => (rows, e, left),
                    other => panic!("seed={seed} round={round}: expected one winner: {other:?}"),
                };
                assert!(matches!(loser, KernelError::HeadConflict { .. }));
                assert!(winner.windows(2).all(|w| w[0].seq < w[1].seq));
                acknowledged.extend(winner);
                acknowledged.extend(b.append_claims(&version, retry, None).await.unwrap());
            }
            let reopened = PgStore::connect(&url, &tenant).await.unwrap();
            for claim in &acknowledged {
                let stored = reopened.get_claim(&claim.id).await.unwrap().unwrap();
                assert_eq!(stored.seq, claim.seq, "seed={seed}");
                assert_eq!(stored.key, claim.key);
                let event: String = sqlx::query_scalar("SELECT body->>'claim_id' FROM ledger_events WHERE tenant_id=$1 AND version_id=$2 AND seq=$3")
                    .bind(&tenant).bind(&version).bind(claim.seq as i64)
                    .fetch_one(reopened.pool()).await.unwrap();
                assert_eq!(event, claim.id);
            }
            let sequences: std::collections::BTreeSet<_> = acknowledged.iter().map(|c| c.seq).collect();
            assert_eq!(sequences.len(), acknowledged.len());
            assert_eq!(reopened.head(&version).await.unwrap(), *sequences.last().unwrap());
        }
    }).await.expect("bounded two-pool recovery qualification");
}
