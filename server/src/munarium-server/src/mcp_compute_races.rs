// SPDX-License-Identifier: Apache-2.0
//! Change a single authority after upload, while the fake worker is paused.
use super::*;
use munarium_compute_wire::v1::{Failure, FailureKind};
use std::time::Duration;

async fn has_completion(f: &Example, outcome: &str) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM mcp_compute_completions WHERE
         tenant_id=$1 AND evidence_id=$2 AND outcome=$3 AND result_sha256 IS NULL)",
    )
    .bind(TENANT)
    .bind(&f.id)
    .bind(outcome)
    .fetch_one(f.pool())
    .await
    .unwrap()
}

fn signed(id: &str, ttl: u64) -> String {
    let mut claims = munarium_access::prepare_claims(
        "reader",
        TENANT,
        0,
        vec![],
        vec!["mcp".into(), "evidence_read".into(), "evidence_code".into()],
        None,
        Some(vec!["evidence".into()]),
        ttl,
        "external".into(),
    )
    .unwrap();
    claims.jti = id.to_owned();
    munarium_access::mint(SECRET, &claims).unwrap()
}

#[tokio::test]
async fn issuance_required_for_server_tokens_and_revocation_always_checked() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let mut f = example(&url, &fake, |_| {}).await;
    for id in ["", "  ", "tok-unrecorded", "ed-unrecorded"] {
        f.token = if id.starts_with("ed-") {
            f.signed_issuance(id)
        } else {
            signed(id, 3600)
        };
        assert_eq!(problem_slug(&f.run().await), "forbidden");
        assert_eq!(
            problem_slug(
                &f.call(
                    Revision::Modern,
                    json!({"mode":"describe","evidence_id":f.id})
                )
                .await
            ),
            "forbidden"
        );
    }
    assert_eq!(fake.table_bytes(), 0);
    f.token = signed("external-broker", 3600);
    assert_eq!(f.run().await["structuredContent"]["derived"], true);
    f.revoke().await;
    assert_eq!(problem_slug(&f.run().await), "token-revoked");
    assert_eq!(fake.table_bytes(), CSV_BYTES.len() as u64);
}

#[tokio::test]
async fn release_rechecks_authority_for_results_and_private_failure_text() {
    for (action, expected) in [
        ("revoke", "token-revoked"),
        ("delete", "forbidden"),
        ("switch", "mcp-tool-unavailable"),
        ("set", "mcp-tool-unavailable"),
        ("class", "evidence-forbidden"),
        ("expire", "token-expired"),
        ("other", ""),
        ("purge", "evidence-expired"),
    ] {
        let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
            return;
        };
        let mut fake = worker();
        let pause = fake.pause_after_upload();
        if action == "revoke" {
            fake.done.as_mut().unwrap().outcome = Some(Outcome::Failure(Failure::new(
                FailureKind::ProgramFailed,
                "",
                "private cell text",
            )));
        }
        let mut f = example(&url, &fake, |_| {}).await;
        if action == "expire" {
            f.token = signed("external", 2)
        }
        let change = async {
            tokio::time::timeout(Duration::from_secs(6), pause.wait())
                .await
                .expect("expected upload");
            match action {
                "revoke" => f.revoke().await,
                "delete" => {
                    sqlx::query("DELETE FROM access_tokens WHERE tenant_id=$1")
                        .bind(TENANT)
                        .execute(f.pool())
                        .await
                        .unwrap();
                }
                "switch" => crate::mcp_compute_switch::set_for_test(&f.app, TENANT, false).await,
                "other" => crate::mcp_compute_switch::set_for_test(&f.app, "other", false).await,
                "set" => {
                    crate::mcp_tool_sets::set_builtin_enabled(
                        &f.app,
                        TENANT,
                        "evidence",
                        false,
                        "ops",
                        Some("close"),
                    )
                    .await
                    .unwrap();
                }
                "expire" => tokio::time::sleep(Duration::from_secs(2)).await,
                "class" => {
                    sqlx::query("UPDATE evidence_artifacts SET manifest=jsonb_set(manifest,'{authorization_class,access_level}','5') WHERE tenant_id=$1 AND evidence_id=$2")
                      .bind(TENANT).bind(&f.id).execute(f.pool()).await.unwrap();
                }
                "purge" => {
                    sqlx::query("UPDATE evidence_artifacts SET state='purged',purged_at=clock_timestamp() WHERE tenant_id=$1 AND evidence_id=$2")
                      .bind(TENANT).bind(&f.id).execute(f.pool()).await.unwrap();
                }
                _ => unreachable!(),
            }
            pause.resume()
        };
        let (r, _) = tokio::join!(f.run(), change);
        assert!(!r.to_string().contains("private cell text"));
        if action == "other" {
            assert_eq!(r["structuredContent"]["derived"], true)
        } else {
            assert_eq!(problem_slug(&r), expected, "{action}");
            assert!(r["structuredContent"].get("result").is_none());
            assert!(has_completion(&f, "withheld").await);
            if action == "revoke" {
                let stored: Vec<u8> = sqlx::query_scalar(
                    "SELECT p.program FROM mcp_compute_programs p
                     JOIN mcp_compute_completions c USING (tenant_id, evidence_id, invocation_id)
                     WHERE c.tenant_id=$1 AND c.evidence_id=$2
                       AND c.outcome='withheld' AND c.result_sha256 IS NULL",
                )
                .bind(TENANT)
                .bind(&f.id)
                .fetch_one(f.pool())
                .await
                .unwrap();
                assert_eq!(stored, PROGRAM.as_bytes());
            }
        }
        f.pool().close().await;
    }
}

