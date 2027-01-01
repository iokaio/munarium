// SPDX-License-Identifier: Apache-2.0
//! The live application check must stay mandatory even with revocation off.
use super::*;
use std::time::Duration;

#[tokio::test]
async fn missing_application_issuance_is_refused_before_tool_admission() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    for id in ["app-missing", "grant-missing"] {
        let token = f.signed_issuance(id);
        let access: munarium_access::AccessCtx =
            f.app.config.token_keys.verify(None, &token).unwrap().into();
        assert!(f.app.check_revocation(&access).await.is_err());
        let mut tx = f.pool().begin().await.unwrap();
        assert!(crate::applications::check_live_on(&f.app, &access, &mut tx)
            .await
            .is_err());
        tx.rollback().await.unwrap();
        let reply = rpc_on(
            &f.router,
            ROUTE,
            &token,
            "tools/call",
            json!({"name":"compute_evidence","arguments":f.arguments()}),
        )
        .await;
        assert!([401, 403].contains(&reply.status));
    }
    assert_eq!(fake.table_bytes(), 0);
    let n: i64 = sqlx::query_scalar("SELECT count(*) FROM mcp_invocations")
        .fetch_one(f.pool())
        .await
        .unwrap();
    assert_eq!(n, 0);
}

#[tokio::test]
async fn an_authority_store_failure_refuses_entry_and_withholds_release() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let mut fake = worker();
    let pause = fake.pause_after_upload();
    let f = example(&url, &fake, |_| {}).await;
    let break_lookup = async {
        tokio::time::timeout(Duration::from_secs(5), pause.wait())
            .await
            .unwrap();
        sqlx::query("ALTER TABLE access_tokens RENAME TO inaccessible_tokens")
            .execute(f.pool())
            .await
            .unwrap();
        pause.resume();
    };
    let (r, _) = tokio::join!(f.run(), break_lookup);
    assert_eq!(problem_slug(&r), "storage-error");
    assert!(r["structuredContent"].get("result").is_none());
    let withheld: bool = sqlx::query_scalar(
        "SELECT outcome='withheld' AND result_sha256 IS NULL FROM mcp_compute_completions",
    )
    .fetch_one(f.pool())
    .await
    .unwrap();
    assert!(withheld);
    assert_eq!(problem_slug(&f.run().await), "storage-error");
    assert_eq!(fake.table_bytes(), CSV_BYTES.len() as u64);
}

#[tokio::test]
async fn a_locked_issuance_row_serializes_revocation_in_both_orders() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let f = example(&url, &worker(), |_| {}).await;
    let access: munarium_access::AccessCtx =
        munarium_access::verify(SECRET, &f.token).unwrap().into();
    let second = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let revoke =
        "UPDATE access_tokens SET revoked_at=clock_timestamp() WHERE tenant_id=$1 AND jti=$2";
    let mut releaser = f.pool().begin().await.unwrap();
    munarium_store_pg::compute::lock_authority(&mut releaser, TENANT, &access.jti)
        .await
        .unwrap();
    let mut other = second.begin().await.unwrap();
    sqlx::query("SET LOCAL lock_timeout='100ms'")
        .execute(&mut *other)
        .await
        .unwrap();
    let err = sqlx::query(revoke)
        .bind(TENANT)
        .bind(&access.jti)
        .execute(&mut *other)
        .await
        .unwrap_err();
    assert_eq!(
        err.as_database_error().unwrap().code().as_deref(),
        Some("55P03")
    );
    other.rollback().await.unwrap();
    releaser.commit().await.unwrap();
    let mut other = second.begin().await.unwrap();
    sqlx::query(revoke)
        .bind(TENANT)
        .bind(&access.jti)
        .execute(&mut *other)
        .await
        .unwrap();
    let mut releaser = f.pool().begin().await.unwrap();
    let waiting = async {
        munarium_store_pg::compute::lock_authority(&mut releaser, TENANT, &access.jti)
            .await
            .unwrap();
        AppState::lookup_revocation(&mut *releaser, &access, true).await
    };
    let (result, ()) = tokio::join!(waiting, async { other.commit().await.unwrap() });
    assert!(result.is_err());
    releaser.rollback().await.unwrap();
    second.close().await;
}

