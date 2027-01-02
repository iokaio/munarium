// SPDX-License-Identifier: Apache-2.0
use crate::{
    config::{AuthMode, StaticRole},
    quota_tests::isolated_database,
};
use axum::{body::Body, http::Request};
use serde_json::{json, Value};
use tower::ServiceExt;

/// A session whose turns are removed is never shown as an empty one.
#[tokio::test]
async fn removed_turns_are_said_to_be_removed_and_a_hold_comes_too_late() {
    let Some((_db, url)) = isolated_database().await else {
        return;
    };
    let tenant = "holds".to_owned();
    let tokens = [
        ("mgmt-token", StaticRole::Mgmt),
        ("ro-token", StaticRole::Ro),
    ]
    .map(|(token, role)| (token.to_owned(), tenant.clone(), role));
    let state = crate::providers_api::usage_tests::test_state_with_auth(
        Some(url),
        AuthMode::Static(tokens.into()),
    )
    .await;
    let pool = state.pg_pool().unwrap().clone();
    let router = crate::rest::router(state.clone());
    let send = |method: &str, path: &str, token: &str, body: Option<Value>| {
        let request = Request::builder()
            .method(method)
            .uri(path)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("x-munarium-uid", "records-office")
            .body(body.map_or(Body::empty(), |body| Body::from(body.to_string())))
            .unwrap();
        let router = router.clone();
        async move {
            let reply = router.oneshot(request).await.unwrap();
            let status = reply.status().as_u16();
            let bytes = axum::body::to_bytes(reply.into_body(), 1 << 20)
                .await
                .unwrap();
            (status, serde_json::from_slice::<Value>(&bytes).unwrap())
        }
    };
    for (id, turn) in [("ses-a", true), ("ses-b", false), ("ses-c", true)] {
        sqlx::query(
            "INSERT INTO sessions (tenant_id, id, uid, runbook_ref, access_level, state, last_turn_at)
             VALUES ($1, $2, 'u', 'r@1', 0, 'closed', CASE WHEN $3 THEN now() END)",
        )
        .bind(&tenant)
        .bind(id)
        .bind(turn)
        .execute(&pool)
        .await
        .unwrap();
    }
    let change = |id: &str, action: &str, reason: &str| {
        send(
            "POST",
            "/v1/session-holds",
            "mgmt-token",
            Some(json!({"session_id": id, "action": action, "reason": reason})),
        )
    };
    let (status, set) = change("ses-a", "set", "case 7").await;
    assert_eq!((status, &set["set_by"]), (200, &json!("records-office")));
    assert_eq!(change("ses-a", "set", " ").await.0, 400);
    assert_eq!(change("ses-a", "pause", "x").await.0, 400);
    assert_eq!(change("ses-z", "set", "x").await.0, 404);
    assert_eq!(
        send("GET", "/v1/session-holds", "ro-token", None).await.0,
        403
    );
    let (_, list) = send("GET", "/v1/session-holds", "mgmt-token", None).await;
    assert_eq!(list["holds"], json!([set]));
    assert_eq!(change("ses-a", "end", "closed").await.0, 200);
    let (_, list) = send(
        "GET",
        "/v1/session-holds?session_id=ses-a",
        "mgmt-token",
        None,
    )
    .await;
    assert_eq!(list["holds"][0]["end_reason"], "closed");

    sqlx::query(
        "INSERT INTO session_range_removals (range_name, from_id, to_id, kept_days, removed_at)
         VALUES ('session_turns_first', '', 'ses-c', 90, now())",
    )
    .execute(&pool)
    .await
    .unwrap();
    let read = |id: &str| {
        let path = format!("/v1/sessions/{id}");
        send("GET", &path, "mgmt-token", None)
    };
    let (status, problem) = read("ses-a").await;
    assert_eq!(status, 410, "{problem}");
    assert!(problem["type"]
        .as_str()
        .unwrap()
        .ends_with("/session-turns-removed"));
    assert!(problem["detail"].as_str().unwrap().contains("90 days"));
    // It never had a turn, and the last one is in a later range.
    assert_eq!(read("ses-b").await.0, 200);
    assert_eq!(read("ses-c").await.0, 200);
    assert_eq!(change("ses-a", "set", "late").await.0, 410);
    let (_, usage) = send("GET", "/v1/reports/usage", "mgmt-token", None).await;
    assert!(usage["turns_complete_from"].is_string(), "{usage}");
    let (_, evidence) = send("GET", "/v1/reports/evidence", "mgmt-token", None).await;
    assert!(evidence.get("turns_complete_from").is_none());
}