#[tokio::test]
async fn one_credential_two_replicas() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    let pause = fake.pause_after_upload();
    let f = example(&url, &fake, |_| {}).await;
    let mut g = example(&url, &fake, |_| {}).await;
    g.token = f.token.clone();
    let race = async {
        tokio::time::timeout(Duration::from_secs(6), pause.wait())
            .await
            .unwrap();
        let r = g.run().await;
        assert_eq!(problem_slug(&r), "rate-limited");
        assert!(has_completion(&g, "refused").await);
        pause.resume();
    };
    let (r, _) = tokio::join!(f.run(), race);
    assert_eq!(r["structuredContent"]["derived"], true);
    assert_eq!(fake.table_bytes(), CSV_BYTES.len() as u64);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_compute_leases")
        .fetch_one(f.pool())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn cancellation_stops_stream_and_completes_without_releasing_lease_early() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    let pause = fake.pause_after_upload();
    let f = example(&url, &fake, |_| {}).await;
    tokio::select! {
        _=pause.wait()=>(),
        _=f.run()=>panic!("expected worker to remain paused"),
    }
    tokio::time::timeout(Duration::from_secs(5), async {
        while !has_completion(&f, "cancelled").await || fake.cancelled() == 0 {
            tokio::time::sleep(Duration::from_millis(20)).await
        }
    })
    .await
    .unwrap();
    let next = f.run().await;
    assert_eq!(problem_slug(&next), "rate-limited");
    assert!(next["structuredContent"]["detail"]
        .as_str()
        .unwrap()
        .contains("17 seconds"));
}

#[tokio::test]
async fn one_second_deadline_is_compute_timeout_and_withholds_the_digest() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    fake.delay = Duration::from_secs(3);
    let f = example(&url, &fake, |s| s.call_deadline_secs = 1).await;
    assert_eq!(problem_slug(&f.run().await), "compute-timeout");
    assert!(has_completion(&f, "timeout").await);
}

#[tokio::test]
async fn failed_completion_and_admission_ack_never_release_a_result() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    f.app
        .mcp
        .faults
        .lose_ack
        .store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(problem_slug(&f.run().await), "mcp-audit-unavailable");
    assert!(has_completion(&f, "refused").await);
    assert_eq!(
        problem_slug(
            &f.call(
                Revision::Modern,
                json!({"mode":"describe","evidence_id":f.id})
            )
            .await
        ),
        "mcp-audit-unavailable"
    );
    let withheld: bool = sqlx::query_scalar("SELECT outcome IS NOT DISTINCT FROM 'withheld' FROM mcp_invocations WHERE form='compute_describe'").fetch_one(f.pool()).await.unwrap();
    assert!(withheld);
    assert_eq!(fake.table_bytes(), 0);
    f.app
        .mcp
        .faults
        .lose_ack
        .store(false, std::sync::atomic::Ordering::SeqCst);
    sqlx::query(
        "ALTER TABLE mcp_compute_completions ADD CONSTRAINT no_success CHECK(outcome<>'completed')",
    )
    .execute(f.pool())
    .await
    .unwrap();
    let r = f.run().await;
    assert_eq!(problem_slug(&r), "mcp-audit-unavailable");
    assert_eq!(r["structuredContent"]["executed"], true);
    assert!(r["structuredContent"].get("result").is_none());
    assert!(has_completion(&f, "withheld").await);
}