#[tokio::test]
async fn expired_holder_cannot_drop_a_newer_lease() {
    use munarium_store_pg::compute::{acquire, Completion};
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let f = example(&url, &worker(), |_| {}).await;
    let pool = f.pool();
    let jti = "old-token";
    let old = "old-invocation";
    let newer = "newer-invocation";
    assert!(acquire(pool, TENANT, jti, old, 1000).await.unwrap());
    assert!(!acquire(pool, TENANT, jti, newer, 1000).await.unwrap());
    sqlx::query("UPDATE mcp_compute_leases SET expires_at=clock_timestamp()-interval '1 second' WHERE tenant_id=$1 AND token_jti=$2")
        .bind(TENANT).bind(jti).execute(pool).await.unwrap();
    assert!(acquire(pool, TENANT, jti, newer, 1000).await.unwrap());
    sqlx::query("INSERT INTO mcp_invocations (invocation_id,tenant_id,uid,token_jti,request_id,tool,protocol_version,form,instance_id)
        VALUES ($1,$2,'reader',$3,'req','compute_evidence','2026-07-28',$4,'old-instance')")
        .bind(old).bind(TENANT).bind(jti).bind(crate::mcp_tools::compute_operation("run").unwrap()).execute(pool).await.unwrap();
    let mut tx = pool.begin().await.unwrap();
    let completion = Completion {
        invocation: old,
        tenant: TENANT,
        token: jti,
        evidence: &f.id,
        artifact_hash: HASH,
        program_sha256: HASH,
        result_sha256: None,
        worker: None,
        fuel: None,
        peak: None,
        rows: None,
        worker_ms: None,
        elapsed_ms: 1000,
        outcome: "timeout",
        status: 504,
        program: None,
        release: true,
    };
    completion.save(&mut tx).await.unwrap();
    tx.commit().await.unwrap();
    let owner: String = sqlx::query_scalar(
        "SELECT invocation_id FROM mcp_compute_leases WHERE tenant_id=$1 AND token_jti=$2",
    )
    .bind(TENANT)
    .bind(jti)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(owner, newer);
}

#[tokio::test]
async fn minute_quota_counts_invalid_refused_and_successful_calls_once_each() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let fake = worker();
    let f = example(&url, &fake, |_| {}).await;
    let operator = AuthMode::Static(vec![(
        "quota-fixture".into(),
        TENANT.into(),
        crate::config::StaticRole::Mgmt,
    )]);
    f.app
        .quotas
        .configure(&operator, &crate::state::request_hash(b"quota-fixture"))
        .unwrap();
    crate::replica_fleet::beat(&f.app).await.unwrap();
    crate::quota_tests::fresh_window(&f.app, 5).await;
    sqlx::query(
        "INSERT INTO quota_policies(tenant_id,application_id,quota,ceiling,revision)
        VALUES($1,'','requests_per_minute',3,1)",
    )
    .bind(TENANT)
    .execute(f.pool())
    .await
    .unwrap();
    let malformed = f.call(Revision::Modern, json!({"mode":"run"})).await;
    assert_eq!(problem_slug(&malformed), "invalid-input");
    let mut bad = f.arguments();
    bad["artifact_hash"] = json!(format!("sha256:{}", "00".repeat(32)));
    assert_eq!(
        problem_slug(&f.call(Revision::Modern, bad).await),
        "evidence-hash-mismatch"
    );
    assert_eq!(f.run().await["structuredContent"]["derived"], true);
    let reply = rpc_on(
        &f.router,
        ROUTE,
        &f.token,
        "tools/call",
        json!({"name":"compute_evidence","arguments":f.arguments()}),
    )
    .await;
    assert_eq!(reply.status, 429);
    assert_eq!(reply.body["quota"], "requests_per_minute");
    assert_eq!(fake.table_bytes(), CSV_BYTES.len() as u64);
}

#[tokio::test]
async fn waiting_set_reader_sees_the_committed_version() {
    let Some((_db, url)) = crate::quota_tests::isolated_database().await else {
        return;
    };
    let f = example(&url, &worker(), |_| {}).await;
    crate::mcp_tool_sets::save_operator_set(
        &f.app,
        TENANT,
        "lab",
        &["get_evidence".into()],
        true,
        "ops",
        Some("create"),
    )
    .await
    .unwrap();
    let other = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&url)
        .await
        .unwrap();
    let mut writer = other.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO mcp_tool_set_versions(tenant_id,name,version,tools,created_by)
        VALUES($1,'lab',2,'{get_evidence,compute_evidence}','ops')",
    )
    .bind(TENANT)
    .execute(&mut *writer)
    .await
    .unwrap();
    sqlx::query("UPDATE mcp_tool_sets SET current_version=2 WHERE tenant_id=$1 AND name='lab'")
        .bind(TENANT)
        .execute(&mut *writer)
        .await
        .unwrap();
    let mut reader = f.pool().begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(&mut *reader)
        .await
        .unwrap();
    let publish = async {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !sqlx::query_scalar::<_, bool>(
                "SELECT pg_backend_pid() = ANY(pg_blocking_pids($1))",
            )
            .bind(pid)
            .fetch_one(&mut *writer)
            .await
            .unwrap()
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        writer.commit().await.unwrap();
    };
    let (tools, ()) = tokio::join!(
        munarium_store_pg::compute::lock_tools(&mut reader, TENANT, "lab"),
        publish
    );
    assert_eq!(
        tools.unwrap().unwrap(),
        ["get_evidence", "compute_evidence"]
    );
    reader.commit().await.unwrap();
    other.close().await;
}
