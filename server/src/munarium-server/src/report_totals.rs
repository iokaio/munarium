// SPDX-License-Identifier: Apache-2.0
//! Reports retain required integers and include exact decimal text on overflow.
use super::*;

async fn fixture() -> (Arc<AppState>, String) {
    let url = std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("PostgreSQL required");
    let tenant = format!("totals-{}", uuid::Uuid::now_v7());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        crate::config::AuthMode::Static(vec![(
            "totals-admin".into(),
            tenant.clone(),
            crate::config::StaticRole::Mgmt,
        )]),
    )
    .await;
    (state, tenant)
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn daily_inference_totals() {
    let (state, tenant) = fixture().await;
    let pool = state.pg_pool().unwrap();
    sqlx::query(
        "INSERT INTO collection_inference_bindings
         (tenant_id, collection_id, revision, state, provider_config, embedding, timeout_ms, updated_by)
         VALUES ($1,'books',1,'bound','fixture','{\"model\":\"stub-embed\"}',1000,'tester')"
    ).bind(&tenant).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO inference_attempts
         (tenant_id,attempt_id,purpose,stage,provider_config,model,caller,collection_ids,
          estimate_units,accounted_units,usage_source,started_at)
         SELECT $1, id, purpose, 'embedding','fixture','stub','tester',ARRAY[collection],
                1, units, source, now() - age
         FROM (VALUES
             ('a','build','books',9223372036854775807,'reported',interval '0'),
             ('b','build','books',1,'missing',interval '0'),
             ('c','build','other',7,'reported',interval '0'),
             ('d','build','books',7,'reported',interval '1 day'),
             ('e','serving','books',9223372036854775807,'reported',interval '0')
         ) AS rows(id,purpose,collection,units,source,age)",
    )
    .bind(&tenant)
    .execute(pool)
    .await
    .unwrap();
    let report = crate::inference::describe(&state.inference_for(&tenant).unwrap(), "books")
        .await
        .unwrap();
    let rows = serde_json::to_value(report.usage).unwrap();
    assert_eq!(
        rows,
        serde_json::json!([
            {"purpose":"build","attempts":2,"accounted_units":i64::MAX,
             "accounted_units_exact":"9223372036854775808","missing_usage":1},
            {"purpose":"serving","attempts":1,"accounted_units":i64::MAX,"missing_usage":0}
        ])
    );
}

