// SPDX-License-Identifier: Apache-2.0
//! Change a single authority after upload, while the fake worker is paused.
use super::*;
use munarium_compute_wire::v2::{Failure, FailureKind};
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

async fn record_token(f: &mut Example, id: &str, ttl: u64) {
    f.token = signed(id, ttl);
    sqlx::query("INSERT INTO access_tokens (tenant_id,jti,uid,access_level,scopes,issued_by,expires_at)
        VALUES ($1,$2,'reader',0,'{mcp,evidence_read,evidence_code}','broker',now()+$3*interval '1 second')")
        .bind(TENANT).bind(id).bind(ttl as f64).execute(f.pool()).await.unwrap();
}

#[tokio::test]
async fn issuance_required_for_all_compute_tokens_and_revocation_always_checked() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let mut f = example(&url, &fake, |_| {}).await;
    for id in [
        "",
        "  ",
        "tok-unrecorded",
        "ed-unrecorded",
        "external-broker",
    ] {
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
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM mcp_invocations")
            .fetch_one(f.pool())
            .await
            .unwrap(),
        0
    );
    record_token(&mut f, "external-broker", 3600).await;
    assert!(f
        .call(
            Revision::Modern,
            json!({"mode":"describe","evidence_id":f.id})
        )
        .await["structuredContent"]["artifact_hash"]
        .is_string());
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
        ("delete-external", "forbidden"),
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
            record_token(&mut f, "external", 2).await;
        } else if action == "delete-external" {
            record_token(&mut f, "external", 3600).await;
        }
        let change = async {
            tokio::time::timeout(Duration::from_secs(6), pause.wait())
                .await
                .expect("expected upload");
            match action {
                "revoke" => f.revoke().await,
                "delete" | "delete-external" => {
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
        assert_eq!(problem_slug(&r), "overloaded");
        assert!(has_completion(&g, "refused").await);
        pause.resume();
    };
    let (r, _) = tokio::join!(f.run(), race);
    assert_eq!(r["structuredContent"]["derived"], true);
    assert_eq!(fake.table_bytes(), CSV_BYTES.len() as u64);
    // Cleanup follows completion on the separate Control stream.
    tokio::time::timeout(Duration::from_secs(2), async {
        while sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM cq_run WHERE token_place IS NOT NULL",
        )
        .fetch_one(f.pool())
        .await
        .unwrap()
            != 0
        {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("Cleanup must return the token place");
}

#[tokio::test]
async fn cancellation_stops_stream_and_completes_without_releasing_lease_early() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    fake.withhold_cleanup = true;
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
    assert_eq!(problem_slug(&next), "overloaded");
    assert!(next["structuredContent"]["detail"]
        .as_str()
        .unwrap()
        .contains("token run limit reached"));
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

async fn advisory_waiter(db: &mut sqlx::PgConnection, holder: i32) -> i32 {
    loop {
        if let Some(pid) = sqlx::query_scalar(
            "SELECT pid FROM pg_locks WHERE locktype = 'advisory'
             AND NOT granted AND $1 = ANY(pg_blocking_pids(pid))",
        )
        .bind(holder)
        .fetch_optional(&mut *db)
        .await
        .unwrap()
        {
            return pid;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn admission_still_committing_gets_one_completion_before_reply() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example_pool(&url, &fake, 3, |s| s.audit_deadline_ms = 30_000).await;
    // This two-integer test lock is separate from the single-key run lock.
    sqlx::raw_sql(
        "CREATE FUNCTION delay_admission() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
        PERFORM pg_advisory_xact_lock(152, 1); RETURN NULL; END $$;
        CREATE CONSTRAINT TRIGGER delay_admission AFTER INSERT ON mcp_invocations
        DEFERRABLE INITIALLY DEFERRED FOR EACH ROW EXECUTE FUNCTION delay_admission();",
    )
    .execute(f.pool())
    .await
    .unwrap();
    let mut gate = f.pool().begin().await.unwrap();
    let holder: i32 =
        sqlx::query_scalar("SELECT pg_backend_pid() FROM pg_advisory_xact_lock(152, 1)")
            .fetch_one(&mut *gate)
            .await
            .unwrap();
    let run = f.run();
    tokio::pin!(run);
    let observe = async {
        // First the deferred trigger blocks in COMMIT. Then recovery must
        // wait for that backend before reading the invocation.
        let committing = advisory_waiter(&mut gate, holder).await;
        f.app.mcp.faults.expire_run_admission.notify_one();
        advisory_waiter(&mut gate, committing).await;
    };
    tokio::select! {
        _ = &mut run => panic!("replied before admission committed"),
        seen = tokio::time::timeout(Duration::from_secs(30), observe) => seen.expect("admission and recovery lock waits"),
    }
    gate.commit().await.unwrap();
    assert_eq!(problem_slug(&run.await), "mcp-audit-unavailable");
    assert_eq!(fake.table_bytes(), 0);
    let n:i64=sqlx::query_scalar("SELECT count(*) FROM mcp_invocations i
        JOIN mcp_compute_completions c USING(tenant_id, invocation_id)
        WHERE i.form='compute_run' AND i.outcome IN ('refused','withheld') AND c.result_sha256 IS NULL")
        .fetch_one(f.pool()).await.unwrap();
    assert_eq!(n, 1);
}

#[tokio::test]
async fn failed_admission_creates_no_orphan_and_unwritable_completion_never_releases() {
    use std::sync::atomic::Ordering::SeqCst;
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    f.app.mcp.faults.fail_before_commit.store(true, SeqCst);
    let refused = f.run().await;
    assert_eq!(problem_slug(&refused), "mcp-audit-unavailable");
    assert_eq!(refused["structuredContent"]["executed"], false);
    assert_eq!(fake.table_bytes(), 0);
    let counts = || async {
        sqlx::query_as::<_,(i64,i64)>("SELECT (SELECT count(*) FROM mcp_invocations), (SELECT count(*) FROM mcp_compute_completions)")
            .fetch_one(f.pool()).await.unwrap()
    };
    assert_eq!(counts().await, (0, 0));
    // The interaction ticket precedes MCP admission. A refused attempt keeps
    // its own 503, even though its invocation transaction rolled back.
    let interactions = || async {
        sqlx::query_as::<_, (String, Value, Value, i32, Option<String>)>(
            "SELECT a.request->>'invocation_id', a.request, a.response, a.status, i.invocation_id
             FROM interactions a LEFT JOIN mcp_invocations i ON i.tenant_id=a.tenant_id
               AND i.invocation_id=a.request->>'invocation_id' AND i.request_id=a.request_id
               AND i.tool='compute_evidence' AND i.form='compute_run'
             WHERE a.plane='mcp' AND a.method='tools/call compute_evidence'
             ORDER BY i.invocation_id NULLS FIRST",
        )
        .fetch_all(f.pool())
        .await
        .unwrap()
    };
    let expected = |id: &str, admitted: bool| {
        assert!(id.starts_with("mci-"));
        (
            id.to_owned(),
            json!({"tool":"compute_evidence","action":"compute_run","invocation_id":id}),
            json!({"status":503}),
            503,
            admitted.then(|| id.to_owned()),
        )
    };
    let first = interactions().await;
    assert_eq!(first.len(), 1);
    assert_eq!(first[0], expected(&first[0].0, false));
    f.app.mcp.faults.fail_before_commit.store(false, SeqCst);
    sqlx::query("ALTER TABLE mcp_compute_completions ADD CONSTRAINT unavailable CHECK(false)")
        .execute(f.pool())
        .await
        .unwrap();
    let r = f.run().await;
    assert_eq!(problem_slug(&r), "mcp-audit-unavailable");
    assert!(r["structuredContent"].get("result").is_none());
    assert_eq!(counts().await, (1, 0));
    // flush closes the writer, so use it only after the last call.
    f.app.interactions_tx.flush().await;
    let second = interactions().await;
    assert_eq!(second.len(), 2);
    assert_eq!(second[0], first[0]);
    assert_ne!(second[1].0, first[0].0);
    assert_eq!(second[1], expected(&second[1].0, true));
}

async fn completion_before_reply(fault: &str) {
    use std::sync::atomic::Ordering::SeqCst;
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |s| s.call_deadline_secs = 1).await;
    let faults = &f.app.mcp.faults;
    if fault == "panic" {
        faults.panic_compute.store(true, SeqCst);
    } else {
        faults.lose_compute_ack.store(true, SeqCst);
        if fault == "deadline" {
            faults.stall_compute_fallback.store(true, SeqCst);
        } else {
            faults.fail_compute_fallback.store(true, SeqCst);
        }
    }
    let reply = f.run().await;
    assert!(reply["structuredContent"].get("result").is_none());
    let check = || async {
        let rows: Vec<(String,String,bool)> = sqlx::query_as(
            "SELECT coalesce(i.outcome,'missing'), coalesce(c.outcome,'missing'), c.result_sha256 IS NULL FROM mcp_invocations i
             LEFT JOIN mcp_compute_completions c USING (tenant_id, invocation_id) WHERE i.form='compute_run'"
        ).fetch_all(f.pool()).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, "withheld");
        assert!(matches!(rows[0].1.as_str(), "withheld" | "timeout"));
        assert!(rows[0].2);
        rows
    };
    let initial = check().await;
    if fault == "deadline" {
        assert!(!faults.stall_compute_fallback.load(SeqCst));
        tokio::time::sleep(Duration::from_millis(1400)).await;
        assert_eq!(check().await, initial);
    }
    assert!(matches!(
        problem_slug(&reply).as_str(),
        "mcp-audit-unavailable" | "compute-timeout"
    ));
}

#[tokio::test]
async fn completion_before_reply_after_panic() {
    completion_before_reply("panic").await;
}
#[tokio::test]
async fn completion_before_reply_after_transient_failure() {
    completion_before_reply("retry").await;
}
#[tokio::test]
async fn completion_before_reply_on_deadline() {
    completion_before_reply("deadline").await;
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
