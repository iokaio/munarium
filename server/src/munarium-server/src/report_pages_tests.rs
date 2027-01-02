// SPDX-License-Identifier: Apache-2.0
//! Exercise the public report wire format with a real tenant and tied keys.
use super::*;
use axum::{
    body::{to_bytes, Body},
    http::Request,
};
use munarium_proto::mmp::v1::{self as pb, server_api_service_server::ServerApiService};
use serde_json::Value;
use tower::ServiceExt;

async fn fixture(rows: i32) -> (Arc<AppState>, String) {
    use crate::config::{AuthMode, StaticRole};
    let tenant = format!("pages-{}", uuid::Uuid::now_v7());
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(std::env::var("MUNARIUM_TEST_DATABASE_URL").expect("PostgreSQL required")),
        AuthMode::Static(vec![
            ("operator".into(), tenant.clone(), StaticRole::Mgmt),
            ("reader".into(), tenant.clone(), StaticRole::Ro),
            ("other".into(), format!("{tenant}-other"), StaticRole::Mgmt),
        ]),
    )
    .await;
    sqlx::query("INSERT INTO interactions (tenant_id,id,uid,plane,method,status,latency_ms,created_at)
        SELECT $1, 'r'||lpad(n::text,5,'0'), 'user-'||n, 'rest', 'route-'||lpad(n::text,5,'0'),200,3,now()-interval '1 minute' FROM generate_series(1,$2) n")
        .bind(&tenant).bind(rows).execute(state.pg_pool().unwrap()).await.unwrap();
    (state, tenant)
}