async fn session_turns(state: &AppState, tenant: &str) {
    sqlx::query("INSERT INTO sessions (tenant_id,id,uid,runbook_ref,access_level) VALUES ($1,'s','reader','book@1',0)").bind(tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    sqlx::query(
        "INSERT INTO session_turns
         (tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion)
         SELECT $1, 's', n, 'reader', 'fiction', '{books}', '[]', '[]',
            jsonb_build_object('provider','p','model',model,'input_tokens',itok,'output_tokens',otok)
         FROM (VALUES
            (1,'small',9,0),
            (2,'large',9223372036854775807,9223372036854775807),
            (3,'large',1,0),
            (4,'large',9223372036854775807,NULL)
         ) AS rows(n,model,itok,otok)"
    ).bind(tenant).execute(state.pg_pool().unwrap()).await.unwrap();
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn session_cost_totals() {
    let (state, tenant) = fixture().await;
    session_turns(&state, &tenant).await;
    let rows = serde_json::to_value(op_cost(&state, &tenant, None, None).await.unwrap()).unwrap();
    assert_eq!(rows[0]["model"], "large");
    assert_eq!(rows[0]["input_tokens"], i64::MAX);
    assert_eq!(rows[0]["input_tokens_exact"], "18446744073709551615");
    assert_eq!(rows[0]["output_tokens"], i64::MAX);
    assert!(rows[0].get("output_tokens_exact").is_none());
    assert_eq!(rows[1]["input_tokens"], 9);
    assert!(rows[1].get("input_tokens_exact").is_none());
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn grouped_usage_totals() {
    let (state, tenant) = fixture().await;
    session_turns(&state, &tenant).await;
    for group in ["session", "collection", "uid", "runbook"] {
        let rows =
            serde_json::to_value(op_usage(&state, &tenant, group, None, None).await.unwrap())
                .unwrap();
        assert_eq!(rows[0]["completion_input_tokens"], i64::MAX);
        assert_eq!(
            rows[0]["completion_input_tokens_exact"],
            "18446744073709551624"
        );
        assert_eq!(rows[0]["completion_output_tokens"], i64::MAX);
        assert!(rows[0].get("completion_output_tokens_exact").is_none());
    }
}

#[test]
fn accounting_error_text() {
    let logs = tempfile::NamedTempFile::new().unwrap();
    let subscriber = tracing_subscriber::fmt()
        .json()
        .with_writer(Arc::new(logs.reopen().unwrap()))
        .finish();
    let _guard = tracing::subscriber::set_default(subscriber);
    let expected = sqlx::Error::PoolClosed.to_string();
    let err = crate::mcp_generation::accounting(sqlx::Error::PoolClosed);
    assert!(matches!(err, KernelError::Storage(message)
        if message == "mcp-accounting: generation accounting is unavailable; no model call was made"));
    let err =
        crate::mcp_generation::accounting(sqlx::Error::Protocol("fictional-bound-value".into()));
    assert!(matches!(err, KernelError::Storage(message)
        if message == "mcp-accounting: generation accounting is unavailable; no model call was made"));
    let text = std::fs::read_to_string(logs.path()).unwrap();
    assert!(text.contains(&expected));
    assert!(!text.contains("fictional-bound-value"));
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn totals_on_console_pages() {
    use tower::ServiceExt;
    let (state, tenant) = fixture().await;
    session_turns(&state, &tenant).await;
    // The combined cost exceeds bigint even when both columns still fit.
    sqlx::query(
        "INSERT INTO session_turns
         (tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion)
         SELECT $1,'other',n,'reader','fiction','{books}','[]','[]',
                jsonb_build_object('provider','p','model',model,'input_tokens',itok,'output_tokens',otok)
         FROM (VALUES (1,'aaa',1,9223372036854775807),(2,'zzz',9223372036854775807,10))
           AS rows(n,model,itok,otok)"
    ).bind(&tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    let cost = op_cost(&state, &tenant, None, None).await.unwrap();
    assert_eq!(
        cost.iter().map(|r| r.model.as_str()).collect::<Vec<_>>(),
        ["large", "zzz", "aaa", "small"]
    );
    for row in &cost[1..] {
        assert!(row.input_tokens_exact.is_none() && row.output_tokens_exact.is_none());
    }
    for (path, exact) in [
        ("/admin/providers", "18446744073709551615"),
        ("/admin/usage?group_by=session", "18446744073709551624"),
    ] {
        let resp = crate::rest::router(state.clone())
            .oneshot(
                axum::http::Request::get(path)
                    .header("authorization", "Bearer totals-admin")
                    .body(axum::body::Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let page = std::str::from_utf8(&bytes).unwrap();
        assert!(page.contains(exact), "{path}");
        assert!(page.contains("9223372036854775807"), "{path}");
        if path == "/admin/providers" {
            assert!(page.find("p/zzz").unwrap() < page.find("p/aaa").unwrap());
            assert!(page.contains("in 18446744073709551615 / out 9223372036854775807"));
        }
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn single_large_turn_and_exact_cost_order() {
    let (state, tenant) = fixture().await;
    sqlx::query(
        "INSERT INTO session_turns
         (tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion,created_at)
         SELECT $1, 's', n, 'reader', 'fiction', '{books}', '[]', '[]',
            jsonb_build_object('provider','p','model',model,'input_tokens',itok,'output_tokens',otok),
            now() - age
         FROM (VALUES
            (1,'small',2,1,interval '2 days'),
            (2,'a',7,9223372036854775808,interval '0'),
            (3,'z',1,18446744073709551615,interval '0')
         ) AS rows(n,model,itok,otok,age)"
    ).bind(&tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    let before = Some(chrono::Utc::now() - chrono::Duration::days(1));
    let cost = op_cost(&state, &tenant, before, None).await.unwrap();
    let rows = serde_json::to_value(cost).unwrap();
    assert_eq!(rows.as_array().unwrap().len(), 2);
    assert_eq!(rows[0]["model"], "z");
    assert_eq!(rows[0]["output_tokens"], i64::MAX);
    assert_eq!(rows[0]["output_tokens_exact"], "18446744073709551615");
    let usage = op_usage(&state, &tenant, "session", before, None)
        .await
        .unwrap();
    let rows = serde_json::to_value(usage).unwrap();
    assert_eq!(
        rows[0]["completion_output_tokens_exact"],
        "27670116110564327423"
    );
    assert_eq!(rows[0]["completion_output_tokens"], i64::MAX);
    let small = op_cost(&state, &tenant, None, before).await.unwrap();
    assert_eq!(
        serde_json::to_string(&small).unwrap(),
        r#"[{"provider":"p","model":"small","turns":1,"overridden_turns":0,"input_tokens":2,"output_tokens":1}]"#
    );
    let small = op_usage(&state, &tenant, "session", None, before)
        .await
        .unwrap();
    assert_eq!(
        serde_json::to_string(&small).unwrap(),
        r#"[{"key":"s","interactions":0,"turns":1,"completion_input_tokens":2,"completion_output_tokens":1,"avg_latency_ms":null}]"#
    );
}

// Reports read JSON numbers, unlike the bounded allowances in the ledger.
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn preserve_signed_and_wide_report_values() {
    let (state, tenant) = fixture().await;
    sqlx::query(
        "INSERT INTO session_turns
         (tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion)
         VALUES ($1,'s',1,'reader','fiction','{books}','[]','[]',
         '{\"provider\":\"p\",\"model\":\"wide\",\"input_tokens\":-3,\"output_tokens\":340282366920938463463374607431768211456}')"
    ).bind(&tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    let cost = op_cost(&state, &tenant, None, None).await.unwrap();
    assert_eq!(cost[0].input_tokens, -3);
    assert!(cost[0].input_tokens_exact.is_none());
    assert_eq!(cost[0].output_tokens, i64::MAX);
    assert_eq!(
        cost[0].output_tokens_exact.as_deref(),
        Some("340282366920938463463374607431768211456")
    );
    let usage = op_usage(&state, &tenant, "session", None, None)
        .await
        .unwrap();
    assert_eq!(usage[0].completion_input_tokens, -3);
    assert_eq!(
        usage[0].completion_output_tokens_exact,
        cost[0].output_tokens_exact
    );
    use tower::ServiceExt;
    let response = crate::rest::router(state)
        .oneshot(
            axum::http::Request::get("/admin/providers")
                .header("authorization", "Bearer totals-admin")
                .body(axum::body::Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let page = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    assert!(std::str::from_utf8(&page)
        .unwrap()
        .contains("in -3 / out 340282366920938463463374607431768211456"));
}