#[tokio::test]
async fn operator_set_release_reads_the_latest_version_on_one_connection() {
    use crate::mcp_tool_sets::save_operator_set;
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    let pause = fake.pause_after_upload();
    let f = example(&url, &fake, |_| {}).await;
    assert_eq!(f.pool().options().get_max_connections(), 1);
    save_operator_set(
        &f.app,
        TENANT,
        "lab",
        &["compute_evidence".into()],
        true,
        "ops",
        Some("create"),
    )
    .await
    .unwrap();
    for keep in [true, false] {
        let edit = async {
            tokio::time::timeout(Duration::from_secs(5), pause.wait())
                .await
                .unwrap();
            let mut tools = vec!["get_evidence".to_string()];
            if keep {
                tools.push("compute_evidence".into());
            }
            save_operator_set(
                &f.app,
                TENANT,
                "lab",
                &tools,
                true,
                "ops",
                Some(if keep { "expand" } else { "restrict" }),
            )
            .await
            .unwrap();
            pause.resume();
        };
        let (r, ()) = tokio::join!(f.lab(), edit);
        if keep {
            assert_eq!(r["structuredContent"]["derived"], true)
        } else {
            assert_eq!(problem_slug(&r), "mcp-tool-unavailable");
            assert!(has_completion(&f, "withheld").await);
        }
    }
}

#[tokio::test]
async fn file_set_and_live_switch_gate_release_on_one_connection() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let folder = tempfile::tempdir().unwrap();
    let path = folder.path().join("sets.json");
    let document = |enabled: bool| {
        json!({"version":1,
        "sets":[{"tenant":TENANT,"name":"lab","version":1,"enabled":true,"tools":["get_evidence","compute_evidence"]}],
        "compute_evidence":[{"tenant":TENANT,"enabled":enabled,"changed_by":"ops","decision_id":"test"}]}).to_string()
    };
    std::fs::write(&path, document(true)).unwrap();
    let mut fake = worker();
    let pause = fake.pause_after_upload();
    let f = example(&url, &fake, |s| {
        let mut file =
            crate::mcp_tool_sets::ToolSetsFile::parse(document(true).as_bytes()).unwrap();
        file.path = Some(path.clone());
        s.tool_sets_file = Some(Arc::new(file));
    })
    .await;
    for keep in [true, false] {
        let edit = async {
            tokio::time::timeout(Duration::from_secs(5), pause.wait())
                .await
                .unwrap();
            if !keep {
                std::fs::write(&path, document(false)).unwrap()
            }
            pause.resume();
        };
        let (r, ()) = tokio::join!(f.lab(), edit);
        if keep {
            assert_eq!(r["structuredContent"]["derived"], true)
        } else {
            assert_eq!(problem_slug(&r), "mcp-tool-unavailable");
            assert!(has_completion(&f, "withheld").await);
        }
    }
}

#[tokio::test]
async fn lost_completion_ack_withholds_and_keeps_one_digest_free_record() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let f = example(&url, &worker(), |_| {}).await;
    f.app
        .mcp
        .faults
        .lose_compute_ack
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let r = f.run().await;
    assert_eq!(problem_slug(&r), "mcp-audit-unavailable");
    assert_eq!(r["structuredContent"]["executed"], true);
    assert!(has_completion(&f, "withheld").await);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_compute_completions")
        .fetch_one(f.pool())
        .await
        .unwrap();
    assert_eq!(n, 1);
    let mut fake = worker();
    fake.done.as_mut().unwrap().outcome = Some(Outcome::Failure(Failure::new(
        FailureKind::ProgramInvalid,
        "",
        "invalid",
    )));
    let g = example(&url, &fake, |_| {}).await;
    g.app
        .mcp
        .faults
        .lose_compute_ack
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let invalid = g.run().await;
    assert_eq!(problem_slug(&invalid), "mcp-audit-unavailable");
    assert!(invalid["structuredContent"].get("executed").is_none());
}

#[tokio::test]
async fn dropped_or_timed_out_describe_records_an_outcome() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let f = example(&url, &worker(), |s| s.call_deadline_secs = 1).await;
    let pause = &f.app.mcp.faults.describe_pause;
    pause
        .enabled
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let describe = || {
        f.call(
            Revision::Modern,
            json!({"mode":"describe","evidence_id":f.id}),
        )
    };
    tokio::select! {
        _=pause.reached.notified()=>(),
        _=describe()=>panic!("describe did not pause"),
    }
    assert_eq!(problem_slug(&describe().await), "compute-timeout");
    tokio::time::timeout(Duration::from_secs(3),async {
        loop{
            let n:i64=sqlx::query_scalar("SELECT count(*) FROM mcp_invocations WHERE outcome='refused' AND outcome_status=504").fetch_one(f.pool()).await.unwrap();
            if n==2 {break}
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }).await.unwrap();
}