async fn get(state: &Arc<AppState>, path: &str, token: &str, status: u16) -> Value {
    let res = crate::rest::router(state.clone())
        .oneshot(
            Request::get(format!("/v1/reports/{path}"))
                .header("authorization", format!("Bearer {token}"))
                .header("x-munarium-uid", "operator")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let actual = res.status().as_u16();
    let body = to_bytes(res.into_body(), 16 * 1024 * 1024).await.unwrap();
    assert_eq!(
        actual,
        status,
        "{path} {}",
        String::from_utf8_lossy(&body[..body.len().min(200)])
    );
    serde_json::from_slice(&body).unwrap()
}

async fn captured_audit(rows: i32, bytes: i32) -> (Arc<AppState>, String) {
    let (state, tenant) = fixture(rows).await;
    sqlx::query(
        "UPDATE interactions SET
             uid = 'capture',
             request = to_jsonb(repeat('x', $2)),
             response = to_jsonb(repeat('y', $2))
         WHERE tenant_id=$1",
    )
    .bind(&tenant)
    .bind(bytes)
    .execute(state.pg_pool().unwrap())
    .await
    .unwrap();
    (state, tenant)
}

async fn next_audit(state: &Arc<AppState>, cursor: &str) -> Value {
    let mut request = tonic::Request::new(pb::ServerApiRequest {
        query_parameters: [
            ("uid", "capture"),
            ("bodies", "true"),
            ("cursor", cursor),
            ("limit", "1000"),
        ]
        .into_iter()
        .map(|(name, value)| pb::ServerApiParameter {
            name: name.into(),
            value: value.into(),
        })
        .collect(),
        ..Default::default()
    });
    request
        .metadata_mut()
        .insert("authorization", "Bearer operator".parse().unwrap());
    request
        .metadata_mut()
        .insert("munarium-uid", "operator".parse().unwrap());
    let rpc = crate::grpc_api::ServerApiSvc::new(state.clone());
    serde_json::from_slice(&rpc.audit(request).await.unwrap().into_inner().body).unwrap()
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_bodies_end_a_page_early_and_resume_through_grpc() {
    let (state, _) = captured_audit(129, 32_766).await;
    let path = "audit?uid=capture&bodies=true&limit=1000";
    let page = get(&state, path, "operator", 200).await;
    let rows = page["entries"].as_array().unwrap();
    // Each pair alone is 65,536 bytes. Even without its metadata a
    // 128th pair fills 8 MiB, so a 128th entry cannot fit.
    assert_eq!(rows.len(), 127);
    assert!(serde_json::to_vec(&page).unwrap().len() <= 8 * 1024 * 1024);
    assert_eq!(page["next_before"], rows.last().unwrap()["created_at"]);
    let cursor = page["next_cursor"].as_str().unwrap();
    get(&state, &format!("{path}&cursor={cursor}"), "other", 400).await;
    get(&state, &format!("{path}&cursor={cursor}"), "reader", 403).await;
    get(
        &state,
        &format!("audit?uid=capture&cursor={cursor}"),
        "operator",
        400,
    )
    .await;
    let rest = next_audit(&state, cursor).await;
    assert!(rest["next_cursor"].is_null() && rest["next_before"].is_null());
    let all: Vec<_> = rows
        .iter()
        .chain(rest["entries"].as_array().unwrap())
        .collect();
    assert_eq!(all.len(), 129);
    for (i, row) in all.into_iter().enumerate() {
        assert_eq!(row["created_at"], rows[0]["created_at"]);
        assert_eq!(row["id"], format!("r{:05}", 129 - i));
        assert_eq!(row["request"], "x".repeat(32_766));
        assert_eq!(row["response"], "y".repeat(32_766));
    }
    let default = get(&state, "audit?uid=capture&bodies=true", "operator", 200).await;
    assert_eq!(default["entries"].as_array().unwrap().len(), 100);
    assert!(default["next_cursor"].is_string() && default["next_before"].is_string());
    assert!(serde_json::to_vec(&default).unwrap().len() <= 8 * 1024 * 1024);
}

/// Rows captured under a larger body limit than the present one make a page
/// larger than its room. The page takes more room, or is refused.
#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_bodies_above_the_present_limit_need_room_of_their_own() {
    let path = "audit?uid=capture&bodies=true";
    for (pool, status) in [(4_u64 << 20, 413), (64 << 20, 200)] {
        let (mut state, _) = captured_audit(1, 1 << 20).await;
        let inner = Arc::get_mut(&mut state).unwrap();
        inner.config.interaction_body_max = 0;
        inner.memory = crate::body_budget::Budget::new(None, Some(&pool.to_string())).unwrap();
        let reply = get(&state, path, "operator", status).await;
        if status == 200 {
            assert_eq!(reply["entries"].as_array().unwrap().len(), 1);
        }
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_bodies_send_an_oversize_first_row_whole() {
    let (state, tenant) = captured_audit(3, 10).await;
    sqlx::query("UPDATE interactions SET response=to_jsonb(repeat('z',8388609)) WHERE tenant_id=$1 AND id='r00003'")
        .bind(tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    let page = get(&state, "audit?uid=capture&bodies=true", "operator", 200).await;
    let rows = page["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["response"].as_str().unwrap().len(), 8_388_609);
    assert_eq!(page["next_before"], rows[0]["created_at"]);
    let rest = next_audit(&state, page["next_cursor"].as_str().unwrap()).await;
    assert_eq!(rest["entries"][0]["id"], "r00002");
    assert_eq!(rest["entries"][1]["id"], "r00001");
    assert!(rest.get("next_cursor").is_none() && rest.get("next_before").is_none());
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn large_report_page() {
    let (state, _) = fixture(1001).await;
    let start = std::time::Instant::now();
    let result = get(&state, "endpoints?limit=1000", "operator", 200).await;
    let rows = result["rows"].as_array().unwrap();
    eprintln!(
        "endpoints requested=1000 received={} elapsed_us={}",
        rows.len(),
        start.elapsed().as_micros()
    );
    assert_eq!(rows.len(), 1000);
    assert!(result["next_cursor"].is_string());
    for (report, limit) in [
        ("cost", "report.list"),
        ("console-actions", "report.console_rows"),
    ] {
        let message = get(&state, &format!("{report}?limit=1001"), "operator", 400).await;
        assert!(
            message["detail"].as_str().unwrap().contains(limit),
            "{message}"
        );
    }
    assert_eq!(
        get(&state, "endpoints", "operator", 200).await["rows"]
            .as_array()
            .unwrap()
            .len(),
        20
    );
    assert_eq!(
        get(&state, "usage", "operator", 200).await["rows"]
            .as_array()
            .unwrap()
            .len(),
        500
    );
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_metadata_skips_body_decoding_including_the_lookahead() {
    let (state, tenant) = fixture(3).await;
    // A valid jsonb array deeper than serde_json's decoding limit makes an
    // accidental decode observable, even when the DTO omits both bodies.
    sqlx::query(
        "UPDATE interactions SET
             request = CASE WHEN id='r00002' THEN (repeat('[',130)||'0'||repeat(']',130))::jsonb
                            ELSE jsonb_build_object('input',id) END,
             response = CASE WHEN id='r00001' THEN (repeat('[',130)||'0'||repeat(']',130))::jsonb
                             ELSE jsonb_build_object('output',id) END
         WHERE tenant_id=$1",
    )
    .bind(&tenant)
    .execute(state.pg_pool().unwrap())
    .await
    .unwrap();

    let first = get(&state, "audit?limit=1", "operator", 200).await;
    let row = &first["entries"][0];
    assert_eq!(row["id"], "r00003");
    assert!(row.get("request").is_none() && row.get("response").is_none());
    assert_eq!(first["next_before"], row["created_at"]);
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = get(
        &state,
        &format!("audit?limit=2&cursor={cursor}"),
        "operator",
        200,
    )
    .await;
    assert_eq!(next["entries"][0]["id"], "r00002");
    assert_eq!(next["entries"][1]["id"], "r00001");
    assert!(next["next_cursor"].is_null());
    for entry in next["entries"].as_array().unwrap() {
        assert!(entry.get("request").is_none() && entry.get("response").is_none());
    }

    let explicit = get(&state, "audit?uid=user-3&bodies=true", "operator", 200).await;
    let rows = explicit["entries"].as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["request"]["input"], "r00003");
    assert_eq!(rows[0]["response"]["output"], "r00003");
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_keeps_ties_and_rechecks_access_across_transports() {
    let (state, tenant) = fixture(4).await;
    let first = get(&state, "audit?limit=1", "operator", 200).await;
    let cursor = first["next_cursor"].as_str().expect("missing continuation");
    assert_eq!(first["entries"][0]["id"], "r00004");
    let pool = state.pg_pool().unwrap();
    sqlx::query("DELETE FROM interactions WHERE tenant_id=$1 AND id IN ('r00004','r00002')")
        .bind(&tenant)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO interactions (tenant_id,id,uid,plane,method) VALUES ($1,'later','new','rest','route-later')").bind(&tenant).execute(pool).await.unwrap();
    let rpc = crate::grpc_api::ServerApiSvc::new(state.clone());
    let mut req = tonic::Request::new(pb::ServerApiRequest {
        query_parameters: vec![
            pb::ServerApiParameter {
                name: "cursor".into(),
                value: cursor.into(),
            },
            pb::ServerApiParameter {
                name: "limit".into(),
                value: "2".into(),
            },
        ],
        ..Default::default()
    });
    req.metadata_mut()
        .insert("authorization", "Bearer operator".parse().unwrap());
    req.metadata_mut()
        .insert("munarium-uid", "operator".parse().unwrap());
    let next: Value =
        serde_json::from_slice(&rpc.audit(req).await.unwrap().into_inner().body).unwrap();
    assert_eq!(next["entries"][0]["id"], "r00003");
    assert_eq!(next["entries"][1]["id"], "r00001");
    assert!(next["next_cursor"].is_null());
    for (route, token, status) in [
        (
            format!("audit?cursor={cursor}&uid=changed"),
            "operator",
            400,
        ),
        (
            format!("audit?cursor={cursor}&bodies=true"),
            "operator",
            400,
        ),
        (format!("audit?cursor={cursor}"), "other", 400),
        (format!("audit?cursor={cursor}"), "reader", 403),
        (format!("audit?cursor={cursor}x"), "operator", 400),
        (format!("endpoints?cursor={cursor}"), "operator", 400),
    ] {
        assert!(get(&state, &route, token, status)
            .await
            .get("entries")
            .is_none());
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn rankings_keep_the_first_population_when_new_calls_change_counts() {
    let (state, tenant) = fixture(4).await;
    let first = get(&state, "endpoints?window=1h&limit=1", "operator", 200).await;
    let cursor = first["next_cursor"].as_str().expect("missing continuation");
    assert_eq!(first["rows"][0]["method"], "route-00001");
    sqlx::query("INSERT INTO interactions (tenant_id,id,uid,plane,method) SELECT $1,'new-'||n,'new','rest','route-00004' FROM generate_series(1,4) n")
        .bind(&tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    let next = get(
        &state,
        &format!("endpoints?window=1h&limit=4&cursor={cursor}"),
        "operator",
        200,
    )
    .await;
    let names: Vec<_> = next["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["method"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["route-00002", "route-00003", "route-00004"]);
    get(
        &state,
        &format!("endpoints?window=7d&cursor={cursor}"),
        "operator",
        400,
    )
    .await;
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn console_pages_bind_filters_and_keep_equal_times() {
    let (state, tenant) = fixture(1).await;
    sqlx::query("INSERT INTO console_actions(tenant_id,id,at,instance_id,auth_kind,product,action,outcome)
        SELECT $1,gen_random_uuid(),now(),'test','token','server','sign_in','ok' FROM generate_series(1,1001)")
        .bind(tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    let first = get(
        &state,
        "console-actions?limit=1000&product=server",
        "operator",
        200,
    )
    .await;
    let cursor = first["next_cursor"].as_str().unwrap();
    assert_eq!(first["rows"].as_array().unwrap().len(), 1000);
    let last = get(
        &state,
        &format!("console-actions?cursor={cursor}&product=server"),
        "operator",
        200,
    )
    .await;
    assert_eq!(last["rows"].as_array().unwrap().len(), 1);
    assert!(last["next_cursor"].is_null());
    assert_ne!(last["rows"][0]["id"], first["rows"][999]["id"]);
    get(
        &state,
        &format!("console-actions?cursor={cursor}&product=matrix"),
        "operator",
        400,
    )
    .await;
    get(
        &state,
        &format!("console-actions?cursor={cursor}&product=server&order=asc"),
        "operator",
        400,
    )
    .await;
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn all_pageable_reports_reject_damaged_continuations() {
    let (state, _) = fixture(1).await;
    for path in [
        "cost",
        "usage",
        "endpoints",
        "audit",
        "console-actions",
        "inference",
        "budgets",
        "budget-usage",
        "money",
        "evidence",
        "matrix",
        "scale",
    ] {
        get(&state,&format!("{path}?cursor=bad&day=2026-01-01&from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z"),"operator",400).await;
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn cost_and_usage_keep_tied_groups_after_backdated_inserts() {
    let (state, tenant) = fixture(3).await;
    let pool = state.pg_pool().unwrap();
    sqlx::query("INSERT INTO sessions (tenant_id,id,uid,runbook_ref,access_level) VALUES ($1,'s','user-1','book@1',0)").bind(&tenant).execute(pool).await.unwrap();
    let add="INSERT INTO session_turns (tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,completion,created_at)
        SELECT $1,'s',n,'user-1','fiction','{books}','[]','[]',jsonb_build_object('provider','p','model','model-'||least(n,3),'input_tokens',9,'output_tokens',1),now()-interval '1 hour' FROM generate_series($2,$3) n";
    sqlx::query(add)
        .bind(&tenant)
        .bind(1)
        .bind(3)
        .execute(pool)
        .await
        .unwrap();
    // The initial interactions are a minute old and the backdated rows an
    // hour old. Exclude this test's own report requests even if the writer
    // records the cost request before the first usage snapshot.
    let to: chrono::DateTime<chrono::Utc> =
        sqlx::query_scalar("SELECT now() - interval '30 seconds'")
            .fetch_one(pool)
            .await
            .unwrap();
    let to = to.to_rfc3339_opts(chrono::SecondsFormat::Micros, true);
    let cost = get(&state, &format!("cost?limit=1&to={to}"), "operator", 200).await;
    let usage = get(&state, &format!("usage?limit=1&to={to}"), "operator", 200).await;
    assert_eq!(usage["rows"][0]["key"], "user-1");
    assert_eq!(cost["rows"][0]["model"], "model-1");
    sqlx::query(add)
        .bind(&tenant)
        .bind(4)
        .bind(5)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO interactions (tenant_id,id,uid,plane,method,created_at) VALUES ($1,'backdated','user-3','rest','call',now()-interval '1 hour')").bind(&tenant).execute(pool).await.unwrap();
    for (name, first, key, middle, expected) in [
        ("cost", cost, "model", "model-2", "model-3"),
        ("usage", usage, "key", "user-2", "user-3"),
    ] {
        let cursor = first["next_cursor"].as_str().unwrap();
        let page = get(
            &state,
            &format!("{name}?limit=2&to={to}&cursor={cursor}"),
            "operator",
            200,
        )
        .await;
        assert_eq!(page["rows"][0][key], middle, "{page}");
        assert_eq!(page["rows"][1][key], expected, "{page}");
        assert!(page["next_cursor"].is_null());

        // The same time range with a fresh snapshot must include the late
        // inserts and rank the previously last group first.
        let fresh = get(&state, &format!("{name}?limit=1&to={to}"), "operator", 200).await;
        assert_eq!(fresh["rows"][0][key], expected, "{fresh}");
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn budget_and_money_pages_cross_the_complete_report_ceiling() {
    let (state, tenant) = fixture(1).await;
    let pool = state.pg_pool().unwrap();
    sqlx::query("INSERT INTO token_budget_reservations(id,tenant_id,config_name,tier,day,units,state,original_units,estimator_revision)
        SELECT $1||lpad(n::text,5,'0'),$1,'config','all','2026-01-01',1,'held',1,'test' FROM generate_series(1,10001) n")
        .bind(&tenant).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO monetary_attempts(tenant_id,id,invocation_id,provider,route,model,submitted_at,accounted_units)
        SELECT $1,lpad(n::text,5,'0'),'call','provider','route','model','2026-01-01T01:00:00Z',1 FROM generate_series(1,10001) n")
        .bind(&tenant).execute(pool).await.unwrap();
    for (route, rows, key) in [
        (
            "budget-usage?day=2026-01-01",
            "reservations",
            "reservation_id",
        ),
        (
            "money?from=2026-01-01T00:00:00Z&to=2026-01-02T00:00:00Z",
            "attempts",
            "id",
        ),
    ] {
        get(&state, route, "operator", 400).await;
        let mut path = format!("{route}&limit=1000");
        for index in 0..11 {
            let page = get(&state, &path, "operator", 200).await;
            let data = page[rows].as_array().unwrap();
            assert_eq!(data.len(), if index == 10 { 1 } else { 1000 });
            assert_eq!(page["totals_scope"], "page");
            if rows == "attempts" {
                assert_eq!(page["coverage"]["attempts"], data.len());
            } else {
                assert_eq!(page["unknown_observations"], data.len());
            }
            for (i, row) in data.iter().enumerate() {
                assert!(row[key]
                    .as_str()
                    .unwrap()
                    .ends_with(&format!("{:05}", index * 1000 + i + 1)));
            }
            if index == 10 {
                assert!(page["next_cursor"].is_null());
            } else {
                let cursor = page["next_cursor"].as_str().unwrap();
                path = format!("{route}&limit=1000&cursor={cursor}");
            }
        }
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn aggregate_views_keep_whole_groups_and_fleet_counts() {
    let (state, tenant) = fixture(1).await;
    state.fleet.set_environment(&tenant);
    let pool = state.pg_pool().unwrap();
    sqlx::query("INSERT INTO token_budget_reservations(id,tenant_id,config_name,tier,day,units,state,original_units,estimator_revision)
        SELECT $1||n,$1,'config-'||n,'all',(now() AT TIME ZONE 'utc')::date,1,'held',1,'test' FROM generate_series(1,3) n")
        .bind(&tenant).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO server_replica_heartbeats(environment_id,replica_id,instance_id,version,plane,replica_count,expires_at)
        SELECT $1,'replica-'||n,'same','1.7.0','api',3,now()+interval '1 hour' FROM generate_series(1,3) n")
        .bind(&tenant).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO inference_attempts (tenant_id,attempt_id,provider_config,outcome,latency_ms,started_at,purpose,stage,model,caller,estimate_units)
        SELECT $1,'a-'||n,'provider-'||n,'succeeded',10,now()-interval '5 minutes','serving','embedding','fixture','operator',1 FROM generate_series(1,3) n")
        .bind(&tenant).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) SELECT $1,'book@'||n,$2 FROM generate_series(1,3) n")
        .bind(&tenant).bind(include_str!("../../../runbooks/pipelines/diligence-hierarchy.yaml")).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (tenant_id,id,uid,runbook_ref,access_level) VALUES ($1,'s','user-1','book@1',0)").bind(&tenant).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,hierarchy)
        SELECT $1,'s',n,'user-1','fiction','{books}','[]','[]',jsonb_build_object('profile','research','intent_explicit',true,'completeness_available',false,
        'conflicts_policy','disclose','layers',jsonb_build_array(jsonb_build_object('layer','layer-'||n,'role','supporting','requirement','required','block','document_hits','supports_completeness',false,'elapsed_ms',5))) FROM generate_series(1,3) n")
        .bind(&tenant).execute(pool).await.unwrap();
    for (report, path, field, last) in [
        ("budgets", "/rows", "config", "config-3"),
        ("inference", "/endpoints", "provider_config", "provider-3"),
        ("evidence", "/layers", "layer", "layer-3"),
        ("matrix", "/data_views", "runbook_ref", "book@3"),
        (
            "scale",
            "/replica_membership/replicas",
            "replica_id",
            "replica-3",
        ),
    ] {
        let first = get(&state, &format!("{report}?limit=2"), "operator", 200).await;
        assert_eq!(
            first.pointer(path).unwrap().as_array().unwrap().len(),
            2,
            "{report} {first}"
        );
        let cursor = first["next_cursor"].as_str().unwrap();
        let second = get(
            &state,
            &format!("{report}?limit=1&cursor={cursor}"),
            "operator",
            200,
        )
        .await;
        assert_eq!(
            second.pointer(path).unwrap()[0][field],
            last,
            "{report} {second}"
        );
        assert!(second["next_cursor"].is_null());
        match report {
            "scale" => assert_eq!(second["observed_replicas"], 3),
            "evidence" => assert_eq!(second["hierarchy_turns"], 3),
            "inference" => assert_eq!(first["to"], second["to"]),
            _ => {}
        }
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn published_limits_clamp_but_new_page_sizes_are_strict() {
    let (state, _) = fixture(1001).await;
    for (route, list) in [("endpoints", "rows"), ("audit", "entries")] {
        for (limit, expected) in [(-1, 1), (0, 1), (5000, 1000)] {
            let reply = get(&state, &format!("{route}?limit={limit}"), "operator", 200).await;
            let rows = reply[list].as_array().unwrap();
            assert_eq!(rows.len(), expected);
            let cursor = reply["next_cursor"].as_str().unwrap();
            let rest = get(
                &state,
                &format!("{route}?limit={limit}&cursor={cursor}"),
                "operator",
                200,
            )
            .await;
            assert_ne!(rows.last().unwrap(), &rest[list][0]);
            assert!(rest[list][0].is_object());
        }
    }
    for route in ["console-actions", "cost", "usage"] {
        for limit in [0, 5000] {
            get(&state, &format!("{route}?limit={limit}"), "operator", 400).await;
        }
    }
}

async fn expect_cursor_error(report: &str, key: Value, snapshot: &str) {
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
    use sha2::{Digest, Sha256};
    let (state, tenant) = fixture(2).await;
    let (order, filters) = match report {
        "cost" => (
            "tokens_desc_provider_model",
            serde_json::json!([null, null]),
        ),
        _ => ("requests_desc_route", serde_json::json!("24h")),
    };
    let scope = Sha256::digest(
        serde_json::to_vec(&("reports-v1", &tenant, report, order, filters)).unwrap(),
    );
    let body = serde_json::to_vec(
        &serde_json::json!({"key":key,"at":chrono::Utc::now(),"snapshot":snapshot}),
    )
    .unwrap();
    let mut data = Sha256::new()
        .chain_update(scope)
        .chain_update(&body)
        .finalize()
        .to_vec();
    data.extend(body);
    let cursor = URL_SAFE_NO_PAD.encode(data);
    let reply = get(
        &state,
        &format!("{report}?cursor={cursor}"),
        "operator",
        400,
    )
    .await;
    assert!(
        reply["detail"]
            .as_str()
            .unwrap()
            .contains("invalid report cursor"),
        "{reply}"
    );
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn unreadable_snapshot_with_matching_checksum_is_invalid_input() {
    expect_cursor_error("endpoints", serde_json::json!([1, "route"]), "bad").await;
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn unreadable_key_with_matching_checksum_is_invalid_input() {
    expect_cursor_error("endpoints", serde_json::json!([1, "a\0b"]), "3:5:").await;
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn unreadable_cost_with_matching_checksum_is_invalid_input() {
    expect_cursor_error("cost", serde_json::json!(["not-numeric", "p", "m"]), "3:5:").await;
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn rankings_exclude_a_write_open_on_the_first_page() {
    let (state, tenant) = fixture(4).await;
    let mut tx = state.pg_pool().unwrap().begin().await.unwrap();
    sqlx::query("INSERT INTO interactions (tenant_id,id,uid,plane,method) VALUES ($1,'uncommitted','user-4','rest','route-00004')")
        .bind(&tenant).execute(&mut *tx).await.unwrap();
    let first = get(&state, "endpoints?limit=1", "operator", 200).await;
    let cursor = first["next_cursor"].as_str().unwrap();
    tx.commit().await.unwrap();
    let rest = get(
        &state,
        &format!("endpoints?limit=4&cursor={cursor}"),
        "operator",
        200,
    )
    .await;
    let rows = rest["rows"].as_array().unwrap();
    assert_eq!(
        rows.iter()
            .map(|r| r["method"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["route-00002", "route-00003", "route-00004"]
    );
    assert_eq!(rows[2]["requests"], 1);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn ranked_visibility_spans_xid_wrap_and_old_rows() {
    let (state, _) = fixture(1).await;
    let predicate = munarium_store_pg::reports::visible_sql(
        "raw_id",
        "created_at",
        "first_at",
        "snap",
        "next_id",
    );
    let sql=format!("SELECT label, {predicate} FROM (
        SELECT label,raw_id,next_id,snap,now() AS first_at,now()-age AS created_at FROM (VALUES
         ('before',4294967293::numeric,4294967305::numeric,'4294967294:4294967295:'::text,interval '0'),
         ('uncommitted',4294967294,4294967305,'4294967294:4294967301:4294967294',interval '0'),
         ('later',3,4294967305,'4294967294:4294967295:',interval '0'),
         ('prior',4,4294967305,'4294967301:4294967301:',interval '0'),
         ('equal',5,4294967305,'4294967301:4294967301:',interval '0'),
         ('old',7,4294967305,'4294967301:4294967301:',interval '25 hours'),
         ('frozen',2,8589934602,'8589934595:8589934595:',interval '0'),
         ('same_epoch',42,8589934640,'8589934630:8589934630:',interval '0')
        ) AS sample(label,raw_id,next_id,snap,age)
    ) AS rows");
    let rows: Vec<(String, bool)> = sqlx::query_as(&sql)
        .fetch_all(state.pg_pool().unwrap())
        .await
        .unwrap();
    assert_eq!(rows.len(), 8);
    for (label, visible) in rows {
        assert_eq!(
            visible,
            matches!(label.as_str(), "before" | "prior" | "old" | "frozen"),
            "{label}"
        );
    }
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn pg_evidence_default_end_uses_database_time_and_survives_paging() {
    let (_db, state, tenant) = crate::inference::report::tests::skewed_clock().await;
    let pool = state.pg_pool().unwrap();
    sqlx::query("INSERT INTO runbooks(tenant_id,runbook_ref,yaml) SELECT $1,'book@'||n,$2 FROM generate_series(1,3) n")
        .bind(tenant).bind(include_str!("../../../runbooks/pipelines/diligence-hierarchy.yaml")).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO sessions (tenant_id,id,uid,runbook_ref,access_level) VALUES ($1,'s','user-1','book@1',0)").bind(tenant).execute(pool).await.unwrap();
    let created: chrono::DateTime<chrono::Utc>=sqlx::query_scalar("INSERT INTO session_turns(tenant_id,session_id,ordinal,uid,query,collections_searched,hits,envelope,hierarchy,created_at)
        SELECT $1,'s',n,'user-1','fiction','{books}','[]','[]',jsonb_build_object('profile','research','intent_explicit',true,'completeness_available',false,
        'conflicts_policy','disclose','layers',jsonb_build_array(jsonb_build_object('layer','layer-'||n,'role','supporting','requirement','required','block','document_hits','supports_completeness',false,'elapsed_ms',5))),now()-interval '1 second' FROM generate_series(1,3) n RETURNING created_at")
        .bind(tenant).fetch_one(pool).await.unwrap();

    assert!(created > chrono::Utc::now());
    let first = get(&state, "evidence?limit=2", "operator", 200).await;
    assert_eq!(first["hierarchy_turns"], 3);
    assert_eq!(first["layers"].as_array().unwrap().len(), 2);
    let cursor = first["next_cursor"].as_str().unwrap();
    let access = munarium_access::AccessCtx::unrestricted("operator", tenant);
    let mut args = serde_json::json!({"kind":"evidence","window":"1h","limit":2});
    let operator = crate::mcp_operator::read(&state, &access, "report", args.as_object().unwrap())
        .await
        .unwrap();
    assert_eq!(operator["summary"]["hierarchy_turns"], 3);
    args["cursor"] = operator["next_cursor"].clone();
    assert!(args["cursor"].is_string());

    // Move only the fixture clock. A new first page should no longer see
    // these turns, while the cursor must keep its original upper bound.
    sqlx::query("RESET search_path")
        .execute(pool)
        .await
        .unwrap();
    let second = get(
        &state,
        &format!("evidence?limit=1&cursor={cursor}"),
        "operator",
        200,
    )
    .await;
    assert_eq!(second["hierarchy_turns"], 3);
    assert_eq!(second["layers"][0]["layer"], "layer-3");
    assert!(second["next_cursor"].is_null());
    let more = crate::mcp_operator::read(&state, &access, "report", args.as_object().unwrap())
        .await
        .unwrap();
    assert_eq!(more["summary"], operator["summary"]);
    assert_eq!(more["items"].as_array().unwrap().len(), 1);
    assert!(more["next_cursor"].is_null());
    let fresh = get(&state, "evidence?limit=2", "operator", 200).await;
    assert_eq!(fresh["hierarchy_turns"], 0);
}

#[tokio::test]
#[cfg_attr(not(munarium_test_database), ignore = "PostgreSQL required")]
async fn audit_bodies_count_the_exact_json_and_keep_metadata_independent() {
    let (mut state, tenant) = captured_audit(3, 512).await;
    sqlx::query("UPDATE interactions SET request = jsonb_build_object('escaped',repeat(chr(10)||chr(34)||'魚',100)) WHERE tenant_id=$1")
        .bind(tenant).execute(state.pg_pool().unwrap()).await.unwrap();
    let path = "audit?uid=capture&bodies=true&limit=3";
    let full = get(&state, path, "operator", 200).await;
    assert_eq!(full["entries"].as_array().unwrap().len(), 3);
    assert!(full.get("next_cursor").is_none());
    assert_eq!(full["next_before"], full["entries"][2]["created_at"]);
    let exact = serde_json::to_vec(&full).unwrap().len();
    Arc::get_mut(&mut state).unwrap().audit_bytes = exact;
    assert_eq!(get(&state, path, "operator", 200).await, full);
    Arc::get_mut(&mut state).unwrap().audit_bytes = exact - 1;
    let cut = get(&state, path, "operator", 200).await;
    assert_eq!(cut["entries"].as_array().unwrap().len(), 2);
    assert_eq!(cut["next_before"], cut["entries"][1]["created_at"]);
    assert!(serde_json::to_vec(&cut).unwrap().len() <= state.audit_bytes);
    let last = next_audit(&state, cut["next_cursor"].as_str().unwrap()).await;
    assert_eq!(last["entries"][0], full["entries"][2]);
    assert!(last.get("next_cursor").is_none() && last.get("next_before").is_none());

    Arc::get_mut(&mut state).unwrap().audit_bytes = 1;
    let one = get(&state, path, "operator", 200).await;
    assert_eq!(one["entries"].as_array().unwrap().len(), 1);
    assert_eq!(one["entries"][0], full["entries"][0]);
    assert!(one["next_cursor"].is_string());
    assert_eq!(one["next_before"], one["entries"][0]["created_at"]);
    let metadata = get(&state, "audit?uid=capture", "operator", 200).await;
    assert_eq!(metadata["entries"].as_array().unwrap().len(), 3);
    assert!(metadata["entries"][0].get("request").is_none());
    let empty = get(&state, "audit?uid=missing&bodies=true", "operator", 200).await;
    assert_eq!(empty, serde_json::json!({"entries":[]}));

    let response = crate::rest::router(state.clone())
        .oneshot(
            Request::get("/admin/audit?uid=capture&bodies=true")
                .header("authorization", "Bearer operator")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    let html = String::from_utf8(
        to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap()
            .to_vec(),
    )
    .unwrap();
    for method in ["route-00003", "route-00002", "route-00001"] {
        assert!(html.contains(method), "{method}");
    }
    assert!(!html.contains('魚') && !html.contains(&"y".repeat(512)));
}
