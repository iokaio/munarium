// SPDX-License-Identifier: Apache-2.0
use super::*;

#[tokio::test]
async fn evaluation_planner_uses_the_existing_runbook_permission() {
    let Ok(url) = std::env::var("MUNARIUM_TEST_DATABASE_URL") else {
        eprintln!("Evaluation planner PostgreSQL test NOT RUN: MUNARIUM_TEST_DATABASE_URL unset");
        return;
    };
    let issuer = Issuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("operators.yaml");
    let tenant = format!("eval-{}", uuid::Uuid::new_v4().simple());
    std::fs::write(
        &path,
        format!(
            "version: 1
roles:
  - {{name: planner, permissions: [runbooks.read]}}
  - {{name: observer, permissions: [traffic.read]}}
operators:
  - {{match: {{subject: alice}}, tenant: {tenant}, server: planner}}
  - {{match: {{subject: bob}}, tenant: {tenant}, server: observer}}
"
        ),
    )
    .unwrap();
    let mut cfg = test_config(static_auth());
    cfg.store = StoreKind::Postgres;
    cfg.database_url = Some(url);
    let state = proxy_test_state(&issuer, cfg, &path, false).await;
    let fleet = test_fleet();
    state.fleet.set_environment(&fleet);
    sqlx::query(
        "INSERT INTO console_fleet_mode (environment_id, mode, epoch, changed_by)
                 VALUES ($1, 'enabled', 0, 'test')",
    )
    .bind(&fleet)
    .execute(state.pg_pool().unwrap())
    .await
    .unwrap();
    s04_article_shape(&state, &tenant).await;
    crate::runbooks_api::op_apply_runbook(
        &state,
        &tenant,
        r#"apiVersion: munarium.ioka.io/v1
kind: Runbook
metadata: { name: eval-plan, version: 1 }
spec:
  collections: [{ name: handbook, shape: article@1 }]
  models:
    tasks:
      completion: { provider: fixture, tier: fast }
  completion: { promptTemplate: "{query}\n{context}", maxTokens: 64 }
  steps: [{ buildIndex: {} }]
"#,
    )
    .await
    .unwrap();
    let uri = "/admin/runbooks/eval-plan@1?questions=3&extra_calls_per_turn=12&max_calls=72";
    let request = |name| issuer.sign(&issuer.claims(name), "issuer-key");
    let denied = proxy_request(&state, uri, Some(&request("bob")), None, None).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    assert!(!body_string(denied).await.contains("eval-plan@1"));
    let response = proxy_request(&state, uri, Some(&request("alice")), None, None).await;
    assert_eq!(response.status(), StatusCode::OK);
    let page = body_string(response).await;
    html_checks::assert_operable(uri, &page);
    assert!(page.contains("Up to 72 model calls"));
    assert!(page.contains("4 logical"));
    let planner = page
        .split_once(r#"id="evaluation""#)
        .unwrap()
        .1
        .split_once("</section>")
        .unwrap()
        .0;
    assert!(planner.contains(r#"action="/admin/runbooks/eval-plan@1""#));
    assert!(planner.contains("mmctl eval run") && planner.contains("mmctl eval resume"));
    assert!(
        planner.contains("eval-plan@1")
            && planner.contains("--max-calls 72 --extra-calls-per-turn 12")
    );
    assert!(planner.contains("mmctl eval report") && planner.contains("--html"));
    assert_eq!(planner.matches("<input ").count(), 3);
    for name in ["questions", "extra_calls_per_turn", "max_calls"] {
        assert!(planner.contains(&format!(r#"name="{name}""#)));
    }
    for absent in [
        "type=\"file\"",
        "textarea",
        "method=\"post\"",
        "exact_answers",
        "cite_all",
        "/admin/sessions",
        "http://",
        "https://",
    ] {
        assert!(!planner.contains(absent), "{absent}");
    }
}
